//! Contiguous SlotMap arena DOM with `lasso` string interning and `html5ever` TreeSink.

use crate::NodeKey;
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{parse_document, Attribute, ExpandedName, LocalName, Namespace, ParseOpts, QualName};
use lasso::{Rodeo, Spur};
use slotmap::SlotMap;
use std::borrow::Cow;
use std::cell::RefCell;

#[derive(Debug, Clone)]
pub struct InternedAttr {
    pub name: Spur,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct ElementData {
    pub qual_name: QualName,
    pub tag_interned: Spur,
    pub attrs: Vec<InternedAttr>,
    pub id_attr: Option<String>,
    pub classes: Vec<Spur>,
    pub template_contents: Option<NodeKey>,
}

impl ElementData {
    pub fn attr(&self, interner: &Rodeo, key: &str) -> Option<&str> {
        let spur = interner.get(key)?;
        self.attrs
            .iter()
            .find(|a| a.name == spur)
            .map(|a| a.value.as_str())
    }
}

#[derive(Debug, Clone)]
pub enum NodeKind {
    Document,
    Element(ElementData),
    Text(String),
    Comment(String),
}

#[derive(Debug, Clone)]
pub struct DomNode {
    pub parent: Option<NodeKey>,
    pub children: Vec<NodeKey>,
    pub kind: NodeKind,
}

/// Arena-allocated DOM owning a `SlotMap` of nodes and a `lasso::Rodeo` string interner.
/// Zero `Rc<RefCell<_>>` pointers: drops in O(1) when a tab closes or hibernates.
pub struct DomArena {
    pub nodes: SlotMap<NodeKey, DomNode>,
    pub root: NodeKey,
    pub interner: Rodeo,
    pub quirks_mode: QuirksMode,
}

impl Default for DomArena {
    fn default() -> Self {
        let mut nodes = SlotMap::with_capacity_and_key(64);
        let root = nodes.insert(DomNode {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Document,
        });
        Self {
            nodes,
            root,
            interner: Rodeo::default(),
            quirks_mode: QuirksMode::NoQuirks,
        }
    }
}

impl DomArena {
    /// Parses raw HTML bytes directly into the contiguous SlotMap arena + string interner.
    pub fn parse_html_bytes(html_bytes: &[u8]) -> Self {
        let sink = ArenaSink {
            arena: RefCell::new(Self::default()),
        };
        let parser = parse_document(sink, ParseOpts::default());
        parser.from_utf8().one(html_bytes)
    }

    pub fn tag_name(&self, key: NodeKey) -> Option<&str> {
        match &self.nodes.get(key)?.kind {
            NodeKind::Element(el) => Some(self.interner.resolve(&el.tag_interned)),
            NodeKind::Document => Some("#document"),
            NodeKind::Text(_) => Some("#text"),
            NodeKind::Comment(_) => Some("#comment"),
        }
    }

    pub fn attr(&self, key: NodeKey, attr_name: &str) -> Option<&str> {
        let NodeKind::Element(el) = &self.nodes.get(key)?.kind else {
            return None;
        };
        el.attr(&self.interner, attr_name)
    }

    pub fn set_attr(&mut self, key: NodeKey, attr_name: &str, value: String) {
        let spur = self.interner.get_or_intern(attr_name);
        if let Some(node) = self.nodes.get_mut(key) {
            if let NodeKind::Element(el) = &mut node.kind {
                if attr_name.eq_ignore_ascii_case("id") {
                    el.id_attr = Some(value.clone());
                } else if attr_name.eq_ignore_ascii_case("class") {
                    el.classes = value
                        .split_whitespace()
                        .map(|c| self.interner.get_or_intern(c))
                        .collect();
                }
                if let Some(existing) = el.attrs.iter_mut().find(|a| a.name == spur) {
                    existing.value = value;
                } else {
                    el.attrs.push(InternedAttr { name: spur, value });
                }
            }
        }
    }

    pub fn text_content(&self, key: NodeKey) -> String {
        let mut out = String::new();
        self.collect_text(key, &mut out);
        out
    }

