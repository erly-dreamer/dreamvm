#![forbid(unsafe_code)]

//! Direct `CoreBifEnv` / `RawWord` term inspection and heap construction helpers.
//!
//! Provides `#![forbid(unsafe_code)]` term decoding and allocation directly over
//! [`CoreBifEnv`] and [`HeapMut`].

use core::any::Any;
use core::hint::cold_path;
use core::ops::{Deref, Range};
use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_core_heap::bigint::{
    bigint_to_f64_in_heap, from_i64, from_sign_and_limbs, from_u64, is_integer_in_heap,
    to_i64_in_heap,
};
use dreamvm_core_heap::binary::{
    BinBytes, BinView, ON_HEAP_BIN_LIMIT, alloc_binary_raw, alloc_shared_refc_bin_raw,
    alloc_sub_bin_raw, extract_otp_bitstring_raw, read_root_window_in_heap,
    sub_bitstring_slice_raw, try_alloc_binary_filled, try_alloc_binary_raw,
};
use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdKind, ResourceArc, ResourceDtor, alloc_cold_handle_in_heap,
    read_cold_handle_in_heap,
};
use dreamvm_core_heap::compare::{beam_cmp_in_heap, beam_eq_exact_in_heap};
use dreamvm_core_heap::etf_wire::collect_map_pairs_iter;
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_pairs_with_atoms_raw,
    alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::hamt::{
    alloc_hamt_from_pairs, dream_map_hash64, hamt_head_size, hamt_words_bound,
};
use dreamvm_core_heap::region::{
    BinBacking, HeapMut, OffHeapBinTable, TrackedBinBox, compute_flatmap_flags,
};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_OK, AtomTable, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_EXTERNAL_ID, HDR_FLATMAP,
    HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_MATCH_CTX, HDR_REFC_BIN, HDR_SUB_BIN,
    HDR_SUBTAG_MASK, HDR_TUPLE, IMM_BYTE_MASK, IMM_PID_TAG, IMM_PORT_TAG, RawWord, SMALL_MAX,
    SMALL_MIN, SPACE_OLD, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::registry::CoreBifEnv;
use crate::{BIF_RAW, BifErr, BifRet, BifVal};

/// Maximum binary allocation accepted by native builders (`256 MiB`).
pub const MAX_BINARY_BYTES: usize = 256 * 1024 * 1024;

/// Maximum container (list / map) length accepted by native builders (`16M` entries).
pub const MAX_CONTAINER_LEN: usize = 16 * 1024 * 1024;

/// Maximum tuple arity accepted by native builders: OTP's `MAX_ARITYVAL`, `2^24 - 1`
/// (`erl_term.h`). [`alloc_tuple_in_heap`] trusts its caller to have checked it.
pub const MAX_TUPLE_ARITY: usize = (1 << 24) - 1;

/// Maximum `BigInt` limb count (`~128 MiB`, matching `dreamvm-core-heap::bigint`).
pub const MAX_BIGINT_LIMBS: usize = 1 << 24;

/// Maximum atom character length per OTP specification.
pub const MAX_ATOM_CHARS: usize = 255;

/// Whether `name` has more than [`MAX_ATOM_CHARS`] characters (not bytes: a name of
/// 255 multi-byte characters is within the limit).
#[inline(always)]
pub fn exceeds_atom_char_limit(name: &str) -> bool {
    exceeds_char_limit(name, MAX_ATOM_CHARS)
}

#[inline(always)]
const fn is_immediate_word(w: RawWord) -> bool {
    (w.0 & 0b110) == 0
}

#[inline(always)]
const fn is_cons_word(w: RawWord) -> bool {
    let t = w.0 & TAG_MASK;
    t == TAG_CONS || (t == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_CONS)
}

#[inline(always)]
const fn is_tuple_word(w: RawWord) -> bool {
    let t = w.0 & TAG_MASK;
    t == TAG_TUPLE || (t == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_TUPLE)
}

#[inline(always)]
fn exceeds_char_limit(s: &str, max_chars: usize) -> bool {
    s.len() > max_chars && s.chars().nth(max_chars).is_some()
}

/// The backing binary and bit window of the sub-binary or match context `raw`, whose
/// object is `hdr` followed by `tail`. A match context in `SPACE_OLD` reads its cursor
/// through [`HeapMut::read_old_word`], which sees an advance still queued in this heap
/// scope's `old_writes`; the backing words alone hold the cursor from before it.
#[inline(always)]
fn sub_or_match_window(
    heap: &HeapMut<'_>,
    raw: RawWord,
    hdr: u64,
    tail: &[RawWord],
) -> Option<(RawWord, usize, u8, usize, u8)> {
    match hdr & HDR_SUBTAG_MASK {
        HDR_SUB_BIN => {
            let sub = tail.get(..4)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            Some((
                sub[1],
                sub[2].0 as usize,
                bit_off_rem,
                sub[3].0 as usize,
                bit_len_rem,
            ))
        }
        HDR_MATCH_CTX => {
            let mc = tail.get(..4)?;
            let bit_off = if (raw.0 & TAG_MASK) == TAG_BOXED && raw.ptr_space() == SPACE_OLD {
                heap.read_old_word(raw.ptr_index() + 2).unwrap_or(mc[2]).0
            } else {
                mc[2].0
            };
            let bit_lim = mc[3].0;
            let bit_rem = bit_lim.checked_sub(bit_off)?;
            Some((
                mc[1],
                (bit_off >> 3) as usize,
                (bit_off & 7) as u8,
                (bit_rem >> 3) as usize,
                (bit_rem & 7) as u8,
            ))
        }
        _ => None,
    }
}

#[inline(always)]
fn unpack_heap_bin_inline(
    words: &[RawWord],
    byte_off: usize,
    byte_len: usize,
) -> Option<[u8; ON_HEAP_BIN_LIMIT]> {
    if byte_len > ON_HEAP_BIN_LIMIT {
        return None;
    }
    let mut out = [0u8; ON_HEAP_BIN_LIMIT];
    for (i, dst) in out.iter_mut().take(byte_len).enumerate() {
        let abs = byte_off + i;
        let w = words.get(abs >> 3)?.0;
        *dst = ((w >> ((abs & 7) * 8)) & 0xFF) as u8;
    }
    Some(out)
}

