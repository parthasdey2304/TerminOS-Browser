//! Pure-Rust Cranelift JIT Compiler (Tier 1 JIT-first execution path).
//! Attempts native machine-code compilation and execution first for numeric/loop/arithmetic JS;
//! cleanly returns `None` for dynamic DOM/object scripts so `JsRuntime` searches its Bytecode Cache.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{types, AbiParam, InstBuilder, MemFlagsData};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, Linkage, Module};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub struct JitEngine {
    module: Option<JITModule>,
    func_cache: HashMap<[u8; 32], *const u8>,
    pub compiled_functions: usize,
    pub jit_hits: u64,
    pub jit_code_bytes: usize,
}

// Compiled JIT function pointers live inside the owned `JITModule` heap allocation
unsafe impl Send for JitEngine {}

impl Default for JitEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl JitEngine {
    pub fn new() -> Self {
        Self {
            module: None,
            func_cache: HashMap::new(),
            compiled_functions: 0,
            jit_hits: 0,
            jit_code_bytes: 0,
        }
    }

    /// Tries compiling and executing `script` directly as native machine code via Cranelift JIT.
    /// Returns `Ok(Some(formatted_result))` on native JIT execution, `Ok(None)` when dynamic JS
    /// features require Bytecode Cache fallback, or `Err(...)` if the JIT loop iteration guard trips.
    pub fn try_compile_and_run(&mut self, script: &str) -> Result<Option<String>, String> {
        let trimmed = script.trim();
        if trimmed.is_empty() || trimmed.len() > 16 * 1024 {
            return Ok(None);
        }
        // Quick heuristic bail before parsing if DOM/string/function/object literals are used
        if trimmed.contains("document")
            || trimmed.contains("window")
            || trimmed.contains("console")
            || trimmed.contains("localStorage")
            || trimmed.contains("function")
            || trimmed.contains("=>")
            || trimmed.contains('"')
            || trimmed.contains('\'')
            || trimmed.contains('`')
            || trimmed.contains('[')
        {
            return Ok(None);
        }

        let hash = sha256_bytes(trimmed.as_bytes());
        let ptr = if let Some(&p) = self.func_cache.get(&hash) {
            p
        } else {
            let Some(program) = parse_numeric_program(trimmed) else {
                return Ok(None);
            };
            let Some(p) = self.compile_ast(&program, &hash) else {
                return Ok(None);
            };
            p
        };

        self.jit_hits += 1;
        let mut trapped: u8 = 0;
        let f: extern "C" fn(*mut u8) -> f64 = unsafe { std::mem::transmute(ptr) };
        let val = f(&mut trapped as *mut u8);
        if trapped != 0 {
            return Err("JIT execution aborted: loop iteration limit exceeded".into());
        }
        Ok(Some(format_js_number(val)))
    }

    pub fn release(&mut self) -> usize {
        let freed = self.jit_code_bytes;
        self.func_cache.clear();
        self.module = None;
        self.compiled_functions = 0;
        self.jit_code_bytes = 0;
        freed
    }

    fn ensure_module(&mut self) -> Option<&mut JITModule> {
        if self.module.is_none() {
            let builder =
                JITBuilder::with_flags(&[("opt_level", "speed")], default_libcall_names()).ok()?;
            self.module = Some(JITModule::new(builder));
        }
        self.module.as_mut()
    }

    fn compile_ast(&mut self, stmts: &[Stmt], hash: &[u8; 32]) -> Option<*const u8> {
        let fn_name = format!("jit_fn_{}", self.compiled_functions);
        let module = self.ensure_module()?;
        let frontend_config = module.isa().frontend_config();
        let mut ctx = module.make_context();
        let ptr_ty = module.isa().pointer_type();
        ctx.func.signature.params.push(AbiParam::new(ptr_ty));
        ctx.func.signature.returns.push(AbiParam::new(types::F64));

        let id = module
            .declare_function(&fn_name, Linkage::Local, &ctx.func.signature)
            .ok()?;

        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry_block = builder.create_block();
            builder.append_block_params_for_function_params(entry_block);
            builder.switch_to_block(entry_block);
            builder.seal_block(entry_block);
            let trap_ptr = builder.block_params(entry_block)[0];

            let mut compiler = IrLowering {
                builder,
                vars: HashMap::new(),
                trap_ptr,
                iter_guard: 0,
            };
            let iter_var = compiler.get_or_declare("__jit_guard");
            let zero = compiler.builder.ins().f64const(0.0);
            compiler.builder.def_var(iter_var, zero);

            let last_val = compiler.emit_block(stmts).unwrap_or(zero);
            compiler.builder.ins().return_(&[last_val]);
            compiler.builder.finalize(frontend_config);
        }