    fn collect_text(&self, key: NodeKey, out: &mut String) {
        let Some(node) = self.nodes.get(key) else {
            return;
        };
        match &node.kind {
            NodeKind::Text(t) => out.push_str(t),
            NodeKind::Element(_) | NodeKind::Document => {
                for &child in &node.children {
                    self.collect_text(child, out);
                }
            }
            NodeKind::Comment(_) => {}
        }
    }

    pub fn set_text_content(&mut self, key: NodeKey, text: String) {
        let children_to_detach = self
            .nodes
            .get(key)
            .map(|n| n.children.clone())
            .unwrap_or_default();
        for c in children_to_detach {
            self.nodes.remove(c);
        }
        let text_key = self.nodes.insert(DomNode {
            parent: Some(key),
            children: Vec::new(),
            kind: NodeKind::Text(text),
        });
        if let Some(node) = self.nodes.get_mut(key) {
            node.children = vec![text_key];
        }
    }

    pub fn create_simple_element(&mut self, tag: &str) -> NodeKey {
        let tag_lower = tag.to_ascii_lowercase();
        let spur = self.interner.get_or_intern(&tag_lower);
        let qual = QualName::new(
            None,
            Namespace::from("http://www.w3.org/1999/xhtml"),
            LocalName::from(tag_lower.as_str()),
        );
        self.nodes.insert(DomNode {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Element(ElementData {
                qual_name: qual,
                tag_interned: spur,
                attrs: Vec::new(),
                id_attr: None,
                classes: Vec::new(),
                template_contents: None,
            }),
        })
    }

    pub fn append_child_node(&mut self, parent: NodeKey, child: NodeKey) {
        if let Some(old_parent) = self.nodes.get(child).and_then(|n| n.parent) {
            if let Some(p) = self.nodes.get_mut(old_parent) {
                p.children.retain(|&c| c != child);
            }
        }
        if let Some(c) = self.nodes.get_mut(child) {
            c.parent = Some(parent);
        }
        if let Some(p) = self.nodes.get_mut(parent) {
            p.children.push(child);
        }
    }

    pub fn get_element_by_id(&self, id: &str) -> Option<NodeKey> {
        self.preorder_elements().into_iter().find(|&k| {
            matches!(&self.nodes[k].kind, NodeKind::Element(el) if el.id_attr.as_deref() == Some(id))
        })
    }

    pub fn query_selector(&self, selector: &str) -> Option<NodeKey> {
        let sel = selector.trim();
        let target = sel.split_whitespace().last().unwrap_or(sel);
        if let Some(id) = target.strip_prefix('#') {
            return self.get_element_by_id(id);
        }
        if let Some(cls) = target.strip_prefix('.') {
            let spur = self.interner.get(cls)?;
            return self.preorder_elements().into_iter().find(|&k| {
                matches!(&self.nodes[k].kind, NodeKind::Element(el) if el.classes.contains(&spur))
            });
        }
        if let Some((tag_part, id_part)) = target.split_once('#') {
            let tag_spur = self.interner.get(&tag_part.to_ascii_lowercase())?;
            return self.preorder_elements().into_iter().find(|&k| {
                matches!(
                    &self.nodes[k].kind,
                    NodeKind::Element(el) if el.tag_interned == tag_spur && el.id_attr.as_deref() == Some(id_part)
                )
            });
        }
        if let Some((tag_part, cls_part)) = target.split_once('.') {
            let tag_spur = self.interner.get(&tag_part.to_ascii_lowercase())?;
            let cls_spur = self.interner.get(cls_part)?;
            return self.preorder_elements().into_iter().find(|&k| {
                matches!(
                    &self.nodes[k].kind,
                    NodeKind::Element(el) if el.tag_interned == tag_spur && el.classes.contains(&cls_spur)
                )
            });
        }
        let spur = self.interner.get(&target.to_ascii_lowercase())?;
        self.preorder_elements().into_iter().find(|&k| {
            matches!(&self.nodes[k].kind, NodeKind::Element(el) if el.tag_interned == spur)
        })
    }

    pub fn preorder_elements(&self) -> Vec<NodeKey> {
        let mut out = Vec::new();
        self.walk_elements(self.root, &mut out);
        out
    }

