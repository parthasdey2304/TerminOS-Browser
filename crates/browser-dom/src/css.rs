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

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputedStyle {
    pub display: CssDisplay,
    pub flex_direction: CssFlexDirection,
    pub width_px: Option<f32>,
    pub height_px: Option<f32>,
    pub padding_px: f32,
    pub margin_bottom_px: f32,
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
            width_px: None,
            height_px: None,
            padding_px: 0.0,
            margin_bottom_px: 0.0,
            gap_px: 6.0,
            font_size_px: 14.0,
            border_radius_px: 0.0,
            background: None,
            border_color: None,
            color: RgbaColor::new(224, 226, 241, 255),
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
        let mut parser = Parser::new(css_text);

        while !parser.is_exhausted() {
            let mut selector_parts = Vec::new();
            let mut found_block = false;

            while let Ok(tok) = parser.next_including_whitespace() {
                match tok {
                    Token::CurlyBracketBlock => {
                        found_block = true;
                        break;
                    }
                    Token::AtKeyword(_) => {
                        // Skip @media / @keyframes blocks cleanly in baseline stylesheet
                        while let Ok(t) = parser.next_including_whitespace() {
                            if matches!(t, Token::CurlyBracketBlock | Token::Semicolon) {
                                break;
                            }
                        }
                        selector_parts.clear();
                    }
                    other => selector_parts.push(token_to_text(other)),
                }
            }

            if !found_block {
                break;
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
                    if !s.is_empty() {
                        rules.push(CssRule {
                            selector: s.to_string(),
                            declarations: decls.clone(),
                        });
                    }
                }
            }
        }

        Self { rules }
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
    let mut style = default_ua_style(arena.tag_name(key).unwrap_or("div"));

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

fn default_ua_style(tag: &str) -> ComputedStyle {
    let mut s = ComputedStyle::default();
    match tag {
        "head" | "script" | "style" | "meta" | "link" | "title" => {
            s.display = CssDisplay::None;
        }
        "h1" => {
            s.font_size_px = 26.0;
            s.margin_bottom_px = 10.0;
        }
        "h2" => {
            s.font_size_px = 20.0;
            s.margin_bottom_px = 8.0;
        }
        "h3" => {
            s.font_size_px = 16.0;
            s.margin_bottom_px = 6.0;
        }
        "p" => {
            s.margin_bottom_px = 8.0;
        }
        "form" => {
            s.display = CssDisplay::Flex;
            s.flex_direction = CssFlexDirection::Column;
            s.gap_px = 10.0;
            s.padding_px = 16.0;
            s.background = Some(RgbaColor::new(18, 22, 34, 255));
            s.border_color = Some(RgbaColor::new(30, 41, 59, 255));
            s.border_radius_px = 10.0;
        }
        "input" => {
            s.height_px = Some(34.0);
            s.padding_px = 8.0;
            s.background = Some(RgbaColor::new(10, 14, 24, 255));
            s.border_color = Some(RgbaColor::new(30, 41, 59, 255));
            s.border_radius_px = 6.0;
        }
        "button" => {
            s.height_px = Some(34.0);
            s.padding_px = 10.0;
            s.background = Some(RgbaColor::new(34, 211, 238, 255));
            s.color = RgbaColor::new(6, 9, 19, 255);
            s.border_radius_px = 6.0;
        }
        "a" => {
            s.display = CssDisplay::Inline;
            s.color = RgbaColor::new(34, 211, 238, 255);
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
    // Handle descendant combinators by matching the rightmost compound selector
    let target = selector.split_whitespace().last().unwrap_or(selector);
    if target == "*" {
        return true;
    }
    if let Some(id) = target.strip_prefix('#') {
        return el.id_attr.as_deref() == Some(id);
    }
    if let Some(cls) = target.strip_prefix('.') {
        return arena
            .interner
            .get(cls)
            .is_some_and(|spur| el.classes.contains(&spur));
    }
    if let Some((tag_part, cls_part)) = target.split_once('.') {
        let tag_ok = arena.tag_name(key) == Some(tag_part);
        let cls_ok = arena
            .interner
            .get(cls_part)
            .is_some_and(|spur| el.classes.contains(&spur));
        return tag_ok && cls_ok;
    }
    arena.tag_name(key) == Some(target)
}

fn apply_declarations(style: &mut ComputedStyle, decls: &[CssDeclaration]) {
    for d in decls {
        let v = d.value.trim();
        match d.property.as_str() {
            "display" => {
                style.display = match v {
                    "none" => CssDisplay::None,
                    "flex" => CssDisplay::Flex,
                    "grid" => CssDisplay::Grid,
                    "inline" | "inline-block" => CssDisplay::Inline,
                    _ => CssDisplay::Block,
                };
            }
            "flex-direction" => {
                style.flex_direction = if v.starts_with("row") {
                    CssFlexDirection::Row
                } else {
                    CssFlexDirection::Column
                };
            }
            "width" => {
                if let Some(px) = parse_px(v) {
                    style.width_px = Some(px);
                }
            }
            "height" => {
                if let Some(px) = parse_px(v) {
                    style.height_px = Some(px);
                }
            }
            "padding" => {
                if let Some(px) = parse_px(v) {
                    style.padding_px = px;
                }
            }
            "margin-bottom" | "margin" => {
                if let Some(px) = parse_px(v) {
                    style.margin_bottom_px = px;
                }
            }
            "gap" => {
                if let Some(px) = parse_px(v) {
                    style.gap_px = px;
                }
            }
            "font-size" => {
                if let Some(px) = parse_px(v) {
                    style.font_size_px = px;
                }
            }
            "border-radius" => {
                if let Some(px) = parse_px(v) {
                    style.border_radius_px = px;
                }
            }
            "background" | "background-color" => {
                if let Some(col) = parse_color(v) {
                    style.background = Some(col);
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

fn parse_px(v: &str) -> Option<f32> {
    let trimmed = v.trim();
    if let Some(num) = trimmed.strip_suffix("px") {
        return num.trim().parse::<f32>().ok();
    }
    if let Some(rem) = trimmed.strip_suffix("rem") {
        return rem.trim().parse::<f32>().ok().map(|r| r * 16.0);
    }
    trimmed.parse::<f32>().ok()
}

fn parse_color(v: &str) -> Option<RgbaColor> {
    let s = v.trim();
    if let Some(hex_str) = s.strip_prefix('#') {
        if hex_str.len() == 6 {
            let r = u8::from_str_radix(&hex_str[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex_str[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex_str[4..6], 16).ok()?;
            return Some(RgbaColor::new(r, g, b, 255));
        }
        if hex_str.len() == 3 {
            let r = u8::from_str_radix(&hex_str[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex_str[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex_str[2..3], 16).ok()? * 17;
            return Some(RgbaColor::new(r, g, b, 255));
        }
    }
    match s.to_ascii_lowercase().as_str() {
        "white" => Some(RgbaColor::new(255, 255, 255, 255)),
        "black" => Some(RgbaColor::new(0, 0, 0, 255)),
        "cyan" => Some(RgbaColor::new(34, 211, 238, 255)),
        "red" => Some(RgbaColor::new(248, 113, 113, 255)),
        _ => None,
    }
}
