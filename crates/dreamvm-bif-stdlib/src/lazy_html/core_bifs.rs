//! `CoreBifRegistration` entrypoints for `Elixir.LazyHTML.NIF`.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::bigint::to_i64_in_heap;
use dreamvm_core_heap::binary::{BinView, alloc_binary_raw, read_binary_any_offset};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::region::compute_flatmap_flags;
use dreamvm_core_word::{ATOM_FALSE, ATOM_TRUE, RawWord, TAG_CONS, TAG_TUPLE};

use super::parser::{LimitTracker, ParseLimits, parse_document_bytes, parse_fragment_bytes};
use super::selector::{MatchMemo, SelectorList};
use super::{Attr, LazyHtmlDoc, LazyHtmlResource, Namespace, NodeId, NodeKind, is_ascii_ws_only};

#[inline]
const fn ok_raw<'call>(raw: RawWord) -> BifRet<'call> {
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, raw))
}

#[inline]
fn is_elixir_nil(env: &CoreBifEnv<'_, '_, '_>, word: RawWord) -> bool {
    env.atom_str(word).as_deref() == Some("nil")
}

fn alloc_tuple(env: &mut CoreBifEnv<'_, '_, '_>, elems: &[RawWord]) -> RawWord {
    env.ctx.heap.alloc_tuple(elems)
}

fn alloc_cons(env: &mut CoreBifEnv<'_, '_, '_>, head: RawWord, tail: RawWord) -> RawWord {
    env.ctx.heap.alloc_cons(head, tail)
}

fn alloc_list(env: &mut CoreBifEnv<'_, '_, '_>, items: &[RawWord]) -> RawWord {
    let mut acc = RawWord::nil();
    for &item in items.iter().rev() {
        acc = alloc_cons(env, item, acc);
    }
    acc
}

fn alloc_utf8(env: &mut CoreBifEnv<'_, '_, '_>, s: &str) -> RawWord {
    alloc_binary_raw(&mut env.ctx.heap, s.as_bytes())
}

fn alloc_small_flatmap(
    env: &mut CoreBifEnv<'_, '_, '_>,
    pairs: &mut [(RawWord, RawWord)],
) -> Option<RawWord> {
    debug_assert!(pairs.len() <= MAX_FLATMAP_ARITY);
    pairs.sort_unstable_by_key(|(k, _)| k.0);
    let n = pairs.len();
    let mut keys = [RawWord::nil(); MAX_FLATMAP_ARITY];
    let mut vals = [RawWord::nil(); MAX_FLATMAP_ARITY];
    for (i, &(k, v)) in pairs.iter().enumerate() {
        keys[i] = k;
        vals[i] = v;
    }
    let flags = compute_flatmap_flags(&keys[..n]);
    let kt_w = alloc_flatmap_keys(&mut env.ctx.heap, &keys[..n]);
    alloc_flatmap_with_descriptor_raw(&mut env.ctx.heap, flags, kt_w, &vals[..n]).ok()
}

fn raise_elixir_exception<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    struct_name: &str,
    message: &str,
) -> BifRet<'call> {
    let k_struct = RawWord::atom(env.meta.atoms.intern("__struct__"));
    let k_exc = RawWord::atom(env.meta.atoms.intern("__exception__"));
    let k_msg = RawWord::atom(env.meta.atoms.intern("message"));
    let v_struct = RawWord::atom(env.meta.atoms.intern(struct_name));
    let v_msg = alloc_utf8(env, message);
    let mut pairs = [
        (k_struct, v_struct),
        (k_exc, RawWord::atom(ATOM_TRUE)),
        (k_msg, v_msg),
    ];
    let Some(exc_map) = alloc_small_flatmap(env, &mut pairs) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    raise_cold_raw(ExcClass::Error, exc_map)
}

fn alloc_lazy_html_struct<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    resource: LazyHtmlResource,
) -> BifRet<'call> {
    let ref_word = env.alloc_resource(resource);
    let k_struct = RawWord::atom(env.meta.atoms.intern("__struct__"));
    let k_res = RawWord::atom(env.meta.atoms.intern("resource"));
    let v_struct = RawWord::atom(env.meta.atoms.intern("Elixir.LazyHTML"));
    let mut pairs = [(k_struct, v_struct), (k_res, ref_word)];
    match alloc_small_flatmap(env, &mut pairs) {
        Some(map) => ok_raw(map),
        None => BifRet::err(BifErr::SystemLimit),
    }
}

