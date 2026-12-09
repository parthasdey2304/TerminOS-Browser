//! Frameless ultra-clean 2-row consumer TerminOS Browser UI wired to pure-Rust
//! Net/AdBlock, SlotMap Arena DOM/Taffy, Boa JS, Tab Hibernation, Biometric Vault,
//! CDP DevTools, Manifest V3 Extension Host, and live TerminOS Agent Bridge.

pub mod icons;
pub mod orbital3d;
pub mod svg_paint;
pub mod theme;

use browser_core::{
    BiometricGate, BiometricOutcome, BrowserPaths, BrowserTelemetry, Origin, OutgoingRequest,
    ResourceKind, TabId,
};
use browser_devtools::{CdpDispatcher, CdpRequest, DevToolsTab};
use browser_dom::{DetectedLoginForm, DomDocument, PaintKind, TerminalPageSnapshot};
use browser_extensions::{
    load_extensions_from_dir, load_unpacked_extension, ExtensionHost, ExtensionNetworkBridge,
    LoadedExtension,
};
use browser_js::JsRuntime;
use browser_net::NetworkPipeline;
use browser_tabs::{TabLifecycleState, TabManager};
use browser_vault::{PasswordVault, PlatformBiometricGate, VaultCredential};
use egui::{
    Align, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Pos2, Rect, RichText,
    ScrollArea, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, UiBuilder, Vec2,
    ViewportBuilder, ViewportCommand,
};
use icons::{paint_icon, vector_icon_button, VectorIcon};
use orbital3d::OrbitalScene3D;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{mpsc, Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OmniboxMode {
    Web,
    AskAi,
}

/// Commands dispatched from external `terminos` CLI/subagents to the live browser window.
#[derive(Debug)]
pub enum AgentUiCommand {
    Navigate {
        url: String,
        reply: mpsc::Sender<Value>,
    },
    Back {
        reply: mpsc::Sender<Value>,
    },
    Forward {
        reply: mpsc::Sender<Value>,
    },
    Reload {
        reply: mpsc::Sender<Value>,
    },
    GetDomSnapshot {
        reply: mpsc::Sender<Result<TerminalPageSnapshot, String>>,
    },
    Click {
        target: String,
        reply: mpsc::Sender<Value>,
    },
    TypeText {
        node_key_or_hint: String,
        text: String,
        reply: mpsc::Sender<Value>,
    },
    EvalJs {
        expression: String,
        reply: mpsc::Sender<Value>,
    },
    ListTabs {
        reply: mpsc::Sender<Vec<AgentTabInfo>>,
    },
    NewTab {
        url: String,
        activate: bool,
        reply: mpsc::Sender<Value>,
    },
    SwitchTab {
        tab_id: u64,
        reply: mpsc::Sender<Value>,
    },
    HibernateInactive {
        reply: mpsc::Sender<Value>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTabInfo {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub state: String,
    pub ram_mb: f64,
    pub active: bool,
}

enum FetchResultMsg {
    PreparedDocument {
        tab_id: TabId,
        url: String,
        doc: Box<DomDocument>,
        external_scripts: Vec<String>,
        css_count: usize,
        from_cache: bool,
    },
    Image {
        url: String,
        rgba: Vec<u8>,
        width: usize,
        height: usize,
    },
    Error {
        tab_id: TabId,
        url: String,
        message: String,
    },
}

pub struct TerminOsApp {
    pub paths: BrowserPaths,
    pub tabs: TabManager,
    pub net: Arc<NetworkPipeline>,
    pub tokio_rt: Arc<tokio::runtime::Runtime>,
    pub vault: Option<PasswordVault>,
    pub biometric_gate: PlatformBiometricGate,
    pub ext_host: ExtensionHost,
    pub extensions_cache: Vec<LoadedExtension>,
    pub selected_ext_popup_id: Option<String>,
    pub load_unpacked_path: String,
    pub omnibox_text: String,
    pub omnibox_mode: OmniboxMode,
    pub ai_prompt_text: String,
    pub show_extensions_popup: bool,
    pub show_devtools: bool,
    pub show_vault_modal: bool,
    pub vault_new_origin: String,
    pub vault_new_user: String,
    pub vault_new_pass: String,
    pub devtools_tab: DevToolsTab,
    pub devtools_console_input: String,
    pub devtools_selected_node: Option<String>,
    pub bookmarked_urls: Vec<String>,
    pub input_buffers: HashMap<String, String>,
    pub image_textures: HashMap<String, TextureHandle>,
    pub svg_textures: HashMap<u64, TextureHandle>,
    pub requested_subresources: HashSet<String>,
    pub last_viewport_width: f32,
    fetch_tx: mpsc::Sender<FetchResultMsg>,
    fetch_rx: mpsc::Receiver<FetchResultMsg>,
    agent_rx: Option<mpsc::Receiver<AgentUiCommand>>,
    egui_ctx: egui::Context,
    pub orbital_scene: OrbitalScene3D,
    pub hero_texture: Option<TextureHandle>,
    pub icon_texture: Option<TextureHandle>,
    pub banner_texture: Option<TextureHandle>,
    pub is_maximized: bool,
    pub status_toast: Option<String>,
    pub benchmark_summary: Option<String>,
    pub telemetry: BrowserTelemetry,
    pub last_telemetry_refresh: std::time::Instant,
}

impl TerminOsApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        paths: BrowserPaths,
        initial_url: Option<String>,
        agent_rx: Option<mpsc::Receiver<AgentUiCommand>>,
    ) -> Self {
        theme::apply_terminos_theme(&cc.egui_ctx);
        let _ = paths.ensure_dirs();

        let tokio_rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime"),
        );

        let loaded_exts = load_extensions_from_dir(&paths.extensions_dir);
        let ext_host = ExtensionHost::spawn(loaded_exts.clone());
        let net = Arc::new(NetworkPipeline::new(&paths).expect("init network pipeline"));
        net.add_interceptor(Arc::new(ExtensionNetworkBridge::new(ext_host.clone())));

        let vault = PasswordVault::open(&paths.vault_db, true).ok();

        let bookmarked_urls = net
            .store
            .list_bookmarks()
            .unwrap_or_default()
            .into_iter()
            .map(|(u, _)| u)
            .collect();

        let mut tabs = TabManager::new(paths.hibernation_dir.clone());
        let _t2 = tabs.open_tab("https://app.terminos.dev/login", "Login Studio", false);
        if let Some(t) = tabs.tabs.iter_mut().find(|t| t.id == _t2) {
            t.load_html("https://app.terminos.dev/login", LOGIN_DEMO_HTML.as_bytes(), 1280.0);
        }
        let t3 = tabs.open_tab("https://github.com", "GitHub", false);
        if let Some(tab) = tabs.tabs.iter_mut().find(|t| t.id == t3) {
            let _ = tab.hibernate(&paths.hibernation_dir);
        }

        let hero_texture = load_texture_from_path(
            &cc.egui_ctx,
            "terminos_comet_hero",
            &paths.assets_dir.join("terminos_comet_hero.jpg"),
        );
        let icon_texture = load_texture_from_path(
            &cc.egui_ctx,
            "terminos_app_icon",
            &paths.assets_dir.join("terminos_app_icon.jpg"),
        );
        let banner_texture = load_texture_from_path(
            &cc.egui_ctx,
            "terminos_installer_banner",
            &paths.assets_dir.join("terminos_installer_banner.jpg"),
        );

        let (fetch_tx, fetch_rx) = mpsc::channel();
        let telemetry = tabs.telemetry(net.blocked_count(), net.cache_hits(), net.network_fetches());

        let mut app = Self {
            paths,
            tabs,
            net,
            tokio_rt,
            vault,
            biometric_gate: PlatformBiometricGate {
                allow_unavailable_fallback: false,
            },
            ext_host,
            extensions_cache: loaded_exts,
            selected_ext_popup_id: None,
            load_unpacked_path: String::new(),
            omnibox_text: "terminos://home".into(),
            omnibox_mode: OmniboxMode::AskAi,
            ai_prompt_text: String::new(),
            show_extensions_popup: false,
            show_devtools: false,
            show_vault_modal: false,
            vault_new_origin: "https://".into(),
            vault_new_user: String::new(),
            vault_new_pass: String::new(),
            devtools_tab: DevToolsTab::DomAndStyles,
            devtools_console_input: String::new(),
            devtools_selected_node: None,
            bookmarked_urls,
            input_buffers: HashMap::new(),
            image_textures: HashMap::new(),
            svg_textures: HashMap::new(),
            requested_subresources: HashSet::new(),
            last_viewport_width: 1280.0,
            fetch_tx,
            fetch_rx,
            agent_rx,
            egui_ctx: cc.egui_ctx.clone(),
            orbital_scene: OrbitalScene3D::default(),
            hero_texture,
            icon_texture,
            banner_texture,
            is_maximized: false,
            status_toast: None,
            benchmark_summary: None,
            telemetry,
            last_telemetry_refresh: std::time::Instant::now(),
        };

        if let Some(url) = initial_url {
            if !url.trim().is_empty() && url.trim() != "terminos://home" {
                app.navigate_active_to(url.trim());
            }
        }
        app
    }

    pub fn launch(paths: BrowserPaths) -> eframe::Result<()> {
        Self::launch_with_bridge(paths, None, None)
    }

    pub fn launch_with_bridge(
        paths: BrowserPaths,
        initial_url: Option<String>,
        agent_rx: Option<mpsc::Receiver<AgentUiCommand>>,
    ) -> eframe::Result<()> {
        let icon = load_window_icon(&paths.assets_dir.join("terminos_app_icon.jpg"));
        let mut viewport = ViewportBuilder::default()
            .with_title("TerminOS Browser")
            .with_decorations(false)
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([920.0, 580.0]);
        if let Some(icon_data) = icon {
            viewport = viewport.with_icon(std::sync::Arc::new(icon_data));
        }
        let options = eframe::NativeOptions {
            viewport,
            ..Default::default()
        };
        eframe::run_native(
            "TerminOS Browser",
            options,
            Box::new(move |cc| {
                Ok(Box::new(TerminOsApp::new(
                    cc,
                    paths,
                    initial_url,
                    agent_rx,
                )))
            }),
        )
    }

    fn navigate_active_to(&mut self, target: &str) {
        let normalized = normalize_target(target, self.omnibox_mode);
        let title = derive_title(&normalized);
        let active_id = self.tabs.active_tab;

        if let Some(active) = self.tabs.active_mut() {
            active.url = normalized.clone();
            active.title = title;
            if active.history_index + 1 < active.history.len() {
                active.history.truncate(active.history_index + 1);
            }
            if active.history.last() != Some(&normalized) {
                active.history.push(normalized.clone());
            }
            active.history_index = active.history.len().saturating_sub(1);
            active.last_active = std::time::Instant::now();
            active.state = TabLifecycleState::Active;
        }
        self.omnibox_text = normalized.clone();
        self.load_url_into_tab(active_id, &normalized);
    }

    fn load_url_into_tab(&mut self, tab_id: TabId, normalized: &str) {
        let vp_w = self.last_viewport_width.max(720.0);

        if normalized == "terminos://login-demo" || normalized == "https://app.terminos.dev/login" {
            if let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.load_html(normalized, LOGIN_DEMO_HTML.as_bytes(), vp_w);
            }
            self.run_extensions_for_active();
            return;
        }

        if normalized == "terminos://benchmark" {
            self.run_live_25_tab_benchmark();
            return;
        }

        if normalized.starts_with("terminos://ai") {
            let query = normalized
                .split("q=")
                .nth(1)
                .unwrap_or("TerminOS Engine")
                .replace('+', " ");
            let html = build_ai_briefing_html(&query, &self.telemetry);
            if let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.load_html(normalized, html.as_bytes(), vp_w);
            }
            return;
        }

        if normalized == "terminos://home" {
            return;
        }

        let url_clone = normalized.to_string();
        self.status_toast = Some(format!("Loading {url_clone}..."));
        let req = OutgoingRequest {
            url: url_clone.clone(),
            source_url: "terminos://home".into(),
            kind: ResourceKind::Document,
            method: "GET".into(),
        };
        Self::spawn_http_document_task(
            Arc::clone(&self.net),
            &self.tokio_rt,
            self.fetch_tx.clone(),
            self.egui_ctx.clone(),
            tab_id,
            vp_w,
            req,
            None,
            Vec::new(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_http_document_task(
        net: Arc<NetworkPipeline>,
        tokio_rt: &tokio::runtime::Runtime,
        tx: mpsc::Sender<FetchResultMsg>,
        ctx_wake: egui::Context,
        tab_id: TabId,
        vp_w: f32,
        req: OutgoingRequest,
        req_body: Option<Vec<u8>>,
        extra_headers: Vec<(String, String)>,
    ) {
        let fallback_url = req.url.clone();
        let bypass_cache = !req.method.eq_ignore_ascii_case("GET") || req_body.is_some();
        tokio_rt.spawn(async move {
            let doc_resp = match net
                .fetch_with_body(req, bypass_cache, req_body, extra_headers)
                .await
            {
                Ok(d) => d,
                Err(err) => {
                    let _ = tx.send(FetchResultMsg::Error {
                        tab_id,
                        url: fallback_url,
                        message: err.to_string(),
                    });
                    ctx_wake.request_repaint();
                    return;
                }
            };

            let final_url = doc_resp.url.clone();
            let from_cache = doc_resp.from_cache;
            let mut dom_doc = DomDocument::from_html_bytes(&final_url, &doc_resp.body, vp_w);

            // Fetch external CSS stylesheets and external <script src="..."> concurrently in parallel
            let mut css_set = tokio::task::JoinSet::new();
            for href in dom_doc.stylesheet_urls.iter().take(14) {
                let resolved = resolve_href(&final_url, href);
                let net_c = Arc::clone(&net);
                let src_u = final_url.clone();
                css_set.spawn(async move {
                    let req = OutgoingRequest {
                        url: resolved,
                        source_url: src_u,
                        kind: ResourceKind::Stylesheet,
                        method: "GET".into(),
                    };
                    net_c
                        .fetch(req, false)
                        .await
                        .ok()
                        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
                });
            }

            let mut js_set = tokio::task::JoinSet::new();
            for src in dom_doc.script_urls.iter().take(10) {
                let resolved = resolve_href(&final_url, src);
                let net_c = Arc::clone(&net);
                let src_u = final_url.clone();
                js_set.spawn(async move {
                    let req = OutgoingRequest {
                        url: resolved,
                        source_url: src_u,
                        kind: ResourceKind::Script,
                        method: "GET".into(),
                    };
                    net_c
                        .fetch(req, false)
                        .await
                        .ok()
                        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
                });
            }

            let mut css_texts = Vec::new();
            while let Some(res) = css_set.join_next().await {
                if let Ok(Some(css)) = res {
                    css_texts.push(css);
                }
            }
            let css_count = css_texts.len();
            if !css_texts.is_empty() {
                dom_doc.apply_external_stylesheets(&css_texts, vp_w);
            }

            let mut external_scripts = Vec::new();
            while let Some(res) = js_set.join_next().await {
                if let Ok(Some(js_code)) = res {
                    external_scripts.push(js_code);
                }
            }

            let img_srcs: Vec<String> = dom_doc.image_urls.iter().take(16).cloned().collect();
            let _ = tx.send(FetchResultMsg::PreparedDocument {
                tab_id,
                url: final_url.clone(),
                doc: Box::new(dom_doc),
                external_scripts,
                css_count,
                from_cache,
            });
            ctx_wake.request_repaint();

            // Fetch and decode images concurrently after document is already ready to display
            let mut img_set = tokio::task::JoinSet::new();
            for src in img_srcs {
                let resolved = resolve_href(&final_url, &src);
                let net_c = Arc::clone(&net);
                let src_u = final_url.clone();
                img_set.spawn(async move {
                    let req = OutgoingRequest {
                        url: resolved.clone(),
                        source_url: src_u,
                        kind: ResourceKind::Image,
                        method: "GET".into(),
                    };
                    let resp = net_c.fetch(req, false).await.ok()?;
                    let dyn_img = image::load_from_memory(&resp.body).ok()?;
                    let resized = dyn_img.thumbnail(640, 480).to_rgba8();
                    let w = resized.width() as usize;
                    let h = resized.height() as usize;
                    Some((resolved, resized.into_raw(), w, h))
                });
            }
            while let Some(res) = img_set.join_next().await {
                if let Ok(Some((img_url, rgba, width, height))) = res {
                    let _ = tx.send(FetchResultMsg::Image {
                        url: img_url,
                        rgba,
                        width,
                        height,
                    });
                    ctx_wake.request_repaint();
                }
            }
        });
    }

    fn submit_form_to_backend(
        &mut self,
        current_url: &str,
        form_key: Option<String>,
        raw_action: &str,
        raw_method: &str,
    ) {
        let active_id = self.tabs.active_tab;
        let vp_w = self.last_viewport_width.max(720.0);
        let mut pairs: Vec<(String, String)> = Vec::new();

        if let Some(tab) = self.tabs.active() {
            if let Some(doc) = &tab.dom {
                for h in &doc.hidden_form_inputs {
                    if form_key.is_none() || h.form_key == form_key {
                        pairs.push((h.name.clone(), h.value.clone()));
                    }
                }
                for b in &doc.layout_boxes {
                    if let PaintKind::Input {
                        name,
                        form_key: inp_fk,
                        value,
                        ..
                    } = &b.kind
                    {
                        if !name.is_empty() && (form_key.is_none() || *inp_fk == form_key) {
                            let val = self
                                .input_buffers
                                .get(&b.node_key)
                                .cloned()
                                .unwrap_or_else(|| value.clone());
                            pairs.push((name.clone(), val));
                        }
                    }
                }
            }
        }

        let target_action = if raw_action.trim().is_empty() {
            current_url.to_string()
        } else {
            resolve_href(current_url, raw_action)
        };

        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &pairs {
            ser.append_pair(k, v);
        }
        let encoded = ser.finish();
        let method_upper = if raw_method.eq_ignore_ascii_case("post") {
            "POST".to_string()
        } else {
            "GET".to_string()
        };

        if target_action.starts_with("terminos://") {
            self.navigate_active_to(&target_action);
            return;
        }

        if method_upper == "POST" {
            self.status_toast = Some(format!("Submitting POST -> {target_action}..."));
            let origin_hdr = url::Url::parse(current_url)
                .ok()
                .map(|u| {
                    format!(
                        "{}://{}",
                        u.scheme(),
                        u.host_str().unwrap_or("")
                    )
                })
                .unwrap_or_default();
            let mut headers = vec![
                (
                    "Content-Type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                ),
                ("Referer".to_string(), current_url.to_string()),
            ];
            if !origin_hdr.is_empty() {
                headers.push(("Origin".to_string(), origin_hdr));
            }
            let req = OutgoingRequest {
                url: target_action.clone(),
                source_url: current_url.to_string(),
                kind: ResourceKind::Document,
                method: "POST".into(),
            };
            self.input_buffers.clear();
            Self::spawn_http_document_task(
                Arc::clone(&self.net),
                &self.tokio_rt,
                self.fetch_tx.clone(),
                self.egui_ctx.clone(),
                active_id,
                vp_w,
                req,
                Some(encoded.into_bytes()),
                headers,
            );
        } else {
            let get_url = if encoded.is_empty() {
                target_action
            } else if target_action.contains('?') {
                format!("{target_action}&{encoded}")
            } else {
                format!("{target_action}?{encoded}")
            };
            self.input_buffers.clear();
            self.navigate_active_to(&get_url);
        }
    }

    fn navigate_history_step(&mut self, delta: isize) {
        let mut load_pair: Option<(TabId, String)> = None;
        if let Some(tab) = self.tabs.active_mut() {
            let next_idx = tab.history_index as isize + delta;
            if next_idx >= 0 && (next_idx as usize) < tab.history.len() {
                tab.history_index = next_idx as usize;
                let u = tab.history[tab.history_index].clone();
                tab.url = u.clone();
                tab.title = derive_title(&u);
                self.omnibox_text = u.clone();
                load_pair = Some((tab.id, u));
            }
        }
        if let Some((tab_id, u)) = load_pair {
            self.load_url_into_tab(tab_id, &u);
        }
    }

    fn reload_active_tab(&mut self) {
        let pair = self
            .tabs
            .active()
            .map(|t| (t.id, t.url.clone()))
            .unwrap_or((self.tabs.active_tab, "terminos://home".into()));
        self.load_url_into_tab(pair.0, &pair.1);
    }

    fn switch_and_wake_tab(&mut self, id: TabId) {
        self.tabs.switch_to(id);
        let needs_load = self.tabs.active().map(|t| {
            let empty_dom = t
                .dom
                .as_ref()
                .is_none_or(|d| d.layout_boxes.is_empty() && t.url != "terminos://home");
            (t.id, t.url.clone(), empty_dom)
        });
        if let Some((tid, url, reload)) = needs_load {
            self.omnibox_text = url.clone();
            if reload {
                self.load_url_into_tab(tid, &url);
            }
        }
    }

    fn poll_network_results(&mut self, ctx: &egui::Context) {
        let vp_w = self.last_viewport_width.max(720.0);

        while let Ok(msg) = self.fetch_rx.try_recv() {
            match msg {
                FetchResultMsg::PreparedDocument {
                    tab_id,
                    url,
                    mut doc,
                    external_scripts,
                    css_count,
                    from_cache,
                } => {
                    let mut js = JsRuntime::new(&url, 16 * 1024 * 1024);
                    if let Ok(origin) = Origin::from_url(&url) {
                        if let Ok(kv) = self.net.store.get_local_storage(&origin) {
                            js.set_local_storage(kv);
                        }
                    }

                    // Run inline scripts + fetched external scripts (JIT first -> Bytecode Cache)
                    let mut all_scripts = doc.inline_scripts.clone();
                    all_scripts.extend(external_scripts);
                    let script_count = all_scripts.len();
                    js.eval_batch_on_document(&all_scripts, &mut doc, vp_w);

                    if let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let prev_url = tab.url.clone();
                        tab.load_prepared_document(*doc, Some(js));
                        if tab.id == self.tabs.active_tab {
                            self.omnibox_text = url.clone();
                            if prev_url != url && tab.history.last() != Some(&url) {
                                tab.history.push(url.clone());
                                tab.history_index = tab.history.len().saturating_sub(1);
                            }
                        }
                    }

                    let src_lbl = if from_cache { "cache" } else { "network" };
                    self.status_toast = Some(format!(
                        "Loaded {url} ({src_lbl}) · {css_count} CSS sheets · {script_count} JS scripts"
                    ));
                    self.run_extensions_for_active();
                }
                FetchResultMsg::Image {
                    url,
                    rgba,
                    width,
                    height,
                } => {
                    if width > 0 && height > 0 && rgba.len() == width * height * 4 {
                        let color_img = egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                        let tex = ctx.load_texture(format!("img:{url}"), color_img, TextureOptions::LINEAR);
                        self.image_textures.insert(url, tex);
                    }
                }
                FetchResultMsg::Error {
                    tab_id,
                    url,
                    message,
                } => {
                    let err_html = format!(
                        "<html><head><title>Navigation Notice</title></head><body><h1>{}</h1><p>{}</p></body></html>",
                        escape_html(&url),
                        escape_html(&message)
                    );
                    if let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.load_html(&url, err_html.as_bytes(), vp_w);
                    }
                    self.status_toast = Some(message);
                }
            }
        }
    }

    fn poll_agent_commands(&mut self) {
        let cmds: Vec<AgentUiCommand> = match &self.agent_rx {
            Some(rx) => rx.try_iter().collect(),
            None => return,
        };
        for cmd in cmds {
            match cmd {
                AgentUiCommand::Navigate { url, reply } => {
                    self.navigate_active_to(&url);
                    let _ = reply.send(json!({
                        "ok": true,
                        "url": self.tabs.active().map(|t| t.url.clone()).unwrap_or(url)
                    }));
                }
                AgentUiCommand::Back { reply } => {
                    self.navigate_history_step(-1);
                    let _ = reply.send(json!({
                        "ok": true,
                        "url": self.tabs.active().map(|t| t.url.clone()).unwrap_or_default()
                    }));
                }
                AgentUiCommand::Forward { reply } => {
                    self.navigate_history_step(1);
                    let _ = reply.send(json!({
                        "ok": true,
                        "url": self.tabs.active().map(|t| t.url.clone()).unwrap_or_default()
                    }));
                }
                AgentUiCommand::Reload { reply } => {
                    self.reload_active_tab();
                    let _ = reply.send(json!({ "ok": true }));
                }
                AgentUiCommand::GetDomSnapshot { reply } => {
                    let res = if let Some(tab) = self.tabs.active() {
                        if let Some(doc) = &tab.dom {
                            Ok(doc.to_terminal_snapshot())
                        } else {
                            Ok(TerminalPageSnapshot {
                                url: tab.url.clone(),
                                title: tab.title.clone(),
                                text_lines: vec!["TerminOS Browser Home".into()],
                                links: vec![],
                                inputs: vec![],
                                buttons: vec![],
                            })
                        }
                    } else {
                        Err("No active tab".into())
                    };
                    let _ = reply.send(res);
                }
                AgentUiCommand::Click { target, reply } => {
                    let mut clicked_url: Option<String> = None;
                    let mut submit_btn: Option<(String, Option<String>, String, String)> = None;
                    if let Some(tab) = self.tabs.active() {
                        if let Some(doc) = &tab.dom {
                            let snap = doc.to_terminal_snapshot();
                            if let Ok(idx) = target.trim().parse::<usize>() {
                                if let Some(link) = snap.links.iter().find(|l| l.index == idx) {
                                    clicked_url = Some(resolve_href(&tab.url, &link.href));
                                }
                            } else {
                                let needle = target.to_ascii_lowercase();
                                if let Some(link) = snap
                                    .links
                                    .iter()
                                    .find(|l| l.text.to_ascii_lowercase().contains(&needle))
                                {
                                    clicked_url = Some(resolve_href(&tab.url, &link.href));
                                } else {
                                    for b in &doc.layout_boxes {
                                        if let PaintKind::Button {
                                            label,
                                            form_key,
                                            action,
                                            method,
                                            is_submit,
                                            ..
                                        } = &b.kind
                                        {
                                            if label.to_ascii_lowercase().contains(&needle) {
                                                if *is_submit || !action.is_empty() {
                                                    submit_btn = Some((
                                                        tab.url.clone(),
                                                        form_key.clone(),
                                                        action.clone(),
                                                        method.clone(),
                                                    ));
                                                }
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(u) = clicked_url {
                        self.navigate_active_to(&u);
                        let _ = reply.send(json!({ "ok": true, "navigated_to": u }));
                    } else if let Some((cur_u, fk, act, meth)) = submit_btn {
                        self.submit_form_to_backend(&cur_u, fk, &act, &meth);
                        let _ = reply.send(json!({ "ok": true, "submitted_to": act }));
                    } else {
                        let _ = reply.send(json!({ "ok": false, "error": format!("Target '{target}' not found") }));
                    }
                }
                AgentUiCommand::TypeText {
                    node_key_or_hint,
                    text,
                    reply,
                } => {
                    let mut matched_key = None;
                    if let Some(tab) = self.tabs.active() {
                        if let Some(doc) = &tab.dom {
                            for b in &doc.layout_boxes {
                                if let PaintKind::Input { placeholder, .. } = &b.kind {
                                    if b.node_key == node_key_or_hint
                                        || placeholder
                                            .to_ascii_lowercase()
                                            .contains(&node_key_or_hint.to_ascii_lowercase())
                                    {
                                        matched_key = Some(b.node_key.clone());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if let Some(k) = matched_key {
                        self.input_buffers.insert(k.clone(), text);
                        let _ = reply.send(json!({ "ok": true, "node_key": k }));
                    } else {
                        let _ = reply.send(json!({ "ok": false, "error": "Matching input not found" }));
                    }
                }
                AgentUiCommand::EvalJs { expression, reply } => {
                    let vp_w = self.last_viewport_width.max(720.0);
                    let net_logs = self.net.recent_logs();
                    let telemetry = self.telemetry.clone();
                    if let Some(tab) = self.tabs.active_mut() {
                        let req = CdpRequest {
                            id: 1,
                            method: "Runtime.evaluate".into(),
                            params: json!({ "expression": expression }),
                        };
                        let resp = CdpDispatcher::dispatch(
                            &req,
                            tab.dom.as_mut(),
                            tab.js.as_mut(),
                            &net_logs,
                            &telemetry,
                            vp_w,
                        );
                        let _ = reply.send(json!({ "ok": resp.error.is_none(), "result": resp.result, "error": resp.error }));
                    } else {
                        let _ = reply.send(json!({ "ok": false, "error": "No active tab" }));
                    }
                }
                AgentUiCommand::ListTabs { reply } => {
                    let list = self
                        .tabs
                        .tabs
                        .iter()
                        .map(|t| AgentTabInfo {
                            id: t.id.0,
                            url: t.url.clone(),
                            title: t.title.clone(),
                            state: format!("{:?}", t.state),
                            ram_mb: t.footprint.total_mb(),
                            active: t.id == self.tabs.active_tab,
                        })
                        .collect();
                    let _ = reply.send(list);
                }
                AgentUiCommand::NewTab {
                    url,
                    activate,
                    reply,
                } => {
                    let norm = normalize_target(&url, OmniboxMode::Web);
                    let title = derive_title(&norm);
                    let tid = self.tabs.open_tab(&norm, title, activate);
                    if activate {
                        self.omnibox_text = norm.clone();
                    }
                    self.load_url_into_tab(tid, &norm);
                    let _ = reply.send(json!({ "ok": true, "tab_id": tid.0, "url": norm }));
                }
                AgentUiCommand::SwitchTab { tab_id, reply } => {
                    self.switch_and_wake_tab(TabId(tab_id));
                    let _ = reply.send(json!({ "ok": true, "active_tab": tab_id }));
                }
                AgentUiCommand::HibernateInactive { reply } => {
                    let freed = self.tabs.hibernate_inactive();
                    let _ = reply.send(json!({ "ok": true, "freed_bytes": freed }));
                }
            }
        }
    }

    fn run_extensions_for_active(&mut self) {
        let Some(active) = self.tabs.active() else {
            return;
        };
        let url = active.url.clone();
        let title = active.title.clone();
        let host = self.ext_host.clone();
        let logs = self
            .tokio_rt
            .block_on(async move { host.run_content_scripts(&url, &title).await });
        if !logs.is_empty() {
            if let Some(tab) = self.tabs.active_mut() {
                if let Some(js) = &mut tab.js {
                    for l in logs {
                        js.push_console_log("log", format!("ext:{}", l.extension_id), l.message);
                    }
                }
            }
        }
    }

    fn run_live_25_tab_benchmark(&mut self) {
        let html = br#"<html><head><title>Benchmark Tab</title></head><body><main class='card'><h1>TerminOS Tab</h1><p>Arena DOM + Boa Bytecode</p></main><script>let x = 21 * 2;</script></body></html>"#;
        for i in 1..=25 {
            let url = format!("https://bench-{i}.terminos.local/");
            let id = self.tabs.open_tab(&url, format!("Bench {i}"), false);
            if let Some(t) = self.tabs.tabs.iter_mut().find(|t| t.id == id) {
                t.load_html(&url, html, 1180.0);
            }
        }
        let before_mb: f64 = self.tabs.tabs.iter().map(|t| t.footprint.total_mb()).sum();
        let freed = self.tabs.hibernate_inactive();
        let after_mb: f64 = self.tabs.tabs.iter().map(|t| t.footprint.total_mb()).sum();
        let summary = format!(
            "25-Tab Live Benchmark: Before Hibernation = {:.2} MB · Freed = {:.2} MB · After Hibernation = {:.2} MB across {} tabs",
            before_mb,
            freed as f64 / (1024.0 * 1024.0),
            after_mb,
            self.tabs.tabs.len()
        );
        self.benchmark_summary = Some(summary.clone());
        self.status_toast = Some(summary);
    }

    /// Clean, clutter-free 2-row 68px consumer laptop top bar matching Stitch `screen4_consumer_laptop.png`.
    fn draw_consumer_top_chrome(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();

        // Row 1 (32px): App Orb Icon + Spacious Rounded Tabs + '+' + Windows 11 Frameless Window Controls
        let row1_frame = Frame::NONE
            .fill(Color32::from_rgb(9, 13, 22))
            .inner_margin(Margin::symmetric(10, 3));
        egui::Panel::top("terminos_tab_row")
            .exact_size(32.0)
            .frame(row1_frame)
            .show(ui, |ui| {
                let bg_interact = ui.interact(
                    ui.max_rect(),
                    egui::Id::unique("frameless_titlebar_drag"),
                    Sense::click_and_drag(),
                );
                if bg_interact.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
                if bg_interact.double_clicked() {
                    self.is_maximized = !self.is_maximized;
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(self.is_maximized));
                }

                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    if let Some(tex) = &self.icon_texture {
                        let img = egui::Image::new((tex.id(), Vec2::splat(20.0)))
                            .corner_radius(CornerRadius::same(10));
                        if ui
                            .add(egui::Button::image(img).frame(false))
                            .on_hover_text("TerminOS Home")
                            .clicked()
                        {
                            self.navigate_active_to("terminos://home");
                        }
                    }

                    let win_controls_w = 104.0;
                    let strip_w = (ui.available_width() - win_controls_w).max(240.0);
                    let mut switch_target: Option<TabId> = None;
                    let mut close_target: Option<TabId> = None;
                    let mut open_new_tab = false;

                    ui.allocate_ui_with_layout(
                        Vec2::new(strip_w, 26.0),
                        egui::Layout::left_to_right(Align::Center),
                        |ui| {
                            ScrollArea::horizontal()
                                .id_salt("consumer_tab_strip")
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                )
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    for tab in &self.tabs.tabs {
                                        let is_active = tab.id == self.tabs.active_tab;
                                        let is_hibernated =
                                            tab.state == TabLifecycleState::Hibernated;
                                        let ram_label = if is_hibernated {
                                            "0.0 MB".to_string()
                                        } else {
                                            format!("{:.1} MB", tab.footprint.total_mb())
                                        };
                                        let short_title: String =
                                            tab.title.chars().take(18).collect();
                                        let pill_text = format!("{short_title} · {ram_label}");

                                        let fill = if is_active {
                                            theme::BG_SURFACE
                                        } else {
                                            Color32::from_rgb(13, 18, 30)
                                        };
                                        let stroke = if is_active {
                                            Stroke::new(
                                                1.0,
                                                Color32::from_rgba_unmultiplied(34, 211, 238, 120),
                                            )
                                        } else {
                                            Stroke::new(1.0, Color32::from_rgb(24, 33, 49))
                                        };
                                        let text_color = if is_active {
                                            Color32::WHITE
                                        } else if is_hibernated {
                                            theme::TEXT_DIM
                                        } else {
                                            theme::TEXT_MUTED
                                        };

                                        let resp = Frame::NONE
                                            .fill(fill)
                                            .stroke(stroke)
                                            .corner_radius(CornerRadius::same(7))
                                            .inner_margin(Margin::symmetric(9, 3))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 6.0;
                                                    if is_active {
                                                        let (dot_r, _) = ui.allocate_exact_size(
                                                            Vec2::splat(7.0),
                                                            Sense::hover(),
                                                        );
                                                        ui.painter().circle_filled(
                                                            dot_r.center(),
                                                            3.0,
                                                            theme::ACCENT_CYAN,
                                                        );
                                                    } else if is_hibernated {
                                                        let (icon_r, _) = ui.allocate_exact_size(
                                                            Vec2::splat(10.0),
                                                            Sense::hover(),
                                                        );
                                                        paint_icon(
                                                            ui.painter(),
                                                            icon_r,
                                                            VectorIcon::Hibernated,
                                                            theme::TEXT_DIM,
                                                        );
                                                    }
                                                    let lbl = ui.add(
                                                        egui::Label::new(
                                                            RichText::new(pill_text)
                                                                .size(11.5)
                                                                .color(text_color),
                                                        )
                                                        .sense(Sense::click()),
                                                    );
                                                    if lbl.clicked() {
                                                        switch_target = Some(tab.id);
                                                    }
                                                    if self.tabs.tabs.len() > 1
                                                        && vector_icon_button(
                                                            ui,
                                                            Vec2::splat(15.0),
                                                            VectorIcon::Close,
                                                            theme::TEXT_DIM,
                                                            theme::BG_SURFACE_HIGH,
                                                            None,
                                                            true,
                                                            "Close tab",
                                                        )
                                                        .clicked()
                                                    {
                                                        close_target = Some(tab.id);
                                                    }
                                                });
                                            });
                                        if resp.response.clicked() && switch_target.is_none() {
                                            switch_target = Some(tab.id);
                                        }
                                    }

                                    if vector_icon_button(
                                        ui,
                                        Vec2::splat(22.0),
                                        VectorIcon::Plus,
                                        theme::TEXT_MUTED,
                                        theme::BG_SURFACE_HIGH,
                                        None,
                                        true,
                                        "New Tab",
                                    )
                                    .clicked()
                                    {
                                        open_new_tab = true;
                                    }
                                });
                        },
                    );

                    if let Some(id) = switch_target {
                        self.switch_and_wake_tab(id);
                    }
                    if let Some(id) = close_target {
                        self.tabs.close_tab(id);
                        if let Some(active) = self.tabs.active() {
                            self.omnibox_text = active.url.clone();
                        }
                    }
                    if open_new_tab {
                        self.tabs.open_tab("terminos://home", "TerminOS Home", true);
                        self.omnibox_text = "terminos://home".into();
                    }

                    // Window Minimize / Maximize / Close cleanly aligned right with vector primitives
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if vector_icon_button(
                            ui,
                            Vec2::new(26.0, 22.0),
                            VectorIcon::Close,
                            theme::TEXT_MUTED,
                            Color32::from_rgba_unmultiplied(239, 68, 68, 70),
                            Some(theme::ACCENT_RED),
                            false,
                            "Close",
                        )
                        .clicked()
                        {
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }

                        let max_icon = if self.is_maximized {
                            VectorIcon::Restore
                        } else {
                            VectorIcon::Maximize
                        };
                        if vector_icon_button(
                            ui,
                            Vec2::new(26.0, 22.0),
                            max_icon,
                            theme::TEXT_MUTED,
                            theme::BG_SURFACE_HIGH,
                            None,
                            false,
                            "Maximize / Restore",
                        )
                        .clicked()
                        {
                            self.is_maximized = !self.is_maximized;
                            ctx.send_viewport_cmd(ViewportCommand::Maximized(self.is_maximized));
                        }

                        if vector_icon_button(
                            ui,
                            Vec2::new(26.0, 22.0),
                            VectorIcon::Minimize,
                            theme::TEXT_MUTED,
                            theme::BG_SURFACE_HIGH,
                            None,
                            false,
                            "Minimize",
                        )
                        .clicked()
                        {
                            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                        }
                    });
                });
            });

        // Row 2 (38px): Back / Forward / Reload Circular Vector Buttons + Wide Pill Omnibox + Right Actions
        let row2_frame = Frame::NONE
            .fill(theme::BG_CHROME)
            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
            .inner_margin(Margin::symmetric(12, 5));
        egui::Panel::top("terminos_nav_row")
            .exact_size(38.0)
            .frame(row2_frame)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    let can_back = self
                        .tabs
                        .active()
                        .is_some_and(|t| t.history_index > 0);
                    let can_fwd = self
                        .tabs
                        .active()
                        .is_some_and(|t| t.history_index + 1 < t.history.len());

                    if vector_icon_button(
                        ui,
                        Vec2::splat(26.0),
                        VectorIcon::Back,
                        if can_back {
                            theme::TEXT_PRIMARY
                        } else {
                            theme::TEXT_DIM
                        },
                        theme::BG_SURFACE_HIGH,
                        None,
                        true,
                        "Back",
                    )
                    .clicked()
                        && can_back
                    {
                        self.navigate_history_step(-1);
                    }

                    if vector_icon_button(
                        ui,
                        Vec2::splat(26.0),
                        VectorIcon::Forward,
                        if can_fwd {
                            theme::TEXT_PRIMARY
                        } else {
                            theme::TEXT_DIM
                        },
                        theme::BG_SURFACE_HIGH,
                        None,
                        true,
                        "Forward",
                    )
                    .clicked()
                        && can_fwd
                    {
                        self.navigate_history_step(1);
                    }

                    if vector_icon_button(
                        ui,
                        Vec2::splat(26.0),
                        VectorIcon::Reload,
                        theme::TEXT_PRIMARY,
                        theme::BG_SURFACE_HIGH,
                        None,
                        true,
                        "Reload Page",
                    )
                    .clicked()
                    {
                        self.reload_active_tab();
                    }

                    let right_cluster_w = 210.0;
                    let omnibox_w = (ui.available_width() - right_cluster_w).max(260.0);

                    // Wide Consumer Pill Omnibox
                    Frame::NONE
                        .fill(theme::BG_SURFACE_LOWEST)
                        .stroke(Stroke::new(1.0, Color32::from_rgb(35, 45, 65)))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(Margin::symmetric(10, 4))
                        .show(ui, |ui| {
                            ui.set_width(omnibox_w);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 7.0;

                                let (lock_r, _) =
                                    ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                                paint_icon(
                                    ui.painter(),
                                    lock_r,
                                    VectorIcon::Lock,
                                    theme::ACCENT_CYAN,
                                );

                                let input_w = (omnibox_w - 196.0).max(90.0);
                                let edit = ui.add(
                                    egui::TextEdit::singleline(&mut self.omnibox_text)
                                        .frame(Frame::NONE)
                                        .desired_width(input_w)
                                        .font(FontId::new(12.5, FontFamily::Proportional))
                                        .hint_text("Search or enter website URL..."),
                                );
                                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                    let target = self.omnibox_text.clone();
                                    self.navigate_active_to(&target);
                                }

                                let tab_ram_mb = self
                                    .tabs
                                    .active()
                                    .map(|t| t.footprint.total_mb())
                                    .unwrap_or(0.0);
                                Frame::NONE
                                    .fill(theme::BG_SURFACE)
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(6, 1))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(format!("RAM: {tab_ram_mb:.1} MB"))
                                                .family(FontFamily::Monospace)
                                                .size(10.0)
                                                .color(theme::TEXT_MUTED),
                                        );
                                    });

                                Frame::NONE
                                    .fill(Color32::from_rgba_unmultiplied(16, 185, 129, 26))
                                    .stroke(Stroke::new(
                                        1.0,
                                        Color32::from_rgba_unmultiplied(16, 185, 129, 90),
                                    ))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(6, 1))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 3.0;
                                            let (sh_r, _) = ui.allocate_exact_size(
                                                Vec2::splat(11.0),
                                                Sense::hover(),
                                            );
                                            paint_icon(
                                                ui.painter(),
                                                sh_r,
                                                VectorIcon::Shield,
                                                theme::ACCENT_EMERALD,
                                            );
                                            ui.label(
                                                RichText::new(format!("{}", self.net.blocked_count()))
                                                    .family(FontFamily::Monospace)
                                                    .size(10.5)
                                                    .color(theme::ACCENT_EMERALD),
                                            );
                                        });
                                    })
                                    .response
                                    .on_hover_text("AdBlock Shield (ads & trackers blocked)");

                                let cur_url = self
                                    .tabs
                                    .active()
                                    .map(|t| t.url.clone())
                                    .unwrap_or_default();
                                let cur_title = self
                                    .tabs
                                    .active()
                                    .map(|t| t.title.clone())
                                    .unwrap_or_else(|| cur_url.clone());
                                let is_bookmarked = self.bookmarked_urls.contains(&cur_url);
                                if vector_icon_button(
                                    ui,
                                    Vec2::splat(18.0),
                                    if is_bookmarked {
                                        VectorIcon::StarFilled
                                    } else {
                                        VectorIcon::StarOutline
                                    },
                                    if is_bookmarked {
                                        theme::ACCENT_AMBER
                                    } else {
                                        theme::TEXT_DIM
                                    },
                                    Color32::TRANSPARENT,
                                    None,
                                    true,
                                    "Bookmark page",
                                )
                                .clicked()
                                {
                                    if is_bookmarked {
                                        self.bookmarked_urls.retain(|u| u != &cur_url);
                                        let _ = self.net.store.remove_bookmark(&cur_url);
                                    } else {
                                        self.bookmarked_urls.push(cur_url.clone());
                                        let _ = self.net.store.save_bookmark(&cur_url, &cur_title);
                                    }
                                }
                            });
                        });

                    // Clean right icon cluster: DevTools | Extensions | Vault | Ask AI pill
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;

                        if vector_icon_button(
                            ui,
                            Vec2::splat(26.0),
                            VectorIcon::DevTools,
                            if self.show_devtools {
                                theme::ACCENT_CYAN
                            } else {
                                theme::TEXT_MUTED
                            },
                            theme::BG_SURFACE_HIGH,
                            self.show_devtools.then_some(theme::ACCENT_CYAN),
                            true,
                            "Toggle Inspect Mode & DevTools",
                        )
                        .clicked()
                        {
                            self.show_devtools = !self.show_devtools;
                        }

                        if vector_icon_button(
                            ui,
                            Vec2::splat(26.0),
                            VectorIcon::Extensions,
                            if self.show_extensions_popup {
                                theme::ACCENT_CYAN
                            } else {
                                theme::TEXT_MUTED
                            },
                            theme::BG_SURFACE_HIGH,
                            self.show_extensions_popup.then_some(theme::ACCENT_VIOLET),
                            true,
                            "Extensions (Manifest V3)",
                        )
                        .clicked()
                        {
                            self.show_extensions_popup = !self.show_extensions_popup;
                            self.extensions_cache = self.ext_host.snapshot();
                        }

                        if vector_icon_button(
                            ui,
                            Vec2::splat(26.0),
                            VectorIcon::Vault,
                            if self.show_vault_modal {
                                theme::ACCENT_CYAN
                            } else {
                                theme::TEXT_MUTED
                            },
                            theme::BG_SURFACE_HIGH,
                            self.show_vault_modal.then_some(theme::ACCENT_CYAN),
                            true,
                            "Biometric Password Vault",
                        )
                        .clicked()
                        {
                            self.show_vault_modal = !self.show_vault_modal;
                        }

                        let ai_active = self.omnibox_mode == OmniboxMode::AskAi;
                        let mode_lbl = if ai_active { "Ask AI" } else { "Web" };
                        let ai_btn = Frame::NONE
                            .fill(if ai_active {
                                Color32::from_rgba_unmultiplied(34, 211, 238, 28)
                            } else {
                                theme::BG_SURFACE
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if ai_active {
                                    theme::ACCENT_CYAN
                                } else {
                                    theme::BORDER_SUBTLE
                                },
                            ))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::symmetric(8, 3))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let (sp_r, _) = ui
                                        .allocate_exact_size(Vec2::splat(11.0), Sense::hover());
                                    paint_icon(
                                        ui.painter(),
                                        sp_r,
                                        VectorIcon::Sparkle,
                                        if ai_active {
                                            theme::ACCENT_CYAN
                                        } else {
                                            theme::TEXT_MUTED
                                        },
                                    );
                                    ui.label(
                                        RichText::new(mode_lbl).size(11.0).strong().color(
                                            if ai_active {
                                                theme::ACCENT_CYAN
                                            } else {
                                                theme::TEXT_MUTED
                                            },
                                        ),
                                    );
                                });
                            })
                            .response
                            .interact(Sense::click())
                            .on_hover_text("Toggle Ask AI / Direct Web Search");
                        if ai_btn.clicked() {
                            self.omnibox_mode = match self.omnibox_mode {
                                OmniboxMode::AskAi => OmniboxMode::Web,
                                OmniboxMode::Web => OmniboxMode::AskAi,
                            };
                        }
                    });
                });
            });
    }

    fn draw_bottom_telemetry_bar(&mut self, ui: &mut egui::Ui) {
        let footer_frame = Frame::NONE
            .fill(Color32::from_rgb(7, 10, 18))
            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
            .inner_margin(Margin::symmetric(12, 3));

        egui::Panel::bottom("terminos_telemetry_footer")
            .exact_size(24.0)
            .frame(footer_frame)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 9.0;
                    let mono = |txt: String, col: Color32| {
                        RichText::new(txt)
                            .family(FontFamily::Monospace)
                            .size(10.5)
                            .color(col)
                    };

                    ui.label(mono(
                        format!(
                            "{} Tabs ({} Active · {} Hibernated 0.0 MB)",
                            self.telemetry.total_tabs,
                            self.telemetry.active_tabs,
                            self.telemetry.hibernated_tabs
                        ),
                        theme::TEXT_MUTED,
                    ));
                    ui.label(mono("·".into(), theme::TEXT_DIM));
                    ui.label(mono(
                        format!("Tab Engine: {:.2} MB", self.telemetry.estimated_tab_ram_mb()),
                        theme::ACCENT_CYAN,
                    ));
                    ui.label(mono("·".into(), theme::TEXT_DIM));
                    ui.label(mono(
                        format!("OS RSS: {:.1} MB", self.telemetry.process_rss_mb()),
                        theme::ACCENT_TEAL,
                    ));
                    ui.label(mono("·".into(), theme::TEXT_DIM));
                    ui.label(mono(
                        format!("AdBlock: {} blocked", self.telemetry.blocked_requests),
                        theme::ACCENT_EMERALD,
                    ));

                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(mono("Hibernate Idle".into(), theme::ACCENT_CYAN))
                                    .fill(theme::BG_SURFACE)
                                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(4)),
                            )
                            .clicked()
                        {
                            let freed = self.tabs.hibernate_inactive();
                            self.status_toast = Some(format!(
                                "Hibernated inactive tabs · freed {:.2} MB",
                                freed as f64 / (1024.0 * 1024.0)
                            ));
                        }
                        ui.label(mono(
                            format!("Portable: {}", self.paths.root.display()),
                            theme::TEXT_DIM,
                        ));
                    });
                });
            });
    }

    fn draw_devtools_panel(&mut self, ui: &mut egui::Ui) {
        if !self.show_devtools {
            return;
        }
        let panel_frame = Frame::NONE
            .fill(theme::BG_CHROME)
            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
            .inner_margin(Margin::same(10));

        egui::Panel::right("terminos_devtools_panel")
            .default_size(390.0)
            .min_size(310.0)
            .frame(panel_frame)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (tab_kind, label) in [
                        (DevToolsTab::DomAndStyles, "DOM & Taffy"),
                        (DevToolsTab::JsConsole, "Boa Console"),
                        (DevToolsTab::NetworkAndMemory, "Net & RAM"),
                    ] {
                        let selected = self.devtools_tab == tab_kind;
                        if ui
                            .selectable_label(
                                selected,
                                RichText::new(label).size(12.0).color(if selected {
                                    theme::ACCENT_CYAN
                                } else {
                                    theme::TEXT_MUTED
                                }),
                            )
                            .clicked()
                        {
                            self.devtools_tab = tab_kind;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        let tab_mb = self
                            .tabs
                            .active()
                            .map(|t| t.footprint.total_mb())
                            .unwrap_or(0.0);
                        ui.label(
                            RichText::new(format!("{tab_mb:.2} / 16 MB"))
                                .family(FontFamily::Monospace)
                                .size(10.5)
                                .color(theme::ACCENT_TEAL),
                        );
                    });
                });
                ui.separator();

                let net_logs = self.net.recent_logs();
                let telemetry = self.telemetry.clone();
                let vp_w = self.last_viewport_width.max(720.0);

                match self.devtools_tab {
                    DevToolsTab::DomAndStyles => {
                        ui.label(
                            RichText::new("ARENA-ALLOCATED DOM TREE (CDP DOM.getDocument)")
                                .family(FontFamily::Monospace)
                                .size(10.5)
                                .color(theme::TEXT_DIM),
                        );
                        let summaries = self
                            .tabs
                            .active()
                            .and_then(|t| t.dom.as_ref())
                            .map(|d| d.inspector_summaries.clone())
                            .unwrap_or_default();

                        ScrollArea::vertical()
                            .id_salt("devtools_dom_scroll")
                            .max_height(340.0)
                            .show(ui, |ui| {
                                Frame::NONE
                                    .fill(theme::BG_SURFACE_LOWEST)
                                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        if summaries.is_empty() {
                                            ui.label(
                                                RichText::new("<terminos-home-canvas [native]>")
                                                    .family(FontFamily::Monospace)
                                                    .size(11.0)
                                                    .color(theme::TEXT_MUTED),
                                            );
                                        }
                                        for node in &summaries {
                                            let indent = "  ".repeat(node.depth.min(8));
                                            let id_part = node
                                                .id_attr
                                                .as_ref()
                                                .map(|id| format!("#{id}"))
                                                .unwrap_or_default();
                                            let line =
                                                format!("{indent}<{}{id_part} {}>", node.tag, node.key);
                                            let selected = self.devtools_selected_node.as_deref()
                                                == Some(&node.key);
                                            if ui
                                                .selectable_label(
                                                    selected,
                                                    RichText::new(line)
                                                        .family(FontFamily::Monospace)
                                                        .size(11.0)
                                                        .color(if selected {
                                                            theme::ACCENT_CYAN
                                                        } else {
                                                            theme::TEXT_MUTED
                                                        }),
                                                )
                                                .clicked()
                                            {
                                                self.devtools_selected_node = Some(node.key.clone());
                                            }
                                        }
                                    });
                            });

                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("TAFFY COMPUTED BOUNDS (CDP DOM.getBoxModel)")
                                .family(FontFamily::Monospace)
                                .size(10.5)
                                .color(theme::TEXT_DIM),
                        );
                        Frame::NONE
                            .fill(theme::BG_SURFACE_LOWEST)
                            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                let picked = self
                                    .devtools_selected_node
                                    .as_deref()
                                    .and_then(|k| summaries.iter().find(|s| s.key == k))
                                    .or_else(|| summaries.first());
                                if let Some(s) = picked {
                                    ui.label(
                                        RichText::new(format!(
                                            "Node: <{}> {}\nPosition: ({:.0}, {:.0})\nDimensions: {:.0}x{:.0}px\nDisplay: {}",
                                            s.tag,
                                            s.key,
                                            s.bounds.x,
                                            s.bounds.y,
                                            s.bounds.width,
                                            s.bounds.height,
                                            s.display
                                        ))
                                        .family(FontFamily::Monospace)
                                        .size(11.0)
                                        .color(theme::ACCENT_TEAL),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("Open any HTML page to inspect Taffy boxes.")
                                            .family(FontFamily::Monospace)
                                            .size(11.0)
                                            .color(theme::TEXT_DIM),
                                    );
                                }
                            });
                    }
                    DevToolsTab::JsConsole => {
                        let logs = self
                            .tabs
                            .active()
                            .and_then(|t| t.js.as_ref())
                            .map(|j| j.console_logs())
                            .unwrap_or_default();
                        ScrollArea::vertical()
                            .id_salt("devtools_console_scroll")
                            .max_height(460.0)
                            .show(ui, |ui| {
                                for entry in &logs {
                                    let col = match entry.level.as_str() {
                                        "error" => theme::ACCENT_RED,
                                        "warn" => theme::ACCENT_AMBER,
                                        _ => theme::ACCENT_TEAL,
                                    };
                                    ui.label(
                                        RichText::new(format!("[{}] {}", entry.level, entry.message))
                                            .family(FontFamily::Monospace)
                                            .size(11.0)
                                            .color(col),
                                    );
                                }
                            });
                        ui.separator();
                        ui.horizontal(|ui| {
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.devtools_console_input)
                                    .desired_width(275.0)
                                    .font(FontId::new(11.5, FontFamily::Monospace))
                                    .hint_text("> CDP Runtime.evaluate(...)"),
                            );
                            if (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                                || ui.button("Eval").clicked()
                            {
                                let expr = self.devtools_console_input.trim().to_string();
                                if !expr.is_empty() {
                                    if let Some(tab) = self.tabs.active_mut() {
                                        let cdp_req = CdpRequest {
                                            id: 1,
                                            method: "Runtime.evaluate".into(),
                                            params: json!({ "expression": expr }),
                                        };
                                        let cdp_resp = CdpDispatcher::dispatch(
                                            &cdp_req,
                                            tab.dom.as_mut(),
                                            tab.js.as_mut(),
                                            &net_logs,
                                            &telemetry,
                                            vp_w,
                                        );
                                        if let Some(res) = cdp_resp.result {
                                            if let Some(js) = &mut tab.js {
                                                let val = res["result"]["value"]
                                                    .as_str()
                                                    .unwrap_or("undefined");
                                                js.push_console_log(
                                                    "log",
                                                    "repl",
                                                    format!("=> {val}"),
                                                );
                                            }
                                        }
                                        tab.recalculate_footprint();
                                    }
                                    self.devtools_console_input.clear();
                                }
                            }
                        });
                    }
                    DevToolsTab::NetworkAndMemory => {
                        if let Some(tab) = self.tabs.active() {
                            let fp = &tab.footprint;
                            let (tier_str, jit_hits, bc_hits) = tab
                                .js
                                .as_ref()
                                .map(|j| {
                                    (
                                        format!("{:?}", j.profiler.tier),
                                        j.profiler.jit_hits,
                                        j.profiler.bytecode_cache_hits,
                                    )
                                })
                                .unwrap_or(("None".into(), 0, 0));
                            ui.label(
                                RichText::new(format!(
                                    "Tab: {} ({:?})\nJS Tier: {} (JIT hits: {}, Bytecode hits: {})\nDOM Arena: {} KB\nString Interner: {} KB\nTaffy Layout: {} KB\nJS Heap: {} KB\nJIT + Bytecode Cache: {} KB\nOS Process RSS: {:.1} MB",
                                    tab.title,
                                    tab.state,
                                    tier_str,
                                    jit_hits,
                                    bc_hits,
                                    fp.dom_arena_bytes / 1024,
                                    fp.interner_bytes / 1024,
                                    fp.layout_tree_bytes / 1024,
                                    fp.js_heap_bytes / 1024,
                                    fp.js_bytecode_bytes / 1024,
                                    telemetry.process_rss_mb()
                                ))
                                .family(FontFamily::Monospace)
                                .size(11.0)
                                .color(theme::TEXT_PRIMARY),
                            );
                        }
                        ui.separator();
                        ui.label(
                            RichText::new("NETWORK & ADBLOCK STREAM")
                                .family(FontFamily::Monospace)
                                .size(10.5)
                                .color(theme::TEXT_DIM),
                        );
                        ScrollArea::vertical()
                            .id_salt("devtools_net_scroll")
                            .max_height(260.0)
                            .show(ui, |ui| {
                                for log in net_logs.iter().rev() {
                                    let col = if log.blocked_by_adblock {
                                        theme::ACCENT_RED
                                    } else if log.from_cache {
                                        theme::ACCENT_EMERALD
                                    } else {
                                        theme::TEXT_MUTED
                                    };
                                    let tag = if log.blocked_by_adblock {
                                        "BLOCKED"
                                    } else if log.from_cache {
                                        "CACHE"
                                    } else {
                                        "HTTP"
                                    };
                                    ui.label(
                                        RichText::new(format!("[{tag}] {}", log.url))
                                            .family(FontFamily::Monospace)
                                            .size(10.5)
                                            .color(col),
                                    );
                                }
                            });
                    }
                }
            });
    }

    fn draw_central_viewport(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let active_url = self
            .tabs
            .active()
            .map(|t| t.url.clone())
            .unwrap_or_else(|| "terminos://home".into());

        let bg_fill = if active_url == "terminos://home" {
            theme::BG_CANVAS
        } else {
            self.tabs
                .active()
                .and_then(|t| t.dom.as_ref())
                .map(|d| {
                    let c = d.page_background;
                    Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)
                })
                .unwrap_or(Color32::WHITE)
        };

        let central_frame = Frame::NONE.fill(bg_fill);
        egui::CentralPanel::default()
            .frame(central_frame)
            .show(ui, |ui| {
                let vw = ui.available_width();
                if (vw - self.last_viewport_width).abs() > 24.0 && vw >= 320.0 {
                    self.last_viewport_width = vw;
                    if let Some(tab) = self.tabs.active_mut() {
                        if let Some(doc) = tab.dom.as_mut() {
                            doc.relayout(vw);
                            tab.recalculate_footprint();
                        }
                    }
                } else if self.last_viewport_width <= 0.0 && vw >= 320.0 {
                    self.last_viewport_width = vw;
                }

                if active_url == "terminos://home" {
                    self.draw_comet_home_viewport(ui, &ctx);
                } else {
                    self.draw_rendered_dom_viewport(ui, &active_url);
                }
            });

        self.draw_floating_popovers(&ctx);
    }

    fn draw_comet_home_viewport(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let rect = ui.max_rect();
        if let Some(hero_tex) = &self.hero_texture {
            let hero_w = (rect.width() * 0.56).min(700.0);
            let hero_h = hero_w * (9.0 / 16.0);
            let hero_rect = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.top() + hero_h * 0.48),
                Vec2::new(hero_w, hero_h),
            );
            ui.painter().image(
                hero_tex.id(),
                hero_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::from_rgba_unmultiplied(255, 255, 255, 85),
            );
        }

        ctx.request_repaint();

        let pointer_norm = ui
            .input(|i| i.pointer.hover_pos())
            .map(|p| {
                Vec2::new(
                    (p.x - rect.center().x) / rect.width().max(1.0),
                    (p.y - rect.center().y) / rect.height().max(1.0),
                )
            })
            .unwrap_or(Vec2::ZERO);
        let elapsed = ui.input(|i| i.time) as f32;

        ui.vertical_centered(|ui| {
            ui.add_space(18.0);
            let (orb_rect, _) = ui.allocate_exact_size(Vec2::new(260.0, 200.0), Sense::hover());
            self.orbital_scene
                .paint(ui.painter(), orb_rect, elapsed, pointer_norm);

            ui.label(
                RichText::new("TerminOS Browser")
                    .size(32.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.label(
                RichText::new("Pure Rust · Zero-Copy DOM · 0.0 MB Hibernation")
                    .family(FontFamily::Monospace)
                    .size(12.5)
                    .color(theme::TEXT_MUTED),
            );
            ui.add_space(10.0);

            Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 230))
                .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(12, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let (dr, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        ui.painter()
                            .circle_filled(dr.center(), 3.5, theme::ACCENT_TEAL);
                        ui.label(
                            RichText::new(format!(
                                "Saving {:.2} GB vs Chromium · {} tabs hibernated",
                                self.telemetry.estimated_savings_vs_chromium_gb(),
                                self.telemetry.hibernated_tabs
                            ))
                            .family(FontFamily::Monospace)
                            .size(11.0)
                            .color(theme::ACCENT_TEAL),
                        );
                    });
                });

            ui.add_space(16.0);

            Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(24, 27, 38, 225))
                .stroke(Stroke::new(1.0, theme::ACCENT_CYAN))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(640.0_f32.min(rect.width() - 48.0));
                    ui.horizontal(|ui| {
                        let (sp_r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        paint_icon(ui.painter(), sp_r, VectorIcon::Sparkle, theme::ACCENT_CYAN);
                        let prompt_edit = ui.add(
                            egui::TextEdit::singleline(&mut self.ai_prompt_text)
                                .frame(Frame::NONE)
                                .desired_width(500.0_f32.min(rect.width() - 180.0))
                                .font(FontId::new(14.5, FontFamily::Proportional))
                                .hint_text("Search the web, enter URL, or ask TerminOS AI..."),
                        );
                        let run_clicked = ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Run")
                                        .size(13.0)
                                        .strong()
                                        .color(theme::BG_CANVAS),
                                )
                                .fill(theme::ACCENT_CYAN)
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(68.0, 30.0)),
                            )
                            .clicked();
                        if run_clicked
                            || (prompt_edit.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            let query = self.ai_prompt_text.trim().to_string();
                            if !query.is_empty() {
                                self.navigate_active_to(&query);
                            }
                        }
                    });

                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                        for (label, action) in [
                            ("Example.com", "https://example.com"),
                            ("Ad-Free Test", "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js"),
                            ("25-Tab Bench", "terminos://benchmark"),
                            ("Vault Autofill", "terminos://login-demo"),
                        ] {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(label).size(11.5).color(theme::TEXT_MUTED),
                                    )
                                    .fill(theme::BG_SURFACE_HIGH)
                                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(12))
                                    .min_size(Vec2::new(0.0, 24.0)),
                                )
                                .clicked()
                            {
                                self.navigate_active_to(action);
                            }
                        }
                    });
                });

            ui.add_space(20.0);

            ui.horizontal_wrapped(|ui| {
                let card_w = 124.0;
                let total_row_w = card_w * 5.0 + 48.0;
                if rect.width() > total_row_w {
                    ui.add_space((rect.width() - total_row_w) * 0.5);
                }
                for (title, sub, url) in [
                    ("GitHub", "Repositories", "https://github.com"),
                    ("Example.com", "Live HTTP/DOM", "https://example.com"),
                    ("Vault Login", "Windows Hello", "terminos://login-demo"),
                    ("25-Tab Bench", "Hibernation", "terminos://benchmark"),
                    ("Rust Lang", "rust-lang.org", "https://www.rust-lang.org"),
                ] {
                    let tile = Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(16, 20, 31, 225))
                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 12))
                        .show(ui, |ui| {
                            ui.set_width(card_w - 24.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new(title)
                                        .size(13.0)
                                        .strong()
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.add_space(3.0);
                                ui.label(
                                    RichText::new(sub)
                                        .family(FontFamily::Monospace)
                                        .size(10.5)
                                        .color(theme::ACCENT_CYAN),
                                );
                            });
                        });
                    if tile.response.interact(Sense::click()).clicked() {
                        self.navigate_active_to(url);
                    }
                }
            });

            if let Some(toast) = &self.status_toast {
                ui.add_space(12.0);
                ui.label(
                    RichText::new(toast)
                        .family(FontFamily::Monospace)
                        .size(11.0)
                        .color(theme::ACCENT_EMERALD),
                );
            }
        });
    }

    /// Full-width 100% viewport web renderer using Taffy absolute coordinates & real fetched CSS/images.
    fn draw_rendered_dom_viewport(&mut self, ui: &mut egui::Ui, url: &str) {
        let mut clicked_link: Option<String> = None;
        let mut autofill_requested: Option<DetectedLoginForm> = None;
        let mut form_submit_req: Option<(Option<String>, String, String)> = None;
        let mut button_js_click: Option<String> = None;

        let detected_forms: Vec<DetectedLoginForm> = self
            .tabs
            .active()
            .and_then(|t| t.dom.as_ref())
            .map(|d| d.cached_login_forms.clone())
            .unwrap_or_default();

        let has_saved_cred = self
            .vault
            .as_ref()
            .is_some_and(|v| v.has_credential_for(url));

        let (boxes, doc_h, page_bg) = self
            .tabs
            .active()
            .and_then(|t| t.dom.as_ref())
            .map(|d| (d.layout_boxes.clone(), d.document_height, d.page_background))
            .unwrap_or_else(|| (Vec::new(), 320.0, browser_dom::RgbaColor::new(255, 255, 255, 255)));
        let page_is_dark = page_bg.luma() < 120.0;

        let avail_w = ui.available_width().max(320.0);
        let avail_h = ui.available_height().max(320.0);

        ScrollArea::vertical()
            .id_salt("rendered_dom_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(bench) = &self.benchmark_summary {
                    if url == "terminos://benchmark" {
                        ui.add_space(16.0);
                        ui.vertical_centered(|ui| {
                            Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 235))
                                .stroke(Stroke::new(1.0, theme::ACCENT_CYAN))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::same(20))
                                .show(ui, |ui| {
                                    ui.set_width(720.0);
                                    ui.label(
                                        RichText::new("TerminOS 25-Tab Memory & Hibernation Benchmark")
                                            .size(20.0)
                                            .strong()
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(bench)
                                            .family(FontFamily::Monospace)
                                            .size(12.5)
                                            .color(theme::ACCENT_TEAL),
                                    );
                                });
                        });
                        ui.add_space(12.0);
                    }
                }

                // Biometric Autofill Banner when <form> + <input type="password"> detected
                if !detected_forms.is_empty() && has_saved_cred {
                    ui.add_space(8.0);
                    ui.vertical_centered(|ui| {
                        Frame::NONE
                            .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 240))
                            .stroke(Stroke::new(1.0, theme::ACCENT_CYAN))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_width(540.0);
                                ui.horizontal(|ui| {
                                    let (vr, _) = ui
                                        .allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                                    paint_icon(ui.painter(), vr, VectorIcon::Vault, theme::ACCENT_CYAN);
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new("Login form detected in Arena DOM")
                                                .strong()
                                                .size(12.5)
                                                .color(theme::TEXT_PRIMARY),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "Protected by {} · Encrypted AES-256-GCM",
                                                self.biometric_gate.platform_name()
                                            ))
                                            .family(FontFamily::Monospace)
                                            .size(10.5)
                                            .color(theme::ACCENT_TEAL),
                                        );
                                    });
                                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new("Unlock & Autofill")
                                                        .size(12.0)
                                                        .strong()
                                                        .color(theme::BG_CANVAS),
                                                )
                                                .fill(theme::ACCENT_CYAN)
                                                .corner_radius(CornerRadius::same(6)),
                                            )
                                            .clicked()
                                        {
                                            autofill_requested = detected_forms.first().cloned();
                                        }
                                    });
                                });
                            });
                    });
                    ui.add_space(8.0);
                }

                if boxes.is_empty() {
                    ui.add_space(32.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(format!("Loading {url}..."))
                                .size(15.0)
                                .color(theme::TEXT_DIM),
                        );
                    });
                    return;
                }

                let total_h = (doc_h + 64.0).max(avail_h);
                let (canvas_rect, _) =
                    ui.allocate_exact_size(Vec2::new(avail_w, total_h), Sense::hover());
                let clip = ui.clip_rect();

                for b in &boxes {
                    if b.rect.width <= 0.5 && b.rect.height <= 0.5 {
                        continue;
                    }
                    let box_rect = Rect::from_min_size(
                        Pos2::new(canvas_rect.left() + b.rect.x, canvas_rect.top() + b.rect.y),
                        Vec2::new(b.rect.width.max(4.0), b.rect.height.max(4.0)),
                    );

                    // Viewport culling: only render visible boxes inside clip rect
                    if box_rect.bottom() < clip.top() - 60.0
                        || box_rect.top() > clip.bottom() + 60.0
                    {
                        continue;
                    }

                    match &b.kind {
                        PaintKind::Container => {
                            if let Some(bg) = b.style.background {
                                if bg.a > 0 {
                                    ui.painter().rect_filled(
                                        box_rect,
                                        CornerRadius::same(b.style.border_radius_px.min(255.0) as u8),
                                        Color32::from_rgba_unmultiplied(bg.r, bg.g, bg.b, bg.a),
                                    );
                                }
                            }
                            if let Some(border) = b.style.border_color {
                                if border.a > 0 {
                                    ui.painter().rect_stroke(
                                        box_rect,
                                        CornerRadius::same(b.style.border_radius_px.min(255.0) as u8),
                                        Stroke::new(
                                            1.0,
                                            Color32::from_rgba_unmultiplied(
                                                border.r, border.g, border.b, border.a,
                                            ),
                                        ),
                                        StrokeKind::Inside,
                                    );
                                }
                            }
                        }
                        PaintKind::Text { text } => {
                            if !text.is_empty() {
                                if let Some(bg) = b.style.background.filter(|c| c.a > 0) {
                                    ui.painter().rect_filled(
                                        box_rect,
                                        CornerRadius::same(b.style.border_radius_px.min(255.0) as u8),
                                        Color32::from_rgba_unmultiplied(bg.r, bg.g, bg.b, bg.a),
                                    );
                                }
                                let sz = b.style.font_size_px.clamp(12.0, 36.0);
                                let mut c = b.style.color;
                                let bg_is_dark = b
                                    .style
                                    .background
                                    .filter(|bg| bg.a > 120)
                                    .map_or(page_is_dark, |bg| bg.luma() < 120.0);
                                if bg_is_dark && c.luma() < 90.0 {
                                    c = browser_dom::RgbaColor::new(230, 237, 243, 255);
                                }
                                let col = Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a);
                                let mut rt = RichText::new(text).size(sz).color(col);
                                if b.style.bold || sz >= 20.0 {
                                    rt = rt.strong();
                                }
                                let draw_rect = Rect::from_min_size(
                                    box_rect.min,
                                    Vec2::new(
                                        box_rect.width().max(avail_w.min(220.0)),
                                        box_rect.height().max(sz * 1.4),
                                    ),
                                );
                                ui.scope_builder(UiBuilder::new().max_rect(draw_rect), |ui| {
                                    ui.add(egui::Label::new(rt).wrap());
                                });
                            }
                        }
                        PaintKind::Link { text, href } => {
                            if !text.is_empty() {
                                if let Some(bg) = b.style.background.filter(|c| c.a > 0) {
                                    ui.painter().rect_filled(
                                        box_rect,
                                        CornerRadius::same(b.style.border_radius_px.max(4.0).min(255.0) as u8),
                                        Color32::from_rgba_unmultiplied(bg.r, bg.g, bg.b, bg.a),
                                    );
                                }
                                if let Some(border) = b.style.border_color.filter(|c| c.a > 0) {
                                    ui.painter().rect_stroke(
                                        box_rect,
                                        CornerRadius::same(b.style.border_radius_px.max(4.0).min(255.0) as u8),
                                        Stroke::new(
                                            1.0,
                                            Color32::from_rgba_unmultiplied(
                                                border.r, border.g, border.b, border.a,
                                            ),
                                        ),
                                        StrokeKind::Inside,
                                    );
                                }
                                let mut c = b.style.color;
                                let bg_is_dark = b
                                    .style
                                    .background
                                    .filter(|bg| bg.a > 120)
                                    .map_or(page_is_dark, |bg| bg.luma() < 120.0);
                                if bg_is_dark && c.luma() < 110.0 {
                                    c = browser_dom::RgbaColor::new(121, 192, 255, 255);
                                }
                                let col = Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a);
                                let sz = b.style.font_size_px.clamp(12.0, 20.0);
                                let draw_rect = Rect::from_min_size(
                                    box_rect.min,
                                    Vec2::new(
                                        box_rect.width().max(80.0),
                                        box_rect.height().max(22.0),
                                    ),
                                );
                                ui.scope_builder(UiBuilder::new().max_rect(draw_rect), |ui| {
                                    if ui.link(RichText::new(text).size(sz).color(col)).clicked() {
                                        clicked_link = Some(href.clone());
                                    }
                                });
                            }
                        }
                        PaintKind::Image { src, alt } => {
                            let resolved = resolve_href(url, src);
                            if let Some(tex) = self.image_textures.get(&resolved) {
                                ui.painter().image(
                                    tex.id(),
                                    box_rect,
                                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                    Color32::WHITE,
                                );
                            } else if !alt.is_empty() {
                                ui.painter().rect_filled(
                                    box_rect,
                                    CornerRadius::same(6),
                                    Color32::from_rgba_unmultiplied(148, 163, 184, 30),
                                );
                                ui.scope_builder(UiBuilder::new().max_rect(box_rect.shrink(6.0)), |ui| {
                                    ui.label(
                                        RichText::new(alt)
                                            .size(11.0)
                                            .color(theme::TEXT_DIM),
                                    );
                                });
                            }
                        }
                        PaintKind::Svg { vb_w, vb_h, paths } => {
                            let c = b.style.color;
                            let fg_col = if page_is_dark && c.luma() < 90.0 {
                                Color32::from_rgb(230, 237, 243)
                            } else {
                                Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)
                            };
                            let key = svg_paint::svg_cache_key(*vb_w, *vb_h, paths, fg_col);
                            if !self.svg_textures.contains_key(&key) {
                                if let Some(tex) = svg_paint::rasterize_svg_texture(
                                    ui.ctx(),
                                    key,
                                    *vb_w,
                                    *vb_h,
                                    paths,
                                    fg_col,
                                    box_rect.width(),
                                    box_rect.height(),
                                ) {
                                    self.svg_textures.insert(key, tex);
                                }
                            }
                            if let Some(tex) = self.svg_textures.get(&key) {
                                ui.painter().image(
                                    tex.id(),
                                    box_rect,
                                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                    Color32::WHITE,
                                );
                            }
                        }
                        PaintKind::Input {
                            form_key,
                            placeholder,
                            value,
                            is_password,
                            ..
                        } => {
                            let buf = self
                                .input_buffers
                                .entry(b.node_key.clone())
                                .or_insert_with(|| value.clone());
                            if !value.is_empty() && buf.is_empty() {
                                *buf = value.clone();
                            }
                            let draw_rect = Rect::from_min_size(
                                box_rect.min,
                                Vec2::new(box_rect.width().max(180.0), 32.0),
                            );
                            let resp = ui
                                .scope_builder(UiBuilder::new().max_rect(draw_rect), |ui| {
                                    if !page_is_dark {
                                        let v = ui.visuals_mut();
                                        v.extreme_bg_color = Color32::WHITE;
                                        v.override_text_color = Some(Color32::from_rgb(31, 35, 40));
                                        v.widgets.inactive.bg_fill = Color32::WHITE;
                                        v.widgets.inactive.bg_stroke =
                                            Stroke::new(1.0, Color32::from_rgb(209, 217, 224));
                                        v.widgets.hovered.bg_stroke =
                                            Stroke::new(1.0, Color32::from_rgb(9, 105, 218));
                                        v.widgets.active.bg_stroke =
                                            Stroke::new(1.5, Color32::from_rgb(9, 105, 218));
                                    }
                                    ui.add_sized(
                                        draw_rect.size(),
                                        egui::TextEdit::singleline(buf)
                                            .password(*is_password)
                                            .hint_text(placeholder),
                                    )
                                })
                                .inner;
                            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                if let Some(fk) = form_key {
                                    // Trigger parent form submit when pressing Enter inside input
                                    form_submit_req = Some((
                                        Some(fk.clone()),
                                        String::new(),
                                        "post".into(),
                                    ));
                                }
                            }
                        }
                        PaintKind::Button {
                            label,
                            form_key,
                            action,
                            method,
                            onclick,
                            is_submit,
                        } => {
                            if !label.is_empty() {
                                let clicked = if b.style.is_link_button {
                                    let col = Color32::from_rgba_unmultiplied(
                                        b.style.color.r,
                                        b.style.color.g,
                                        b.style.color.b,
                                        b.style.color.a,
                                    );
                                    let draw_rect = Rect::from_min_size(
                                        box_rect.min,
                                        Vec2::new(box_rect.width().max(60.0), box_rect.height().max(20.0)),
                                    );
                                    ui.scope_builder(UiBuilder::new().max_rect(draw_rect), |ui| {
                                        ui.link(RichText::new(label).size(12.0).color(col))
                                            .clicked()
                                    })
                                    .inner
                                } else {
                                    let bg = b.style.background.unwrap_or(browser_dom::RgbaColor::new(
                                        246, 248, 250, 255,
                                    ));
                                    let fg = b.style.color;
                                    let border = b
                                        .style
                                        .border_color
                                        .unwrap_or(browser_dom::RgbaColor::new(209, 217, 224, 255));
                                    let draw_rect = Rect::from_min_size(
                                        box_rect.min,
                                        Vec2::new(
                                            box_rect.width().max(72.0),
                                            box_rect.height().clamp(30.0, 42.0),
                                        ),
                                    );
                                    ui.put(
                                        draw_rect,
                                        egui::Button::new(
                                            RichText::new(label)
                                                .size(13.0)
                                                .strong()
                                                .color(Color32::from_rgba_unmultiplied(
                                                    fg.r, fg.g, fg.b, fg.a,
                                                )),
                                        )
                                        .fill(Color32::from_rgba_unmultiplied(
                                            bg.r, bg.g, bg.b, bg.a,
                                        ))
                                        .stroke(Stroke::new(
                                            1.0,
                                            Color32::from_rgba_unmultiplied(
                                                border.r, border.g, border.b, border.a,
                                            ),
                                        ))
                                        .corner_radius(CornerRadius::same(6)),
                                    )
                                    .clicked()
                                };
                                if clicked {
                                    if *is_submit || !action.is_empty() {
                                        form_submit_req = Some((
                                            form_key.clone(),
                                            action.clone(),
                                            method.clone(),
                                        ));
                                    } else if let Some(script) = onclick {
                                        button_js_click = Some(script.clone());
                                    } else {
                                        self.status_toast = Some(format!("Clicked: {label}"));
                                    }
                                }
                            }
                        }
                    }
                }
            });

        if let Some(_form) = autofill_requested {
            if let Some(vault) = &self.vault {
                if let Some(tab) = self.tabs.active_mut() {
                    if let Some(doc) = tab.dom.as_mut() {
                        let vw = self.last_viewport_width.max(720.0);
                        match vault.detect_and_autofill(doc, &self.biometric_gate, vw) {
                            Ok(Some((filled, BiometricOutcome::Verified { method }))) => {
                                if let Some(u_node) = filled.username_node {
                                    let u_key = format!("[{:?}]", slotmap::Key::data(&u_node));
                                    self.input_buffers
                                        .insert(u_key, filled.username_value.clone());
                                }
                                let p_key = format!(
                                    "[{:?}]",
                                    slotmap::Key::data(&filled.password_node)
                                );
                                self.input_buffers
                                    .insert(p_key, filled.password_value.clone());
                                self.status_toast = Some(format!(
                                    "Autofilled {} via {method}",
                                    filled.username_value
                                ));
                                tab.recalculate_footprint();
                            }
                            Ok(_) => {}
                            Err(e) => {
                                self.status_toast = Some(format!("Vault blocked: {e}"));
                            }
                        }
                    }
                }
            }
        }

        if let Some(script) = button_js_click {
            let vw = self.last_viewport_width.max(720.0);
            if let Some(tab) = self.tabs.active_mut() {
                if let (Some(doc), Some(js)) = (tab.dom.as_mut(), tab.js.as_mut()) {
                    let _ = js.eval_on_document(&script, doc, vw);
                    tab.recalculate_footprint();
                }
            }
        }

        if let Some((fk, raw_action, raw_method)) = form_submit_req {
            // If Enter pressed in input without explicit action, resolve enclosing form's action/method
            let (resolved_action, resolved_method) = if raw_action.is_empty() {
                self.tabs
                    .active()
                    .and_then(|t| t.dom.as_ref())
                    .and_then(|d| {
                        d.layout_boxes.iter().find_map(|lb| {
                            if let PaintKind::Button {
                                form_key: b_fk,
                                action,
                                method,
                                is_submit: true,
                                ..
                            } = &lb.kind
                            {
                                if *b_fk == fk {
                                    return Some((action.clone(), method.clone()));
                                }
                            }
                            None
                        })
                    })
                    .unwrap_or((raw_action, raw_method))
            } else {
                (raw_action, raw_method)
            };
            self.submit_form_to_backend(url, fk, &resolved_action, &resolved_method);
        }

        if let Some(href) = clicked_link {
            let resolved = resolve_href(url, &href);
            self.navigate_active_to(&resolved);
        }
    }

    fn draw_floating_popovers(&mut self, ctx: &egui::Context) {
        if self.show_extensions_popup {
            egui::Area::new(egui::Id::unique("extensions_popup"))
                .anchor(egui::Align2::RIGHT_TOP, Vec2::new(-50.0, 74.0))
                .show(ctx, |ui| {
                    Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 248))
                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(325.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Extensions (Manifest V3)")
                                        .strong()
                                        .size(13.0)
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} Loaded",
                                            self.extensions_cache.len()
                                        ))
                                        .family(FontFamily::Monospace)
                                        .size(10.5)
                                        .color(theme::ACCENT_TEAL),
                                    );
                                });
                            });
                            ui.separator();

                            let mut toggle_update: Option<(String, bool)> = None;
                            for ext in &mut self.extensions_cache {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        if ui
                                            .link(
                                                RichText::new(&ext.manifest.name)
                                                    .size(12.5)
                                                    .color(theme::TEXT_PRIMARY),
                                            )
                                            .clicked()
                                        {
                                            self.selected_ext_popup_id = Some(ext.id.clone());
                                        }
                                        let sub = if ext.enabled {
                                            format!("v{} · Active", ext.manifest.version)
                                        } else {
                                            "Paused".into()
                                        };
                                        ui.label(
                                            RichText::new(sub)
                                                .family(FontFamily::Monospace)
                                                .size(10.5)
                                                .color(if ext.enabled {
                                                    theme::ACCENT_EMERALD
                                                } else {
                                                    theme::TEXT_DIM
                                                }),
                                        );
                                    });
                                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                        if ui.checkbox(&mut ext.enabled, "").changed() {
                                            toggle_update = Some((ext.id.clone(), ext.enabled));
                                        }
                                    });
                                });
                                ui.add_space(4.0);
                            }

                            if let Some((id, en)) = toggle_update {
                                self.ext_host.set_enabled_sync(&id, en);
                            }

                            if let Some(sel_id) = &self.selected_ext_popup_id {
                                if let Some(ext) =
                                    self.extensions_cache.iter().find(|e| &e.id == sel_id)
                                {
                                    if let Some(popup) = &ext.popup_html {
                                        ui.separator();
                                        Frame::NONE
                                            .fill(theme::BG_SURFACE_LOWEST)
                                            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(Margin::same(8))
                                            .show(ui, |ui| {
                                                let plain = strip_html_tags(popup);
                                                ui.label(
                                                    RichText::new(plain)
                                                        .family(FontFamily::Monospace)
                                                        .size(10.5)
                                                        .color(theme::ACCENT_CYAN),
                                                );
                                            });
                                    }
                                }
                            }

                            ui.separator();
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.load_unpacked_path)
                                        .desired_width(210.0)
                                        .hint_text("Path to MV3 folder..."),
                                );
                                if ui.button("Load MV3").clicked() {
                                    let p = Path::new(self.load_unpacked_path.trim());
                                    if let Ok(ext) = load_unpacked_extension(p) {
                                        self.ext_host.register_extension(ext);
                                        self.extensions_cache = self.ext_host.snapshot();
                                        self.load_unpacked_path.clear();
                                    }
                                }
                            });
                        });
                });
        }

        if self.show_vault_modal {
            egui::Area::new(egui::Id::unique("vault_popup"))
                .anchor(egui::Align2::RIGHT_TOP, Vec2::new(-85.0, 74.0))
                .show(ctx, |ui| {
                    Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 248))
                        .stroke(Stroke::new(1.0, theme::ACCENT_CYAN))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(310.0);
                            ui.label(
                                RichText::new("Biometric Password Vault")
                                    .strong()
                                    .size(13.0)
                                    .color(theme::ACCENT_CYAN),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "Gate: {} · AES-256-GCM + Argon2id",
                                    self.biometric_gate.platform_name()
                                ))
                                .family(FontFamily::Monospace)
                                .size(10.5)
                                .color(theme::ACCENT_TEAL),
                            );
                            ui.separator();

                            if let Some(vault) = &self.vault {
                                if let Ok(items) = vault.list_summaries() {
                                    for item in items {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} — {} ({})",
                                                item.origin, item.username, item.password_masked
                                            ))
                                            .family(FontFamily::Monospace)
                                            .size(10.5)
                                            .color(theme::TEXT_MUTED),
                                        );
                                    }
                                }
                                ui.separator();
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.vault_new_origin)
                                        .desired_width(280.0)
                                        .hint_text("https://example.com"),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.vault_new_user)
                                        .desired_width(280.0)
                                        .hint_text("Username / email"),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.vault_new_pass)
                                        .password(true)
                                        .desired_width(280.0)
                                        .hint_text("Credential secret"),
                                );
                                if ui.button("Save Encrypted Credential").clicked()
                                    && !self.vault_new_user.is_empty()
                                    && !self.vault_new_pass.is_empty()
                                {
                                    let _ = vault.save_credential(&VaultCredential {
                                        origin: self.vault_new_origin.clone(),
                                        username: self.vault_new_user.clone(),
                                        password: self.vault_new_pass.clone(),
                                    });
                                    self.vault_new_user.clear();
                                    self.vault_new_pass.clear();
                                }
                            }
                        });
                });
        }
    }
}

