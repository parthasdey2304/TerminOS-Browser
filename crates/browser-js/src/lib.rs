//! Pure-Rust bytecode JS runtime (`boa_engine 0.22`), `ExecutionTier` profiling,
//! DOM/console/localStorage bindings, strict per-tab limits, and aggressive GC.

use boa_engine::object::ObjectInitializer;
use boa_engine::property::Attribute;
use boa_engine::vm::RuntimeLimits;
use boa_engine::{js_string, Context, JsArgs, JsResult, JsValue, NativeFunction, Source};
use browser_core::{BrowserError, ExecutionTier, TierLevel};
use browser_dom::{DomDocument, NodeKey};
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

#[derive(Debug, Default)]
pub struct JsHostState {
    pub url: String,
    pub title: String,
    pub console_logs: Vec<ConsoleEntry>,
    pub local_storage: BTreeMap<String, String>,
    pub local_storage_dirty: bool,
    /// Lightweight node lookup table synced before eval for fast DOM bindings.
    pub elements_by_id: HashMap<String, (u64, String, String, HashMap<String, String>)>,
    pub elements_by_selector: HashMap<String, (u64, String, String, HashMap<String, String>)>,
    pub mutations: Vec<DomMutation>,
}

/// Profiles JS execution hotness for selective future promotion while keeping baseline memory minimal.
#[derive(Debug, Clone)]
pub struct HybridTierProfiler {
    pub tier: TierLevel,
    pub call_counts: HashMap<String, u32>,
    pub hot_threshold: u32,
    pub heap_limit_bytes: usize,
    pub cached_bytecode_bytes: usize,
    pub estimated_heap_bytes: usize,
}

