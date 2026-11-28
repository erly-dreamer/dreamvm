//! `CoreBifRegistration` entrypoints for `Elixir.LazyHTML.NIF`.

use std::collections::HashSet;
use std::sync::Arc;

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_heap::bigint::to_i64_in_heap;
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary_bytes_any_offset};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::region::compute_flatmap_flags;
use dreamvm_core_word::{ATOM_FALSE, ATOM_TRUE, RawWord, SPACE_YOUNG, TAG_CONS, TAG_TUPLE};

use super::parser::{ParseLimits, parse_document, parse_fragment};
use super::selector::SelectorList;
use super::{Attr, LazyHtmlDoc, LazyHtmlResource, Namespace, NodeId, NodeKind, is_ascii_ws_only};

#[inline]
const fn ok_raw<'call>(raw: RawWord) -> BifRet<'call> {
    BifRet::ok(BifVal::from_raw_unchecked_call(raw))
}

#[inline]
fn is_elixir_nil(env: &CoreBifEnv<'_, '_, '_>, word: RawWord) -> bool {
    env.atom_str(word).as_deref() == Some("nil")
}

fn alloc_tuple(env: &mut CoreBifEnv<'_, '_, '_>, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    let need = 1 + elems.len();
    let top = env.ctx.heap.young_top;
    if let Some(dst) = env.ctx.heap.young.get_mut(top..top + need) {
        dst[0] = RawWord::tuple_header(elems.len());
        dst[1..].copy_from_slice(elems);
        env.ctx.heap.young_top = top + need;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
    } else {
        env.ctx.heap.overflow_mut().alloc_tuple(elems)
    }
}

