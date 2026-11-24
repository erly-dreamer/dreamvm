//! Zero-copy `erly-term-hash::TermSource` adapter over [`TurnRead`] (`erlang:phash2/1,2` and
//! `erlang:phash/2`).
//!
//! Eliminates binary `.to_vec()` copies on `RefcBin` / byte-aligned `SubBin` / top-level
//! `HeapBin` inputs, eliminates `collect_map_pairs` `Vec` allocations on `FlatMap` and CHAMP
//! `HDR_HAMT_NODE` maps, and bypasses `AtomTable::with_read_slice` when hashing non-atom scalar
//! or binary terms.

use std::borrow::Cow;

use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, EMPTY_TUPLE_RAW, FunIdentityTable, HDR_BIG_INT, HDR_CLOSURE,
    HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HeaderWord, RawWord,
    TAG_BOXED, TAG_CONS, TAG_TUPLE, erly_bridge, local_fun_entry,
};
use erly_symbols::term_hash::{
    BigInteger, BitString, HashError, HashOutcome, RecordField, RecordValueOrder, TermSource,
    TermView, make_hash2, phash_range,
};

use crate::binary::{BinView, ON_HEAP_BIN_LIMIT, read_binary, read_bits_be_u64};
use crate::etf_wire::local_ref_wire_numbers;
use crate::hamt::{HAMT_MAX_PATH, HamtNodeView, decode_hamt_node, hamt_head_size};
use crate::region::TurnRead;

const MAX_INLINE_BIG_BYTES: usize = 64;

enum RootInlineKind<'a> {
    None,
    Binary(&'a [u8]),
    BigInt { negative: bool, bytes: &'a [u8] },
}

/// Zero-copy [`TermSource`] backed directly by [`TurnRead`].
pub struct TurnReadHashSource<'a, 'turn> {
    read: &'a TurnRead<'a, 'turn>,
    atoms: &'a [String],
    funs: Option<&'a FunIdentityTable>,
    root: RawWord,
    root_inline: RootInlineKind<'a>,
}

impl<'a, 'turn> TurnReadHashSource<'a, 'turn> {
    /// Creates a borrowed portable-hash source over `read`, `atoms`, and optional `funs`.
    #[inline]
    pub const fn new(
        read: &'a TurnRead<'a, 'turn>,
        atoms: &'a [String],
        funs: Option<&'a FunIdentityTable>,
        root: RawWord,
    ) -> Self {
        Self {
            read,
            atoms,
            funs,
            root,
            root_inline: RootInlineKind::None,
        }
    }

    #[inline]
    fn atom_bytes(&self, atom_id: u32) -> Result<&'a [u8], HashError> {
        self.atoms
            .get(atom_id as usize)
            .map(String::as_bytes)
            .ok_or(HashError::InvalidSource {
                detail: "unknown atom id",
            })
    }
}