fn unpack_heap_bin_words(words: &[RawWord], byte_off: usize, byte_len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(byte_len);
    for i in 0..byte_len {
        let abs = byte_off + i;
        let w = words.get(abs >> 3)?.0;
        out.push(((w >> ((abs & 7) * 8)) & 0xFF) as u8);
    }
    Some(out)
}

fn freeze_or_clone_refc(
    bins: &mut OffHeapBinTable,
    bin_id: u32,
    total_len: usize,
) -> Option<Arc<TrackedBinBox>> {
    let slot = bins.slots.get(bin_id as usize)?;
    match slot.backing.as_ref()? {
        BinBacking::Shared(arc) => (total_len <= arc.len()).then(|| Arc::clone(arc)),
        BinBacking::Writable(_) => bins.freeze_to_shared(bin_id, total_len),
    }
}

/// Bytes of a byte-aligned BEAM binary or bitstring. `Shared` holds an `Arc` to the
/// off-heap backing of a refc binary; acquiring it shares a frozen backing and first freezes
/// a writable one, which can copy its bytes. `Inline` and `Owned` hold copies of heap-binary
/// bytes or of a window realigned from a bit offset.
pub enum AlignedBytes {
    Inline {
        buf: [u8; ON_HEAP_BIN_LIMIT],
        len: usize,
    },
    Shared {
        arc: Arc<TrackedBinBox>,
        range: Range<usize>,
    },
    Owned(Vec<u8>),
}

impl AlignedBytes {
    #[inline(always)]
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Shared { arc, range } => &arc[range.clone()],
            Self::Owned(v) => v.as_slice(),
        }
    }

    #[inline(always)]
    #[must_use]
    pub fn subslice_range(&self, sub: &[u8]) -> Option<Range<usize>> {
        self.as_slice().subslice_range(sub).map(|r| r.start..r.end)
    }

    #[inline(always)]
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Inline { buf, len } => buf[..len].to_vec(),
            Self::Shared { arc, range } => arc[range].to_vec(),
            Self::Owned(v) => v,
        }
    }
}

impl Deref for AlignedBytes {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

/// List visit element emitted by [`CoreBifEnv::visit_list`].
pub enum ListItem {
    Element(RawWord),
    ImproperTail(RawWord),
}

/// Builds a tuple of `elems`. The arity is not checked: the caller must keep it within
/// [`MAX_TUPLE_ARITY`], as [`CoreBifEnv::alloc_tuple`] does before it calls this.
#[inline]
pub fn alloc_tuple_in_heap(heap: &mut HeapMut<'_>, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    heap.alloc_tuple(elems)
}

pub(crate) fn map_len_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<usize> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP => Some(RawWord::header_payload(hdr)),
        HDR_HAMT_NODE => hamt_head_size(tail),
        _ => None,
    }
}

/// Makes room for `words` words of terms that hold `elems`: free young words, or overflow
/// space the isolate's memory quota admits. A term that holds a spilled element spills too.
pub(crate) fn admit_words(
    heap: &mut HeapMut<'_>,
    words: usize,
    elems: &[RawWord],
) -> Result<(), BifErr> {
    let admitted = if elems.iter().any(|e| e.tag() == TAG_OVERFLOW) {
        heap.try_reserve_overflow(words)
    } else {
        heap.try_reserve_words(words)
    };
    if admitted {
        Ok(())
    } else {
        Err(BifErr::SystemLimit)
    }
}

pub fn build_map_from_unique_pairs(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    pairs: Vec<(RawWord, RawWord)>,
) -> Result<RawWord, BifErr> {
    if pairs.len() <= MAX_FLATMAP_ARITY {
        return alloc_flatmap_pairs_with_atoms_raw(heap, Some(atoms), &pairs)
            .map_err(BifErr::from_heap_err);
    }
    Ok(alloc_hamt_from_pairs(heap, Some(atoms), &pairs))
}

impl<'ctx, 'call, 'vm> CoreBifEnv<'ctx, 'call, 'vm> {
    #[inline]
    pub fn atom_str(&self, raw: RawWord) -> Option<String> {
        let id = raw.as_atom()?;
        self.meta.atoms.resolve(id)
    }

    #[inline]
    pub fn is_atom_str(&self, raw: RawWord, expected: &str) -> bool {
        let Some(id) = raw.as_atom() else {
            return false;
        };
        self.meta
            .atoms
            .with_read_slice(|slice| slice.get(id as usize).is_some_and(|s| s == expected))
    }

    /// Interns a caller-supplied `name`, refusing one over OTP's character limit or a
    /// new one the atom table has no room to admit, as `SystemLimit`.
    #[inline]
    pub fn intern_atom(&self, name: &str) -> Result<RawWord, BifErr> {
        if exceeds_atom_char_limit(name) {
            return Err(BifErr::SystemLimit);
        }
        self.meta
            .atoms
            .try_intern(name)
            .map(RawWord::atom)
            .map_err(|_| BifErr::SystemLimit)
    }

    #[inline(always)]
    pub fn as_i64(&self, raw: RawWord) -> Option<i64> {
        if let Some(v) = raw.as_small() {
            return Some(v);
        }
        to_i64_in_heap(&self.ctx.heap, raw)
    }

    #[inline(always)]
    pub fn as_isize(&self, raw: RawWord) -> Option<isize> {
        self.as_i64(raw).and_then(|v| isize::try_from(v).ok())
    }

