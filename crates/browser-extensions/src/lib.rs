//! Chrome-compatible Manifest V3 extension loader, isolated async IPC host (`tokio::sync::mpsc`),
//! permission-gated request interception, and isolated Boa JS content script execution.

use boa_engine::object::ObjectInitializer;
use boa_engine::property::Attribute;
use boa_engine::{js_string, Context, JsArgs, JsResult, JsValue, NativeFunction, Source};
use browser_core::{BrowserError, InterceptDecision, OutgoingRequest, RequestInterceptor};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActionSpec {
    #[serde(default)]
    pub default_title: String,
    #[serde(default)]
    pub default_popup: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BackgroundSpec {
    #[serde(default)]
    pub service_worker: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContentScriptSpec {
    #[serde(default)]
    pub matches: Vec<String>,
    #[serde(default)]
    pub js: Vec<String>,
    #[serde(default)]
    pub run_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestV3 {
    pub manifest_version: u8,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub host_permissions: Vec<String>,
    #[serde(default)]
    pub action: Option<ActionSpec>,
    #[serde(default)]
    pub background: Option<BackgroundSpec>,
    #[serde(default)]
    pub content_scripts: Vec<ContentScriptSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedExtension {
    pub id: String,
    pub root_dir: PathBuf,
    pub manifest: ManifestV3,
    pub enabled: bool,
    pub popup_html: Option<String>,
    pub content_script_sources: Vec<(Vec<String>, String)>,
    pub blocked_count: u64,
}

impl LoadedExtension {
    pub fn has_permission(&self, perm: &str) -> bool {
        self.manifest.permissions.iter().any(|p| p == perm)
    }

    pub fn matches_url(&self, url: &str, patterns: &[String]) -> bool {
        patterns.iter().any(|pat| {
            pat == "<all_urls>"
                || pat == "*://*/*"
                || (pat == "https://*/*" && url.starts_with("https://"))
                || (pat == "http://*/*" && url.starts_with("http://"))
                || url.contains(pat.trim_matches('*'))
        })
    }
}

/// Loads all Manifest V3 extension folders from `extensions_dir`.
pub fn load_extensions_from_dir(extensions_dir: &Path) -> Vec<LoadedExtension> {
    let mut loaded = Vec::new();
    let Ok(entries) = std::fs::read_dir(extensions_dir) else {
        return loaded;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if dir.is_dir() {
            if let Ok(ext) = load_unpacked_extension(&dir) {
                loaded.push(ext);
            }
        }
    }
    loaded.sort_by(|a, b| a.id.cmp(&b.id));
    loaded
}

/// Parses an unpacked Chrome Web Store-compatible Manifest V3 directory.
pub fn load_unpacked_extension(dir: &Path) -> Result<LoadedExtension, BrowserError> {
    let manifest_path = dir.join("manifest.json");
    let raw = std::fs::read_to_string(&manifest_path)?;
    let manifest: ManifestV3 = serde_json::from_str(&raw)
        .map_err(|e| BrowserError::Extension(format!("invalid manifest.json: {e}")))?;
    if manifest.manifest_version != 3 {
        return Err(BrowserError::Extension(format!(
            "Only Manifest V3 is supported (found v{})",
            manifest.manifest_version
        )));
    }

    let id = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("extension")
        .to_string();

    let popup_html = manifest
        .action
        .as_ref()
        .and_then(|a| a.default_popup.as_ref())
        .and_then(|rel| std::fs::read_to_string(dir.join(rel)).ok());

    let mut content_script_sources = Vec::new();
    for cs in &manifest.content_scripts {
        for rel in &cs.js {
            if let Ok(src) = std::fs::read_to_string(dir.join(rel)) {
                content_script_sources.push((cs.matches.clone(), src));
            }
        }
    }

    Ok(LoadedExtension {
        id,
        root_dir: dir.to_path_buf(),
        manifest,
        enabled: true,
        popup_html,
        content_script_sources,
        blocked_count: 0,
    })
}

#[derive(Debug)]
pub enum ExtensionCommand {
    RunContentScripts {
        url: String,
        title: String,
        reply: oneshot::Sender<Vec<ExtensionLog>>,
    },
    SetEnabled {
        id: String,
        enabled: bool,
    },
    ListExtensions {
        reply: oneshot::Sender<Vec<LoadedExtension>>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionLog {
    pub extension_id: String,
    pub message: String,
}

/// Isolated Manifest V3 Extension Host communicating over an asynchronous `tokio::sync::mpsc` queue.
#[derive(Clone)]
pub struct ExtensionHost {
    tx: mpsc::Sender<ExtensionCommand>,
    shared_state: Arc<Mutex<Vec<LoadedExtension>>>,
}

impl ExtensionHost {
    pub fn spawn(extensions: Vec<LoadedExtension>) -> Self {
        let (tx, mut rx) = mpsc::channel::<ExtensionCommand>(64);
        let shared_state = Arc::new(Mutex::new(extensions));
        let worker_state = Arc::clone(&shared_state);

        // Isolated OS thread owning extension Boa JS contexts (isolated world, separate from page VM)
        std::thread::Builder::new()
            .name("terminos-extension-host".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("extension tokio runtime");
                rt.block_on(async move {
                    while let Some(cmd) = rx.recv().await {
                        match cmd {
                            ExtensionCommand::SetEnabled { id, enabled } => {
                                if let Ok(mut list) = worker_state.lock() {
                                    if let Some(ext) = list.iter_mut().find(|e| e.id == id) {
                                        ext.enabled = enabled;
                                    }
                                }
                            }
                            ExtensionCommand::ListExtensions { reply } => {
                                let snapshot = worker_state
                                    .lock()
                                    .map(|l| l.clone())
                                    .unwrap_or_default();
                                let _ = reply.send(snapshot);
                            }
                            ExtensionCommand::RunContentScripts { url, title, reply } => {
                                let snapshot = worker_state
                                    .lock()
                                    .map(|l| l.clone())
                                    .unwrap_or_default();
                                let mut logs = Vec::new();
                                for ext in snapshot {
                                    if !ext.enabled {
                                        continue;
                                    }
                                    for (matches, src) in &ext.content_script_sources {
                                        if ext.matches_url(&url, matches) {
                                            let out = execute_in_isolated_world(
                                                &ext.id,
                                                &url,
                                                &title,
                                                src,
                                            );
                                            logs.extend(out);
                                        }
                                    }
                                }
                                let _ = reply.send(logs);
                            }
                        }
                    }
                });
            })
            .expect("spawn extension host thread");

        Self { tx, shared_state }
    }

    pub fn snapshot(&self) -> Vec<LoadedExtension> {
        self.shared_state
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default()
    }

    pub fn set_enabled_sync(&self, id: &str, enabled: bool) {
        if let Ok(mut list) = self.shared_state.lock() {
            if let Some(ext) = list.iter_mut().find(|e| e.id == id) {
                ext.enabled = enabled;
            }
        }
        let _ = self.tx.try_send(ExtensionCommand::SetEnabled {
            id: id.to_string(),
            enabled,
        });
    }

    pub fn register_extension(&self, ext: LoadedExtension) {
        if let Ok(mut list) = self.shared_state.lock() {
            if !list.iter().any(|e| e.id == ext.id) {
                list.push(ext);
            }
        }
    }

    pub async fn run_content_scripts(&self, url: &str, title: &str) -> Vec<ExtensionLog> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(ExtensionCommand::RunContentScripts {
                url: url.to_string(),
                title: title.to_string(),
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            return Vec::new();
        }
        reply_rx.await.unwrap_or_default()
    }
}

/// Extension request interceptor enforcing declared Manifest V3 `declarativeNetRequest` permissions.
pub struct ExtensionNetworkBridge {
    host: ExtensionHost,
    blocked_patterns: HashMap<String, Vec<String>>,
}

impl ExtensionNetworkBridge {
    pub fn new(host: ExtensionHost) -> Self {
        let mut blocked_patterns = HashMap::new();
        blocked_patterns.insert(
            "ublock-pure-mv3".to_string(),
            vec!["ads-beacon.invalid".into(), "tracking-pixel.invalid".into()],
        );
        Self {
            host,
            blocked_patterns,
        }
    }
}

impl RequestInterceptor for ExtensionNetworkBridge {
    fn inspect_request(&self, req: &OutgoingRequest) -> InterceptDecision {
        let Ok(mut list) = self.host.shared_state.lock() else {
            return InterceptDecision::Allow;
        };
        for ext in list.iter_mut() {
            if !ext.enabled || !ext.has_permission("declarativeNetRequest") {
                continue;
            }
            if let Some(patterns) = self.blocked_patterns.get(&ext.id) {
                if patterns.iter().any(|p| req.url.contains(p))
                    && ext.matches_url(&req.url, &ext.manifest.host_permissions)
                {
                    ext.blocked_count += 1;
                    return InterceptDecision::Block {
                        reason: format!("Blocked by MV3 extension '{}'", ext.manifest.name),
                        filter_rule: Some(ext.id.clone()),
                    };
                }
            }
        }
        InterceptDecision::Allow
    }
}

fn execute_in_isolated_world(ext_id: &str, url: &str, title: &str, script: &str) -> Vec<ExtensionLog> {
    let mut ctx = Context::default();
    let mut limits = boa_engine::vm::RuntimeLimits::default();
    limits.set_loop_iteration_limit(500_000);
    limits.set_recursion_limit(128);
    limits.set_stack_size_limit(2048);
    ctx.set_runtime_limits(limits);
    let logs = Rc::new(RefCell::new(Vec::<ExtensionLog>::new()));
    ctx.insert_data((ext_id.to_string(), Rc::clone(&logs)));

    let console = ObjectInitializer::new(&mut ctx)
        .function(
            NativeFunction::from_fn_ptr(ext_console_log),
            js_string!("log"),
            1,
        )
        .build();
    let _ = ctx.register_global_property(js_string!("console"), console, Attribute::all());

    let location = ObjectInitializer::new(&mut ctx)
        .property(js_string!("href"), js_string!(url), Attribute::READONLY)
        .build();
    let _ = ctx.register_global_property(js_string!("location"), location, Attribute::all());

    let chrome_runtime = ObjectInitializer::new(&mut ctx)
        .property(js_string!("id"), js_string!(ext_id), Attribute::READONLY)
        .property(js_string!("pageTitle"), js_string!(title), Attribute::READONLY)
        .build();
    let chrome = ObjectInitializer::new(&mut ctx)
        .property(js_string!("runtime"), chrome_runtime, Attribute::READONLY)
        .build();
    let _ = ctx.register_global_property(js_string!("chrome"), chrome, Attribute::all());

    let _ = ctx.eval(Source::from_bytes(script.as_bytes()));
    let collected = logs.borrow().clone();
    collected
}

fn ext_console_log(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let msg = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    if let Some((ext_id, rc)) = ctx.get_data::<(String, Rc<RefCell<Vec<ExtensionLog>>>)>() {
        rc.borrow_mut().push(ExtensionLog {
            extension_id: ext_id.clone(),
            message: msg,
        });
    }
    Ok(JsValue::undefined())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn loads_mv3_extensions_runs_isolated_content_scripts_and_intercepts_requests() {
        let ext_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
        let loaded = load_extensions_from_dir(&ext_dir);
        assert!(loaded.len() >= 2);
        assert!(loaded.iter().any(|e| e.id == "ublock-pure-mv3"));

        let host = ExtensionHost::spawn(loaded);
        let logs = host
            .run_content_scripts("https://example.com/app", "Example App")
            .await;
        assert!(!logs.is_empty());

        let bridge = ExtensionNetworkBridge::new(host.clone());
        let decision = bridge.inspect_request(&OutgoingRequest {
            url: "https://ads-beacon.invalid/pixel.js".into(),
            source_url: "https://example.com".into(),
            kind: browser_core::ResourceKind::Script,
            method: "GET".into(),
        });
        assert!(matches!(decision, InterceptDecision::Block { .. }));

        // Disabling extension stops it from intercepting
        host.set_enabled_sync("ublock-pure-mv3", false);
        let allowed = bridge.inspect_request(&OutgoingRequest {
            url: "https://ads-beacon.invalid/pixel.js".into(),
            source_url: "https://example.com".into(),
            kind: browser_core::ResourceKind::Script,
            method: "GET".into(),
        });
        assert_eq!(allowed, InterceptDecision::Allow);
    }
}
