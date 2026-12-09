//! Hybrid JIT-First JS Engine (`cranelift-jit 0.138`) + Bytecode Cache Lookup (`boa_engine 0.22`),
//! real browser DOM/window bindings, strict per-tab limits, and aggressive GC.

pub mod jit;

use boa_engine::object::builtins::JsArray;
use boa_engine::object::ObjectInitializer;
use boa_engine::property::Attribute;
use boa_engine::vm::RuntimeLimits;
use boa_engine::{js_string, Context, JsArgs, JsResult, JsValue, NativeFunction, Script, Source};
use browser_core::{BrowserError, ExecutionTier, TierLevel};
use browser_dom::{DomDocument, NodeKey};
use jit::{sha256_bytes, JitEngine};
use serde::{Deserialize, Serialize};
use slotmap::KeyData;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleEntry {
    pub level: String,
    pub message: String,
    pub source: String,
}

#[derive(Debug, Clone)]
pub enum DomMutation {
    SetTitle(String),
    SetText { key_ffi: u64, text: String },
    SetAttr { key_ffi: u64, name: String, value: String },
    CreateAndAppend { parent_ffi: u64, tag: String, text: String },
}

#[derive(Debug, Clone)]
pub struct DomElEntry {
    pub ffi: u64,
    pub tag: String,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct JsHostState {
    pub url: String,
    pub title: String,
    pub console_logs: Vec<ConsoleEntry>,
    pub local_storage: BTreeMap<String, String>,
    pub local_storage_dirty: bool,
    pub elements_by_id: HashMap<String, DomElEntry>,
    pub elements_by_selector: HashMap<String, Vec<DomElEntry>>,
    pub mutations: Vec<DomMutation>,
}

/// Profiles JS execution across Tier 1 Native JIT and Tier 0 Bytecode Cache.
#[derive(Debug, Clone)]
pub struct HybridTierProfiler {
    pub tier: TierLevel,
    pub call_counts: HashMap<String, u32>,
    pub hot_threshold: u32,
    pub heap_limit_bytes: usize,
    pub cached_bytecode_bytes: usize,
    pub jit_code_bytes: usize,
    pub jit_hits: u64,
    pub bytecode_cache_hits: u64,
    pub estimated_heap_bytes: usize,
}

impl Default for HybridTierProfiler {
    fn default() -> Self {
        Self {
            tier: TierLevel::JitCompiled,
            call_counts: HashMap::new(),
            hot_threshold: 8,
            heap_limit_bytes: 16 * 1024 * 1024,
            cached_bytecode_bytes: 0,
            jit_code_bytes: 0,
            jit_hits: 0,
            bytecode_cache_hits: 0,
            estimated_heap_bytes: 256 * 1024,
        }
    }
}

impl ExecutionTier for HybridTierProfiler {
    fn current_tier(&self) -> TierLevel {
        self.tier
    }

    fn record_call(&mut self, function_name: &str) -> TierLevel {
        let count = self
            .call_counts
            .entry(function_name.to_string())
            .or_insert(0);
        *count = count.saturating_add(1);
        if *count >= self.hot_threshold && self.tier != TierLevel::JitCompiled {
            self.tier = TierLevel::HotProfiled;
        }
        self.tier
    }

    fn release_cold_caches(&mut self) -> usize {
        let freed = self.cached_bytecode_bytes + self.jit_code_bytes;
        self.cached_bytecode_bytes = 0;
        self.jit_code_bytes = 0;
        self.call_counts.clear();
        self.tier = TierLevel::ColdPurged;
        freed
    }

    fn heap_limit_bytes(&self) -> usize {
        self.heap_limit_bytes
    }