impl Default for HybridTierProfiler {
    fn default() -> Self {
        Self {
            tier: TierLevel::BytecodeBaseline,
            call_counts: HashMap::new(),
            hot_threshold: 16,
            heap_limit_bytes: 16 * 1024 * 1024,
            cached_bytecode_bytes: 0,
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
        if *count >= self.hot_threshold {
            self.tier = TierLevel::HotProfiled;
        }
        self.tier
    }

    fn release_cold_caches(&mut self) -> usize {
        let freed = self.cached_bytecode_bytes;
        self.cached_bytecode_bytes = 0;
        self.call_counts.clear();
        self.tier = TierLevel::ColdPurged;
        freed
    }

    fn heap_limit_bytes(&self) -> usize {
        self.heap_limit_bytes
    }

    fn estimated_heap_bytes(&self) -> usize {
        self.estimated_heap_bytes + self.cached_bytecode_bytes
    }
}

/// Isolated per-tab `boa_engine` bytecode JS runtime with strict limits & aggressive GC.
pub struct JsRuntime {
    context: Context,
    host: Rc<RefCell<JsHostState>>,
    pub profiler: HybridTierProfiler,
    cached_scripts: Vec<String>,
}

impl JsRuntime {
    pub fn new(url: impl Into<String>, heap_limit_bytes: usize) -> Self {
        let url_str = url.into();
        let mut context = Context::default();

        // Enforce strict per-tab execution & stack limits to stop runaway scripts/memory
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
            profiler: HybridTierProfiler {
                heap_limit_bytes,
                ..Default::default()
            },
            cached_scripts: Vec::new(),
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

    /// Evaluates JS against a live `DomDocument`, applying DOM mutations back into the SlotMap arena.
    pub fn eval_on_document(
        &mut self,
        script: &str,
        doc: &mut DomDocument,
        viewport_width: f32,
    ) -> Result<String, BrowserError> {
        // Sync DOM lookup snapshot into host bridge before executing JS
        {
            let mut st = self.host.borrow_mut();
            st.url = doc.url.clone();
            st.title = doc.title.clone();
            st.elements_by_id.clear();
            st.elements_by_selector.clear();
            st.mutations.clear();

            for key in doc.arena.preorder_elements() {
                let tag = doc.arena.tag_name(key).unwrap_or("div").to_string();
                let text = doc.arena.text_content(key);
                let ffi = slotmap::Key::data(&key).as_ffi();
                let mut attrs_map = HashMap::new();
                if let Some(browser_dom::NodeKind::Element(el)) =
                    doc.arena.nodes.get(key).map(|n| &n.kind)
                {
                    for a in &el.attrs {
                        let k = doc.arena.interner.resolve(&a.name).to_string();
                        attrs_map.insert(k, a.value.clone());
                    }
                    if let Some(id) = &el.id_attr {
                        st.elements_by_id.insert(
                            id.clone(),
                            (ffi, tag.clone(), text.clone(), attrs_map.clone()),
                        );
                        st.elements_by_selector.insert(
                            format!("#{id}"),
                            (ffi, tag.clone(), text.clone(), attrs_map.clone()),
                        );
                    }
                    for cls_spur in &el.classes {
                        let cls = doc.arena.interner.resolve(cls_spur);
                        st.elements_by_selector
                            .entry(format!(".{cls}"))
                            .or_insert_with(|| (ffi, tag.clone(), text.clone(), attrs_map.clone()));
                    }
                }
                st.elements_by_selector
                    .entry(tag.clone())
                    .or_insert((ffi, tag, text, attrs_map));
            }
        }

        let res = self.eval_raw(script)?;

        // Drain DOM mutations back into SlotMap arena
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
        if mutated {
            doc.relayout(viewport_width);
        }

        Ok(res)
    }

    pub fn eval_raw(&mut self, script: &str) -> Result<String, BrowserError> {
        self.profiler.record_call("<eval>");
        self.cached_scripts.push(script.to_string());
        self.profiler.cached_bytecode_bytes += script.len().saturating_mul(2);

        if self.profiler.estimated_heap_bytes() > self.profiler.heap_limit_bytes() {
            self.aggressive_gc();
        }

        let result = self
            .context
            .eval(Source::from_bytes(script.as_bytes()))
            .map_err(|e| {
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
            .max(256 * 1024 + self.cached_scripts.iter().map(String::len).sum::<usize>());

        let rendered = result
            .to_string(&mut self.context)
            .map(|s| s.to_std_string_escaped())
            .unwrap_or_else(|_| "undefined".into());
        Ok(rendered)
    }

    /// Triggers aggressive Boa GC and purges cached script/bytecode metadata when a tab blurs.
    pub fn on_tab_blur_release(&mut self) -> usize {
        let mut freed = self.profiler.release_cold_caches();
        freed += self
            .cached_scripts
            .iter()
            .map(String::capacity)
            .sum::<usize>();
        self.cached_scripts.clear();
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
        self.profiler.cached_bytecode_bytes
    }
}

fn install_browser_globals(ctx: &mut Context) -> JsResult<()> {
    // console.{log, warn, error}
    let console = ObjectInitializer::new(ctx)
        .function(
            NativeFunction::from_fn_ptr(console_log),
            js_string!("log"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(console_warn),
            js_string!("warn"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(console_error),
            js_string!("error"),
            1,
        )
        .build();
    ctx.register_global_property(js_string!("console"), console, Attribute::all())?;

    // location.href
    let location = ObjectInitializer::new(ctx)
        .function(
            NativeFunction::from_fn_ptr(location_get_href),
            js_string!("toString"),
            0,
        )
        .property(js_string!("href"), js_string!("terminos://home"), Attribute::all())
        .build();
    ctx.register_global_property(js_string!("location"), location, Attribute::all())?;

    // document.{getElementById, querySelector, setTitle, getTitle}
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
        .build();
    ctx.register_global_property(js_string!("document"), document, Attribute::all())?;

    // localStorage.{getItem, setItem}
    let local_storage = ObjectInitializer::new(ctx)
        .function(
            NativeFunction::from_fn_ptr(ls_get_item),
            js_string!("getItem"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(ls_set_item),
            js_string!("setItem"),
            2,
        )
        .build();
    ctx.register_global_property(js_string!("localStorage"), local_storage, Attribute::all())?;

    Ok(())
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
    let title = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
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
    let id = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    let found = ctx
        .get_data::<Rc<RefCell<JsHostState>>>()
        .and_then(|rc| rc.borrow().elements_by_id.get(&id).cloned());
    match found {
        Some((ffi, tag, text, _attrs)) => build_element_handle(ctx, ffi, &tag, &text),
        None => Ok(JsValue::null()),
    }
}

fn doc_query_selector(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let sel = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    let found = ctx
        .get_data::<Rc<RefCell<JsHostState>>>()
        .and_then(|rc| rc.borrow().elements_by_selector.get(&sel).cloned());
    match found {
        Some((ffi, tag, text, _attrs)) => build_element_handle(ctx, ffi, &tag, &text),
        None => Ok(JsValue::null()),
    }
}

fn doc_append_element(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let parent_sel = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    let tag = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
    let text = args.get_or_undefined(2).to_string(ctx)?.to_std_string_escaped();
    if let Some(rc) = ctx.get_data::<Rc<RefCell<JsHostState>>>() {
        let mut st = rc.borrow_mut();
        if let Some((parent_ffi, _, _, _)) = st.elements_by_selector.get(&parent_sel).cloned() {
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
    let obj = ObjectInitializer::new(ctx)
        .property(js_string!("__nodeKey"), ffi as f64, Attribute::READONLY)
        .property(js_string!("tagName"), js_string!(tag.to_ascii_uppercase()), Attribute::READONLY)
        .property(js_string!("textContent"), js_string!(text), Attribute::all())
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
        .build();
    Ok(obj.into())
}

fn element_set_text(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let text = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    if let Some(obj) = this.as_object() {
        if let Ok(key_val) = obj.get(js_string!("__nodeKey"), ctx) {
            if let Some(ffi) = key_val.as_number() {
                if let Some(rc) = ctx.get_data::<Rc<RefCell<JsHostState>>>() {
                    rc.borrow_mut().mutations.push(DomMutation::SetText {
                        key_ffi: ffi as u64,
                        text,
                    });
                }
            }
        }
    }
    Ok(JsValue::undefined())
}

fn element_set_attribute(this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    let value = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
    if let Some(obj) = this.as_object() {
        if let Ok(key_val) = obj.get(js_string!("__nodeKey"), ctx) {
            if let Some(ffi) = key_val.as_number() {
                if let Some(rc) = ctx.get_data::<Rc<RefCell<JsHostState>>>() {
                    rc.borrow_mut().mutations.push(DomMutation::SetAttr {
                        key_ffi: ffi as u64,
                        name,
                        value,
                    });
                }
            }
        }
    }
    Ok(JsValue::undefined())
}

fn ls_get_item(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    let val = ctx
        .get_data::<Rc<RefCell<JsHostState>>>()
        .and_then(|rc| rc.borrow().local_storage.get(&key).cloned());
    match val {
        Some(v) => Ok(JsValue::from(js_string!(v))),
        None => Ok(JsValue::null()),
    }
}

fn ls_set_item(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    let val = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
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
            js.take_dirty_local_storage().unwrap().get("session").map(String::as_str),
            Some("ok")
        );

        // Verify infinite loop protection stops runaway script cleanly
        let loop_err = js.eval_raw("while (true) {}");
        assert!(loop_err.is_err());

        // Verify blur releases bytecode caches
        js.on_tab_blur_release();
        assert_eq!(js.bytecode_cache_bytes(), 0);
        assert_eq!(js.profiler.current_tier(), TierLevel::ColdPurged);
    }
}