        if module.define_function(id, &mut ctx).is_err() {
            module.clear_context(&mut ctx);
            return None;
        }
        let code_est = ctx.func.dfg.num_insts() * 12 + 64;
        module.clear_context(&mut ctx);
        if module.finalize_definitions().is_err() {
            return None;
        }

        let ptr = module.get_finalized_function(id);
        self.func_cache.insert(*hash, ptr);
        self.compiled_functions += 1;
        self.jit_code_bytes += code_est;
        Some(ptr)
    }
}

pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

fn format_js_number(v: f64) -> String {
    if v.is_nan() {
        "NaN".into()
    } else if v.is_infinite() {
        if v.is_sign_positive() {
            "Infinity".into()
        } else {
            "-Infinity".into()
        }
    } else if (v - v.trunc()).abs() < 1e-12 && v.abs() < 9_007_199_254_740_991.0 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

struct IrLowering<'a> {
    builder: FunctionBuilder<'a>,
    vars: HashMap<String, Variable>,
    trap_ptr: cranelift_codegen::ir::Value,
    iter_guard: usize,
}

impl<'a> IrLowering<'a> {
    fn get_or_declare(&mut self, name: &str) -> Variable {
        if let Some(&v) = self.vars.get(name) {
            return v;
        }
        let v = self.builder.declare_var(types::F64);
        let zero = self.builder.ins().f64const(0.0);
        self.builder.def_var(v, zero);
        self.vars.insert(name.to_string(), v);
        v
    }

    fn emit_block(&mut self, stmts: &[Stmt]) -> Option<cranelift_codegen::ir::Value> {
        let mut last = self.builder.ins().f64const(0.0);
        for s in stmts {
            last = self.emit_stmt(s)?;
        }
        Some(last)
    }

