//! Frameless ultra-compact single-line TerminOS Browser UI wired to pure-Rust
//! Net/AdBlock, SlotMap Arena DOM/Taffy, Boa JS, Tab Hibernation, Biometric Vault,
//! CDP DevTools, and Manifest V3 Extension Host.

pub mod orbital3d;
pub mod theme;

use browser_core::{
    BiometricGate, BiometricOutcome, BrowserPaths, BrowserTelemetry, Origin, OutgoingRequest,
    ResourceKind, TabId,
};
use browser_devtools::{CdpDispatcher, CdpRequest, DevToolsTab};
use browser_dom::{DetectedLoginForm, PaintKind};
use browser_extensions::{
    load_extensions_from_dir, load_unpacked_extension, ExtensionHost, ExtensionNetworkBridge,
    LoadedExtension,
};
use browser_net::NetworkPipeline;
use browser_tabs::{TabLifecycleState, TabManager};
use browser_vault::{PasswordVault, PlatformBiometricGate, VaultCredential};
use egui::{
    Align, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Pos2, Rect, RichText,
    ScrollArea, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2, ViewportBuilder,
    ViewportCommand,
};
use orbital3d::OrbitalScene3D;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{mpsc, Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OmniboxMode {
    Web,
    AskAi,
}

enum FetchResultMsg {
    Html {
        tab_id: TabId,
        url: String,
        body: Vec<u8>,
        from_cache: bool,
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
    fetch_tx: mpsc::Sender<FetchResultMsg>,
    fetch_rx: mpsc::Receiver<FetchResultMsg>,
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
    pub fn new(cc: &eframe::CreationContext<'_>, paths: BrowserPaths) -> Self {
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
        if let Some(v) = &vault {
            if !v.has_credential_for("https://app.terminos.dev/login") {
                let _ = v.save_credential(&VaultCredential {
                    origin: "https://app.terminos.dev/login".into(),
                    username: "parth@terminos.dev".into(),
                    password: "TerminOS-ZeroCopy-Pass!2026".into(),
                });
            }
        }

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
            t.load_html("https://app.terminos.dev/login", LOGIN_DEMO_HTML.as_bytes(), 920.0);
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

        Self {
            paths,
            tabs,
            net,
            tokio_rt,
            vault,
            biometric_gate: PlatformBiometricGate {
                allow_unavailable_fallback: true,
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
            fetch_tx,
            fetch_rx,
            orbital_scene: OrbitalScene3D::default(),
            hero_texture,
            icon_texture,
            banner_texture,
            is_maximized: false,
            status_toast: None,
            benchmark_summary: None,
            telemetry,
            last_telemetry_refresh: std::time::Instant::now(),
        }
    }

    pub fn launch(paths: BrowserPaths) -> eframe::Result<()> {
        let icon = load_window_icon(&paths.assets_dir.join("terminos_app_icon.jpg"));
        let mut viewport = ViewportBuilder::default()
            .with_title("TerminOS Browser")
            .with_decorations(false)
            .with_inner_size([1360.0, 840.0])
            .with_min_inner_size([920.0, 560.0]);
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
            Box::new(move |cc| Ok(Box::new(TerminOsApp::new(cc, paths)))),
        )
    }

    fn navigate_active_to(&mut self, target: &str) {
        let normalized = normalize_target(target, self.omnibox_mode);
        let title = derive_title(&normalized);
        let active_id = self.tabs.active_tab;

        if let Some(active) = self.tabs.active_mut() {
            active.url = normalized.clone();
            active.title = title;
            active.history.push(normalized.clone());
            active.history_index = active.history.len().saturating_sub(1);
            active.last_active = std::time::Instant::now();
        }
        self.omnibox_text = normalized.clone();

        if normalized == "terminos://login-demo" || normalized == "https://app.terminos.dev/login" {
            if let Some(active) = self.tabs.active_mut() {
                active.load_html(&normalized, LOGIN_DEMO_HTML.as_bytes(), 920.0);
            }
            self.run_extensions_for_active();
            return;
        }

        if normalized == "terminos://benchmark" {
            self.run_live_25_tab_benchmark();
            return;
        }

        if normalized.starts_with("terminos://ai") {
            let query = normalized.split("q=").nth(1).unwrap_or("TerminOS Engine").replace('+', " ");
            let html = build_ai_briefing_html(&query, &self.telemetry);
            if let Some(active) = self.tabs.active_mut() {
                active.load_html(&normalized, html.as_bytes(), 920.0);
            }
            return;
        }

        if normalized == "terminos://home" {
            return;
        }

        // Async HTTP fetch through NetworkPipeline (AdBlock -> redb cache -> reqwest)
        let net = Arc::clone(&self.net);
        let tx = self.fetch_tx.clone();
        let url_clone = normalized.clone();
        self.status_toast = Some(format!("Fetching {url_clone}..."));
        self.tokio_rt.spawn(async move {
            let req = OutgoingRequest {
                url: url_clone.clone(),
                source_url: "terminos://home".into(),
                kind: ResourceKind::Document,
                method: "GET".into(),
            };
            match net.fetch(req, false).await {
                Ok(doc) => {
                    let _ = tx.send(FetchResultMsg::Html {
                        tab_id: active_id,
                        url: doc.url,
                        body: doc.body,
                        from_cache: doc.from_cache,
                    });
                }
                Err(err) => {
                    let _ = tx.send(FetchResultMsg::Error {
                        tab_id: active_id,
                        url: url_clone,
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    fn poll_network_results(&mut self) {
        while let Ok(msg) = self.fetch_rx.try_recv() {
            match msg {
                FetchResultMsg::Html {
                    tab_id,
                    url,
                    body,
                    from_cache,
                } => {
                    if let Some(tab) = self.tabs.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.load_html(&url, &body, 920.0);
                        // Sync origin localStorage from redb into Boa JS context
                        if let (Ok(origin), Some(js)) = (Origin::from_url(&url), tab.js.as_mut()) {
                            if let Ok(kv) = self.net.store.get_local_storage(&origin) {
                                js.set_local_storage(kv);
                            }
                        }
                    }
                    self.status_toast = Some(if from_cache {
                        format!("Served {url} from redb disk cache (0ms network)")
                    } else {
                        format!("Rendered {url} via zero-copy Arena DOM + Taffy")
                    });
                    self.run_extensions_for_active();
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
                        tab.load_html(&url, err_html.as_bytes(), 920.0);
                    }
                    self.status_toast = Some(message);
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
                        let _ = js.eval_raw(&format!(
                            "console.log('[Ext:{}] {}')",
                            l.extension_id,
                            l.message.replace('\'', "\\'")
                        ));
                    }
                }
            }
        }
    }

    fn run_live_25_tab_benchmark(&mut self) {
        let html = br#"<html><head><title>Benchmark Tab</title></head><body><main class='card'><h1>TerminOS Tab</h1><p>Arena DOM + Boa Bytecode</p></main><script>let x = 21 * 2;</script></body></html>"#;
        let mut created = Vec::new();
        for i in 1..=25 {
            let url = format!("https://bench-{i}.terminos.local/");
            let id = self.tabs.open_tab(&url, format!("Bench {i}"), false);
            if let Some(t) = self.tabs.tabs.iter_mut().find(|t| t.id == id) {
                t.load_html(&url, html, 960.0);
            }
            created.push(id);
        }
        let before_mb: f64 = self
            .tabs
            .tabs
            .iter()
            .map(|t| t.footprint.total_mb())
            .sum();
        let freed = self.tabs.hibernate_inactive();
        let after_mb: f64 = self
            .tabs
            .tabs
            .iter()
            .map(|t| t.footprint.total_mb())
            .sum();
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

    fn draw_single_line_top_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let bar_frame = Frame::NONE
            .fill(theme::BG_CHROME)
            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
            .inner_margin(Margin::symmetric(8, 4));

        egui::Panel::top("terminos_single_line_top_bar")
            .exact_size(38.0)
            .frame(bar_frame)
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
                    ui.spacing_mut().item_spacing.x = 5.0;

                    if let Some(tex) = &self.icon_texture {
                        let img = egui::Image::new((tex.id(), Vec2::splat(22.0)))
                            .corner_radius(CornerRadius::same(11));
                        if ui.add(egui::Button::image(img).frame(false)).clicked() {
                            self.navigate_active_to("terminos://home");
                        }
                    } else {
                        ui.colored_label(theme::ACCENT_CYAN, "◉");
                    }

                    if ui
                        .add(
                            egui::Button::new(RichText::new("←").size(13.0).color(theme::TEXT_MUTED))
                                .fill(Color32::TRANSPARENT)
                                .min_size(Vec2::new(22.0, 24.0)),
                        )
                        .on_hover_text("Back")
                        .clicked()
                    {
                        if let Some(tab) = self.tabs.active_mut() {
                            if tab.history_index > 0 {
                                tab.history_index -= 1;
                                let u = tab.history[tab.history_index].clone();
                                tab.url = u.clone();
                                tab.title = derive_title(&u);
                                self.omnibox_text = u;
                            }
                        }
                    }

                    if ui
                        .add(
                            egui::Button::new(RichText::new("→").size(13.0).color(theme::TEXT_DIM))
                                .fill(Color32::TRANSPARENT)
                                .min_size(Vec2::new(22.0, 24.0)),
                        )
                        .on_hover_text("Forward")
                        .clicked()
                    {
                        if let Some(tab) = self.tabs.active_mut() {
                            if tab.history_index + 1 < tab.history.len() {
                                tab.history_index += 1;
                                let u = tab.history[tab.history_index].clone();
                                tab.url = u.clone();
                                tab.title = derive_title(&u);
                                self.omnibox_text = u;
                            }
                        }
                    }

                    if ui
                        .add(
                            egui::Button::new(RichText::new("↻").size(13.0).color(theme::TEXT_MUTED))
                                .fill(Color32::TRANSPARENT)
                                .min_size(Vec2::new(22.0, 24.0)),
                        )
                        .on_hover_text("Reload active tab")
                        .clicked()
                    {
                        let target = self
                            .tabs
                            .active()
                            .map(|t| t.url.clone())
                            .unwrap_or_else(|| "terminos://home".into());
                        self.navigate_active_to(&target);
                    }

                    // Compact horizontal tab strip
                    let available_w = ui.available_width();
                    let tab_strip_max = (available_w * 0.42).max(260.0);
                    let mut switch_target: Option<TabId> = None;
                    let mut close_target: Option<TabId> = None;
                    let mut open_new_tab = false;

                    ui.allocate_ui_with_layout(
                        Vec2::new(tab_strip_max, 28.0),
                        egui::Layout::left_to_right(Align::Center),
                        |ui| {
                            ScrollArea::horizontal()
                                .id_salt("compact_tab_strip")
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                )
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for tab in &self.tabs.tabs {
                                        let is_active = tab.id == self.tabs.active_tab;
                                        let is_hibernated =
                                            tab.state == TabLifecycleState::Hibernated;
                                        let ram_label = if is_hibernated {
                                            "💤 0 MB".to_string()
                                        } else {
                                            format!("{:.1} MB", tab.footprint.total_mb())
                                        };
                                        let short_title: String =
                                            tab.title.chars().take(13).collect();
                                        let pill_text = format!("{short_title} · {ram_label}");

                                        let fill = if is_active {
                                            theme::BG_SURFACE_LOWEST
                                        } else {
                                            theme::BG_SURFACE
                                        };
                                        let stroke = if is_active {
                                            Stroke::new(1.0, theme::ACCENT_CYAN)
                                        } else {
                                            Stroke::new(1.0, theme::BORDER_SUBTLE)
                                        };
                                        let text_color = if is_active {
                                            theme::ACCENT_CYAN
                                        } else if is_hibernated {
                                            theme::TEXT_DIM
                                        } else {
                                            theme::TEXT_MUTED
                                        };

                                        let resp = Frame::NONE
                                            .fill(fill)
                                            .stroke(stroke)
                                            .corner_radius(CornerRadius::same(5))
                                            .inner_margin(Margin::symmetric(7, 3))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 4.0;
                                                    if is_active {
                                                        ui.colored_label(theme::ACCENT_CYAN, "•");
                                                    }
                                                    let lbl = ui.add(
                                                        egui::Label::new(
                                                            RichText::new(pill_text)
                                                                .family(FontFamily::Monospace)
                                                                .size(11.0)
                                                                .color(text_color),
                                                        )
                                                        .sense(Sense::click()),
                                                    );
                                                    if lbl.clicked() {
                                                        switch_target = Some(tab.id);
                                                    }
                                                    if self.tabs.tabs.len() > 1
                                                        && ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("×")
                                                                        .size(11.0)
                                                                        .color(theme::TEXT_DIM),
                                                                )
                                                                .fill(Color32::TRANSPARENT)
                                                                .frame(false),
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

                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("+")
                                                    .size(13.0)
                                                    .color(theme::ACCENT_CYAN),
                                            )
                                            .fill(theme::BG_SURFACE)
                                            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                            .corner_radius(CornerRadius::same(5))
                                            .min_size(Vec2::new(22.0, 22.0)),
                                        )
                                        .on_hover_text("New Tab")
                                        .clicked()
                                    {
                                        open_new_tab = true;
                                    }
                                });
                        },
                    );

                    if let Some(id) = switch_target {
                        self.tabs.switch_to(id);
                        if let Some(active) = self.tabs.active() {
                            self.omnibox_text = active.url.clone();
                        }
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

                    let right_cluster_width = 232.0;
                    let omnibox_w = (ui.available_width() - right_cluster_width).max(180.0);

                    // Center Omnibox Pill
                    Frame::NONE
                        .fill(theme::BG_SURFACE_LOWEST)
                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(13))
                        .inner_margin(Margin::symmetric(8, 2))
                        .show(ui, |ui| {
                            ui.set_width(omnibox_w);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.colored_label(theme::ACCENT_CYAN, "🔒");
                                let input_w = (omnibox_w - 175.0).max(60.0);
                                let edit = ui.add(
                                    egui::TextEdit::singleline(&mut self.omnibox_text)
                                        .frame(Frame::NONE)
                                        .desired_width(input_w)
                                        .font(FontId::new(12.0, FontFamily::Proportional))
                                        .hint_text("Ask AI or enter URL..."),
                                );
                                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                    let target = self.omnibox_text.clone();
                                    self.navigate_active_to(&target);
                                }

                                let mode_lbl = match self.omnibox_mode {
                                    OmniboxMode::AskAi => "Ask AI",
                                    OmniboxMode::Web => "Web",
                                };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(mode_lbl)
                                                .size(10.5)
                                                .color(theme::BG_CANVAS)
                                                .strong(),
                                        )
                                        .fill(theme::ACCENT_CYAN)
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(Vec2::new(44.0, 18.0)),
                                    )
                                    .on_hover_text("Toggle Web URL / Ask AI mode")
                                    .clicked()
                                {
                                    self.omnibox_mode = match self.omnibox_mode {
                                        OmniboxMode::AskAi => OmniboxMode::Web,
                                        OmniboxMode::Web => OmniboxMode::AskAi,
                                    };
                                }

                                Frame::NONE
                                    .fill(Color32::from_rgba_unmultiplied(16, 185, 129, 24))
                                    .stroke(Stroke::new(
                                        1.0,
                                        Color32::from_rgba_unmultiplied(16, 185, 129, 80),
                                    ))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(5, 1))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "🛡 {}",
                                                self.net.blocked_count()
                                            ))
                                            .family(FontFamily::Monospace)
                                            .size(10.5)
                                            .color(theme::ACCENT_EMERALD),
                                        );
                                    });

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
                                let star_color = if is_bookmarked {
                                    theme::ACCENT_AMBER
                                } else {
                                    theme::TEXT_DIM
                                };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("★").size(12.5).color(star_color),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .frame(false),
                                    )
                                    .on_hover_text("Bookmark page (saved in redb)")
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

                    // Right Controls + Frameless Window Buttons
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;

                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("×").size(14.0).color(theme::TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .min_size(Vec2::new(24.0, 24.0)),
                            )
                            .on_hover_text("Close TerminOS Browser")
                            .clicked()
                        {
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }

                        let max_icon = if self.is_maximized { "❐" } else { "□" };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(max_icon).size(12.0).color(theme::TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .min_size(Vec2::new(24.0, 24.0)),
                            )
                            .on_hover_text("Maximize / Restore")
                            .clicked()
                        {
                            self.is_maximized = !self.is_maximized;
                            ctx.send_viewport_cmd(ViewportCommand::Maximized(self.is_maximized));
                        }

                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("—").size(12.0).color(theme::TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .min_size(Vec2::new(24.0, 24.0)),
                            )
                            .on_hover_text("Minimize")
                            .clicked()
                        {
                            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                        }

                        ui.separator();

                        let dev_fill = if self.show_devtools {
                            Color32::from_rgba_unmultiplied(34, 211, 238, 40)
                        } else {
                            Color32::TRANSPARENT
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("</>")
                                        .family(FontFamily::Monospace)
                                        .size(11.0)
                                        .color(if self.show_devtools {
                                            theme::ACCENT_CYAN
                                        } else {
                                            theme::TEXT_MUTED
                                        }),
                                )
                                .fill(dev_fill)
                                .corner_radius(CornerRadius::same(5))
                                .min_size(Vec2::new(30.0, 24.0)),
                            )
                            .on_hover_text("Toggle DevTools Inspect Mode")
                            .clicked()
                        {
                            self.show_devtools = !self.show_devtools;
                        }

                        let ext_fill = if self.show_extensions_popup {
                            Color32::from_rgba_unmultiplied(124, 58, 237, 50)
                        } else {
                            Color32::TRANSPARENT
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new("🧩").size(13.0).color(
                                    if self.show_extensions_popup {
                                        theme::ACCENT_CYAN
                                    } else {
                                        theme::TEXT_MUTED
                                    },
                                ))
                                .fill(ext_fill)
                                .corner_radius(CornerRadius::same(5))
                                .min_size(Vec2::new(26.0, 24.0)),
                            )
                            .on_hover_text("Extensions (Manifest V3)")
                            .clicked()
                        {
                            self.show_extensions_popup = !self.show_extensions_popup;
                            self.extensions_cache = self.ext_host.snapshot();
                        }

                        Frame::NONE
                            .fill(theme::BG_SURFACE)
                            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(6, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("PV")
                                        .family(FontFamily::Monospace)
                                        .size(10.5)
                                        .color(theme::ACCENT_CYAN),
                                );
                            });

                        if ui
                            .add(
                                egui::Button::new(RichText::new("🔐").size(13.0).color(
                                    if self.show_vault_modal {
                                        theme::ACCENT_CYAN
                                    } else {
                                        theme::TEXT_MUTED
                                    },
                                ))
                                .fill(Color32::TRANSPARENT)
                                .min_size(Vec2::new(24.0, 24.0)),
                            )
                            .on_hover_text("Biometric Password Vault")
                            .clicked()
                        {
                            self.show_vault_modal = !self.show_vault_modal;
                        }
                    });
                });
            });
    }

    fn draw_bottom_telemetry_bar(&mut self, ui: &mut egui::Ui) {
        let footer_frame = Frame::NONE
            .fill(Color32::from_rgb(7, 10, 18))
            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
            .inner_margin(Margin::symmetric(12, 4));

        egui::Panel::bottom("terminos_telemetry_footer")
            .exact_size(26.0)
            .frame(footer_frame)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mono = |txt: String, col: Color32| {
                        RichText::new(txt)
                            .family(FontFamily::Monospace)
                            .size(11.0)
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
                                            let line = format!(
                                                "{indent}<{}{id_part} {}>",
                                                node.tag, node.key
                                            );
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
                                                self.devtools_selected_node =
                                                    Some(node.key.clone());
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
                                            "Node: <{}> {}\nPosition: ({:.0}, {:.0})\nDimensions: {:.0}×{:.0}px\nDisplay: {}",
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
                                        RichText::new(format!(
                                            "[{}] {}",
                                            entry.level, entry.message
                                        ))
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
                                            920.0,
                                        );
                                        if let Some(res) = cdp_resp.result {
                                            if let Some(js) = &mut tab.js {
                                                let val = res["result"]["value"]
                                                    .as_str()
                                                    .unwrap_or("undefined");
                                                let _ = js.eval_raw(&format!(
                                                    "console.log('=> {}')",
                                                    val.replace('\'', "\\'")
                                                ));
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
                            ui.label(
                                RichText::new(format!(
                                    "Tab: {} ({:?})\nDOM Arena: {} KB\nString Interner: {} KB\nTaffy Layout: {} KB\nBoa JS Heap: {} KB\nBytecode Cache: {} KB\nOS Process RSS: {:.1} MB",
                                    tab.title,
                                    tab.state,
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
        let central_frame = Frame::NONE.fill(theme::BG_CANVAS);
        egui::CentralPanel::default()
            .frame(central_frame)
            .show(ui, |ui| {
                let active_url = self
                    .tabs
                    .active()
                    .map(|t| t.url.clone())
                    .unwrap_or_else(|| "terminos://home".into());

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
                Color32::from_rgba_unmultiplied(255, 255, 255, 95),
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
            ui.add_space(16.0);
            let (orb_rect, _) = ui.allocate_exact_size(Vec2::new(260.0, 210.0), Sense::hover());
            self.orbital_scene
                .paint(ui.painter(), orb_rect, elapsed, pointer_norm);

            ui.label(
                RichText::new("TerminOS Browser")
                    .size(30.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.label(
                RichText::new("Pure Rust Engine · Zero-Copy DOM · Boa Bytecode")
                    .family(FontFamily::Monospace)
                    .size(12.5)
                    .color(theme::TEXT_MUTED),
            );
            ui.add_space(8.0);

            Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 230))
                .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(12, 4))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "● Saving {:.2} GB vs Chromium · {} tabs hibernated",
                            self.telemetry.estimated_savings_vs_chromium_gb(),
                            self.telemetry.hibernated_tabs
                        ))
                        .family(FontFamily::Monospace)
                        .size(11.5)
                        .color(theme::ACCENT_TEAL),
                    );
                });

            ui.add_space(16.0);

            Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(24, 27, 38, 215))
                .stroke(Stroke::new(1.0, theme::ACCENT_CYAN))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(640.0_f32.min(rect.width() - 48.0));
                    ui.horizontal(|ui| {
                        ui.colored_label(theme::ACCENT_CYAN, "✦");
                        let prompt_edit = ui.add(
                            egui::TextEdit::singleline(&mut self.ai_prompt_text)
                                .frame(Frame::NONE)
                                .desired_width(510.0_f32.min(rect.width() - 180.0))
                                .font(FontId::new(14.5, FontFamily::Proportional))
                                .hint_text("Ask anything or enter a URL..."),
                        );
                        let run_clicked = ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Run →")
                                        .size(13.0)
                                        .strong()
                                        .color(theme::BG_CANVAS),
                                )
                                .fill(theme::ACCENT_CYAN)
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(72.0, 30.0)),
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

                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                        for (label, action) in [
                            ("⚡ Fast Web", "https://example.com"),
                            ("🛡 Ad-Free Test", "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js"),
                            ("🧠 25-Tab Benchmark", "terminos://benchmark"),
                            ("🔐 Vault Autofill Demo", "terminos://login-demo"),
                        ] {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(label)
                                            .family(FontFamily::Monospace)
                                            .size(11.0)
                                            .color(theme::TEXT_MUTED),
                                    )
                                    .fill(theme::BG_SURFACE_HIGH)
                                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(12)),
                                )
                                .clicked()
                            {
                                self.navigate_active_to(action);
                            }
                        }
                    });
                });

            ui.add_space(18.0);

            ui.horizontal_wrapped(|ui| {
                let card_w = 118.0;
                let total_row_w = card_w * 5.0 + 40.0;
                if rect.width() > total_row_w {
                    ui.add_space((rect.width() - total_row_w) * 0.5);
                }
                for (title, sub, url) in [
                    ("Example.com", "Live HTTP/DOM", "https://example.com"),
                    ("Vault Login", "Windows Hello", "terminos://login-demo"),
                    ("25-Tab Bench", "Hibernation", "terminos://benchmark"),
                    ("Rust Lang", "rust-lang.org", "https://www.rust-lang.org"),
                    ("Localhost", ":3000 Next.js", "http://localhost:3000"),
                ] {
                    let tile = Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(18, 22, 34, 220))
                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(10, 12))
                        .show(ui, |ui| {
                            ui.set_width(card_w - 20.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new(title)
                                        .size(12.5)
                                        .strong()
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.add_space(2.0);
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
                ui.add_space(10.0);
                ui.label(
                    RichText::new(toast)
                        .family(FontFamily::Monospace)
                        .size(11.0)
                        .color(theme::ACCENT_EMERALD),
                );
            }
        });
    }

    fn draw_rendered_dom_viewport(&mut self, ui: &mut egui::Ui, url: &str) {
        if let Some(banner_tex) = &self.banner_texture {
            let rect = ui.max_rect();
            ui.painter().image(
                banner_tex.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::from_rgba_unmultiplied(255, 255, 255, 24),
            );
        }

        let mut clicked_link: Option<String> = None;
        let mut autofill_requested: Option<DetectedLoginForm> = None;

        let detected_forms: Vec<DetectedLoginForm> = self
            .tabs
            .active()
            .and_then(|t| t.dom.as_ref())
            .map(|d| d.detect_login_forms())
            .unwrap_or_default();

        let has_saved_cred = self
            .vault
            .as_ref()
            .is_some_and(|v| v.has_credential_for(url));

        ScrollArea::vertical()
            .id_salt("rendered_dom_scroll")
            .show(ui, |ui| {
                ui.add_space(20.0);

                if let Some(bench) = &self.benchmark_summary {
                    if url == "terminos://benchmark" {
                        ui.vertical_centered(|ui| {
                            Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 235))
                                .stroke(Stroke::new(1.0, theme::ACCENT_CYAN))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::same(20))
                                .show(ui, |ui| {
                                    ui.set_width(680.0);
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
                        ui.add_space(16.0);
                    }
                }

                // Render Biometric Autofill Banner when <form> + <input type="password"> detected
                if !detected_forms.is_empty() && has_saved_cred {
                    ui.vertical_centered(|ui| {
                        Frame::NONE
                            .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 240))
                            .stroke(Stroke::new(1.0, theme::ACCENT_CYAN))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_width(520.0);
                                ui.horizontal(|ui| {
                                    ui.colored_label(theme::ACCENT_CYAN, "🔐");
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
                    ui.add_space(12.0);
                }

                // Render parsed Arena DOM + Taffy Layout Boxes cleanly
                let boxes = self
                    .tabs
                    .active()
                    .and_then(|t| t.dom.as_ref())
                    .map(|d| d.layout_boxes.clone())
                    .unwrap_or_default();

                ui.vertical_centered(|ui| {
                    Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 232))
                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::same(24))
                        .show(ui, |ui| {
                            ui.set_width(720.0_f32.min(ui.available_width() - 48.0));
                            if boxes.is_empty() {
                                ui.label(
                                    RichText::new(format!("Waiting for document: {url}"))
                                        .size(15.0)
                                        .color(theme::TEXT_MUTED),
                                );
                            }
                            for b in &boxes {
                                match &b.kind {
                                    PaintKind::Container => {}
                                    PaintKind::Text { text } => {
                                        if !text.is_empty() {
                                            let sz = b.style.font_size_px.clamp(12.0, 28.0);
                                            let col = Color32::from_rgba_unmultiplied(
                                                b.style.color.r,
                                                b.style.color.g,
                                                b.style.color.b,
                                                b.style.color.a,
                                            );
                                            let mut rt = RichText::new(text).size(sz).color(col);
                                            if sz >= 19.0 {
                                                rt = rt.strong();
                                            }
                                            ui.label(rt);
                                            ui.add_space(4.0);
                                        }
                                    }
                                    PaintKind::Link { text, href } => {
                                        if ui
                                            .link(
                                                RichText::new(text)
                                                    .size(b.style.font_size_px)
                                                    .color(theme::ACCENT_CYAN),
                                            )
                                            .clicked()
                                        {
                                            clicked_link = Some(href.clone());
                                        }
                                    }
                                    PaintKind::Input {
                                        placeholder,
                                        value,
                                        is_password,
                                        ..
                                    } => {
                                        let buf = self
                                            .input_buffers
                                            .entry(b.node_key.clone())
                                            .or_insert_with(|| value.clone());
                                        if !value.is_empty() && buf != value {
                                            *buf = value.clone();
                                        }
                                        ui.add(
                                            egui::TextEdit::singleline(buf)
                                                .password(*is_password)
                                                .desired_width(360.0)
                                                .hint_text(placeholder),
                                        );
                                        ui.add_space(6.0);
                                    }
                                    PaintKind::Button { label } => {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(label)
                                                        .size(13.0)
                                                        .strong()
                                                        .color(theme::BG_CANVAS),
                                                )
                                                .fill(theme::ACCENT_CYAN)
                                                .corner_radius(CornerRadius::same(6))
                                                .min_size(Vec2::new(140.0, 32.0)),
                                            )
                                            .clicked()
                                        {
                                            self.status_toast =
                                                Some(format!("Submitted action: {label}"));
                                        }
                                        ui.add_space(6.0);
                                    }
                                }
                            }
                        });
                });
            });

        if let Some(_form) = autofill_requested {
            if let Some(vault) = &self.vault {
                if let Some(tab) = self.tabs.active_mut() {
                    if let Some(doc) = tab.dom.as_mut() {
                        match vault.detect_and_autofill(doc, &self.biometric_gate, 920.0) {
                            Ok(Some((filled, BiometricOutcome::Verified { method }))) => {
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

        if let Some(href) = clicked_link {
            let resolved = resolve_href(url, &href);
            self.navigate_active_to(&resolved);
        }
    }

    fn draw_floating_popovers(&mut self, ctx: &egui::Context) {
        if self.show_extensions_popup {
            egui::Area::new(egui::Id::unique("extensions_popup"))
                .anchor(egui::Align2::RIGHT_TOP, Vec2::new(-80.0, 44.0))
                .show(ctx, |ui| {
                    Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 246))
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
                .anchor(egui::Align2::RIGHT_TOP, Vec2::new(-140.0, 44.0))
                .show(ctx, |ui| {
                    Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(11, 16, 27, 246))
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
                                        .hint_text("Password"),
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
        self.poll_network_results();

        if self.last_telemetry_refresh.elapsed().as_secs_f32() >= 1.0 {
            self.tabs.hibernate_expired();
            self.telemetry = self.tabs.telemetry(
                self.net.blocked_count(),
                self.net.cache_hits(),
                self.net.network_fetches(),
            );
            self.last_telemetry_refresh = std::time::Instant::now();
        }

        self.draw_single_line_top_bar(ui);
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
      h1 { color: #e0e2f1; font-size: 22px; }
      p { color: #bbc9cd; font-size: 13px; }
    </style>
  </head>
  <body>
    <main id="auth-card">
      <h1>Sign in to TerminOS Studio</h1>
      <p>Zero-Copy Arena DOM + Biometric Windows Hello Autofill Demo</p>
      <form id="login" action="/session">
        <input id="email" type="email" placeholder="parth@terminos.dev" />
        <input id="password" type="password" placeholder="Password" />
        <button id="submit-btn">Sign In</button>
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
      <a href="https://duckduckgo.com/?q={}">Search Web via DuckDuckGo →</a>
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