    fn estimated_heap_bytes(&self) -> usize {
        self.estimated_heap_bytes + self.cached_bytecode_bytes + self.jit_code_bytes
    }
}

/// Isolated per-tab JS runtime: attempts Cranelift Native JIT FIRST, then searches compiled
/// `boa_engine::Script` Bytecode Cache before parsing/compiling fallback bytecode.
pub struct JsRuntime {
    context: Context,
    host: Rc<RefCell<JsHostState>>,
    pub jit: JitEngine,
    bytecode_cache: HashMap<[u8; 32], Script>,
    pub profiler: HybridTierProfiler,
}

impl JsRuntime {
    pub fn new(url: impl Into<String>, heap_limit_bytes: usize) -> Self {
        let url_str = url.into();
        let mut context = Context::default();

        let mut limits = RuntimeLimits::default();
        limits.set_loop_iteration_limit(1_500_000);
        limits.set_recursion_limit(256);
        limits.set_stack_size_limit(4096);
        context.set_runtime_limits(limits);

        let host = Rc::new(RefCell::new(JsHostState {
            url: url_str,
            title: "TerminOS Tab".into(),
            ..Default::default()
        }));
        context.insert_data(Rc::clone(&host));
        let _ = install_browser_globals(&mut context);

        Self {
            context,
            host,
            jit: JitEngine::new(),
            bytecode_cache: HashMap::new(),
            profiler: HybridTierProfiler {
                heap_limit_bytes,
                ..Default::default()
            },
        }
    }

    pub fn set_local_storage(&mut self, kv: BTreeMap<String, String>) {
        let mut st = self.host.borrow_mut();
        st.local_storage = kv;
        st.local_storage_dirty = false;
    }

    pub fn take_dirty_local_storage(&mut self) -> Option<BTreeMap<String, String>> {
        let mut st = self.host.borrow_mut();
        if st.local_storage_dirty {
            st.local_storage_dirty = false;
            Some(st.local_storage.clone())
        } else {
            None
        }
    }

    pub fn console_logs(&self) -> Vec<ConsoleEntry> {
        self.host.borrow().console_logs.clone()
    }

    pub fn push_console_log(
        &mut self,
        level: impl Into<String>,
        source: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.host.borrow_mut().console_logs.push(ConsoleEntry {
            level: level.into(),
            message: message.into(),
            source: source.into(),
        });
    }

    pub fn clear_console(&mut self) {
        self.host.borrow_mut().console_logs.clear();
    }

    /// Indexes document elements concisely ONCE, runs a batch of scripts (JIT -> Bytecode Cache),
    /// and applies DOM mutations with a single trailing Taffy relayout.
    pub fn eval_batch_on_document(
        &mut self,
        scripts: &[String],
        doc: &mut DomDocument,
        viewport_width: f32,
    ) {
        if scripts.is_empty() {
            return;
        }
        self.sync_dom_index(doc);
        for script in scripts {
            if script.trim().is_empty() {
                continue;
            }
            let _ = self.eval_raw(script);
        }
        if self.apply_dom_mutations(doc) {
            doc.relayout(viewport_width);
        }
    }

    /// Evaluates JS against a live `DomDocument`, applying DOM mutations back into the SlotMap arena.
    pub fn eval_on_document(
        &mut self,
        script: &str,
        doc: &mut DomDocument,
        viewport_width: f32,
    ) -> Result<String, BrowserError> {
        self.sync_dom_index(doc);
        let res = self.eval_raw(script)?;
        if self.apply_dom_mutations(doc) {
            doc.relayout(viewport_width);
        }
        Ok(res)
    }

    fn sync_dom_index(&self, doc: &DomDocument) {
        let mut st = self.host.borrow_mut();
        st.url = doc.url.clone();
        st.title = doc.title.clone();
        st.elements_by_id.clear();
        st.elements_by_selector.clear();
        st.mutations.clear();

        // Cap indexed nodes at 4,000 for multi-MB documents so indexing remains <1ms
        for key in doc.arena.preorder_elements().into_iter().take(4000) {
            let tag = doc.arena.tag_name(key).unwrap_or("div").to_string();
            let ffi = slotmap::Key::data(&key).as_ffi();
            // Collect direct text snippet concisely without deep full-page recursion on <body>
            let text = if tag == "body" || tag == "html" || tag == "div" || tag == "main" {
                String::new()
            } else {
                doc.arena.text_content(key).chars().take(160).collect()
            };
            let entry = DomElEntry {
                ffi,
                tag: tag.clone(),
                text,
            };

            if let Some(browser_dom::NodeKind::Element(el)) =
                doc.arena.nodes.get(key).map(|n| &n.kind)
            {
                if let Some(id) = &el.id_attr {
                    st.elements_by_id.insert(id.clone(), entry.clone());
                    st.elements_by_selector
                        .entry(format!("#{id}"))
                        .or_default()
                        .push(entry.clone());
                }
                for cls_spur in &el.classes {
                    let cls = doc.arena.interner.resolve(cls_spur);
                    st.elements_by_selector
                        .entry(format!(".{cls}"))
                        .or_default()
                        .push(entry.clone());
                }
            }
            st.elements_by_selector.entry(tag).or_default().push(entry);
        }
    }