fn alloc_lazy_html_struct_word(
    env: &mut CoreBifEnv<'_, '_, '_>,
    resource: LazyHtmlResource,
) -> Option<RawWord> {
    let ref_word = env.alloc_resource(resource);
    let k_struct = RawWord::atom(env.meta.atoms.intern("__struct__"));
    let k_res = RawWord::atom(env.meta.atoms.intern("resource"));
    let v_struct = RawWord::atom(env.meta.atoms.intern("Elixir.LazyHTML"));
    let mut pairs = [(k_struct, v_struct), (k_res, ref_word)];
    alloc_small_flatmap(env, &mut pairs)
}

fn decode_lazy_html(env: &CoreBifEnv<'_, '_, '_>, word: RawWord) -> Option<Arc<LazyHtmlResource>> {
    let mut is_lazy_struct = false;
    let mut res_word = None;
    env.try_for_each_map_entry::<()>(word, |k, v| {
        if let Some(k_str) = env.atom_str(k) {
            match k_str.as_str() {
                "__struct__" => {
                    is_lazy_struct = env.atom_str(v).as_deref() == Some("Elixir.LazyHTML");
                }
                "resource" => {
                    res_word = Some(v);
                }
                _ => {}
            }
        }
        Ok(true)
    })
    .ok()??;
    if !is_lazy_struct {
        return None;
    }
    env.get_resource_arc::<LazyHtmlResource>(res_word?)
        .map(|r| Arc::clone(r.as_arc()))
}

fn with_binary_bytes<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    word: RawWord,
    f: impl FnOnce(&[u8]) -> R,
) -> Option<R> {
    let read = env.turn_read();
    let view = read_binary_any_offset(&read, read.brand(word))?;
    Some(f(view.as_slice()))
}