    fn walk_elements(&self, key: NodeKey, out: &mut Vec<NodeKey>) {
        let Some(node) = self.nodes.get(key) else {
            return;
        };
        if matches!(node.kind, NodeKind::Element(_)) {
            out.push(key);
        }
        for &child in &node.children {
            self.walk_elements(child, out);
        }
    }

    pub fn extract_title(&self) -> Option<String> {
        for key in self.preorder_elements() {
            if self.tag_name(key) == Some("title") {
                let text = self.text_content(key).trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }

    /// Extracts inline `<style>` tag contents in document order.
    pub fn extract_style_blocks(&self) -> Vec<String> {
        let mut styles = Vec::new();
        for key in self.preorder_elements() {
            if self.tag_name(key) == Some("style") {
                styles.push(self.text_content(key));
            }
        }
        styles
    }

    /// Extracts `<link rel="stylesheet" href="...">` hrefs, filtering out dark/high-contrast alternate theme duplicates.
    pub fn extract_stylesheet_links(&self) -> Vec<String> {
        let mut links = Vec::new();
        for key in self.preorder_elements() {
            if self.tag_name(key) == Some("link") {
                let rel = self.attr(key, "rel").unwrap_or("").to_ascii_lowercase();
                let as_attr = self.attr(key, "as").unwrap_or("").to_ascii_lowercase();
                let is_style = rel.split_whitespace().any(|r| r == "stylesheet")
                    || (rel.split_whitespace().any(|r| r == "preload") && as_attr == "style");
                if is_style {
                    if let Some(href) = self.attr(key, "href") {
                        let trimmed = href.trim();
                        let lower = trimmed.to_ascii_lowercase();
                        // Skip alternate dark / high-contrast / colorblind theme sheets when loading base styles
                        let is_alt_theme = lower.contains("/dark-")
                            || lower.contains("/dark_")
                            || lower.contains("high_contrast")
                            || lower.contains("colorblind")
                            || lower.contains("tritanopia");
                        if !trimmed.is_empty() && !is_alt_theme && !links.contains(&trimmed.to_string()) {
                            links.push(trimmed.to_string());
                        }
                    }
                }
            }
        }
        links
    }

    pub fn find_ancestor_tag(&self, key: NodeKey, tag: &str) -> Option<NodeKey> {
        let mut cur = self.nodes.get(key).and_then(|n| n.parent);
        while let Some(p) = cur {
            if self.tag_name(p) == Some(tag) {
                return Some(p);
            }
            cur = self.nodes.get(p).and_then(|n| n.parent);
        }
        None
    }

    /// Extracts external `<script src="...">` URLs in document order.
    pub fn extract_script_urls(&self) -> Vec<String> {
        let mut urls = Vec::new();
        for key in self.preorder_elements() {
            if self.tag_name(key) == Some("script") {
                if let Some(src) = self.attr(key, "src") {
                    let trimmed = src.trim();
                    if !trimmed.is_empty() && !urls.contains(&trimmed.to_string()) {
                        urls.push(trimmed.to_string());
                    }
                }
            }
        }
        urls
    }

    /// Extracts `<img src="...">` URLs (excluding huge inline data URIs except SVG/small).
    pub fn extract_image_urls(&self) -> Vec<String> {
        let mut imgs = Vec::new();
        for key in self.preorder_elements() {
            if self.tag_name(key) == Some("img") {
                if let Some(src) = self.attr(key, "src") {
                    let trimmed = src.trim();
                    if !trimmed.is_empty()
                        && !trimmed.starts_with("data:")
                        && !imgs.contains(&trimmed.to_string())
                    {
                        imgs.push(trimmed.to_string());
                    }
                }
            }
        }
        imgs
    }

    pub fn has_class(&self, key: NodeKey, class_name: &str) -> bool {
        let Some(spur) = self.interner.get(class_name) else {
            return false;
        };
        matches!(
            self.nodes.get(key).map(|n| &n.kind),
            Some(NodeKind::Element(el)) if el.classes.contains(&spur)
        )
    }

    pub fn has_ancestor_tag(&self, key: NodeKey, tag: &str) -> bool {
        let mut cur = self.nodes.get(key).and_then(|n| n.parent);
        while let Some(p) = cur {
            if self.tag_name(p) == Some(tag) {
                return true;
            }
            cur = self.nodes.get(p).and_then(|n| n.parent);
        }
        false
    }

    /// Extracts inline `<script>` blocks in document order for `browser-js` execution.
    pub fn extract_script_blocks(&self) -> Vec<String> {
        let mut scripts = Vec::new();
        for key in self.preorder_elements() {
            if self.tag_name(key) == Some("script") && self.attr(key, "src").is_none() {
                let txt = self.text_content(key);
                if !txt.trim().is_empty() {
                    scripts.push(txt);
                }
            }
        }
        scripts
    }

    pub fn arena_bytes_estimate(&self) -> usize {
        self.nodes.capacity() * std::mem::size_of::<DomNode>() + self.nodes.len() * 64
    }

    pub fn interner_bytes_estimate(&self) -> usize {
        self.interner.len() * 24 + self.interner.current_memory_usage()
    }
}

struct ArenaSink {
    arena: RefCell<DomArena>,
}

struct OwnedElemName {
    ns: Namespace,
    local: LocalName,
}

impl std::fmt::Debug for OwnedElemName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}:{}", self.ns, self.local)
    }
}