    #[inline]
    pub fn as_u64(&self, raw: RawWord) -> Option<u64> {
        if let Some(v) = raw.as_small() {
            return u64::try_from(v).ok();
        }
        let tail = self.ctx.heap.object_tail(raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT
            || RawWord::big_int_is_negative(hdr)
            || RawWord::header_payload(hdr) != 1
        {
            return None;
        }
        tail.get(1).map(|w| w.0)
    }

    #[inline]
    pub fn as_integer_sign_magnitude(&self, raw: RawWord) -> Option<(bool, Vec<u64>)> {
        if let Some(v) = raw.as_small() {
            if v == 0 {
                return Some((false, Vec::new()));
            }
            return Some((v < 0, vec![v.unsigned_abs()]));
        }
        let tail = self.ctx.heap.object_tail(raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
            return None;
        }
        let len = RawWord::header_payload(hdr);
        if len == 0 {
            return None;
        }
        let limbs_slice = tail.get(1..1 + len)?;
        if limbs_slice.last().is_none_or(|w| w.0 == 0) {
            return None;
        }
        let limbs: Vec<u64> = limbs_slice.iter().map(|w| w.0).collect();
        Some((RawWord::big_int_is_negative(hdr), limbs))
    }

    #[inline]
    pub fn as_f64(&self, raw: RawWord) -> Option<f64> {
        if is_immediate_word(raw) || is_cons_word(raw) || is_tuple_word(raw) {
            return None;
        }
        let tail = self.ctx.heap.object_tail(raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_FLOAT {
            return None;
        }
        let val = f64::from_bits(tail.get(1)?.0);
        val.is_finite().then_some(val)
    }

    #[inline]
    pub fn as_number_f64(&self, raw: RawWord) -> Option<f64> {
        if let Some(f) = self.as_f64(raw) {
            return Some(f);
        }
        bigint_to_f64_in_heap(&self.ctx.heap, raw).ok().flatten()
    }

    #[inline(always)]
    pub fn is_integer(&self, raw: RawWord) -> bool {
        if raw.as_small().is_some() {
            return true;
        }
        is_integer_in_heap(&self.ctx.heap, raw)
    }

    #[inline(always)]
    pub fn is_pid(&self, raw: RawWord) -> bool {
        if (raw.0 & IMM_BYTE_MASK) == IMM_PID_TAG {
            return true;
        }
        let Some(tail) = self.ctx.heap.object_tail(raw, TAG_BOXED) else {
            return false;
        };
        let Some(&hdr) = tail.first() else {
            return false;
        };
        (hdr.0 & HDR_SUBTAG_MASK) == HDR_EXTERNAL_ID && ((hdr.0 >> 7) & 0b11) == 0
    }

    #[inline(always)]
    pub fn is_map(&self, raw: RawWord) -> bool {
        let Some(tail) = self.ctx.heap.object_tail(raw, TAG_BOXED) else {
            return false;
        };
        let Some(&hdr) = tail.first() else {
            return false;
        };
        matches!(hdr.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE)
    }

    #[inline]
    pub fn is_binary(&self, raw: RawWord) -> bool {
        let Some(tail) = self.ctx.heap.object_tail(raw, TAG_BOXED) else {
            return false;
        };
        let Some(&hdr_w) = tail.first() else {
            return false;
        };
        let hdr = hdr_w.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN => true,
            HDR_SUB_BIN | HDR_MATCH_CTX => sub_or_match_window(&self.ctx.heap, raw, hdr, tail)
                .is_some_and(|(_, _, _, _, rem)| rem == 0),
            _ => false,
        }
    }

    #[inline]
    pub fn local_ref_id(&self, raw: RawWord) -> Option<u64> {
        let tail = self.ctx.heap.object_tail(raw, TAG_BOXED)?;
        let [header, id, ..] = tail else {
            return None;
        };
        dreamvm_core_word::decode_vm_local_ref_id(header.0, id.0)
    }

    #[inline]
    pub fn local_ref_parts(&self, raw: RawWord) -> Option<(u32, u64)> {
        let tail = self.ctx.heap.object_tail(raw, TAG_BOXED)?;
        let [header, id, ..] = tail else {
            return None;
        };
        dreamvm_core_word::decode_local_ref_parts(header.0, id.0)
    }

    #[inline]
    pub fn is_port(&self, raw: RawWord) -> bool {
        if (raw.0 & IMM_BYTE_MASK) == IMM_PORT_TAG {
            return true;
        }
        let Some(tail) = self.ctx.heap.object_tail(raw, TAG_BOXED) else {
            return false;
        };
        let Some(&hdr) = tail.first() else {
            return false;
        };
        (hdr.0 & HDR_SUBTAG_MASK) == HDR_EXTERNAL_ID && ((hdr.0 >> 7) & 0b11) == 1
    }

    #[inline]
    pub fn tuple_elements(&self, raw: RawWord) -> Option<&[RawWord]> {
        if raw.0 == EMPTY_TUPLE_RAW {
            return Some(&[]);
        }
        let tail = self.ctx.heap.object_tail(raw, TAG_TUPLE)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        let arity = RawWord::header_payload(hdr);
        tail.get(1..1 + arity)
    }

    #[inline]
    pub fn tuple_len(&self, raw: RawWord) -> Option<usize> {
        self.tuple_elements(raw).map(<[RawWord]>::len)
    }

    #[inline]
    pub fn tuple_element(&self, raw: RawWord, index: usize) -> Option<RawWord> {
        self.tuple_elements(raw)?.get(index).copied()
    }

    #[inline(always)]
    pub fn as_cons(&self, raw: RawWord) -> Option<(RawWord, RawWord)> {
        let pair = self.ctx.heap.object_tail(raw, TAG_CONS)?.get(..2)?;
        Some((pair[0], pair[1]))
    }

    pub fn try_fold_list<Acc, E>(
        &self,
        mut cur: RawWord,
        mut acc: Acc,
        mut f: impl FnMut(Acc, RawWord) -> Result<Acc, E>,
    ) -> Result<Option<Acc>, E> {
        loop {
            if cur.is_nil() {
                return Ok(Some(acc));
            }
            let Some((head, tail)) = self.as_cons(cur) else {
                return Ok(None);
            };
            acc = f(acc, head)?;
            cur = tail;
        }
    }

    pub fn visit_list(
        &self,
        mut cur: RawWord,
        element_limit: usize,
        mut visit: impl FnMut(ListItem) -> bool,
    ) -> usize {
        let mut count = 0usize;
        while is_cons_word(cur) && count < element_limit {
            let Some((head, tail)) = self.as_cons(cur) else {
                return count;
            };
            count += 1;
            let keep = visit(ListItem::Element(head));
            cur = tail;
            if !keep {
                return count;
            }
        }
        if !cur.is_nil() && !is_cons_word(cur) {
            let _ = visit(ListItem::ImproperTail(cur));
        }
        count
    }

    pub fn bit_size(&self, raw: RawWord) -> Option<u64> {
        let tail = self.ctx.heap.object_tail(raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN => (RawWord::header_payload(hdr) as u64).checked_mul(8),
            HDR_SUB_BIN | HDR_MATCH_CTX => {
                let (_, _, _, byte_len, bit_len_rem) =
                    sub_or_match_window(&self.ctx.heap, raw, hdr, tail)?;
                (byte_len as u64)
                    .checked_mul(8)?
                    .checked_add(u64::from(bit_len_rem))
            }
            _ => None,
        }
    }

    pub fn as_aligned_bytes(&mut self, raw: RawWord) -> Option<AlignedBytes> {
        let tail = self.ctx.heap.object_tail(raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN => {
                let len = RawWord::header_payload(hdr);
                let words = tail.get(1..1 + len.div_ceil(8))?;
                if len <= ON_HEAP_BIN_LIMIT {
                    let buf = unpack_heap_bin_inline(words, 0, len)?;
                    Some(AlignedBytes::Inline { buf, len })
                } else {
                    Some(AlignedBytes::Owned(unpack_heap_bin_words(words, 0, len)?))
                }
            }
            HDR_REFC_BIN => {
                let len = RawWord::header_payload(hdr);
                let bin_id = tail.get(1)?.0 as u32;
                let arc = freeze_or_clone_refc(self.ctx.heap.bins, bin_id, len)?;
                Some(AlignedBytes::Shared { arc, range: 0..len })
            }
            HDR_SUB_BIN | HDR_MATCH_CTX => {
                let (orig, byte_off, bit_off_rem, byte_len, bit_len_rem) =
                    sub_or_match_window(&self.ctx.heap, raw, hdr, tail)?;
                if bit_len_rem != 0 {
                    return None;
                }
                if bit_off_rem == 0 {
                    let orig_tail = self.ctx.heap.object_tail(orig, TAG_BOXED)?;
                    let orig_hdr = orig_tail.first()?.0;
                    match orig_hdr & HDR_SUBTAG_MASK {
                        HDR_REFC_BIN => {
                            let total = RawWord::header_payload(orig_hdr);
                            let end = byte_off.checked_add(byte_len)?;
                            if end > total {
                                return None;
                            }
                            let bin_id = orig_tail.get(1)?.0 as u32;
                            let arc = freeze_or_clone_refc(self.ctx.heap.bins, bin_id, total)?;
                            Some(AlignedBytes::Shared {
                                arc,
                                range: byte_off..end,
                            })
                        }
                        HDR_HEAP_BIN => {
                            let total = RawWord::header_payload(orig_hdr);
                            let end = byte_off.checked_add(byte_len)?;
                            if end > total {
                                return None;
                            }
                            let words = orig_tail.get(1..1 + total.div_ceil(8))?;
                            if byte_len <= ON_HEAP_BIN_LIMIT {
                                let buf = unpack_heap_bin_inline(words, byte_off, byte_len)?;
                                Some(AlignedBytes::Inline { buf, len: byte_len })
                            } else {
                                Some(AlignedBytes::Owned(unpack_heap_bin_words(
                                    words, byte_off, byte_len,
                                )?))
                            }
                        }
                        _ => None,
                    }
                } else {
                    let heap = &self.ctx.heap;
                    let view =
                        read_root_window_in_heap(heap, orig, byte_off, bit_off_rem, byte_len)?;
                    Some(match view {
                        BinView::Inline { buf, len } => AlignedBytes::Inline {
                            buf,
                            len: usize::from(len),
                        },
                        other => AlignedBytes::Owned(other.into_vec()),
                    })
                }
            }
            _ => None,
        }
    }

    pub fn shared_refc_window(
        &mut self,
        raw: RawWord,
    ) -> Option<(Arc<TrackedBinBox>, Range<usize>)> {
        let tail = self.ctx.heap.object_tail(raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        let (orig, start, len) = match hdr & HDR_SUBTAG_MASK {
            HDR_REFC_BIN => (raw, 0, RawWord::header_payload(hdr)),
            HDR_SUB_BIN | HDR_MATCH_CTX => {
                let (orig, byte_off, bit_off_rem, byte_len, bit_len_rem) =
                    sub_or_match_window(&self.ctx.heap, raw, hdr, tail)?;
                if bit_off_rem != 0 || bit_len_rem != 0 {
                    return None;
                }
                (orig, byte_off, byte_len)
            }
            _ => return None,
        };
        let orig_tail = self.ctx.heap.object_tail(orig, TAG_BOXED)?;
        let orig_hdr = orig_tail.first()?.0;
        if (orig_hdr & HDR_SUBTAG_MASK) != HDR_REFC_BIN {
            return None;
        }
        let total = RawWord::header_payload(orig_hdr);
        let end = start.checked_add(len).filter(|&end| end <= total)?;
        let bin_id = orig_tail.get(1)?.0 as u32;
        let arc = freeze_or_clone_refc(self.ctx.heap.bins, bin_id, total)?;
        Some((arc, start..end))
    }

    pub fn copy_aligned_bitstring_bytes(&self, raw: RawWord) -> Option<Vec<u8>> {
        let tail = self.ctx.heap.object_tail(raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        let (orig, byte_off, bit_off_rem, byte_len) = match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN => (raw, 0, 0, RawWord::header_payload(hdr)),
            _ => {
                let (orig, byte_off, bit_off_rem, byte_len, bit_len_rem) =
                    sub_or_match_window(&self.ctx.heap, raw, hdr, tail)?;
                if bit_len_rem != 0 {
                    return None;
                }
                (orig, byte_off, bit_off_rem, byte_len)
            }
        };
        read_root_window_in_heap(&self.ctx.heap, orig, byte_off, bit_off_rem, byte_len)
            .map(BinView::into_vec)
    }

    pub fn map_len(&self, raw: RawWord) -> Option<usize> {
        map_len_in_heap(&self.ctx.heap, raw)
    }

    pub fn collect_map_pairs(&self, map: RawWord) -> Option<Vec<(RawWord, RawWord)>> {
        collect_map_pairs_iter(&self.ctx.heap, map)
    }

    pub fn try_for_each_map_entry<E>(
        &self,
        map: RawWord,
        mut f: impl FnMut(RawWord, RawWord) -> Result<bool, E>,
    ) -> Result<Option<usize>, E> {
        let Some(pairs) = collect_map_pairs_iter(&self.ctx.heap, map) else {
            return Ok(None);
        };
        let mut visited = 0usize;
        for (k, v) in pairs {
            visited += 1;
            if !f(k, v)? {
                break;
            }
        }
        Ok(Some(visited))
    }

    #[inline]
    pub fn read_cold_id(&self, raw: RawWord) -> Option<ColdHandleId> {
        read_cold_handle_in_heap(&self.ctx.heap, raw)
    }

    #[inline]
    pub fn get_resource_arc<T: Any + Send + Sync + 'static>(
        &self,
        raw: RawWord,
    ) -> Option<ResourceArc<T>> {
        let id = read_cold_handle_in_heap(&self.ctx.heap, raw)?;
        if id.kind != ColdKind::Resource {
            return None;
        }
        self.meta
            .resources
            .get_resource_arc::<T>(id.slot_idx, id.generation)
    }

    #[inline]
    pub fn with_resource<T: Any + Send + Sync + 'static, R>(
        &self,
        raw: RawWord,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        let id = read_cold_handle_in_heap(&self.ctx.heap, raw)?;
        if id.kind != ColdKind::Resource {
            return None;
        }
        self.meta
            .resources
            .with_resource::<T, _>(id.slot_idx, id.generation, f)
    }

