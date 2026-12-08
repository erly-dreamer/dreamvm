//! Zero-AST `CoreBifRegistration` entries for `jiffy:encode/1,2` and `jiffy:decode/1,2`,
//! streaming JSON directly between `BifCtx` (`FlatMap` / `HAMT` / `Cons` / `Tuple` / `HeapBin` /
//! `Small` / `BigInt` / `Float` / `Atom`) and UTF-8 bytes without constructing intermediate AST trees.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::Arc;

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::bigint::{from_i64, from_sign_and_limbs, read_bigint_limbs};
use dreamvm_core_heap::binary::{
    BinView, ON_HEAP_BIN_LIMIT, alloc_binary_raw, read_binary_any_offset,
};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::hamt::{alloc_empty_hamt_raw, hamt_insert_raw};
use dreamvm_core_heap::region::{TurnRead, compute_flatmap_flags};
use dreamvm_core_heap::term_cmp::{collect_map_pairs, map_key_cmp, term_eq_exact};
use dreamvm_core_heap::{BinBacking, TrackedBinBox};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, HDR_BIG_INT, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_REFC_BIN,
    HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
    format_float,
};
use num_bigint::{BigInt as NumBigInt, Sign};

use super::parser::{ArenaEvent, ArenaScalar, ArenaStep, Failure, Parser};

#[derive(Default)]
struct CoreEncodeOpts {
    uescape: bool,
    pretty: bool,
    force_utf8: bool,
    use_nil: bool,
    escape_forward_slashes: bool,
}

struct CoreDecodeOpts {
    return_maps: bool,
    return_trailer: bool,
    dedupe_keys: bool,
    null_atom: u32,
}

fn alloc_tuple(env: &mut CoreBifEnv<'_, '_, '_>, elems: &[RawWord]) -> RawWord {
    env.ctx.heap.alloc_tuple(elems)
}

fn alloc_cons(env: &mut CoreBifEnv<'_, '_, '_>, head: RawWord, tail: RawWord) -> RawWord {
    env.ctx.heap.alloc_cons(head, tail)
}

