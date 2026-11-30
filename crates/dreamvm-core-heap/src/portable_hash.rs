//! Portable OTP term hashing directly over [`TurnRead`] for `phash2` and `phash`.
//!
//! Borrows byte-aligned off-heap binaries and traverses maps without collecting
//! their pairs. Small root binaries unpack on the stack. Packed or shifted
//! windows materialize only the bytes needed by the hash.

use std::borrow::Cow;
use std::sync::atomic::{AtomicU32, Ordering};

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

use crate::binary::{BinView, read_binary};
use crate::etf_wire::{local_ref_wire_numbers, read_bitstring};
use crate::hamt::{HAMT_MAX_PATH, HamtNodeView, decode_hamt_node, hamt_head_size};
use crate::region::TurnRead;

const MAX_INLINE_BIG_BYTES: usize = 64;

enum RootView<'a> {
    None,
    Binary(BinView<'a>),
    BigInt { negative: bool, bytes: &'a [u8] },
}

/// [`TermSource`] backed directly by [`TurnRead`].
pub struct TurnReadHashSource<'a, 'turn> {
    read: &'a TurnRead<'a, 'turn>,
    atoms: &'a [String],
    funs: Option<&'a FunIdentityTable>,
    root: RawWord,
    root_view: RootView<'a>,
    binary_bytes: AtomicU32,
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
            root_view: RootView::None,
            binary_bytes: AtomicU32::new(0),
        }
    }

    #[inline]
    fn count_binary_bytes(&self, len: usize) {
        // Billing reads the counter after its private, synchronous traversal.
        let bytes = self.binary_bytes.load(Ordering::Relaxed);
        self.binary_bytes.store(
            bytes.saturating_add(u32::try_from(len).unwrap_or(u32::MAX)),
            Ordering::Relaxed,
        );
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
            match &self.root_view {
                RootView::None => {}
                RootView::Binary(view) => {
                    let bytes = view.as_slice();
                    self.count_binary_bytes(bytes.len());
                    return Ok(TermView::Binary(bytes));
                }
                RootView::BigInt { negative, bytes } => {
                    return Ok(TermView::BigInteger(BigInteger {
                        negative: *negative,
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
                    let (bytes, bit_len) =
                        read_bitstring(self.read, node).ok_or(HashError::InvalidSource {
                            detail: "bad bitstring",
                        })?;
                    self.count_binary_bytes(bytes.len());
                    return Ok(TermView::BitString(BitString { bytes, bit_len }));
                }
                HDR_CLOSURE => {
                    let flags = ((hdr >> 7) & 0xFF) as u8;
                    let packed = s.get(idx + 1).map_or(0, |w| w.0);
                    if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                        let arity = s
                            .get(idx + 2)
                            .and_then(|w| w.as_small())
                            .and_then(|a| u32::try_from(a).ok())
                            .ok_or(HashError::InvalidSource {
                                detail: "bad external fun arity",
                            })?;
                        return Ok(TermView::ExternalFun {
                            module: self.atom_bytes((packed >> 32) as u32)?,
                            function: self.atom_bytes(packed as u32)?,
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
    inline_big_buf: &'a mut [u8; MAX_INLINE_BIG_BYTES],
) -> (bool, RootView<'a>) {
    if term.as_small().is_some()
        || term.is_nil()
        || term.0 == EMPTY_TUPLE_RAW
        || term.as_pid().is_some()
        || term.as_port_number().is_some()
    {
        return (false, RootView::None);
    }
    if term.as_atom().is_some() {
        return (true, RootView::None);
    }
    if term.tag() == TAG_BOXED {
        let s = read.space_slice(term.0);
        let idx = term.ptr_index();
        if let Some(&hdr_w) = s.get(idx) {
            let hdr = hdr_w.0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_FLOAT | HDR_LOCAL_REF | HDR_COLD_HANDLE | HDR_EXTERNAL_ID => {
                    return (false, RootView::None);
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
                            RootView::BigInt {
                                negative: RawWord::big_int_is_negative(hdr),
                                bytes: &inline_big_buf[..limb_count * 8],
                            },
                        );
                    }
                    return (false, RootView::None);
                }
                HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                    let inline = read_binary(read, read.brand(term))
                        .map_or(RootView::None, RootView::Binary);
                    return (false, inline);
                }
                _ => {}
            }
        }
    }
    (true, RootView::None)
}

/// Computes OTP's 32-bit `make_hash2` word and work counts for reduction billing.
/// Binary work counts the bytes inspected by the traversal, including binary
/// probes during list classification. Partial bytes count as one byte.
pub fn make_hash2_turn_read(
    read: &TurnRead<'_, '_>,
    atoms: &AtomTable,
    term: RawWord,
) -> Result<(HashOutcome, u32), HashError> {
    let mut inline_big = [0u8; MAX_INLINE_BIG_BYTES];
    let (needs_atoms, root_view) = classify_root_fast(read, term, &mut inline_big);

    if !needs_atoms {
        let src = TurnReadHashSource {
            read,
            atoms: &[],
            funs: None,
            root: term,
            root_view,
            binary_bytes: AtomicU32::new(0),
        };
        return Ok((make_hash2(&src)?, src.binary_bytes.load(Ordering::Relaxed)));
    }

    atoms.with_read_slice(|atom_slice| {
        let src = TurnReadHashSource {
            read,
            atoms: atom_slice,
            funs: atoms.fun_table(),
            root: term,
            root_view: RootView::None,
            binary_bytes: AtomicU32::new(0),
        };
        Ok((make_hash2(&src)?, src.binary_bytes.load(Ordering::Relaxed)))
    })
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
    let mut inline_big = [0u8; MAX_INLINE_BIG_BYTES];
    let (needs_atoms, root_view) = classify_root_fast(read, term, &mut inline_big);

    if !needs_atoms {
        let src = TurnReadHashSource {
            read,
            atoms: &[],
            funs: None,
            root: term,
            root_view,
            binary_bytes: AtomicU32::new(0),
        };
        return phash_range(&src, range);
    }

    atoms.with_read_slice(|atom_slice| {
        let src = TurnReadHashSource {
            read,
            atoms: atom_slice,
            funs: atoms.fun_table(),
            root: term,
            root_view: RootView::None,
            binary_bytes: AtomicU32::new(0),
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
    fn portable_hash_counts_logical_binary_work_in_compounds() {
        let atoms = AtomTable::new();
        let mut packed = vec![RawWord(u64::from_le_bytes([0x96; 8])); 176];
        packed[0] = RawWord::heap_bin_header(1400);
        let packed_bin = RawWord::direct(TAG_BOXED, dreamvm_core_word::SPACE_LITERAL, 0);
        let mut owner = RegionOwner::with_capacity(128, 0);
        let ((window, refc_window, root), _) = owner
            .with_heap_mut(|heap| {
                let bin = alloc_binary_raw(heap, &[0x96; 1400]);
                let refc_window = alloc_sub_bin_raw(heap, 3, 2, bin, 5, 1024).unwrap();
                let window = alloc_sub_bin_raw(heap, 3, 2, packed_bin, 5, 1024).unwrap();
                (window, refc_window, heap.alloc_tuple2(window, refc_window))
            })
            .unwrap();
        let read = TurnRead::new(
            [&owner.young[..owner.young_top], &[], &packed, &[]],
            &owner.bins,
        );

        let (packed_hash, packed_bytes) = make_hash2_turn_read(&read, &atoms, window).unwrap();
        assert_eq!(
            (packed_hash, packed_bytes),
            make_hash2_turn_read(&read, &atoms, refc_window).unwrap()
        );
        assert_eq!(packed_bytes, 1025);
        assert_eq!(packed_hash.hash & ((1u32 << 27) - 1), 98_261_737);
        let (pair_hash, pair_bytes) = make_hash2_turn_read(&read, &atoms, root).unwrap();
        assert_eq!(pair_bytes, 2050);
        assert_eq!(pair_hash.hash & ((1u32 << 27) - 1), 98_431_332);
        assert_eq!(
            phash_range_turn_read(&read, &atoms, window, 1 << 32).unwrap(),
            Some(3_556_794_058)
        );
    }

    #[test]
    fn turn_read_hash_source_hashes_binaries_and_champ_maps_zero_copy() {
        let atoms = AtomTable::new();
        let hello_atom = atoms.intern("hello");
        let world_atom = atoms.intern("world");

        let mut owner = RegionOwner::with_capacity(1 << 16, 1024);
        let ((small_bin, refc_bin, sub_bin, flat_map, champ_pair, champ_map), _) = owner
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

                let mut pair = alloc_empty_hamt_raw(heap);
                for (k, v) in [(hello_atom, 1), (world_atom, 2)] {
                    pair = hamt_insert_raw(heap, None, pair, RawWord::atom(k), RawWord::small(v))
                        .unwrap();
                }
                let mut champ = alloc_empty_hamt_raw(heap);
                for k in 1..=64i64 {
                    champ = hamt_insert_raw(
                        heap,
                        None,
                        champ,
                        RawWord::small(k),
                        RawWord::small(k * 3),
                    )
                    .unwrap();
                }
                (small, refc, sub, flat, pair, champ)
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

                // A map hashes by its contents, whichever layout holds them.
                let pair_hdr = read.space_slice(champ_pair.0)[champ_pair.ptr_index()].0;
                assert_eq!(pair_hdr & HDR_SUBTAG_MASK, HDR_HAMT_NODE);
                let h_flat = phash2_turn_read(read, &atoms, flat_map).unwrap();
                let h_champ = phash2_turn_read(read, &atoms, champ_pair).unwrap();
                assert_eq!(h_flat, h_champ);
                assert_eq!(h_champ, phash2_turn_read(read, &atoms, champ_pair).unwrap());
                assert_ne!(h_champ, phash2_turn_read(read, &atoms, champ_map).unwrap());
            })
            .unwrap();
    }

    #[test]
    fn external_funs_hash_by_name_and_reject_unreadable_fields() {
        let atoms = AtomTable::with_bootstrap();
        let lists = atoms.intern("lists");
        let map = atoms.intern("map");
        let unknown = u32::MAX - 1;
        let export_fun = |heap: &mut crate::region::HeapMut<'_>, m: u32, f: u32, arity: i64| {
            let packed = (u64::from(m) << 32) | u64::from(f);
            heap.alloc_closure(CLOSURE_FLAG_EXT_FUN, packed, &[RawWord::small(arity)])
        };
        let mut owner = RegionOwner::with_capacity(256, 0);
        let ((valid, bad_module, bad_function, bad_arity), _) = owner
            .with_heap_mut(|heap| {
                (
                    export_fun(heap, lists, map, 2),
                    export_fun(heap, unknown, map, 2),
                    export_fun(heap, lists, unknown, 2),
                    export_fun(heap, lists, map, -1),
                )
            })
            .unwrap();
        owner
            .with_turn_read(valid, |read, _| {
                // `erlang:phash2(fun lists:map/2)` on OTP 29.1.2.
                assert_eq!(phash2_turn_read(read, &atoms, valid), Ok(34_981_515));
                for bad in [bad_module, bad_function, bad_arity] {
                    assert!(matches!(
                        phash2_turn_read(read, &atoms, bad),
                        Err(HashError::InvalidSource { .. })
                    ));
                }
            })
            .unwrap();
    }
}
