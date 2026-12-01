//! Safe-Rust CSS selector parser and matcher for `LazyHTML`.

use std::collections::HashMap;

use super::{LazyHtmlDoc, Namespace, NodeId, NodeKind};

#[derive(Clone, Debug)]
pub(crate) struct SelectorList {
    selectors: Vec<ComplexSelector>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

#[derive(Clone, Debug)]
struct ComplexSelector {
    leading: Option<Combinator>,
    /// `(compound, combinator_to_previous_compound)` in left-to-right order:
    /// `first` has `None`, subsequent compounds carry the combinator preceding them.
    chain: Vec<(Option<Combinator>, CompoundSelector)>,
}

#[derive(Clone, Default, Debug)]
struct CompoundSelector {
    parts: Vec<SimpleSelector>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AttrOp {
    Exists,
    Equals,
    IncludesWord,
    DashPrefix,
    StartsWith,
    EndsWith,
    Contains,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CaseMode {
    Default,
    AsciiInsensitive,
    Sensitive,
}

#[derive(Clone, Copy, Debug)]
struct NthFormula {
    step: i64,
    offset: i64,
}

impl NthFormula {
    /// Whether some `n >= 0` gives `step * n + offset == index_1based`.
    ///
    /// Widened to `i128` so every parsed `i64` pair is total.
    fn matches(self, index_1based: i64) -> bool {
        let (step, offset) = (i128::from(self.step), i128::from(self.offset));
        let diff = i128::from(index_1based) - offset;
        if step == 0 {
            return diff == 0;
        }
        if (diff > 0 && step < 0) || (diff < 0 && step > 0) {
            return false;
        }
        diff % step == 0
    }
}

#[derive(Clone, Debug)]
enum SimpleSelector {
    Universal,
    Type(String),
    Id(String),
    Class(String),
    Attribute {
        name: String,
        op: AttrOp,
        value: String,
        case_mode: CaseMode,
    },
    Not(SelectorList),
    Is(SelectorList),
    Has(SelectorList),
    NthChild {
        formula: NthFormula,
        from_end: bool,
        of_type: bool,
        filter: Option<SelectorList>,
    },
    OnlyChild {
        of_type: bool,
    },
    Empty,
    Root,
    Disabled,
    Enabled,
    Checked,
    Selected,
    Required,
    Optional,
    AnyLink,
    TextContains {
        needle: String,
        ascii_insensitive: bool,
    },
}

impl SelectorList {
    pub(crate) fn parse(input: &str) -> Result<Self, ()> {
        let mut cursor = Cursor::new(input);
        let list = cursor.parse_selector_list(false)?;
        cursor.skip_ws();
        if !cursor.is_eof() {
            return Err(());
        }
        Ok(list)
    }

    /// Whether `id` matches any selector in the list. `memo` is shared across one query.
    pub(crate) fn matches(&self, doc: &LazyHtmlDoc, id: NodeId, memo: &mut MatchMemo) -> bool {
        self.matches_with_depth(doc, id, memo, 0)
    }

    fn matches_with_depth(
        &self,
        doc: &LazyHtmlDoc,
        id: NodeId,
        memo: &mut MatchMemo,
        depth: usize,
    ) -> bool {
        if depth > MAX_EVAL_DEPTH {
            return false;
        }
        self.selectors
            .iter()
            .any(|sel| matches_from(doc, memo, None, sel, id, sel.chain.len() - 1, None, depth))
    }
}

const MAX_MEMO_ENTRIES: usize = 262_144;
const MAX_LOCAL_HAS_MEMO_ENTRIES: usize = 65_536;
const MAX_EVAL_DEPTH: usize = 128;

type LocalAnchorMemo = HashMap<(*const ComplexSelector, NodeId, usize), bool>;

/// Bounded query-wide memo of anchor-free selector match results.
///
/// Keying only on `(selector, node, step)` — never on `:has()` anchors — keeps
/// memory strictly linear in nodes times selector size, while prefix-OR tables
/// for descendant and subsequent-sibling combinators keep `~` and descendant
/// chains `O(N)` instead of `O(N^2)` / `O(M^3)`.
#[derive(Default)]
pub(crate) struct MatchMemo {
    node_matches: HashMap<(*const ComplexSelector, NodeId, usize), bool>,
    anc_matches: HashMap<(*const ComplexSelector, NodeId, usize), bool>,
    sib_matches: HashMap<(*const ComplexSelector, NodeId, usize), bool>,
    has_desc_matches: HashMap<(*const ComplexSelector, NodeId), bool>,
}

impl MatchMemo {
    #[inline]
    fn can_insert(&self) -> bool {
        self.node_matches.len()
            + self.anc_matches.len()
            + self.sib_matches.len()
            + self.has_desc_matches.len()
            < MAX_MEMO_ENTRIES
    }
}

/// Whether `chain[..=idx]` of `sel` matches with `chain[idx]` at `id`.
#[allow(clippy::too_many_arguments)]
fn matches_from(
    doc: &LazyHtmlDoc,
    memo: &mut MatchMemo,
    mut local_memo: Option<&mut LocalAnchorMemo>,
    sel: &ComplexSelector,
    id: NodeId,
    idx: usize,
    anchor: Option<NodeId>,
    depth: usize,
) -> bool {
    if depth > MAX_EVAL_DEPTH {
        return false;
    }
    let key = (std::ptr::from_ref(sel), id, idx);
    if anchor.is_none() {
        if let Some(&known) = memo.node_matches.get(&key) {
            return known;
        }
    } else if let Some(lm) = local_memo.as_deref()
        && let Some(&known) = lm.get(&key)
    {
        return known;
    }

    let matched = matches_compound(doc, memo, id, &sel.chain[idx].1, depth + 1)
        && matches_relation(
            doc,
            memo,
            local_memo.as_deref_mut(),
            sel,
            id,
            idx,
            anchor,
            depth,
        );

    if anchor.is_none() {
        if memo.can_insert() {
            memo.node_matches.insert(key, matched);
        }
    } else if let Some(lm) = local_memo
        && lm.len() < MAX_LOCAL_HAS_MEMO_ENTRIES
    {
        lm.insert(key, matched);
    }
    matched
}

/// Whether `chain[..idx]` of `sel` matches leftward from `id`, which matched `chain[idx]`.
#[allow(clippy::too_many_arguments)]
fn matches_relation(
    doc: &LazyHtmlDoc,
    memo: &mut MatchMemo,
    mut local_memo: Option<&mut LocalAnchorMemo>,
    sel: &ComplexSelector,
    id: NodeId,
    idx: usize,
    anchor: Option<NodeId>,
    depth: usize,
) -> bool {
    if idx == 0 {
        let Some(anchor_id) = anchor else {
            return true;
        };
        let comb = sel.leading.unwrap_or(Combinator::Descendant);
        return matches_anchor_relation(doc, id, comb, anchor_id);
    }
    let comb = sel.chain[idx].0.expect("combinator between compounds");
    let prev_idx = idx - 1;
    match comb {
        Combinator::Child => doc.node(id).parent.is_some_and(|parent_id| {
            doc.is_visible_element(parent_id)
                && matches_from(
                    doc,
                    memo,
                    local_memo,
                    sel,
                    parent_id,
                    prev_idx,
                    anchor,
                    depth + 1,
                )
        }),
        Combinator::Descendant => {
            if anchor.is_none() {
                let sel_ptr = std::ptr::from_ref(sel);
                let mut path = Vec::new();
                let mut cur = doc.node(id).parent;
                let mut found = false;
                while let Some(anc_id) = cur {
                    if !doc.is_visible_element(anc_id) {
                        break;
                    }
                    if let Some(&known) = memo.anc_matches.get(&(sel_ptr, anc_id, prev_idx)) {
                        found = known;
                        break;
                    }
                    path.push(anc_id);
                    if matches_from(doc, memo, None, sel, anc_id, prev_idx, None, depth + 1) {
                        found = true;
                        break;
                    }
                    cur = doc.node(anc_id).parent;
                }
                for anc_id in path {
                    if !memo.can_insert() {
                        break;
                    }
                    memo.anc_matches.insert((sel_ptr, anc_id, prev_idx), found);
                }
                found
            } else {
                let mut p = doc.node(id).parent;
                while let Some(anc_id) = p {
                    if !doc.is_visible_element(anc_id) {
                        break;
                    }
                    if matches_from(
                        doc,
                        memo,
                        local_memo.as_deref_mut(),
                        sel,
                        anc_id,
                        prev_idx,
                        anchor,
                        depth + 1,
                    ) {
                        return true;
                    }
                    p = doc.node(anc_id).parent;
                }
                false
            }
        }
        Combinator::NextSibling => doc.prev_element_sibling(id).is_some_and(|prev_el| {
            matches_from(
                doc,
                memo,
                local_memo,
                sel,
                prev_el,
                prev_idx,
                anchor,
                depth + 1,
            )
        }),
        Combinator::SubsequentSibling => {
            if anchor.is_none() {
                let sel_ptr = std::ptr::from_ref(sel);
                let mut path = Vec::new();
                let mut cur = doc.prev_element_sibling(id);
                let mut found = false;
                while let Some(sib_id) = cur {
                    if let Some(&known) = memo.sib_matches.get(&(sel_ptr, sib_id, prev_idx)) {
                        found = known;
                        break;
                    }
                    path.push(sib_id);
                    if matches_from(doc, memo, None, sel, sib_id, prev_idx, None, depth + 1) {
                        found = true;
                        break;
                    }
                    cur = doc.prev_element_sibling(sib_id);
                }
                for sib_id in path {
                    if !memo.can_insert() {
                        break;
                    }
                    memo.sib_matches.insert((sel_ptr, sib_id, prev_idx), found);
                }
                found
            } else {
                let mut cur = doc.prev_element_sibling(id);
                while let Some(sib_id) = cur {
                    if matches_from(
                        doc,
                        memo,
                        local_memo.as_deref_mut(),
                        sel,
                        sib_id,
                        prev_idx,
                        anchor,
                        depth + 1,
                    ) {
                        return true;
                    }
                    cur = doc.prev_element_sibling(sib_id);
                }
                false
            }
        }
    }
}

fn matches_anchor_relation(
    doc: &LazyHtmlDoc,
    node_id: NodeId,
    comb: Combinator,
    anchor_id: NodeId,
) -> bool {
    match comb {
        Combinator::Child => doc.node(node_id).parent == Some(anchor_id),
        Combinator::Descendant => {
            let mut p = doc.node(node_id).parent;
            while let Some(anc) = p {
                if anc == anchor_id {
                    return true;
                }
                p = doc.node(anc).parent;
            }
            false
        }
        Combinator::NextSibling => doc.prev_element_sibling(node_id) == Some(anchor_id),
        Combinator::SubsequentSibling => {
            let mut cur = doc.prev_element_sibling(node_id);
            while let Some(sib) = cur {
                if sib == anchor_id {
                    return true;
                }
                cur = doc.prev_element_sibling(sib);
            }
            false
        }
    }
}

fn matches_compound(
    doc: &LazyHtmlDoc,
    memo: &mut MatchMemo,
    id: NodeId,
    compound: &CompoundSelector,
    depth: usize,
) -> bool {
    if depth > MAX_EVAL_DEPTH {
        return false;
    }
    compound
        .parts
        .iter()
        .all(|part| matches_simple(doc, memo, id, part, depth))
}

fn matches_simple(
    doc: &LazyHtmlDoc,
    memo: &mut MatchMemo,
    id: NodeId,
    simple: &SimpleSelector,
    depth: usize,
) -> bool {
    let NodeKind::Element { tag, ns, attrs, .. } = &doc.node(id).kind else {
        return false;
    };
    match simple {
        SimpleSelector::Universal => true,
        SimpleSelector::Type(expected) => tag.eq_ignore_ascii_case(expected),
        SimpleSelector::Id(expected) => doc.get_attr(id, "id") == Some(expected.as_str()),
        SimpleSelector::Class(expected) => {
            !expected.is_empty()
                && doc
                    .get_attr(id, "class")
                    .is_some_and(|cls| cls.split_ascii_whitespace().any(|tok| tok == expected))
        }
        SimpleSelector::Attribute {
            name,
            op,
            value,
            case_mode,
        } => {
            let found = if *ns == Namespace::Html {
                attrs
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(name))
                    .map(|a| a.value.as_str())
            } else {
                attrs
                    .iter()
                    .find(|a| a.name == *name)
                    .map(|a| a.value.as_str())
            };
            let Some(actual) = found else {
                return false;
            };
            match_attr_value(actual, *op, value, *case_mode)
        }
        SimpleSelector::Not(list) => !list.matches_with_depth(doc, id, memo, depth + 1),
        SimpleSelector::Is(list) => list.matches_with_depth(doc, id, memo, depth + 1),
        SimpleSelector::Has(rel_list) => matches_has(doc, memo, id, rel_list, depth + 1),
        SimpleSelector::NthChild {
            formula,
            from_end,
            of_type,
            filter,
        } => matches_nth_child(
            doc,
            memo,
            id,
            *formula,
            *from_end,
            *of_type,
            filter.as_ref(),
            depth + 1,
        ),
        SimpleSelector::OnlyChild { of_type } => matches_only_child(doc, id, tag, *ns, *of_type),
        SimpleSelector::Empty => !doc
            .node(id)
            .children
            .iter()
            .any(|&c| match &doc.node(c).kind {
                NodeKind::Element { .. } => true,
                NodeKind::Text(t) => !t.is_empty(),
                _ => false,
            }),
        SimpleSelector::Root => !doc.is_fragment && doc.node(id).parent == Some(NodeId(0)),
        SimpleSelector::Disabled => is_form_element_disabled(doc, id, tag, *ns),
        SimpleSelector::Enabled => {
            is_enableable_html_element(tag, *ns) && !is_form_element_disabled(doc, id, tag, *ns)
        }
        SimpleSelector::Checked => is_element_checked(doc, id, tag, *ns),
        SimpleSelector::Selected => {
            *ns == Namespace::Html && tag == "option" && doc.get_attr(id, "selected").is_some()
        }
        SimpleSelector::Required => {
            *ns == Namespace::Html
                && matches!(tag.as_str(), "input" | "select" | "textarea")
                && doc.get_attr(id, "required").is_some()
        }
        SimpleSelector::Optional => {
            *ns == Namespace::Html
                && matches!(tag.as_str(), "input" | "select" | "textarea")
                && doc.get_attr(id, "required").is_none()
        }
        SimpleSelector::AnyLink => {
            *ns == Namespace::Html
                && matches!(tag.as_str(), "a" | "area")
                && doc.get_attr(id, "href").is_some()
        }
        SimpleSelector::TextContains {
            needle,
            ascii_insensitive,
        } => {
            let text = doc.collect_text(&[id], None);
            if *ascii_insensitive {
                text.to_ascii_lowercase()
                    .contains(&needle.to_ascii_lowercase())
            } else {
                text.contains(needle.as_str())
            }
        }
    }
}

fn match_attr_value(actual: &str, op: AttrOp, expected: &str, case_mode: CaseMode) -> bool {
    let ci = case_mode == CaseMode::AsciiInsensitive;
    let eq = |a: &str, b: &str| {
        if ci {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    match op {
        AttrOp::Exists => true,
        AttrOp::Equals => eq(actual, expected),
        AttrOp::IncludesWord => {
            if expected.is_empty() || expected.bytes().any(|b| b.is_ascii_whitespace()) {
                return false;
            }
            actual.split_ascii_whitespace().any(|w| eq(w, expected))
        }
        AttrOp::DashPrefix => {
            eq(actual, expected)
                || (actual.len() > expected.len()
                    && actual.as_bytes().get(expected.len()) == Some(&b'-')
                    && actual
                        .get(..expected.len())
                        .is_some_and(|prefix| eq(prefix, expected)))
        }
        AttrOp::StartsWith => {
            !expected.is_empty()
                && actual
                    .get(..expected.len())
                    .is_some_and(|prefix| eq(prefix, expected))
        }
        AttrOp::EndsWith => {
            !expected.is_empty()
                && actual
                    .len()
                    .checked_sub(expected.len())
                    .and_then(|start| actual.get(start..))
                    .is_some_and(|suffix| eq(suffix, expected))
        }
        AttrOp::Contains => {
            if expected.is_empty() {
                return false;
            }
            if ci {
                actual
                    .to_ascii_lowercase()
                    .contains(&expected.to_ascii_lowercase())
            } else {
                actual.contains(expected)
            }
        }
    }
}

fn matches_has_single_descendant(
    doc: &LazyHtmlDoc,
    memo: &mut MatchMemo,
    anchor: NodeId,
    sel: &ComplexSelector,
    depth: usize,
) -> bool {
    let sel_ptr = std::ptr::from_ref(sel);
    if let Some(&known) = memo.has_desc_matches.get(&(sel_ptr, anchor)) {
        return known;
    }
    let compound = &sel.chain[0].1;
    let mut stack = vec![(anchor, 0usize)];
    while let Some((cur, idx)) = stack.last_mut() {
        let children = &doc.node(*cur).children;
        if *idx < children.len() {
            let child = children[*idx];
            *idx += 1;
            let hit = (matches!(doc.node(child).kind, NodeKind::Element { .. })
                && matches_compound(doc, memo, child, compound, depth + 1))
                || matches!(memo.has_desc_matches.get(&(sel_ptr, child)), Some(&true));
            if hit {
                for (anc, _) in stack {
                    if !memo.can_insert() {
                        break;
                    }
                    memo.has_desc_matches.insert((sel_ptr, anc), true);
                }
                return true;
            }
            if !memo.has_desc_matches.contains_key(&(sel_ptr, child))
                && !doc.node(child).children.is_empty()
            {
                stack.push((child, 0));
            }
        } else {
            let (done, _) = stack.pop().expect("non-empty stack");
            if memo.can_insert() {
                memo.has_desc_matches.insert((sel_ptr, done), false);
            }
        }
    }
    false
}

fn matches_has(
    doc: &LazyHtmlDoc,
    memo: &mut MatchMemo,
    anchor: NodeId,
    rel_list: &SelectorList,
    depth: usize,
) -> bool {
    if depth > MAX_EVAL_DEPTH {
        return false;
    }
    for sel in &rel_list.selectors {
        let comb = sel.leading.unwrap_or(Combinator::Descendant);
        if sel.chain.len() == 1 {
            let compound = &sel.chain[0].1;
            match comb {
                Combinator::Child => {
                    for &c in &doc.node(anchor).children {
                        if matches!(doc.node(c).kind, NodeKind::Element { .. })
                            && matches_compound(doc, memo, c, compound, depth + 1)
                        {
                            return true;
                        }
                    }
                }
                Combinator::NextSibling => {
                    if let Some(next_el) = doc.next_element_sibling(anchor)
                        && matches_compound(doc, memo, next_el, compound, depth + 1)
                    {
                        return true;
                    }
                }
                Combinator::SubsequentSibling => {
                    let mut cur = doc.next_element_sibling(anchor);
                    while let Some(sib) = cur {
                        if matches_compound(doc, memo, sib, compound, depth + 1) {
                            return true;
                        }
                        cur = doc.next_element_sibling(sib);
                    }
                }
                Combinator::Descendant => {
                    if matches_has_single_descendant(doc, memo, anchor, sel, depth) {
                        return true;
                    }
                }
            }
            continue;
        }

        let mut local_memo = LocalAnchorMemo::new();
        match comb {
            Combinator::Descendant | Combinator::Child => {
                let mut stack = Vec::new();
                for &c in doc.node(anchor).children.iter().rev() {
                    stack.push(c);
                }
                while let Some(cand) = stack.pop() {
                    if matches!(doc.node(cand).kind, NodeKind::Element { .. })
                        && matches_from(
                            doc,
                            memo,
                            Some(&mut local_memo),
                            sel,
                            cand,
                            sel.chain.len() - 1,
                            Some(anchor),
                            depth + 1,
                        )
                    {
                        return true;
                    }
                    for &c in doc.node(cand).children.iter().rev() {
                        stack.push(c);
                    }
                }
            }
            Combinator::NextSibling | Combinator::SubsequentSibling => {
                let mut sib_cur = doc.next_element_sibling(anchor);
                let mut stack = Vec::new();
                while let Some(sib) = sib_cur {
                    stack.push(sib);
                    while let Some(cand) = stack.pop() {
                        if matches!(doc.node(cand).kind, NodeKind::Element { .. })
                            && matches_from(
                                doc,
                                memo,
                                Some(&mut local_memo),
                                sel,
                                cand,
                                sel.chain.len() - 1,
                                Some(anchor),
                                depth + 1,
                            )
                        {
                            return true;
                        }
                        for &c in doc.node(cand).children.iter().rev() {
                            stack.push(c);
                        }
                    }
                    sib_cur = doc.next_element_sibling(sib);
                }
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn matches_nth_child(
    doc: &LazyHtmlDoc,
    memo: &mut MatchMemo,
    id: NodeId,
    formula: NthFormula,
    from_end: bool,
    of_type: bool,
    filter: Option<&SelectorList>,
    depth: usize,
) -> bool {
    let NodeKind::Element { tag, ns, .. } = &doc.node(id).kind else {
        return false;
    };
    if let Some(f) = filter
        && !f.matches_with_depth(doc, id, memo, depth)
    {
        return false;
    }
    let Some(parent_id) = doc.node(id).parent else {
        return formula.matches(1);
    };

    if !of_type && filter.is_none() {
        let elem_idx = doc.node(id).element_index;
        if elem_idx == 0 {
            return false;
        }
        let idx_1based = if from_end {
            let total = doc.node(parent_id).element_sibling_count;
            i64::from(total.saturating_sub(elem_idx).saturating_add(1))
        } else {
            i64::from(elem_idx)
        };
        return formula.matches(idx_1based);
    }

    let mut count = 1i64;
    let mut cur = if from_end {
        doc.next_element_sibling(id)
    } else {
        doc.prev_element_sibling(id)
    };
    while let Some(sib) = cur {
        let matches_peer = if of_type {
            matches!(
                &doc.node(sib).kind,
                NodeKind::Element {
                    tag: sib_tag,
                    ns: sib_ns,
                    ..
                } if sib_ns == ns && sib_tag == tag
            )
        } else {
            true
        } && filter.is_none_or(|f| f.matches_with_depth(doc, sib, memo, depth));
        if matches_peer {
            count += 1;
        }
        cur = if from_end {
            doc.next_element_sibling(sib)
        } else {
            doc.prev_element_sibling(sib)
        };
    }
    formula.matches(count)
}

fn matches_only_child(
    doc: &LazyHtmlDoc,
    id: NodeId,
    tag: &str,
    ns: Namespace,
    of_type: bool,
) -> bool {
    let Some(parent_id) = doc.node(id).parent else {
        return true;
    };
    if !of_type {
        return doc.node(parent_id).element_sibling_count == 1;
    }
    let is_same_type = |sib: NodeId| {
        matches!(
            &doc.node(sib).kind,
            NodeKind::Element {
                tag: sib_tag,
                ns: sib_ns,
                ..
            } if *sib_ns == ns && sib_tag == tag
        )
    };
    let mut cur = doc.prev_element_sibling(id);
    while let Some(sib) = cur {
        if is_same_type(sib) {
            return false;
        }
        cur = doc.prev_element_sibling(sib);
    }
    let mut cur = doc.next_element_sibling(id);
    while let Some(sib) = cur {
        if is_same_type(sib) {
            return false;
        }
        cur = doc.next_element_sibling(sib);
    }
    true
}

fn is_enableable_html_element(tag: &str, ns: Namespace) -> bool {
    ns == Namespace::Html
        && matches!(
            tag,
            "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
        )
}

fn is_form_element_disabled(doc: &LazyHtmlDoc, id: NodeId, tag: &str, ns: Namespace) -> bool {
    if !is_enableable_html_element(tag, ns) {
        return false;
    }
    if doc.get_attr(id, "disabled").is_some() {
        return true;
    }
    if tag == "option"
        && let Some(p) = doc.node(id).parent
        && let NodeKind::Element {
            tag: ptag,
            ns: Namespace::Html,
            ..
        } = &doc.node(p).kind
        && ptag == "optgroup"
        && doc.get_attr(p, "disabled").is_some()
    {
        return true;
    }
    if matches!(tag, "button" | "input" | "select" | "textarea" | "fieldset") {
        let mut child = id;
        let mut cur = doc.node(id).parent;
        while let Some(anc) = cur {
            if let NodeKind::Element {
                tag: anc_tag,
                ns: Namespace::Html,
                ..
            } = &doc.node(anc).kind
                && anc_tag == "fieldset"
                && doc.get_attr(anc, "disabled").is_some()
            {
                let first_legend = doc.node(anc).children.iter().copied().find(|&c| {
                    matches!(
                        &doc.node(c).kind,
                        NodeKind::Element {
                            tag: ctag,
                            ns: Namespace::Html,
                            ..
                        } if ctag == "legend"
                    )
                });
                if first_legend != Some(child) {
                    return true;
                }
            }
            child = anc;
            cur = doc.node(anc).parent;
        }
    }
    false
}

fn is_element_checked(doc: &LazyHtmlDoc, id: NodeId, tag: &str, ns: Namespace) -> bool {
    if ns != Namespace::Html {
        return false;
    }
    match tag {
        "input" => {
            doc.get_attr(id, "checked").is_some()
                && doc.get_attr(id, "type").is_some_and(|t| {
                    t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio")
                })
        }
        "option" => doc.get_attr(id, "selected").is_some(),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// CSS Selector Parser
// ---------------------------------------------------------------------------

const MAX_SELECTOR_DEPTH: usize = 32;
const MAX_CHAIN_LEN: usize = 64;

struct Cursor<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
    in_has: bool,
}

impl<'a> Cursor<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
            in_has: false,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn peek_byte(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        let bytes = self.src.as_bytes();
        loop {
            while self.pos < bytes.len()
                && matches!(bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')
            {
                self.pos += 1;
            }
            if bytes[self.pos..].starts_with(b"/*") {
                if let Some(end) = self.src[self.pos + 2..].find("*/") {
                    self.pos += 2 + end + 2;
                    continue;
                } else {
                    self.pos = bytes.len();
                }
            }
            break;
        }
        self.pos > start
    }

    fn parse_selector_list(&mut self, allow_relative: bool) -> Result<SelectorList, ()> {
        let mut selectors = Vec::new();
        loop {
            self.skip_ws();
            selectors.push(self.parse_complex_selector(allow_relative)?);
            self.skip_ws();
            if self.peek_byte() == Some(b',') {
                self.pos += 1;
            } else {
                break;
            }
        }
        if selectors.is_empty() {
            return Err(());
        }
        Ok(SelectorList { selectors })
    }

    fn parse_complex_selector(&mut self, allow_relative: bool) -> Result<ComplexSelector, ()> {
        self.skip_ws();
        let leading = if allow_relative {
            self.try_take_explicit_combinator()
        } else {
            None
        };
        if leading.is_some() {
            self.skip_ws();
        }
        let first = self.parse_compound_selector()?;
        let mut chain = vec![(None, first)];

        loop {
            let had_ws = self.skip_ws();
            if self.is_eof() || matches!(self.peek_byte(), Some(b',' | b')')) {
                break;
            }
            let comb = if let Some(explicit) = self.try_take_explicit_combinator() {
                self.skip_ws();
                explicit
            } else if had_ws {
                Combinator::Descendant
            } else {
                return Err(());
            };
            let next = self.parse_compound_selector()?;
            if chain.len() >= MAX_CHAIN_LEN {
                return Err(());
            }
            chain.push((Some(comb), next));
        }

        Ok(ComplexSelector { leading, chain })
    }

    fn try_take_explicit_combinator(&mut self) -> Option<Combinator> {
        let comb = match self.peek_byte()? {
            b'>' => Combinator::Child,
            b'+' => Combinator::NextSibling,
            b'~' => Combinator::SubsequentSibling,
            _ => return None,
        };
        self.pos += 1;
        Some(comb)
    }

    fn parse_compound_selector(&mut self) -> Result<CompoundSelector, ()> {
        let mut parts = Vec::new();

        if self.peek_byte() == Some(b'*') {
            self.pos += 1;
            parts.push(SimpleSelector::Universal);
        } else if self.starts_ident() {
            let tag = self.parse_css_ident()?;
            parts.push(SimpleSelector::Type(tag));
        }

        loop {
            match self.peek_byte() {
                Some(b'#') => {
                    self.pos += 1;
                    let id = self.parse_css_ident()?;
                    parts.push(SimpleSelector::Id(id));
                }
                Some(b'.') => {
                    self.pos += 1;
                    let cls = self.parse_css_ident()?;
                    parts.push(SimpleSelector::Class(cls));
                }
                Some(b'[') => {
                    parts.push(self.parse_attr_selector()?);
                }
                Some(b':') => {
                    parts.push(self.parse_pseudo_class()?);
                }
                _ => break,
            }
        }

        if parts.is_empty() {
            return Err(());
        }
        Ok(CompoundSelector { parts })
    }

    fn parse_attr_selector(&mut self) -> Result<SimpleSelector, ()> {
        if self.peek_byte() != Some(b'[') {
            return Err(());
        }
        self.pos += 1;
        self.skip_ws();
        let name = self.parse_css_ident()?;
        self.skip_ws();

        if self.peek_byte() == Some(b']') {
            self.pos += 1;
            return Ok(SimpleSelector::Attribute {
                name,
                op: AttrOp::Exists,
                value: String::new(),
                case_mode: CaseMode::Default,
            });
        }

        let op = match self.peek_byte() {
            Some(b'=') => {
                self.pos += 1;
                AttrOp::Equals
            }
            Some(prefix @ (b'~' | b'|' | b'^' | b'$' | b'*')) => {
                self.pos += 1;
                if self.peek_byte() != Some(b'=') {
                    return Err(());
                }
                self.pos += 1;
                match prefix {
                    b'~' => AttrOp::IncludesWord,
                    b'|' => AttrOp::DashPrefix,
                    b'^' => AttrOp::StartsWith,
                    b'$' => AttrOp::EndsWith,
                    b'*' => AttrOp::Contains,
                    _ => unreachable!(),
                }
            }
            _ => return Err(()),
        };

        self.skip_ws();
        let value = match self.peek_byte() {
            Some(b'"' | b'\'') => self.parse_css_string()?,
            _ => self.parse_css_ident()?,
        };
        self.skip_ws();

        let case_mode = match self.peek_byte() {
            Some(b'i' | b'I') => {
                self.pos += 1;
                self.skip_ws();
                CaseMode::AsciiInsensitive
            }
            Some(b's' | b'S') => {
                self.pos += 1;
                self.skip_ws();
                CaseMode::Sensitive
            }
            _ => CaseMode::Default,
        };

        if self.peek_byte() != Some(b']') {
            return Err(());
        }
        self.pos += 1;

        Ok(SimpleSelector::Attribute {
            name,
            op,
            value,
            case_mode,
        })
    }

    fn parse_pseudo_class(&mut self) -> Result<SimpleSelector, ()> {
        if self.peek_byte() != Some(b':') {
            return Err(());
        }
        self.pos += 1;
        // Reject `::` pseudo-elements as invalid selectors, matching Lexbor query/filter rules.
        if self.peek_byte() == Some(b':') {
            return Err(());
        }
        let name = self.parse_css_ident()?.to_ascii_lowercase();

        if self.peek_byte() != Some(b'(') {
            return match name.as_str() {
                "first-child" => Ok(SimpleSelector::NthChild {
                    formula: NthFormula { step: 0, offset: 1 },
                    from_end: false,
                    of_type: false,
                    filter: None,
                }),
                "last-child" => Ok(SimpleSelector::NthChild {
                    formula: NthFormula { step: 0, offset: 1 },
                    from_end: true,
                    of_type: false,
                    filter: None,
                }),
                "only-child" => Ok(SimpleSelector::OnlyChild { of_type: false }),
                "first-of-type" => Ok(SimpleSelector::NthChild {
                    formula: NthFormula { step: 0, offset: 1 },
                    from_end: false,
                    of_type: true,
                    filter: None,
                }),
                "last-of-type" => Ok(SimpleSelector::NthChild {
                    formula: NthFormula { step: 0, offset: 1 },
                    from_end: true,
                    of_type: true,
                    filter: None,
                }),
                "only-of-type" => Ok(SimpleSelector::OnlyChild { of_type: true }),
                "empty" => Ok(SimpleSelector::Empty),
                "root" => Ok(SimpleSelector::Root),
                "disabled" => Ok(SimpleSelector::Disabled),
                "enabled" => Ok(SimpleSelector::Enabled),
                "checked" => Ok(SimpleSelector::Checked),
                "selected" => Ok(SimpleSelector::Selected),
                "required" => Ok(SimpleSelector::Required),
                "optional" => Ok(SimpleSelector::Optional),
                "any-link" | "link" => Ok(SimpleSelector::AnyLink),
                _ => Err(()),
            };
        }

        self.pos += 1; // consume `(`
        if self.depth >= MAX_SELECTOR_DEPTH {
            return Err(());
        }
        let sel = match name.as_str() {
            "not" => {
                self.depth += 1;
                let inner = self.parse_selector_list(false);
                self.depth -= 1;
                SimpleSelector::Not(inner?)
            }
            "is" | "where" => {
                self.depth += 1;
                let inner = self.parse_selector_list(false);
                self.depth -= 1;
                SimpleSelector::Is(inner?)
            }
            "has" => {
                if self.in_has {
                    return Err(());
                }
                self.depth += 1;
                self.in_has = true;
                let inner = self.parse_selector_list(true);
                self.in_has = false;
                self.depth -= 1;
                SimpleSelector::Has(inner?)
            }
            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                let from_end = name.contains("last");
                let of_type = name.contains("of-type");
                self.depth += 1;
                let parsed = self.parse_nth_args(!of_type);
                self.depth -= 1;
                let (formula, filter) = parsed?;
                SimpleSelector::NthChild {
                    formula,
                    from_end,
                    of_type,
                    filter,
                }
            }
            "lexbor-contains" | "fl-contains" | "contains" => {
                self.skip_ws();
                let needle = match self.peek_byte() {
                    Some(b'"' | b'\'') => self.parse_css_string()?,
                    _ => self.parse_unquoted_func_arg()?,
                };
                self.skip_ws();
                let ascii_insensitive = if matches!(self.peek_byte(), Some(b'i' | b'I')) {
                    self.pos += 1;
                    true
                } else {
                    false
                };
                SimpleSelector::TextContains {
                    needle,
                    ascii_insensitive,
                }
            }
            _ => return Err(()),
        };

        self.skip_ws();
        if self.peek_byte() != Some(b')') {
            return Err(());
        }
        self.pos += 1;
        Ok(sel)
    }

    fn parse_nth_args(
        &mut self,
        allow_of_clause: bool,
    ) -> Result<(NthFormula, Option<SelectorList>), ()> {
        // Scan up to matching `)` or `of <ws>` at paren-depth 0 to parse An+B cleanly.
        self.skip_ws();
        let start = self.pos;
        let bytes = self.src.as_bytes();
        let mut scan = start;
        let mut of_split = None;
        while scan < bytes.len() && bytes[scan] != b')' {
            if allow_of_clause
                && scan > start
                && bytes[scan - 1].is_ascii_whitespace()
                && bytes[scan..]
                    .get(..2)
                    .is_some_and(|s| s.eq_ignore_ascii_case(b"of"))
                && bytes.get(scan + 2).is_some_and(|&b| {
                    b.is_ascii_whitespace()
                        || matches!(b, b'.' | b'#' | b'[' | b':' | b'*')
                        || bytes[scan + 2..].starts_with(b"/*")
                })
            {
                of_split = Some(scan);
                break;
            }
            scan += 1;
        }

        let formula_raw = std::str::from_utf8(&bytes[start..scan])
            .map_err(|_| ())?
            .trim();
        let formula = parse_an_plus_b(formula_raw)?;

        if let Some(of_pos) = of_split {
            self.pos = of_pos + 2;
            self.skip_ws();
            let filter = self.parse_selector_list(false)?;
            Ok((formula, Some(filter)))
        } else {
            self.pos = scan;
            Ok((formula, None))
        }
    }

    fn starts_ident(&self) -> bool {
        let bytes = &self.src.as_bytes()[self.pos..];
        match bytes.first().copied() {
            Some(b'\\') => bytes.len() > 1,
            Some(b'-') => match bytes.get(1).copied() {
                Some(b'-' | b'\\' | b'_') => true,
                Some(b) => b.is_ascii_alphabetic() || b >= 0x80,
                None => false,
            },
            Some(b'_') => true,
            Some(b) => b.is_ascii_alphabetic() || b >= 0x80,
            None => false,
        }
    }

    fn parse_css_ident(&mut self) -> Result<String, ()> {
        if !self.starts_ident() {
            return Err(());
        }
        let mut out = String::new();
        while !self.is_eof() {
            let b = self.src.as_bytes()[self.pos];
            if b == b'\\' {
                self.pos += 1;
                out.push(self.consume_css_escape()?);
            } else if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80 {
                let ch = self.src[self.pos..].chars().next().ok_or(())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        if out.is_empty() {
            return Err(());
        }
        Ok(out)
    }

    fn parse_css_string(&mut self) -> Result<String, ()> {
        let quote = self.peek_byte().ok_or(())?;
        if quote != b'"' && quote != b'\'' {
            return Err(());
        }
        self.pos += 1;
        let mut out = String::new();
        while !self.is_eof() {
            let b = self.src.as_bytes()[self.pos];
            if b == quote {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\n' || b == b'\r' {
                return Err(());
            }
            if b == b'\\' {
                self.pos += 1;
                if self.is_eof() {
                    return Err(());
                }
                if self.src.as_bytes()[self.pos] == b'\r' {
                    self.pos += 1;
                    if self.peek_byte() == Some(b'\n') {
                        self.pos += 1;
                    }
                    continue;
                }
                if self.src.as_bytes()[self.pos] == b'\n' {
                    self.pos += 1;
                    continue;
                }
                out.push(self.consume_css_escape()?);
            } else {
                let ch = self.src[self.pos..].chars().next().ok_or(())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(())
    }

    fn parse_unquoted_func_arg(&mut self) -> Result<String, ()> {
        let mut out = String::new();
        while !self.is_eof() {
            let b = self.src.as_bytes()[self.pos];
            if b == b')' {
                break;
            }
            if b == b'\\' {
                self.pos += 1;
                out.push(self.consume_css_escape()?);
            } else {
                let ch = self.src[self.pos..].chars().next().ok_or(())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        let trimmed = out.trim().to_owned();
        if trimmed.is_empty() {
            return Err(());
        }
        Ok(trimmed)
    }

    fn consume_css_escape(&mut self) -> Result<char, ()> {
        if self.is_eof() {
            return Err(());
        }
        let bytes = self.src.as_bytes();
        if bytes[self.pos].is_ascii_hexdigit() {
            let hex_start = self.pos;
            let mut count = 0usize;
            while self.pos < bytes.len() && bytes[self.pos].is_ascii_hexdigit() && count < 6 {
                self.pos += 1;
                count += 1;
            }
            // CSS escape swallows a single trailing whitespace character (`\r\n` counts as one).
            if self.pos < bytes.len() {
                if bytes[self.pos] == b'\r' {
                    self.pos += 1;
                    if self.peek_byte() == Some(b'\n') {
                        self.pos += 1;
                    }
                } else if matches!(bytes[self.pos], b' ' | b'\t' | b'\n' | b'\x0C') {
                    self.pos += 1;
                }
            }
            let cp =
                u32::from_str_radix(&self.src[hex_start..hex_start + count], 16).map_err(|_| ())?;
            if cp == 0 || (0xD800..=0xDFFF).contains(&cp) || cp > 0x10_FFFF {
                return Ok('\u{FFFD}');
            }
            char::from_u32(cp).ok_or(())
        } else {
            let ch = self.src[self.pos..].chars().next().ok_or(())?;
            self.pos += ch.len_utf8();
            Ok(if ch == '\0' { '\u{FFFD}' } else { ch })
        }
    }
}

fn parse_an_plus_b(raw: &str) -> Result<NthFormula, ()> {
    if raw.is_empty() {
        return Err(());
    }
    if raw.eq_ignore_ascii_case("odd") {
        return Ok(NthFormula { step: 2, offset: 1 });
    }
    if raw.eq_ignore_ascii_case("even") {
        return Ok(NthFormula { step: 2, offset: 0 });
    }
    let compact: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    // Make sure whitespace wasn't inside digits or between sign and digits illegally (`+ 2` is invalid, `2n + 1` is valid).
    let lower = compact.to_ascii_lowercase();
    if let Some(n_pos) = lower.find('n') {
        // Verify no whitespace before `n` (`2 n` is invalid in CSS An+B).
        let orig_n = raw.find(['n', 'N']).ok_or(())?;
        let before_n = &raw[..orig_n];
        if before_n.chars().any(|c| c.is_ascii_whitespace()) {
            return Err(());
        }
        let step_part = &lower[..n_pos];
        let step = match step_part {
            "" | "+" => 1,
            "-" => -1,
            digits => parse_signed_int_strict(digits)?,
        };
        let rest_orig = raw[orig_n + 1..].trim();
        let offset = if rest_orig.is_empty() {
            0
        } else {
            let sign = match rest_orig.as_bytes().first().copied() {
                Some(b'+') => "",
                Some(b'-') => "-",
                _ => return Err(()),
            };
            let mag_str = rest_orig[1..].trim();
            if mag_str.is_empty() || !mag_str.bytes().all(|b| b.is_ascii_digit()) {
                return Err(());
            }
            // Parse the signed value so `-9223372036854775808` fits.
            format!("{sign}{mag_str}").parse::<i64>().map_err(|_| ())?
        };
        Ok(NthFormula { step, offset })
    } else {
        if raw.chars().any(|c| c.is_ascii_whitespace()) {
            return Err(());
        }
        let offset = parse_signed_int_strict(&lower)?;
        Ok(NthFormula { step: 0, offset })
    }
}

fn parse_signed_int_strict(s: &str) -> Result<i64, ()> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    s.parse::<i64>().map_err(|_| ())
}