impl html5ever::tree_builder::ElemName for OwnedElemName {
    fn ns(&self) -> &Namespace {
        &self.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.local
    }
}

impl TreeSink for ArenaSink {
    type Handle = NodeKey;
    type Output = DomArena;
    type ElemName<'a>
        = OwnedElemName
    where
        Self: 'a;

    fn finish(self) -> Self::Output {
        self.arena.into_inner()
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        self.arena.borrow().root
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        let arena = self.arena.borrow();
        if let Some(node) = arena.nodes.get(*target) {
            if let NodeKind::Element(el) = &node.kind {
                return OwnedElemName {
                    ns: el.qual_name.ns.clone(),
                    local: el.qual_name.local.clone(),
                };
            }
        }
        OwnedElemName {
            ns: Namespace::from(""),
            local: LocalName::from(""),
        }
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Self::Handle {
        let mut arena = self.arena.borrow_mut();
        let tag_str: &str = &name.local;
        let tag_interned = arena.interner.get_or_intern(tag_str);
        let mut id_attr = None;
        let mut classes = Vec::new();
        let mut interned_attrs = Vec::with_capacity(attrs.len());

        for attr in attrs {
            let attr_name: &str = &attr.name.local;
            let val = attr.value.to_string();
            if attr_name.eq_ignore_ascii_case("id") {
                id_attr = Some(val.clone());
            } else if attr_name.eq_ignore_ascii_case("class") {
                for cls in val.split_whitespace() {
                    classes.push(arena.interner.get_or_intern(cls));
                }
            }
            let spur = arena.interner.get_or_intern(attr_name);
            interned_attrs.push(InternedAttr {
                name: spur,
                value: val,
            });
        }

        let template_contents = if flags.template {
            Some(arena.nodes.insert(DomNode {
                parent: None,
                children: Vec::new(),
                kind: NodeKind::Document,
            }))
        } else {
            None
        };

        arena.nodes.insert(DomNode {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Element(ElementData {
                qual_name: name,
                tag_interned,
                attrs: interned_attrs,
                id_attr,
                classes,
                template_contents,
            }),
        })
    }

    fn create_comment(&self, text: StrTendril) -> Self::Handle {
        self.arena.borrow_mut().nodes.insert(DomNode {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Comment(text.to_string()),
        })
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Self::Handle {
        self.arena.borrow_mut().nodes.insert(DomNode {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Comment(format!("<?{target} {data}?>")),
        })
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        let mut arena = self.arena.borrow_mut();
        match child {
            NodeOrText::AppendNode(child_key) => {
                arena.append_child_node(*parent, child_key);
            }
            NodeOrText::AppendText(text) => {
                if let Some(&last_child) = arena.nodes.get(*parent).and_then(|p| p.children.last())
                {
                    if let Some(NodeKind::Text(existing)) =
                        arena.nodes.get_mut(last_child).map(|n| &mut n.kind)
                    {
                        existing.push_str(&text);
                        return;
                    }
                }
                let txt_key = arena.nodes.insert(DomNode {
                    parent: Some(*parent),
                    children: Vec::new(),
                    kind: NodeKind::Text(text.to_string()),
                });
                if let Some(p) = arena.nodes.get_mut(*parent) {
                    p.children.push(txt_key);
                }
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        let has_parent = self
            .arena
            .borrow()
            .nodes
            .get(*element)
            .and_then(|n| n.parent)
            .is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        let arena = self.arena.borrow();
        if let Some(NodeKind::Element(el)) = arena.nodes.get(*target).map(|n| &n.kind) {
            if let Some(tc) = el.template_contents {
                return tc;
            }
        }
        arena.root
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.arena.borrow_mut().quirks_mode = mode;
    }

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        let mut arena = self.arena.borrow_mut();
        let Some(parent) = arena.nodes.get(*sibling).and_then(|n| n.parent) else {
            return;
        };
        let pos = arena
            .nodes
            .get(parent)
            .and_then(|p| p.children.iter().position(|c| c == sibling));
        let Some(idx) = pos else {
            return;
        };
        match new_node {
            NodeOrText::AppendNode(child_key) => {
                if let Some(old_parent) = arena.nodes.get(child_key).and_then(|n| n.parent) {
                    if let Some(op) = arena.nodes.get_mut(old_parent) {
                        op.children.retain(|&c| c != child_key);
                    }
                }
                if let Some(c) = arena.nodes.get_mut(child_key) {
                    c.parent = Some(parent);
                }
                if let Some(p) = arena.nodes.get_mut(parent) {
                    let insert_idx = idx.min(p.children.len());
                    p.children.insert(insert_idx, child_key);
                }
            }
            NodeOrText::AppendText(text) => {
                if idx > 0 {
                    if let Some(&prev) = arena.nodes.get(parent).and_then(|p| p.children.get(idx - 1)) {
                        if let Some(NodeKind::Text(existing)) =
                            arena.nodes.get_mut(prev).map(|n| &mut n.kind)
                        {
                            existing.push_str(&text);
                            return;
                        }
                    }
                }
                let txt_key = arena.nodes.insert(DomNode {
                    parent: Some(parent),
                    children: Vec::new(),
                    kind: NodeKind::Text(text.to_string()),
                });
                if let Some(p) = arena.nodes.get_mut(parent) {
                    p.children.insert(idx.min(p.children.len()), txt_key);
                }
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        let mut arena = self.arena.borrow_mut();
        for attr in attrs {
            let name: &str = &attr.name.local;
            let spur = arena.interner.get_or_intern(name);
            let exists = arena
                .nodes
                .get(*target)
                .and_then(|n| match &n.kind {
                    NodeKind::Element(el) => Some(el.attrs.iter().any(|a| a.name == spur)),
                    _ => None,
                })
                .unwrap_or(true);
            if !exists {
                let val = attr.value.to_string();
                if let Some(NodeKind::Element(el)) =
                    arena.nodes.get_mut(*target).map(|n| &mut n.kind)
                {
                    el.attrs.push(InternedAttr {
                        name: spur,
                        value: val,
                    });
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        let mut arena = self.arena.borrow_mut();
        if let Some(parent) = arena.nodes.get(*target).and_then(|n| n.parent) {
            if let Some(p) = arena.nodes.get_mut(parent) {
                p.children.retain(|c| c != target);
            }
        }
        if let Some(t) = arena.nodes.get_mut(*target) {
            t.parent = None;
        }
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        let mut arena = self.arena.borrow_mut();
        let children = arena
            .nodes
            .get_mut(*node)
            .map(|n| std::mem::take(&mut n.children))
            .unwrap_or_default();
        for c in &children {
            if let Some(child_node) = arena.nodes.get_mut(*c) {
                child_node.parent = Some(*new_parent);
            }
        }
        if let Some(np) = arena.nodes.get_mut(*new_parent) {
            np.children.extend(children);
        }
    }
}

#[allow(dead_code)]
fn _check_expanded(_e: ExpandedName<'_>) {}
