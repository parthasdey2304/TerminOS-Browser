//! High-speed indexed CSS parser (`cssparser 0.38`), custom property (`var(--*)`) resolver,
//! and O(1) selector cascade into 4-sided box model computed styles.

use crate::arena::{DomArena, NodeKind};
use crate::NodeKey;
use cssparser::{Parser, Token};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CssDisplay {
    Block,
    Flex,
    Grid,
    Inline,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CssFlexDirection {
    Row,
    Column,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub fn luma(&self) -> f32 {
        0.2126 * (self.r as f32) + 0.7152 * (self.g as f32) + 0.0722 * (self.b as f32)
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct BoxEdges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl BoxEdges {
    pub const fn all(v: f32) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputedStyle {
    pub display: CssDisplay,
    pub flex_direction: CssFlexDirection,
    pub flex_wrap: bool,
    pub center_items: bool,
    pub space_between: bool,
    pub center_text: bool,
    pub bold: bool,
    pub explicit_flex_dir: bool,
    pub width_px: Option<f32>,
    pub width_pct: Option<f32>,
    pub max_width_px: Option<f32>,
    pub height_px: Option<f32>,
    pub padding: BoxEdges,
    pub margin: BoxEdges,
    pub margin_auto_x: bool,
    pub gap_px: f32,
    pub font_size_px: f32,
    pub border_radius_px: f32,
    pub background: Option<RgbaColor>,
    pub border_color: Option<RgbaColor>,
    pub color: RgbaColor,
    pub is_link_button: bool,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: CssDisplay::Block,
            flex_direction: CssFlexDirection::Column,
            flex_wrap: false,
            center_items: false,
            space_between: false,
            center_text: false,
            bold: false,
            explicit_flex_dir: false,
            width_px: None,
            width_pct: None,
            max_width_px: None,
            height_px: None,
            padding: BoxEdges::default(),
            margin: BoxEdges::default(),
            margin_auto_x: false,
            gap_px: 6.0,
            font_size_px: 14.0,
            border_radius_px: 0.0,
            background: None,
            border_color: None,
            color: RgbaColor::new(31, 35, 40, 255),
            is_link_button: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CssDeclaration {
    pub property: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct CssRule {
    pub selector: String,
    pub declarations: Vec<CssDeclaration>,
}

#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    pub rules: Vec<CssRule>,
}

impl Stylesheet {
    /// Parses CSS bytes/text using `cssparser` into structured selector + declaration rules.
    pub fn parse(css_text: &str) -> Self {
        let mut rules = Vec::with_capacity(256);
        let bounded = if css_text.len() > 768 * 1024 {
            let mut end = 768 * 1024;
            while end > 0 && !css_text.is_char_boundary(end) {
                end -= 1;
            }
            &css_text[..end]
        } else {
            css_text
        };
        let mut parser = Parser::new(bounded);
        parse_stylesheet_rules(&mut parser, &mut rules, 0);
        Self { rules }
    }
}

/// Indexed selector buckets + resolved light/dark CSS custom properties (`--*`) for O(1) lookup.
pub struct IndexedStylesheet<'a> {
    by_id: HashMap<String, Vec<(usize, &'a CssRule)>>,
    by_class: HashMap<String, Vec<(usize, &'a CssRule)>>,
    by_tag: HashMap<String, Vec<(usize, &'a CssRule)>>,
    universal: Vec<(usize, &'a CssRule)>,
    pub css_vars: HashMap<String, String>,
}

impl<'a> IndexedStylesheet<'a> {
    pub fn build(sheets: &'a [Stylesheet]) -> Self {
        let mut idx = Self {
            by_id: HashMap::new(),
            by_class: HashMap::new(),
            by_tag: HashMap::new(),
            universal: Vec::new(),
            css_vars: HashMap::new(),
        };

        let mut order = 0usize;
        for sheet in sheets {
            for rule in &sheet.rules {
                let sel_lower = rule.selector.trim();
                let is_dark_scoped = sel_lower.contains("dark") && sel_lower.contains("data-color-mode");
                if !is_dark_scoped
                    && (sel_lower == ":root"
                        || sel_lower == "html"
                        || sel_lower == "body"
                        || sel_lower == "*"
                        || sel_lower.contains("[data-color-mode=\"light\"]")
                        || sel_lower.contains("[data-color-mode=light]"))
                {
                    for d in &rule.declarations {
                        if d.property.starts_with("--") {
                            idx.css_vars.insert(d.property.clone(), d.value.clone());
                        }
                    }
                }

                // Do not index dark-mode-only rules into light base rendering
                if is_dark_scoped {
                    continue;
                }

                let right = rule
                    .selector
                    .split(|c: char| c.is_whitespace() || c == '>')
                    .filter(|s| !s.is_empty())
                    .next_back()
                    .unwrap_or(rule.selector.as_str());

                let clean = right.split('[').next().unwrap_or(right);
                if let Some(pos) = clean.find('#') {
                    let id_part = &clean[pos + 1..];
                    let id_key = id_part
                        .split(['.', ':'])
                        .next()
                        .unwrap_or(id_part)
                        .to_string();
                    idx.by_id.entry(id_key).or_default().push((order, rule));
                } else if let Some(pos) = clean.find('.') {
                    let cls_part = &clean[pos + 1..];
                    let cls_key = cls_part
                        .split(['.', ':'])
                        .next()
                        .unwrap_or(cls_part)
                        .to_string();
                    idx.by_class.entry(cls_key).or_default().push((order, rule));
                } else if !clean.is_empty() && clean != "*" && !clean.starts_with(':') {
                    idx.by_tag
                        .entry(clean.to_ascii_lowercase())
                        .or_default()
                        .push((order, rule));
                } else {
                    idx.universal.push((order, rule));
                }
                order += 1;
            }
        }
        idx
    }
}

fn parse_stylesheet_rules<'i>(parser: &mut Parser<'i>, rules: &mut Vec<CssRule>, depth: usize) {
    if depth > 2 {
        return;
    }
    while !parser.is_exhausted() {
        let mut selector_parts = Vec::new();
        let mut found_block = false;
        let mut at_keyword_name: Option<String> = None;

        while let Ok(tok) = parser.next_including_whitespace() {
            match tok {
                Token::CurlyBracketBlock => {
                    found_block = true;
                    break;
                }
                Token::AtKeyword(kw) => {
                    at_keyword_name = Some(kw.as_ref().to_ascii_lowercase());
                }
                Token::Semicolon if at_keyword_name.is_some() => {
                    at_keyword_name = None;
                    selector_parts.clear();
                }
                other => selector_parts.push(token_to_text(other)),
            }
        }

        if !found_block {
            break;
        }

        if let Some(kw) = at_keyword_name {
            let cond = selector_parts.join("").to_ascii_lowercase();
            let should_descend = (kw == "media"
                && !cond.contains("print")
                && !cond.contains("prefers-color-scheme: dark")
                && !cond.contains("prefers-color-scheme:dark")
                && !cond.contains("max-width: 5")
                && !cond.contains("max-width: 4")
                && !cond.contains("max-width: 6"))
                || kw == "layer"
                || kw == "supports";
            let _ = parser.parse_nested_block(
                |nested| -> Result<(), cssparser::ParseError<()>> {
                    if should_descend {
                        parse_stylesheet_rules(nested, rules, depth + 1);
                    } else {
                        while nested.next_including_whitespace().is_ok() {}
                    }
                    Ok(())
                },
            );
            continue;
        }

        let selector = selector_parts.join("").trim().to_string();
        let decls = parser
            .parse_nested_block(|nested| -> Result<Vec<CssDeclaration>, cssparser::ParseError<()>> {
                Ok(parse_declarations_from_parser(nested))
            })
            .unwrap_or_default();

        if !selector.is_empty() && !decls.is_empty() {
            for sel in selector.split(',') {
                let s = sel.trim();
                if !s.is_empty() && !s.contains("::before") && !s.contains("::after") {
                    rules.push(CssRule {
                        selector: s.to_string(),
                        declarations: decls.clone(),
                    });
                }
            }
        }
    }
}

pub fn parse_inline_declarations(inline_css: &str) -> Vec<CssDeclaration> {
    let mut parser = Parser::new(inline_css);
    parse_declarations_from_parser(&mut parser)
}

fn parse_declarations_from_parser<'i>(parser: &mut Parser<'i>) -> Vec<CssDeclaration> {
    let mut decls = Vec::new();
    let mut current_prop = String::new();
    let mut reading_value = false;
    let mut value_tokens: Vec<String> = Vec::new();

    while let Ok(tok) = parser.next_including_whitespace() {
        match tok {
            Token::Colon if !reading_value => {
                reading_value = true;
            }
            Token::Semicolon => {
                let prop = current_prop.trim().to_ascii_lowercase();
                let val = value_tokens.join("").trim().to_string();
                if !prop.is_empty() && !val.is_empty() {
                    decls.push(CssDeclaration {
                        property: prop,
                        value: val,
                    });
                }
                current_prop.clear();
                value_tokens.clear();
                reading_value = false;
            }
            other => {
                let txt = token_to_text(other);
                if reading_value {
                    value_tokens.push(txt);
                } else {
                    current_prop.push_str(&txt);
                }
            }
        }
    }

    let prop = current_prop.trim().to_ascii_lowercase();
    let val = value_tokens.join("").trim().to_string();
    if !prop.is_empty() && !val.is_empty() {
        decls.push(CssDeclaration {
            property: prop,
            value: val,
        });
    }
    decls
}

fn token_to_text(tok: &Token<'_>) -> String {
    match tok {
        Token::Ident(s) => s.as_ref().to_string(),
        Token::IDHash(s) | Token::Hash(s) => format!("#{}", s.as_ref()),
        Token::Delim(c) => c.to_string(),
        Token::WhiteSpace(_) => " ".to_string(),
        Token::Dimension { value, unit, .. } => format!("{value}{}", unit.as_ref()),
        Token::Percentage { unit_value, .. } => format!("{}%", unit_value * 100.0),
        Token::Number { value, .. } => format!("{value}"),
        Token::QuotedString(s) => s.as_ref().to_string(),
        Token::Function(f) => format!("{}(", f.as_ref()),
        Token::CloseParenthesis => ")".to_string(),
        Token::SquareBracketBlock => "[".to_string(),
        Token::Comma => ",".to_string(),
        Token::Colon => ":".to_string(),
        _ => String::new(),
    }
}

pub fn compute_style_for_node(
    arena: &DomArena,
    key: NodeKey,
    sheets: &[Stylesheet],
) -> ComputedStyle {
    let idx = IndexedStylesheet::build(sheets);
    compute_style_indexed(arena, key, &idx, false)
}

pub fn compute_style_for_node_themed(
    arena: &DomArena,
    key: NodeKey,
    sheets: &[Stylesheet],
    dark_internal: bool,
) -> ComputedStyle {
    let idx = IndexedStylesheet::build(sheets);
    compute_style_indexed(arena, key, &idx, dark_internal)
}

/// Fast O(1) indexed selector cascade + `var(--*)` expansion.
pub fn compute_style_indexed(
    arena: &DomArena,
    key: NodeKey,
    idx: &IndexedStylesheet<'_>,
    dark_internal: bool,
) -> ComputedStyle {
    let tag = arena.tag_name(key).unwrap_or("div");
    let mut style = default_ua_style(arena, key, tag, dark_internal);
    if style.display == CssDisplay::None {
        return style;
    }

    // Hide semantic non-visual elements, [hidden], hidden inputs, progress loaders & skip links
    let hidden_input = tag == "input"
        && arena
            .attr(key, "type")
            .is_some_and(|t| t.eq_ignore_ascii_case("hidden"));
    let aria_hidden = arena.attr(key, "aria-hidden") == Some("true") && tag != "svg";
    let skip_link = tag == "a"
        && (arena.attr(key, "href") == Some("#start-of-content")
            || arena.has_class(key, "js-skip-to-content"));

    if hidden_input
        || aria_hidden
        || skip_link
        || arena.attr(key, "hidden").is_some()
        || arena.has_class(key, "sr-only")
        || arena.has_class(key, "visually-hidden")
        || arena.has_class(key, "show-on-focus")
        || arena.has_class(key, "d-none")
        || arena.has_class(key, "hidden")
        || arena.has_class(key, "progress-pjax-loader")
        || arena.has_class(key, "Progress-item")
        || arena.has_class(key, "HeaderMenu-toggle")
        || arena.has_class(key, "js-flash-template")
    {
        style.display = CssDisplay::None;
        return style;
    }

    // Apply Primer / Tailwind / common CSS framework classes cleanly
    apply_utility_classes(arena, key, &mut style, dark_internal);

    let mut matched: Vec<(usize, &CssRule)> = Vec::new();
    for &(ord, rule) in &idx.universal {
        if matches_selector_chain(arena, key, &rule.selector) {
            matched.push((ord, rule));
        }
    }
    if let Some(list) = idx.by_tag.get(&tag.to_ascii_lowercase()) {
        for &(ord, rule) in list {
            if matches_selector_chain(arena, key, &rule.selector) {
                matched.push((ord, rule));
            }
        }
    }
    if let Some(NodeKind::Element(el)) = arena.nodes.get(key).map(|n| &n.kind) {
        if let Some(id) = &el.id_attr {
            if let Some(list) = idx.by_id.get(id) {
                for &(ord, rule) in list {
                    if matches_selector_chain(arena, key, &rule.selector) {
                        matched.push((ord, rule));
                    }
                }
            }
        }
        for cls_spur in &el.classes {
            let cls_name = arena.interner.resolve(cls_spur);
            if let Some(list) = idx.by_class.get(cls_name) {
                for &(ord, rule) in list {
                    if matches_selector_chain(arena, key, &rule.selector) {
                        matched.push((ord, rule));
                    }
                }
            }
        }
    }

    matched.sort_by_key(|(ord, _)| *ord);
    for (_, rule) in matched {
        apply_declarations(&mut style, &rule.declarations, &idx.css_vars);
    }

    if let Some(inline) = arena.attr(key, "style") {
        let decls = parse_inline_declarations(inline);
        apply_declarations(&mut style, &decls, &idx.css_vars);
    }

    // Enforce transparent/link button utility overrides cleanly after cascade
    if arena.has_class(key, "border-0") {
        style.border_color = None;
    }
    if arena.has_class(key, "color-bg-transparent") || arena.has_class(key, "Button--link") {
        style.background = Some(RgbaColor::new(0, 0, 0, 0));
        style.border_color = None;
        style.is_link_button = true;
    }
    if arena.has_class(key, "Link--secondary") && !dark_internal {
        style.color = RgbaColor::new(89, 99, 110, 255);
    }

    style
}

fn apply_utility_classes(
    arena: &DomArena,
    key: NodeKey,
    style: &mut ComputedStyle,
    dark_internal: bool,
) {
    if arena.has_class(key, "d-flex") || arena.has_class(key, "flex") {
        style.display = CssDisplay::Flex;
        style.flex_direction = CssFlexDirection::Row;
        style.flex_wrap = true;
        style.explicit_flex_dir = true;
    }
    if arena.has_class(key, "flex-column") || arena.has_class(key, "flex-col") {
        style.display = CssDisplay::Flex;
        style.flex_direction = CssFlexDirection::Column;
        style.explicit_flex_dir = true;
    }
    if arena.has_class(key, "flex-justify-between") || arena.has_class(key, "justify-between") {
        style.space_between = true;
    }
    if arena.has_class(key, "text-center") {
        style.center_text = true;
        style.center_items = true;
    }
    if arena.has_class(key, "mx-auto") {
        style.margin_auto_x = true;
    }
    if arena.has_class(key, "width-full")
        || arena.has_class(key, "btn-block")
        || arena.has_class(key, "form-control")
        || arena.has_class(key, "input-block")
    {
        style.width_pct = Some(1.0);
    }

    // Auth / GitHub / Primer card & footer classes
    if arena.has_class(key, "authentication") || arena.has_class(key, "auth-form") {
        style.display = CssDisplay::Flex;
        style.flex_direction = CssFlexDirection::Column;
        style.explicit_flex_dir = true;
        style.width_px = Some(340.0);
        style.margin_auto_x = true;
        style.padding = BoxEdges::all(16.0);
        style.gap_px = 12.0;
        style.margin.top = 24.0;
    }
    if arena.has_class(key, "authentication-header") || arena.has_class(key, "auth-form-header") {
        style.display = CssDisplay::Flex;
        style.flex_direction = CssFlexDirection::Column;
        style.explicit_flex_dir = true;
        style.center_items = true;
        style.center_text = true;
        style.gap_px = 10.0;
        style.margin.bottom = 6.0;
    }
    if arena.has_class(key, "authentication-body--with-form") || arena.has_class(key, "auth-form-body") {
        style.display = CssDisplay::Flex;
        style.flex_direction = CssFlexDirection::Column;
        style.explicit_flex_dir = true;
        style.padding = BoxEdges::all(16.0);
        style.gap_px = 12.0;
        style.border_radius_px = 6.0;
        if !dark_internal {
            style.background = Some(RgbaColor::new(246, 248, 250, 255));
            style.border_color = Some(RgbaColor::new(209, 217, 224, 255));
        }
    }
    if arena.has_class(key, "authentication-footer") || arena.has_class(key, "login-callout") {
        style.display = CssDisplay::Flex;
        style.flex_direction = CssFlexDirection::Column;
        style.explicit_flex_dir = true;
        style.center_items = true;
        style.center_text = true;
        style.padding = BoxEdges::all(16.0);
        style.margin.top = 12.0;
        style.border_radius_px = 6.0;
        if !dark_internal {
            style.background = Some(RgbaColor::new(255, 255, 255, 255));
            style.border_color = Some(RgbaColor::new(209, 217, 224, 255));
        }
    }
    if arena.has_class(key, "footer-session-authentication")
        || arena.has_class(key, "footer-session-authentication-links")
    {
        style.display = CssDisplay::Flex;
        style.flex_direction = CssFlexDirection::Row;
        style.flex_wrap = true;
        style.explicit_flex_dir = true;
        style.center_items = true;
        style.margin_auto_x = true;
        style.margin.top = 28.0;
        style.gap_px = 14.0;
        style.font_size_px = 12.0;
    }
    if arena.has_class(key, "btn-primary") {
        style.background = Some(RgbaColor::new(31, 136, 61, 255));
        style.border_color = Some(RgbaColor::new(26, 127, 55, 255));
        style.color = RgbaColor::new(255, 255, 255, 255);
        style.border_radius_px = 6.0;
        style.bold = true;
        style.height_px = Some(34.0);
    }
    if arena.has_class(key, "p-0") {
        style.padding = BoxEdges::all(0.0);
    }
}

fn default_ua_style(arena: &DomArena, key: NodeKey, tag: &str, dark_internal: bool) -> ComputedStyle {
    let mut s = ComputedStyle::default();
    if dark_internal {
        s.color = RgbaColor::new(224, 226, 241, 255);
    } else {
        s.color = RgbaColor::new(31, 35, 40, 255);
    }

    match tag {
        "head" | "script" | "style" | "meta" | "link" | "title" | "noscript" | "template"
        | "tool-tip" => {
            s.display = CssDisplay::None;
        }
        "body" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Column;
            s.explicit_flex_dir = true;
            s.gap_px = 8.0;
            if dark_internal {
                s.background = Some(RgbaColor::new(6, 9, 19, 255));
                s.padding = BoxEdges::all(20.0);
            } else {
                s.background = Some(RgbaColor::new(255, 255, 255, 255));
                s.padding = BoxEdges::all(0.0);
            }
        }
        "header" | "nav" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Row;
            s.flex_wrap = true;
            s.explicit_flex_dir = true;
            s.center_items = true;
            s.gap_px = 14.0;
            s.padding = BoxEdges::all(12.0);
            if !dark_internal {
                s.background = Some(RgbaColor::new(246, 248, 250, 255));
                s.border_color = Some(RgbaColor::new(208, 215, 222, 255));
            }
        }
        "footer" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Row;
            s.flex_wrap = true;
            s.explicit_flex_dir = true;
            s.center_items = true;
            s.margin_auto_x = true;
            s.gap_px = 14.0;
            s.padding = BoxEdges::all(16.0);
            s.font_size_px = 12.0;
        }
        "ul" | "ol" | "menu" => {
            if arena.has_ancestor_tag(key, "header")
                || arena.has_ancestor_tag(key, "nav")
                || arena.has_ancestor_tag(key, "footer")
            {
                s.display = CssDisplay::Flex;
                s.flex_direction = CssFlexDirection::Row;
                s.flex_wrap = true;
                s.explicit_flex_dir = true;
                s.center_items = true;
                s.gap_px = 14.0;
            } else {
                s.display = CssDisplay::Flex;
                s.flex_direction = CssFlexDirection::Column;
                s.gap_px = 4.0;
                s.padding = BoxEdges::all(4.0);
            }
        }
        "li" => {
            if arena.has_ancestor_tag(key, "header")
                || arena.has_ancestor_tag(key, "nav")
                || arena.has_ancestor_tag(key, "footer")
            {
                s.display = CssDisplay::Inline;
            }
        }
        "h1" => {
            s.font_size_px = 24.0;
            s.bold = true;
            s.margin.bottom = 6.0;
        }
        "h2" => {
            s.font_size_px = 20.0;
            s.bold = true;
            s.margin.bottom = 6.0;
        }
        "h3" => {
            s.font_size_px = 16.0;
            s.bold = true;
            s.margin.bottom = 4.0;
        }
        "h4" | "h5" => {
            s.font_size_px = 14.0;
            s.bold = true;
            s.margin.bottom = 4.0;
        }
        "p" => {
            s.font_size_px = 14.0;
            s.margin.bottom = 6.0;
        }
        "main" | "section" | "article" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Column;
            s.explicit_flex_dir = true;
            s.gap_px = 8.0;
        }
        "form" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Column;
            s.explicit_flex_dir = true;
            s.gap_px = 12.0;
            if dark_internal {
                s.padding = BoxEdges::all(14.0);
                s.border_radius_px = 10.0;
                s.background = Some(RgbaColor::new(18, 22, 34, 255));
                s.border_color = Some(RgbaColor::new(30, 41, 59, 255));
            }
        }
        "input" => {
            let ty = arena.attr(key, "type").unwrap_or("text");
            let is_submit = ty.eq_ignore_ascii_case("submit")
                || ty.eq_ignore_ascii_case("button")
                || ty.eq_ignore_ascii_case("reset");
            s.height_px = Some(32.0);
            s.border_radius_px = 6.0;
            if is_submit {
                s.padding = BoxEdges::all(8.0);
                s.bold = true;
                if ty.eq_ignore_ascii_case("submit") {
                    s.background = Some(RgbaColor::new(31, 136, 61, 255));
                    s.border_color = Some(RgbaColor::new(26, 127, 55, 255));
                    s.color = RgbaColor::new(255, 255, 255, 255);
                } else {
                    s.background = Some(RgbaColor::new(246, 248, 250, 255));
                    s.border_color = Some(RgbaColor::new(208, 215, 222, 255));
                    s.color = RgbaColor::new(31, 35, 40, 255);
                }
            } else {
                s.padding = BoxEdges::all(6.0);
                if dark_internal {
                    s.background = Some(RgbaColor::new(10, 14, 24, 255));
                    s.border_color = Some(RgbaColor::new(30, 41, 59, 255));
                    s.color = RgbaColor::new(224, 226, 241, 255);
                } else {
                    s.background = Some(RgbaColor::new(255, 255, 255, 255));
                    s.border_color = Some(RgbaColor::new(209, 217, 224, 255));
                    s.color = RgbaColor::new(31, 35, 40, 255);
                }
            }
        }
        "button" => {
            s.height_px = Some(32.0);
            s.padding = BoxEdges::all(8.0);
            s.border_radius_px = 6.0;
            let ty = arena.attr(key, "type").unwrap_or("");
            let is_primary = ty.eq_ignore_ascii_case("submit") || arena.has_class(key, "btn-primary");
            if dark_internal {
                s.background = Some(RgbaColor::new(34, 211, 238, 255));
                s.color = RgbaColor::new(6, 9, 19, 255);
            } else if is_primary {
                s.background = Some(RgbaColor::new(31, 136, 61, 255));
                s.border_color = Some(RgbaColor::new(26, 127, 55, 255));
                s.color = RgbaColor::new(255, 255, 255, 255);
            } else {
                s.background = Some(RgbaColor::new(246, 248, 250, 255));
                s.border_color = Some(RgbaColor::new(209, 217, 224, 255));
                s.color = RgbaColor::new(31, 35, 40, 255);
            }
        }
        "a" | "span" | "strong" | "b" | "em" | "i" | "code" | "small" | "time" => {
            s.display = CssDisplay::Inline;
            if tag == "a" {
                s.color = if dark_internal {
                    RgbaColor::new(34, 211, 238, 255)
                } else {
                    RgbaColor::new(9, 105, 218, 255)
                };
            }
            if tag == "strong" || tag == "b" {
                s.bold = true;
            }
        }
        "label" => {
            s.display = CssDisplay::Block;
            s.font_size_px = 14.0;
            s.margin.bottom = 4.0;
        }
        _ => {}
    }
    s
}

fn matches_selector_chain(arena: &DomArena, key: NodeKey, selector: &str) -> bool {
    let parts: Vec<&str> = selector
        .split(|c: char| c.is_whitespace() || c == '>')
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return false;
    }
    let last = parts[parts.len() - 1];
    if !matches_compound_selector(arena, key, last) {
        return false;
    }
    if parts.len() == 1 {
        return true;
    }
    let mut cur = arena.nodes.get(key).and_then(|n| n.parent);
    let mut idx = parts.len() - 1;
    while idx > 0 {
        let target = parts[idx - 1];
        let mut found = false;
        while let Some(anc) = cur {
            cur = arena.nodes.get(anc).and_then(|n| n.parent);
            if matches_compound_selector(arena, anc, target) {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
        idx -= 1;
    }
    true
}

fn matches_compound_selector(arena: &DomArena, key: NodeKey, compound: &str) -> bool {
    let Some(node) = arena.nodes.get(key) else {
        return false;
    };
    let NodeKind::Element(el) = &node.kind else {
        return false;
    };
    if compound == "*" {
        return true;
    }
    if compound.contains(":hover")
        || compound.contains(":focus")
        || compound.contains(":active")
        || compound.contains(":disabled")
    {
        return false;
    }

    let base = compound.split(':').next().unwrap_or(compound);
    if base.is_empty() {
        return compound == ":root" && arena.tag_name(key) == Some("html");
    }

    let clean = base.split('[').next().unwrap_or(base);
    if !clean.is_empty() {
        let mut tag_part = clean;
        if let Some(pos) = tag_part.find(['#', '.']) {
            let tag_expected = &tag_part[..pos];
            if !tag_expected.is_empty() && arena.tag_name(key) != Some(tag_expected) {
                return false;
            }
            tag_part = &tag_part[pos..];
        } else if arena.tag_name(key) != Some(clean) {
            return false;
        }

        let mut rest = tag_part;
        while !rest.is_empty() {
            if let Some(after_hash) = rest.strip_prefix('#') {
                let next_sep = after_hash.find(['#', '.']).unwrap_or(after_hash.len());
                let id_expected = &after_hash[..next_sep];
                if el.id_attr.as_deref() != Some(id_expected) {
                    return false;
                }
                rest = &after_hash[next_sep..];
            } else if let Some(after_dot) = rest.strip_prefix('.') {
                let next_sep = after_dot.find(['#', '.']).unwrap_or(after_dot.len());
                let cls_expected = &after_dot[..next_sep];
                let has = arena
                    .interner
                    .get(cls_expected)
                    .is_some_and(|spur| el.classes.contains(&spur));
                if !has {
                    return false;
                }
                rest = &after_dot[next_sep..];
            } else {
                break;
            }
        }
    }

    // Match optional [attr] or [attr="val"]
    if let Some(bracket_start) = base.find('[') {
        let attr_expr = base[bracket_start + 1..].trim_end_matches(']');
        if let Some((attr_name, raw_val)) = attr_expr.split_once('=') {
            let expected = raw_val.trim().trim_matches('"').trim_matches('\'');
            if arena.attr(key, attr_name.trim()) != Some(expected) {
                return false;
            }
        } else if !attr_expr.is_empty() && arena.attr(key, attr_expr.trim()).is_none() {
            return false;
        }
    }

    true
}

fn resolve_css_vars(raw: &str, vars: &HashMap<String, String>, depth: usize) -> String {
    if depth >= 4 || !raw.contains("var(") {
        return raw.to_string();
    }
    let Some(start) = raw.find("var(") else {
        return raw.to_string();
    };
    let after = &raw[start + 4..];
    let Some(end_rel) = after.find(')') else {
        return raw.to_string();
    };
    let inner = &after[..end_rel];
    let (var_name, fallback) = match inner.split_once(',') {
        Some((n, fb)) => (n.trim(), Some(fb.trim())),
        None => (inner.trim(), None),
    };
    let sub = vars
        .get(var_name)
        .map(|s| s.as_str())
        .or(fallback)
        .unwrap_or("");
    let replaced = format!("{}{}{}", &raw[..start], sub, &after[end_rel + 1..]);
    resolve_css_vars(&replaced, vars, depth + 1)
}

fn apply_declarations(
    style: &mut ComputedStyle,
    decls: &[CssDeclaration],
    vars: &HashMap<String, String>,
) {
    for d in decls {
        if d.property.starts_with("--") {
            continue;
        }
        let resolved_val = resolve_css_vars(d.value.trim(), vars, 0);
        let v = resolved_val.trim();
        if v.is_empty() {
            continue;
        }
        match d.property.as_str() {
            "display" => {
                style.display = match v {
                    "none" => CssDisplay::None,
                    "flex" | "inline-flex" => {
                        style.explicit_flex_dir = true;
                        CssDisplay::Flex
                    }
                    "grid" | "inline-grid" => CssDisplay::Grid,
                    "inline" | "inline-block" => CssDisplay::Inline,
                    _ => CssDisplay::Block,
                };
            }
            "visibility" if v == "hidden" => {
                style.display = CssDisplay::None;
            }
            "flex-direction" => {
                style.explicit_flex_dir = true;
                style.flex_direction = if v.starts_with("row") {
                    CssFlexDirection::Row
                } else {
                    CssFlexDirection::Column
                };
            }
            "flex-wrap" => {
                style.flex_wrap = v.starts_with("wrap");
            }
            "align-items" => {
                if v.contains("center") {
                    style.center_items = true;
                }
            }
            "justify-content" => {
                if v.contains("space-between") {
                    style.space_between = true;
                } else if v.contains("center") {
                    style.center_items = true;
                }
            }
            "text-align" => {
                style.center_text = v == "center";
            }
            "font-weight" => {
                style.bold = v == "bold" || v.parse::<u32>().is_ok_and(|w| w >= 600);
            }
            "width" => {
                if let Some(pct) = parse_pct(v) {
                    style.width_pct = Some(pct);
                } else if let Some(px) = parse_px(v) {
                    style.width_px = Some(px);
                }
            }
            "max-width" => {
                if let Some(px) = parse_px(v) {
                    style.max_width_px = Some(px);
                }
            }
            "height" => {
                if let Some(px) = parse_px(v) {
                    style.height_px = Some(px);
                }
            }
            "padding" => {
                let edges = parse_4_edges(v, 64.0);
                style.padding = edges;
            }
            "padding-top" => {
                if let Some(px) = parse_px(v) {
                    style.padding.top = px.clamp(0.0, 64.0);
                }
            }
            "padding-right" => {
                if let Some(px) = parse_px(v) {
                    style.padding.right = px.clamp(0.0, 64.0);
                }
            }
            "padding-bottom" => {
                if let Some(px) = parse_px(v) {
                    style.padding.bottom = px.clamp(0.0, 64.0);
                }
            }
            "padding-left" => {
                if let Some(px) = parse_px(v) {
                    style.padding.left = px.clamp(0.0, 64.0);
                }
            }
            "padding-inline" => {
                if let Some(px) = parse_first_px(v) {
                    let c = px.clamp(0.0, 64.0);
                    style.padding.left = c;
                    style.padding.right = c;
                }
            }
            "padding-block" => {
                if let Some(px) = parse_first_px(v) {
                    let c = px.clamp(0.0, 64.0);
                    style.padding.top = c;
                    style.padding.bottom = c;
                }
            }
            "margin" => {
                if v.contains("auto") {
                    style.margin_auto_x = true;
                }
                style.margin = parse_4_edges(v, 64.0);
            }
            "margin-top" => {
                if let Some(px) = parse_px(v) {
                    style.margin.top = px.clamp(0.0, 64.0);
                }
            }
            "margin-right" => {
                if v == "auto" {
                    style.margin_auto_x = true;
                } else if let Some(px) = parse_px(v) {
                    style.margin.right = px.clamp(0.0, 64.0);
                }
            }
            "margin-bottom" => {
                if let Some(px) = parse_px(v) {
                    style.margin.bottom = px.clamp(0.0, 64.0);
                }
            }
            "margin-left" => {
                if v == "auto" {
                    style.margin_auto_x = true;
                } else if let Some(px) = parse_px(v) {
                    style.margin.left = px.clamp(0.0, 64.0);
                }
            }
            "gap" | "column-gap" => {
                if let Some(px) = parse_px(v) {
                    style.gap_px = px.clamp(0.0, 64.0);
                }
            }
            "font-size" => {
                if let Some(px) = parse_px(v) {
                    style.font_size_px = px.clamp(10.0, 48.0);
                }
            }
            "border-radius" => {
                if let Some(px) = parse_first_px(v) {
                    style.border_radius_px = px;
                }
            }
            "background" | "background-color" => {
                if let Some(col) = parse_color_anywhere(v) {
                    style.background = Some(col);
                }
            }
            "border" | "border-bottom" | "border-top" => {
                if v == "0" || v == "none" {
                    style.border_color = None;
                } else {
                    for tok in v.split_whitespace() {
                        if let Some(col) = parse_color(tok) {
                            style.border_color = Some(col);
                        }
                    }
                }
            }
            "border-color" => {
                if let Some(col) = parse_color_anywhere(v) {
                    style.border_color = Some(col);
                }
            }
            "color" => {
                if let Some(col) = parse_color_anywhere(v) {
                    style.color = col;
                }
            }
            _ => {}
        }
    }
}

fn parse_4_edges(v: &str, cap: f32) -> BoxEdges {
    let vals: Vec<f32> = v
        .split_whitespace()
        .map(|s| parse_px(s).unwrap_or(0.0).clamp(0.0, cap))
        .collect();
    match vals.len() {
        1 => BoxEdges::all(vals[0]),
        2 => BoxEdges {
            top: vals[0],
            right: vals[1],
            bottom: vals[0],
            left: vals[1],
        },
        3 => BoxEdges {
            top: vals[0],
            right: vals[1],
            bottom: vals[2],
            left: vals[1],
        },
        4.. => BoxEdges {
            top: vals[0],
            right: vals[1],
            bottom: vals[2],
            left: vals[3],
        },
        _ => BoxEdges::default(),
    }
}

fn parse_first_px(v: &str) -> Option<f32> {
    v.split_whitespace().find_map(parse_px)
}

fn parse_pct(v: &str) -> Option<f32> {
    v.trim()
        .strip_suffix('%')
        .and_then(|n| n.trim().parse::<f32>().ok())
        .map(|p| (p / 100.0).clamp(0.0, 1.0))
}

fn parse_px(v: &str) -> Option<f32> {
    let trimmed = v.trim();
    if trimmed == "0" {
        return Some(0.0);
    }
    if let Some(num) = trimmed.strip_suffix("px") {
        return num.trim().parse::<f32>().ok();
    }
    if let Some(rem) = trimmed.strip_suffix("rem") {
        return rem.trim().parse::<f32>().ok().map(|r| r * 16.0);
    }
    if let Some(em) = trimmed.strip_suffix("em") {
        return em.trim().parse::<f32>().ok().map(|e| e * 14.0);
    }
    trimmed.parse::<f32>().ok()
}

fn parse_color_anywhere(v: &str) -> Option<RgbaColor> {
    if let Some(exact) = parse_color(v) {
        return Some(exact);
    }
    for part in v.split(|c: char| c.is_whitespace() || c == ',') {
        if let Some(col) = parse_color(part.trim()) {
            return Some(col);
        }
    }
    None
}

fn parse_color(v: &str) -> Option<RgbaColor> {
    let s = v.trim();
    if s.eq_ignore_ascii_case("transparent") {
        return Some(RgbaColor::new(0, 0, 0, 0));
    }
    if let Some(hex_str) = s.strip_prefix('#') {
        let h = hex_str.split_whitespace().next().unwrap_or(hex_str);
        if h.len() == 6 {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            return Some(RgbaColor::new(r, g, b, 255));
        }
        if h.len() == 8 {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            let a = u8::from_str_radix(&h[6..8], 16).ok()?;
            return Some(RgbaColor::new(r, g, b, a));
        }
        if h.len() == 3 {
            let r = u8::from_str_radix(&h[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&h[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&h[2..3], 16).ok()? * 17;
            return Some(RgbaColor::new(r, g, b, 255));
        }
    }
    let lower = s.to_ascii_lowercase();
    if let Some(inner) = lower.strip_prefix("rgb(").and_then(|x| x.strip_suffix(')')) {
        let parts: Vec<u8> = inner
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse::<u8>().ok())
            .collect();
        if parts.len() >= 3 {
            return Some(RgbaColor::new(parts[0], parts[1], parts[2], 255));
        }
    }
    if let Some(inner) = lower.strip_prefix("rgba(").and_then(|x| x.strip_suffix(')')) {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 4 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            let af = parts[3].parse::<f32>().ok()?;
            let a = (af.clamp(0.0, 1.0) * 255.0) as u8;
            return Some(RgbaColor::new(r, g, b, a));
        }
    }
    match lower.as_str() {
        "white" => Some(RgbaColor::new(255, 255, 255, 255)),
        "black" => Some(RgbaColor::new(0, 0, 0, 255)),
        "cyan" => Some(RgbaColor::new(34, 211, 238, 255)),
        "red" => Some(RgbaColor::new(220, 38, 38, 255)),
        "green" => Some(RgbaColor::new(31, 136, 61, 255)),
        "blue" => Some(RgbaColor::new(9, 105, 218, 255)),
        "gray" | "grey" => Some(RgbaColor::new(101, 109, 118, 255)),
        _ => None,
    }
}
