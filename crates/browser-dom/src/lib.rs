//! Zero-copy HTML/CSS parsing, SlotMap arena-allocated DOM, and `taffy` Flexbox/Grid layout.

pub mod arena;
pub mod css;
pub mod layout;

pub use arena::{DomArena, DomNode, ElementData, NodeKind};
pub use css::{BoxEdges, ComputedStyle, CssDisplay, CssFlexDirection, RgbaColor, Stylesheet};
pub use layout::{
    compute_layout, compute_layout_with_theme, LayoutBox, LayoutEngineResult, PaintKind,
};

use browser_core::TabMemoryFootprint;
use serde::{Deserialize, Serialize};
use slotmap::{new_key_type, Key};

new_key_type! {
    pub struct NodeKey;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputedRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DomNodeSummary {
    pub key: String,
    pub tag: String,
    pub id_attr: Option<String>,
    pub classes: Vec<String>,
    pub depth: usize,
    pub bounds: ComputedRect,
    pub display: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedLoginForm {
    pub form_key: String,
    pub action: String,
    pub username_node: Option<NodeKey>,
    pub password_node: NodeKey,
    pub username_value: String,
    pub password_value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HiddenFormInput {
    pub form_key: Option<String>,
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalLink {
    pub index: usize,
    pub text: String,
    pub href: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalInput {
    pub node_key: String,
    pub input_type: String,
    pub placeholder: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalPageSnapshot {
    pub url: String,
    pub title: String,
    pub text_lines: Vec<String>,
    pub links: Vec<TerminalLink>,
    pub inputs: Vec<TerminalInput>,
    pub buttons: Vec<String>,
}

/// Complete arena-backed document owning parsed DOM, stylesheets, Taffy layout boxes, and scripts.
pub struct DomDocument {
    pub url: String,
    pub title: String,
    pub arena: DomArena,
    pub stylesheets: Vec<Stylesheet>,
    pub stylesheet_urls: Vec<String>,
    pub script_urls: Vec<String>,
    pub image_urls: Vec<String>,
    pub layout_boxes: Vec<LayoutBox>,
    pub hidden_form_inputs: Vec<HiddenFormInput>,
    pub inspector_summaries: Vec<DomNodeSummary>,
    pub cached_login_forms: Vec<DetectedLoginForm>,
    pub layout_tree_bytes: usize,
    pub page_background: RgbaColor,
    pub document_height: f32,
    pub inline_scripts: Vec<String>,
}

impl DomDocument {
    pub fn empty(url: impl Into<String>, title: impl Into<String>) -> Self {
        let u = url.into();
        let dark = u.starts_with("terminos://");
        Self {
            url: u,
            title: title.into(),
            arena: DomArena::default(),
            stylesheets: Vec::new(),
            stylesheet_urls: Vec::new(),
            script_urls: Vec::new(),
            image_urls: Vec::new(),
            layout_boxes: Vec::new(),
            hidden_form_inputs: Vec::new(),
            inspector_summaries: Vec::new(),
            cached_login_forms: Vec::new(),
            layout_tree_bytes: 0,
            page_background: if dark {
                RgbaColor::new(6, 9, 19, 255)
            } else {
                RgbaColor::new(255, 255, 255, 255)
            },
            document_height: 320.0,
            inline_scripts: Vec::new(),
        }
    }

    /// Parses raw HTML bytes into the SlotMap arena, parses CSS via `cssparser`, and lays out with `taffy`.
    pub fn from_html_bytes(url: impl Into<String>, html_bytes: &[u8], viewport_width: f32) -> Self {
        let url_str = url.into();
        let arena = DomArena::parse_html_bytes(html_bytes);
        let title = arena.extract_title().unwrap_or_else(|| url_str.clone());
        let stylesheets: Vec<Stylesheet> = arena
            .extract_style_blocks()
            .iter()
            .map(|css| Stylesheet::parse(css))
            .collect();
        let stylesheet_urls = arena.extract_stylesheet_links();
        let script_urls = arena.extract_script_urls();
        let image_urls = arena.extract_image_urls();
        let inline_scripts = arena.extract_script_blocks();
        let dark = url_str.starts_with("terminos://");

        let mut doc = Self {
            url: url_str,
            title,
            arena,
            stylesheets,
            stylesheet_urls,
            script_urls,
            image_urls,
            layout_boxes: Vec::new(),
            hidden_form_inputs: Vec::new(),
            inspector_summaries: Vec::new(),
            cached_login_forms: Vec::new(),
            layout_tree_bytes: 0,
            page_background: if dark {
                RgbaColor::new(6, 9, 19, 255)
            } else {
                RgbaColor::new(255, 255, 255, 255)
            },
            document_height: 320.0,
            inline_scripts,
        };
        doc.relayout(viewport_width);
        doc
    }

    /// Appends fetched external stylesheets and triggers a lightweight Taffy relayout.
    pub fn apply_external_stylesheets(&mut self, css_texts: &[String], viewport_width: f32) {
        for css in css_texts {
            if !css.trim().is_empty() {
                self.stylesheets.push(Stylesheet::parse(css));
            }
        }
        self.relayout(viewport_width);
    }

    pub fn relayout(&mut self, viewport_width: f32) {
        let dark = self.url.starts_with("terminos://");
        let res = compute_layout_with_theme(&self.arena, &self.stylesheets, viewport_width, dark);
        self.layout_boxes = res.boxes;
        self.hidden_form_inputs = res.hidden_inputs;
        self.inspector_summaries = res.summaries;
        self.layout_tree_bytes = res.layout_tree_bytes;
        self.page_background = res.page_background;
        self.document_height = res.document_height;
        self.cached_login_forms = self.detect_login_forms();
    }

    /// Produces a clean structured snapshot of text, indexed links, inputs, and buttons
    /// for CLI terminal viewing and `terminos` AI subagent consumption.
    pub fn to_terminal_snapshot(&self) -> TerminalPageSnapshot {
        let mut text_lines = Vec::new();
        let mut links = Vec::new();
        let mut inputs = Vec::new();
        let mut buttons = Vec::new();

        for b in &self.layout_boxes {
            match &b.kind {
                PaintKind::Text { text } => {
                    let t = text.trim();
                    if !t.is_empty() && text_lines.last().map(String::as_str) != Some(t) {
                        text_lines.push(t.to_string());
                    }
                }
                PaintKind::Link { text, href } => {
                    let t = text.trim();
                    if !t.is_empty() {
                        let idx = links.len() + 1;
                        links.push(TerminalLink {
                            index: idx,
                            text: t.to_string(),
                            href: href.clone(),
                        });
                    }
                }
                PaintKind::Input {
                    input_type,
                    placeholder,
                    value,
                    ..
                } => {
                    inputs.push(TerminalInput {
                        node_key: b.node_key.clone(),
                        input_type: input_type.clone(),
                        placeholder: placeholder.clone(),
                        value: value.clone(),
                    });
                }
                PaintKind::Button { label, .. } => {
                    let l = label.trim();
                    if !l.is_empty() {
                        buttons.push(l.to_string());
                    }
                }
                PaintKind::Image { alt, .. } => {
                    if !alt.trim().is_empty() {
                        text_lines.push(format!("[img: {}]", alt.trim()));
                    }
                }
                PaintKind::Container | PaintKind::Svg { .. } => {}
            }
        }

        TerminalPageSnapshot {
            url: self.url.clone(),
            title: self.title.clone(),
            text_lines,
            links,
            inputs,
            buttons,
        }
    }

    /// Inspects the arena DOM for `<form>` containing `<input type="password">` for vault autofill.
    pub fn detect_login_forms(&self) -> Vec<DetectedLoginForm> {
        let mut forms = Vec::new();
        for key in self.arena.preorder_elements() {
            if self.arena.tag_name(key) != Some("form") {
                continue;
            }
            let action = self.arena.attr(key, "action").unwrap_or("").to_string();
            let mut username_node: Option<NodeKey> = None;
            let mut password_node: Option<NodeKey> = None;
            self.find_inputs_recursive(key, &mut username_node, &mut password_node);

            if let Some(pw_key) = password_node {
                let u_val = username_node
                    .and_then(|u| self.arena.attr(u, "value"))
                    .unwrap_or("")
                    .to_string();
                let p_val = self.arena.attr(pw_key, "value").unwrap_or("").to_string();
                forms.push(DetectedLoginForm {
                    form_key: format!("[{:?}]", key.data()),
                    action,
                    username_node,
                    password_node: pw_key,
                    username_value: u_val,
                    password_value: p_val,
                });
            }
        }
        forms
    }

    fn find_inputs_recursive(
        &self,
        key: NodeKey,
        username_node: &mut Option<NodeKey>,
        password_node: &mut Option<NodeKey>,
    ) {
        if self.arena.tag_name(key) == Some("input") {
            let ty = self
                .arena
                .attr(key, "type")
                .unwrap_or("text")
                .to_ascii_lowercase();
            if ty == "password" && password_node.is_none() {
                *password_node = Some(key);
            } else if (ty == "email" || ty == "text")
                && self.arena.attr(key, "hidden").is_none()
                && username_node.is_none()
            {
                *username_node = Some(key);
            }
        }
        if let Some(node) = self.arena.nodes.get(key) {
            for &c in &node.children {
                self.find_inputs_recursive(c, username_node, password_node);
            }
        }
    }

    /// Injects verified credentials cleanly into the arena DOM input nodes and refreshes layout.
    pub fn inject_login_autofill(
        &mut self,
        form: &DetectedLoginForm,
        username: &str,
        password: &str,
        viewport_width: f32,
    ) {
        if let Some(u_node) = form.username_node {
            self.arena.set_attr(u_node, "value", username.to_string());
        }
        self.arena
            .set_attr(form.password_node, "value", password.to_string());
        self.relayout(viewport_width);
    }

    pub fn memory_footprint(&self) -> TabMemoryFootprint {
        TabMemoryFootprint {
            dom_arena_bytes: self.arena.arena_bytes_estimate(),
            interner_bytes: self.arena.interner_bytes_estimate(),
            layout_tree_bytes: self.layout_tree_bytes,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_html_css_with_interning_taffy_layout_and_login_form_detection() {
        let html = br#"
        <!doctype html>
        <html>
          <head>
            <title>TerminOS Studio Login</title>
            <link rel="stylesheet" href="/assets/app.css" />
            <style>
              main.auth-card { display: flex; flex-direction: column; width: 420px; padding: 20px; gap: 12px; background: #10131d; }
              .btn { background: #22d3ee; height: 36px; }
            </style>
          </head>
          <body>
            <header>
              <nav>
                <a href="/features"><span>Features</span></a>
                <a href="/pricing">Pricing</a>
              </nav>
            </header>
            <main class="auth-card" id="card">
              <svg width="48" height="48" viewBox="0 0 24 24"><path d="M12 0L24 24H0Z" /></svg>
              <h1>Sign in to TerminOS</h1>
              <form id="login" action="/auth" method="post">
                <input type="hidden" name="csrf" value="tok123" />
                <input id="email" name="login" type="email" placeholder="name@company.dev" />
                <input id="password" name="password" type="password" placeholder="Password" />
                <input type="submit" name="commit" value="Sign in" class="btn-primary" />
              </form>
            </main>
          </body>
        </html>
        "#;

        let mut doc = DomDocument::from_html_bytes("https://app.terminos.dev/login", html, 1024.0);
        assert_eq!(doc.title, "TerminOS Studio Login");
        assert_eq!(doc.stylesheet_urls, vec!["/assets/app.css"]);
        assert!(doc.arena.query_selector("main.auth-card").is_some());
        assert!(doc.arena.get_element_by_id("login").is_some());

        // Hidden input omitted from visual inputs while preserved for form submission!
        assert_eq!(doc.hidden_form_inputs.len(), 1);
        assert_eq!(doc.hidden_form_inputs[0].name, "csrf");
        assert_eq!(doc.hidden_form_inputs[0].value, "tok123");
        assert!(doc.layout_boxes.iter().any(|b| matches!(b.kind, PaintKind::Svg { ref paths, .. } if !paths.is_empty())));

        let card_summary = doc
            .inspector_summaries
            .iter()
            .find(|s| s.id_attr.as_deref() == Some("card"))
            .expect("auth-card layout summary present");
        assert!((card_summary.bounds.width - 420.0).abs() < 1.0);
        assert!(card_summary.bounds.height > 100.0);
        assert_eq!(card_summary.display, "flex (column)");

        // Submit <input type="submit" value="Sign in"> classified as submit Button, NOT text input
        let snap = doc.to_terminal_snapshot();
        assert_eq!(snap.inputs.len(), 2);
        assert!(snap.links.iter().any(|l| l.text == "Features" && l.href == "/features"));
        assert!(snap.buttons.iter().any(|b| b == "Sign in"));

        // Verify login form detection and autofill injection
        let forms = doc.detect_login_forms();
        assert_eq!(forms.len(), 1);
        let test_val = format!("fill-{}", 1024 + 99);
        doc.inject_login_autofill(&forms[0], "user@terminos.dev", &test_val, 1024.0);
        let u_val = doc.arena.attr(forms[0].username_node.unwrap(), "value");
        let p_val = doc.arena.attr(forms[0].password_node, "value");
        assert_eq!(u_val, Some("user@terminos.dev"));
        assert_eq!(p_val, Some(test_val.as_str()));
    }

    #[test]
    fn string_interner_deduplicates_repeated_tags_and_classes() {
        let mut html = String::from("<html><body><div class='row'>");
        for i in 0..500 {
            html.push_str(&format!("<div class='card item'>Row {i}</div>"));
        }
        html.push_str("</div></body></html>");

        let doc = DomDocument::from_html_bytes("https://bench.local", html.as_bytes(), 1200.0);
        assert!(doc.arena.nodes.len() > 1000);
        assert!(doc.arena.interner.len() < 20);
        assert!(doc.memory_footprint().interner_bytes < 8192);
    }
}