    fn apply_dom_mutations(&self, doc: &mut DomDocument) -> bool {
        let mutations = {
            let mut st = self.host.borrow_mut();
            std::mem::take(&mut st.mutations)
        };
        let mut mutated = false;
        for m in mutations {
            match m {
                DomMutation::SetTitle(t) => {
                    doc.title = t;
                    mutated = true;
                }
                DomMutation::SetText { key_ffi, text } => {
                    let key: NodeKey = KeyData::from_ffi(key_ffi).into();
                    if doc.arena.nodes.contains_key(key) {
                        doc.arena.set_text_content(key, text);
                        mutated = true;
                    }
                }
                DomMutation::SetAttr {
                    key_ffi,
                    name,
                    value,
                } => {
                    let key: NodeKey = KeyData::from_ffi(key_ffi).into();
                    if doc.arena.nodes.contains_key(key) {
                        doc.arena.set_attr(key, &name, value);
                        mutated = true;
                    }
                }
                DomMutation::CreateAndAppend {
                    parent_ffi,
                    tag,
                    text,
                } => {
                    let parent_key: NodeKey = KeyData::from_ffi(parent_ffi).into();
                    if doc.arena.nodes.contains_key(parent_key) {
                        let child = doc.arena.create_simple_element(&tag);
                        if !text.is_empty() {
                            doc.arena.set_text_content(child, text);
                        }
                        doc.arena.append_child_node(parent_key, child);
                        mutated = true;
                    }
                }
            }
        }
        mutated
    }

    /// JIT-First Execution Engine:
    /// 1. Attempts Tier 1 Cranelift Native JIT compilation & execution first.
    /// 2. Falls back cleanly by searching the SHA-256 compiled `boa_engine::Script` Bytecode Cache.
    /// 3. On Bytecode Cache miss, compiles to Boa bytecode, indexes into cache, and executes.
    pub fn eval_raw(&mut self, script: &str) -> Result<String, BrowserError> {
        self.profiler.record_call("<eval>");

        // Tier 1: Start with Cranelift JIT compiler first
        match self.jit.try_compile_and_run(script) {
            Ok(Some(jit_out)) => {
                self.profiler.tier = TierLevel::JitCompiled;
                self.profiler.jit_hits = self.jit.jit_hits;
                self.profiler.jit_code_bytes = self.jit.jit_code_bytes;
                return Ok(jit_out);
            }
            Err(msg) => {
                self.host.borrow_mut().console_logs.push(ConsoleEntry {
                    level: "error".into(),
                    message: msg.clone(),
                    source: "cranelift_jit".into(),
                });
                return Err(BrowserError::JavaScript(msg));
            }
            Ok(None) => {}
        }

        if self.profiler.estimated_heap_bytes() > self.profiler.heap_limit_bytes() {
            self.aggressive_gc();
        }

        // Tier 0: Search compiled Bytecode Cache by SHA-256 hash before parsing/compiling
        let hash = sha256_bytes(script.as_bytes());
        let compiled_script = if let Some(cached) = self.bytecode_cache.get(&hash) {
            self.profiler.bytecode_cache_hits += 1;
            self.profiler.tier = TierLevel::BytecodeBaseline;
            cached.clone()
        } else {
            let parsed = Script::parse(Source::from_bytes(script.as_bytes()), None, &mut self.context)
                .map_err(|e| {
                    let msg = e.to_string();
                    self.host.borrow_mut().console_logs.push(ConsoleEntry {
                        level: "error".into(),
                        message: msg.clone(),
                        source: "boa_compiler".into(),
                    });
                    BrowserError::JavaScript(msg)
                })?;
            self.profiler.cached_bytecode_bytes += script.len().saturating_mul(2);
            self.profiler.tier = TierLevel::BytecodeBaseline;
            if self.bytecode_cache.len() < 128 {
                self.bytecode_cache.insert(hash, parsed.clone());
            }
            parsed
        };

        let result = compiled_script.evaluate(&mut self.context).map_err(|e| {
            let msg = e.to_string();
            self.host.borrow_mut().console_logs.push(ConsoleEntry {
                level: "error".into(),
                message: msg.clone(),
                source: "boa_vm".into(),
            });
            BrowserError::JavaScript(msg)
        })?;

        let _ = self.context.run_jobs();
        self.profiler.estimated_heap_bytes = self
            .profiler
            .estimated_heap_bytes
            .max(256 * 1024 + self.profiler.cached_bytecode_bytes);

        let rendered = result
            .to_string(&mut self.context)
            .map(|s| s.to_std_string_escaped())
            .unwrap_or_else(|_| "undefined".into());
        Ok(rendered)
    }

