//! Compact safe-Rust HTML5 document and fragment parser for `LazyHTML`.

use std::time::{Duration, Instant};

use super::{
    Attr, LazyHtmlDoc, Namespace, NodeId, NodeKind, is_raw_text_html_tag, is_void_html_tag,
};

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct ParseLimits {
    pub(crate) max_depth: Option<usize>,
    pub(crate) max_memory: Option<usize>,
    pub(crate) max_attributes: Option<usize>,
    pub(crate) timeout_ms: Option<u64>,
}

struct LimitTracker {
    limits: ParseLimits,
    started_at: Option<Instant>,
    memory_used: usize,
    steps: usize,
}

impl LimitTracker {
    fn new(limits: ParseLimits) -> Self {
        Self {
            started_at: limits.timeout_ms.map(|_| Instant::now()),
            limits,
            memory_used: 0,
            steps: 0,
        }
    }

    fn tick(&mut self) -> Result<(), String> {
        self.steps = self.steps.wrapping_add(1);
        if (self.steps & 0xFF) == 0
            && let (Some(limit_ms), Some(start)) = (self.limits.timeout_ms, self.started_at)
            && start.elapsed() > Duration::from_millis(limit_ms)
        {
            return Err(format!(
                "failed to parse html, parsing took longer than :timeout ({limit_ms})"
            ));
        }
        Ok(())
    }

