//! Direct zero-copy Micro-Core `CoreBifRegistration` entries for `asn1rt_nif`:
//! `decode_ber_tlv/1`, `encode_ber_tlv/1`, and `encode_per_complete/1`.

use std::sync::Arc;

use dreamvm_core_bif::compat_v1_shim::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_heap::binary::{BinView, ON_HEAP_BIN_LIMIT, alloc_binary_raw, read_binary};
use dreamvm_core_heap::region::TurnRead;
use dreamvm_core_heap::{BinBacking, TrackedBinBox};
use dreamvm_core_word::{
    ATOM_ERROR, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG, TAG_BOXED,
    TAG_CONS, TAG_TUPLE,
};

use crate::ber::{encode_length, encode_tag, encoded_tlv_len};
use crate::ber_document::{BerDocument, BerForm};
use crate::per::per_complete;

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

enum InputBytes {
    Empty,
    Inline {
        buf: [u8; ON_HEAP_BIN_LIMIT],
        len: u8,
    },
    Shared {
        arc: Arc<TrackedBinBox>,
        start: usize,
        end: usize,
    },
    Owned(Vec<u8>),
}

impl InputBytes {
    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Empty => &[],
            Self::Inline { buf, len } => &buf[..usize::from(*len)],
            Self::Shared { arc, start, end } => &arc[*start..*end],
            Self::Owned(v) => v.as_slice(),
        }
    }
}

fn try_shared_refc_input(
    heap: &dreamvm_core_heap::HeapMut<'_>,
    root: RawWord,
) -> Option<InputBytes> {
    let tail = heap.object_tail(root, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            let bin_id = tail.get(1)?.0 as u32;
            let BinBacking::Shared(arc) = heap.bins.slots.get(bin_id as usize)?.backing.as_ref()?
            else {
                return None;
            };
            if byte_len > arc.len() {
                return None;
            }
            Some(InputBytes::Shared {
                arc: Arc::clone(arc),
                start: 0,
                end: byte_len,
            })
        }
        HDR_SUB_BIN => {
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            if bit_len_rem != 0 || bit_off_rem != 0 {
                return None;
            }
            let orig = *tail.get(1)?;
            let byte_off = tail.get(2)?.0 as usize;
            let byte_len = tail.get(3)?.0 as usize;
            let end = byte_off.checked_add(byte_len)?;
            let orig_tail = heap.object_tail(orig, TAG_BOXED)?;
            let orig_hdr = orig_tail.first()?.0;
            if (orig_hdr & HDR_SUBTAG_MASK) != HDR_REFC_BIN {
                return None;
            }
            let orig_len = RawWord::header_payload(orig_hdr);
            let bin_id = orig_tail.get(1)?.0 as u32;
            let BinBacking::Shared(arc) = heap.bins.slots.get(bin_id as usize)?.backing.as_ref()?
            else {
                return None;
            };
            if end > orig_len || end > arc.len() {
                return None;
            }
            Some(InputBytes::Shared {
                arc: Arc::clone(arc),
                start: byte_off,
                end,
            })
        }
        _ => None,
    }
}

fn extract_iolist_input(env: &CoreBifEnv<'_, '_, '_>, root: RawWord) -> Option<InputBytes> {
    if let Some(shared) = try_shared_refc_input(&env.ctx.heap, root) {
        return Some(shared);
    }
    let read = env.turn_read();
    if let Some(bv) = read_binary(&read, read.brand(root)) {
        return Some(match bv {
            BinView::Inline { buf, len } => InputBytes::Inline { buf, len },
            BinView::Borrowed(s) => {
                if s.len() <= ON_HEAP_BIN_LIMIT {
                    let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
                    buf[..s.len()].copy_from_slice(s);
                    InputBytes::Inline {
                        buf,
                        len: s.len() as u8,
                    }
                } else {
                    InputBytes::Owned(s.to_vec())
                }
            }
            BinView::Owned(v) => InputBytes::Owned(v),
        });
    }
    if root.is_nil() {
        return Some(InputBytes::Empty);
    }
    if root.tag() != TAG_CONS {
        return None;
    }
    let mut inline = [0u8; ON_HEAP_BIN_LIMIT];
    let mut inline_len = 0usize;
    let mut spilled: Option<Vec<u8>> = None;
    let mut push_slice = |chunk: &[u8]| {
        if let Some(vec) = spilled.as_mut() {
            vec.extend_from_slice(chunk);
        } else if inline_len + chunk.len() <= ON_HEAP_BIN_LIMIT {
            inline[inline_len..inline_len + chunk.len()].copy_from_slice(chunk);
            inline_len += chunk.len();
        } else {
            let mut vec = Vec::with_capacity((inline_len + chunk.len()).max(128));
            vec.extend_from_slice(&inline[..inline_len]);
            vec.extend_from_slice(chunk);
            spilled = Some(vec);
        }
    };
    let mut stack = vec![root];
    while let Some(mut cur) = stack.pop() {
        while cur.tag() == TAG_CONS {
            let (h, t) = read.as_cons(read.brand(cur))?;
            let hw = h.raw();
            let tw = t.raw();
            if !tw.is_nil() {
                stack.push(tw);
            }
            if let Some(b) = hw.as_small() {
                let byte = u8::try_from(b).ok()?;
                push_slice(&[byte]);
                break;
            } else if let Some(bv) = read_binary(&read, h) {
                push_slice(bv.as_slice());
                break;
            } else if hw.is_nil() {
                break;
            } else if hw.tag() == TAG_CONS {
                cur = hw;
            } else {
                return None;
            }
        }
        if cur.tag() != TAG_CONS && !cur.is_nil() {
            let bv = read_binary(&read, read.brand(cur))?;
            push_slice(bv.as_slice());
        }
    }
    Some(match spilled {
        Some(vec) => InputBytes::Owned(vec),
        None => InputBytes::Inline {
            buf: inline,
            len: inline_len as u8,
        },
    })
}

