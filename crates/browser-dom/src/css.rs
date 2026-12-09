//! CSS parser (`cssparser 0.38`) and selector cascade into compact computed styles.

use crate::arena::{DomArena, NodeKind};
use crate::NodeKey;
use cssparser::{Parser, Token};
use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputedStyle {
    pub display: CssDisplay,
    pub flex_direction: CssFlexDirection,
    pub flex_wrap: bool,
    pub center_items: bool,
    pub center_text: bool,
    pub bold: bool,
    pub width_px: Option<f32>,
    pub max_width_px: Option<f32>,
    pub height_px: Option<f32>,
    pub padding_px: f32,
    pub margin_top_px: f32,
    pub margin_bottom_px: f32,
    pub margin_auto_x: bool,
    pub gap_px: f32,
    pub font_size_px: f32,
    pub border_radius_px: f32,
    pub background: Option<RgbaColor>,
    pub border_color: Option<RgbaColor>,
    pub color: RgbaColor,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: CssDisplay::Block,
            flex_direction: CssFlexDirection::Column,
            flex_wrap: false,
            center_items: false,
            center_text: false,
            bold: false,
            width_px: None,
            max_width_px: None,
            height_px: None,
            padding_px: 0.0,
            margin_top_px: 0.0,
            margin_bottom_px: 0.0,
            margin_auto_x: false,
            gap_px: 6.0,
            font_size_px: 14.0,
            border_radius_px: 0.0,
            background: None,
            border_color: None,
            color: RgbaColor::new(31, 35, 40, 255),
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
        let mut rules = Vec::new();
        // Bound oversized minified vendor CSS to keep initial parse sub-millisecond & tiny RAM
        let bounded = if css_text.len() > 512 * 1024 {
            &css_text[..512 * 1024]
        } else {
            css_text
        };
        let mut parser = Parser::new(bounded);
        parse_stylesheet_rules(&mut parser, &mut rules, 0);
        Self { rules }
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
            // Include desktop @media / @layer blocks; skip print / keyframes / max-width small mobile rules
            let should_descend = (kw == "media"
                && !cond.contains("print")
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
    compute_style_for_node_themed(arena, key, sheets, false)
}

pub fn compute_style_for_node_themed(
    arena: &DomArena,
    key: NodeKey,
    sheets: &[Stylesheet],
    dark_internal: bool,
) -> ComputedStyle {
    let tag = arena.tag_name(key).unwrap_or("div");
    let mut style = default_ua_style(arena, key, tag, dark_internal);
    if style.display == CssDisplay::None {
        return style;
    }

    // Hide semantic inaccessible / visually-hidden helper classes and [hidden]
    if arena.attr(key, "hidden").is_some()
        || arena.has_class(key, "sr-only")
        || arena.has_class(key, "visually-hidden")
        || arena.has_class(key, "d-none")
        || arena.has_class(key, "hidden")
        || arena.has_class(key, "HeaderMenu-toggle")
    {
        style.display = CssDisplay::None;
        return style;
    }

    // Utility classes commonly used in GitHub / Tailwind / Primer CSS
    if arena.has_class(key, "d-flex") || arena.has_class(key, "flex") {
        style.display = CssDisplay::Flex;
        style.flex_direction = CssFlexDirection::Row;
        style.flex_wrap = true;
    }
    if arena.has_class(key, "flex-column") || arena.has_class(key, "flex-col") {
        style.display = CssDisplay::Flex;
        style.flex_direction = CssFlexDirection::Column;
    }
    if arena.has_class(key, "text-center") {
        style.center_text = true;
        style.center_items = true;
    }

    for sheet in sheets {
        for rule in &sheet.rules {
            if matches_simple_selector(arena, key, &rule.selector) {
                apply_declarations(&mut style, &rule.declarations);
            }
        }
    }

    if let Some(inline) = arena.attr(key, "style") {
        let decls = parse_inline_declarations(inline);
        apply_declarations(&mut style, &decls);
    }

    style
}

fn default_ua_style(arena: &DomArena, key: NodeKey, tag: &str, dark_internal: bool) -> ComputedStyle {
    let mut s = ComputedStyle::default();
    if dark_internal {
        s.color = RgbaColor::new(224, 226, 241, 255);
    } else {
        s.color = RgbaColor::new(31, 35, 40, 255);
    }

    match tag {
        "head" | "script" | "style" | "meta" | "link" | "title" | "noscript" | "template" => {
            s.display = CssDisplay::None;
        }
        "body" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Column;
            s.gap_px = 8.0;
            if dark_internal {
                s.background = Some(RgbaColor::new(6, 9, 19, 255));
                s.padding_px = 20.0;
            } else {
                s.background = Some(RgbaColor::new(255, 255, 255, 255));
                s.padding_px = 0.0;
            }
        }
        "header" | "nav" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Row;
            s.flex_wrap = true;
            s.center_items = true;
            s.gap_px = 14.0;
            s.padding_px = 12.0;
            if !dark_internal {
                s.background = Some(RgbaColor::new(246, 248, 250, 255));
                s.border_color = Some(RgbaColor::new(208, 215, 222, 255));
            }
        }
        "ul" | "ol" | "menu" => {
            if arena.has_ancestor_tag(key, "header") || arena.has_ancestor_tag(key, "nav") {
                s.display = CssDisplay::Flex;
                s.flex_direction = CssFlexDirection::Row;
                s.flex_wrap = true;
                s.center_items = true;
                s.gap_px = 12.0;
            } else {
                s.display = CssDisplay::Flex;
                s.flex_direction = CssFlexDirection::Column;
                s.gap_px = 4.0;
                s.padding_px = 6.0;
            }
        }
        "li" => {
            if arena.has_ancestor_tag(key, "header") || arena.has_ancestor_tag(key, "nav") {
                s.display = CssDisplay::Inline;
            }
        }
        "h1" => {
            s.font_size_px = 32.0;
            s.bold = true;
            s.margin_bottom_px = 10.0;
        }
        "h2" => {
            s.font_size_px = 24.0;
            s.bold = true;
            s.margin_bottom_px = 8.0;
        }
        "h3" => {
            s.font_size_px = 18.0;
            s.bold = true;
            s.margin_bottom_px = 6.0;
        }
        "h4" | "h5" => {
            s.font_size_px = 15.0;
            s.bold = true;
            s.margin_bottom_px = 4.0;
        }
        "p" => {
            s.font_size_px = 15.0;
            s.margin_bottom_px = 8.0;
        }
        "main" | "section" | "article" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Column;
            s.gap_px = 10.0;
            if !dark_internal {
                s.padding_px = 16.0;
            }
        }
        "form" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Column;
            s.gap_px = 10.0;
            s.padding_px = 14.0;
            s.border_radius_px = 10.0;
            if dark_internal {
                s.background = Some(RgbaColor::new(18, 22, 34, 255));
                s.border_color = Some(RgbaColor::new(30, 41, 59, 255));
            } else {
                s.background = Some(RgbaColor::new(246, 248, 250, 255));
                s.border_color = Some(RgbaColor::new(208, 215, 222, 255));
            }
        }
        "input" => {
            s.height_px = Some(34.0);
            s.padding_px = 8.0;
            s.border_radius_px = 6.0;
            if dark_internal {
                s.background = Some(RgbaColor::new(10, 14, 24, 255));
                s.border_color = Some(RgbaColor::new(30, 41, 59, 255));
                s.color = RgbaColor::new(224, 226, 241, 255);
            } else {
                s.background = Some(RgbaColor::new(255, 255, 255, 255));
                s.border_color = Some(RgbaColor::new(208, 215, 222, 255));
                s.color = RgbaColor::new(31, 35, 40, 255);
            }
        }
        "button" => {
            s.height_px = Some(32.0);
            s.padding_px = 10.0;
            s.border_radius_px = 6.0;
            let ty = arena.attr(key, "type").unwrap_or("");
            let is_primary = ty.eq_ignore_ascii_case("submit")
                || arena.has_class(key, "btn-primary")
                || arena.has_class(key, "btn-mktg");
            if dark_internal {
                s.background = Some(RgbaColor::new(34, 211, 238, 255));
                s.color = RgbaColor::new(6, 9, 19, 255);
            } else if is_primary {
                s.background = Some(RgbaColor::new(31, 136, 61, 255));
                s.color = RgbaColor::new(255, 255, 255, 255);
            } else {
                s.background = Some(RgbaColor::new(246, 248, 250, 255));
                s.border_color = Some(RgbaColor::new(208, 215, 222, 255));
                s.color = RgbaColor::new(31, 35, 40, 255);
            }
        }
        "a" | "span" | "strong" | "b" | "em" | "i" | "code" | "small" | "label" | "time" => {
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
        _ => {}
    }
    s
}