fn alloc_cons(env: &mut CoreBifEnv<'_, '_, '_>, head: RawWord, tail: RawWord) -> RawWord {
    let top = env.ctx.heap.young_top;
    if let Some(dst) = env.ctx.heap.young.get_mut(top..top + 2) {
        dst[0] = head;
        dst[1] = tail;
        env.ctx.heap.young_top = top + 2;
        RawWord::direct(TAG_CONS, SPACE_YOUNG, top)
    } else {
        env.ctx.heap.overflow_mut().alloc_cons(head, tail)
    }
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
    let k_struct = RawWord::atom(env.atoms.intern("__struct__"));
    let k_exc = RawWord::atom(env.atoms.intern("__exception__"));
    let k_msg = RawWord::atom(env.atoms.intern("message"));
    let v_struct = RawWord::atom(env.atoms.intern(struct_name));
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
    let k_struct = RawWord::atom(env.atoms.intern("__struct__"));
    let k_res = RawWord::atom(env.atoms.intern("resource"));
    let v_struct = RawWord::atom(env.atoms.intern("Elixir.LazyHTML"));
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
    let k_struct = RawWord::atom(env.atoms.intern("__struct__"));
    let k_res = RawWord::atom(env.atoms.intern("resource"));
    let v_struct = RawWord::atom(env.atoms.intern("Elixir.LazyHTML"));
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

fn decode_binary_bytes(env: &CoreBifEnv<'_, '_, '_>, word: RawWord) -> Option<Vec<u8>> {
    let read = env.turn_read();
    read_binary_bytes_any_offset(&read, read.brand(word))
}

fn decode_utf8_lossy_or_exact(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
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
    if args.len() == 1 {
        return Some(ParseLimits::default());
    }
    Some(ParseLimits {
        max_depth: decode_opt_usize(env, args[1].raw())?,
        max_memory: decode_opt_usize(env, args[2].raw())?,
        max_attributes: decode_opt_usize(env, args[3].raw())?,
        timeout_ms: decode_opt_u64(env, args[4].raw())?,
    })
}

fn cbif_from_document_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [html] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = decode_binary_bytes(env, html.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let input = decode_utf8_lossy_or_exact(&bytes);
    match parse_document(&input, ParseLimits::default()) {
        Ok((doc, roots)) => alloc_lazy_html_struct(
            env,
            LazyHtmlResource {
                doc: Arc::new(doc),
                roots,
                from_selector: false,
            },
        ),
        Err(msg) => raise_elixir_exception(env, "Elixir.RuntimeError", &msg),
    }
}

fn cbif_from_document_5<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 5 {
        return BifRet::err(BifErr::BadArity);
    }
    let (Some(bytes), Some(limits)) = (
        decode_binary_bytes(env, args[0].raw()),
        parse_limits_from_args(env, args),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let input = decode_utf8_lossy_or_exact(&bytes);
    match parse_document(&input, limits) {
        Ok((doc, roots)) => alloc_lazy_html_struct(
            env,
            LazyHtmlResource {
                doc: Arc::new(doc),
                roots,
                from_selector: false,
            },
        ),
        Err(msg) => raise_elixir_exception(env, "Elixir.RuntimeError", &msg),
    }
}

fn cbif_from_fragment_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [html] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = decode_binary_bytes(env, html.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let input = decode_utf8_lossy_or_exact(&bytes);
    match parse_fragment(&input, ParseLimits::default()) {
        Ok((doc, roots)) => alloc_lazy_html_struct(
            env,
            LazyHtmlResource {
                doc: Arc::new(doc),
                roots,
                from_selector: false,
            },
        ),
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
    let (Some(bytes), Some(limits)) = (
        decode_binary_bytes(env, args[0].raw()),
        parse_limits_from_args(env, args),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let input = decode_utf8_lossy_or_exact(&bytes);
    match parse_fragment(&input, limits) {
        Ok((doc, roots)) => alloc_lazy_html_struct(
            env,
            LazyHtmlResource {
                doc: Arc::new(doc),
                roots,
                from_selector: false,
            },
        ),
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
        decode_lazy_html(env, lh_val.raw()),
        decode_bool(skip_ws_val.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let html = lh.doc.serialize_html(&lh.roots, skip_ws);
    ok_raw(alloc_utf8(env, &html))
}

fn encode_node_to_tree(
    env: &mut CoreBifEnv<'_, '_, '_>,
    doc: &LazyHtmlDoc,
    start: NodeId,
    sort_attrs: bool,
    skip_ws: bool,
    out_top: &mut Vec<RawWord>,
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
                    let c_atom = RawWord::atom(env.atoms.intern("comment"));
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
        decode_lazy_html(env, lh_val.raw()),
        decode_bool(sort_val.raw()),
        decode_bool(skip_ws_val.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut top = Vec::with_capacity(lh.roots.len());
    for &root in &lh.roots {
        encode_node_to_tree(env, &lh.doc, root, sort_attrs, skip_ws, &mut top);
    }
    ok_raw(alloc_list(env, &top))
}

enum FromTreeErr {
    BadArg,
    UnexpectedAtom(String),
}

fn unpack_proper_list(env: &CoreBifEnv<'_, '_, '_>, mut cur: RawWord) -> Option<Vec<RawWord>> {
    let read = env.turn_read();
    let mut out = Vec::new();
    while cur.tag() == TAG_CONS {
        let (h, t) = read.as_cons(read.brand(cur))?;
        out.push(h.raw());
        cur = t.raw();
    }
    cur.is_nil().then_some(out)
}

fn decode_tree_into_doc(
    env: &CoreBifEnv<'_, '_, '_>,
    top_items: Vec<RawWord>,
) -> Result<(LazyHtmlDoc, Vec<NodeId>), FromTreeErr> {
    struct Frame {
        parent: NodeId,
        items: Vec<RawWord>,
        idx: usize,
        svg_ns: bool,
    }

    let (mut doc, doc_root) = LazyHtmlDoc::new(false);
    let mut stack = vec![Frame {
        parent: doc_root,
        items: top_items,
        idx: 0,
        svg_ns: false,
    }];

    while let Some(frame) = stack.last_mut() {
        if frame.idx >= frame.items.len() {
            stack.pop();
            continue;
        }
        let item = frame.items[frame.idx];
        let parent = frame.parent;
        let mut in_svg = frame.svg_ns;
        frame.idx += 1;

        if let Some(bytes) = decode_binary_bytes(env, item) {
            let text = decode_utf8_lossy_or_exact(&bytes);
            let id = doc.alloc_node(NodeKind::Text(text));
            doc.append_child(parent, id);
            continue;
        }

        let tuple_elems: Option<Vec<RawWord>> = {
            let read = env.turn_read();
            if item.tag() == TAG_TUPLE {
                let bw = read.brand(item);
                let arity = read.tuple_arity(bw).ok_or(FromTreeErr::BadArg)?;
                let mut elems = Vec::with_capacity(arity);
                for pos in 1..=arity {
                    elems.push(
                        read.tuple_element_1based(bw, pos)
                            .ok_or(FromTreeErr::BadArg)?
                            .raw(),
                    );
                }
                Some(elems)
            } else {
                None
            }
        };

        let Some(elems) = tuple_elems else {
            return Err(FromTreeErr::BadArg);
        };

        match elems.as_slice() {
            [atom_w, bin_w] => {
                let Some(atom_name) = env.atom_str(*atom_w) else {
                    return Err(FromTreeErr::BadArg);
                };
                let Some(comment_bytes) = decode_binary_bytes(env, *bin_w) else {
                    return Err(FromTreeErr::BadArg);
                };
                if atom_name != "comment" {
                    return Err(FromTreeErr::UnexpectedAtom(atom_name));
                }
                let text = decode_utf8_lossy_or_exact(&comment_bytes);
                let id = doc.alloc_node(NodeKind::Comment(text));
                doc.append_child(parent, id);
            }
            [tag_w, attrs_w, children_w] => {
                let tag_bytes = decode_binary_bytes(env, *tag_w).ok_or(FromTreeErr::BadArg)?;
                let raw_tag = decode_utf8_lossy_or_exact(&tag_bytes);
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

                let attr_terms = unpack_proper_list(env, *attrs_w).ok_or(FromTreeErr::BadArg)?;
                let mut attrs: Vec<Attr> = Vec::with_capacity(attr_terms.len());
                for pair_w in attr_terms {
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
                    let k_bytes = decode_binary_bytes(env, k_w).ok_or(FromTreeErr::BadArg)?;
                    let v_bytes = decode_binary_bytes(env, v_w).ok_or(FromTreeErr::BadArg)?;
                    let raw_k = decode_utf8_lossy_or_exact(&k_bytes);
                    let k = if ns == Namespace::Html {
                        raw_k.to_ascii_lowercase()
                    } else {
                        raw_k
                    };
                    let v = decode_utf8_lossy_or_exact(&v_bytes);
                    if let Some(existing) = attrs.iter_mut().find(|a| a.name == k) {
                        existing.value = v;
                    } else {
                        attrs.push(Attr { name: k, value: v });
                    }
                }

                let child_terms =
                    unpack_proper_list(env, *children_w).ok_or(FromTreeErr::BadArg)?;
                let is_html_template = ns == Namespace::Html && tag == "template";
                let template_content =
                    is_html_template.then(|| doc.alloc_node(NodeKind::DocumentFragment));
                let elem_id = doc.alloc_node(NodeKind::Element {
                    tag,
                    ns,
                    attrs,
                    template_content,
                });
                doc.append_child(parent, elem_id);

                let insert_target = template_content.unwrap_or(elem_id);
                if !child_terms.is_empty() {
                    stack.push(Frame {
                        parent: insert_target,
                        items: child_terms,
                        idx: 0,
                        svg_ns: in_svg,
                    });
                }
            }
            _ => return Err(FromTreeErr::BadArg),
        }
    }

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
    Ok((doc, roots))
}

fn cbif_from_tree_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tree_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(items) = unpack_proper_list(env, tree_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match decode_tree_into_doc(env, items) {
        Ok((doc, roots)) => alloc_lazy_html_struct(
            env,
            LazyHtmlResource {
                doc: Arc::new(doc),
                roots,
                from_selector: false,
            },
        ),
        Err(FromTreeErr::BadArg) => BifRet::err(BifErr::BadArg),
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
    let (Some(lh), Some(sel_bytes)) = (
        decode_lazy_html(env, lh_val.raw()),
        decode_binary_bytes(env, sel_val.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let sel_str = decode_utf8_lossy_or_exact(&sel_bytes);
    let Ok(selectors) = SelectorList::parse(&sel_str) else {
        return raise_elixir_exception(
            env,
            "Elixir.ArgumentError",
            &format!("got invalid css selector: {sel_str}"),
        );
    };

    let mut matched = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = Vec::new();
    for &root in &lh.roots {
        stack.push(root);
        while let Some(id) = stack.pop() {
            if matches!(lh.doc.node(id).kind, NodeKind::Element { .. })
                && selectors.matches(&lh.doc, id)
                && seen.insert(id)
            {
                matched.push(id);
            }
            for &child in lh.doc.node(id).children.iter().rev() {
                stack.push(child);
            }
        }
    }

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
    let (Some(lh), Some(sel_bytes)) = (
        decode_lazy_html(env, lh_val.raw()),
        decode_binary_bytes(env, sel_val.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let sel_str = decode_utf8_lossy_or_exact(&sel_bytes);
    let Ok(selectors) = SelectorList::parse(&sel_str) else {
        return raise_elixir_exception(
            env,
            "Elixir.ArgumentError",
            &format!("got invalid css selector: {sel_str}"),
        );
    };

    let matched: Vec<NodeId> = lh
        .roots
        .iter()
        .copied()
        .filter(|&id| {
            matches!(lh.doc.node(id).kind, NodeKind::Element { .. })
                && selectors.matches(&lh.doc, id)
        })
        .collect();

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
    let (Some(lh), Some(id_bytes)) = (
        decode_lazy_html(env, lh_val.raw()),
        decode_binary_bytes(env, id_val.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let target_id = decode_utf8_lossy_or_exact(&id_bytes);

    let mut matched = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = Vec::new();
    for &root in &lh.roots {
        stack.push(root);
        while let Some(id) = stack.pop() {
            if lh.doc.get_attr(id, "id") == Some(target_id.as_str()) && seen.insert(id) {
                matched.push(id);
            }
            for &child in lh.doc.node(id).children.iter().rev() {
                stack.push(child);
            }
        }
    }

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
    let Some(lh) = decode_lazy_html(env, lh_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut children = Vec::new();
    for &root in &lh.roots {
        children.extend_from_slice(&lh.doc.node(root).children);
    }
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
    let Some(lh) = decode_lazy_html(env, lh_val.raw()) else {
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
    let Some(lh) = decode_lazy_html(env, lh_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut words = Vec::with_capacity(lh.roots.len());
    for &root in &lh.roots {
        if matches!(lh.doc.node(root).kind, NodeKind::Element { .. }) {
            let pos = lh.doc.nth_element_index(root) as i64;
            words.push(RawWord::small(pos));
        }
    }
    ok_raw(alloc_list(env, &words))
}

fn cbif_css_path_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let paths = lh.doc.build_css_paths(&lh.roots);
    let words: Vec<RawWord> = paths.iter().map(|p| alloc_utf8(env, p)).collect();
    ok_raw(alloc_list(env, &words))
}

fn cbif_text_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val, sep_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let sep = if is_elixir_nil(env, sep_val.raw()) {
        None
    } else if let Some(bytes) = decode_binary_bytes(env, sep_val.raw()) {
        Some(decode_utf8_lossy_or_exact(&bytes))
    } else {
        return BifRet::err(BifErr::BadArg);
    };
    let text = lh.doc.collect_text(&lh.roots, sep.as_deref());
    ok_raw(alloc_utf8(env, &text))
}

fn cbif_attribute_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val, name_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(lh), Some(name_bytes)) = (
        decode_lazy_html(env, lh_val.raw()),
        decode_binary_bytes(env, name_val.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let attr_name = decode_utf8_lossy_or_exact(&name_bytes);
    let mut vals = Vec::new();
    for &root in &lh.roots {
        if let Some(val) = lh.doc.get_attr(root, &attr_name) {
            vals.push(alloc_utf8(env, val));
        }
    }
    ok_raw(alloc_list(env, &vals))
}

fn cbif_attributes_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut lists = Vec::new();
    for &root in &lh.roots {
        if let NodeKind::Element { attrs, .. } = &lh.doc.node(root).kind {
            lists.push(encode_attrs_list(env, attrs, false));
        }
    }
    ok_raw(alloc_list(env, &lists))
}

fn cbif_tag_1<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut tags = Vec::new();
    for &root in &lh.roots {
        if let NodeKind::Element { tag, .. } = &lh.doc.node(root).kind {
            tags.push(alloc_utf8(env, tag));
        }
    }
    ok_raw(alloc_list(env, &tags))
}

fn cbif_nodes_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [lh_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(lh) = decode_lazy_html(env, lh_val.raw()) else {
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
    let Some(lh) = decode_lazy_html(env, lh_val.raw()) else {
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
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($func)),
            }
        }
    };
}

submit_lazy_html!("from_document", 1, 20, cbif_from_document_1);
submit_lazy_html!("from_document", 5, 20, cbif_from_document_5);
submit_lazy_html!("from_fragment", 1, 20, cbif_from_fragment_1);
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
        cbif_from_document_1 as *const (),
        cbif_from_document_5 as *const (),
        cbif_from_fragment_1 as *const (),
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
