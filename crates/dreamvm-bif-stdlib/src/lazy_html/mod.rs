//! Safe-Rust backing implementation for `Elixir.LazyHTML.NIF` (`lazy_html` 0.1.14).

#![forbid(unsafe_code)]

#[doc(hidden)]
pub mod core_bifs;
mod parser;
mod selector;

#[cfg(test)]
mod tests;

use std::sync::Arc;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;

/// Index of a node inside [`LazyHtmlDoc::nodes`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct NodeId(pub(crate) u32);

impl NodeId {
    #[inline]
    pub(crate) const fn idx(self) -> usize {
        self.0 as usize
    }
}

/// Element namespace tracked for tag/attribute normalization and raw-text rules.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Namespace {
    Html,
    Svg,
    MathMl,
}

/// Qualified attribute pair on an element node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attr {
    pub(crate) name: String,
    pub(crate) value: String,
}

/// Discriminant and payload of an arena DOM node.
#[derive(Clone, Debug)]
pub(crate) enum NodeKind {
    Document,
    DocumentFragment,
    Doctype,
    Element {
        tag: String,
        ns: Namespace,
        attrs: Vec<Attr>,
        template_content: Option<NodeId>,
    },
    Text(String),
    Comment(String),
}

/// One node in [`LazyHtmlDoc`].
#[derive(Clone, Debug)]
pub(crate) struct DomNode {
    pub(crate) kind: NodeKind,
    pub(crate) parent: Option<NodeId>,
    pub(crate) children: Vec<NodeId>,
}

/// Immutable arena document shared across derived `LazyHTML` selections.
#[derive(Debug)]
pub(crate) struct LazyHtmlDoc {
    pub(crate) nodes: Vec<DomNode>,
    pub(crate) is_fragment: bool,
}

/// BEAM resource payload stored inside `%LazyHTML{resource: ref}`.
#[derive(Debug)]
pub struct LazyHtmlResource {
    pub(crate) doc: Arc<LazyHtmlDoc>,
    pub(crate) roots: Vec<NodeId>,
    pub(crate) from_selector: bool,
}

impl LazyHtmlDoc {
    pub(crate) fn new(is_fragment: bool) -> (Self, NodeId) {
        let root_kind = if is_fragment {
            NodeKind::DocumentFragment
        } else {
            NodeKind::Document
        };
        let doc = Self {
            nodes: vec![DomNode {
                kind: root_kind,
                parent: None,
                children: Vec::new(),
            }],
            is_fragment,
        };
        (doc, NodeId(0))
    }

    #[inline]
    pub(crate) fn node(&self, id: NodeId) -> &DomNode {
        &self.nodes[id.idx()]
    }

    pub(crate) fn alloc_node(&mut self, kind: NodeKind) -> NodeId {
        let id = NodeId(u32::try_from(self.nodes.len()).expect("DOM node count exceeds u32"));
        self.nodes.push(DomNode {
            kind,
            parent: None,
            children: Vec::new(),
        });
        id
    }

    pub(crate) fn append_child(&mut self, parent: NodeId, child: NodeId) {
        self.nodes[child.idx()].parent = Some(parent);
        self.nodes[parent.idx()].children.push(child);
    }

    pub(crate) fn append_text(&mut self, parent: NodeId, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(&last_id) = self.nodes[parent.idx()].children.last()
            && let NodeKind::Text(existing) = &mut self.nodes[last_id.idx()].kind
        {
            existing.push_str(text);
            return;
        }
        let id = self.alloc_node(NodeKind::Text(text.to_owned()));
        self.append_child(parent, id);
    }

    /// Children visited during serialization, tree conversion, and `text/2`:
    /// HTML `<template>` elements yield their `template_content` children.
    pub(crate) fn template_aware_children(&self, id: NodeId) -> &[NodeId] {
        let n = self.node(id);
        if let NodeKind::Element {
            ns: Namespace::Html,
            template_content: Some(frag),
            ..
        } = &n.kind
        {
            &self.node(*frag).children
        } else {
            &n.children
        }
    }