fn cbif_decode_ber_tlv<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [arg0] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(input) = extract_iolist_input(env, arg0.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };

    let doc = match BerDocument::decode(input.as_slice()) {
        Ok(doc) => doc,
        Err(failure) => {
            let Ok(pos) = i64::try_from(failure.position()) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            let reason_atom = RawWord::atom(env.atoms.intern(failure.reason().otp_atom()));
            let asn1_atom = RawWord::atom(env.atoms.intern("asn1"));
            let rp = alloc_tuple(env, &[reason_atom, RawWord::small(pos)]);
            let inner = alloc_tuple(env, &[asn1_atom, rp]);
            let outer = alloc_tuple(env, &[RawWord::atom(ATOM_ERROR), inner]);
            return raise_cold_raw(ExcClass::Exit, outer);
        }
    };

    let mut rendered: Vec<Option<RawWord>> = vec![None; doc.nodes().len()];
    for (id, node) in doc.nodes().rev() {
        let val_w = match node.form() {
            BerForm::Primitive => {
                let slice = doc.content(id).unwrap_or(&[]);
                alloc_binary_raw(&mut env.ctx.heap, slice)
            }
            BerForm::Constructed => {
                let mut list = RawWord::nil();
                for child in node.children().iter().rev() {
                    let cw = rendered[child.index()].take().unwrap_or(RawWord::nil());
                    list = alloc_cons(env, cw, list);
                }
                list
            }
        };
        let tag_w = RawWord::small(i64::from(node.otp_tag_uint()));
        rendered[id.index()] = Some(alloc_tuple(env, &[tag_w, val_w]));
    }
    let tlv_w = rendered[doc.root().index()]
        .take()
        .unwrap_or(RawWord::nil());
    let rest_w = alloc_binary_raw(&mut env.ctx.heap, doc.rest());
    let res = alloc_tuple(env, &[tlv_w, rest_w]);
    BifRet::ok(BifVal::from_raw_unchecked_call(res))
}

enum PlannedBerVal<'a> {
    Primitive(BinView<'a>),
    Constructed,
}

struct PlannedBerNode<'a> {
    tag: u32,
    value: PlannedBerVal<'a>,
    content_len: usize,
}

enum PlanStack {
    Visit(RawWord),
    FinishConstructed {
        node_idx: usize,
        children_count: usize,
    },
}

fn plan_ber_encode<'a>(
    read: &'a TurnRead<'a, '_>,
    root: RawWord,
) -> Option<(Vec<PlannedBerNode<'a>>, usize)> {
    let mut nodes: Vec<PlannedBerNode<'a>> = Vec::new();
    let mut size_stack: Vec<usize> = Vec::new();
    let mut stack = vec![PlanStack::Visit(root)];

    while let Some(step) = stack.pop() {
        match step {
            PlanStack::Visit(tlv_w) => {
                if tlv_w.tag() != TAG_TUPLE {
                    return None;
                }
                let bw = read.brand(tlv_w);
                if read.tuple_arity(bw)? != 2 {
                    return None;
                }
                let tag_s = read.tuple_element_1based(bw, 1)?.as_small()?;
                let tag = u32::try_from(tag_s).ok()?;
                let val_bw = read.tuple_element_1based(bw, 2)?;
                let val_w = val_bw.raw();

                if val_w.is_nil() || val_w.tag() == TAG_CONS {
                    let mut children = Vec::new();
                    let mut cur = val_w;
                    while cur.tag() == TAG_CONS {
                        let (h, t) = read.as_cons(read.brand(cur))?;
                        children.push(h.raw());
                        cur = t.raw();
                    }
                    if !cur.is_nil() {
                        return None;
                    }
                    let node_idx = nodes.len();
                    nodes.push(PlannedBerNode {
                        tag,
                        value: PlannedBerVal::Constructed,
                        content_len: 0,
                    });
                    stack.push(PlanStack::FinishConstructed {
                        node_idx,
                        children_count: children.len(),
                    });
                    for c in children.into_iter().rev() {
                        stack.push(PlanStack::Visit(c));
                    }
                } else {
                    let bv = read_binary(read, val_bw)?;
                    let content_len = bv.as_slice().len();
                    let total = encoded_tlv_len(tag, content_len).ok()?;
                    nodes.push(PlannedBerNode {
                        tag,
                        value: PlannedBerVal::Primitive(bv),
                        content_len,
                    });
                    size_stack.push(total);
                }
            }
            PlanStack::FinishConstructed {
                node_idx,
                children_count,
            } => {
                let start = size_stack.len().checked_sub(children_count)?;
                let mut content_len = 0usize;
                for &sz in &size_stack[start..] {
                    content_len = content_len.checked_add(sz)?;
                }
                size_stack.truncate(start);
                nodes[node_idx].content_len = content_len;
                let total = encoded_tlv_len(nodes[node_idx].tag, content_len).ok()?;
                size_stack.push(total);
            }
        }
    }
    let total_len = size_stack.pop()?;
    if !size_stack.is_empty() {
        return None;
    }
    Some((nodes, total_len))
}