    // --- Heap Constructors ---

    #[inline(always)]
    pub fn alloc_i64(&mut self, value: i64) -> RawWord {
        if (SMALL_MIN..=SMALL_MAX).contains(&value) {
            RawWord::small(value)
        } else {
            self.alloc_i64_slow(value)
        }
    }

    #[cold]
    #[inline(never)]
    fn alloc_i64_slow(&mut self, value: i64) -> RawWord {
        cold_path();
        from_i64(&mut self.ctx.heap, value)
    }

    #[inline(always)]
    pub fn alloc_u64(&mut self, value: u64) -> RawWord {
        if value <= SMALL_MAX as u64 {
            RawWord::small(value as i64)
        } else {
            self.alloc_u64_slow(value)
        }
    }

    #[cold]
    #[inline(never)]
    fn alloc_u64_slow(&mut self, value: u64) -> RawWord {
        cold_path();
        from_u64(&mut self.ctx.heap, value)
    }

    #[inline]
    pub fn alloc_bigint_from_limbs(
        &mut self,
        is_negative: bool,
        limbs: &[u64],
    ) -> Result<RawWord, BifErr> {
        if limbs.len() > MAX_BIGINT_LIMBS {
            return Err(BifErr::SystemLimit);
        }
        Ok(from_sign_and_limbs(&mut self.ctx.heap, is_negative, limbs))
    }