impl<'a, 'turn> TermSource<'a> for TurnReadHashSource<'a, 'turn> {
    type Node = RawWord;

    #[inline(always)]
    fn root(&'a self) -> Self::Node {
        self.root
    }

    fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
        if let Some(i) = node.as_small() {
            return Ok(TermView::Integer(i));
        }
        if node.is_nil() {
            return Ok(TermView::Nil);
        }
        if node.0 == EMPTY_TUPLE_RAW {
            return Ok(TermView::Tuple { arity: 0 });
        }
        if let Some(atom_id) = node.as_atom() {
            return Ok(TermView::Atom(self.atom_bytes(atom_id)?));
        }
        if let Some((_, _, local_id)) = node.as_pid() {
            return Ok(TermView::Pid(local_id));
        }
        if let Some(number) = node.as_port_number() {
            return Ok(TermView::Port(number));
        }
        if node == self.root {
            match self.root_inline {
                RootInlineKind::None => {}
                RootInlineKind::Binary(bytes) => return Ok(TermView::Binary(bytes)),
                RootInlineKind::BigInt { negative, bytes } => {
                    return Ok(TermView::BigInteger(BigInteger {
                        negative,
                        magnitude_le: Cow::Borrowed(bytes),
                    }));
                }
            }
        }
        if node.tag() == TAG_CONS {
            let (h, t) = self
                .read
                .as_cons(self.read.brand(node))
                .ok_or(HashError::InvalidSource { detail: "bad cons" })?;
            return Ok(TermView::Cons {
                head: h.raw(),
                tail: t.raw(),
            });
        }
        if node.tag() == TAG_TUPLE {
            let hdr = self
                .read
                .space_slice(node.0)
                .get(node.ptr_index())
                .ok_or(HashError::InvalidSource {
                    detail: "bad tuple",
                })?
                .0;
            return Ok(TermView::Tuple {
                arity: RawWord::header_payload(hdr),
            });
        }
        if node.tag() == TAG_BOXED {
            let s = self.read.space_slice(node.0);
            let idx = node.ptr_index();
            let hdr = s
                .get(idx)
                .ok_or(HashError::InvalidSource {
                    detail: "bad boxed",
                })?
                .0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_FLOAT => {
                    let bits = s
                        .get(idx + 1)
                        .ok_or(HashError::InvalidSource {
                            detail: "bad float",
                        })?
                        .0;
                    return Ok(TermView::Float(f64::from_bits(bits)));
                }
                HDR_BIG_INT => {
                    let limb_count = RawWord::header_payload(hdr);
                    let limbs =
                        s.get(idx + 1..idx + 1 + limb_count)
                            .ok_or(HashError::InvalidSource {
                                detail: "bad bigint",
                            })?;
                    let mut mag_bytes = Vec::with_capacity(limb_count * 8);
                    for w in limbs {
                        mag_bytes.extend_from_slice(&w.0.to_le_bytes());
                    }
                    return Ok(TermView::BigInteger(BigInteger {
                        negative: RawWord::big_int_is_negative(hdr),
                        magnitude_le: Cow::Owned(mag_bytes),
                    }));
                }
                HDR_LOCAL_REF | HDR_COLD_HANDLE => {
                    let word1 = s
                        .get(idx + 1)
                        .ok_or(HashError::InvalidSource { detail: "bad ref" })?
                        .0;
                    let [first, _, _] = local_ref_wire_numbers(hdr, word1);
                    return Ok(TermView::Reference(first));
                }
                HDR_EXTERNAL_ID => {
                    let tail = s.get(idx..).ok_or(HashError::InvalidSource {
                        detail: "bad external identity",
                    })?;
                    if let Some((_, ids, _)) = erly_bridge::external_ref_parts(tail) {
                        return Ok(TermView::Reference(ids[0]));
                    }
                    let word1 = tail.get(1).ok_or(HashError::InvalidSource {
                        detail: "bad external identity",
                    })?;
                    match HeaderWord(hdr).flags() & 0b11 {
                        0 => return Ok(TermView::Pid(word1.0 as u32)),
                        1 => return Ok(TermView::Port(word1.0)),
                        _ => {}
                    }
                }
                HDR_FLATMAP => {
                    return Ok(TermView::Map {
                        size: RawWord::header_payload(hdr),
                    });
                }
                HDR_HAMT_NODE => {
                    let tail = s
                        .get(idx..)
                        .ok_or(HashError::InvalidSource { detail: "bad hamt" })?;
                    let size = hamt_head_size(tail).ok_or(HashError::InvalidSource {
                        detail: "bad hamt head",
                    })?;
                    return Ok(TermView::Map { size });
                }
                HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                    if let Some(bv) = read_binary(self.read, self.read.brand(node)) {
                        return match bv {
                            BinView::Borrowed(slice) => Ok(TermView::Binary(slice)),
                            BinView::Inline { buf, len } => {
                                let byte_len = len as usize;
                                Ok(TermView::BitString(BitString {
                                    bytes: Cow::Owned(buf[..byte_len].to_vec()),
                                    bit_len: byte_len * 8,
                                }))
                            }
                            BinView::Owned(vec) => {
                                let bit_len = vec.len() * 8;
                                Ok(TermView::BitString(BitString {
                                    bytes: Cow::Owned(vec),
                                    bit_len,
                                }))
                            }
                        };
                    }
                    let (bytes_w, rem_bits) = if (hdr & HDR_SUBTAG_MASK) == HDR_SUB_BIN {
                        let b = s.get(idx + 3).map_or(0, |w| w.0 as usize);
                        let (r, _) = RawWord::sub_bin_rem_bits(hdr);
                        (b, r as usize)
                    } else {
                        (RawWord::header_payload(hdr), 0)
                    };
                    let total_bits = bytes_w * 8 + rem_bits;
                    let mut packed = Vec::with_capacity(total_bits.div_ceil(8));
                    let mut pos = 0usize;
                    while pos < total_bits {
                        let chunk = (total_bits - pos).min(8);
                        let v = read_bits_be_u64(self.read, self.read.brand(node), pos, chunk)
                            .ok_or(HashError::InvalidSource {
                                detail: "bad bitstring",
                            })?;
                        packed.push((v as u8) << (8 - chunk));
                        pos += chunk;
                    }
                    return Ok(TermView::BitString(BitString {
                        bytes: Cow::Owned(packed),
                        bit_len: total_bits,
                    }));
                }
                HDR_CLOSURE => {
                    let flags = ((hdr >> 7) & 0xFF) as u8;
                    let packed = s.get(idx + 1).map_or(0, |w| w.0);
                    if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                        let m_id = (packed >> 32) as usize;
                        let f_id = (packed as u32) as usize;
                        let arity = s.get(idx + 2).and_then(|w| w.as_small()).unwrap_or(0) as u32;
                        let m = self.atoms.get(m_id).map_or(&b""[..], String::as_bytes);
                        let f = self.atoms.get(f_id).map_or(&b""[..], String::as_bytes);
                        return Ok(TermView::ExternalFun {
                            module: m,
                            function: f,
                            arity,
                        });
                    }
                    let entry =
                        local_fun_entry(&s[idx..], self.funs).ok_or(HashError::InvalidSource {
                            detail: "unknown fun entry",
                        })?;
                    return Ok(TermView::LocalFun {
                        module: self.atom_bytes(entry.module_atom)?,
                        index: entry.index as u32,
                        old_uniq: entry.old_uniq.unwrap_or(0) as u32,
                        env_len: entry.env_len,
                    });
                }
                HDR_NATIVE_REC => {
                    let packed = s
                        .get(idx + 1)
                        .ok_or(HashError::InvalidSource {
                            detail: "bad native record",
                        })?
                        .0;
                    return Ok(TermView::NativeRecord {
                        module: self.atom_bytes((packed >> 32) as u32)?,
                        name: self.atom_bytes(packed as u32)?,
                        exported: RawWord::native_rec_is_exported(hdr),
                        field_count: RawWord::header_payload(hdr),
                        value_order: RecordValueOrder::AtomTableIndex,
                    });
                }
                _ => {}
            }
        }
        Err(HashError::UnsupportedTerm { kind: "internal" })
    }

    fn record_field(
        &'a self,
        node: Self::Node,
        index: usize,
    ) -> Option<RecordField<'a, Self::Node>> {
        let record = self.read.space_slice(node.0).get(node.ptr_index()..)?;
        let keys = *record.get(2)?;
        let value = *record.get(3 + index)?;
        let atom_id = self
            .read
            .tuple_element_1based(self.read.brand(keys), index + 1)?
            .raw()
            .as_atom()?;
        Some(RecordField {
            name: self.atom_bytes(atom_id).ok()?,
            atom_table_index: Some(atom_id),
            value,
        })
    }

    #[inline]
    fn tuple_element(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        self.read
            .tuple_element_1based(self.read.brand(node), index + 1)
            .map(|bw| bw.raw())
    }

    fn for_each_map_pair<F>(
        &'a self,
        node: Self::Node,
        size: usize,
        mut visit: F,
    ) -> Result<(), HashError>
    where
        F: FnMut(Self::Node, Self::Node),
    {
        if size == 0 {
            return Ok(());
        }
        let s = self.read.space_slice(node.0);
        let tail = s
            .get(node.ptr_index()..)
            .ok_or(HashError::InvalidSource { detail: "bad map" })?;
        let hdr = tail
            .first()
            .ok_or(HashError::InvalidSource { detail: "bad map" })?
            .0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_FLATMAP => {
                let arity = RawWord::header_payload(hdr);
                let kt_word = *tail.get(1).ok_or(HashError::InvalidSource {
                    detail: "bad flatmap",
                })?;
                if kt_word.tag() != TAG_TUPLE {
                    return Err(HashError::InvalidSource {
                        detail: "bad flatmap keys",
                    });
                }
                let kt_slice = self.read.space_slice(kt_word.0);
                let kt_idx = kt_word.ptr_index();
                let keys = kt_slice.get(kt_idx + 1..kt_idx + 1 + arity).ok_or(
                    HashError::InvalidSource {
                        detail: "bad flatmap keys",
                    },
                )?;
                let vals = tail.get(2..2 + arity).ok_or(HashError::InvalidSource {
                    detail: "bad flatmap vals",
                })?;
                for i in (0..arity).rev() {
                    visit(keys[i], vals[i]);
                }
                Ok(())
            }
            HDR_HAMT_NODE => {
                let mut stack_buf = [RawWord::nil(); (HAMT_MAX_PATH + 1) * 4];
                let mut stack_len = 1usize;
                stack_buf[0] = node;
                let mut spill: Vec<RawWord> = Vec::new();

                while stack_len > 0 || !spill.is_empty() {
                    let cur = if let Some(w) = spill.pop() {
                        w
                    } else {
                        stack_len -= 1;
                        stack_buf[stack_len]
                    };
                    if cur.tag() != TAG_BOXED {
                        return Err(HashError::InvalidSource {
                            detail: "bad hamt node",
                        });
                    }
                    let ntail = self.read.space_slice(cur.0).get(cur.ptr_index()..).ok_or(
                        HashError::InvalidSource {
                            detail: "bad hamt node",
                        },
                    )?;
                    let view = decode_hamt_node(ntail).ok_or(HashError::InvalidSource {
                        detail: "bad hamt node",
                    })?;
                    match view {
                        HamtNodeView::Champ {
                            inline_kvs,
                            subnodes,
                            ..
                        } => {
                            let (pairs, _) = inline_kvs.as_chunks::<2>();
                            for &[k, v] in pairs.iter().rev() {
                                visit(k, v);
                            }
                            for &sub in subnodes {
                                if spill.is_empty() && stack_len < stack_buf.len() {
                                    stack_buf[stack_len] = sub;
                                    stack_len += 1;
                                } else {
                                    spill.push(sub);
                                }
                            }
                        }
                        HamtNodeView::Collision { inline_kvs, .. } => {
                            let (pairs, _) = inline_kvs.as_chunks::<2>();
                            for &[k, v] in pairs.iter().rev() {
                                visit(k, v);
                            }
                        }
                    }
                }
                Ok(())
            }
            _ => Err(HashError::InvalidSource { detail: "bad map" }),
        }
    }

    fn fun_environment(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let words = self.read.space_slice(node.0).get(node.ptr_index()..)?;
        let entry = local_fun_entry(words, self.funs)?;
        words.get(entry.env_start + index).copied()
    }
}