    fn add_memory(&mut self, bytes: usize) -> Result<(), String> {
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

    fn check_depth(&self, depth: usize) -> Result<(), String> {
        if let Some(max_d) = self.limits.max_depth
            && depth > max_d
        {
            return Err(format!(
                "failed to parse html, elements nest deeper than :max_depth ({max_d})"
            ));
        }
        Ok(())
    }

    fn check_tag_attrs(&self, count: usize) -> Result<(), String> {
        if let Some(max_a) = self.limits.max_attributes
            && count > max_a
        {
            return Err(format!(
                "failed to parse html, a tag has more attributes than :max_attributes ({max_a})"
            ));
        }
        Ok(())
    }

    fn check_merged_attrs(&self, count: usize) -> Result<(), String> {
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

#[derive(Clone, Copy)]
struct StackEntry {
    elem_id: NodeId,
    insert_id: NodeId,
}

#[derive(Clone, Copy)]
enum DocStage {
    BeforeHtml,
    BeforeHead,
    InHead,
    AfterHead,
    InBody,
    /// After `</body>`: comments attach to `<html>`.
    AfterBody,
    /// After `</html>`: comments attach to the document.
    AfterAfterBody,
}

pub(crate) fn parse_document(
    input: &str,
    limits: ParseLimits,
) -> Result<(LazyHtmlDoc, Vec<NodeId>), String> {
    let (mut doc, doc_root) = LazyHtmlDoc::new(false);
    let mut tracker = LimitTracker::new(limits);
    tracker.add_memory(128)?;

    let mut builder = TreeBuilder {
        doc: &mut doc,
        root_container: doc_root,
        is_fragment: false,
        stage: DocStage::BeforeHtml,
        html_el: None,
        head_el: None,
        body_el: None,
        open: Vec::new(),
        tracker: &mut tracker,
    };
    tokenize_into(input, &mut builder)?;
    builder.finish_document()?;
    let roots = doc.node(doc_root).children.clone();
    Ok((doc, roots))
}

pub(crate) fn parse_fragment(
    input: &str,
    limits: ParseLimits,
) -> Result<(LazyHtmlDoc, Vec<NodeId>), String> {
    let (mut doc, frag_root) = LazyHtmlDoc::new(true);
    let mut tracker = LimitTracker::new(limits);
    tracker.add_memory(128)?;

    let mut builder = TreeBuilder {
        doc: &mut doc,
        root_container: frag_root,
        is_fragment: true,
        stage: DocStage::InBody,
        html_el: None,
        head_el: None,
        body_el: None,
        open: Vec::new(),
        tracker: &mut tracker,
    };
    tokenize_into(input, &mut builder)?;
    let roots = doc.node(frag_root).children.clone();
    Ok((doc, roots))
}

struct TreeBuilder<'a> {
    doc: &'a mut LazyHtmlDoc,
    root_container: NodeId,
    is_fragment: bool,
    stage: DocStage,
    html_el: Option<NodeId>,
    head_el: Option<NodeId>,
    body_el: Option<NodeId>,
    open: Vec<StackEntry>,
    tracker: &'a mut LimitTracker,
}

impl TreeBuilder<'_> {
    fn current_insert_target(&self) -> NodeId {
        self.open
            .last()
            .map_or(self.root_container, |e| e.insert_id)
    }

    fn current_ns(&self) -> Namespace {
        for entry in self.open.iter().rev() {
            if let NodeKind::Element { tag, ns, .. } = &self.doc.node(entry.elem_id).kind {
                if *ns == Namespace::Svg
                    && matches!(tag.as_str(), "foreignObject" | "desc" | "title")
                {
                    return Namespace::Html;
                }
                return *ns;
            }
        }
        Namespace::Html
    }

    fn ensure_html(&mut self) -> Result<NodeId, String> {
        if let Some(id) = self.html_el {
            return Ok(id);
        }
        let id = self.push_element_raw(
            self.root_container,
            "html".to_owned(),
            Namespace::Html,
            Vec::new(),
        )?;
        self.html_el = Some(id);
        self.stage = DocStage::BeforeHead;
        Ok(id)
    }

    fn ensure_head(&mut self) -> Result<NodeId, String> {
        let html_id = self.ensure_html()?;
        if let Some(id) = self.head_el {
            return Ok(id);
        }
        let id = self.push_element_raw(html_id, "head".to_owned(), Namespace::Html, Vec::new())?;
        self.head_el = Some(id);
        self.stage = DocStage::InHead;
        Ok(id)
    }

    fn close_head_if_open(&mut self) {
        if let Some(head_id) = self.head_el
            && let Some(pos) = self.open.iter().position(|e| e.elem_id == head_id)
        {
            self.open.truncate(pos);
        }
        if matches!(self.stage, DocStage::InHead | DocStage::BeforeHead) {
            self.stage = DocStage::AfterHead;
        }
    }

    fn ensure_body(&mut self) -> Result<NodeId, String> {
        if let Some(id) = self.body_el {
            // Content after `</body>` or `</html>` reopens the body.
            self.stage = DocStage::InBody;
            return Ok(id);
        }
        let _ = self.ensure_head()?;
        self.close_head_if_open();
        let html_id = self.html_el.expect("html ensured");
        let id = self.push_element_raw(html_id, "body".to_owned(), Namespace::Html, Vec::new())?;
        self.body_el = Some(id);
        self.stage = DocStage::InBody;
        Ok(id)
    }

    fn finish_document(&mut self) -> Result<(), String> {
        if !self.is_fragment {
            let _ = self.ensure_body()?;
        }
        self.open.clear();
        Ok(())
    }

    fn push_element_raw(
        &mut self,
        parent: NodeId,
        tag: String,
        ns: Namespace,
        attrs: Vec<Attr>,
    ) -> Result<NodeId, String> {
        self.tracker.check_depth(self.open.len() + 1)?;
        let attr_bytes: usize = attrs
            .iter()
            .map(|a| a.name.len() + a.value.len() + 24)
            .sum();
        self.tracker.add_memory(64 + tag.len() + attr_bytes)?;
        let is_tpl = ns == Namespace::Html && tag == "template";
        let tpl_frag = is_tpl.then(|| self.doc.alloc_node(NodeKind::DocumentFragment));
        let elem_id = self.doc.alloc_node(NodeKind::Element {
            tag,
            ns,
            attrs,
            template_content: tpl_frag,
        });
        self.doc.append_child(parent, elem_id);
        let insert_id = tpl_frag.unwrap_or(elem_id);
        self.open.push(StackEntry { elem_id, insert_id });
        Ok(elem_id)
    }

    fn merge_attrs_into(&mut self, target: NodeId, extra: Vec<Attr>) -> Result<(), String> {
        let count = if let NodeKind::Element { attrs, .. } = &mut self.doc.nodes[target.idx()].kind
        {
            for attr in extra {
                if !attrs
                    .iter()
                    .any(|existing| existing.name.eq_ignore_ascii_case(&attr.name))
                {
                    attrs.push(attr);
                }
            }
            attrs.len()
        } else {
            0
        };
        self.tracker.check_merged_attrs(count)
    }

    fn on_doctype(&mut self) -> Result<(), String> {
        if !self.is_fragment && matches!(self.stage, DocStage::BeforeHtml) {
            self.tracker.add_memory(32)?;
            let id = self.doc.alloc_node(NodeKind::Doctype);
            self.doc.append_child(self.root_container, id);
        }
        Ok(())
    }

    fn on_comment(&mut self, comment: String) -> Result<(), String> {
        self.tracker.add_memory(48 + comment.len())?;
        let target = match (self.stage, self.html_el) {
            _ if self.is_fragment => self.current_insert_target(),
            (DocStage::AfterAfterBody, _) => self.root_container,
            (DocStage::AfterBody, Some(html_id)) => html_id,
            _ if self.open.is_empty() => self.root_container,
            _ => self.current_insert_target(),
        };
        let id = self.doc.alloc_node(NodeKind::Comment(comment));
        self.doc.append_child(target, id);
        Ok(())
    }

    fn on_text(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        self.tracker.add_memory(text.len())?;
        if !self.is_fragment {
            if matches!(
                self.stage,
                DocStage::BeforeHtml
                    | DocStage::BeforeHead
                    | DocStage::InHead
                    | DocStage::AfterHead
                    | DocStage::AfterBody
                    | DocStage::AfterAfterBody
            ) && text
                .bytes()
                .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C'))
            {
                if matches!(self.stage, DocStage::BeforeHtml) {
                    return Ok(());
                }
                let target = self.current_insert_target();
                if target != self.root_container {
                    self.doc.append_text(target, text);
                }
                return Ok(());
            }
            if !matches!(self.stage, DocStage::InBody) && self.open.iter().all(|e| {
                !matches!(&self.doc.node(e.elem_id).kind, NodeKind::Element { tag, .. } if tag == "template")
            }) {
                let _ = self.ensure_body()?;
            }
        }
        let target = self.current_insert_target();
        self.doc.append_text(target, text);
        Ok(())
    }

    /// Appends raw text or RCDATA content to the element that opened it.
    ///
    /// The element is already in place, so no document-stage transition runs:
    /// `<head><title>Page</title>` keeps `Page` inside the title.
    fn on_raw_text(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        self.tracker.add_memory(text.len())?;
        let target = self.current_insert_target();
        self.doc.append_text(target, text);
        Ok(())
    }

    fn on_start_tag(
        &mut self,
        raw_tag: &str,
        raw_attrs: Vec<Attr>,
        self_closing: bool,
    ) -> Result<RawTextSwitch, String> {
        self.tracker.check_tag_attrs(raw_attrs.len())?;
        let lower_tag = raw_tag.to_ascii_lowercase();
        let active_ns = self.current_ns();

        if !self.is_fragment && active_ns == Namespace::Html {
            match lower_tag.as_str() {
                "html" => {
                    let attrs = normalize_attrs(&raw_attrs, Namespace::Html);
                    if let Some(existing) = self.html_el {
                        self.merge_attrs_into(existing, attrs)?;
                    } else {
                        let id = self.push_element_raw(
                            self.root_container,
                            "html".to_owned(),
                            Namespace::Html,
                            attrs,
                        )?;
                        self.html_el = Some(id);
                        self.stage = DocStage::BeforeHead;
                    }
                    return Ok(RawTextSwitch::None);
                }
                "head" if matches!(self.stage, DocStage::BeforeHtml | DocStage::BeforeHead) => {
                    let html_id = self.ensure_html()?;
                    let attrs = normalize_attrs(&raw_attrs, Namespace::Html);
                    let id =
                        self.push_element_raw(html_id, "head".to_owned(), Namespace::Html, attrs)?;
                    self.head_el = Some(id);
                    self.stage = DocStage::InHead;
                    return Ok(RawTextSwitch::None);
                }
                "head" => return Ok(RawTextSwitch::None),
                "body" => {
                    let attrs = normalize_attrs(&raw_attrs, Namespace::Html);
                    if let Some(existing) = self.body_el {
                        self.merge_attrs_into(existing, attrs)?;
                    } else {
                        let _ = self.ensure_head()?;
                        self.close_head_if_open();
                        let html_id = self.html_el.expect("html ensured");
                        let id = self.push_element_raw(
                            html_id,
                            "body".to_owned(),
                            Namespace::Html,
                            attrs,
                        )?;
                        self.body_el = Some(id);
                        self.stage = DocStage::InBody;
                    }
                    return Ok(RawTextSwitch::None);
                }
                tag if is_head_metadata_tag(tag)
                    && matches!(
                        self.stage,
                        DocStage::BeforeHtml | DocStage::BeforeHead | DocStage::InHead
                    ) =>
                {
                    let _ = self.ensure_head()?;
                }
                _ if !matches!(self.stage, DocStage::InBody) => {
                    let in_template = self.open.iter().any(|e| {
                        matches!(&self.doc.node(e.elem_id).kind, NodeKind::Element { tag, .. } if tag == "template")
                    });
                    if !in_template {
                        let _ = self.ensure_body()?;
                    }
                }
                _ => {}
            }
        } else if self.is_fragment
            && active_ns == Namespace::Html
            && matches!(lower_tag.as_str(), "html" | "head" | "body")
        {
            return Ok(RawTextSwitch::None);
        }

        let elem_ns = if active_ns == Namespace::Html {
            match lower_tag.as_str() {
                "svg" => Namespace::Svg,
                "math" => Namespace::MathMl,
                _ => Namespace::Html,
            }
        } else {
            active_ns
        };

        if elem_ns == Namespace::Html {
            self.apply_implicit_closures(&lower_tag)?;
        }

        let final_tag = match elem_ns {
            Namespace::Html | Namespace::MathMl => lower_tag.clone(),
            Namespace::Svg => adjust_svg_tag_name(&lower_tag),
        };
        let attrs = normalize_attrs(&raw_attrs, elem_ns);
        let parent = self.current_insert_target();

        let is_void = elem_ns == Namespace::Html && is_void_html_tag(&final_tag);
        let elem_id = self.push_element_raw(parent, final_tag.clone(), elem_ns, attrs)?;

        if is_void || (elem_ns != Namespace::Html && self_closing) {
            let _ = elem_id;
            self.open.pop();
            return Ok(RawTextSwitch::None);
        }

        if elem_ns == Namespace::Html {
            if final_tag == "plaintext" {
                return Ok(RawTextSwitch::Plaintext);
            }
            if matches!(final_tag.as_str(), "title" | "textarea") {
                return Ok(RawTextSwitch::Rcdata {
                    tag: final_tag,
                    strip_initial_newline: lower_tag == "textarea",
                });
            }
            if is_raw_text_html_tag(&final_tag) {
                return Ok(RawTextSwitch::RawText(final_tag));
            }
            if matches!(final_tag.as_str(), "pre" | "listing") {
                return Ok(RawTextSwitch::StripInitialNewline);
            }
        }

        Ok(RawTextSwitch::None)
    }

    fn apply_implicit_closures(&mut self, incoming_tag: &str) -> Result<(), String> {
        if closes_open_p(incoming_tag) {
            self.close_in_button_scope("p");
        }
        match incoming_tag {
            "li" => self.close_nearest_before_scope("li", &["ul", "ol", "menu", "template"]),
            "dt" | "dd" => {
                if let Some(pos) = self.find_open_before(&["dt", "dd"], &["dl", "template"]) {
                    self.open.truncate(pos);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if let Some(last) = self.open.last()
                    && let NodeKind::Element {
                        tag,
                        ns: Namespace::Html,
                        ..
                    } = &self.doc.node(last.elem_id).kind
                    && matches!(tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
                {
                    self.open.pop();
                }
            }
            "option" => {
                if self.top_html_tag_is("option") {
                    self.open.pop();
                }
            }
            "optgroup" => {
                if self.top_html_tag_is("option") {
                    self.open.pop();
                }
                if self.top_html_tag_is("optgroup") {
                    self.open.pop();
                }
            }
            "thead" | "tbody" | "tfoot" => {
                self.pop_table_context(&[
                    "td", "th", "tr", "thead", "tbody", "tfoot", "colgroup", "caption",
                ]);
            }
            "tr" => {
                self.pop_table_context(&["td", "th", "tr", "colgroup", "caption"]);
                if self.top_html_tag_is("table") {
                    let table_id = self.current_insert_target();
                    let _ = self.push_element_raw(
                        table_id,
                        "tbody".to_owned(),
                        Namespace::Html,
                        Vec::new(),
                    )?;
                }
            }
            "td" | "th" => {
                self.pop_table_context(&["td", "th"]);
                if self.top_html_tag_is("table") {
                    let table_id = self.current_insert_target();
                    let tbody_id = self.push_element_raw(
                        table_id,
                        "tbody".to_owned(),
                        Namespace::Html,
                        Vec::new(),
                    )?;
                    let _ = self.push_element_raw(
                        tbody_id,
                        "tr".to_owned(),
                        Namespace::Html,
                        Vec::new(),
                    )?;
                } else if matches!(self.top_html_tag(), Some("thead" | "tbody" | "tfoot")) {
                    let sec_id = self.current_insert_target();
                    let _ = self.push_element_raw(
                        sec_id,
                        "tr".to_owned(),
                        Namespace::Html,
                        Vec::new(),
                    )?;
                }
            }
            "rt" | "rp" => {
                if matches!(self.top_html_tag(), Some("rt" | "rp")) {
                    self.open.pop();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn top_html_tag(&self) -> Option<&str> {
        let last = self.open.last()?;
        match &self.doc.node(last.elem_id).kind {
            NodeKind::Element {
                tag,
                ns: Namespace::Html,
                ..
            } => Some(tag.as_str()),
            _ => None,
        }
    }

    fn top_html_tag_is(&self, expected: &str) -> bool {
        self.top_html_tag() == Some(expected)
    }

    fn pop_table_context(&mut self, closable: &[&str]) {
        while let Some(tag) = self.top_html_tag() {
            if tag == "table" || tag == "template" {
                break;
            }
            if closable.contains(&tag) {
                self.open.pop();
            } else {
                break;
            }
        }
    }

    fn find_open_before(&self, targets: &[&str], barriers: &[&str]) -> Option<usize> {
        for (idx, entry) in self.open.iter().enumerate().rev() {
            if let NodeKind::Element { tag, ns, .. } = &self.doc.node(entry.elem_id).kind {
                if *ns == Namespace::Html && targets.contains(&tag.as_str()) {
                    return Some(idx);
                }
                if *ns == Namespace::Html && barriers.contains(&tag.as_str()) {
                    return None;
                }
            }
        }
        None
    }

    fn close_nearest_before_scope(&mut self, target: &str, barriers: &[&str]) {
        if let Some(pos) = self.find_open_before(&[target], barriers) {
            self.open.truncate(pos);
        }
    }

    fn close_in_button_scope(&mut self, target: &str) {
        const BUTTON_BARRIERS: &[&str] = &[
            "applet", "caption", "html", "table", "td", "th", "marquee", "object", "template",
            "button",
        ];
        if let Some(pos) = self.find_open_before(&[target], BUTTON_BARRIERS) {
            self.open.truncate(pos);
        }
    }

    fn on_end_tag(&mut self, raw_tag: &str) -> Result<(), String> {
        let lower = raw_tag.to_ascii_lowercase();
        if lower == "br" && self.current_ns() == Namespace::Html {
            let _ = self.on_start_tag("br", Vec::new(), false)?;
            return Ok(());
        }
        if !self.is_fragment && matches!(lower.as_str(), "head") {
            self.close_head_if_open();
            return Ok(());
        }
        if matches!(lower.as_str(), "html" | "body") {
            let in_template = self.open.iter().any(|e| {
                matches!(&self.doc.node(e.elem_id).kind, NodeKind::Element { tag, .. } if tag == "template")
            });
            if !self.is_fragment && !in_template {
                // Before a body exists these end tags first open it, as WHATWG's
                // "after head" insertion mode does.
                if self.body_el.is_none() {
                    let _ = self.ensure_body()?;
                }
                self.stage = match (lower.as_str(), self.stage) {
                    ("body", DocStage::InBody) => DocStage::AfterBody,
                    ("html", DocStage::InBody | DocStage::AfterBody) => DocStage::AfterAfterBody,
                    (_, stage) => stage,
                };
            }
            return Ok(());
        }
        if matches!(lower.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
            const SCOPE: &[&str] = &["applet", "caption", "html", "table", "td", "th", "template"];
            if let Some(pos) = self.find_open_before(&["h1", "h2", "h3", "h4", "h5", "h6"], SCOPE) {
                self.open.truncate(pos);
            }
            return Ok(());
        }

        for (idx, entry) in self.open.iter().enumerate().rev() {
            if let NodeKind::Element { tag, ns, .. } = &self.doc.node(entry.elem_id).kind {
                let matched = if *ns == Namespace::Html {
                    tag == &lower
                } else {
                    tag.eq_ignore_ascii_case(raw_tag)
                };
                if matched {
                    self.open.truncate(idx);
                    return Ok(());
                }
                if *ns == Namespace::Html && lower != "template" && tag == "template" {
                    break;
                }
            }
        }

        if lower == "p" && self.current_ns() == Namespace::Html {
            let _ = self.on_start_tag("p", Vec::new(), false)?;
            self.close_in_button_scope("p");
        }
        Ok(())
    }
}

enum RawTextSwitch {
    None,
    StripInitialNewline,
    RawText(String),
    Rcdata {
        tag: String,
        strip_initial_newline: bool,
    },
    Plaintext,
}

fn is_head_metadata_tag(tag: &str) -> bool {
    matches!(
        tag,
        "base"
            | "basefont"
            | "bgsound"
            | "link"
            | "meta"
            | "noframes"
            | "script"
            | "style"
            | "template"
            | "title"
    )
}

fn closes_open_p(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "search"
            | "section"
            | "table"
            | "ul"
    )
}

fn adjust_svg_tag_name(lower: &str) -> String {
    let adjusted = match lower {
        "altglyph" => "altGlyph",
        "clippath" => "clipPath",
        "feblend" => "feBlend",
        "fecolormatrix" => "feColorMatrix",
        "fecomposite" => "feComposite",
        "fedropshadow" => "feDropShadow",
        "feflood" => "feFlood",
        "fegaussianblur" => "feGaussianBlur",
        "feimage" => "feImage",
        "femerge" => "feMerge",
        "femergenode" => "feMergeNode",
        "femorphology" => "feMorphology",
        "feoffset" => "feOffset",
        "fetile" => "feTile",
        "feturbulence" => "feTurbulence",
        "foreignobject" => "foreignObject",
        "lineargradient" => "linearGradient",
        "radialgradient" => "radialGradient",
        "textpath" => "textPath",
        _ => return lower.to_owned(),
    };
    adjusted.to_owned()
}

fn adjust_svg_attr_name(lower: &str) -> String {
    let adjusted = match lower {
        "attributename" => "attributeName",
        "attributetype" => "attributeType",
        "clippathunits" => "clipPathUnits",
        "filterunits" => "filterUnits",
        "gradienttransform" => "gradientTransform",
        "gradientunits" => "gradientUnits",
        "markerheight" => "markerHeight",
        "markerunits" => "markerUnits",
        "markerwidth" => "markerWidth",
        "maskcontentunits" => "maskContentUnits",
        "maskunits" => "maskUnits",
        "patterntransform" => "patternTransform",
        "patternunits" => "patternUnits",
        "preserveaspectratio" => "preserveAspectRatio",
        "primitiveunits" => "primitiveUnits",
        "refx" => "refX",
        "refy" => "refY",
        "repeatcount" => "repeatCount",
        "stddeviation" => "stdDeviation",
        "viewbox" => "viewBox",
        _ => return lower.to_owned(),
    };
    adjusted.to_owned()
}

fn normalize_attrs(raw_attrs: &[Attr], ns: Namespace) -> Vec<Attr> {
    let mut out: Vec<Attr> = Vec::with_capacity(raw_attrs.len());
    for raw in raw_attrs {
        let lower = raw.name.to_ascii_lowercase();
        let name = if ns == Namespace::Svg {
            adjust_svg_attr_name(&lower)
        } else {
            lower
        };
        if !out.iter().any(|a| a.name == name) {
            out.push(Attr {
                name,
                value: raw.value.clone(),
            });
        }
    }
    out
}

fn tokenize_into(input: &str, builder: &mut TreeBuilder<'_>) -> Result<(), String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut skip_leading_lf = false;

    while i < len {
        builder.tracker.tick()?;

        if skip_leading_lf {
            skip_leading_lf = false;
            if bytes[i] == b'\n' {
                i += 1;
                if i >= len {
                    break;
                }
            } else if bytes[i] == b'\r' {
                i += 1;
                if i < len && bytes[i] == b'\n' {
                    i += 1;
                }
                if i >= len {
                    break;
                }
            }
        }

        if bytes[i] != b'<' {
            let next_lt = memchr::memchr(b'<', &bytes[i..]).map_or(len, |off| i + off);
            let decoded = decode_entities_and_newlines(&input[i..next_lt], false);
            builder.on_text(&decoded)?;
            i = next_lt;
            continue;
        }

        // Markup open `<`
        if bytes[i + 1..].starts_with(b"!--") {
            i += 4;
            if bytes[i..].starts_with(b">") {
                i += 1;
                builder.on_comment(String::new())?;
            } else if bytes[i..].starts_with(b"->") {
                i += 2;
                builder.on_comment(String::new())?;
            } else if let Some(rel_end) = input[i..].find("-->") {
                let raw = normalize_newlines(&input[i..i + rel_end]);
                builder.on_comment(raw)?;
                i += rel_end + 3;
            } else {
                let raw = normalize_newlines(&input[i..]);
                builder.on_comment(raw)?;
                i = len;
            }
            continue;
        }

        if bytes[i + 1..].starts_with(b"![CDATA[") && builder.current_ns() != Namespace::Html {
            i += 9;
            if let Some(rel_end) = input[i..].find("]]>") {
                let raw = normalize_newlines(&input[i..i + rel_end]);
                builder.on_text(&raw)?;
                i += rel_end + 3;
            } else {
                let raw = normalize_newlines(&input[i..]);
                builder.on_text(&raw)?;
                i = len;
            }
            continue;
        }

        if i + 9 <= len
            && bytes[i + 1] == b'!'
            && bytes[i + 2..i + 9].eq_ignore_ascii_case(b"doctype")
        {
            let close = memchr::memchr(b'>', &bytes[i + 9..]).map_or(len, |off| i + 9 + off + 1);
            builder.on_doctype()?;
            i = close;
            continue;
        }

        if i + 1 < len && (bytes[i + 1] == b'!' || bytes[i + 1] == b'?') {
            // Bogus comment `<!...>` or `<?...>`
            let start = i + 2;
            let close = memchr::memchr(b'>', &bytes[start..]).map_or(len, |off| start + off);
            let raw = normalize_newlines(&input[start..close]);
            builder.on_comment(raw)?;
            i = (close + 1).min(len);
            continue;
        }

        if i + 1 < len && bytes[i + 1] == b'/' {
            if i + 2 < len && bytes[i + 2] == b'>' {
                i += 3;
                continue;
            }
            if i + 2 < len && bytes[i + 2].is_ascii_alphabetic() {
                let name_start = i + 2;
                let mut p = name_start;
                while p < len && !is_tag_delimiter(bytes[p]) {
                    p += 1;
                }
                let tag_name = &input[name_start..p];
                let close = memchr::memchr(b'>', &bytes[p..]).map_or(len, |off| p + off + 1);
                builder.on_end_tag(tag_name)?;
                i = close;
                continue;
            }
            if i + 2 < len {
                let start = i + 2;
                let close = memchr::memchr(b'>', &bytes[start..]).map_or(len, |off| start + off);
                let raw = normalize_newlines(&input[start..close]);
                builder.on_comment(raw)?;
                i = (close + 1).min(len);
                continue;
            }
        }

        if i + 1 < len && bytes[i + 1].is_ascii_alphabetic() {
            let name_start = i + 1;
            let mut p = name_start;
            while p < len && !is_tag_delimiter(bytes[p]) {
                p += 1;
            }
            let tag_name = &input[name_start..p];
            let (attrs, self_closing, next_idx) = parse_tag_attributes(input, p);
            i = next_idx;
            let mode = builder.on_start_tag(tag_name, attrs, self_closing)?;
            match mode {
                RawTextSwitch::None => {}
                RawTextSwitch::StripInitialNewline => {
                    skip_leading_lf = true;
                }
                RawTextSwitch::Plaintext => {
                    if i < len {
                        let rest = normalize_newlines(&input[i..]);
                        builder.on_text(&rest)?;
                        i = len;
                    }
                }
                RawTextSwitch::RawText(end_tag) => {
                    let (content_end, after_close) = find_raw_end_tag(input, i, &end_tag);
                    let raw = normalize_newlines(&input[i..content_end]);
                    builder.on_raw_text(&raw)?;
                    if after_close > content_end {
                        builder.on_end_tag(&end_tag)?;
                    }
                    i = after_close;
                }
                RawTextSwitch::Rcdata {
                    tag: end_tag,
                    strip_initial_newline,
                } => {
                    let (content_end, after_close) = find_raw_end_tag(input, i, &end_tag);
                    let mut slice = &input[i..content_end];
                    if strip_initial_newline {
                        if let Some(rest) = slice.strip_prefix("\r\n") {
                            slice = rest;
                        } else if let Some(rest) = slice.strip_prefix(['\n', '\r']) {
                            slice = rest;
                        }
                    }
                    let decoded = decode_entities_and_newlines(slice, false);
                    builder.on_raw_text(&decoded)?;
                    if after_close > content_end {
                        builder.on_end_tag(&end_tag)?;
                    }
                    i = after_close;
                }
            }
            continue;
        }

        // Literal `<` that does not start a tag or comment
        builder.on_text("<")?;
        i += 1;
    }

    Ok(())
}

#[inline]
fn is_tag_delimiter(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'/' | b'>')
}

fn parse_tag_attributes(input: &str, mut p: usize) -> (Vec<Attr>, bool, usize) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut attrs = Vec::new();
    let mut self_closing = false;

    loop {
        while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C') {
            p += 1;
        }
        if p >= len {
            break;
        }
        if bytes[p] == b'>' {
            p += 1;
            break;
        }
        if bytes[p] == b'/' {
            p += 1;
            if p < len && bytes[p] == b'>' {
                self_closing = true;
                p += 1;
                break;
            }
            continue;
        }

        let name_start = p;
        while p < len
            && !matches!(
                bytes[p],
                b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'/' | b'>' | b'='
            )
        {
            p += 1;
        }
        let name = input[name_start..p].replace('\0', "\u{FFFD}");

        while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C') {
            p += 1;
        }

        let value = if p < len && bytes[p] == b'=' {
            p += 1;
            while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C') {
                p += 1;
            }
            if p >= len {
                String::new()
            } else if bytes[p] == b'"' || bytes[p] == b'\'' {
                let quote = bytes[p];
                p += 1;
                let val_start = p;
                while p < len && bytes[p] != quote {
                    p += 1;
                }
                let raw_val = &input[val_start..p];
                if p < len {
                    p += 1;
                }
                decode_entities_and_newlines(raw_val, true)
            } else {
                let val_start = p;
                while p < len && !matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'>')
                {
                    p += 1;
                }
                decode_entities_and_newlines(&input[val_start..p], true)
            }
        } else {
            String::new()
        };

        if !name.is_empty() {
            attrs.push(Attr { name, value });
        }
    }