    #[inline]
    pub fn alloc_f64(&mut self, value: f64) -> Result<RawWord, BifErr> {
        if !value.is_finite() {
            return Err(BifErr::BadArg);
        }
        Ok(self.ctx.heap.alloc_float(value))
    }

    #[inline]
    pub fn alloc_bytes(&mut self, data: &[u8]) -> Result<RawWord, BifErr> {
        if data.len() > MAX_BINARY_BYTES {
            return Err(BifErr::SystemLimit);
        }
        try_alloc_binary_raw(&mut self.ctx.heap, data).map_err(|_| BifErr::SystemLimit)
    }

    /// A binary of at most `capacity` bytes that `fill` writes in place; `fill` returns the
    /// byte count it produced. Its storage is admitted (binary size limit and isolate quota)
    /// before `fill` runs, along with `extra_words` of heap for the terms the caller builds
    /// around the binary, so a refusal (`system_limit`) leaves whatever `fill` would have
    /// consumed untouched and building the result cannot fail afterwards.
    pub fn alloc_bytes_filled(
        &mut self,
        capacity: usize,
        extra_words: usize,
        fill: impl FnOnce(&mut [u8]) -> usize,
    ) -> Result<RawWord, BifErr> {
        if capacity > MAX_BINARY_BYTES {
            return Err(BifErr::SystemLimit);
        }
        try_alloc_binary_filled(&mut self.ctx.heap, capacity, extra_words, fill)
            .map_err(BifErr::from_heap_err)
    }

    pub fn alloc_shared_binary_window(
        &mut self,
        backing: Arc<TrackedBinBox>,
        window: Range<usize>,
    ) -> Result<RawWord, BifErr> {
        if window.start > window.end || window.end > backing.len() {
            return Err(BifErr::BadArg);
        }
        let whole = window.start == 0 && window.end == backing.len();
        let refc = alloc_shared_refc_bin_raw(&mut self.ctx.heap, backing);
        if whole {
            return Ok(refc);
        }
        alloc_sub_bin_raw(&mut self.ctx.heap, 0, 0, refc, window.start, window.len())
            .map_err(BifErr::from_heap_err)
    }

    pub fn alloc_extract_otp_sub_binary(
        &mut self,
        bin: RawWord,
        byte_offset: usize,
        byte_len: usize,
    ) -> Result<RawWord, BifErr> {
        let bit_offset = byte_offset.checked_mul(8).ok_or(BifErr::BadArg)?;
        let bit_len = byte_len.checked_mul(8).ok_or(BifErr::BadArg)?;
        extract_otp_bitstring_raw(&mut self.ctx.heap, bin, bit_offset, bit_len)
            .map_err(BifErr::from_heap_err)
    }

    #[inline(always)]
    pub fn alloc_cons(&mut self, head: RawWord, tail: RawWord) -> RawWord {
        self.ctx.heap.alloc_cons(head, tail)
    }

    pub fn alloc_proper_list(&mut self, elems: &[RawWord]) -> Result<RawWord, BifErr> {
        if elems.len() > MAX_CONTAINER_LEN {
            return Err(BifErr::SystemLimit);
        }
        let mut acc = RawWord::nil();
        for &elem in elems.iter().rev() {
            acc = self.ctx.heap.alloc_cons(elem, acc);
        }
        Ok(acc)
    }

    pub fn alloc_improper_list(
        &mut self,
        elems: &[RawWord],
        tail: RawWord,
    ) -> Result<RawWord, BifErr> {
        if elems.len() > MAX_CONTAINER_LEN {
            return Err(BifErr::SystemLimit);
        }
        let mut acc = tail;
        for &elem in elems.iter().rev() {
            acc = self.ctx.heap.alloc_cons(elem, acc);
        }
        Ok(acc)
    }