fn alloc_float(env: &mut CoreBifEnv<'_, '_, '_>, val: f64) -> RawWord {
    let hdr = RawWord::float_header();
    let bits = RawWord(val.to_bits());
    let top = env.ctx.heap.young_top;
    if let Some(dst) = env.ctx.heap.young.get_mut(top..top + 2) {
        dst[0] = hdr;
        dst[1] = bits;
        env.ctx.heap.young_top = top + 2;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else {
        let ov = env.ctx.heap.overflow_mut();
        let idx = ov.words.len();
        ov.words.push(hdr);
        ov.words.push(bits);
        RawWord::overflow_ref(TAG_BOXED, idx)
    }
}

fn alloc_bigint_decimal(env: &mut CoreBifEnv<'_, '_, '_>, text: &[u8]) -> Option<RawWord> {
    let parsed = NumBigInt::parse_bytes(text, 10)?;
    let (sign, limbs) = parsed.to_u64_digits();
    Some(from_sign_and_limbs(
        &mut env.ctx.heap,
        sign == Sign::Minus,
        &limbs,
    ))
}

fn sort_and_dedup_pairs(
    read: &TurnRead<'_, '_>,
    atoms: &dreamvm_core_word::AtomTable,
    pairs: &mut [(RawWord, RawWord)],
) -> usize {
    if pairs.iter().all(|(k, _)| k.is_atom()) {
        pairs.sort_unstable_by_key(|(k, _)| k.0);
    } else {
        pairs.sort_by(|(ka, _), (kb, _)| map_key_cmp(read, Some(atoms), *ka, *kb));
    }
    let mut write = 0usize;
    for idx in 0..pairs.len() {
        let (k, v) = pairs[idx];
        if write > 0 && term_eq_exact(read, Some(atoms), pairs[write - 1].0, k) {
            pairs[write - 1].1 = v;
        } else {
            pairs[write] = (k, v);
            write += 1;
        }
    }
    write
}

fn build_flatmap_stack(
    heap: &mut dreamvm_core_heap::HeapMut<'_>,
    pairs: &[(RawWord, RawWord)],
) -> Option<RawWord> {
    let n = pairs.len();
    let mut keys = [RawWord::nil(); MAX_FLATMAP_ARITY];
    let mut vals = [RawWord::nil(); MAX_FLATMAP_ARITY];
    for (i, &(k, v)) in pairs.iter().enumerate() {
        keys[i] = k;
        vals[i] = v;
    }
    let flags = compute_flatmap_flags(&keys[..n]);
    let kt_w = alloc_flatmap_keys(heap, &keys[..n]);
    alloc_flatmap_with_descriptor_raw(heap, flags, kt_w, &vals[..n]).ok()
}

fn build_map_from_pairs(
    env: &mut CoreBifEnv<'_, '_, '_>,
    mut pairs: Vec<(RawWord, RawWord)>,
) -> Option<RawWord> {
    let unique_len = {
        let read = env.turn_read();
        sort_and_dedup_pairs(&read, env.meta.atoms, &mut pairs)
    };
    pairs.truncate(unique_len);
    if pairs.len() <= MAX_FLATMAP_ARITY {
        build_flatmap_stack(&mut env.ctx.heap, &pairs)
    } else {
        let heap = &mut env.ctx.heap;
        let mut acc = alloc_empty_hamt_raw(heap);
        for (k, v) in pairs {
            acc = hamt_insert_raw(heap, Some(env.meta.atoms), acc, k, v).ok()?;
        }
        Some(acc)
    }
}

fn parse_encode_opts(env: &CoreBifEnv<'_, '_, '_>, mut cur: RawWord) -> Option<CoreEncodeOpts> {
    let read = env.turn_read();
    let mut opts = CoreEncodeOpts::default();
    while cur.tag() == TAG_CONS {
        let (h, t) = read.as_cons(read.brand(cur))?;
        let hw = h.raw();
        if let Some(aid) = hw.as_atom() {
            match env.meta.atoms.resolve(aid)?.as_str() {
                "uescape" => opts.uescape = true,
                "pretty" => opts.pretty = true,
                "force_utf8" => opts.force_utf8 = true,
                "use_nil" => opts.use_nil = true,
                "escape_forward_slashes" => opts.escape_forward_slashes = true,
                _ => return None,
            }
        } else if hw.tag() == TAG_TUPLE && read.tuple_arity(h)? == 2 {
            let k_aid = read.tuple_element_1based(h, 1)?.as_atom()?;
            let k_str = env.meta.atoms.resolve(k_aid)?;
            if !matches!(k_str.as_str(), "bytes_per_red" | "bytes_per_iter") {
                return None;
            }
            let n = read.tuple_element_1based(h, 2)?.as_small()?;
            u32::try_from(n).ok()?;
        } else {
            return None;
        }
        cur = t.raw();
    }
    cur.is_nil().then_some(opts)
}

enum DecodeOptParseErr {
    NotAList,
    BadArg,
}

fn parse_decode_opts(
    env: &CoreBifEnv<'_, '_, '_>,
    mut cur: RawWord,
) -> Result<CoreDecodeOpts, DecodeOptParseErr> {
    if !cur.is_nil() && cur.tag() != TAG_CONS {
        return Err(DecodeOptParseErr::NotAList);
    }
    let read = env.turn_read();
    let mut opts = CoreDecodeOpts {
        return_maps: false,
        return_trailer: false,
        dedupe_keys: false,
        null_atom: env.meta.atoms.intern("null"),
    };
    while cur.tag() == TAG_CONS {
        let (h, t) = read
            .as_cons(read.brand(cur))
            .ok_or(DecodeOptParseErr::BadArg)?;
        let hw = h.raw();
        if let Some(aid) = hw.as_atom() {
            let name = env
                .meta
                .atoms
                .resolve(aid)
                .ok_or(DecodeOptParseErr::BadArg)?;
            match name.as_str() {
                "return_maps" => opts.return_maps = true,
                "use_nil" => opts.null_atom = env.meta.atoms.intern("nil"),
                "return_trailer" => opts.return_trailer = true,
                "dedupe_keys" => opts.dedupe_keys = true,
                "copy_strings" => {}
                _ => return Err(DecodeOptParseErr::BadArg),
            }
        } else if hw.tag() == TAG_TUPLE && read.tuple_arity(h) == Some(2) {
            let k_aid = read
                .tuple_element_1based(h, 1)
                .and_then(|w| w.as_atom())
                .ok_or(DecodeOptParseErr::BadArg)?;
            let k_str = env
                .meta
                .atoms
                .resolve(k_aid)
                .ok_or(DecodeOptParseErr::BadArg)?;
            let val_bw = read
                .tuple_element_1based(h, 2)
                .ok_or(DecodeOptParseErr::BadArg)?;
            match k_str.as_str() {
                "bytes_per_red" | "bytes_per_iter" => {
                    let n = val_bw.as_small().ok_or(DecodeOptParseErr::BadArg)?;
                    u32::try_from(n).map_err(|_| DecodeOptParseErr::BadArg)?;
                }
                "null_term" => {
                    opts.null_atom = val_bw.as_atom().ok_or(DecodeOptParseErr::BadArg)?;
                }
                _ => return Err(DecodeOptParseErr::BadArg),
            }
        } else {
            return Err(DecodeOptParseErr::BadArg);
        }
        cur = t.raw();
    }
    if !cur.is_nil() {
        return Err(DecodeOptParseErr::BadArg);
    }
    Ok(opts)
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

fn flatten_iodata_jiffy(env: &CoreBifEnv<'_, '_, '_>, root: RawWord) -> Result<InputBytes, bool> {
    if let Some(shared) = try_shared_refc_input(&env.ctx.heap, root) {
        return Ok(shared);
    }
    let read = env.turn_read();
    if let Some(bv) = read_binary_any_offset(&read, read.brand(root)) {
        return Ok(match bv {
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
        return Ok(InputBytes::Empty);
    }
    if root.tag() != TAG_CONS {
        return Err(false); // top-level non-list/non-binary -> function_clause in jiffy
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
            let (h, t) = read.as_cons(read.brand(cur)).ok_or(true)?;
            let hw = h.raw();
            let tw = t.raw();
            if !tw.is_nil() {
                stack.push(tw);
            }
            if let Some(b) = hw.as_small() {
                let byte = u8::try_from(b).map_err(|_| true)?;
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
                return Err(true);
            }
        }
        if cur.tag() != TAG_CONS && !cur.is_nil() {
            if let Some(bv) = read_binary_any_offset(&read, read.brand(cur)) {
                push_slice(bv.as_slice());
            } else {
                return Err(true);
            }
        }
    }
    Ok(match spilled {
        Some(vec) => InputBytes::Owned(vec),
        None => InputBytes::Inline {
            buf: inline,
            len: inline_len as u8,
        },
    })
}

#[inline]
fn is_plain_json_ascii_simd(bytes: &[u8], escape_slash: bool) -> bool {
    let (chunks, tail) = bytes.as_chunks::<16>();
    for chunk in chunks {
        let mut needs_escape = false;
        for &b in chunk {
            needs_escape |= !(0x20..0x7f).contains(&b)
                | (b == b'"')
                | (b == b'\\')
                | (escape_slash & (b == b'/'));
        }
        if needs_escape {
            return false;
        }
    }
    tail.iter().all(|&b| {
        (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\' && (!escape_slash || b != b'/')
    })
}

fn write_json_str(out: &mut Vec<u8>, opts: &CoreEncodeOpts, bytes: &[u8]) -> Result<(), ()> {
    if is_plain_json_ascii_simd(bytes, opts.escape_forward_slashes) {
        out.push(b'"');
        out.extend_from_slice(bytes);
        out.push(b'"');
        return Ok(());
    }
    let text = if opts.force_utf8 {
        String::from_utf8_lossy(bytes)
    } else {
        std::borrow::Cow::Borrowed(std::str::from_utf8(bytes).map_err(|_| ())?)
    };
    out.push(b'"');
    for ch in text.chars() {
        match ch {
            '"' => out.extend_from_slice(br#"\""#),
            '\\' => out.extend_from_slice(br#"\\"#),
            '/' if opts.escape_forward_slashes => out.extend_from_slice(br#"\/"#),
            '\u{08}' => out.extend_from_slice(br#"\b"#),
            '\u{0c}' => out.extend_from_slice(br#"\f"#),
            '\n' => out.extend_from_slice(br#"\n"#),
            '\r' => out.extend_from_slice(br#"\r"#),
            '\t' => out.extend_from_slice(br#"\t"#),
            v if v < '\u{20}' || (opts.uescape && !v.is_ascii()) => {
                for unit in v.encode_utf16(&mut [0; 2]) {
                    write!(out, "\\u{unit:04x}").expect("write Vec");
                }
            }
            v => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(v.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
    Ok(())
}

fn write_small_int(out: &mut Vec<u8>, val: i64) {
    let mut digits = [0u8; 20];
    let mut off = digits.len();
    let mut mag = val.unsigned_abs();
    loop {
        off -= 1;
        digits[off] = b'0' + (mag % 10) as u8;
        mag /= 10;
        if mag == 0 {
            break;
        }
    }
    if val < 0 {
        off -= 1;
        digits[off] = b'-';
    }
    out.extend_from_slice(&digits[off..]);
}

enum BadJson {
    Ejson(RawWord),
    String(RawWord),
    MemberKey(RawWord),
}

enum EncFrame {
    Value {
        word: RawWord,
        indent: usize,
    },
    ArrayRest {
        tail: RawWord,
        indent: usize,
    },
    ObjMembers {
        pairs: std::vec::IntoIter<(RawWord, RawWord)>,
        first: bool,
        indent: usize,
        parent: RawWord,
    },
    AfterKey {
        indent: usize,
        val: RawWord,
    },
}

fn encode_key_bytes(
    env: &CoreBifEnv<'_, '_, '_>,
    read: &TurnRead<'_, '_>,
    kw: RawWord,
    opts: &CoreEncodeOpts,
    out: &mut Vec<u8>,
) -> Result<(), BadJson> {
    if let Some(s) = kw.as_small() {
        out.push(b'"');
        write_small_int(out, s);
        out.push(b'"');
        return Ok(());
    }
    if let Some(aid) = kw.as_atom() {
        let s = env.meta.atoms.resolve(aid).ok_or(BadJson::MemberKey(kw))?;
        return write_json_str(out, opts, s.as_bytes()).map_err(|()| BadJson::String(kw));
    }
    if let Some(bv) = read_binary_any_offset(read, read.brand(kw)) {
        return write_json_str(out, opts, bv.as_slice()).map_err(|()| BadJson::String(kw));
    }
    if kw.tag() == TAG_BOXED {
        let s = read.space_slice(kw.0);
        let idx = kw.ptr_index();
        if let Some(hdr) = s.get(idx).map(|w| w.0) {
            match hdr & HDR_SUBTAG_MASK {
                HDR_BIG_INT => {
                    let (neg, limbs) =
                        read_bigint_limbs(read, read.brand(kw)).ok_or(BadJson::MemberKey(kw))?;
                    let sign = if neg { Sign::Minus } else { Sign::Plus };
                    let num = NumBigInt::from_slice(
                        sign,
                        &limbs
                            .iter()
                            .flat_map(|&l| [l as u32, (l >> 32) as u32])
                            .collect::<Vec<u32>>(),
                    );
                    out.push(b'"');
                    out.extend_from_slice(num.to_str_radix(10).as_bytes());
                    out.push(b'"');
                    return Ok(());
                }
                HDR_FLOAT => {
                    let bits = s.get(idx + 1).ok_or(BadJson::MemberKey(kw))?.0;
                    let f = f64::from_bits(bits);
                    if !f.is_finite() {
                        return Err(BadJson::MemberKey(kw));
                    }
                    let v = if f == 0.0 { 0.0 } else { f };
                    out.push(b'"');
                    out.extend_from_slice(format_float(v).as_bytes());
                    out.push(b'"');
                    return Ok(());
                }
                _ => {}
            }
        }
    }
    Err(BadJson::MemberKey(kw))
}

fn run_encode_ejson(
    env: &CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    opts: &CoreEncodeOpts,
) -> Result<Vec<u8>, BadJson> {
    let read = env.turn_read();
    let mut out = Vec::with_capacity(128);
    let mut stack = vec![EncFrame::Value {
        word: root,
        indent: 0,
    }];

    while let Some(frame) = stack.pop() {
        match frame {
            EncFrame::AfterKey { indent, val } => {
                if opts.pretty {
                    out.extend_from_slice(b" : ");
                } else {
                    out.push(b':');
                }
                stack.push(EncFrame::Value { word: val, indent });
            }
            EncFrame::ObjMembers {
                mut pairs,
                first,
                indent,
                parent,
            } => {
                if let Some((kw, vw)) = pairs.next() {
                    if !first {
                        out.push(b',');
                    }
                    if opts.pretty {
                        out.push(b'\n');
                        out.resize(out.len() + (indent + 1) * 2, b' ');
                    }
                    stack.push(EncFrame::ObjMembers {
                        pairs,
                        first: false,
                        indent,
                        parent,
                    });
                    stack.push(EncFrame::AfterKey {
                        indent: indent + 1,
                        val: vw,
                    });
                    encode_key_bytes(env, &read, kw, opts, &mut out)?;
                } else {
                    if !first && opts.pretty {
                        out.push(b'\n');
                        out.resize(out.len() + indent * 2, b' ');
                    }
                    out.push(b'}');
                }
            }
            EncFrame::ArrayRest { tail, indent } => {
                if tail.is_nil() {
                    if opts.pretty {
                        out.push(b'\n');
                        out.resize(out.len() + indent * 2, b' ');
                    }
                    out.push(b']');
                } else if tail.tag() == TAG_CONS {
                    let (h, t) = read.as_cons(read.brand(tail)).ok_or(BadJson::Ejson(tail))?;
                    out.push(b',');
                    if opts.pretty {
                        out.push(b'\n');
                        out.resize(out.len() + (indent + 1) * 2, b' ');
                    }
                    stack.push(EncFrame::ArrayRest {
                        tail: t.raw(),
                        indent,
                    });
                    stack.push(EncFrame::Value {
                        word: h.raw(),
                        indent: indent + 1,
                    });
                } else {
                    return Err(BadJson::Ejson(tail));
                }
            }
            EncFrame::Value { word, indent } => {
                if let Some(s) = word.as_small() {
                    write_small_int(&mut out, s);
                } else if word.is_nil() {
                    out.extend_from_slice(b"[]");
                } else if let Some(aid) = word.as_atom() {
                    let s = env.meta.atoms.resolve(aid).ok_or(BadJson::Ejson(word))?;
                    match s.as_str() {
                        "true" | "false" | "null" => out.extend_from_slice(s.as_bytes()),
                        "nil" if opts.use_nil => out.extend_from_slice(b"null"),
                        other => {
                            write_json_str(&mut out, opts, other.as_bytes())
                                .map_err(|()| BadJson::String(word))?;
                        }
                    }
                } else if word.tag() == TAG_CONS {
                    let (h, t) = read.as_cons(read.brand(word)).ok_or(BadJson::Ejson(word))?;
                    out.push(b'[');
                    if opts.pretty {
                        out.push(b'\n');
                        out.resize(out.len() + (indent + 1) * 2, b' ');
                    }
                    stack.push(EncFrame::ArrayRest {
                        tail: t.raw(),
                        indent,
                    });
                    stack.push(EncFrame::Value {
                        word: h.raw(),
                        indent: indent + 1,
                    });
                } else if word.tag() == TAG_TUPLE {
                    // EJSON `{Proplist}` object representation (`{[ {K, V}, ... ]}`)
                    let bw = read.brand(word);
                    if read.tuple_arity(bw) != Some(1) {
                        return Err(BadJson::Ejson(word));
                    }
                    let mut cur = read
                        .tuple_element_1based(bw, 1)
                        .ok_or(BadJson::Ejson(word))?
                        .raw();
                    let mut pairs = Vec::new();
                    while cur.tag() == TAG_CONS {
                        let (item, next) =
                            read.as_cons(read.brand(cur)).ok_or(BadJson::Ejson(word))?;
                        if item.raw().tag() != TAG_TUPLE || read.tuple_arity(item) != Some(2) {
                            return Err(BadJson::Ejson(item.raw()));
                        }
                        let k = read
                            .tuple_element_1based(item, 1)
                            .ok_or(BadJson::Ejson(word))?
                            .raw();
                        let v = read
                            .tuple_element_1based(item, 2)
                            .ok_or(BadJson::Ejson(word))?
                            .raw();
                        pairs.push((k, v));
                        cur = next.raw();
                    }
                    if !cur.is_nil() {
                        return Err(BadJson::Ejson(word));
                    }
                    out.push(b'{');
                    stack.push(EncFrame::ObjMembers {
                        pairs: pairs.into_iter(),
                        first: true,
                        indent,
                        parent: word,
                    });
                } else if let Some(bv) = read_binary_any_offset(&read, read.brand(word)) {
                    write_json_str(&mut out, opts, bv.as_slice())
                        .map_err(|()| BadJson::String(word))?;
                } else if word.tag() == TAG_BOXED {
                    let s = read.space_slice(word.0);
                    let idx = word.ptr_index();
                    let hdr = s.get(idx).ok_or(BadJson::Ejson(word))?.0;
                    match hdr & HDR_SUBTAG_MASK {
                        HDR_FLATMAP | HDR_HAMT_NODE => {
                            let pairs = collect_map_pairs(&read, word);
                            out.push(b'{');
                            stack.push(EncFrame::ObjMembers {
                                pairs: pairs.into_iter(),
                                first: true,
                                indent,
                                parent: word,
                            });
                        }
                        HDR_FLOAT => {
                            let bits = s.get(idx + 1).ok_or(BadJson::Ejson(word))?.0;
                            let f = f64::from_bits(bits);
                            if !f.is_finite() {
                                return Err(BadJson::Ejson(word));
                            }
                            let v = if f == 0.0 { 0.0 } else { f };
                            out.extend_from_slice(format_float(v).as_bytes());
                        }
                        HDR_BIG_INT => {
                            let (neg, limbs) = read_bigint_limbs(&read, read.brand(word))
                                .ok_or(BadJson::Ejson(word))?;
                            let sign = if neg { Sign::Minus } else { Sign::Plus };
                            let num = NumBigInt::from_slice(
                                sign,
                                &limbs
                                    .iter()
                                    .flat_map(|&l| [l as u32, (l >> 32) as u32])
                                    .collect::<Vec<u32>>(),
                            );
                            out.extend_from_slice(num.to_str_radix(10).as_bytes());
                        }
                        _ => return Err(BadJson::Ejson(word)),
                    }
                } else {
                    return Err(BadJson::Ejson(word));
                }
            }
        }
    }
    Ok(out)
}

fn encode_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    doc_w: RawWord,
    opts: CoreEncodeOpts,
) -> BifRet<'call> {
    match run_encode_ejson(env, doc_w, &opts) {
        Ok(bytes) => {
            let bin_w = alloc_binary_raw(&mut env.ctx.heap, &bytes);
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, bin_w))
        }
        Err(err) => {
            let (tag_str, offender) = match err {
                BadJson::Ejson(w) => ("invalid_ejson", w),
                BadJson::String(w) => ("invalid_string", w),
                BadJson::MemberKey(w) => ("invalid_object_member_key", w),
            };
            let tag = RawWord::atom(env.meta.atoms.intern(tag_str));
            let reason = alloc_tuple(env, &[tag, offender]);
            raise_cold_raw(ExcClass::Error, reason)
        }
    }
}

fn decode_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    input_w: RawWord,
    opts: CoreDecodeOpts,
) -> BifRet<'call> {
    let input_buf = match flatten_iodata_jiffy(env, input_w) {
        Ok(b) => b,
        Err(false) => {
            let fc = RawWord::atom(env.meta.atoms.intern("function_clause"));
            return raise_cold_raw(ExcClass::Error, fc);
        }
        Err(true) => return BifRet::err(BifErr::BadArg),
    };
    let bytes = input_buf.as_slice();

    let mut parser = Parser::new_arena(opts.dedupe_keys);
    let mut arena = Vec::new();
    let mut stack: Vec<RawWord> = Vec::new();
    // jiffy's NIF returns an out-of-range number as `{bigdbl, Text}` and finishes the
    // document; its Erlang `finish_decode/1` then converts each one and raises
    // `{range, Text}`. A syntax error anywhere therefore wins, and a value
    // `dedupe_keys` dropped never raises. Each placeholder is a distinct tuple.
    let mut out_of_range: HashMap<RawWord, Vec<u8>> = HashMap::new();

    loop {
        match parser.step_arena(bytes, &mut arena) {
            Ok(ArenaStep::Finished) => break,
            Ok(ArenaStep::Event(ev)) => match ev {
                ArenaEvent::Scalar(sc) => {
                    let w = match sc {
                        ArenaScalar::Null => RawWord::atom(opts.null_atom),
                        ArenaScalar::True => RawWord::atom(ATOM_TRUE),
                        ArenaScalar::False => RawWord::atom(ATOM_FALSE),
                        ArenaScalar::Int(n) => from_i64(&mut env.ctx.heap, n),
                        ArenaScalar::Float(f) => alloc_float(env, f),
                        ArenaScalar::String(sl) => {
                            alloc_binary_raw(&mut env.ctx.heap, sl.as_bytes(bytes, &arena))
                        }
                        ArenaScalar::BigInt(sl) => {
                            let Some(bw) = alloc_bigint_decimal(env, sl.as_bytes(&arena)) else {
                                return BifRet::err(BifErr::SystemLimit);
                            };
                            bw
                        }
                        ArenaScalar::OutOfRange(sl) => {
                            let placeholder = alloc_tuple(env, &[RawWord::nil()]);
                            out_of_range.insert(placeholder, sl.as_bytes(&arena).to_vec());
                            placeholder
                        }
                    };
                    stack.push(w);
                }
                ArenaEvent::Key(sl) => {
                    let kw = alloc_binary_raw(&mut env.ctx.heap, sl.as_bytes(bytes, &arena));
                    stack.push(kw);
                }
                ArenaEvent::CloseArray { len } => {
                    let Some(start) = stack.len().checked_sub(len) else {
                        return BifRet::err(BifErr::BadArg);
                    };
                    let mut list = RawWord::nil();
                    for &item in stack[start..].iter().rev() {
                        list = alloc_cons(env, item, list);
                    }
                    stack.truncate(start);
                    stack.push(list);
                }
                ArenaEvent::CloseObject { pairs, keep } => {
                    let count = pairs * 2;
                    let Some(start) = stack.len().checked_sub(count) else {
                        return BifRet::err(BifErr::BadArg);
                    };
                    let obj_w = if pairs <= MAX_FLATMAP_ARITY {
                        let mut kv_buf = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
                        let mut n = 0usize;
                        for i in 0..pairs {
                            let kept = keep
                                .as_ref()
                                .is_none_or(|flags| flags.get(i).copied().unwrap_or(true));
                            if kept {
                                kv_buf[n] = (stack[start + i * 2], stack[start + i * 2 + 1]);
                                n += 1;
                            }
                        }
                        stack.truncate(start);
                        if opts.return_maps {
                            let unique_len = {
                                let read = env.turn_read();
                                sort_and_dedup_pairs(&read, env.meta.atoms, &mut kv_buf[..n])
                            };
                            let Some(mw) =
                                build_flatmap_stack(&mut env.ctx.heap, &kv_buf[..unique_len])
                            else {
                                return BifRet::err(BifErr::SystemLimit);
                            };
                            mw
                        } else {
                            let mut prop = RawWord::nil();
                            for &(k, v) in kv_buf[..n].iter().rev() {
                                let pair = alloc_tuple(env, &[k, v]);
                                prop = alloc_cons(env, pair, prop);
                            }
                            alloc_tuple(env, &[prop])
                        }
                    } else {
                        let mut kv = Vec::with_capacity(pairs);
                        for i in 0..pairs {
                            let kept = keep
                                .as_ref()
                                .is_none_or(|flags| flags.get(i).copied().unwrap_or(true));
                            if kept {
                                kv.push((stack[start + i * 2], stack[start + i * 2 + 1]));
                            }
                        }
                        stack.truncate(start);
                        if opts.return_maps {
                            let Some(mw) = build_map_from_pairs(env, kv) else {
                                return BifRet::err(BifErr::SystemLimit);
                            };
                            mw
                        } else {
                            let mut prop = RawWord::nil();
                            for (k, v) in kv.into_iter().rev() {
                                let pair = alloc_tuple(env, &[k, v]);
                                prop = alloc_cons(env, pair, prop);
                            }
                            alloc_tuple(env, &[prop])
                        }
                    };
                    stack.push(obj_w);
                }
            },
            Err(Failure::Syntax { position, kind }) => {
                let pos_w = from_i64(&mut env.ctx.heap, position as i64);
                let kind_w = RawWord::atom(env.meta.atoms.intern(kind));
                let reason = alloc_tuple(env, &[pos_w, kind_w]);
                return raise_cold_raw(ExcClass::Error, reason);
            }
            Err(Failure::Allocation) => return BifRet::err(BifErr::SystemLimit),
        }
    }

    let trailer_pos = match parser.finish(bytes, opts.return_trailer) {
        Ok(tp) => tp,
        Err(Failure::Syntax { position, kind }) => {
            let pos_w = from_i64(&mut env.ctx.heap, position as i64);
            let kind_w = RawWord::atom(env.meta.atoms.intern(kind));
            let reason = alloc_tuple(env, &[pos_w, kind_w]);
            return raise_cold_raw(ExcClass::Error, reason);
        }
        Err(Failure::Allocation) => return BifRet::err(BifErr::SystemLimit),
    };

    let Some(res_w) = stack.pop() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !out_of_range.is_empty()
        && let Some(text) = first_out_of_range(env, res_w, &out_of_range)
    {
        let tag = RawWord::atom(env.meta.atoms.intern("range"));
        let txt = alloc_binary_raw(&mut env.ctx.heap, &text);
        let reason = alloc_tuple(env, &[tag, txt]);
        return raise_cold_raw(ExcClass::Error, reason);
    }
    if let Some(pos) = trailer_pos {
        let tag = RawWord::atom(env.meta.atoms.intern("has_trailer"));
        let tr = alloc_binary_raw(&mut env.ctx.heap, &bytes[pos..]);
        let tup = alloc_tuple(env, &[tag, res_w, tr]);
        BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
    } else {
        BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, res_w))
    }
}

/// The text of the first out-of-range placeholder `jiffy:finish_decode/1` would reach:
/// arrays left to right, a `{Pairs}` object's values in order, and a map's values in
/// `maps:map/2` iteration order.
fn first_out_of_range(
    env: &CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    placeholders: &HashMap<RawWord, Vec<u8>>,
) -> Option<Vec<u8>> {
    use dreamvm_core_heap::ets_full::TermSource as _;
    // The heap view also reads terms this decode spilled to the overflow region.
    let heap = &env.ctx.heap;
    let cell = |w: RawWord| match heap.object_tail(w, TAG_CONS) {
        Some([head, tail, ..]) => Some((*head, *tail)),
        _ => None,
    };
    let mut stack = vec![root];
    while let Some(term) = stack.pop() {
        if let Some(text) = placeholders.get(&term) {
            return Some(text.clone());
        }
        let mut children = Vec::new();
        match heap.ptr_tag(term) {
            Some(TAG_CONS) => {
                let mut cur = term;
                while let Some((head, tail)) = cell(cur) {
                    children.push(head);
                    cur = tail;
                }
            }
            Some(TAG_TUPLE) => {
                // `{Pairs}`: each `{Key, Value}`'s value.
                if let Some([_, pairs]) = heap.object_tail(term, TAG_TUPLE).and_then(|t| t.get(..2))
                {
                    let mut cur = *pairs;
                    while let Some((pair, tail)) = cell(cur) {
                        if let Some([_, _, value]) =
                            heap.object_tail(pair, TAG_TUPLE).and_then(|t| t.get(..3))
                        {
                            children.push(*value);
                        }
                        cur = tail;
                    }
                }
            }
            Some(TAG_BOXED) => children.extend(
                dreamvm_core_heap::compare::map_pairs_in_source(heap, term)
                    .into_iter()
                    .map(|(_, value)| value),
            ),
            _ => {}
        }
        stack.extend(children.into_iter().rev());
    }
    None
}

fn cbif_jiffy_encode_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [doc] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    encode_impl(env, doc.raw(BIF_RAW), CoreEncodeOpts::default())
}

fn cbif_jiffy_encode_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [doc, opts_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(opts) = parse_encode_opts(env, opts_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    encode_impl(env, doc.raw(BIF_RAW), opts)
}

fn cbif_jiffy_decode_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [input] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let opts = CoreDecodeOpts {
        return_maps: false,
        return_trailer: false,
        dedupe_keys: false,
        null_atom: env.meta.atoms.intern("null"),
    };
    decode_impl(env, input.raw(BIF_RAW), opts)
}

fn cbif_jiffy_decode_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [input, opts_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let opts = match parse_decode_opts(env, opts_v.raw(BIF_RAW)) {
        Ok(o) => o,
        Err(DecodeOptParseErr::NotAList) => {
            let fc = RawWord::atom(env.meta.atoms.intern("function_clause"));
            return raise_cold_raw(ExcClass::Error, fc);
        }
        Err(DecodeOptParseErr::BadArg) => return BifRet::err(BifErr::BadArg),
    };
    decode_impl(env, input.raw(BIF_RAW), opts)
}

macro_rules! submit_jiffy {
    ($name:literal, $arity:literal, $func:ident) => {
        inventory::submit! {
            CoreBifRegistration {
                module: "jiffy",
                function: $name,
                arity: $arity,
                base_cost: 10,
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

submit_jiffy!("encode", 1, cbif_jiffy_encode_1);
submit_jiffy!("encode", 2, cbif_jiffy_encode_2);
submit_jiffy!("decode", 1, cbif_jiffy_decode_1);
submit_jiffy!("decode", 2, cbif_jiffy_decode_2);

/// Link anchor retaining all 4 `jiffy` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_jiffy_encode_1 as *const (),
        cbif_jiffy_encode_2 as *const (),
        cbif_jiffy_decode_1 as *const (),
        cbif_jiffy_decode_2 as *const (),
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

    /// The first out-of-range placeholder is the first one reached in document order (arrays
    /// left to right, a `{Pairs}` object's values in order), whatever the placeholders'
    /// number or the order they were recorded in: the lookup is by term, not by position.
    #[test]
    fn first_out_of_range_is_the_first_placeholder_in_document_order() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1 << 12, 0);
        owner
            .with_bif_ctx(|ctx| {
                let env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let heap = &mut env.ctx.heap;
                let placeholders: Vec<RawWord> = (0..64)
                    .map(|_| heap.alloc_tuple(&[RawWord::nil()]))
                    .collect();
                // Recorded in reverse of document order, so a scan of the table in recorded
                // order would answer with the wrong one.
                let recorded: HashMap<RawWord, Vec<u8>> = placeholders
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(i, &w)| (w, i.to_string().into_bytes()))
                    .collect();
                // Plain values come first, so each of them misses every placeholder.
                let items: Vec<RawWord> = (0..64)
                    .map(RawWord::small)
                    .chain(placeholders.iter().copied())
                    .collect();
                let in_order = items
                    .iter()
                    .rev()
                    .fold(RawWord::nil(), |tail, &item| heap.alloc_cons(item, tail));
                // A placeholder nested in an array that precedes a later one wins over it.
                let nested = heap.alloc_cons(placeholders[5], RawWord::nil());
                let tail = heap.alloc_cons(placeholders[1], RawWord::nil());
                let nested_first = heap.alloc_cons(nested, tail);
                let plain = heap.alloc_cons(RawWord::small(1), RawWord::nil());

                let first = |root| first_out_of_range(&env, root, &recorded);
                assert_eq!(first(in_order).as_deref(), Some(&b"0"[..]));
                assert_eq!(first(nested_first).as_deref(), Some(&b"5"[..]));
                // A document with none of them has nothing out of range.
                assert_eq!(first(plain), None);
            })
            .expect("bif ctx");
    }
}