    (attrs, self_closing, p)
}

fn find_raw_end_tag(input: &str, start: usize, tag_lower: &str) -> (usize, usize) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let tlen = tag_lower.len();
    let mut pos = start;
    while let Some(rel) = memchr::memchr(b'<', &bytes[pos..]) {
        let lt = pos + rel;
        if lt + 2 + tlen < len
            && bytes[lt + 1] == b'/'
            && bytes[lt + 2..lt + 2 + tlen].eq_ignore_ascii_case(tag_lower.as_bytes())
            && is_tag_delimiter(bytes[lt + 2 + tlen])
        {
            let after_name = lt + 2 + tlen;
            // Without a later `>`, no later candidate can close either.
            let Some(gt_rel) = memchr::memchr(b'>', &bytes[after_name..]) else {
                break;
            };
            return (lt, after_name + gt_rel + 1);
        }
        pos = lt + 1;
    }
    (len, len)
}

fn normalize_newlines(s: &str) -> String {
    if !s.as_bytes().iter().any(|&b| b == b'\r' || b == 0) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push('\n');
        } else if ch == '\0' {
            out.push('\u{FFFD}');
        } else {
            out.push(ch);
        }
    }
    out
}

fn decode_entities_and_newlines(s: &str, in_attribute: bool) -> String {
    if !s
        .as_bytes()
        .iter()
        .any(|&b| b == b'&' || b == b'\r' || b == 0)
    {
        return s.to_owned();
    }
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        if b == b'\r' {
            i += 1;
            if i < len && bytes[i] == b'\n' {
                i += 1;
            }
            out.push('\n');
            continue;
        }
        if b == 0 {
            out.push('\u{FFFD}');
            i += 1;
            continue;
        }
        if b == b'&'
            && let Some((decoded_ch, consumed)) = try_decode_char_ref(&s[i + 1..], in_attribute)
        {
            out.push_str(&decoded_ch);
            i += 1 + consumed;
            continue;
        }
        let ch = s[i..].chars().next().expect("valid utf-8 slice");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn try_decode_char_ref(rest: &str, in_attribute: bool) -> Option<(String, usize)> {
    let bytes = rest.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes[0] == b'#' {
        let (is_hex, digits_start) = if bytes.get(1).is_some_and(|&c| c == b'x' || c == b'X') {
            (true, 2usize)
        } else {
            (false, 1usize)
        };
        let mut end = digits_start;
        while end < bytes.len()
            && ((is_hex && bytes[end].is_ascii_hexdigit())
                || (!is_hex && bytes[end].is_ascii_digit()))
        {
            end += 1;
        }
        if end == digits_start {
            return None;
        }
        let radix = if is_hex { 16 } else { 10 };
        let cp = u32::from_str_radix(&rest[digits_start..end], radix).unwrap_or(0x11_0000);
        let consumed = if bytes.get(end) == Some(&b';') {
            end + 1
        } else {
            end
        };
        let ch = html_numeric_codepoint(cp);
        return Some((ch.to_string(), consumed));
    }

    let mut end = 0usize;
    while end < bytes.len() && bytes[end].is_ascii_alphanumeric() && end < 32 {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    let has_semi = bytes.get(end) == Some(&b';');
    let name = &rest[..end];
    if has_semi {
        let resolved = lookup_named_entity(name)?;
        return Some((resolved.to_owned(), end + 1));
    }
    // Legacy semicolon-less character references (`&amp`, `&lt`, `&gt`, `&quot`, `&nbsp`, `&copy`, `&reg`)
    if in_attribute
        && bytes
            .get(end)
            .is_some_and(|&next| next == b'=' || next.is_ascii_alphanumeric())
    {
        return None;
    }
    for prefix_len in (2..=end.min(6)).rev() {
        let cand = &rest[..prefix_len];
        if matches!(
            cand,
            "amp" | "lt" | "gt" | "quot" | "nbsp" | "copy" | "reg" | "AMP" | "LT" | "GT" | "QUOT"
        ) && let Some(resolved) = lookup_named_entity(cand)
        {
            return Some((resolved.to_owned(), prefix_len));
        }
    }
    None
}

fn html_numeric_codepoint(cp: u32) -> char {
    match cp {
        0 => '\u{FFFD}',
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x89 => '\u{2030}',
        0x8B => '\u{2039}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x99 => '\u{2122}',
        0x9B => '\u{203A}',
        0xD800..=0xDFFF | 0x11_0000.. => '\u{FFFD}',
        other => char::from_u32(other).unwrap_or('\u{FFFD}'),
    }
}

fn lookup_named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" | "AMP" => "&",
        "lt" | "LT" => "<",
        "gt" | "GT" => ">",
        "quot" | "QUOT" => "\"",
        "apos" => "'",
        "nbsp" | "NBSP" => "\u{00A0}",
        "copy" | "COPY" => "\u{00A9}",
        "reg" | "REG" => "\u{00AE}",
        "trade" | "TRADE" => "\u{2122}",
        "ndash" => "\u{2013}",
        "mdash" => "\u{2014}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "ldquo" => "\u{201C}",
        "rdquo" => "\u{201D}",
        "hellip" => "\u{2026}",
        "bull" => "\u{2022}",
        "middot" => "\u{00B7}",
        "times" => "\u{00D7}",
        "divide" => "\u{00F7}",
        "euro" => "\u{20AC}",
        "pound" => "\u{00A3}",
        "yen" => "\u{00A5}",
        "cent" => "\u{00A2}",
        "deg" => "\u{00B0}",
        "plusmn" => "\u{00B1}",
        "laquo" => "\u{00AB}",
        "raquo" => "\u{00BB}",
        "larr" => "\u{2190}",
        "uarr" => "\u{2191}",
        "rarr" => "\u{2192}",
        "darr" => "\u{2193}",
        _ => return None,
    })
}