impl eframe::App for TerminOsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_network_results(&ctx);
        self.poll_agent_commands();

        if self.last_telemetry_refresh.elapsed().as_secs_f32() >= 1.0 {
            self.tabs.hibernate_expired();
            self.telemetry = self.tabs.telemetry(
                self.net.blocked_count(),
                self.net.cache_hits(),
                self.net.network_fetches(),
            );
            self.last_telemetry_refresh = std::time::Instant::now();
        }

        self.draw_consumer_top_chrome(ui);
        self.draw_bottom_telemetry_bar(ui);
        self.draw_devtools_panel(ui);
        self.draw_central_viewport(ui);

        let screen_rect = ctx.content_rect();
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("frameless_outer_border"),
        ))
        .rect_stroke(
            screen_rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, theme::BORDER_SUBTLE),
            StrokeKind::Inside,
        );
    }
}

const LOGIN_DEMO_HTML: &str = r#"
<!doctype html>
<html>
  <head>
    <title>Next.js Studio Login — TerminOS</title>
    <style>
      main { display: flex; flex-direction: column; width: 460px; padding: 24px; gap: 12px; }
      h1 { font-size: 24px; }
      p { font-size: 14px; }
    </style>
  </head>
  <body>
    <main id="auth-card">
      <h1>Sign in to TerminOS Studio</h1>
      <p>Zero-Copy Arena DOM + Biometric Windows Hello Autofill Demo</p>
      <form id="login" action="/session">
        <input id="email" type="email" placeholder="parth@terminos.dev" />
        <input id="password" type="password" placeholder="Secret passphrase" />
        <button id="submit-btn" type="submit">Sign In</button>
      </form>
      <a href="terminos://home">Return to Comet 3D Home</a>
    </main>
    <script>
      console.log("[Boa Tier 0] Login Studio hydrated cleanly");
    </script>
  </body>