    pub fn alloc_charlist(&mut self, s: &str) -> Result<RawWord, BifErr> {
        if exceeds_char_limit(s, MAX_CONTAINER_LEN) {
            return Err(BifErr::SystemLimit);
        }
        let mut acc = RawWord::nil();
        for ch in s.chars().rev() {
            acc = self.ctx.heap.alloc_cons(RawWord::small(ch as i64), acc);
        }
        Ok(acc)
    }

    pub fn alloc_tuple(&mut self, elems: &[RawWord]) -> Result<RawWord, BifErr> {
        if elems.len() > MAX_TUPLE_ARITY {
            return Err(BifErr::SystemLimit);
        }
        Ok(alloc_tuple_in_heap(&mut self.ctx.heap, elems))
    }

    pub fn alloc_map_from_pairs(
        &mut self,
        pairs: &[(RawWord, RawWord)],
    ) -> Result<RawWord, BifErr> {
        let n = pairs.len();
        if n > MAX_CONTAINER_LEN {
            return Err(BifErr::SystemLimit);
        }
        if n == 0 {
            return alloc_flatmap_with_descriptor_raw(
                &mut self.ctx.heap,
                compute_flatmap_flags(&[]),
                RawWord::EMPTY_TUPLE,
                &[],
            )
            .map_err(BifErr::from_heap_err);
        }
        let atoms_opt = Some(self.meta.atoms);
        if n <= MAX_FLATMAP_ARITY {
            // Single-sort, zero-`Vec` stack path; stable sort brings `=:=` keys
            // together in input order so the last entry wins.
            let mut buf = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
            let slice = &mut buf[..n];
            slice.copy_from_slice(pairs);
            let exact_by_word = if slice.iter().all(|(k, _)| k.is_atom()) {
                slice.sort_by_key(|(k, _)| k.0);
                true
            } else if slice
                .iter()
                .all(|(k, _)| (k.0 & 0b110) == 0 && !k.is_atom())
            {
                slice.sort_by(|(ka, _), (kb, _)| ka.immediate_key_cmp(*kb));
                true
            } else {
                slice.sort_by(|(a, _), (b, _)| {
                    beam_cmp_in_heap(&self.ctx.heap, atoms_opt, *a, *b, true)
                });
                false
            };
            let mut keys = [RawWord::nil(); MAX_FLATMAP_ARITY];
            let mut vals = [RawWord::nil(); MAX_FLATMAP_ARITY];
            let mut out_len = 0usize;
            for &(kr, vr) in slice.iter() {
                let same = out_len > 0
                    && if exact_by_word {
                        keys[out_len - 1].0 == kr.0
                    } else {
                        beam_eq_exact_in_heap(&self.ctx.heap, atoms_opt, keys[out_len - 1], kr)
                    };
                if same {
                    vals[out_len - 1] = vr;
                } else {
                    keys[out_len] = kr;
                    vals[out_len] = vr;
                    out_len += 1;
                }
            }
            let flags = compute_flatmap_flags(&keys[..out_len]);
            let kt_word = alloc_flatmap_keys(&mut self.ctx.heap, &keys[..out_len]);
            return alloc_flatmap_with_descriptor_raw(
                &mut self.ctx.heap,
                flags,
                kt_word,
                &vals[..out_len],
            )
            .map_err(BifErr::from_heap_err);
        }

        let unique = self.last_wins_pairs(pairs);
        build_map_from_unique_pairs(&mut self.ctx.heap, self.meta.atoms, unique)
    }

    fn try_last_wins_pairs(
        &self,
        pairs: &[(RawWord, RawWord)],
    ) -> Result<Vec<(RawWord, RawWord)>, BifErr> {
        let atoms_opt = Some(self.meta.atoms);
        let funs = self.meta.atoms.fun_table();
        let mut unique: Vec<(RawWord, RawWord)> = Vec::new();
        unique
            .try_reserve_exact(pairs.len())
            .map_err(|_| BifErr::SystemLimit)?;
        let mut seen: HashMap<u64, usize> = HashMap::new();
        seen.try_reserve(pairs.len())
            .map_err(|_| BifErr::SystemLimit)?;
        let mut collisions: Vec<(u64, usize)> = Vec::new();
        for &(kr, vr) in pairs {
            let h = dream_map_hash64(&self.ctx.heap, kr, funs);
            if let Some(&first_idx) = seen.get(&h) {
                if beam_eq_exact_in_heap(&self.ctx.heap, atoms_opt, unique[first_idx].0, kr) {
                    unique[first_idx].1 = vr;
                    continue;
                }
                let mut replaced = false;
                for &(ch, cidx) in &collisions {
                    if ch == h
                        && beam_eq_exact_in_heap(&self.ctx.heap, atoms_opt, unique[cidx].0, kr)
                    {
                        unique[cidx].1 = vr;
                        replaced = true;
                        break;
                    }
                }
                if !replaced {
                    let idx = unique.len();
                    unique.push((kr, vr));
                    collisions.try_reserve(1).map_err(|_| BifErr::SystemLimit)?;
                    collisions.push((h, idx));
                }
            } else {
                let idx = unique.len();
                unique.push((kr, vr));
                seen.insert(h, idx);
            }
        }
        Ok(unique)
    }

    /// `pairs` with one entry per distinct key, holding the last value given for it, in
    /// `O(N)` expected time via `dream_map_hash64`.
    fn last_wins_pairs(&self, pairs: &[(RawWord, RawWord)]) -> Vec<(RawWord, RawWord)> {
        self.try_last_wins_pairs(pairs).unwrap_or_else(|_| {
            // Unreachable for callers bounded by `MAX_CONTAINER_LEN` unless host RAM is exhausted.
            Vec::new()
        })
    }

