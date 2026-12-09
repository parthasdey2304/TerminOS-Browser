//! Pure-Rust `taffy 0.16` Flexbox/Grid layout engine + display list generation.

use crate::arena::{DomArena, NodeKind};
use crate::css::{compute_style_for_node, ComputedStyle, CssDisplay, CssFlexDirection, RgbaColor, Stylesheet};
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
    fixed_height: Option<f32>,
}

pub struct LayoutEngineResult {
    pub boxes: Vec<LayoutBox>,
    pub rects_by_key: HashMap<NodeKey, ComputedRect>,
    pub summaries: Vec<DomNodeSummary>,
    pub layout_tree_bytes: usize,
}

/// Runs `taffy::TaffyTree` layout over the SlotMap arena DOM and computes display boxes.
pub fn compute_layout(
    arena: &DomArena,
    sheets: &[Stylesheet],
    viewport_width: f32,
) -> LayoutEngineResult {
    let mut taffy: TaffyTree<LeafTextContext> = TaffyTree::new();
    let mut node_to_taffy: HashMap<NodeKey, NodeId> = HashMap::new();
    let mut styles_by_node: HashMap<NodeKey, ComputedStyle> = HashMap::new();
    let mut ordered_dom_nodes: Vec<(NodeKey, usize)> = Vec::new();

    // Locate <body> if present, else start from document root
    let start_key = arena.query_selector("body").unwrap_or(arena.root);

    build_taffy_subtree(
        arena,
        sheets,
        start_key,
        0,
        &mut taffy,
        &mut node_to_taffy,
        &mut styles_by_node,
        &mut ordered_dom_nodes,
    );

    if let Some(&root_tid) = node_to_taffy.get(&start_key) {
        let available = Size {
            width: AvailableSpace::Definite(viewport_width.max(320.0)),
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
                                AvailableSpace::Definite(w) => w,
                                _ => viewport_width.max(320.0),
                            };
                            let width = known_dims.width.unwrap_or(
                                avail_w.min((ctx.text_len as f32 * ctx.font_size * 0.56).max(60.0)),
                            );
                            let chars_per_line = (width / (ctx.font_size * 0.55)).max(12.0);
                            let lines = ((ctx.text_len as f32) / chars_per_line).ceil().max(1.0);
                            let height = ctx
                                .fixed_height
                                .or(known_dims.height)
                                .unwrap_or(lines * (ctx.font_size * 1.45));
                            Size { width, height }
                        } else {
                            Size::ZERO
                        }
                    },
                )
            },
        );
    }

    // Compute absolute coordinates by accumulating parent offsets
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

    let mut boxes = Vec::new();
    let mut summaries = Vec::new();

    for (key, depth) in ordered_dom_nodes {
        let Some(rect) = rects_by_key.get(&key).cloned() else {
            continue;
        };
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

    let layout_tree_bytes = taffy.total_node_count() * 256 + boxes.len() * std::mem::size_of::<LayoutBox>();
    LayoutEngineResult {
        boxes,
        rects_by_key,
        summaries,
        layout_tree_bytes,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_taffy_subtree(
    arena: &DomArena,
    sheets: &[Stylesheet],
    key: NodeKey,
    depth: usize,
    taffy: &mut TaffyTree<LeafTextContext>,
    node_to_taffy: &mut HashMap<NodeKey, NodeId>,
    styles_by_node: &mut HashMap<NodeKey, ComputedStyle>,
    ordered_dom_nodes: &mut Vec<(NodeKey, usize)>,
) -> Option<NodeId> {
    let node = arena.nodes.get(key)?;
    match &node.kind {
        NodeKind::Comment(_) => None,
        NodeKind::Text(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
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
                        text_len: trimmed.len(),
                        font_size: parent_style.font_size_px,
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
            let computed = compute_style_for_node(arena, key, sheets);
            if computed.display == CssDisplay::None {
                return None;
            }
            styles_by_node.insert(key, computed.clone());
            ordered_dom_nodes.push((key, depth));

            let tag = arena.tag_name(key).unwrap_or("");
            if tag == "input" || tag == "button" {
                let tstyle = to_taffy_style(&computed);
                let tid = taffy
                    .new_leaf_with_context(
                        tstyle,
                        LeafTextContext {
                            text_len: 18,
                            font_size: computed.font_size_px,
                            fixed_height: computed.height_px.or(Some(34.0)),
                        },
                    )
                    .ok()?;
                node_to_taffy.insert(key, tid);
                return Some(tid);
            }

            let mut child_tids = Vec::new();
            for &child in &node.children {
                if let Some(cid) = build_taffy_subtree(
                    arena,
                    sheets,
                    child,
                    depth + 1,
                    taffy,
                    node_to_taffy,
                    styles_by_node,
                    ordered_dom_nodes,
                ) {
                    child_tids.push(cid);
                }
            }

            let tstyle = to_taffy_style(&computed);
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

fn to_taffy_style(c: &ComputedStyle) -> Style {
    let display = match c.display {
        CssDisplay::None => Display::None,
        CssDisplay::Grid => Display::Grid,
        _ => Display::Flex,
    };
    let flex_direction = match c.flex_direction {
        CssFlexDirection::Row => FlexDirection::Row,
        CssFlexDirection::Column => FlexDirection::Column,
    };
    Style {
        display,
        flex_direction,
        size: Size {
            width: c.width_px.map(length).unwrap_or_else(auto),
            height: c.height_px.map(length).unwrap_or_else(auto),
        },
        padding: Rect::length(c.padding_px),
        margin: Rect {
            left: length(0.0),
            right: length(0.0),
            top: length(0.0),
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
            if let Some(parent) = arena.nodes[key].parent {
                if arena.tag_name(parent) == Some("a") {
                    let href = arena.attr(parent, "href").unwrap_or("#").to_string();
                    return PaintKind::Link {
                        text: t.trim().to_string(),
                        href,
                    };
                }
            }
            PaintKind::Text {
                text: t.trim().to_string(),
            }
        }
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
            label: arena.text_content(key).trim().to_string(),
        },
        _ => PaintKind::Container,
    }
}

#[allow(dead_code)]
fn _unused_rgba(_c: RgbaColor) {}