fn decode_utf8_cow(bytes: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

fn decode_binary_string(env: &CoreBifEnv<'_, '_, '_>, word: RawWord) -> Option<String> {
    let read = env.turn_read();
    Some(match read_binary_any_offset(&read, read.brand(word))? {
        BinView::Owned(v) => match String::from_utf8(v) {
            Ok(s) => s,
            Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
        },
        other => decode_utf8_cow(other.as_slice()).into_owned(),
    })
}

fn decode_bool(word: RawWord) -> Option<bool> {
    if word == RawWord::atom(ATOM_TRUE) {
        Some(true)
    } else if word == RawWord::atom(ATOM_FALSE) {
        Some(false)
    } else {
        None
    }
}

fn decode_opt_usize(env: &CoreBifEnv<'_, '_, '_>, word: RawWord) -> Option<Option<usize>> {
    if is_elixir_nil(env, word) {
        return Some(None);
    }
    let n = to_i64_in_heap(&env.ctx.heap, word)?;
    usize::try_from(n).ok().map(Some)
}

fn decode_opt_u64(env: &CoreBifEnv<'_, '_, '_>, word: RawWord) -> Option<Option<u64>> {
    if is_elixir_nil(env, word) {
        return Some(None);
    }
    let n = to_i64_in_heap(&env.ctx.heap, word)?;
    u64::try_from(n).ok().map(Some)
}

fn parse_limits_from_args(
    env: &CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
) -> Option<ParseLimits> {
    Some(ParseLimits {
        max_depth: decode_opt_usize(env, args[1].raw(BIF_RAW))?,
        max_memory: decode_opt_usize(env, args[2].raw(BIF_RAW))?,
        max_attributes: decode_opt_usize(env, args[3].raw(BIF_RAW))?,
        max_nodes: None,
        timeout_ms: decode_opt_u64(env, args[4].raw(BIF_RAW))?,
    })
}

fn cbif_from_document_5<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 5 {
        return BifRet::err(BifErr::BadArity);
    }
    let Some(limits) = parse_limits_from_args(env, args) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((input_len, parsed)) = with_binary_bytes(env, args[0].raw(BIF_RAW), |bytes| {
        (bytes.len(), parse_document_bytes(bytes, limits))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    env.ctx.charge_bytes(input_len);
    match parsed {
        Ok((doc, roots)) => {
            env.ctx.charge_items(doc.nodes.len());
            alloc_lazy_html_struct(
                env,
                LazyHtmlResource {
                    doc: Arc::new(doc),
                    roots,
                    from_selector: false,
                },
            )
        }
        Err(msg) => raise_elixir_exception(env, "Elixir.RuntimeError", &msg),
    }
}

fn cbif_from_fragment_5<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 5 {
        return BifRet::err(BifErr::BadArity);
    }
    let Some(limits) = parse_limits_from_args(env, args) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((input_len, parsed)) = with_binary_bytes(env, args[0].raw(BIF_RAW), |bytes| {
        (bytes.len(), parse_fragment_bytes(bytes, limits))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    env.ctx.charge_bytes(input_len);
    match parsed {
        Ok((doc, roots)) => {
            env.ctx.charge_items(doc.nodes.len());
            alloc_lazy_html_struct(
                env,
                LazyHtmlResource {
                    doc: Arc::new(doc),
                    roots,
                    from_selector: false,
                },
            )
        }
        Err(msg) => raise_elixir_exception(env, "Elixir.RuntimeError", &msg),
    }
}

fn cbif_to_html_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val, skip_ws_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(lh), Some(skip_ws)) = (
        decode_lazy_html(env, lh_val.raw(BIF_RAW)),
        decode_bool(skip_ws_val.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let html = lh.doc.serialize_html(&lh.roots, skip_ws);
    env.ctx.charge_items(lh.roots.len());
    env.ctx.charge_bytes(html.len());
    ok_raw(alloc_utf8(env, &html))
}

fn encode_node_to_tree(
    env: &mut CoreBifEnv<'_, '_, '_>,
    doc: &LazyHtmlDoc,
    start: NodeId,
    sort_attrs: bool,
    skip_ws: bool,
    out_top: &mut Vec<RawWord>,
    visited: &mut usize,
) {
    struct Frame {
        tag_word: RawWord,
        attrs_word: RawWord,
        remaining: Vec<NodeId>,
        idx: usize,
        built_children: Vec<RawWord>,
    }

    let mut stack: Vec<Frame> = Vec::new();
    let mut current = Some(start);

    loop {
        if let Some(id) = current.take() {
            *visited = visited.saturating_add(1);
            match &doc.node(id).kind {
                NodeKind::Text(text) => {
                    if !(skip_ws && is_ascii_ws_only(text)) {
                        let w = alloc_utf8(env, text);
                        match stack.last_mut() {
                            Some(f) => f.built_children.push(w),
                            None => out_top.push(w),
                        }
                    }
                }
                NodeKind::Comment(comment) => {
                    let c_atom = RawWord::atom(env.meta.atoms.intern("comment"));
                    let c_bin = alloc_utf8(env, comment);
                    let w = alloc_tuple(env, &[c_atom, c_bin]);
                    match stack.last_mut() {
                        Some(f) => f.built_children.push(w),
                        None => out_top.push(w),
                    }
                }
                NodeKind::Element { tag, attrs, .. } => {
                    let tag_word = alloc_utf8(env, tag);
                    let attrs_word = encode_attrs_list(env, attrs, sort_attrs);
                    let children = doc.template_aware_children(id);
                    if children.is_empty() {
                        let elem_w = alloc_tuple(env, &[tag_word, attrs_word, RawWord::nil()]);
                        match stack.last_mut() {
                            Some(f) => f.built_children.push(elem_w),
                            None => out_top.push(elem_w),
                        }
                    } else {
                        let next = children[0];
                        stack.push(Frame {
                            tag_word,
                            attrs_word,
                            remaining: children.to_vec(),
                            idx: 1,
                            built_children: Vec::with_capacity(children.len()),
                        });
                        current = Some(next);
                        continue;
                    }
                }
                NodeKind::Document | NodeKind::DocumentFragment | NodeKind::Doctype => {}
            }
        }

        while let Some(top) = stack.last_mut() {
            if top.idx < top.remaining.len() {
                let next = top.remaining[top.idx];
                top.idx += 1;
                current = Some(next);
                break;
            }
            let finished = stack.pop().expect("non-empty stack");
            let children_list = alloc_list(env, &finished.built_children);
            let elem_w = alloc_tuple(
                env,
                &[finished.tag_word, finished.attrs_word, children_list],
            );
            match stack.last_mut() {
                Some(parent) => parent.built_children.push(elem_w),
                None => out_top.push(elem_w),
            }
        }

        if current.is_none() && stack.is_empty() {
            break;
        }
    }
}

fn encode_attrs_list(env: &mut CoreBifEnv<'_, '_, '_>, attrs: &[Attr], sort: bool) -> RawWord {
    if attrs.is_empty() {
        return RawWord::nil();
    }
    let mut indices: Vec<usize> = (0..attrs.len()).collect();
    if sort {
        indices.sort_by(|&a, &b| attrs[a].name.cmp(&attrs[b].name));
    }
    let mut acc = RawWord::nil();
    for &i in indices.iter().rev() {
        let k = alloc_utf8(env, &attrs[i].name);
        let v = alloc_utf8(env, &attrs[i].value);
        let pair = alloc_tuple(env, &[k, v]);
        acc = alloc_cons(env, pair, acc);
    }
    acc
}

fn cbif_to_tree_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val, sort_val, skip_ws_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(lh), Some(sort_attrs), Some(skip_ws)) = (
        decode_lazy_html(env, lh_val.raw(BIF_RAW)),
        decode_bool(sort_val.raw(BIF_RAW)),
        decode_bool(skip_ws_val.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut top = Vec::with_capacity(lh.roots.len());
    let mut visited = 0usize;
    for &root in &lh.roots {
        encode_node_to_tree(
            env,
            &lh.doc,
            root,
            sort_attrs,
            skip_ws,
            &mut top,
            &mut visited,
        );
    }
    env.ctx.charge_items(visited);
    ok_raw(alloc_list(env, &top))
}

const FROM_TREE_MAX_DEPTH: usize = 4_096;
const FROM_TREE_MAX_NODES: usize = 1_000_000;
const FROM_TREE_MAX_MEMORY: usize = 128 * 1024 * 1024;
const FROM_TREE_MAX_ATTRS: usize = 65_536;

enum FromTreeErr {
    BadArg,
    SystemLimit,
    UnexpectedAtom(String),
}

fn decode_tree_into_doc(
    env: &CoreBifEnv<'_, '_, '_>,
    top_list: RawWord,
    limits: ParseLimits,
) -> Result<(LazyHtmlDoc, Vec<NodeId>, usize), FromTreeErr> {
    struct Frame {
        parent: NodeId,
        cursor: RawWord,
        svg_ns: bool,
    }

    if !top_list.is_nil() && top_list.tag() != TAG_CONS {
        return Err(FromTreeErr::BadArg);
    }

    let mut tracker = LimitTracker::new(limits);
    tracker
        .add_memory(128)
        .map_err(|_| FromTreeErr::SystemLimit)?;

    let (mut doc, doc_root) = LazyHtmlDoc::new(false);
    let mut stack = vec![Frame {
        parent: doc_root,
        cursor: top_list,
        svg_ns: false,
    }];

    while let Some(frame) = stack.last_mut() {
        if frame.cursor.is_nil() {
            stack.pop();
            continue;
        }
        if frame.cursor.tag() != TAG_CONS {
            return Err(FromTreeErr::BadArg);
        }
        let (item, next_cursor) = {
            let read = env.turn_read();
            let (h, t) = read
                .as_cons(read.brand(frame.cursor))
                .ok_or(FromTreeErr::BadArg)?;
            (h.raw(), t.raw())
        };
        let parent = frame.parent;
        let mut in_svg = frame.svg_ns;
        frame.cursor = next_cursor;

        tracker.tick().map_err(|_| FromTreeErr::SystemLimit)?;

        if let Some(text) = decode_binary_string(env, item) {
            tracker.add_node().map_err(|_| FromTreeErr::SystemLimit)?;
            tracker
                .add_memory(48usize.saturating_add(text.len()))
                .map_err(|_| FromTreeErr::SystemLimit)?;
            let id = doc
                .try_alloc_node(NodeKind::Text(text))
                .map_err(|()| FromTreeErr::SystemLimit)?;
            doc.try_append_child(parent, id)
                .map_err(|()| FromTreeErr::SystemLimit)?;
            continue;
        }

        let (arity, e1, e2, e3) = {
            let read = env.turn_read();
            if item.tag() != TAG_TUPLE {
                return Err(FromTreeErr::BadArg);
            }
            let bw = read.brand(item);
            let arity = read.tuple_arity(bw).ok_or(FromTreeErr::BadArg)?;
            match arity {
                2 => (
                    2usize,
                    read.tuple_element_1based(bw, 1)
                        .ok_or(FromTreeErr::BadArg)?
                        .raw(),
                    read.tuple_element_1based(bw, 2)
                        .ok_or(FromTreeErr::BadArg)?
                        .raw(),
                    RawWord::nil(),
                ),
                3 => (
                    3usize,
                    read.tuple_element_1based(bw, 1)
                        .ok_or(FromTreeErr::BadArg)?
                        .raw(),
                    read.tuple_element_1based(bw, 2)
                        .ok_or(FromTreeErr::BadArg)?
                        .raw(),
                    read.tuple_element_1based(bw, 3)
                        .ok_or(FromTreeErr::BadArg)?
                        .raw(),
                ),
                _ => return Err(FromTreeErr::BadArg),
            }
        };

        match arity {
            2 => {
                let Some(atom_name) = env.atom_str(e1) else {
                    return Err(FromTreeErr::BadArg);
                };
                let Some(text) = decode_binary_string(env, e2) else {
                    return Err(FromTreeErr::BadArg);
                };
                if atom_name != "comment" {
                    return Err(FromTreeErr::UnexpectedAtom(atom_name));
                }
                tracker.add_node().map_err(|_| FromTreeErr::SystemLimit)?;
                tracker
                    .add_memory(48usize.saturating_add(text.len()))
                    .map_err(|_| FromTreeErr::SystemLimit)?;
                let id = doc
                    .try_alloc_node(NodeKind::Comment(text))
                    .map_err(|()| FromTreeErr::SystemLimit)?;
                doc.try_append_child(parent, id)
                    .map_err(|()| FromTreeErr::SystemLimit)?;
            }
            3 => {
                let raw_tag = decode_binary_string(env, e1).ok_or(FromTreeErr::BadArg)?;
                if !in_svg && raw_tag == "svg" {
                    in_svg = true;
                }
                let ns = if in_svg {
                    Namespace::Svg
                } else {
                    Namespace::Html
                };
                let tag = if ns == Namespace::Html {
                    raw_tag.to_ascii_lowercase()
                } else {
                    raw_tag
                };

                let mut attrs: Vec<Attr> = Vec::new();
                let mut attr_cur = e2;
                let mut attr_bytes = 0usize;
                while attr_cur.tag() == TAG_CONS {
                    let (pair_w, next_attr) = {
                        let read = env.turn_read();
                        let (h, t) = read
                            .as_cons(read.brand(attr_cur))
                            .ok_or(FromTreeErr::BadArg)?;
                        (h.raw(), t.raw())
                    };
                    attr_cur = next_attr;
                    let (k_w, v_w) = {
                        let read = env.turn_read();
                        if pair_w.tag() != TAG_TUPLE {
                            return Err(FromTreeErr::BadArg);
                        }
                        let bw = read.brand(pair_w);
                        if read.tuple_arity(bw) != Some(2) {
                            return Err(FromTreeErr::BadArg);
                        }
                        (
                            read.tuple_element_1based(bw, 1)
                                .ok_or(FromTreeErr::BadArg)?
                                .raw(),
                            read.tuple_element_1based(bw, 2)
                                .ok_or(FromTreeErr::BadArg)?
                                .raw(),
                        )
                    };
                    let raw_k = decode_binary_string(env, k_w).ok_or(FromTreeErr::BadArg)?;
                    let v = decode_binary_string(env, v_w).ok_or(FromTreeErr::BadArg)?;
                    let k = if ns == Namespace::Html {
                        raw_k.to_ascii_lowercase()
                    } else {
                        raw_k
                    };
                    if let Some(existing) = attrs.iter_mut().find(|a| a.name == k) {
                        attr_bytes = attr_bytes.saturating_add(v.len());
                        existing.value = v;
                    } else {
                        tracker
                            .check_tag_attrs(attrs.len().saturating_add(1))
                            .map_err(|_| FromTreeErr::SystemLimit)?;
                        attr_bytes = attr_bytes
                            .saturating_add(k.len())
                            .saturating_add(v.len())
                            .saturating_add(24);
                        attrs.try_reserve(1).map_err(|_| FromTreeErr::SystemLimit)?;
                        attrs.push(Attr { name: k, value: v });
                    }
                }
                if !attr_cur.is_nil() {
                    return Err(FromTreeErr::BadArg);
                }

                if !e3.is_nil() && e3.tag() != TAG_CONS {
                    return Err(FromTreeErr::BadArg);
                }

                tracker
                    .check_depth(stack.len())
                    .map_err(|_| FromTreeErr::SystemLimit)?;
                tracker.add_node().map_err(|_| FromTreeErr::SystemLimit)?;
                tracker
                    .add_memory(64usize.saturating_add(tag.len()).saturating_add(attr_bytes))
                    .map_err(|_| FromTreeErr::SystemLimit)?;

                let is_html_template = ns == Namespace::Html && tag == "template";
                let template_content = if is_html_template {
                    Some(
                        doc.try_alloc_node(NodeKind::DocumentFragment)
                            .map_err(|()| FromTreeErr::SystemLimit)?,
                    )
                } else {
                    None
                };
                let elem_id = doc
                    .try_alloc_node(NodeKind::Element {
                        tag,
                        ns,
                        attrs,
                        template_content,
                    })
                    .map_err(|()| FromTreeErr::SystemLimit)?;
                doc.try_append_child(parent, elem_id)
                    .map_err(|()| FromTreeErr::SystemLimit)?;

                let insert_target = template_content.unwrap_or(elem_id);
                if !e3.is_nil() {
                    tracker
                        .check_depth(stack.len().saturating_add(1))
                        .map_err(|_| FromTreeErr::SystemLimit)?;
                    stack.try_reserve(1).map_err(|_| FromTreeErr::SystemLimit)?;
                    stack.push(Frame {
                        parent: insert_target,
                        cursor: e3,
                        svg_ns: in_svg,
                    });
                }
            }
            _ => return Err(FromTreeErr::BadArg),
        }
    }

    doc.finalize_element_links();
    let roots = doc.node(doc_root).children.clone();
    let is_html_doc = roots.first().is_some_and(|&first| {
        matches!(
            &doc.node(first).kind,
            NodeKind::Element {
                tag,
                ns: Namespace::Html,
                ..
            } if tag == "html"
        )
    });
    doc.is_fragment = !is_html_doc;
    Ok((doc, roots, tracker.memory_used()))
}

fn cbif_from_tree_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tree_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let limits = ParseLimits {
        max_depth: Some(FROM_TREE_MAX_DEPTH),
        max_memory: Some(FROM_TREE_MAX_MEMORY),
        max_attributes: Some(FROM_TREE_MAX_ATTRS),
        max_nodes: Some(FROM_TREE_MAX_NODES),
        timeout_ms: None,
    };
    match decode_tree_into_doc(env, tree_val.raw(BIF_RAW), limits) {
        Ok((doc, roots, mem_bytes)) => {
            env.ctx.charge_items(doc.nodes.len());
            env.ctx.charge_bytes(mem_bytes);
            alloc_lazy_html_struct(
                env,
                LazyHtmlResource {
                    doc: Arc::new(doc),
                    roots,
                    from_selector: false,
                },
            )
        }
        Err(FromTreeErr::BadArg) => BifRet::err(BifErr::BadArg),
        Err(FromTreeErr::SystemLimit) => BifRet::err(BifErr::SystemLimit),
        Err(FromTreeErr::UnexpectedAtom(atom)) => raise_elixir_exception(
            env,
            "Elixir.ArgumentError",
            &format!("tuple contains unexpected atom: :{atom}"),
        ),
    }
}

fn cbif_query_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val, sel_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(lh), Some(sel_str)) = (
        decode_lazy_html(env, lh_val.raw(BIF_RAW)),
        decode_binary_string(env, sel_val.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(selectors) = SelectorList::parse(&sel_str) else {
        return raise_elixir_exception(
            env,
            "Elixir.ArgumentError",
            &format!("got invalid css selector: {sel_str}"),
        );
    };

    let mut memo = MatchMemo::default();
    let mut matched = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = Vec::new();
    let mut visited = 0usize;
    for &root in &lh.roots {
        stack.push(root);
        while let Some(id) = stack.pop() {
            visited = visited.saturating_add(1);
            if matches!(lh.doc.node(id).kind, NodeKind::Element { .. })
                && selectors.matches(&lh.doc, id, &mut memo)
                && seen.insert(id)
            {
                matched.push(id);
            }
            for &child in lh.doc.node(id).children.iter().rev() {
                stack.push(child);
            }
        }
    }
    env.ctx.charge_items(visited);

    alloc_lazy_html_struct(
        env,
        LazyHtmlResource {
            doc: Arc::clone(&lh.doc),
            roots: matched,
            from_selector: true,
        },
    )
}

fn cbif_filter_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val, sel_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(lh), Some(sel_str)) = (
        decode_lazy_html(env, lh_val.raw(BIF_RAW)),
        decode_binary_string(env, sel_val.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(selectors) = SelectorList::parse(&sel_str) else {
        return raise_elixir_exception(
            env,
            "Elixir.ArgumentError",
            &format!("got invalid css selector: {sel_str}"),
        );
    };

    let mut memo = MatchMemo::default();
    let matched: Vec<NodeId> = lh
        .roots
        .iter()
        .copied()
        .filter(|&id| {
            matches!(lh.doc.node(id).kind, NodeKind::Element { .. })
                && selectors.matches(&lh.doc, id, &mut memo)
        })
        .collect();
    env.ctx.charge_items(lh.roots.len());

    alloc_lazy_html_struct(
        env,
        LazyHtmlResource {
            doc: Arc::clone(&lh.doc),
            roots: matched,
            from_selector: true,
        },
    )
}

fn cbif_query_by_id_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val, id_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(lh), Some(target_id)) = (
        decode_lazy_html(env, lh_val.raw(BIF_RAW)),
        decode_binary_string(env, id_val.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };

    let mut matched = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = Vec::new();
    let mut visited = 0usize;
    for &root in &lh.roots {
        stack.push(root);
        while let Some(id) = stack.pop() {
            visited = visited.saturating_add(1);
            if lh.doc.get_attr(id, "id") == Some(target_id.as_str()) && seen.insert(id) {
                matched.push(id);
            }
            for &child in lh.doc.node(id).children.iter().rev() {
                stack.push(child);
            }
        }
    }
    env.ctx.charge_items(visited);

    alloc_lazy_html_struct(
        env,
        LazyHtmlResource {
            doc: Arc::clone(&lh.doc),
            roots: matched,
            from_selector: true,
        },
    )
}

fn cbif_child_nodes_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut children = Vec::new();
    for &root in &lh.roots {
        children.extend_from_slice(&lh.doc.node(root).children);
    }
    env.ctx
        .charge_items(lh.roots.len().saturating_add(children.len()));
    alloc_lazy_html_struct(
        env,
        LazyHtmlResource {
            doc: Arc::clone(&lh.doc),
            roots: children,
            from_selector: true,
        },
    )
}