    pub fn alloc_resource<T: Any + Send + Sync + 'static>(&mut self, value: T) -> RawWord {
        let cold = self.meta.resources.alloc_resource(value);
        alloc_cold_handle_in_heap(&mut self.ctx.heap, &cold)
    }

    pub fn alloc_resource_sized<T: Any + Send + Sync + 'static>(
        &mut self,
        value: T,
        backing_bytes: usize,
    ) -> RawWord {
        let (cold, _holder) =
            self.meta
                .resources
                .alloc_resource_arc_sized(Arc::new(value), None, backing_bytes);
        alloc_cold_handle_in_heap(&mut self.ctx.heap, &cold)
    }

    pub fn alloc_resource_with_dtor<T: Any + Send + Sync + 'static>(
        &mut self,
        value: T,
        dtor: impl FnOnce(&dyn Any) + Send + 'static,
    ) -> RawWord {
        let cold = self.meta.resources.alloc_resource_with_dtor(value, dtor);
        alloc_cold_handle_in_heap(&mut self.ctx.heap, &cold)
    }

    pub fn alloc_resource_arc<T: Any + Send + Sync + 'static>(
        &mut self,
        arc: Arc<T>,
        dtor: Option<ResourceDtor>,
    ) -> (RawWord, ResourceArc<T>) {
        let (cold, holder) = self.meta.resources.alloc_resource_arc(arc, dtor);
        (alloc_cold_handle_in_heap(&mut self.ctx.heap, &cold), holder)
    }

    // --- Checked constructors over `BifVal` ---

    /// Builds a binary holding a copy of `bytes`.
    ///
    /// # Errors
    ///
    /// [`BifErr::SystemLimit`] for more than [`MAX_BINARY_BYTES`] bytes, or when the heap
    /// or the isolate's memory quota has no room.
    pub fn alloc_binary(&mut self, bytes: &[u8]) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_binary(bytes)
    }

    /// Takes `len` bytes of the binary `bin` from byte `offset`, without copying them. The
    /// part shares `bin`'s storage, so it keeps all of `bin` alive; copy a small part you
    /// mean to store for a long time with [`Self::alloc_binary`].
    ///
    /// # Errors
    ///
    /// [`BifErr::BadArg`] when `bin` is not a binary or the range reaches past its end.
    /// [`BifErr::SystemLimit`] when the heap or the isolate's memory quota has no room.
    pub fn alloc_sub_binary(
        &mut self,
        bin: BifVal<'call>,
        offset: usize,
        len: usize,
    ) -> Result<BifVal<'call>, BifErr> {
        // A bad argument is `BadArg` however little room is left, so check before admitting.
        let heap = &mut self.ctx.heap;
        let whole = BinBytes::in_heap(heap, bin.raw(BIF_RAW)).ok_or(BifErr::BadArg)?;
        if offset.checked_add(len).is_none_or(|end| end > whole.len()) {
            return Err(BifErr::BadArg);
        }
        admit_words(heap, 4, &[bin.raw(BIF_RAW)])?;
        sub_bitstring_slice_raw(heap, bin.raw(BIF_RAW), offset * 8, len * 8)
            .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
            .map_err(BifErr::from_heap_err)
    }

    /// Builds a float.
    ///
    /// # Errors
    ///
    /// [`BifErr::BadArg`] for NaN and the infinities, which BEAM floats cannot hold.
    /// [`BifErr::SystemLimit`] when the heap or the isolate's memory quota has no room.
    pub fn alloc_float(&mut self, value: f64) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_float(value)
    }

    /// The atom `name`, created if the VM has none by that name. Atoms are never freed, so
    /// do not create them from untrusted input.
    ///
    /// # Errors
    ///
    /// [`BifErr::BadArg`] for more than [`MAX_ATOM_CHARS`] characters.
    /// [`BifErr::SystemLimit`] when the atom table is full or the isolate's memory quota has
    /// no room.
    pub fn intern_atom_val(&mut self, name: &str) -> Result<BifVal<'call>, BifErr> {
        if exceeds_atom_char_limit(name) {
            return Err(BifErr::BadArg);
        }
        self.intern_atom(name)
            .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
    }

    /// Builds a tuple.
    ///
    /// # Errors
    ///
    /// [`BifErr::SystemLimit`] for more than [`MAX_TUPLE_ARITY`] elements, or when the heap
    /// or the isolate's memory quota has no room.
    pub fn alloc_tuple_val(&mut self, elems: &[BifVal<'call>]) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_tuple(elems)
    }

    /// Builds a proper list.
    ///
    /// # Errors
    ///
    /// [`BifErr::SystemLimit`] for more than [`MAX_CONTAINER_LEN`] elements, or when the
    /// heap or the isolate's memory quota has no room.
    pub fn alloc_list_val(&mut self, elems: &[BifVal<'call>]) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_list(elems)
    }

    /// Builds a map, as `maps:from_list/1` does: keys compare with `=:=`, so `1` and `1.0`
    /// are two keys, and the last value given for a key wins.
    ///
    /// # Errors
    ///
    /// [`BifErr::SystemLimit`] for more than [`MAX_CONTAINER_LEN`] pairs, or when the heap
    /// or the isolate's memory quota has no room.
    pub fn alloc_map_from_pairs_val(
        &mut self,
        pairs: &[(BifVal<'call>, BifVal<'call>)],
    ) -> Result<BifVal<'call>, BifErr> {
        if pairs.len() > MAX_CONTAINER_LEN {
            return Err(BifErr::SystemLimit);
        }
        let large = pairs.len() > MAX_FLATMAP_ARITY;
        let mut words: Vec<(RawWord, RawWord)> = Vec::new();
        words
            .try_reserve_exact(pairs.len())
            .map_err(|_| BifErr::SystemLimit)?;
        words.extend(pairs.iter().map(|(k, v)| (k.raw(BIF_RAW), v.raw(BIF_RAW))));
        if large {
            words = self.try_last_wins_pairs(&words)?;
        }
        let heap = &mut self.ctx.heap;
        let need = if words.len() > MAX_FLATMAP_ARITY {
            let funs = self.meta.atoms.fun_table();
            let mut hashes: Vec<u64> = Vec::new();
            hashes
                .try_reserve_exact(words.len())
                .map_err(|_| BifErr::SystemLimit)?;
            hashes.extend(
                words
                    .iter()
                    .map(|&(key, _)| dream_map_hash64(heap, key, funs)),
            );
            hamt_words_bound(&mut hashes)
        } else {
            3 + 2 * words.len()
        };
        let spilled = words
            .iter()
            .flat_map(|&(k, v)| [k, v])
            .find(|w| w.tag() == TAG_OVERFLOW);
        admit_words(heap, need, spilled.as_slice())?;
        if large {
            build_map_from_unique_pairs(heap, self.meta.atoms, words)
        } else {
            self.alloc_map_from_pairs(&words)
        }
        .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
    }

    #[inline(always)]
    pub fn ret_raw(&self, raw: RawWord) -> BifRet<'call> {
        BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, raw))
    }

    #[inline(always)]
    pub fn ret_atom_str(&self, name: &str) -> BifRet<'call> {
        match self.intern_atom(name) {
            Ok(w) => self.ret_raw(w),
            Err(e) => BifRet::err(e),
        }
    }

    #[inline(always)]
    pub fn ret_bytes(&mut self, bytes: &[u8]) -> BifRet<'call> {
        match self.alloc_bytes(bytes) {
            Ok(w) => self.ret_raw(w),
            Err(e) => BifRet::err(e),
        }
    }

    #[inline(always)]
    pub fn ret_ok_tuple(&mut self, payload: RawWord) -> BifRet<'call> {
        let w = self.ctx.heap.alloc_tuple2(RawWord::atom(ATOM_OK), payload);
        self.ret_raw(w)
    }

    #[inline(always)]
    pub fn ret_error_tuple(&mut self, payload: RawWord) -> BifRet<'call> {
        let w = self
            .ctx
            .heap
            .alloc_tuple2(RawWord::atom(ATOM_ERROR), payload);
        self.ret_raw(w)
    }

    #[inline(always)]
    pub fn ret_error_atom(&mut self, reason: &str) -> BifRet<'call> {
        match self.intern_atom(reason) {
            Ok(r) => self.ret_error_tuple(r),
            Err(e) => BifRet::err(e),
        }
    }
}