    /// Returns an element's attribute value, matching ASCII case-insensitively on HTML elements.
    pub(crate) fn get_attr<'a>(&'a self, id: NodeId, query_name: &str) -> Option<&'a str> {
        let NodeKind::Element { ns, attrs, .. } = &self.node(id).kind else {
            return None;
        };
        if *ns == Namespace::Html {
            attrs
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(query_name))
                .map(|a| a.value.as_str())
        } else {
            attrs
                .iter()
                .find(|a| a.name == query_name)
                .map(|a| a.value.as_str())
        }
    }

    /// 1-based position of `id` among element siblings of its parent.
    pub(crate) fn nth_element_index(&self, id: NodeId) -> usize {
        let Some(parent_id) = self.node(id).parent else {
            return 1;
        };
        let mut pos = 1usize;
        for &sib in &self.node(parent_id).children {
            if sib == id {
                break;
            }
            if matches!(self.node(sib).kind, NodeKind::Element { .. }) {
                pos += 1;
            }
        }
        pos
    }

    /// Whether `id` is an element ancestor visible to `parent_node/1` and `css_path/1`.
    pub(crate) fn is_visible_element(&self, id: NodeId) -> bool {
        match &self.node(id).kind {
            NodeKind::Element { tag, ns, .. } => {
                !(self.is_fragment
                    && self.node(id).parent == Some(NodeId(0))
                    && *ns == Namespace::Html
                    && tag == "html")
            }
            _ => false,
        }
    }

    /// Serializes `roots` to an HTML binary string.
    pub(crate) fn serialize_html(&self, roots: &[NodeId], skip_ws: bool) -> String {
        let mut out = String::new();
        for &root in roots {
            self.append_node_html(root, skip_ws, &mut out);
        }
        out
    }

    fn append_node_html(&self, start: NodeId, skip_ws: bool, out: &mut String) {
        enum Frame<'a> {
            Visit(NodeId),
            Close(&'a str),
        }
        let mut stack = vec![Frame::Visit(start)];
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Close(tag) => {
                    out.push_str("</");
                    out.push_str(tag);
                    out.push('>');
                }
                Frame::Visit(id) => match &self.node(id).kind {
                    NodeKind::Text(text) => {
                        if skip_ws && is_ascii_ws_only(text) {
                            continue;
                        }
                        if self.parent_is_raw_text_html(id) {
                            out.push_str(text);
                        } else {
                            push_html_escaped(out, text);
                        }
                    }
                    NodeKind::Comment(comment) => {
                        out.push_str("<!--");
                        out.push_str(comment);
                        out.push_str("-->");
                    }
                    NodeKind::Element { tag, ns, attrs, .. } => {
                        out.push('<');
                        out.push_str(tag);
                        for attr in attrs {
                            out.push(' ');
                            out.push_str(&attr.name);
                            out.push_str("=\"");
                            push_html_escaped(out, &attr.value);
                            out.push('"');
                        }
                        if *ns == Namespace::Html && is_void_html_tag(tag) {
                            out.push_str("/>");
                        } else {
                            out.push('>');
                            stack.push(Frame::Close(tag.as_str()));
                            let children = self.template_aware_children(id);
                            for &child in children.iter().rev() {
                                stack.push(Frame::Visit(child));
                            }
                        }
                    }
                    NodeKind::Document | NodeKind::DocumentFragment | NodeKind::Doctype => {}
                },
            }
        }
    }

    fn parent_is_raw_text_html(&self, id: NodeId) -> bool {
        let Some(parent) = self.node(id).parent else {
            return false;
        };
        matches!(
            &self.node(parent).kind,
            NodeKind::Element {
                tag,
                ns: Namespace::Html,
                ..
            } if is_raw_text_html_tag(tag)
        )
    }

    /// Concatenates text descendants of `roots` with an optional separator between non-empty text chunks.
    pub(crate) fn collect_text(&self, roots: &[NodeId], separator: Option<&str>) -> String {
        let mut out = String::new();
        let mut stack = Vec::new();
        for &root in roots {
            stack.push(root);
            while let Some(id) = stack.pop() {
                match &self.node(id).kind {
                    NodeKind::Text(text) if !text.is_empty() => {
                        if let Some(sep) = separator
                            && !out.is_empty()
                        {
                            out.push_str(sep);
                        }
                        out.push_str(text);
                    }
                    NodeKind::Element { .. } => {
                        for &child in self.template_aware_children(id).iter().rev() {
                            stack.push(child);
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// Builds the `css_path/1` selector string for each element root.
    pub(crate) fn build_css_paths(&self, roots: &[NodeId]) -> Vec<String> {
        let mut paths = Vec::with_capacity(roots.len());
        for &root in roots {
            if !matches!(self.node(root).kind, NodeKind::Element { .. }) {
                continue;
            }
            let mut segments = Vec::new();
            let mut cur = Some(root);
            while let Some(id) = cur {
                if !self.is_visible_element(id) {
                    break;
                }
                let NodeKind::Element { tag, .. } = &self.node(id).kind else {
                    break;
                };
                let pos = self.nth_element_index(id);
                let mut seg = String::with_capacity(tag.len() + 14);
                push_css_escaped_ident(&mut seg, tag);
                seg.push_str(":nth-child(");
                seg.push_str(&pos.to_string());
                seg.push(')');
                segments.push(seg);
                cur = self.node(id).parent;
            }
            segments.reverse();
            paths.push(segments.join(" > "));
        }
        paths
    }
}

#[inline]
pub(crate) fn is_ascii_ws_only(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
}

#[inline]
pub(crate) fn is_void_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "basefont"
            | "bgsound"
            | "br"
            | "col"
            | "embed"
            | "frame"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

#[inline]
pub(crate) fn is_raw_text_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext"
    )
}

fn push_html_escaped(out: &mut String, input: &str) {
    let bytes = input.as_bytes();
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let replacement = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            _ => continue,
        };
        if start < i {
            out.push_str(&input[start..i]);
        }
        out.push_str(replacement);
        start = i + 1;
    }
    if start < bytes.len() {
        out.push_str(&input[start..]);
    }
}

fn push_css_escaped_ident(out: &mut String, ident: &str) {
    if ident == "-" {
        out.push_str("\\-");
        return;
    }
    let starts_with_hyphen = ident.as_bytes().first() == Some(&b'-');
    for (idx, ch) in ident.chars().enumerate() {
        let cp = ch as u32;
        let leading_digit = idx == 0 && ch.is_ascii_digit();
        let digit_after_hyphen = idx == 1 && starts_with_hyphen && ch.is_ascii_digit();
        let control_or_non_ascii = cp <= 0x1F || cp == 0x7F || cp >= 0x80;
        if leading_digit || digit_after_hyphen || control_or_non_ascii {
            use std::fmt::Write as _;
            let _ = write!(out, "\\{cp:x} ");
        } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
}