fn cbif_parent_node_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut parents = Vec::new();
    let mut seen = HashSet::new();
    for &root in &lh.roots {
        if let Some(p) = lh.doc.node(root).parent
            && lh.doc.is_visible_element(p)
            && seen.insert(p)
        {
            parents.push(p);
        }
    }
    env.ctx.charge_items(lh.roots.len());
    alloc_lazy_html_struct(
        env,
        LazyHtmlResource {
            doc: Arc::clone(&lh.doc),
            roots: parents,
            from_selector: true,
        },
    )
}

fn cbif_nth_child_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut words = Vec::with_capacity(lh.roots.len());
    for &root in &lh.roots {
        if matches!(lh.doc.node(root).kind, NodeKind::Element { .. }) {
            let pos = lh.doc.nth_element_index(root) as i64;
            words.push(RawWord::small(pos));
        }
    }
    env.ctx.charge_items(lh.roots.len());
    ok_raw(alloc_list(env, &words))
}

fn cbif_css_path_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let paths = lh.doc.build_css_paths(&lh.roots);
    let total_bytes: usize = paths.iter().map(String::len).sum();
    let words: Vec<RawWord> = paths.iter().map(|p| alloc_utf8(env, p)).collect();
    env.ctx.charge_items(lh.roots.len());
    env.ctx.charge_bytes(total_bytes);
    ok_raw(alloc_list(env, &words))
}

