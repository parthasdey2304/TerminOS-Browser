//! Pure-Rust `taffy 0.16` Flexbox/Grid layout engine + display list generation.

use crate::arena::{DomArena, NodeKind};
use crate::css::{
    compute_style_indexed, ComputedStyle, CssDisplay, CssFlexDirection, IndexedStylesheet,
    RgbaColor, Stylesheet,
};
use crate::{ComputedRect, DomNodeSummary, NodeKey};
use serde::{Deserialize, Serialize};
use slotmap::Key;
use std::collections::HashMap;
use taffy::prelude::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PaintKind {
    Container,
    Text { text: String },
    Link { text: String, href: String },
    Image { src: String, alt: String },
    Input {
        input_type: String,
        placeholder: String,
        value: String,
        is_password: bool,
    },
    Button { label: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutBox {
    pub node_key: String,
    pub tag: String,
    pub rect: ComputedRect,
    pub style: ComputedStyle,
    pub kind: PaintKind,
    pub depth: usize,
}

#[derive(Debug, Clone)]
struct LeafTextContext {
    text_len: usize,
    font_size: f32,
    fixed_width: Option<f32>,
    fixed_height: Option<f32>,
}

pub struct LayoutEngineResult {
    pub boxes: Vec<LayoutBox>,
    pub rects_by_key: HashMap<NodeKey, ComputedRect>,
    pub summaries: Vec<DomNodeSummary>,
    pub layout_tree_bytes: usize,
    pub page_background: RgbaColor,
    pub document_height: f32,
}

/// Runs `taffy::TaffyTree` layout over the SlotMap arena DOM and computes display boxes.
pub fn compute_layout(
    arena: &DomArena,
    sheets: &[Stylesheet],
    viewport_width: f32,
) -> LayoutEngineResult {
    compute_layout_with_theme(arena, sheets, viewport_width, false)
}

pub fn compute_layout_with_theme(
    arena: &DomArena,
    sheets: &[Stylesheet],
    viewport_width: f32,
    dark_internal: bool,
) -> LayoutEngineResult {
    let mut taffy: TaffyTree<LeafTextContext> = TaffyTree::new();
    let mut node_to_taffy: HashMap<NodeKey, NodeId> = HashMap::new();
    let mut styles_by_node: HashMap<NodeKey, ComputedStyle> = HashMap::new();
    let mut ordered_dom_nodes: Vec<(NodeKey, usize)> = Vec::new();

    let start_key = arena.query_selector("body").unwrap_or(arena.root);
    let vp_w = viewport_width.max(320.0);
    let style_index = IndexedStylesheet::build(sheets);

    build_taffy_subtree(
        arena,
        &style_index,
        start_key,
        0,
        vp_w,
        dark_internal,
        &mut taffy,
        &mut node_to_taffy,
        &mut styles_by_node,
        &mut ordered_dom_nodes,
    );

    if let Some(&root_tid) = node_to_taffy.get(&start_key) {
        let available = Size {
            width: AvailableSpace::Definite(vp_w),
            height: AvailableSpace::MaxContent,
        };
        let _ = taffy.compute_layout_with_measure(
            root_tid,
            available,
            |inputs, _node_id, node_ctx, style| {
                taffy::compute_leaf_layout(
                    inputs,
                    style,
                    |_, _| 0.0,
                    |known_dims, available_space| {
                        if let Some(ctx) = node_ctx.as_deref() {
                            let avail_w = match available_space.width {
                                AvailableSpace::Definite(w) => w.max(40.0),
                                _ => vp_w,
                            };
                            let natural_w =
                                (ctx.text_len as f32 * ctx.font_size * 0.56 + 6.0).max(24.0);
                            let width = ctx
                                .fixed_width
                                .or(known_dims.width)
                                .unwrap_or_else(|| avail_w.min(natural_w));
                            let chars_per_line = (width / (ctx.font_size * 0.56)).max(8.0);
                            let lines = ((ctx.text_len as f32) / chars_per_line).ceil().max(1.0);
                            let height = ctx
                                .fixed_height
                                .or(known_dims.height)
                                .unwrap_or(lines * (ctx.font_size * 1.42));
                            Size { width, height }
                        } else {
                            Size::ZERO
                        }
                    },
                )
            },
        );
    }

    let mut rects_by_key: HashMap<NodeKey, ComputedRect> = HashMap::new();
    if let Some(&root_tid) = node_to_taffy.get(&start_key) {
        collect_absolute_rects(
            arena,
            &taffy,
            &node_to_taffy,
            start_key,
            root_tid,
            0.0,
            0.0,
            &mut rects_by_key,
        );
    }

    let page_background = styles_by_node
        .get(&start_key)
        .and_then(|s| s.background)
        .filter(|bg| bg.a > 10)
        .unwrap_or_else(|| {
            if dark_internal {
                RgbaColor::new(6, 9, 19, 255)
            } else {
                RgbaColor::new(255, 255, 255, 255)
            }
        });

    let mut boxes = Vec::new();
    let mut summaries = Vec::new();
    let mut max_y = 0.0_f32;

    for (key, depth) in ordered_dom_nodes {
        let Some(rect) = rects_by_key.get(&key).cloned() else {
            continue;
        };
        max_y = max_y.max(rect.y + rect.height);
        let style = styles_by_node.get(&key).cloned().unwrap_or_default();
        let tag = arena.tag_name(key).unwrap_or("node").to_string();
        let key_str = format!("[{:?}]", key.data());

        let (id_attr, classes) = match &arena.nodes[key].kind {
            NodeKind::Element(el) => (
                el.id_attr.clone(),
                el.classes
                    .iter()
                    .map(|c| arena.interner.resolve(c).to_string())
                    .collect(),
            ),
            _ => (None, Vec::new()),
        };

        let display_str = match style.display {
            CssDisplay::Flex => match style.flex_direction {
                CssFlexDirection::Row => "flex (row)",
                CssFlexDirection::Column => "flex (column)",
            },
            CssDisplay::Grid => "grid",
            CssDisplay::Inline => "inline",
            CssDisplay::None => "none",
            CssDisplay::Block => "block",
        };

        if matches!(arena.nodes[key].kind, NodeKind::Element(_)) {
            summaries.push(DomNodeSummary {
                key: key_str.clone(),
                tag: tag.clone(),
                id_attr,
                classes,
                depth,
                bounds: rect.clone(),
                display: display_str.into(),
            });
        }

        let paint_kind = classify_paint_kind(arena, key, &tag);
        boxes.push(LayoutBox {
            node_key: key_str,
            tag,
            rect,
            style,
            kind: paint_kind,
            depth,
        });
    }

    let layout_tree_bytes =
        taffy.total_node_count() * 256 + boxes.len() * std::mem::size_of::<LayoutBox>();
    LayoutEngineResult {
        boxes,
        rects_by_key,
        summaries,
        layout_tree_bytes,
        page_background,
        document_height: max_y.max(320.0),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_taffy_subtree(
    arena: &DomArena,
    style_index: &IndexedStylesheet<'_>,
    key: NodeKey,
    depth: usize,
    viewport_width: f32,
    dark_internal: bool,
    taffy: &mut TaffyTree<LeafTextContext>,
    node_to_taffy: &mut HashMap<NodeKey, NodeId>,
    styles_by_node: &mut HashMap<NodeKey, ComputedStyle>,
    ordered_dom_nodes: &mut Vec<(NodeKey, usize)>,
) -> Option<NodeId> {
    let node = arena.nodes.get(key)?;
    match &node.kind {
        NodeKind::Comment(_) => None,
        NodeKind::Text(text) => {
            let collapsed = collapse_ws(text);
            if collapsed.is_empty() {
                return None;
            }
            let parent_style = node
                .parent
                .and_then(|p| styles_by_node.get(&p))
                .cloned()
                .unwrap_or_default();
            let style = Style {
                margin: Rect {
                    left: length(0.0),
                    right: length(0.0),
                    top: length(0.0),
                    bottom: length(parent_style.margin_bottom_px),
                },
                ..Default::default()
            };
            let tid = taffy
                .new_leaf_with_context(
                    style,
                    LeafTextContext {
                        text_len: collapsed.chars().count(),
                        font_size: parent_style.font_size_px,
                        fixed_width: None,
                        fixed_height: None,
                    },
                )
                .ok()?;
            node_to_taffy.insert(key, tid);
            styles_by_node.insert(key, parent_style);
            ordered_dom_nodes.push((key, depth));
            Some(tid)
        }
        NodeKind::Document | NodeKind::Element(_) => {
            let mut computed = compute_style_indexed(arena, key, style_index, dark_internal);
            if computed.display == CssDisplay::None {
                return None;
            }

            let tag = arena.tag_name(key).unwrap_or("");
            if tag == "body" && computed.width_px.is_none() {
                computed.width_px = Some(viewport_width);
            }

            if tag == "input" {
                let mut tstyle = to_taffy_style(&computed, viewport_width);
                let iw = computed.width_px.unwrap_or(260.0);
                tstyle.size.width = length(iw);
                tstyle.size.height = length(computed.height_px.unwrap_or(34.0));
                let tid = taffy.new_leaf(tstyle).ok()?;
                styles_by_node.insert(key, computed);
                ordered_dom_nodes.push((key, depth));
                node_to_taffy.insert(key, tid);
                return Some(tid);
            }

            if tag == "button" {
                let label = extract_button_label(arena, key);
                if label.is_empty() {
                    // Omit purely decorative empty icon buttons rather than drawing blank boxes
                    return None;
                }
                let tstyle = to_taffy_style(&computed, viewport_width);
                let btn_w = computed
                    .width_px
                    .unwrap_or_else(|| (label.chars().count() as f32 * 8.2 + 28.0).clamp(64.0, 260.0));
                let tid = taffy
                    .new_leaf_with_context(
                        tstyle,
                        LeafTextContext {
                            text_len: label.chars().count(),
                            font_size: computed.font_size_px,
                            fixed_width: Some(btn_w),
                            fixed_height: computed.height_px.or(Some(32.0)),
                        },
                    )
                    .ok()?;
                styles_by_node.insert(key, computed);
                ordered_dom_nodes.push((key, depth));
                node_to_taffy.insert(key, tid);
                return Some(tid);
            }

            if tag == "img" {
                let w = parse_html_dim(arena.attr(key, "width")).unwrap_or(220.0).clamp(16.0, viewport_width * 0.65);
                let h = parse_html_dim(arena.attr(key, "height")).unwrap_or(140.0).clamp(16.0, 420.0);
                let mut tstyle = to_taffy_style(&computed, viewport_width);
                tstyle.size.width = length(computed.width_px.unwrap_or(w));
                tstyle.size.height = length(computed.height_px.unwrap_or(h));
                let tid = taffy.new_leaf(tstyle).ok()?;
                styles_by_node.insert(key, computed);
                ordered_dom_nodes.push((key, depth));
                node_to_taffy.insert(key, tid);
                return Some(tid);
            }

            if tag == "svg" {
                // Treat inline SVGs as lightweight 16x16 icons instead of walking 50 <path> nodes
                let mut tstyle = to_taffy_style(&computed, viewport_width);
                tstyle.size.width = length(computed.width_px.unwrap_or(16.0).min(36.0));
                tstyle.size.height = length(computed.height_px.unwrap_or(16.0).min(36.0));
                let tid = taffy.new_leaf(tstyle).ok()?;
                styles_by_node.insert(key, computed);
                ordered_dom_nodes.push((key, depth));
                node_to_taffy.insert(key, tid);
                return Some(tid);
            }

            styles_by_node.insert(key, computed.clone());
            ordered_dom_nodes.push((key, depth));

            let mut child_tids = Vec::new();
            for &child in &node.children {
                if let Some(cid) = build_taffy_subtree(
                    arena,
                    style_index,
                    child,
                    depth + 1,
                    viewport_width,
                    dark_internal,
                    taffy,
                    node_to_taffy,
                    styles_by_node,
                    ordered_dom_nodes,
                ) {
                    child_tids.push(cid);
                }
            }

            let tstyle = to_taffy_style(&computed, viewport_width);
            let tid = if child_tids.is_empty() {
                taffy.new_leaf(tstyle).ok()?
            } else {
                taffy.new_with_children(tstyle, &child_tids).ok()?
            };
            node_to_taffy.insert(key, tid);
            Some(tid)
        }
    }
}

fn to_taffy_style(c: &ComputedStyle, viewport_width: f32) -> Style {
    let display = match c.display {
        CssDisplay::None => Display::None,
        CssDisplay::Grid => Display::Grid,
        _ => Display::Flex,
    };
    let flex_direction = match c.flex_direction {
        CssFlexDirection::Row => FlexDirection::Row,
        CssFlexDirection::Column => FlexDirection::Column,
    };
    let flex_wrap = if c.flex_wrap || matches!(c.flex_direction, CssFlexDirection::Row) {
        FlexWrap::Wrap
    } else {
        FlexWrap::NoWrap
    };
    Style {
        display,
        flex_direction,
        flex_wrap,
        size: Size {
            width: c.width_px.map(length).unwrap_or_else(auto),
            height: c.height_px.map(length).unwrap_or_else(auto),
        },
        max_size: Size {
            width: length(c.max_width_px.unwrap_or(viewport_width)),
            height: auto(),
        },
        padding: Rect::length(c.padding_px),
        margin: Rect {
            left: if c.margin_auto_x { auto() } else { length(0.0) },
            right: if c.margin_auto_x { auto() } else { length(0.0) },
            top: length(c.margin_top_px),
            bottom: length(c.margin_bottom_px),
        },
        gap: Size::length(c.gap_px),
        ..Default::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_absolute_rects(
    arena: &DomArena,
    taffy: &TaffyTree<LeafTextContext>,
    node_to_taffy: &HashMap<NodeKey, NodeId>,
    key: NodeKey,
    tid: NodeId,
    offset_x: f32,
    offset_y: f32,
    out: &mut HashMap<NodeKey, ComputedRect>,
) {
    let Ok(layout) = taffy.layout(tid) else {
        return;
    };
    let abs_x = offset_x + layout.location.x;
    let abs_y = offset_y + layout.location.y;
    out.insert(
        key,
        ComputedRect {
            x: abs_x,
            y: abs_y,
            width: layout.size.width,
            height: layout.size.height,
        },
    );
    if let Some(node) = arena.nodes.get(key) {
        for &child in &node.children {
            if let Some(&ctid) = node_to_taffy.get(&child) {
                collect_absolute_rects(arena, taffy, node_to_taffy, child, ctid, abs_x, abs_y, out);
            }
        }
    }
}

fn classify_paint_kind(arena: &DomArena, key: NodeKey, tag: &str) -> PaintKind {
    match &arena.nodes[key].kind {
        NodeKind::Text(t) => {
            let clean = collapse_ws(t);
            if let Some(href) = find_ancestor_href(arena, key) {
                return PaintKind::Link { text: clean, href };
            }
            PaintKind::Text { text: clean }
        }
        NodeKind::Element(_) if tag == "img" => PaintKind::Image {
            src: arena.attr(key, "src").unwrap_or("").trim().to_string(),
            alt: arena.attr(key, "alt").unwrap_or("").trim().to_string(),
        },
        NodeKind::Element(_) if tag == "input" => {
            let input_type = arena.attr(key, "type").unwrap_or("text").to_string();
            let placeholder = arena.attr(key, "placeholder").unwrap_or("").to_string();
            let value = arena.attr(key, "value").unwrap_or("").to_string();
            PaintKind::Input {
                is_password: input_type.eq_ignore_ascii_case("password"),
                input_type,
                placeholder,
                value,
            }
        }
        NodeKind::Element(_) if tag == "button" => PaintKind::Button {
            label: extract_button_label(arena, key),
        },
        _ => PaintKind::Container,
    }
}

fn extract_button_label(arena: &DomArena, key: NodeKey) -> String {
    let raw = collapse_ws(&arena.text_content(key));
    if !raw.is_empty() {
        return raw;
    }
    if let Some(lbl) = arena.attr(key, "aria-label").or_else(|| arena.attr(key, "title")).or_else(|| arena.attr(key, "value")) {
        return collapse_ws(lbl);
    }
    String::new()
}

fn find_ancestor_href(arena: &DomArena, key: NodeKey) -> Option<String> {
    let mut cur = arena.nodes.get(key)?.parent;
    let mut depth = 0;
    while let Some(p) = cur {
        if arena.tag_name(p) == Some("a") {
            return Some(arena.attr(p, "href").unwrap_or("#").to_string());
        }
        cur = arena.nodes.get(p).and_then(|n| n.parent);
        depth += 1;
        if depth > 4 {
            break;
        }
    }
    None
}

fn parse_html_dim(raw: Option<&str>) -> Option<f32> {
    let s = raw?.trim().trim_end_matches("px");
    s.parse::<f32>().ok()
}

fn collapse_ws(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[allow(dead_code)]
fn _unused_rgba(_c: RgbaColor) {}
