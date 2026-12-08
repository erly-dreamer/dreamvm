//! Direct zero-copy `CoreBifRegistration` entries for `asn1rt_nif`:
//! `decode_ber_tlv/1`, `encode_ber_tlv/1`, and `encode_per_complete/1`.

use std::sync::Arc;

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::binary::{
    BinView, ON_HEAP_BIN_LIMIT, alloc_binary_raw, read_binary_any_offset,
};
use dreamvm_core_heap::region::TurnRead;
use dreamvm_core_heap::{BinBacking, TrackedBinBox};
use dreamvm_core_word::{
    ATOM_ERROR, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use super::ber::{encode_length, encode_tag, encoded_tlv_len};
use super::ber_document::{BerDocument, BerForm};
use super::per::per_complete;

fn alloc_tuple(env: &mut CoreBifEnv<'_, '_, '_>, elems: &[RawWord]) -> RawWord {
    env.ctx.heap.alloc_tuple(elems)
}

fn alloc_cons(env: &mut CoreBifEnv<'_, '_, '_>, head: RawWord, tail: RawWord) -> RawWord {
    env.ctx.heap.alloc_cons(head, tail)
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
    let root_bw = read.brand(root);
    if let Some(bv) = read_binary_any_offset(&read, root_bw) {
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
            } else if let Some(bv) = read_binary_any_offset(&read, h) {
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
            let cur_bw = read.brand(cur);
            push_slice(read_binary_any_offset(&read, cur_bw)?.as_slice());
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
    let Some(input) = extract_iolist_input(env, arg0.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };

    let doc = match BerDocument::decode(input.as_slice()) {
        Ok(doc) => doc,
        Err(failure) => {
            let Ok(pos) = i64::try_from(failure.position()) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            let reason_atom = RawWord::atom(env.meta.atoms.intern(failure.reason().otp_atom()));
            let asn1_atom = RawWord::atom(env.meta.atoms.intern("asn1"));
            let rp = alloc_tuple(env, &[reason_atom, RawWord::small(pos)]);
            let inner = alloc_tuple(env, &[asn1_atom, rp]);
            let outer = alloc_tuple(env, &[RawWord::atom(ATOM_ERROR), inner]);
            return raise_cold_raw(ExcClass::Exit, outer);
        }
    };

    let Some(tlv_w) = render_ber_document(env, &doc) else {
        // Every node the document lists has content and a rendered child; none lacking
        // one is a decoder bug, not an empty element.
        return raise_cold_raw(
            ExcClass::Error,
            RawWord::atom(env.meta.atoms.intern("internal_error")),
        );
    };
    let rest_w = alloc_binary_raw(&mut env.ctx.heap, doc.rest());
    let res = alloc_tuple(env, &[tlv_w, rest_w]);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, res))
}