fn cbif_text_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val, sep_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let sep = if is_elixir_nil(env, sep_val.raw(BIF_RAW)) {
        None
    } else if let Some(s) = decode_binary_string(env, sep_val.raw(BIF_RAW)) {
        Some(s)
    } else {
        return BifRet::err(BifErr::BadArg);
    };
    let text = lh.doc.collect_text(&lh.roots, sep.as_deref());
    env.ctx.charge_items(lh.roots.len());
    env.ctx.charge_bytes(text.len());
    ok_raw(alloc_utf8(env, &text))
}

fn cbif_attribute_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val, name_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(lh), Some(attr_name)) = (
        decode_lazy_html(env, lh_val.raw(BIF_RAW)),
        decode_binary_string(env, name_val.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut vals = Vec::new();
    let mut total_bytes = 0usize;
    for &root in &lh.roots {
        if let Some(val) = lh.doc.get_attr(root, &attr_name) {
            total_bytes = total_bytes.saturating_add(val.len());
            vals.push(alloc_utf8(env, val));
        }
    }
    env.ctx.charge_items(lh.roots.len());
    env.ctx.charge_bytes(total_bytes);
    ok_raw(alloc_list(env, &vals))
}

fn cbif_attributes_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut lists = Vec::new();
    let mut total_attrs = 0usize;
    for &root in &lh.roots {
        if let NodeKind::Element { attrs, .. } = &lh.doc.node(root).kind {
            total_attrs = total_attrs.saturating_add(attrs.len());
            lists.push(encode_attrs_list(env, attrs, false));
        }
    }
    env.ctx
        .charge_items(lh.roots.len().saturating_add(total_attrs));
    ok_raw(alloc_list(env, &lists))
}