fn cbif_encode_ber_tlv<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [arg0] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    enum BerEncodeOutcome {
        Ok(Vec<u8>),
        Invalid,
        SystemLimit,
    }
    let outcome = {
        let read = env.turn_read();
        match plan_ber_encode(&read, arg0.raw()) {
            None => BerEncodeOutcome::Invalid,
            Some((nodes, total_len)) => {
                let mut out = Vec::new();
                if out.try_reserve_exact(total_len).is_err() {
                    BerEncodeOutcome::SystemLimit
                } else {
                    for node in nodes {
                        match node.value {
                            PlannedBerVal::Primitive(bv) => {
                                encode_tag(node.tag, 0, &mut out);
                                encode_length(node.content_len, &mut out);
                                out.extend_from_slice(bv.as_slice());
                            }
                            PlannedBerVal::Constructed => {
                                encode_tag(node.tag, 0x20, &mut out);
                                encode_length(node.content_len, &mut out);
                            }
                        }
                    }
                    BerEncodeOutcome::Ok(out)
                }
            }
        }
    };
    match outcome {
        BerEncodeOutcome::Ok(out) => {
            let bin_w = alloc_binary_raw(&mut env.ctx.heap, &out);
            BifRet::ok(BifVal::from_raw_unchecked_call(bin_w))
        }
        BerEncodeOutcome::Invalid => {
            let err_tup = alloc_tuple(env, &[RawWord::atom(ATOM_ERROR), RawWord::small(-1)]);
            BifRet::ok(BifVal::from_raw_unchecked_call(err_tup))
        }
        BerEncodeOutcome::SystemLimit => BifRet::err(BifErr::SystemLimit),
    }
}

fn cbif_encode_per_complete<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [arg0] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let packed_res = {
        let read = env.turn_read();
        if let Some(bv) = read_binary(&read, read.brand(arg0.raw())) {
            let s = bv.as_slice();
            Some(if s.is_empty() {
                Ok(Vec::new())
            } else {
                per_complete(s)
            })
        } else {
            extract_iolist_input(env, arg0.raw()).map(|input| {
                let s = input.as_slice();
                if s.is_empty() {
                    Ok(Vec::new())
                } else {
                    per_complete(s)
                }
            })
        }
    };
    let Some(res) = packed_res else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(bytes) => {
            let bin_w = alloc_binary_raw(&mut env.ctx.heap, &bytes);
            BifRet::ok(BifVal::from_raw_unchecked_call(bin_w))
        }
        Err(()) => {
            let err_tup = alloc_tuple(
                env,
                &[RawWord::atom(ATOM_ERROR), RawWord::small(i64::from(b'1'))],
            );
            BifRet::ok(BifVal::from_raw_unchecked_call(err_tup))
        }
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "asn1rt_nif",
        function: "decode_ber_tlv",
        arity: 1,
        base_cost: 10,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_decode_ber_tlv,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_decode_ber_tlv"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "asn1rt_nif",
        function: "encode_ber_tlv",
        arity: 1,
        base_cost: 10,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_encode_ber_tlv,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_encode_ber_tlv"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "asn1rt_nif",
        function: "encode_per_complete",
        arity: 1,
        base_cost: 10,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_encode_per_complete,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_encode_per_complete"),
    }
}

/// Link anchor retaining `asn1rt_nif` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_decode_ber_tlv as *const (),
        cbif_encode_ber_tlv as *const (),
        cbif_encode_per_complete as *const (),
    ];
    core::hint::black_box(fns).len()
}