/// Inspects `term` to detect whether it can be hashed without acquiring `AtomTable::with_read_slice`
/// and unpacks top-level inline `HeapBin` / small `BigInt` bytes onto the caller's stack.
fn classify_root_fast<'a>(
    read: &'a TurnRead<'a, '_>,
    term: RawWord,
    inline_bin_buf: &'a mut [u8; ON_HEAP_BIN_LIMIT],
    inline_big_buf: &'a mut [u8; MAX_INLINE_BIG_BYTES],
) -> (
    bool, /* needs_atoms */
    RootInlineKind<'a>,
    u32, /* bin_bytes */
) {
    if term.as_small().is_some()
        || term.is_nil()
        || term.0 == EMPTY_TUPLE_RAW
        || term.as_pid().is_some()
        || term.as_port_number().is_some()
    {
        return (false, RootInlineKind::None, 0);
    }
    if term.as_atom().is_some() {
        return (true, RootInlineKind::None, 0);
    }
    if term.tag() == TAG_BOXED {
        let s = read.space_slice(term.0);
        let idx = term.ptr_index();
        if let Some(&hdr_w) = s.get(idx) {
            let hdr = hdr_w.0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_FLOAT | HDR_LOCAL_REF | HDR_COLD_HANDLE | HDR_EXTERNAL_ID => {
                    return (false, RootInlineKind::None, 0);
                }
                HDR_BIG_INT => {
                    let limb_count = RawWord::header_payload(hdr);
                    if limb_count * 8 <= MAX_INLINE_BIG_BYTES
                        && let Some(limbs) = s.get(idx + 1..idx + 1 + limb_count)
                    {
                        for (i, w) in limbs.iter().enumerate() {
                            inline_big_buf[i * 8..(i + 1) * 8].copy_from_slice(&w.0.to_le_bytes());
                        }
                        return (
                            false,
                            RootInlineKind::BigInt {
                                negative: RawWord::big_int_is_negative(hdr),
                                bytes: &inline_big_buf[..limb_count * 8],
                            },
                            0,
                        );
                    }
                    return (false, RootInlineKind::None, 0);
                }
                HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                    if let Some(bv) = read_binary(read, read.brand(term)) {
                        match bv {
                            BinView::Borrowed(slice) => {
                                return (false, RootInlineKind::Binary(slice), slice.len() as u32);
                            }
                            BinView::Inline { buf, len } => {
                                let n = len as usize;
                                inline_bin_buf[..n].copy_from_slice(&buf[..n]);
                                return (
                                    false,
                                    RootInlineKind::Binary(&inline_bin_buf[..n]),
                                    n as u32,
                                );
                            }
                            BinView::Owned(_) => {}
                        }
                    }
                    return (false, RootInlineKind::None, 0);
                }
                _ => {}
            }
        }
    }
    (true, RootInlineKind::None, 0)
}