fn cbif_tag_1<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut tags = Vec::new();
    for &root in &lh.roots {
        if let NodeKind::Element { tag, .. } = &lh.doc.node(root).kind {
            tags.push(alloc_utf8(env, tag));
        }
    }
    env.ctx.charge_items(lh.roots.len());
    ok_raw(alloc_list(env, &tags))
}

fn cbif_nodes_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut items = Vec::with_capacity(lh.roots.len());
    for &root in &lh.roots {
        let Some(w) = alloc_lazy_html_struct_word(
            env,
            LazyHtmlResource {
                doc: Arc::clone(&lh.doc),
                roots: vec![root],
                from_selector: true,
            },
        ) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        items.push(w);
    }
    env.ctx.charge_items(lh.roots.len());
    let list_w = alloc_list(env, &items);
    let from_sel_w = RawWord::atom(if lh.from_selector {
        ATOM_TRUE
    } else {
        ATOM_FALSE
    });
    ok_raw(alloc_tuple(env, &[list_w, from_sel_w]))
}

fn cbif_num_nodes_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    ok_raw(RawWord::small(lh.roots.len() as i64))
}

macro_rules! submit_lazy_html {
    ($name:literal, $arity:literal, $cost:literal, $func:ident) => {
        inventory::submit! {
            CoreBifRegistration {
                module: "Elixir.LazyHTML.NIF",
                function: $name,
                arity: $arity,
                base_cost: $cost,
                capability: None,
                is_public: true,
                wants_process: false,
                func: $func,
                reentrant: None,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($func)),
            }
        }
    };
}

