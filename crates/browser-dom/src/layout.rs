//! Pure-Rust `taffy 0.16` Flexbox/Grid layout engine + display list generation with
//! SVG path extraction, hidden-input omission, inline flow, and full form/button bindings.

use crate::arena::{DomArena, NodeKind};
use crate::css::{
    compute_style_indexed, ComputedStyle, CssDisplay, CssFlexDirection, IndexedStylesheet,
    RgbaColor, Stylesheet,
};
use crate::{ComputedRect, DomNodeSummary, HiddenFormInput, NodeKey};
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
    Svg {
        vb_w: f32,
        vb_h: f32,
        paths: Vec<String>,
    },
    Input {
        name: String,
        form_key: Option<String>,
        input_type: String,
        placeholder: String,
        value: String,
        is_password: bool,
    },
    Button {
        label: String,
        form_key: Option<String>,
        action: String,
        method: String,
        onclick: Option<String>,
        is_submit: bool,
    },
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
    pub hidden_inputs: Vec<HiddenFormInput>,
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
    let mut hidden_inputs: Vec<HiddenFormInput> = Vec::new();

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
        &mut hidden_inputs,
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
                                (ctx.text_len as f32 * ctx.font_size * 0.54 + 6.0).max(20.0);
                            let width = ctx
                                .fixed_width
                                .or(known_dims.width)
                                .unwrap_or_else(|| avail_w.min(natural_w));
                            let chars_per_line = (width / (ctx.font_size * 0.54)).max(8.0);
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
        hidden_inputs,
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
    hidden_inputs: &mut Vec<HiddenFormInput>,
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
                    bottom: length(parent_style.margin.bottom),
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
            let tag = arena.tag_name(key).unwrap_or("");
            // Always capture hidden inputs inside <form> even when hidden from visual layout!
            if tag == "input"
                && arena
                    .attr(key, "type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
            {
                let form_key = arena
                    .find_ancestor_tag(key, "form")
                    .map(|fk| format!("[{:?}]", fk.data()));
                if let Some(name) = arena.attr(key, "name") {
                    hidden_inputs.push(HiddenFormInput {
                        form_key,
                        name: name.to_string(),
                        value: arena.attr(key, "value").unwrap_or("").to_string(),
                    });
                }
                return None;
            }

            let mut computed = compute_style_indexed(arena, key, style_index, dark_internal);
            if computed.display == CssDisplay::None {
                return None;
            }

            if tag == "body" && computed.width_px.is_none() {
                computed.width_px = Some(viewport_width);
            }

            if tag == "input" {
                let ty = arena.attr(key, "type").unwrap_or("text");
                if ty.eq_ignore_ascii_case("submit")
                    || ty.eq_ignore_ascii_case("button")
                    || ty.eq_ignore_ascii_case("reset")
                {
                    let label = arena
                        .attr(key, "value")
                        .or_else(|| arena.attr(key, "aria-label"))
                        .map(collapse_ws)
                        .unwrap_or_else(|| "Submit".into());
                    let tstyle = to_taffy_style(&computed, viewport_width);
                    let tid = taffy
                        .new_leaf_with_context(
                            tstyle,
                            LeafTextContext {
                                text_len: label.chars().count(),
                                font_size: computed.font_size_px,
                                fixed_width: if computed.width_pct.is_some() {
                                    None
                                } else {
                                    computed.width_px
                                },
                                fixed_height: computed.height_px.or(Some(34.0)),
                            },
                        )
                        .ok()?;
                    styles_by_node.insert(key, computed);
                    ordered_dom_nodes.push((key, depth));
                    node_to_taffy.insert(key, tid);
                    return Some(tid);
                }

                let mut tstyle = to_taffy_style(&computed, viewport_width);
                if computed.width_pct.is_none() && computed.width_px.is_none() {
                    tstyle.size.width = length(260.0);
                }
                tstyle.size.height = length(computed.height_px.unwrap_or(32.0));
                let tid = taffy.new_leaf(tstyle).ok()?;
                styles_by_node.insert(key, computed);
                ordered_dom_nodes.push((key, depth));
                node_to_taffy.insert(key, tid);
                return Some(tid);
            }

            if tag == "button" {
                let label = extract_button_label(arena, key);
                if label.is_empty() {
                    return None;
                }
                let tstyle = to_taffy_style(&computed, viewport_width);
                let btn_w = if computed.width_pct.is_some() {
                    None
                } else {
                    computed.width_px.or_else(|| {
                        Some((label.chars().count() as f32 * 7.8 + 20.0).clamp(48.0, 260.0))
                    })
                };
                let tid = taffy
                    .new_leaf_with_context(
                        tstyle,
                        LeafTextContext {
                            text_len: label.chars().count(),
                            font_size: computed.font_size_px,
                            fixed_width: btn_w,
                            fixed_height: computed.height_px.or(Some(if computed.is_link_button {
                                22.0
                            } else {
                                32.0
                            })),
                        },
                    )
                    .ok()?;
                styles_by_node.insert(key, computed);
                ordered_dom_nodes.push((key, depth));
                node_to_taffy.insert(key, tid);
                return Some(tid);
            }

            if tag == "img" {
                let w = parse_html_dim(arena.attr(key, "width"))
                    .unwrap_or(220.0)
                    .clamp(16.0, viewport_width * 0.65);
                let h = parse_html_dim(arena.attr(key, "height"))
                    .unwrap_or(140.0)
                    .clamp(16.0, 420.0);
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
                let w = parse_html_dim(arena.attr(key, "width")).unwrap_or(18.0);
                let h = parse_html_dim(arena.attr(key, "height")).unwrap_or(18.0);
                // Omit small decorative aria-hidden SVGs unless brand logo / large graphic
                if arena.attr(key, "aria-hidden") == Some("true") && w < 24.0 && h < 24.0 {
                    return None;
                }
                let paths = extract_svg_paths(arena, key);
                if paths.is_empty() {
                    return None;
                }
                let mut tstyle = to_taffy_style(&computed, viewport_width);
                tstyle.size.width = length(computed.width_px.unwrap_or(w).clamp(16.0, 128.0));
                tstyle.size.height = length(computed.height_px.unwrap_or(h).clamp(16.0, 128.0));
                let tid = taffy.new_leaf(tstyle).ok()?;
                styles_by_node.insert(key, computed);
                ordered_dom_nodes.push((key, depth));
                node_to_taffy.insert(key, tid);
                return Some(tid);
            }

            // Detect inline-only children containers (`p`, `div`) so "New to GitHub? Create an account" flows horizontally
            if !computed.explicit_flex_dir && has_multiple_inline_children(arena, key) {
                computed.display = CssDisplay::Flex;
                computed.flex_direction = CssFlexDirection::Row;
                computed.flex_wrap = true;
                computed.gap_px = 5.0;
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
                    hidden_inputs,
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

fn has_multiple_inline_children(arena: &DomArena, key: NodeKey) -> bool {
    let Some(node) = arena.nodes.get(key) else {
        return false;
    };
    let mut visible_count = 0usize;
    let mut has_inline_el = false;
    for &c in &node.children {
        let Some(cn) = arena.nodes.get(c) else {
            continue;
        };
        match &cn.kind {
            NodeKind::Comment(_) => {}
            NodeKind::Text(t) => {
                if !t.trim().is_empty() {
                    visible_count += 1;
                }
            }
            NodeKind::Element(_) => {
                let ctag = arena.tag_name(c).unwrap_or("");
                if matches!(
                    ctag,
                    "a" | "span" | "strong" | "b" | "em" | "i" | "code" | "small"
                ) {
                    visible_count += 1;
                    has_inline_el = true;
                } else {
                    return false;
                }
            }
            NodeKind::Document => {}
        }
    }
    has_inline_el && visible_count >= 2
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
    let width_dim = if let Some(px) = c.width_px {
        length(px)
    } else if let Some(pct) = c.width_pct {
        percent(pct)
    } else {
        auto()
    };

    Style {
        display,
        flex_direction,
        flex_wrap,
        size: Size {
            width: width_dim,
            height: c.height_px.map(length).unwrap_or_else(auto),
        },
        max_size: Size {
            width: length(c.max_width_px.unwrap_or(viewport_width)),
            height: auto(),
        },
        padding: Rect {
            top: length(c.padding.top),
            right: length(c.padding.right),
            bottom: length(c.padding.bottom),
            left: length(c.padding.left),
        },
        margin: Rect {
            left: if c.margin_auto_x {
                auto()
            } else {
                length(c.margin.left)
            },
            right: if c.margin_auto_x {
                auto()
            } else {
                length(c.margin.right)
            },
            top: length(c.margin.top),
            bottom: length(c.margin.bottom),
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
        NodeKind::Element(_) if tag == "svg" => {
            let (vb_w, vb_h) = parse_viewbox(arena.attr(key, "viewBox")).unwrap_or_else(|| {
                (
                    parse_html_dim(arena.attr(key, "width")).unwrap_or(24.0),
                    parse_html_dim(arena.attr(key, "height")).unwrap_or(24.0),
                )
            });
            PaintKind::Svg {
                vb_w,
                vb_h,
                paths: extract_svg_paths(arena, key),
            }
        }
        NodeKind::Element(_) if tag == "input" => {
            let ty = arena.attr(key, "type").unwrap_or("text");
            let form_node = arena.find_ancestor_tag(key, "form");
            let form_key = form_node.map(|fk| format!("[{:?}]", fk.data()));
            if ty.eq_ignore_ascii_case("submit")
                || ty.eq_ignore_ascii_case("button")
                || ty.eq_ignore_ascii_case("reset")
            {
                let (action, method) = form_action_method(arena, form_node);
                let label = arena
                    .attr(key, "value")
                    .or_else(|| arena.attr(key, "aria-label"))
                    .map(collapse_ws)
                    .unwrap_or_else(|| "Submit".into());
                return PaintKind::Button {
                    label,
                    form_key,
                    action,
                    method,
                    onclick: arena.attr(key, "onclick").map(ToString::to_string),
                    is_submit: ty.eq_ignore_ascii_case("submit"),
                };
            }
            PaintKind::Input {
                name: arena.attr(key, "name").unwrap_or("").to_string(),
                form_key,
                is_password: ty.eq_ignore_ascii_case("password"),
                input_type: ty.to_string(),
                placeholder: arena.attr(key, "placeholder").unwrap_or("").to_string(),
                value: arena.attr(key, "value").unwrap_or("").to_string(),
            }
        }
        NodeKind::Element(_) if tag == "button" => {
            let form_node = arena.find_ancestor_tag(key, "form");
            let form_key = form_node.map(|fk| format!("[{:?}]", fk.data()));
            let (action, method) = form_action_method(arena, form_node);
            let ty = arena.attr(key, "type").unwrap_or("submit");
            let is_submit = form_node.is_some()
                && !ty.eq_ignore_ascii_case("button")
                && !ty.eq_ignore_ascii_case("reset");
            PaintKind::Button {
                label: extract_button_label(arena, key),
                form_key,
                action,
                method,
                onclick: arena.attr(key, "onclick").map(ToString::to_string),
                is_submit,
            }
        }
        _ => PaintKind::Container,
    }
}

fn form_action_method(arena: &DomArena, form_node: Option<NodeKey>) -> (String, String) {
    if let Some(fk) = form_node {
        let action = arena.attr(fk, "action").unwrap_or("").to_string();
        let method = arena.attr(fk, "method").unwrap_or("get").to_ascii_lowercase();
        (action, method)
    } else {
        (String::new(), "get".into())
    }
}

fn extract_svg_paths(arena: &DomArena, svg_key: NodeKey) -> Vec<String> {
    let mut paths = Vec::new();
    let Some(node) = arena.nodes.get(svg_key) else {
        return paths;
    };
    for &c in &node.children {
        if arena.tag_name(c) == Some("path") {
            if let Some(d) = arena.attr(c, "d") {
                paths.push(d.to_string());
            }
        } else if let Some(cn) = arena.nodes.get(c) {
            for &gc in &cn.children {
                if arena.tag_name(gc) == Some("path") {
                    if let Some(d) = arena.attr(gc, "d") {
                        paths.push(d.to_string());
                    }
                }
            }
        }
    }
    paths
}

fn parse_viewbox(raw: Option<&str>) -> Option<(f32, f32)> {
    let nums: Vec<f32> = raw?
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse::<f32>().ok())
        .collect();
    if nums.len() >= 4 {
        Some((nums[2].max(1.0), nums[3].max(1.0)))
    } else {
        None
    }
}

fn extract_button_label(arena: &DomArena, key: NodeKey) -> String {
    let raw = collapse_ws(&arena.text_content(key));
    if !raw.is_empty() {
        return raw;
    }
    if let Some(lbl) = arena
        .attr(key, "aria-label")
        .or_else(|| arena.attr(key, "title"))
        .or_else(|| arena.attr(key, "value"))
    {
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