    fn emit_stmt(&mut self, stmt: &Stmt) -> Option<cranelift_codegen::ir::Value> {
        match stmt {
            Stmt::Assign { name, expr } => {
                let val = self.emit_expr(expr)?;
                let var = self.get_or_declare(name);
                self.builder.def_var(var, val);
                Some(val)
            }
            Stmt::Expr(expr) => self.emit_expr(expr),
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let cond_f = self.emit_expr(cond)?;
                let zero = self.builder.ins().f64const(0.0);
                let is_true = self.builder.ins().fcmp(FloatCC::NotEqual, cond_f, zero);

                let then_blk = self.builder.create_block();
                let else_blk = self.builder.create_block();
                let merge_blk = self.builder.create_block();
                self.builder.append_block_param(merge_blk, types::F64);

                self.builder
                    .ins()
                    .brif(is_true, then_blk, &[], else_blk, &[]);

                self.builder.switch_to_block(then_blk);
                self.builder.seal_block(then_blk);
                let then_val = self.emit_block(then_body)?;
                self.builder.ins().jump(merge_blk, &[then_val.into()]);

                self.builder.switch_to_block(else_blk);
                self.builder.seal_block(else_blk);
                let else_val = self.emit_block(else_body)?;
                self.builder.ins().jump(merge_blk, &[else_val.into()]);

                self.builder.switch_to_block(merge_blk);
                self.builder.seal_block(merge_blk);
                Some(self.builder.block_params(merge_blk)[0])
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    self.emit_stmt(i)?;
                }
                let header_blk = self.builder.create_block();
                let body_blk = self.builder.create_block();
                let trap_blk = self.builder.create_block();
                let exit_blk = self.builder.create_block();

                self.builder.ins().jump(header_blk, &[]);
                self.builder.switch_to_block(header_blk);

                let cond_f = self.emit_expr(cond)?;
                let zero = self.builder.ins().f64const(0.0);
                let cond_ok = self.builder.ins().fcmp(FloatCC::NotEqual, cond_f, zero);
                self.builder
                    .ins()
                    .brif(cond_ok, trap_blk, &[], exit_blk, &[]);

                self.builder.switch_to_block(trap_blk);
                self.builder.seal_block(trap_blk);
                let gvar = self.get_or_declare("__jit_guard");
                let gval = self.builder.use_var(gvar);
                let one = self.builder.ins().f64const(1.0);
                let next_g = self.builder.ins().fadd(gval, one);
                self.builder.def_var(gvar, next_g);
                let max_iters = self.builder.ins().f64const(1_500_000.0);
                let within_limit =
                    self.builder
                        .ins()
                        .fcmp(FloatCC::LessThanOrEqual, next_g, max_iters);

                let set_trap_blk = self.builder.create_block();
                self.builder
                    .ins()
                    .brif(within_limit, body_blk, &[], set_trap_blk, &[]);

                self.builder.switch_to_block(set_trap_blk);
                self.builder.seal_block(set_trap_blk);
                let flag_one = self.builder.ins().iconst(types::I8, 1);
                self.builder
                    .ins()
                    .store(MemFlagsData::trusted(), flag_one, self.trap_ptr, 0);
                self.builder.ins().jump(exit_blk, &[]);

                self.builder.switch_to_block(body_blk);
                self.builder.seal_block(body_blk);
                self.iter_guard += 1;
                let _ = self.emit_block(body)?;
                if let Some(st) = step {
                    self.emit_stmt(st)?;
                }
                self.builder.ins().jump(header_blk, &[]);
                self.builder.seal_block(header_blk);

                self.builder.switch_to_block(exit_blk);
                self.builder.seal_block(exit_blk);
                Some(zero)
            }
        }
    }

    fn emit_expr(&mut self, expr: &Expr) -> Option<cranelift_codegen::ir::Value> {
        match expr {
            Expr::Num(n) => Some(self.builder.ins().f64const(*n)),
            Expr::Var(name) => {
                let var = *self.vars.get(name)?;
                Some(self.builder.use_var(var))
            }
            Expr::Neg(inner) => {
                let v = self.emit_expr(inner)?;
                Some(self.builder.ins().fneg(v))
            }
            Expr::BinOp { op, lhs, rhs } => {
                let a = self.emit_expr(lhs)?;
                let b = self.emit_expr(rhs)?;
                let one = self.builder.ins().f64const(1.0);
                let zero = self.builder.ins().f64const(0.0);
                let val = match op {
                    BinOp::Add => self.builder.ins().fadd(a, b),
                    BinOp::Sub => self.builder.ins().fsub(a, b),
                    BinOp::Mul => self.builder.ins().fmul(a, b),
                    BinOp::Div => self.builder.ins().fdiv(a, b),
                    BinOp::Mod => {
                        let ia = self.builder.ins().fcvt_to_sint_sat(types::I64, a);
                        let ib = self.builder.ins().fcvt_to_sint_sat(types::I64, b);
                        let rem = self.builder.ins().srem(ia, ib);
                        self.builder.ins().fcvt_from_sint(types::F64, rem)
                    }
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
                        let ia = self.builder.ins().fcvt_to_sint_sat(types::I64, a);
                        let ib = self.builder.ins().fcvt_to_sint_sat(types::I64, b);
                        let res = match op {
                            BinOp::BitAnd => self.builder.ins().band(ia, ib),
                            BinOp::BitOr => self.builder.ins().bor(ia, ib),
                            BinOp::BitXor => self.builder.ins().bxor(ia, ib),
                            BinOp::Shl => self.builder.ins().ishl(ia, ib),
                            _ => self.builder.ins().sshr(ia, ib),
                        };
                        self.builder.ins().fcvt_from_sint(types::F64, res)
                    }
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne => {
                        let cc = match op {
                            BinOp::Lt => FloatCC::LessThan,
                            BinOp::Le => FloatCC::LessThanOrEqual,
                            BinOp::Gt => FloatCC::GreaterThan,
                            BinOp::Ge => FloatCC::GreaterThanOrEqual,
                            BinOp::Eq => FloatCC::Equal,
                            _ => FloatCC::NotEqual,
                        };
                        let cmp = self.builder.ins().fcmp(cc, a, b);
                        self.builder.ins().select(cmp, one, zero)
                    }
                    BinOp::And | BinOp::Or => {
                        let ca = self.builder.ins().fcmp(FloatCC::NotEqual, a, zero);
                        let cb = self.builder.ins().fcmp(FloatCC::NotEqual, b, zero);
                        let res = if matches!(op, BinOp::And) {
                            self.builder.ins().band(ca, cb)
                        } else {
                            self.builder.ins().bor(ca, cb)
                        };
                        let _ = IntCC::Equal;
                        self.builder.ins().select(res, one, zero)
                    }
                };
                Some(val)
            }
        }
    }
}