/// Computes OTP's 32-bit `make_hash2` word plus visited node count and top-level binary byte count
/// (for reduction billing), with zero `.to_vec()` copies on binaries and zero `Vec` allocations on
/// maps.
pub fn make_hash2_turn_read(
    read: &TurnRead<'_, '_>,
    atoms: &AtomTable,
    term: RawWord,
) -> Result<(HashOutcome, u32), HashError> {
    let mut inline_bin = [0u8; ON_HEAP_BIN_LIMIT];
    let mut inline_big = [0u8; MAX_INLINE_BIG_BYTES];
    let (needs_atoms, root_inline, bin_bytes) =
        classify_root_fast(read, term, &mut inline_bin, &mut inline_big);

    if !needs_atoms {
        let src = TurnReadHashSource {
            read,
            atoms: &[],
            funs: None,
            root: term,
            root_inline,
        };
        let outcome = make_hash2(&src)?;
        return Ok((outcome, bin_bytes));
    }

    let outcome = atoms.with_read_slice(|atom_slice| {
        let src = TurnReadHashSource {
            read,
            atoms: atom_slice,
            funs: atoms.fun_table(),
            root: term,
            root_inline: RootInlineKind::None,
        };
        make_hash2(&src)
    })?;
    Ok((outcome, 0))
}