submit_lazy_html!("from_document", 5, 20, cbif_from_document_5);
submit_lazy_html!("from_fragment", 5, 20, cbif_from_fragment_5);
submit_lazy_html!("to_html", 2, 10, cbif_to_html_2);
submit_lazy_html!("to_tree", 3, 10, cbif_to_tree_3);
submit_lazy_html!("from_tree", 1, 15, cbif_from_tree_1);
submit_lazy_html!("query", 2, 15, cbif_query_2);
submit_lazy_html!("filter", 2, 10, cbif_filter_2);
submit_lazy_html!("query_by_id", 2, 10, cbif_query_by_id_2);
submit_lazy_html!("child_nodes", 1, 5, cbif_child_nodes_1);
submit_lazy_html!("parent_node", 1, 5, cbif_parent_node_1);
submit_lazy_html!("nth_child", 1, 5, cbif_nth_child_1);
submit_lazy_html!("css_path", 1, 10, cbif_css_path_1);
submit_lazy_html!("text", 2, 10, cbif_text_2);
submit_lazy_html!("attribute", 2, 5, cbif_attribute_2);
submit_lazy_html!("attributes", 1, 5, cbif_attributes_1);
submit_lazy_html!("tag", 1, 5, cbif_tag_1);
submit_lazy_html!("nodes", 1, 5, cbif_nodes_1);
submit_lazy_html!("num_nodes", 1, 1, cbif_num_nodes_1);