/// The `{Tag, Value}` term of `doc`'s root, rendered from its last node to its first so a
/// constructed node finds each child already rendered. `None` when the document lacks the
/// content or rendered child one of its nodes names.
fn render_ber_document(env: &mut CoreBifEnv<'_, '_, '_>, doc: &BerDocument<'_>) -> Option<RawWord> {
    let mut rendered: Vec<Option<RawWord>> = vec![None; doc.nodes().len()];
    for (id, node) in doc.nodes().rev() {
        let val_w = match node.form() {
            BerForm::Primitive => alloc_binary_raw(&mut env.ctx.heap, doc.content(id)?),
            BerForm::Constructed => {
                let mut list = RawWord::nil();
                for child in node.children().iter().rev() {
                    let child_w = rendered.get_mut(child.index())?.take()?;
                    list = alloc_cons(env, child_w, list);
                }
                list
            }
        };
        let tag_w = RawWord::small(i64::from(node.otp_tag_uint()));
        *rendered.get_mut(id.index())? = Some(alloc_tuple(env, &[tag_w, val_w]));
    }
    rendered.get_mut(doc.root().index())?.take()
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
                    let bv = read_binary_any_offset(read, val_bw)?;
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
        match plan_ber_encode(&read, arg0.raw(BIF_RAW)) {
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
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, bin_w))
        }
        BerEncodeOutcome::Invalid => {
            let err_tup = alloc_tuple(env, &[RawWord::atom(ATOM_ERROR), RawWord::small(-1)]);
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, err_tup))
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
        if let Some(bv) = read_binary_any_offset(&read, read.brand(arg0.raw(BIF_RAW))) {
            let s = bv.as_slice();
            Some(if s.is_empty() {
                Ok(Vec::new())
            } else {
                per_complete(s)
            })
        } else {
            extract_iolist_input(env, arg0.raw(BIF_RAW)).map(|input| {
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
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, bin_w))
        }
        Err(()) => {
            let err_tup = alloc_tuple(
                env,
                &[RawWord::atom(ATOM_ERROR), RawWord::small(i64::from(b'1'))],
            );
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, err_tup))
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::binary::{read_binary, sub_bitstring_slice_raw};
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::{AtomTable, TAG_OVERFLOW};

    /// Build a whole-byte sub-binary shifted by `bit_off` bits (`1..=7`) inside its parent
    /// (`<<prefix:bit_off, payload/binary, 0:(8-bit_off)>>`).
    fn alloc_shifted_whole_byte_binary(
        heap: &mut dreamvm_core_heap::HeapMut<'_>,
        payload: &[u8],
        bit_off: u8,
    ) -> RawWord {
        assert!((1..8).contains(&bit_off));
        let mut backing = vec![0u8; payload.len() + 1];
        backing[0] = 0b1010_1010u8 & (0xFFu8 << (8 - bit_off));
        for (i, &b) in payload.iter().enumerate() {
            backing[i] |= b >> bit_off;
            backing[i + 1] = b << (8 - bit_off);
        }
        let parent = alloc_binary_raw(heap, &backing);
        sub_bitstring_slice_raw(heap, parent, usize::from(bit_off), payload.len() * 8)
            .expect("shifted whole-byte sub-binary")
    }

    /// Empty content is a value, `<<>>`, in a primitive element (OTP's
    /// `decode_ber_tlv(<<16#30,5,4,0,2,1,5,9>>)` is `{{16,[{4,<<>>},{2,<<5>>}]},<<9>>}`).
    #[test]
    fn decode_ber_tlv_renders_empty_content_and_every_child() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1024, 0);
        owner
            .with_bif_ctx(|ctx| {
                let input = alloc_binary_raw(&mut ctx.heap, &[0x30, 5, 0x04, 0, 0x02, 1, 5, 9]);
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let result = cbif_decode_ber_tlv(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, input)],
                )
                .into_result()
                .expect("decode_ber_tlv should succeed")
                .raw(BIF_RAW);
                let [tlv, rest] = env.tuple_elements(result).unwrap().to_vec()[..] else {
                    panic!("{{Tlv, Rest}}");
                };
                assert_eq!(env.as_aligned_bytes(rest).as_deref(), Some(&[9u8][..]));
                let [tag, children] = env.tuple_elements(tlv).unwrap().to_vec()[..] else {
                    panic!("{{Tag, Value}}");
                };
                assert_eq!(env.as_i64(tag), Some(0x10));
                let (first, tail) = env.as_cons(children).expect("first child");
                let (second, end) = env.as_cons(tail).expect("second child");
                assert!(end.is_nil());
                let (first, second) = (
                    env.tuple_elements(first).unwrap().to_vec(),
                    env.tuple_elements(second).unwrap().to_vec(),
                );
                assert_eq!(env.as_i64(first[0]), Some(4));
                assert_eq!(env.as_aligned_bytes(first[1]).as_deref(), Some(&[][..]));
                assert_eq!(env.as_i64(second[0]), Some(2));
                assert_eq!(env.as_aligned_bytes(second[1]).as_deref(), Some(&[5u8][..]));
            })
            .expect("bif ctx");
    }

    #[test]
    fn decode_ber_tlv_spilling_into_overflow_never_writes_overflow_tag_to_young() {
        // Constructed SEQUENCE containing two 48-byte OCTET STRING primitives.
        // Each 48-byte primitive allocates an on-heap binary (7 words) while tuples
        // and cons cells only take 3 and 2 words respectively, so a tight young heap
        // leaves slack words in young after a binary spills into OverflowScratch.
        let elem_a = vec![0xAAu8; 48];
        let elem_b = vec![0xBBu8; 48];
        let mut ber = vec![
            0x30,            // UNIVERSAL SEQUENCE (constructed)
            2 + 48 + 2 + 48, // length = 100
            0x04,            // OCTET STRING
            48,
        ];
        ber.extend_from_slice(&elem_a);
        ber.push(0x04);
        ber.push(48);
        ber.extend_from_slice(&elem_b);

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = EtsRegistry::new();
        // Size young so input binary fits (RefcBin = 2 words) plus ~5 slack words,
        // forcing the 7-word primitive heap binary to spill into OverflowScratch while
        // young still has room for a 2-word cons or 3-word tuple.
        let mut owner = RegionOwner::with_capacity(8, 32);

        let (input_word, init_overflow) = owner
            .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, &ber))
            .expect("bif ctx");
        assert!(init_overflow.is_none(), "input RefcBin should fit in young");

        let from = owner.young_used();
        let (mut decoded_word, overflow) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let out = cbif_decode_ber_tlv(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, input_word)],
                )
                .into_result()
                .expect("decode_ber_tlv should succeed")
                .raw(BIF_RAW);
                assert!(
                    env.ctx.heap.young[..env.ctx.heap.young_top]
                        .iter()
                        .all(|w| w.tag() != TAG_OVERFLOW),
                    "SPACE_YOUNG must not contain TAG_OVERFLOW words before absorb_overflow"
                );
                out
            })
            .expect("bif ctx");

        let overflow = overflow.expect("tight young heap should spill into OverflowScratch");
        let mut roots = [decoded_word];
        owner.absorb_overflow(overflow, from, &mut roots);
        decoded_word = roots[0];

        // Extract the decoded TLV from `{Tlv, <<>>}` and re-encode it to verify full fidelity.
        let (tlv_word, rest_bytes) = owner
            .with_turn_read(decoded_word, |read, bw| {
                assert_eq!(read.tuple_arity(bw), Some(2));
                let tlv = read.tuple_element_1based(bw, 1).unwrap().raw();
                let rest = read_binary(read, read.tuple_element_1based(bw, 2).unwrap())
                    .unwrap()
                    .as_slice()
                    .to_vec();
                (tlv, rest)
            })
            .expect("turn read");
        assert!(rest_bytes.is_empty());

        let (mut encoded_word, enc_overflow) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                cbif_encode_ber_tlv(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, tlv_word)],
                )
                .into_result()
                .expect("encode_ber_tlv should succeed")
                .raw(BIF_RAW)
            })
            .expect("bif ctx");
        if let Some(ov) = enc_overflow {
            let mut roots = [encoded_word];
            owner.absorb_overflow(ov, owner.young_used(), &mut roots);
            encoded_word = roots[0];
        }

        let reencoded = owner
            .with_turn_read(encoded_word, |read, bw| {
                read_binary(read, bw).unwrap().as_slice().to_vec()
            })
            .expect("turn read");
        assert_eq!(reencoded, ber);
    }

    #[test]
    fn unaligned_bit_offset_whole_byte_sub_binaries_work_in_ber_and_per() {
        // SEQUENCE { OCTET STRING <<"hello">> }
        let payload = b"hello";
        let ber = vec![0x30, 0x07, 0x04, 0x05, b'h', b'e', b'l', b'l', b'o'];

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(4096, 256);

        let (results, overflow) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);

                // 1. Direct unaligned whole-byte sub-binary input to decode_ber_tlv/1
                let shifted_ber = alloc_shifted_whole_byte_binary(&mut env.ctx.heap, &ber, 3);
                let dec_direct = cbif_decode_ber_tlv(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, shifted_ber)],
                )
                .into_result()
                .expect("decode_ber_tlv accepts shifted whole-byte sub-binary")
                .raw(BIF_RAW);

                // 2. Unaligned sub-binaries inside an iolist (both list head and improper tail)
                let shifted_head = alloc_shifted_whole_byte_binary(&mut env.ctx.heap, &ber[..4], 5);
                let shifted_tail = alloc_shifted_whole_byte_binary(&mut env.ctx.heap, &ber[4..], 7);
                let iolist = alloc_cons(&mut env, shifted_head, shifted_tail);
                let dec_iolist = cbif_decode_ber_tlv(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, iolist)],
                )
                .into_result()
                .expect("decode_ber_tlv accepts shifted sub-binaries in iolist")
                .raw(BIF_RAW);

                // 3. Unaligned whole-byte sub-binary primitive payload in encode_ber_tlv/1
                let shifted_payload =
                    alloc_shifted_whole_byte_binary(&mut env.ctx.heap, payload, 3);
                let oct_tlv = alloc_tuple(&mut env, &[RawWord::small(0x04), shifted_payload]);
                let seq_list = alloc_cons(&mut env, oct_tlv, RawWord::nil());
                let seq_tlv = alloc_tuple(&mut env, &[RawWord::small(0x10), seq_list]);
                let enc_out = cbif_encode_ber_tlv(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, seq_tlv)],
                )
                .into_result()
                .expect("encode_ber_tlv accepts shifted whole-byte sub-binary")
                .raw(BIF_RAW);

                // 4. Unaligned whole-byte sub-binary in encode_per_complete/1
                // Opcode 20 = byte-aligned octets: [20, count=2, 0xAA, 0x55] -> <<0xAA, 0x55>>.
                let per_in = [20u8, 2, 0xAA, 0x55];
                let shifted_per = alloc_shifted_whole_byte_binary(&mut env.ctx.heap, &per_in, 3);
                let per_out = cbif_encode_per_complete(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, shifted_per)],
                )
                .into_result()
                .expect("encode_per_complete accepts shifted whole-byte sub-binary")
                .raw(BIF_RAW);

                // 5. Partial-byte bitstring (not whole-byte) must still be rejected.
                let backing = alloc_binary_raw(&mut env.ctx.heap, &[0xFF, 0x00]);
                let partial = sub_bitstring_slice_raw(&mut env.ctx.heap, backing, 3, 5).unwrap();
                assert_eq!(
                    cbif_decode_ber_tlv(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(BIF_RAW, partial)]
                    )
                    .into_result(),
                    Err(BifErr::BadArg)
                );

                (dec_direct, dec_iolist, enc_out, per_out)
            })
            .expect("bif ctx");
        assert!(overflow.is_none());

        let (dec_direct, dec_iolist, enc_out, per_out) = results;
        owner
            .with_turn_read(enc_out, |read, bw| {
                let encoded = read_binary(read, bw).unwrap().as_slice().to_vec();
                assert_eq!(encoded, ber);
            })
            .unwrap();

        owner
            .with_turn_read(per_out, |read, bw| {
                let per_bytes = read_binary(read, bw).unwrap().as_slice().to_vec();
                assert_eq!(per_bytes, vec![0xAA, 0x55]);
            })
            .unwrap();

        for dec in [dec_direct, dec_iolist] {
            owner
                .with_turn_read(dec, |read, bw| {
                    let tlv = read.tuple_element_1based(bw, 1).unwrap();
                    let rest = read_binary(read, read.tuple_element_1based(bw, 2).unwrap())
                        .unwrap()
                        .as_slice()
                        .to_vec();
                    assert!(rest.is_empty());
                    assert_eq!(
                        read.tuple_element_1based(tlv, 1).unwrap().as_small(),
                        Some(0x10)
                    );
                    let children = read.tuple_element_1based(tlv, 2).unwrap();
                    let (child, tail) = read.as_cons(children).unwrap();
                    assert!(tail.raw().is_nil());
                    assert_eq!(
                        read.tuple_element_1based(child, 1).unwrap().as_small(),
                        Some(0x04)
                    );
                    let val = read_binary(read, read.tuple_element_1based(child, 2).unwrap())
                        .unwrap()
                        .as_slice()
                        .to_vec();
                    assert_eq!(val, payload);
                })
                .unwrap();
        }
    }
}