/// Computes `erlang:phash2/1` (`27`-bit OTP portable hash) directly over [`TurnRead`].
#[inline]
pub fn phash2_turn_read(
    read: &TurnRead<'_, '_>,
    atoms: &AtomTable,
    term: RawWord,
) -> Result<u32, HashError> {
    let (outcome, _) = make_hash2_turn_read(read, atoms, term)?;
    Ok(outcome.hash & ((1u32 << 27) - 1))
}

/// Computes legacy `erlang:phash/2` (`1..=range`) directly over [`TurnRead`].
pub fn phash_range_turn_read(
    read: &TurnRead<'_, '_>,
    atoms: &AtomTable,
    term: RawWord,
    range: u64,
) -> Result<Option<u64>, HashError> {
    let mut inline_bin = [0u8; ON_HEAP_BIN_LIMIT];
    let mut inline_big = [0u8; MAX_INLINE_BIG_BYTES];
    let (needs_atoms, root_inline, _) =
        classify_root_fast(read, term, &mut inline_bin, &mut inline_big);

    if !needs_atoms {
        let src = TurnReadHashSource {
            read,
            atoms: &[],
            funs: None,
            root: term,
            root_inline,
        };
        return phash_range(&src, range);
    }

    atoms.with_read_slice(|atom_slice| {
        let src = TurnReadHashSource {
            read,
            atoms: atom_slice,
            funs: atoms.fun_table(),
            root: term,
            root_inline: RootInlineKind::None,
        };
        phash_range(&src, range)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::{alloc_binary_raw, alloc_sub_bin_raw};
    use crate::flatmap::alloc_flatmap_pairs_raw;
    use crate::hamt::{alloc_empty_hamt_raw, hamt_insert_raw};
    use crate::region::RegionOwner;

    #[test]
    fn turn_read_hash_source_hashes_binaries_and_champ_maps_zero_copy() {
        let atoms = AtomTable::new();
        let hello_atom = atoms.intern("hello");
        let world_atom = atoms.intern("world");

        let mut owner = RegionOwner::with_capacity(1 << 16, 1024);
        let ((small_bin, refc_bin, sub_bin, flat_map, champ_map), _) = owner
            .with_heap_mut(|heap| {
                let payload: Vec<u8> = (0..200u8).map(|i| i.wrapping_mul(13)).collect();
                let refc = alloc_binary_raw(heap, &payload);
                let sub = alloc_sub_bin_raw(heap, 0, 0, refc, 10, 48).unwrap();
                let small = alloc_binary_raw(heap, &payload[10..58]);

                let flat = alloc_flatmap_pairs_raw(
                    heap,
                    &[
                        (RawWord::atom(hello_atom), RawWord::small(1)),
                        (RawWord::atom(world_atom), RawWord::small(2)),
                    ],
                )
                .unwrap();

                let mut champ = alloc_empty_hamt_raw(heap);
                for k in 1..=64i64 {
                    champ = hamt_insert_raw(heap, champ, RawWord::small(k), RawWord::small(k * 3))
                        .unwrap();
                }
                (small, refc, sub, flat, champ)
            })
            .unwrap();

        owner
            .with_turn_read(champ_map, |read, _| {
                // `HeapBin` and `SubBin` over `RefcBin` with identical 48 bytes must produce identical `phash2`!
                let h_small = phash2_turn_read(read, &atoms, small_bin).unwrap();
                let (out_sub, sub_bytes) = make_hash2_turn_read(read, &atoms, sub_bin).unwrap();
                assert_eq!(sub_bytes, 48);
                assert_eq!(h_small, out_sub.hash & ((1u32 << 27) - 1));

                let (_, refc_bytes) = make_hash2_turn_read(read, &atoms, refc_bin).unwrap();
                assert_eq!(refc_bytes, 200);

                // `FlatMap` and CHAMP `HDR_HAMT_NODE` hash deterministically without allocating `collect_map_pairs` Vecs.
                let h_flat = phash2_turn_read(read, &atoms, flat_map).unwrap();
                let h_champ = phash2_turn_read(read, &atoms, champ_map).unwrap();
                assert_ne!(h_flat, h_champ);
                assert_eq!(h_champ, phash2_turn_read(read, &atoms, champ_map).unwrap());
            })
            .unwrap();
    }
}