#[derive(Debug, Clone)]
enum Stmt {
    Assign {
        name: String,
        expr: Expr,
    },
    Expr(Expr),
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    For {
        init: Option<Box<Stmt>>,
        cond: Expr,
        step: Option<Box<Stmt>>,
        body: Vec<Stmt>,
    },
}

#[derive(Debug, Clone)]
enum Expr {
    Num(f64),
    Var(String),
    Neg(Box<Expr>),
    BinOp {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    KwLet,
    KwFor,
    KwWhile,
    KwIf,
    KwElse,
    KwReturn,
    PlusPlus,
    MinusMinus,
    PlusEq,
    MinusEq,
    MulEq,
    DivEq,
    EqEq,
    NotEq,
    Le,
    Ge,
    Shl,
    Shr,
    AndAnd,
    OrOr,
    Sym(char),
}

fn tokenize(src: &str) -> Option<Vec<Tok>> {
    let mut toks = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if ch.is_ascii_digit() {
            let start = i;
            let mut has_dot = false;
            while i < chars.len()
                && (chars[i].is_ascii_digit() || (chars[i] == '.' && !has_dot))
            {
                if chars[i] == '.' {
                    has_dot = true;
                }
                i += 1;
            }
            let num: f64 = chars[start..i].iter().collect::<String>().parse().ok()?;
            toks.push(Tok::Num(num));
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let tok = match word.as_str() {
                "let" | "const" | "var" => Tok::KwLet,
                "for" => Tok::KwFor,
                "while" => Tok::KwWhile,
                "if" => Tok::KwIf,
                "else" => Tok::KwElse,
                "return" => Tok::KwReturn,
                "true" => Tok::Num(1.0),
                "false" => Tok::Num(0.0),
                _ => Tok::Ident(word),
            };
            toks.push(tok);
            continue;
        }

        let next = chars.get(i + 1).copied();
        let next2 = chars.get(i + 2).copied();
        match (ch, next, next2) {
            ('=', Some('='), Some('=')) => {
                toks.push(Tok::EqEq);
                i += 3;
            }
            ('!', Some('='), Some('=')) => {
                toks.push(Tok::NotEq);
                i += 3;
            }
            ('+', Some('+'), _) => {
                toks.push(Tok::PlusPlus);
                i += 2;
            }
            ('-', Some('-'), _) => {
                toks.push(Tok::MinusMinus);
                i += 2;
            }
            ('+', Some('='), _) => {
                toks.push(Tok::PlusEq);
                i += 2;
            }
            ('-', Some('='), _) => {
                toks.push(Tok::MinusEq);
                i += 2;
            }
            ('*', Some('='), _) => {
                toks.push(Tok::MulEq);
                i += 2;
            }
            ('/', Some('='), _) => {
                toks.push(Tok::DivEq);
                i += 2;
            }
            ('=', Some('='), _) => {
                toks.push(Tok::EqEq);
                i += 2;
            }
            ('!', Some('='), _) => {
                toks.push(Tok::NotEq);
                i += 2;
            }
            ('<', Some('='), _) => {
                toks.push(Tok::Le);
                i += 2;
            }
            ('>', Some('='), _) => {
                toks.push(Tok::Ge);
                i += 2;
            }
            ('<', Some('<'), _) => {
                toks.push(Tok::Shl);
                i += 2;
            }
            ('>', Some('>'), _) => {
                toks.push(Tok::Shr);
                i += 2;
            }
            ('&', Some('&'), _) => {
                toks.push(Tok::AndAnd);
                i += 2;
            }
            ('|', Some('|'), _) => {
                toks.push(Tok::OrOr);
                i += 2;
            }
            ('+' | '-' | '*' | '/' | '%' | '(' | ')' | '{' | '}' | ';' | '=' | '<' | '>' | '&'
            | '|' | '^', _, _) => {
                toks.push(Tok::Sym(ch));
                i += 1;
            }
            _ => return None,
        }
    }
    Some(toks)
}