/// Link anchor retaining all `Elixir.LazyHTML.NIF` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_from_document_5 as *const (),
        cbif_from_fragment_5 as *const (),
        cbif_to_html_2 as *const (),
        cbif_to_tree_3 as *const (),
        cbif_from_tree_1 as *const (),
        cbif_query_2 as *const (),
        cbif_filter_2 as *const (),
        cbif_query_by_id_2 as *const (),
        cbif_child_nodes_1 as *const (),
        cbif_parent_node_1 as *const (),
        cbif_nth_child_1 as *const (),
        cbif_css_path_1 as *const (),
        cbif_text_2 as *const (),
        cbif_attribute_2 as *const (),
        cbif_attributes_1 as *const (),
        cbif_tag_1 as *const (),
        cbif_nodes_1 as *const (),
        cbif_num_nodes_1 as *const (),
    ];
    core::hint::black_box(fns).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::AtomTable;

    /// A cell or tuple holding a spilled child must spill too: the young
    /// block does not own the overflow words the child's reference names.
    #[test]
    fn composite_with_a_spilled_child_is_spilled() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(256, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let spilled = env.ctx.heap.overflow_mut().alloc_float(1.5);
                assert!(spilled.as_overflow_ref().is_some());
                let tuple = alloc_tuple(&mut env, &[RawWord::small(1), spilled]);
                assert!(tuple.as_overflow_ref().is_some(), "tuple stayed in young");
                let cell = alloc_cons(&mut env, spilled, RawWord::nil());
                assert!(cell.as_overflow_ref().is_some(), "cons stayed in young");
                let plain = alloc_tuple(&mut env, &[RawWord::small(1)]);
                assert!(plain.as_overflow_ref().is_none());
            })
            .expect("bif ctx");
    }
}