fn matches_simple_selector(arena: &DomArena, key: NodeKey, selector: &str) -> bool {
    let Some(node) = arena.nodes.get(key) else {
        return false;
    };
    let NodeKind::Element(el) = &node.kind else {
        return false;
    };
    // Strip pseudo-classes cleanly (e.g. :hover unsupported in static layout)
    let raw = selector.split_whitespace().last().unwrap_or(selector);
    if raw.contains(':') {
        return false;
    }
    if raw == "*" {
        return true;
    }
    if let Some(id) = raw.strip_prefix('#') {
        return el.id_attr.as_deref() == Some(id);
    }
    if let Some(cls) = raw.strip_prefix('.') {
        return arena
            .interner
            .get(cls)
            .is_some_and(|spur| el.classes.contains(&spur));
    }
    if let Some((tag_part, cls_part)) = raw.split_once('.') {
        let tag_ok = arena.tag_name(key) == Some(tag_part);
        let cls_ok = arena
            .interner
            .get(cls_part)
            .is_some_and(|spur| el.classes.contains(&spur));
        return tag_ok && cls_ok;
    }
    arena.tag_name(key) == Some(raw)
}

fn apply_declarations(style: &mut ComputedStyle, decls: &[CssDeclaration]) {
    for d in decls {
        let v = d.value.trim();
        match d.property.as_str() {
            "display" => {
                style.display = match v {
                    "none" => CssDisplay::None,
                    "flex" | "inline-flex" => CssDisplay::Flex,
                    "grid" | "inline-grid" => CssDisplay::Grid,
                    "inline" | "inline-block" => CssDisplay::Inline,
                    _ => CssDisplay::Block,
                };
            }
            "visibility" if v == "hidden" => {
                style.display = CssDisplay::None;
            }
            "flex-direction" => {
                style.flex_direction = if v.starts_with("row") {
                    CssFlexDirection::Row
                } else {
                    CssFlexDirection::Column
                };
            }
            "flex-wrap" => {
                style.flex_wrap = v.starts_with("wrap");
            }
            "align-items" | "justify-content" => {
                if v.contains("center") {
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
                if let Some(px) = parse_px(v) {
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
            "padding" | "padding-left" | "padding-right" | "padding-top" | "padding-bottom" => {
                if let Some(px) = parse_first_px(v) {
                    style.padding_px = px;
                }
            }
            "margin" => {
                if v.contains("auto") {
                    style.margin_auto_x = true;
                }
                if let Some(px) = parse_first_px(v) {
                    style.margin_bottom_px = px;
                }
            }
            "margin-top" => {
                if let Some(px) = parse_px(v) {
                    style.margin_top_px = px;
                }
            }
            "margin-bottom" => {
                if let Some(px) = parse_px(v) {
                    style.margin_bottom_px = px;
                }
            }
            "gap" | "column-gap" => {
                if let Some(px) = parse_px(v) {
                    style.gap_px = px;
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
                if let Some(col) = parse_color(v) {
                    style.background = Some(col);
                }
            }
            "border-color" => {
                if let Some(col) = parse_color(v) {
                    style.border_color = Some(col);
                }
            }
            "color" => {
                if let Some(col) = parse_color(v) {
                    style.color = col;
                }
            }
            _ => {}
        }
    }
}

fn parse_first_px(v: &str) -> Option<f32> {
    v.split_whitespace().find_map(parse_px)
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
