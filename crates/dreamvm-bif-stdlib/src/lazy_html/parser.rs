//! Pure-safe-Rust HTML5 document and fragment parser backed by `html5ever`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::time::{Duration, Instant};

use html5ever::interface::{
    Attribute, ElemName, ElementFlags, NodeOrText, QualName, QuirksMode, TreeSink,
};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::TreeBuilderOpts;
use html5ever::{LocalName, Namespace as Html5Ns, ParseOpts, local_name, ns};

use super::{Attr, LazyHtmlDoc, Namespace, NodeId, NodeKind};

const CHUNK_BYTES: usize = 4096;
const ERROR_HANDLE_BIT: u32 = 0x8000_0000;

#[inline]
const fn is_error_handle(id: NodeId) -> bool {
    (id.0 & ERROR_HANDLE_BIT) != 0
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct ParseLimits {
    pub(crate) max_depth: Option<usize>,
    pub(crate) max_memory: Option<usize>,
    pub(crate) max_attributes: Option<usize>,
    pub(crate) max_nodes: Option<usize>,
    pub(crate) timeout_ms: Option<u64>,
}

pub(crate) struct LimitTracker {
    limits: ParseLimits,
    started_at: Option<Instant>,
    memory_used: usize,
    node_count: usize,
    steps: usize,
}

impl LimitTracker {
    pub(crate) fn new(limits: ParseLimits) -> Self {
        Self {
            started_at: limits.timeout_ms.map(|_| Instant::now()),
            limits,
            memory_used: 0,
            node_count: 0,
            steps: 0,
        }
    }

    #[inline]
    pub(crate) const fn memory_used(&self) -> usize {
        self.memory_used
    }

    pub(crate) fn tick(&mut self) -> Result<(), String> {
        self.steps = self.steps.wrapping_add(1);
        if (self.steps == 1 || (self.steps & 0x3F) == 0)
            && let (Some(limit_ms), Some(start)) = (self.limits.timeout_ms, self.started_at)
            && start.elapsed() > Duration::from_millis(limit_ms)
        {
            return Err(format!(
                "failed to parse html, parsing took longer than :timeout ({limit_ms})"
            ));
        }
        Ok(())
    }

    pub(crate) fn add_node(&mut self) -> Result<(), String> {
        self.node_count = self.node_count.saturating_add(1);
        if let Some(max_n) = self.limits.max_nodes
            && self.node_count > max_n
        {
            return Err(format!(
                "failed to parse html, the document has more nodes than :max_nodes ({max_n})"
            ));
        }
        Ok(())
    }

    pub(crate) fn add_memory(&mut self, bytes: usize) -> Result<(), String> {
        self.memory_used = self.memory_used.saturating_add(bytes);
        if let Some(max_mem) = self.limits.max_memory
            && self.memory_used > max_mem
        {
            return Err(format!(
                "failed to parse html, the document takes more memory than :max_memory ({max_mem})"
            ));
        }
        Ok(())
    }

    pub(crate) fn check_depth(&self, depth: usize) -> Result<(), String> {
        if let Some(max_d) = self.limits.max_depth
            && depth > max_d
        {
            return Err(format!(
                "failed to parse html, elements nest deeper than :max_depth ({max_d})"
            ));
        }
        Ok(())
    }

    pub(crate) fn check_tag_attrs(&self, count: usize) -> Result<(), String> {
        if let Some(max_a) = self.limits.max_attributes
            && count > max_a
        {
            return Err(format!(
                "failed to parse html, a tag has more attributes than :max_attributes ({max_a})"
            ));
        }
        Ok(())
    }

    pub(crate) fn check_merged_attrs(&self, count: usize) -> Result<(), String> {
        if let Some(max_a) = self.limits.max_attributes
            && count > max_a
        {
            return Err(format!(
                "failed to parse html, repeated <html> or <body> tags give an element more attributes than :max_attributes ({max_a})"
            ));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct SinkElemName(QualName);

impl ElemName for SinkElemName {
    #[inline]
    fn ns(&self) -> &Html5Ns {
        &self.0.ns
    }

    #[inline]
    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

struct SinkState {
    doc: LazyHtmlDoc,
    is_fragment: bool,
    /// `html5ever::parse_fragment` allocates two synthetic wrapper elements before reading user
    /// input (the context element and the synthetic `<html>` root); skip charging those against
    /// user-configured `:max_nodes` / `:max_memory`.
    fragment_bootstrap_elems: u8,
    tracker: LimitTracker,
    error: Option<String>,
    elem_names: Vec<Option<QualName>>,
    depths: Vec<usize>,
    mathml_integration_points: HashSet<NodeId>,
    fragment_synthetic_html: Option<NodeId>,
    /// Lightweight names/templates for elements created after `error` tripped while draining the
    /// remainder of the active 4 KiB chunk so `html5ever`'s open-element stack invariants hold.
    discarded_names: Vec<Option<QualName>>,
    discarded_templates: Vec<Option<NodeId>>,
}

impl SinkState {
    fn new(is_fragment: bool, limits: ParseLimits) -> Self {
        let (doc, _) = LazyHtmlDoc::new(is_fragment);
        let mut tracker = LimitTracker::new(limits);
        let error = tracker.add_memory(128).err();
        Self {
            doc,
            is_fragment,
            fragment_bootstrap_elems: if is_fragment { 2 } else { 0 },
            tracker,
            error,
            elem_names: vec![None],
            depths: vec![0],
            mathml_integration_points: HashSet::new(),
            fragment_synthetic_html: None,
            discarded_names: Vec::new(),
            discarded_templates: Vec::new(),
        }
    }

    fn record_err(&mut self, msg: String) {
        if self.error.is_none() {
            self.error = Some(msg);
        }
    }

    fn alloc_discarded(&mut self, name: Option<QualName>, is_template: bool) -> NodeId {
        let tpl_id = if is_template {
            let idx = self.discarded_names.len() as u32;
            self.discarded_names.push(None);
            self.discarded_templates.push(None);
            Some(NodeId(ERROR_HANDLE_BIT | idx))
        } else {
            None
        };
        let idx = self.discarded_names.len() as u32;
        self.discarded_names.push(name);
        self.discarded_templates.push(tpl_id);
        NodeId(ERROR_HANDLE_BIT | idx)
    }

    fn alloc_real_node(
        &mut self,
        kind: NodeKind,
        name: Option<QualName>,
        charge_node: bool,
    ) -> Result<NodeId, String> {
        if charge_node {
            self.tracker.add_node()?;
        }
        self.elem_names
            .try_reserve(1)
            .map_err(|_| "failed to parse html, out of memory".to_owned())?;
        self.depths
            .try_reserve(1)
            .map_err(|_| "failed to parse html, out of memory".to_owned())?;
        let id = self
            .doc
            .try_alloc_node(kind)
            .map_err(|()| "failed to parse html, out of memory".to_owned())?;
        self.elem_names.push(name);
        self.depths.push(0);
        Ok(id)
    }

    fn detach_from_parent(&mut self, child: NodeId) {
        if let Some(old_parent) = self.doc.nodes[child.idx()].parent.take() {
            let siblings = &mut self.doc.nodes[old_parent.idx()].children;
            if let Some(pos) = siblings.iter().rposition(|&c| c == child) {
                siblings.remove(pos);
            }
        }
    }

    fn update_subtree_depths(&mut self, parent: NodeId, root_child: NodeId) {
        let parent_depth = self.depths[parent.idx()];
        let mut stack = vec![(root_child, parent, parent_depth)];
        while let Some((node, cur_parent, cur_parent_depth)) = stack.pop() {
            let is_synthetic_frag_html = self.is_fragment
                && cur_parent == NodeId(0)
                && self.fragment_synthetic_html == Some(node);
            let node_depth = match &self.doc.nodes[node.idx()].kind {
                NodeKind::Element { .. } if !is_synthetic_frag_html => {
                    let d = cur_parent_depth.saturating_add(1);
                    if let Err(err) = self.tracker.check_depth(d) {
                        self.record_err(err);
                        return;
                    }
                    d
                }
                _ => cur_parent_depth,
            };
            self.depths[node.idx()] = node_depth;

            if let NodeKind::Element {
                template_content: Some(frag),
                ..
            } = self.doc.nodes[node.idx()].kind
            {
                self.depths[frag.idx()] = node_depth;
                for &child in &self.doc.nodes[frag.idx()].children {
                    stack.push((child, frag, node_depth));
                }
            }
            for &child in &self.doc.nodes[node.idx()].children {
                stack.push((child, node, node_depth));
            }
        }
    }
}

struct LazyHtmlSink {
    state: RefCell<SinkState>,
}

impl LazyHtmlSink {
    fn new(is_fragment: bool, limits: ParseLimits) -> Self {
        Self {
            state: RefCell::new(SinkState::new(is_fragment, limits)),
        }
    }

    fn take_error(&self) -> Option<String> {
        self.state.borrow_mut().error.take()
    }
}

fn map_namespace(ns: &Html5Ns) -> Namespace {
    if *ns == ns!(svg) {
        Namespace::Svg
    } else if *ns == ns!(mathml) {
        Namespace::MathMl
    } else {
        Namespace::Html
    }
}

fn format_attr_name(name: &QualName) -> String {
    if let Some(prefix) = &name.prefix {
        let mut s = String::with_capacity(prefix.len() + 1 + name.local.len());
        s.push_str(prefix);
        s.push(':');
        s.push_str(&name.local);
        s
    } else {
        name.local.to_string()
    }
}

impl TreeSink for LazyHtmlSink {
    type Handle = NodeId;
    type Output = Result<(LazyHtmlDoc, Vec<NodeId>), String>;
    type ElemName<'a> = SinkElemName;

    fn finish(self) -> Self::Output {
        let mut state = self.state.into_inner();
        if let Some(err) = state.error {
            return Err(err);
        }
        state.doc.finalize_element_links();
        let roots = if state.is_fragment {
            if let Some(html_root) = state.fragment_synthetic_html {
                state.doc.node(html_root).children.clone()
            } else {
                state.doc.node(NodeId(0)).children.clone()
            }
        } else {
            state.doc.node(NodeId(0)).children.clone()
        };
        Ok((state.doc, roots))
    }

    fn parse_error(&self, _msg: std::borrow::Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        NodeId(0)
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        let state = self.state.borrow();
        let qn = if is_error_handle(*target) {
            let idx = (target.0 & !ERROR_HANDLE_BIT) as usize;
            state.discarded_names[idx]
                .clone()
                .expect("elem_name called on non-element error handle")
        } else {
            state.elem_names[target.idx()]
                .clone()
                .expect("elem_name called on non-element node")
        };
        SinkElemName(qn)
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Self::Handle {
        let mut state = self.state.borrow_mut();
        if state.error.is_some() {
            return state.alloc_discarded(Some(name), flags.template);
        }
        if let Err(err) = state.tracker.tick() {
            state.record_err(err);
            return state.alloc_discarded(Some(name), flags.template);
        }
        if let Err(err) = state.tracker.check_tag_attrs(attrs.len()) {
            state.record_err(err);
            return state.alloc_discarded(Some(name), flags.template);
        }

        let elem_ns = map_namespace(&name.ns);
        let tag = name.local.to_string();
        let mut out_attrs = Vec::new();
        if out_attrs.try_reserve_exact(attrs.len()).is_err() {
            state.record_err("failed to parse html, out of memory".to_owned());
            return state.alloc_discarded(Some(name), flags.template);
        }
        let mut attr_bytes = 0usize;
        for a in attrs {
            let attr_name = format_attr_name(&a.name);
            let attr_val = a.value.to_string();
            attr_bytes = attr_bytes
                .saturating_add(attr_name.len())
                .saturating_add(attr_val.len())
                .saturating_add(24);
            out_attrs.push(Attr {
                name: attr_name,
                value: attr_val,
            });
        }
        let is_bootstrap = if state.fragment_bootstrap_elems > 0 {
            state.fragment_bootstrap_elems -= 1;
            true
        } else {
            false
        };
        if !is_bootstrap
            && let Err(err) = state
                .tracker
                .add_memory(64usize.saturating_add(tag.len()).saturating_add(attr_bytes))
        {
            state.record_err(err);
            return state.alloc_discarded(Some(name), flags.template);
        }

        let template_content = if flags.template {
            match state.alloc_real_node(NodeKind::DocumentFragment, None, false) {
                Ok(frag_id) => Some(frag_id),
                Err(err) => {
                    state.record_err(err);
                    return state.alloc_discarded(Some(name), flags.template);
                }
            }
        } else {
            None
        };

        let elem_id = match state.alloc_real_node(
            NodeKind::Element {
                tag,
                ns: elem_ns,
                attrs: out_attrs,
                template_content,
            },
            Some(name.clone()),
            !is_bootstrap,
        ) {
            Ok(id) => id,
            Err(err) => {
                state.record_err(err);
                return state.alloc_discarded(Some(name), flags.template);
            }
        };
        if flags.mathml_annotation_xml_integration_point {
            state.mathml_integration_points.insert(elem_id);
        }
        elem_id
    }

    fn create_comment(&self, text: StrTendril) -> Self::Handle {
        let mut state = self.state.borrow_mut();
        if state.error.is_some() {
            return state.alloc_discarded(None, false);
        }
        if let Err(err) = state.tracker.tick() {
            state.record_err(err);
            return state.alloc_discarded(None, false);
        }
        if let Err(err) = state.tracker.add_memory(48usize.saturating_add(text.len())) {
            state.record_err(err);
            return state.alloc_discarded(None, false);
        }
        match state.alloc_real_node(NodeKind::Comment(text.to_string()), None, true) {
            Ok(id) => id,
            Err(err) => {
                state.record_err(err);
                state.alloc_discarded(None, false)
            }
        }
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Self::Handle {
        let mut state = self.state.borrow_mut();
        if state.error.is_some() {
            return state.alloc_discarded(None, false);
        }
        let body = format!("?{target} {data}?");
        if let Err(err) = state.tracker.add_memory(48usize.saturating_add(body.len())) {
            state.record_err(err);
            return state.alloc_discarded(None, false);
        }
        match state.alloc_real_node(NodeKind::Comment(body), None, true) {
            Ok(id) => id,
            Err(err) => {
                state.record_err(err);
                state.alloc_discarded(None, false)
            }
        }
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        let mut state = self.state.borrow_mut();
        if state.error.is_some() || is_error_handle(*parent) {
            return;
        }
        if let Err(err) = state.tracker.tick() {
            state.record_err(err);
            return;
        }
        match child {
            NodeOrText::AppendNode(node) => {
                if is_error_handle(node) {
                    return;
                }
                state.detach_from_parent(node);
                if state.is_fragment
                    && *parent == NodeId(0)
                    && state.fragment_synthetic_html.is_none()
                    && matches!(
                        &state.doc.nodes[node.idx()].kind,
                        NodeKind::Element {
                            tag,
                            ns: Namespace::Html,
                            ..
                        } if tag == "html"
                    )
                {
                    state.fragment_synthetic_html = Some(node);
                }
                if state.doc.try_append_child(*parent, node).is_err() {
                    state.record_err("failed to parse html, out of memory".to_owned());
                    return;
                }
                state.update_subtree_depths(*parent, node);
            }
            NodeOrText::AppendText(text) => {
                if text.is_empty() {
                    return;
                }
                if let Err(err) = state.tracker.add_memory(text.len()) {
                    state.record_err(err);
                    return;
                }
                if let Some(&last_id) = state.doc.nodes[parent.idx()].children.last()
                    && let NodeKind::Text(existing) = &mut state.doc.nodes[last_id.idx()].kind
                {
                    if existing.try_reserve(text.len()).is_err() {
                        state.record_err("failed to parse html, out of memory".to_owned());
                        return;
                    }
                    existing.push_str(&text);
                    return;
                }
                let node = match state.alloc_real_node(NodeKind::Text(text.to_string()), None, true)
                {
                    Ok(id) => id,
                    Err(err) => {
                        state.record_err(err);
                        return;
                    }
                };
                if state.doc.try_append_child(*parent, node).is_err() {
                    state.record_err("failed to parse html, out of memory".to_owned());
                    return;
                }
                state.depths[node.idx()] = state.depths[parent.idx()];
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        let has_parent = {
            let state = self.state.borrow();
            if state.error.is_some() || is_error_handle(*element) {
                return;
            }
            state.doc.node(*element).parent.is_some()
        };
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
        let mut state = self.state.borrow_mut();
        if state.error.is_some() {
            return;
        }
        if let Err(err) = state.tracker.add_memory(32) {
            state.record_err(err);
            return;
        }
        let id = match state.alloc_real_node(NodeKind::Doctype, None, true) {
            Ok(id) => id,
            Err(err) => {
                state.record_err(err);
                return;
            }
        };
        if state.doc.try_append_child(NodeId(0), id).is_err() {
            state.record_err("failed to parse html, out of memory".to_owned());
        }
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        let state = self.state.borrow();
        if is_error_handle(*target) {
            let idx = (target.0 & !ERROR_HANDLE_BIT) as usize;
            return state.discarded_templates[idx]
                .expect("get_template_contents called on non-template error handle");
        }
        if let NodeKind::Element {
            template_content: Some(frag),
            ..
        } = state.doc.node(*target).kind
        {
            frag
        } else {
            panic!("get_template_contents called on non-template element");
        }
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        let mut state = self.state.borrow_mut();
        if state.error.is_some() || is_error_handle(*sibling) {
            return;
        }
        if let Err(err) = state.tracker.tick() {
            state.record_err(err);
            return;
        }
        let Some(parent) = state.doc.node(*sibling).parent else {
            return;
        };
        match new_node {
            NodeOrText::AppendNode(node) => {
                if is_error_handle(node) {
                    return;
                }
                state.detach_from_parent(node);
                let Some(pos) = state.doc.nodes[parent.idx()]
                    .children
                    .iter()
                    .position(|&c| c == *sibling)
                else {
                    return;
                };
                if state.doc.nodes[parent.idx()]
                    .children
                    .try_reserve(1)
                    .is_err()
                {
                    state.record_err("failed to parse html, out of memory".to_owned());
                    return;
                }
                state.doc.nodes[node.idx()].parent = Some(parent);
                state.doc.nodes[parent.idx()].children.insert(pos, node);
                state.update_subtree_depths(parent, node);
            }
            NodeOrText::AppendText(text) => {
                if text.is_empty() {
                    return;
                }
                if let Err(err) = state.tracker.add_memory(text.len()) {
                    state.record_err(err);
                    return;
                }
                let Some(pos) = state.doc.nodes[parent.idx()]
                    .children
                    .iter()
                    .position(|&c| c == *sibling)
                else {
                    return;
                };
                if pos > 0 {
                    let prev_id = state.doc.nodes[parent.idx()].children[pos - 1];
                    if let NodeKind::Text(existing) = &mut state.doc.nodes[prev_id.idx()].kind {
                        if existing.try_reserve(text.len()).is_err() {
                            state.record_err("failed to parse html, out of memory".to_owned());
                            return;
                        }
                        existing.push_str(&text);
                        return;
                    }
                }
                let node = match state.alloc_real_node(NodeKind::Text(text.to_string()), None, true)
                {
                    Ok(id) => id,
                    Err(err) => {
                        state.record_err(err);
                        return;
                    }
                };
                if state.doc.nodes[parent.idx()]
                    .children
                    .try_reserve(1)
                    .is_err()
                {
                    state.record_err("failed to parse html, out of memory".to_owned());
                    return;
                }
                state.doc.nodes[node.idx()].parent = Some(parent);
                state.doc.nodes[parent.idx()].children.insert(pos, node);
                state.depths[node.idx()] = state.depths[parent.idx()];
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        let mut state = self.state.borrow_mut();
        if state.error.is_some() || is_error_handle(*target) || attrs.is_empty() {
            return;
        }
        if let Err(err) = state.tracker.tick() {
            state.record_err(err);
            return;
        }
        let mut added_bytes = 0usize;
        let count = if let NodeKind::Element {
            ns,
            attrs: existing_attrs,
            ..
        } = &mut state.doc.nodes[target.idx()].kind
        {
            let is_html = *ns == Namespace::Html;
            for attr in attrs {
                let name = format_attr_name(&attr.name);
                let exists = if is_html {
                    existing_attrs
                        .iter()
                        .any(|e| e.name.eq_ignore_ascii_case(&name))
                } else {
                    existing_attrs.iter().any(|e| e.name == name)
                };
                if !exists {
                    let value = attr.value.to_string();
                    added_bytes = added_bytes
                        .saturating_add(name.len())
                        .saturating_add(value.len())
                        .saturating_add(24);
                    if existing_attrs.try_reserve(1).is_err() {
                        state.record_err("failed to parse html, out of memory".to_owned());
                        return;
                    }
                    existing_attrs.push(Attr { name, value });
                }
            }
            existing_attrs.len()
        } else {
            0
        };
        if added_bytes > 0
            && let Err(err) = state.tracker.add_memory(added_bytes)
        {
            state.record_err(err);
            return;
        }
        if let Err(err) = state.tracker.check_merged_attrs(count) {
            state.record_err(err);
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        let mut state = self.state.borrow_mut();
        if state.error.is_some() || is_error_handle(*target) {
            return;
        }
        state.detach_from_parent(*target);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        let mut state = self.state.borrow_mut();
        if state.error.is_some() || is_error_handle(*node) || is_error_handle(*new_parent) {
            return;
        }
        let children = std::mem::take(&mut state.doc.nodes[node.idx()].children);
        for child in children {
            if let NodeKind::Text(text) = &state.doc.nodes[child.idx()].kind
                && let Some(&last_id) = state.doc.nodes[new_parent.idx()].children.last()
                && matches!(state.doc.nodes[last_id.idx()].kind, NodeKind::Text(_))
            {
                let moved = text.clone();
                if let NodeKind::Text(existing) = &mut state.doc.nodes[last_id.idx()].kind {
                    if existing.try_reserve(moved.len()).is_err() {
                        state.record_err("failed to parse html, out of memory".to_owned());
                        return;
                    }
                    existing.push_str(&moved);
                }
                state.doc.nodes[child.idx()].parent = None;
                continue;
            }
            if state.doc.try_append_child(*new_parent, child).is_err() {
                state.record_err("failed to parse html, out of memory".to_owned());
                return;
            }
            state.update_subtree_depths(*new_parent, child);
            if state.error.is_some() {
                return;
            }
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, handle: &Self::Handle) -> bool {
        let state = self.state.borrow();
        !is_error_handle(*handle) && state.mathml_integration_points.contains(handle)
    }
}

fn parse_opts() -> ParseOpts {
    ParseOpts {
        tree_builder: TreeBuilderOpts {
            scripting_enabled: false,
            ..TreeBuilderOpts::default()
        },
        ..ParseOpts::default()
    }
}

fn split_utf8_chunk(s: &str, max_bytes: usize) -> (&str, &str) {
    if s.len() <= max_bytes {
        return (s, "");
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    if idx == 0 {
        let ch = s.chars().next().expect("non-empty str");
        idx = ch.len_utf8();
    }
    s.split_at(idx)
}

fn feed_and_finish(
    mut parser: html5ever::Parser<LazyHtmlSink>,
    bytes: &[u8],
) -> Result<(LazyHtmlDoc, Vec<NodeId>), String> {
    if let Some(err) = parser.tokenizer.sink.sink.take_error() {
        return Err(err);
    }
    for chunk in bytes.utf8_chunks() {
        let mut rest = chunk.valid();
        while !rest.is_empty() {
            let (piece, tail) = split_utf8_chunk(rest, CHUNK_BYTES);
            parser.process(StrTendril::from(piece));
            if let Some(err) = parser.tokenizer.sink.sink.take_error() {
                return Err(err);
            }
            rest = tail;
        }
        if !chunk.invalid().is_empty() {
            parser.process(StrTendril::from("\u{FFFD}"));
            if let Some(err) = parser.tokenizer.sink.sink.take_error() {
                return Err(err);
            }
        }
    }
    parser.finish()
}

pub(crate) fn parse_document_bytes(
    input: &[u8],
    limits: ParseLimits,
) -> Result<(LazyHtmlDoc, Vec<NodeId>), String> {
    let sink = LazyHtmlSink::new(false, limits);
    let parser = html5ever::parse_document(sink, parse_opts());
    feed_and_finish(parser, input)
}

pub(crate) fn parse_fragment_bytes(
    input: &[u8],
    limits: ParseLimits,
) -> Result<(LazyHtmlDoc, Vec<NodeId>), String> {
    let sink = LazyHtmlSink::new(true, limits);
    let context_name = QualName::new(None, ns!(html), local_name!("body"));
    let parser = html5ever::parse_fragment(sink, parse_opts(), context_name, Vec::new(), false);
    feed_and_finish(parser, input)
}

#[cfg(test)]
pub(crate) fn parse_document(
    input: &str,
    limits: ParseLimits,
) -> Result<(LazyHtmlDoc, Vec<NodeId>), String> {
    parse_document_bytes(input.as_bytes(), limits)
}

#[cfg(test)]
pub(crate) fn parse_fragment(
    input: &str,
    limits: ParseLimits,
) -> Result<(LazyHtmlDoc, Vec<NodeId>), String> {
    parse_fragment_bytes(input.as_bytes(), limits)
}