/// Allocates a binary without size limit checks in `HeapMut` (convenience wrapper).
#[inline(always)]
pub fn alloc_binary_in_heap(heap: &mut HeapMut<'_>, bytes: &[u8]) -> RawWord {
    alloc_binary_raw(heap, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RegionOwnerBifExt;
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::bs_match::{bs_get_u8_raw, bs_start_match_raw};
    use dreamvm_core_heap::ets::EtsRegistry;

    /// A match context in `SPACE_OLD` whose cursor advance is still queued in the
    /// scope's `old_writes`: every byte-window reader must see the advanced cursor,
    /// not the stale one in the backing words.
    #[test]
    fn match_context_windows_read_the_queued_old_space_cursor() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let wire: Vec<u8> = (0..16).collect();
        let mut owner = RegionOwner::with_capacity(256, 512);
        let (mut mctx, overflow) = owner
            .with_heap_mut(|heap| {
                let bin = alloc_binary_raw(heap, &wire);
                bs_start_match_raw(heap, bin).unwrap()
            })
            .unwrap();
        owner.collect_minor(core::slice::from_mut(&mut mctx), overflow.as_ref());
        owner.collect_minor(core::slice::from_mut(&mut mctx), None);
        assert_eq!(mctx.ptr_space(), SPACE_OLD);

        owner
            .with_bif_ctx(|ctx| {
                // The advance queues in `ctx.heap.old_writes`; the old words still
                // hold the cursor at bit 0.
                assert_eq!(
                    bs_get_u8_raw(&mut ctx.heap, mctx).unwrap().as_small(),
                    Some(0)
                );
                assert!(ctx.heap.old_writes.is_some());
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                assert!(env.is_binary(mctx));
                assert_eq!(env.bit_size(mctx), Some(15 * 8));
                assert_eq!(
                    env.copy_aligned_bitstring_bytes(mctx).as_deref(),
                    Some(&wire[1..])
                );
                assert_eq!(env.as_aligned_bytes(mctx).as_deref(), Some(&wire[1..]));
            })
            .unwrap();
    }

    #[test]
    fn the_native_tuple_limit_is_otps_max_arityval() {
        // `erl_term.h`: `MAX_ARITYVAL` is `(1 << 24) - 1`; `list_to_tuple/1` of
        // 16_777_216 elements is `badarg` on OTP 29.1.2.
        assert_eq!(MAX_TUPLE_ARITY, 16_777_215);
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let too_many = vec![RawWord::nil(); MAX_TUPLE_ARITY + 1];
                assert_eq!(env.alloc_tuple(&too_many), Err(BifErr::SystemLimit));
            })
            .unwrap();
    }

    #[test]
    fn a_full_atom_table_refuses_new_names_but_finds_existing_ones() {
        let atoms = AtomTable::with_limit(dreamvm_core_word::AtomLimit::from_exact_cap(
            dreamvm_core_word::BOOTSTRAP_ATOMS.len() as u32 + 4,
        ));
        let known = atoms.intern("already_there");
        let mut filler = 0;
        while atoms.try_intern(&format!("filler_{filler}")).is_ok() {
            filler += 1;
        }
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_bif_ctx(|ctx| {
                let env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                assert_eq!(env.intern_atom("one_too_many"), Err(BifErr::SystemLimit));
                assert_eq!(env.intern_atom("already_there"), Ok(RawWord::atom(known)));
            })
            .unwrap();
    }

    #[test]
    fn the_atom_limit_counts_characters_not_utf8_bytes() {
        // OTP 29.1.2 accepts `list_to_atom/1` of 255 two-byte characters and raises
        // for 256.
        let within = "\u{e9}".repeat(MAX_ATOM_CHARS);
        let beyond = "\u{e9}".repeat(MAX_ATOM_CHARS + 1);
        assert!(within.len() > MAX_ATOM_CHARS);
        assert!(!exceeds_atom_char_limit(&within));
        assert!(exceeds_atom_char_limit(&beyond));
        assert!(!exceeds_atom_char_limit(&"a".repeat(MAX_ATOM_CHARS)));
        assert!(exceeds_atom_char_limit(&"a".repeat(MAX_ATOM_CHARS + 1)));

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_bif_ctx(|ctx| {
                let env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                assert!(env.intern_atom(&within).is_ok());
                assert_eq!(env.intern_atom(&beyond), Err(BifErr::SystemLimit));
            })
            .unwrap();
    }
}