</html>
"#;

fn build_ai_briefing_html(query: &str, telemetry: &BrowserTelemetry) -> String {
    format!(
        r#"<!doctype html>
<html>
  <head><title>TerminOS AI — {}</title></head>
  <body>
    <main id="ai-response">
      <h1>TerminOS AI Command Briefing</h1>
      <p>Query: {}</p>
      <p>Engine Telemetry: {} tabs open ({} hibernated at 0.0 MB) · {:.2} MB total tab engine · {} ads/trackers blocked.</p>
      <a href="https://duckduckgo.com/?q={}">Search Web via DuckDuckGo</a>
    </main>
  </body>
</html>"#,
        escape_html(query),
        escape_html(query),
        telemetry.total_tabs,
        telemetry.hibernated_tabs,
        telemetry.estimated_tab_ram_mb(),
        telemetry.blocked_requests,
        query.replace(' ', "+"),
    )
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn resolve_href(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("terminos://")
    {
        return href.to_string();
    }
    if let Ok(base_url) = url::Url::parse(base) {
        if let Ok(joined) = base_url.join(href) {
            return joined.to_string();
        }
    }
    href.to_string()
}

fn normalize_target(raw: &str, mode: OmniboxMode) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "terminos://home".into();
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("terminos://")
    {
        return trimmed.to_string();
    }
    if trimmed.contains('.') && !trimmed.contains(' ') {
        return format!("https://{trimmed}");
    }
    match mode {
        OmniboxMode::AskAi => format!("terminos://ai?q={}", trimmed.replace(' ', "+")),
        OmniboxMode::Web => format!("https://duckduckgo.com/?q={}", trimmed.replace(' ', "+")),
    }
}

fn derive_title(url: &str) -> String {
    if url == "terminos://home" {
        return "TerminOS Home".into();
    }
    if url == "terminos://login-demo" {
        return "Vault Demo".into();
    }
    if url == "terminos://benchmark" {
        return "25-Tab Bench".into();
    }
    if url.starts_with("terminos://ai") {
        return "TerminOS AI".into();
    }
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(host) = parsed.host_str() {
            return host.trim_start_matches("www.").to_string();
        }
    }
    url.to_string()
}

fn load_texture_from_path(ctx: &egui::Context, name: &str, path: &Path) -> Option<TextureHandle> {
    let img = image::open(path).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let pixels = img.into_raw();
    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
    Some(ctx.load_texture(name, color_image, TextureOptions::LINEAR))
}

fn load_window_icon(path: &Path) -> Option<egui::IconData> {
    let img = image::open(path)
        .ok()?
        .resize_exact(64, 64, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width: 64,
        height: 64,
    })
}