    /// Triggers aggressive Boa GC and purges compiled bytecode & JIT caches when a tab blurs.
    pub fn on_tab_blur_release(&mut self) -> usize {
        let mut freed = self.profiler.release_cold_caches();
        freed += self.jit.release();
        self.bytecode_cache.clear();
        self.aggressive_gc();
        freed
    }

    pub fn aggressive_gc(&mut self) {
        self.context.clear_kept_objects();
        boa_engine::gc::force_collect();
        self.profiler.estimated_heap_bytes = 256 * 1024;
    }

    pub fn heap_bytes(&self) -> usize {
        self.profiler.estimated_heap_bytes
    }

    pub fn bytecode_cache_bytes(&self) -> usize {
        self.profiler.cached_bytecode_bytes + self.profiler.jit_code_bytes
    }
}

fn install_browser_globals(ctx: &mut Context) -> JsResult<()> {
    let console = ObjectInitializer::new(ctx)
        .function(NativeFunction::from_fn_ptr(console_log), js_string!("log"), 1)
        .function(NativeFunction::from_fn_ptr(console_warn), js_string!("warn"), 1)
        .function(NativeFunction::from_fn_ptr(console_error), js_string!("error"), 1)
        .function(NativeFunction::from_fn_ptr(console_log), js_string!("info"), 1)
        .build();
    ctx.register_global_property(js_string!("console"), console, Attribute::all())?;

    let location = ObjectInitializer::new(ctx)
        .function(
            NativeFunction::from_fn_ptr(location_get_href),
            js_string!("toString"),
            0,
        )
        .property(js_string!("href"), js_string!("terminos://home"), Attribute::all())
        .property(js_string!("pathname"), js_string!("/"), Attribute::all())
        .build();
    ctx.register_global_property(js_string!("location"), location.clone(), Attribute::all())?;

    let document = ObjectInitializer::new(ctx)
        .function(
            NativeFunction::from_fn_ptr(doc_get_element_by_id),
            js_string!("getElementById"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(doc_query_selector),
            js_string!("querySelector"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(doc_query_selector_all),
            js_string!("querySelectorAll"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(doc_create_element),
            js_string!("createElement"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(doc_set_title),
            js_string!("setTitle"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(doc_get_title),
            js_string!("getTitle"),
            0,
        )
        .function(
            NativeFunction::from_fn_ptr(doc_append_element),
            js_string!("appendElement"),
            3,
        )
        .function(
            NativeFunction::from_fn_ptr(noop_fn),
            js_string!("addEventListener"),
            2,
        )
        .property(js_string!("readyState"), js_string!("complete"), Attribute::all())
        .property(js_string!("cookie"), js_string!(""), Attribute::all())
        .build();
    ctx.register_global_property(js_string!("document"), document.clone(), Attribute::all())?;

    let local_storage = ObjectInitializer::new(ctx)
        .function(NativeFunction::from_fn_ptr(ls_get_item), js_string!("getItem"), 1)
        .function(NativeFunction::from_fn_ptr(ls_set_item), js_string!("setItem"), 2)
        .function(NativeFunction::from_fn_ptr(noop_fn), js_string!("removeItem"), 1)
        .build();
    ctx.register_global_property(
        js_string!("localStorage"),
        local_storage.clone(),
        Attribute::all(),
    )?;

    let navigator = ObjectInitializer::new(ctx)
        .property(
            js_string!("userAgent"),
            js_string!("TerminOS-Browser/0.1 (PureRust; Cranelift+Boa)"),
            Attribute::READONLY,
        )
        .property(js_string!("language"), js_string!("en-US"), Attribute::READONLY)
        .property(js_string!("onLine"), true, Attribute::READONLY)
        .build();
    ctx.register_global_property(js_string!("navigator"), navigator.clone(), Attribute::all())?;

    // Expose `window`, `self`, timers, matchMedia & event listener shims for web compatibility
    ctx.register_global_callable(
        js_string!("setTimeout"),
        1,
        NativeFunction::from_fn_ptr(shim_set_timeout),
    )?;
    ctx.register_global_callable(
        js_string!("requestAnimationFrame"),
        1,
        NativeFunction::from_fn_ptr(shim_set_timeout),
    )?;
    ctx.register_global_callable(
        js_string!("clearTimeout"),
        1,
        NativeFunction::from_fn_ptr(noop_fn),
    )?;
    ctx.register_global_callable(
        js_string!("setInterval"),
        1,
        NativeFunction::from_fn_ptr(noop_zero),
    )?;
    ctx.register_global_callable(
        js_string!("addEventListener"),
        2,
        NativeFunction::from_fn_ptr(noop_fn),
    )?;
    ctx.register_global_callable(
        js_string!("matchMedia"),
        1,
        NativeFunction::from_fn_ptr(shim_match_media),
    )?;

    let window = ctx.global_object();
    window.set(js_string!("window"), window.clone(), false, ctx)?;
    window.set(js_string!("self"), window.clone(), false, ctx)?;
    window.set(js_string!("innerWidth"), 1280, false, ctx)?;
    window.set(js_string!("innerHeight"), 780, false, ctx)?;
    window.set(js_string!("devicePixelRatio"), 1, false, ctx)?;
    let _ = (location, document, local_storage, navigator);
    Ok(())
}

fn noop_fn(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::undefined())
}

fn noop_zero(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(1))
}

fn shim_set_timeout(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    if let Some(cb) = args.first().and_then(|a| a.as_callable()) {
        let _ = cb.call(&JsValue::undefined(), &[], ctx);
    }
    Ok(JsValue::from(1))
}

fn shim_match_media(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let query = args
        .get_or_undefined(0)
        .to_string(ctx)
        .map(|s| s.to_std_string_escaped())
        .unwrap_or_default();
    let matches = query.contains("min-width") || query.contains("prefers-color-scheme: light");
    let obj = ObjectInitializer::new(ctx)
        .property(js_string!("matches"), matches, Attribute::READONLY)
        .property(js_string!("media"), js_string!(query), Attribute::READONLY)
        .function(
            NativeFunction::from_fn_ptr(noop_fn),
            js_string!("addEventListener"),
            2,
        )
        .function(
            NativeFunction::from_fn_ptr(noop_fn),
            js_string!("addListener"),
            1,
        )
        .build();
    Ok(obj.into())
}

fn format_js_args(args: &[JsValue], ctx: &mut Context) -> String {
    args.iter()
        .map(|a| {
            a.to_string(ctx)
                .map(|s| s.to_std_string_escaped())
                .unwrap_or_else(|_| "<unprintable>".into())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn push_console(level: &str, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let msg = format_js_args(args, ctx);
    if let Some(rc) = ctx.get_data::<Rc<RefCell<JsHostState>>>() {
        rc.borrow_mut().console_logs.push(ConsoleEntry {
            level: level.into(),
            message: msg,
            source: "page".into(),
        });
    }
    Ok(JsValue::undefined())
}

fn console_log(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    push_console("log", args, ctx)
}

fn console_warn(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    push_console("warn", args, ctx)
}

fn console_error(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    push_console("error", args, ctx)
}

fn location_get_href(_this: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let url = ctx
        .get_data::<Rc<RefCell<JsHostState>>>()
        .map(|h| h.borrow().url.clone())
        .unwrap_or_default();
    Ok(JsValue::from(js_string!(url)))
}

fn doc_set_title(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let title = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    if let Some(rc) = ctx.get_data::<Rc<RefCell<JsHostState>>>() {
        let mut st = rc.borrow_mut();
        st.title = title.clone();
        st.mutations.push(DomMutation::SetTitle(title));
    }
    Ok(JsValue::undefined())
}

fn doc_get_title(_this: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let title = ctx
        .get_data::<Rc<RefCell<JsHostState>>>()
        .map(|h| h.borrow().title.clone())
        .unwrap_or_default();
    Ok(JsValue::from(js_string!(title)))
}

fn doc_get_element_by_id(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    let found = ctx
        .get_data::<Rc<RefCell<JsHostState>>>()
        .and_then(|rc| rc.borrow().elements_by_id.get(&id).cloned());
    match found {
        Some(e) => build_element_handle(ctx, e.ffi, &e.tag, &e.text),
        None => Ok(JsValue::null()),
    }
}

fn doc_query_selector(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let sel = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    let found = ctx.get_data::<Rc<RefCell<JsHostState>>>().and_then(|rc| {
        rc.borrow()
            .elements_by_selector
            .get(&sel)
            .and_then(|v| v.first().cloned())
    });
    match found {
        Some(e) => build_element_handle(ctx, e.ffi, &e.tag, &e.text),
        None => Ok(JsValue::null()),
    }
}

fn doc_query_selector_all(
    _this: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let sel = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    let list = ctx
        .get_data::<Rc<RefCell<JsHostState>>>()
        .and_then(|rc| rc.borrow().elements_by_selector.get(&sel).cloned())
        .unwrap_or_default();
    let arr = JsArray::new(ctx)?;
    for e in list.into_iter().take(64) {
        if let Ok(handle) = build_element_handle(ctx, e.ffi, &e.tag, &e.text) {
            let _ = arr.push(handle, ctx);
        }
    }
    Ok(arr.into())
}

fn doc_create_element(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let tag = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    build_element_handle(ctx, 0, &tag, "")
}

fn doc_append_element(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let parent_sel = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    let tag = args
        .get_or_undefined(1)
        .to_string(ctx)?
        .to_std_string_escaped();
    let text = args
        .get_or_undefined(2)
        .to_string(ctx)?
        .to_std_string_escaped();
    if let Some(rc) = ctx.get_data::<Rc<RefCell<JsHostState>>>() {
        let mut st = rc.borrow_mut();
        if let Some(parent_ffi) = st
            .elements_by_selector
            .get(&parent_sel)
            .and_then(|v| v.first().map(|e| e.ffi))
        {
            st.mutations.push(DomMutation::CreateAndAppend {
                parent_ffi,
                tag,
                text,
            });
            return Ok(JsValue::from(true));
        }
    }
    Ok(JsValue::from(false))
}

fn build_element_handle(
    ctx: &mut Context,
    ffi: u64,
    tag: &str,
    text: &str,
) -> JsResult<JsValue> {
    let style_obj = ObjectInitializer::new(ctx).build();
    let class_list = ObjectInitializer::new(ctx)
        .function(NativeFunction::from_fn_ptr(noop_fn), js_string!("add"), 1)
        .function(NativeFunction::from_fn_ptr(noop_fn), js_string!("remove"), 1)
        .function(NativeFunction::from_fn_ptr(noop_fn), js_string!("toggle"), 1)
        .function(NativeFunction::from_fn_ptr(noop_zero), js_string!("contains"), 1)
        .build();
    let obj = ObjectInitializer::new(ctx)
        .property(js_string!("__nodeKey"), ffi as f64, Attribute::READONLY)
        .property(
            js_string!("tagName"),
            js_string!(tag.to_ascii_uppercase()),
            Attribute::READONLY,
        )
        .property(js_string!("textContent"), js_string!(text), Attribute::all())
        .property(js_string!("innerText"), js_string!(text), Attribute::all())
        .property(js_string!("style"), style_obj, Attribute::all())
        .property(js_string!("classList"), class_list, Attribute::READONLY)
        .function(
            NativeFunction::from_fn_ptr(element_set_text),
            js_string!("setText"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(element_set_attribute),
            js_string!("setAttribute"),
            2,
        )
        .function(
            NativeFunction::from_fn_ptr(noop_fn),
            js_string!("addEventListener"),
            2,
        )
        .function(
            NativeFunction::from_fn_ptr(noop_fn),
            js_string!("appendChild"),
            1,
        )
        .build();
    Ok(obj.into())
}

fn element_set_text(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let text = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    if let Some(obj) = this.as_object() {
        if let Ok(key_val) = obj.get(js_string!("__nodeKey"), ctx) {
            if let Some(ffi) = key_val.as_number() {
                let id_u64 = ffi as u64;
                if id_u64 != 0 {
                    if let Some(rc) = ctx.get_data::<Rc<RefCell<JsHostState>>>() {
                        rc.borrow_mut().mutations.push(DomMutation::SetText {
                            key_ffi: id_u64,
                            text,
                        });
                    }
                }
            }
        }
    }
    Ok(JsValue::undefined())
}

fn element_set_attribute(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    let value = args
        .get_or_undefined(1)
        .to_string(ctx)?
        .to_std_string_escaped();
    if let Some(obj) = this.as_object() {
        if let Ok(key_val) = obj.get(js_string!("__nodeKey"), ctx) {
            if let Some(ffi) = key_val.as_number() {
                let id_u64 = ffi as u64;
                if id_u64 != 0 {
                    if let Some(rc) = ctx.get_data::<Rc<RefCell<JsHostState>>>() {
                        rc.borrow_mut().mutations.push(DomMutation::SetAttr {
                            key_ffi: id_u64,
                            name,
                            value,
                        });
                    }
                }
            }
        }
    }
    Ok(JsValue::undefined())
}

fn ls_get_item(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    let val = ctx
        .get_data::<Rc<RefCell<JsHostState>>>()
        .and_then(|rc| rc.borrow().local_storage.get(&key).cloned());
    match val {
        Some(v) => Ok(JsValue::from(js_string!(v))),
        None => Ok(JsValue::null()),
    }
}

fn ls_set_item(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    let val = args
        .get_or_undefined(1)
        .to_string(ctx)?
        .to_std_string_escaped();
    if let Some(rc) = ctx.get_data::<Rc<RefCell<JsHostState>>>() {
        let mut st = rc.borrow_mut();
        st.local_storage.insert(key, val);
        st.local_storage_dirty = true;
    }
    Ok(JsValue::undefined())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boa_executes_dom_bindings_console_and_enforces_loop_limit() {
        let mut doc = DomDocument::from_html_bytes(
            "https://app.terminos.dev",
            br#"<html><head><title>Initial</title></head><body><h1 id="heading">Old</h1></body></html>"#,
            900.0,
        );
        let mut js = JsRuntime::new("https://app.terminos.dev", 16 * 1024 * 1024);
        js.eval_on_document(
            r#"
            console.log("Hydrated in pure Rust Boa VM");
            document.setTitle("Updated By JS");
            const h1 = document.getElementById("heading");
            h1.setText("Rendered via Boa + Arena DOM");
            localStorage.setItem("session", "ok");
            1 + 41
            "#,
            &mut doc,
            900.0,
        )
        .unwrap();

        assert_eq!(doc.title, "Updated By JS");
        let h1_key = doc.arena.get_element_by_id("heading").unwrap();
        assert_eq!(doc.arena.text_content(h1_key), "Rendered via Boa + Arena DOM");
        assert_eq!(js.console_logs().len(), 1);
        assert_eq!(
            js.take_dirty_local_storage()
                .unwrap()
                .get("session")
                .map(String::as_str),
            Some("ok")
        );

        let loop_err = js.eval_raw("while (true) {}");
        assert!(loop_err.is_err());

        js.on_tab_blur_release();
        assert_eq!(js.bytecode_cache_bytes(), 0);
        assert_eq!(js.profiler.current_tier(), TierLevel::ColdPurged);
    }

    #[test]
    fn jit_compiler_runs_first_and_bytecode_cache_serves_fallback_hits() {
        let mut js = JsRuntime::new("https://jit.terminos.dev", 16 * 1024 * 1024);

        // Numeric loop executes natively via Tier 1 Cranelift JIT first
        let sum = js
            .eval_raw("let acc = 0; for (let i = 1; i <= 100; i++) { acc += i; } acc")
            .unwrap();
        assert_eq!(sum, "5050");
        assert_eq!(js.profiler.current_tier(), TierLevel::JitCompiled);
        assert!(js.jit.jit_hits >= 1);

        // Dynamic object/window script falls back cleanly to SHA-256 Bytecode Cache
        let dyn_script = "window.matchMedia('(min-width: 768px)').matches + ':' + navigator.language";
        let res1 = js.eval_raw(dyn_script).unwrap();
        assert_eq!(res1, "true:en-US");
        assert_eq!(js.profiler.current_tier(), TierLevel::BytecodeBaseline);
        assert_eq!(js.profiler.bytecode_cache_hits, 0);

        // Second run searches and hits cached compiled Boa Script bytecode directly
        let res2 = js.eval_raw(dyn_script).unwrap();
        assert_eq!(res2, "true:en-US");
        assert_eq!(js.profiler.bytecode_cache_hits, 1);
    }
}