fn parse_numeric_program(src: &str) -> Option<Vec<Stmt>> {
    let toks = tokenize(src)?;
    if toks.is_empty() {
        return None;
    }
    let mut p = Parser { toks: &toks, pos: 0 };
    let stmts = p.parse_stmts_until_eof()?;
    if p.pos != toks.len() {
        return None;
    }
    Some(stmts)
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned()?;
        self.pos += 1;
        Some(t)
    }

    fn eat_sym(&mut self, c: char) -> bool {
        if self.peek() == Some(&Tok::Sym(c)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_stmts_until_eof(&mut self) -> Option<Vec<Stmt>> {
        let mut out = Vec::new();
        while self.pos < self.toks.len() {
            while self.eat_sym(';') {}
            if self.pos >= self.toks.len() {
                break;
            }
            out.push(self.parse_stmt()?);
        }
        Some(out)
    }

    fn parse_block(&mut self) -> Option<Vec<Stmt>> {
        if self.eat_sym('{') {
            let mut out = Vec::new();
            while !self.eat_sym('}') {
                while self.eat_sym(';') {}
                if self.eat_sym('}') {
                    return Some(out);
                }
                if self.pos >= self.toks.len() {
                    return None;
                }
                out.push(self.parse_stmt()?);
            }
            Some(out)
        } else {
            Some(vec![self.parse_stmt()?])
        }
    }

    fn parse_stmt(&mut self) -> Option<Stmt> {
        match self.peek()?.clone() {
            Tok::KwLet => {
                self.next();
                let Tok::Ident(name) = self.next()? else {
                    return None;
                };
                if !self.eat_sym('=') {
                    return None;
                }
                let expr = self.parse_expr()?;
                self.eat_sym(';');
                Some(Stmt::Assign { name, expr })
            }
            Tok::KwReturn => {
                self.next();
                let expr = self.parse_expr()?;
                self.eat_sym(';');
                Some(Stmt::Expr(expr))
            }
            Tok::KwIf => {
                self.next();
                if !self.eat_sym('(') {
                    return None;
                }
                let cond = self.parse_expr()?;
                if !self.eat_sym(')') {
                    return None;
                }
                let then_body = self.parse_block()?;
                let else_body = if self.peek() == Some(&Tok::KwElse) {
                    self.next();
                    self.parse_block()?
                } else {
                    Vec::new()
                };
                Some(Stmt::If {
                    cond,
                    then_body,
                    else_body,
                })
            }
            Tok::KwWhile => {
                self.next();
                if !self.eat_sym('(') {
                    return None;
                }
                let cond = self.parse_expr()?;
                if !self.eat_sym(')') {
                    return None;
                }
                let body = self.parse_block()?;
                Some(Stmt::For {
                    init: None,
                    cond,
                    step: None,
                    body,
                })
            }
            Tok::KwFor => {
                self.next();
                if !self.eat_sym('(') {
                    return None;
                }
                let init = if self.eat_sym(';') {
                    None
                } else {
                    let s = self.parse_simple_assign_or_expr()?;
                    self.eat_sym(';');
                    Some(Box::new(s))
                };
                let cond = self.parse_expr()?;
                if !self.eat_sym(';') {
                    return None;
                }
                let step = if self.peek() == Some(&Tok::Sym(')')) {
                    None
                } else {
                    Some(Box::new(self.parse_simple_assign_or_expr()?))
                };
                if !self.eat_sym(')') {
                    return None;
                }
                let body = self.parse_block()?;
                Some(Stmt::For {
                    init,
                    cond,
                    step,
                    body,
                })
            }
            _ => {
                let st = self.parse_simple_assign_or_expr()?;
                self.eat_sym(';');
                Some(st)
            }
        }
    }

    fn parse_simple_assign_or_expr(&mut self) -> Option<Stmt> {
        if self.peek() == Some(&Tok::KwLet) {
            self.next();
            let Tok::Ident(name) = self.next()? else {
                return None;
            };
            if !self.eat_sym('=') {
                return None;
            }
            let expr = self.parse_expr()?;
            return Some(Stmt::Assign { name, expr });
        }

        if let Some(Tok::Ident(name)) = self.peek().cloned() {
            match self.toks.get(self.pos + 1).cloned() {
                Some(Tok::Sym('=')) => {
                    self.pos += 2;
                    let expr = self.parse_expr()?;
                    return Some(Stmt::Assign { name, expr });
                }
                Some(Tok::PlusEq) => {
                    self.pos += 2;
                    let rhs = self.parse_expr()?;
                    return Some(Stmt::Assign {
                        name: name.clone(),
                        expr: Expr::BinOp {
                            op: BinOp::Add,
                            lhs: Box::new(Expr::Var(name)),
                            rhs: Box::new(rhs),
                        },
                    });
                }
                Some(Tok::MinusEq) => {
                    self.pos += 2;
                    let rhs = self.parse_expr()?;
                    return Some(Stmt::Assign {
                        name: name.clone(),
                        expr: Expr::BinOp {
                            op: BinOp::Sub,
                            lhs: Box::new(Expr::Var(name)),
                            rhs: Box::new(rhs),
                        },
                    });
                }
                Some(Tok::MulEq) => {
                    self.pos += 2;
                    let rhs = self.parse_expr()?;
                    return Some(Stmt::Assign {
                        name: name.clone(),
                        expr: Expr::BinOp {
                            op: BinOp::Mul,
                            lhs: Box::new(Expr::Var(name)),
                            rhs: Box::new(rhs),
                        },
                    });
                }
                Some(Tok::DivEq) => {
                    self.pos += 2;
                    let rhs = self.parse_expr()?;
                    return Some(Stmt::Assign {
                        name: name.clone(),
                        expr: Expr::BinOp {
                            op: BinOp::Div,
                            lhs: Box::new(Expr::Var(name)),
                            rhs: Box::new(rhs),
                        },
                    });
                }
                Some(Tok::PlusPlus) => {
                    self.pos += 2;
                    return Some(Stmt::Assign {
                        name: name.clone(),
                        expr: Expr::BinOp {
                            op: BinOp::Add,
                            lhs: Box::new(Expr::Var(name)),
                            rhs: Box::new(Expr::Num(1.0)),
                        },
                    });
                }
                Some(Tok::MinusMinus) => {
                    self.pos += 2;
                    return Some(Stmt::Assign {
                        name: name.clone(),
                        expr: Expr::BinOp {
                            op: BinOp::Sub,
                            lhs: Box::new(Expr::Var(name)),
                            rhs: Box::new(Expr::Num(1.0)),
                        },
                    });
                }
                _ => {}
            }
        }
        Some(Stmt::Expr(self.parse_expr()?))
    }

    fn parse_expr(&mut self) -> Option<Expr> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_and()?;
        while self.peek() == Some(&Tok::OrOr) {
            self.next();
            let rhs = self.parse_and()?;
            lhs = Expr::BinOp {
                op: BinOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Some(lhs)
    }

    fn parse_and(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_eq()?;
        while self.peek() == Some(&Tok::AndAnd) {
            self.next();
            let rhs = self.parse_eq()?;
            lhs = Expr::BinOp {
                op: BinOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Some(lhs)
    }

    fn parse_eq(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_cmp()?;
        loop {
            let op = match self.peek() {
                Some(Tok::EqEq) => BinOp::Eq,
                Some(Tok::NotEq) => BinOp::Ne,
                _ => break,
            };
            self.next();
            let rhs = self.parse_cmp()?;
            lhs = Expr::BinOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Some(lhs)
    }

    fn parse_cmp(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_bit()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Sym('<')) => BinOp::Lt,
                Some(Tok::Sym('>')) => BinOp::Gt,
                Some(Tok::Le) => BinOp::Le,
                Some(Tok::Ge) => BinOp::Ge,
                _ => break,
            };
            self.next();
            let rhs = self.parse_bit()?;
            lhs = Expr::BinOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Some(lhs)
    }

    fn parse_bit(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_shift()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Sym('&')) => BinOp::BitAnd,
                Some(Tok::Sym('|')) => BinOp::BitOr,
                Some(Tok::Sym('^')) => BinOp::BitXor,
                _ => break,
            };
            self.next();
            let rhs = self.parse_shift()?;
            lhs = Expr::BinOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Some(lhs)
    }

    fn parse_shift(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Shl) => BinOp::Shl,
                Some(Tok::Shr) => BinOp::Shr,
                _ => break,
            };
            self.next();
            let rhs = self.parse_add()?;
            lhs = Expr::BinOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Sym('+')) => BinOp::Add,
                Some(Tok::Sym('-')) => BinOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mul()?;
            lhs = Expr::BinOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Sym('*')) => BinOp::Mul,
                Some(Tok::Sym('/')) => BinOp::Div,
                Some(Tok::Sym('%')) => BinOp::Mod,
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            lhs = Expr::BinOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<Expr> {
        if self.eat_sym('-') {
            return Some(Expr::Neg(Box::new(self.parse_unary()?)));
        }
        if self.eat_sym('(') {
            let e = self.parse_expr()?;
            if !self.eat_sym(')') {
                return None;
            }
            return Some(e);
        }
        match self.next()? {
            Tok::Num(n) => Some(Expr::Num(n)),
            Tok::Ident(s) => Some(Expr::Var(s)),
            _ => None,
        }
    }
}
