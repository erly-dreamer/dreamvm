//! External Term Format (ETF v131) and Erlang distribution framing.
//!
//! Encodes and decodes heap terms and detached slabs without building an
//! intermediate term tree. Compound term traversal uses explicit work stacks.

use core::cmp::Ordering;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_NATIVE_FUN, CLOSURE_FLAG_WIRE_FUN,
    EMPTY_TUPLE_RAW, FLATMAP_FLAG_ALL_ATOMS, FLATMAP_FLAG_SORTED_CANON, FunIdentityTable,
    HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN,
    HDR_SUBTAG_MASK, HDR_TUPLE, HeaderSubtag, HeaderWord, IMM_ATOM_TAG, IMM_BYTE_MASK, IMM_PID_TAG,
    IMM_PORT_TAG, NATIVE_FUN_WIRE_MAGIC, NIL_RAW, NodeIdentityTable, NodeSlot, RawWord, SMALL_MAX,
    SMALL_MIN, SPACE_DETACHED, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
    local_fun_entry,
};

use crate::binary::{ON_HEAP_BIN_LIMIT, alloc_sub_bin_raw, copy_packed_byte_range};
use crate::cold_resources::{
    ColdCustodyTable, ColdHandleId, ColdKind, ColdRef, SharedColdResourceTable, cold_handle_header,
};
use crate::compare::{ClosureEq, closures_eq_head};
use crate::flatmap::{MAX_FLATMAP_ARITY, alloc_flatmap_keys};
use crate::origin_alloc::OriginAlloc;
use crate::region::{
    BinBacking, HeapMut, OffHeapBinTable, ProcWordVec, TrackedBinBox, TurnRead,
    alloc_tracked_bin_box, alloc_tracked_bin_vec, compute_flatmap_flags,
    pack_bytes_le_into_proc_vec, pack_bytes_le_into_slice,
};

// ============================================================================
// Wire Protocol Constants & Safety Caps
// ============================================================================

pub const ETF_VERSION_MAGIC: u8 = 131;

/// Maximum size of the input body supplied to a term decoder.
pub const MAX_ETF_BYTES: usize = 256 * 1024 * 1024;
/// Default for [`EtfDecodeOpts::max_containers`]: the outstanding child
/// element positions across open decode frames (list tails included), not the
/// total number of containers or allocated bytes.
pub const MAX_ETF_CONTAINERS: usize = 16 * 1024 * 1024;
/// Separate byte limit on a single big integer's wire magnitude.
pub const MAX_BIGINT_BYTES: usize = 32 * 1024;
pub const MAX_ATOM_CHARACTERS: usize = 255;
pub const MAX_REF_IDS: usize = 5;
pub const EXT_REF_NODE_SLOT_MASK: u64 = (1 << 17) - 1;

pub const ATOM_CACHE_SIZE: usize = 2048;
pub const ATOM_CACHE_HASH_MOD: usize = 2039;
pub const MAX_ATOM_CACHE_ENTRIES_PER_MSG: usize = 255;
pub const DIST_FRAGMENT_SIZE: usize = 64 * 1024;
pub const DEFAULT_MAX_INFLIGHT_FRAG_STREAMS: usize = 1024;

const EMPTY_ATOM_SLOT: u32 = u32::MAX;
const UNCLAIMED_TIX: u8 = 0xFF;

// ETF v131 tags
pub const TAG_RECORD_EXT: u8 = 67;
pub const TAG_NEW_FLOAT_EXT: u8 = 70;
pub const TAG_BIT_BINARY_EXT: u8 = 77;
pub const TAG_ATOM_CACHE_REF: u8 = 82;
pub const TAG_NEW_PID_EXT: u8 = 88;

/// OTP's bounds on an identity of this node (`erl_term.h`, 64-bit): a pid number of
/// `_PID_NUM_SIZE` bits and a port number of `_PORT_NUM_SIZE` bits. A larger one decodes
/// as `badarg`, as does a `REFERENCE_EXT` or `NEW_REFERENCE_EXT` whose first word is not
/// below `MAX_REFERENCE`.
const MAX_INTERNAL_PID_NUMBER: u32 = (1 << 28) - 1;
const MAX_INTERNAL_PORT_NUMBER: u64 = (1 << 60) - 1;
const MAX_REFERENCE: u32 = 1 << 18;
pub const TAG_NEW_PORT_EXT: u8 = 89;
pub const TAG_NEWER_REFERENCE_EXT: u8 = 90;
pub const TAG_SMALL_INTEGER_EXT: u8 = 97;
pub const TAG_INTEGER_EXT: u8 = 98;
pub const TAG_FLOAT_EXT: u8 = 99;
pub const TAG_ATOM_EXT: u8 = 100;
pub const TAG_REFERENCE_EXT: u8 = 101;
pub const TAG_PORT_EXT: u8 = 102;
pub const TAG_PID_EXT: u8 = 103;
pub const TAG_SMALL_TUPLE_EXT: u8 = 104;
pub const TAG_LARGE_TUPLE_EXT: u8 = 105;
pub const TAG_NIL_EXT: u8 = 106;
pub const TAG_STRING_EXT: u8 = 107;
pub const TAG_LIST_EXT: u8 = 108;
pub const TAG_BINARY_EXT: u8 = 109;
pub const TAG_SMALL_BIG_EXT: u8 = 110;
pub const TAG_LARGE_BIG_EXT: u8 = 111;
pub const TAG_NEW_FUN_EXT: u8 = 112;
pub const TAG_EXPORT_EXT: u8 = 113;
pub const TAG_NEW_REFERENCE_EXT: u8 = 114;
pub const TAG_SMALL_ATOM_EXT: u8 = 115;
pub const TAG_MAP_EXT: u8 = 116;
pub const TAG_ATOM_UTF8_EXT: u8 = 118;
pub const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;
pub const TAG_V4_PORT_EXT: u8 = 120;

// Distribution frame tags
pub const DIST_HEADER_TAG: u8 = b'D';
pub const DIST_FRAG_HEADER_TAG: u8 = b'E';
pub const DIST_FRAG_CONT_TAG: u8 = b'F';
const DIST_FRAG_HDR_OVERHEAD: usize = 18; // [131, 'E'|'F', seq:u64, frag:u64]

// `HDR_EXTERNAL_ID` `ExtKind` sub-kinds stored in header `flags[1..0]`.
pub const EXT_KIND_PID: u8 = 0;
pub const EXT_KIND_PORT: u8 = 1;
pub const EXT_KIND_REF: u8 = 2;

// ============================================================================
// Public Configuration, Identity, Probe & Error Types
// ============================================================================

/// Two scalar fields returned by the ETF prefix probes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScalarPair {
    pub lo: u64,
    pub hi: u64,
}

/// Local VM node identity used when projecting immediate `Pid`/`Port`/`LocalRef` to/from wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmIdentity {
    pub node_atom_id: u32,
    pub node_name: String,
    pub creation: u32,
}

impl VmIdentity {
    pub fn new(atoms: &AtomTable, node_name: &str, creation: u32) -> Self {
        let node_atom_id = atoms.intern(node_name);
        Self {
            node_atom_id,
            node_name: node_name.to_owned(),
            creation,
        }
    }

    pub fn from_atom_id(atoms: &AtomTable, node_atom_id: u32, creation: u32) -> Option<Self> {
        let node_name = atoms.resolve(node_atom_id)?;
        Some(Self {
            node_atom_id,
            node_name,
            creation,
        })
    }
}

/// Atom, node, and resource authorities for one VM.
///
/// Construct `local_id` with this atom table and use the tables that own the
/// atom IDs, node slots, and cold handles in the terms being encoded or decoded.
#[derive(Clone, Copy)]
pub struct EtfContext<'a> {
    pub atoms: &'a AtomTable,
    pub nodes: &'a NodeIdentityTable,
    pub local_id: &'a VmIdentity,
    /// This VM's resource table. A decode resolves encoded cold handles through it; without
    /// it they decode to plain references (see `local_ref_words`).
    pub cold_table: Option<&'a SharedColdResourceTable>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EtfEncodeOpts {
    pub deterministic: bool,
    /// `term_to_binary/2` `local`: this VM's own pids, ports and references name
    /// their node as `NIL` with creation 0, the form `LOCAL_EXT` carries.
    pub local: bool,
}

/// Finds or makes a VM's export entry for `m:f/arity` (atom indices), as a trusted decode
/// does (`erts_export_get_or_make_stub`).
pub type SharedExportStubMaker = std::sync::Arc<dyn Fn(u32, u32, u32) + Send + Sync>;

/// How a decode resolves an `EXPORT_EXT` fun against the decoding VM's export table
/// (`dec_term` in `external.c`).
#[derive(Clone, Copy)]
pub enum ExportEntries<'a> {
    /// `binary_to_term/2` with `safe`: only an active export entry decodes
    /// (`erts_active_export_entry`); any other `M:F/A` is `badarg`.
    Active(&'a dyn Fn(u32, u32, u32) -> bool),
    /// A trusted decode finds or makes the entry (`erts_export_get_or_make_stub`).
    MakeStub(&'a dyn Fn(u32, u32, u32)),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EtfDecodeOpts {
    /// `binary_to_term/2` `safe`: atom resolution is read-only (an unknown
    /// atom is `badarg`) where unsafe decoding may intern, and a pid, port,
    /// or reference naming a node already interned keeps that identity while
    /// an unknown remote node identity is `badarg` instead of interning it.
    /// This option does
    /// not gate `EXPORT_EXT` resolution; pass an [`ExportEntries`] policy
    /// separately — without one these low-level entry points accept every
    /// export.
    pub safe: bool,
    pub used: bool,
    /// Byte cap on the supplied term body. Individual tags have additional limits.
    pub max_bytes: usize,
    /// Cap on the outstanding child element positions across open frames
    /// (list tails included) — not on the total number of containers or on
    /// allocated bytes. Empty tuples and maps reserve no positions.
    pub max_containers: usize,
    /// Inside `LOCAL_EXT`: a `NIL` node names this VM (creation 0).
    pub local: bool,
}

impl Default for EtfDecodeOpts {
    fn default() -> Self {
        Self {
            safe: false,
            used: false,
            max_bytes: MAX_ETF_BYTES,
            max_containers: MAX_ETF_CONTAINERS,
            local: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EtfDecoded {
    pub root: RawWord,
    pub bytes_consumed: usize,
    /// The decode's work in OTP's `binary_to_term` units ([`EtfDecodeCursor`]).
    pub units: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EtfEncodeErr {
    BadTerm,
    UnknownAtom(u32),
    UnknownNode(u32),
    SystemLimit,
    UnsupportedTerm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EtfDecodeErr {
    InvalidVersion(u8),
    Truncated,
    BadArg,
    SystemLimit,
    UnsupportedTag(u8),
    UnknownCacheSlot(u16),
    BadFraming,
}

// ============================================================================
// Unified Term Source Abstraction (`TurnRead` & `&HeapMut<'_>` incl. `TAG_OVERFLOW`)
// ============================================================================

/// Read-only view over either a `TurnRead<'_, '_>` (Young/Old/Literal/Detached)
/// or an active `&HeapMut<'_>` (Young/Old/Literal + `TAG_OVERFLOW` scratch).
/// Every binary slot returned in a term must resolve in the same slot namespace
/// through `read_bin_slice`.
pub trait RawWordSource {
    fn read_tail(&self, word: RawWord, expected_tag: u64) -> Option<&[RawWord]>;
    fn read_bin_slice(&self, bin_id: u32, byte_len: usize) -> Option<&[u8]>;
}

impl RawWordSource for TurnRead<'_, '_> {
    #[inline(always)]
    fn read_tail(&self, word: RawWord, expected_tag: u64) -> Option<&[RawWord]> {
        if word.tag() != expected_tag {
            return None;
        }
        self.space_slice(word.0).get(word.ptr_index()..)
    }

    #[inline(always)]
    fn read_bin_slice(&self, bin_id: u32, byte_len: usize) -> Option<&[u8]> {
        self.bins().get_slice(bin_id, byte_len)
    }
}

impl RawWordSource for HeapMut<'_> {
    #[inline(always)]
    fn read_tail(&self, word: RawWord, expected_tag: u64) -> Option<&[RawWord]> {
        self.object_tail(word, expected_tag)
    }

    #[inline(always)]
    fn read_bin_slice(&self, bin_id: u32, byte_len: usize) -> Option<&[u8]> {
        self.bins.get_slice(bin_id, byte_len)
    }
}

#[inline(always)]
const fn is_immediate_word(w: RawWord) -> bool {
    (w.0 & 0b110) == 0
}

#[inline(always)]
fn is_cons_like(w: RawWord) -> bool {
    w.tag() == TAG_CONS || matches!(w.as_overflow_ref(), Some((TAG_CONS, _)))
}

#[inline(always)]
fn is_tuple_like(w: RawWord) -> bool {
    w.tag() == TAG_TUPLE || matches!(w.as_overflow_ref(), Some((TAG_TUPLE, _)))
}

#[inline(always)]
fn is_boxed_like(w: RawWord) -> bool {
    w.tag() == TAG_BOXED || matches!(w.as_overflow_ref(), Some((TAG_BOXED, _)))
}

// ============================================================================
// Detached `SPACE_DETACHED` Slab (`OriginAlloc<Processes>`)
// ============================================================================

/// Owns a detached term graph. Pointers in `root` resolve in `words`, which
/// names binary backing in `bins` and live handles retained by `cold_refs`.
/// A receiver must keep the backing and custody alive when moving the graph, or
/// use [`Self::copy_root_to_heap`] to copy its reachable terms and their ownership.
pub struct DetachedEtfSlab {
    pub words: ProcWordVec,
    pub bins: OffHeapBinTable,
    /// Custody of the live cold handles the decode resolved (see `local_ref_words`).
    pub cold_refs: Vec<ColdRef>,
    pub root: RawWord,
}

impl Default for DetachedEtfSlab {
    fn default() -> Self {
        Self::new()
    }
}

impl DetachedEtfSlab {
    pub fn new() -> Self {
        let mut words: ProcWordVec = Vec::with_capacity_in(16, OriginAlloc::new());
        // Reserve word 0 as `NIL_RAW` so no detached object sits at index 0.
        words.push(RawWord::nil());
        Self {
            words,
            bins: OffHeapBinTable::new(),
            cold_refs: Vec::new(),
            root: RawWord::nil(),
        }
    }

    /// Returns a `TurnRead<'_, '_>` over `[Young=[], Old=[], Lit=[], Detached=&self.words]`.
    #[inline(always)]
    pub fn as_turn_read(&self) -> TurnRead<'_, '_> {
        TurnRead::new([&[], &[], &[], &self.words], &self.bins)
    }

    fn alloc_obj(&mut self, tag: u64, obj_words: &[RawWord]) -> RawWord {
        let idx = self.words.len();
        self.words.extend_from_slice(obj_words);
        RawWord::direct(tag, SPACE_DETACHED, idx)
    }
}

// ============================================================================
// 0-`sret`, 0-`panic_bounds_check` Hot Fast-Path Probes
// ============================================================================

/// Fast encoder probe for integers representable as `Small`, `[]`, and `{}`.
///
/// The low field reports the written length on success. The high field is 1 on
/// success and 0 on a miss or error.
#[inline(never)]
pub fn encode_etf_fast_probe(word: RawWord, out: &mut [u8]) -> ScalarPair {
    if !is_immediate_word(word) {
        return ScalarPair { lo: 0, hi: 0 };
    }
    if word.0 == NIL_RAW {
        let Some(dst) = out.first_chunk_mut::<2>() else {
            return ScalarPair { lo: 0, hi: 0 };
        };
        *dst = [ETF_VERSION_MAGIC, TAG_NIL_EXT];
        return ScalarPair { lo: 2, hi: 1 };
    }
    if word.0 == EMPTY_TUPLE_RAW {
        let Some(dst) = out.first_chunk_mut::<3>() else {
            return ScalarPair { lo: 0, hi: 0 };
        };
        *dst = [ETF_VERSION_MAGIC, TAG_SMALL_TUPLE_EXT, 0];
        return ScalarPair { lo: 3, hi: 1 };
    }
    if let Some(v) = word.as_small() {
        if (0..=255).contains(&v) {
            let Some(dst) = out.first_chunk_mut::<3>() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            *dst = [ETF_VERSION_MAGIC, TAG_SMALL_INTEGER_EXT, v as u8];
            return ScalarPair { lo: 3, hi: 1 };
        }
        if let Ok(v32) = i32::try_from(v) {
            let Some(dst) = out.first_chunk_mut::<6>() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            let be = v32.to_be_bytes();
            *dst = [
                ETF_VERSION_MAGIC,
                TAG_INTEGER_EXT,
                be[0],
                be[1],
                be[2],
                be[3],
            ];
            return ScalarPair { lo: 6, hi: 1 };
        }
        let mag = v.unsigned_abs();
        let le = mag.to_le_bytes();
        let n_bytes = (8 - (mag.leading_zeros() / 8)) as usize;
        let total = 4 + n_bytes;
        let Some(dst) = out.get_mut(..total) else {
            return ScalarPair { lo: 0, hi: 0 };
        };
        let Some((hdr, tail)) = dst.split_first_chunk_mut::<4>() else {
            return ScalarPair { lo: 0, hi: 0 };
        };
        let Some(src) = le.get(..n_bytes) else {
            return ScalarPair { lo: 0, hi: 0 };
        };
        *hdr = [
            ETF_VERSION_MAGIC,
            TAG_SMALL_BIG_EXT,
            n_bytes as u8,
            u8::from(v < 0),
        ];
        tail.copy_from_slice(src);
        return ScalarPair {
            lo: total as u64,
            hi: 1,
        };
    }
    ScalarPair { lo: 0, hi: 0 }
}

/// Decodes a single scalar ETF prefix (`Small`, `[]`, or `{}`).
///
/// The high field reports the bytes consumed, or 0 on a miss or error.
/// On success the low field holds the decoded word.
#[inline(never)]
pub fn decode_etf_fast_probe(bytes: &[u8]) -> ScalarPair {
    let Some((&ver, rest)) = bytes.split_first() else {
        return ScalarPair { lo: 0, hi: 0 };
    };
    if ver != ETF_VERSION_MAGIC {
        return ScalarPair { lo: 0, hi: 0 };
    }
    let Some((&tag, body)) = rest.split_first() else {
        return ScalarPair { lo: 0, hi: 0 };
    };
    match tag {
        TAG_NIL_EXT => ScalarPair { lo: NIL_RAW, hi: 2 },
        TAG_SMALL_TUPLE_EXT => {
            if let Some(&0) = body.first() {
                ScalarPair {
                    lo: EMPTY_TUPLE_RAW,
                    hi: 3,
                }
            } else {
                ScalarPair { lo: 0, hi: 0 }
            }
        }
        TAG_SMALL_INTEGER_EXT => {
            if let Some(&v) = body.first() {
                ScalarPair {
                    lo: RawWord::small(i64::from(v)).0,
                    hi: 3,
                }
            } else {
                ScalarPair { lo: 0, hi: 0 }
            }
        }
        TAG_INTEGER_EXT => {
            if let Some((chunk, _)) = body.split_first_chunk::<4>() {
                let v = i32::from_be_bytes(*chunk);
                ScalarPair {
                    lo: RawWord::small(i64::from(v)).0,
                    hi: 6,
                }
            } else {
                ScalarPair { lo: 0, hi: 0 }
            }
        }
        TAG_SMALL_BIG_EXT => {
            let Some((&[len_b, sign_b], mag_rest)) = body.split_first_chunk::<2>() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            let len = len_b as usize;
            let Some((mag_bytes, _)) = mag_rest.split_at_checked(len) else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            if sign_b > 1 {
                return ScalarPair { lo: 0, hi: 0 };
            }
            if let Some(word) = try_small_from_le_mag(sign_b == 1, mag_bytes) {
                ScalarPair {
                    lo: word.0,
                    hi: (4 + len) as u64,
                }
            } else {
                ScalarPair { lo: 0, hi: 0 }
            }
        }
        _ => ScalarPair { lo: 0, hi: 0 },
    }
}

// ============================================================================
// Iterative Numeric, Bitstring, Equality, & Ordering Helpers (0 Recursion!)
// ============================================================================

#[inline]
fn try_small_from_le_mag(is_neg: bool, mag_le: &[u8]) -> Option<RawWord> {
    let mut active = mag_le.len();
    while active > 0 && mag_le.get(active - 1).copied() == Some(0) {
        active -= 1;
    }
    if active == 0 {
        return Some(RawWord::small(0));
    }
    if active > 8 {
        return None;
    }
    let mut buf = [0u8; 8];
    if let (Some(dst), Some(src)) = (buf.get_mut(..active), mag_le.get(..active)) {
        dst.copy_from_slice(src);
    }
    let mag = u64::from_le_bytes(buf);
    if !is_neg {
        if mag <= SMALL_MAX as u64 {
            Some(RawWord::small(mag as i64))
        } else {
            None
        }
    } else if mag <= SMALL_MIN.unsigned_abs() {
        Some(RawWord::small((mag as i64).wrapping_neg()))
    } else {
        None
    }
}

#[inline]
fn pack_le_bytes_to_u64_limbs(mag_le: &[u8]) -> Vec<RawWord> {
    let mut active = mag_le.len();
    while active > 0 && mag_le.get(active - 1).copied() == Some(0) {
        active -= 1;
    }
    let Some(trimmed) = mag_le.get(..active) else {
        return Vec::new();
    };
    let (chunks, rem) = trimmed.as_chunks::<8>();
    let mut limbs = Vec::with_capacity(chunks.len() + usize::from(!rem.is_empty()));
    for chunk in chunks {
        limbs.push(RawWord(u64::from_le_bytes(*chunk)));
    }
    if !rem.is_empty() {
        let mut buf = [0u8; 8];
        if let Some(dst) = buf.get_mut(..rem.len()) {
            dst.copy_from_slice(rem);
        }
        limbs.push(RawWord(u64::from_le_bytes(buf)));
    }
    limbs
}

enum IntView<'a> {
    Small(i64),
    Big(bool, &'a [RawWord]),
}

fn as_int_view<'a>(src: &'a impl RawWordSource, w: RawWord) -> Option<IntView<'a>> {
    if let Some(s) = w.as_small() {
        return Some(IntView::Small(s));
    }
    let tail = src.read_tail(w, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return None;
    }
    let limb_count = RawWord::header_payload(hdr);
    let is_neg = ((hdr >> 7) & 1) != 0;
    let limbs = tail.get(1..1 + limb_count)?;
    Some(IntView::Big(is_neg, limbs))
}

fn active_limb_slice(limbs: &[RawWord]) -> &[RawWord] {
    let mut n = limbs.len();
    while n > 0 && limbs.get(n - 1).is_some_and(|w| w.0 == 0) {
        n -= 1;
    }
    limbs.get(..n).unwrap_or(&[])
}

fn cmp_bigint_mag(a: &[RawWord], b: &[RawWord]) -> Ordering {
    let sa = active_limb_slice(a);
    let sb = active_limb_slice(b);
    if sa.len() != sb.len() {
        return sa.len().cmp(&sb.len());
    }
    for (wa, wb) in sa.iter().zip(sb.iter()).rev() {
        let c = wa.0.cmp(&wb.0);
        if c != Ordering::Equal {
            return c;
        }
    }
    Ordering::Equal
}

fn cmp_int_views(a: &IntView<'_>, b: &IntView<'_>) -> Ordering {
    match (a, b) {
        (IntView::Small(ia), IntView::Small(ib)) => ia.cmp(ib),
        (IntView::Small(ia), IntView::Big(nb, lb)) => {
            let sb_slice = active_limb_slice(lb);
            if sb_slice.is_empty() {
                return ia.cmp(&0);
            }
            if *ia < 0 && !*nb {
                return Ordering::Less;
            }
            if *ia >= 0 && *nb {
                return Ordering::Greater;
            }
            let mag_a = [RawWord(ia.unsigned_abs())];
            let mc = cmp_bigint_mag(&mag_a, sb_slice);
            if *nb { mc.reverse() } else { mc }
        }
        (IntView::Big(na, la), IntView::Small(ib)) => {
            cmp_int_views(&IntView::Small(*ib), &IntView::Big(*na, la)).reverse()
        }
        (IntView::Big(na, la), IntView::Big(nb, lb)) => {
            let sa = active_limb_slice(la);
            let sb = active_limb_slice(lb);
            match (sa.is_empty(), sb.is_empty()) {
                (true, true) => return Ordering::Equal,
                (true, false) => {
                    return if *nb {
                        Ordering::Greater
                    } else {
                        Ordering::Less
                    };
                }
                (false, true) => {
                    return if *na {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    };
                }
                (false, false) => {}
            }
            if *na != *nb {
                return if *na {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            let mc = cmp_bigint_mag(sa, sb);
            if *na { mc.reverse() } else { mc }
        }
    }
}

fn read_float_word(src: &impl RawWordSource, w: RawWord) -> Option<f64> {
    let tail = src.read_tail(w, TAG_BOXED)?;
    let pair = tail.first_chunk::<2>()?;
    if (pair[0].0 & HDR_SUBTAG_MASK) != HDR_FLOAT {
        return None;
    }
    Some(f64::from_bits(pair[1].0))
}

fn read_bin_range<'a>(
    src: &'a impl RawWordSource,
    tail: &'a [RawWord],
    start: usize,
    end: usize,
) -> Option<Cow<'a, [u8]>> {
    let hdr = tail.first()?.0;
    let total = RawWord::header_payload(hdr);
    if end > total {
        return None;
    }
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let words = tail.get(1..1 + total.div_ceil(8))?;
            Some(Cow::Owned(copy_packed_byte_range(words, start, end)?))
        }
        HDR_REFC_BIN => {
            let bin_id = tail.get(1)?.0 as u32;
            let bytes = src.read_bin_slice(bin_id, total)?.get(start..end)?;
            Some(Cow::Borrowed(bytes))
        }
        _ => None,
    }
}

struct BitstringData<'a> {
    bytes: Cow<'a, [u8]>,
    bit_len: usize,
}

/// The content of a heap, refc, or sub binary and its length in bits.
///
/// Bytes run most significant bit first; a partial last byte keeps its bits in
/// the high end and zeroes the rest.
pub fn read_bitstring<'a>(
    src: &'a impl RawWordSource,
    w: RawWord,
) -> Option<(std::borrow::Cow<'a, [u8]>, usize)> {
    let data = read_bitstring_data(src, w)?;
    Some((data.bytes, data.bit_len))
}

fn read_bitstring_data<'a>(src: &'a impl RawWordSource, w: RawWord) -> Option<BitstringData<'a>> {
    let tail = src.read_tail(w, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            Some(BitstringData {
                bytes: read_bin_range(src, tail, 0, byte_len)?,
                bit_len: byte_len.checked_mul(8)?,
            })
        }
        HDR_SUB_BIN => {
            let sub = tail.first_chunk::<4>()?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let orig = sub[1];
            let byte_off = sub[2].0 as usize;
            let byte_len = sub[3].0 as usize;
            let orig_tail = src.read_tail(orig, TAG_BOXED)?;
            let orig_hdr = orig_tail.first()?.0;
            let root_len = RawWord::header_payload(orig_hdr);
            let base_bit = byte_off.checked_mul(8)?.checked_add(bit_off_rem as usize)?;
            let total_bits = byte_len.checked_mul(8)?.checked_add(bit_len_rem as usize)?;
            let end_bit = base_bit.checked_add(total_bits)?;
            if end_bit > root_len.checked_mul(8)? {
                return None;
            }
            let bytes = read_bin_range(src, orig_tail, byte_off, end_bit.div_ceil(8))?;
            if bit_off_rem == 0 && bit_len_rem == 0 {
                return Some(BitstringData {
                    bytes,
                    bit_len: total_bits,
                });
            }
            let out_bytes = total_bits.div_ceil(8);
            let mut packed = bytes.into_owned();
            if bit_off_rem != 0 {
                let shift = bit_off_rem;
                for i in 0..out_bytes {
                    let b1 = packed.get(i + 1).copied().unwrap_or(0);
                    packed[i] = (packed[i] << shift) | (b1 >> (8 - shift));
                }
            }
            packed.truncate(out_bytes);
            if !total_bits.is_multiple_of(8)
                && let Some(last) = packed.last_mut()
            {
                let keep = total_bits % 8;
                *last &= 0xFFu8 << (8 - keep);
            }
            Some(BitstringData {
                bytes: Cow::Owned(packed),
                bit_len: total_bits,
            })
        }
        _ => None,
    }
}

fn cmp_bitstrings(a: &BitstringData<'_>, b: &BitstringData<'_>) -> Ordering {
    let min_bits = a.bit_len.min(b.bit_len);
    let full_bytes = min_bits / 8;
    let sa = a.bytes.as_ref();
    let sb = b.bytes.as_ref();
    if let (Some(pa), Some(pb)) = (sa.get(..full_bytes), sb.get(..full_bytes)) {
        let c = pa.cmp(pb);
        if c != Ordering::Equal {
            return c;
        }
    }
    let rem_bits = min_bits % 8;
    if rem_bits > 0 {
        let mask = 0xFFu8 << (8 - rem_bits);
        let ba = sa.get(full_bytes).copied().unwrap_or(0) & mask;
        let bb = sb.get(full_bytes).copied().unwrap_or(0) & mask;
        let c = ba.cmp(&bb);
        if c != Ordering::Equal {
            return c;
        }
    }
    a.bit_len.cmp(&b.bit_len)
}

/// Iteratively collects all `(key, val)` pairs from a `FlatMap` or `HAMT` (`0` recursion).
pub fn collect_map_pairs_iter(
    src: &impl RawWordSource,
    map: RawWord,
) -> Option<Vec<(RawWord, RawWord)>> {
    let tail = src.read_tail(map, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr);
            if arity > MAX_FLATMAP_ARITY {
                return None;
            }
            if arity == 0 {
                return Some(Vec::new());
            }
            let map_words = tail.get(..2 + arity)?;
            let keys_word = map_words[1];
            let kt_tail = src.read_tail(keys_word, TAG_TUPLE)?;
            let kt_hdr = kt_tail.first()?.0;
            if (kt_hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(kt_hdr) != arity {
                return None;
            }
            let keys = kt_tail.get(1..1 + arity)?;
            let vals = map_words.get(2..2 + arity)?;
            let mut out = Vec::with_capacity(arity);
            for (&k, &v) in keys.iter().zip(vals.iter()) {
                out.push((k, v));
            }
            Some(out)
        }
        HDR_HAMT_NODE => {
            let size = crate::hamt::hamt_head_size(tail)?;
            let mut out = Vec::with_capacity(size);
            crate::hamt::for_each_hamt_pair_raw(src, map, |k, v| out.push((k, v)))?;
            (out.len() == size).then_some(out)
        }
        _ => None,
    }
}

/// Exact structural equality (`=:=`) using an iterative term walk over `RawWordSource`.
pub fn etf_term_eq_exact(src: &impl RawWordSource, a_root: RawWord, b_root: RawWord) -> bool {
    etf_term_eq_exact_with_funs(src, None, a_root, b_root)
}

/// Iterative exact structural equality (`=:=`) over `RawWordSource`, resolving local closures via `funs`.
pub fn etf_term_eq_exact_with_funs(
    src: &impl RawWordSource,
    funs: Option<&FunIdentityTable>,
    a_root: RawWord,
    b_root: RawWord,
) -> bool {
    etf_term_eq_exact_with_ctx(src, funs, None, a_root, b_root)
}

fn etf_term_eq_exact_with_ctx(
    src: &impl RawWordSource,
    funs: Option<&FunIdentityTable>,
    ctx: Option<EtfContext<'_>>,
    a_root: RawWord,
    b_root: RawWord,
) -> bool {
    if a_root == b_root {
        return true;
    }
    let mut stack = vec![(a_root, b_root)];
    while let Some((mut a, mut b)) = stack.pop() {
        while is_cons_like(a) && is_cons_like(b) {
            if a == b {
                break;
            }
            let (Some(pa), Some(pb)) = (
                src.read_tail(a, TAG_CONS).and_then(|s| s.get(..2)),
                src.read_tail(b, TAG_CONS).and_then(|s| s.get(..2)),
            ) else {
                return false;
            };
            if pa[0] != pb[0] {
                stack.push((pa[0], pb[0]));
            }
            a = pa[1];
            b = pb[1];
        }
        if a == b {
            continue;
        }
        if is_tuple_like(a) && is_tuple_like(b) {
            let (Some(ta), Some(tb)) = (src.read_tail(a, TAG_TUPLE), src.read_tail(b, TAG_TUPLE))
            else {
                return false;
            };
            let (Some(&ha), Some(&hb)) = (ta.first(), tb.first()) else {
                return false;
            };
            if (ha.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || ha != hb {
                return false;
            }
            let arity = RawWord::header_payload(ha.0);
            let (Some(ea), Some(eb)) = (ta.get(1..1 + arity), tb.get(1..1 + arity)) else {
                return false;
            };
            for (&x, &y) in ea.iter().zip(eb.iter()).rev() {
                if x != y {
                    stack.push((x, y));
                }
            }
            continue;
        }
        if let (Some(fa), Some(fb)) = (read_float_word(src, a), read_float_word(src, b)) {
            if fa.to_bits() != fb.to_bits() {
                return false;
            }
            continue;
        }
        if let (Some(ia), Some(ib)) = (as_int_view(src, a), as_int_view(src, b)) {
            if cmp_int_views(&ia, &ib) != Ordering::Equal {
                return false;
            }
            continue;
        }
        if let (Some(ba), Some(bb)) = (read_bitstring_data(src, a), read_bitstring_data(src, b)) {
            if ba.bit_len == bb.bit_len && cmp_bitstrings(&ba, &bb) == Ordering::Equal {
                continue;
            }
            return false;
        }
        if is_boxed_like(a)
            && is_boxed_like(b)
            && let (Some(ta), Some(tb)) = (src.read_tail(a, TAG_BOXED), src.read_tail(b, TAG_BOXED))
            && let (Some(&ha), Some(&hb)) = (ta.first(), tb.first())
        {
            let sa = ha.0 & HDR_SUBTAG_MASK;
            let sb = hb.0 & HDR_SUBTAG_MASK;
            if matches!(sa, HDR_FLATMAP | HDR_HAMT_NODE)
                && matches!(sb, HDR_FLATMAP | HDR_HAMT_NODE)
            {
                let (Some(mut pa), Some(mut pb)) = (
                    collect_map_pairs_iter(src, a),
                    collect_map_pairs_iter(src, b),
                ) else {
                    return false;
                };
                if pa.len() != pb.len() {
                    return false;
                }
                sort_pairs_iter(src, None, ctx, funs, &mut pa);
                sort_pairs_iter(src, None, ctx, funs, &mut pb);
                for ((ka, va), (kb, vb)) in pa.into_iter().zip(pb).rev() {
                    stack.push((va, vb));
                    stack.push((ka, kb));
                }
                continue;
            }
            if sa == HDR_NATIVE_REC && sb == HDR_NATIVE_REC {
                if ha != hb || ta.get(1) != tb.get(1) {
                    return false;
                }
                let (Some((ka, va)), Some((kb, vb))) =
                    (native_record_fields(src, ta), native_record_fields(src, tb))
                else {
                    return false;
                };
                if ka != kb {
                    return false;
                }
                stack.extend(va.iter().copied().zip(vb.iter().copied()).rev());
                continue;
            }
            if sa == sb && (sa == HDR_LOCAL_REF || sa == HDR_COLD_HANDLE) {
                if ha == hb && ta.get(1) == tb.get(1) {
                    continue;
                }
                return false;
            }
            if sa == sb && sa == HDR_EXTERNAL_ID {
                if external_ids_equal(ta, tb) {
                    continue;
                }
                return false;
            }
            if sa == sb && sa == HDR_CLOSURE {
                match closures_eq_head(ta, tb, funs) {
                    ClosureEq::Equal => continue,
                    ClosureEq::NotEqual => return false,
                    ClosureEq::CheckWireUniq {
                        uniq_a,
                        uniq_b,
                        env_a,
                        env_b,
                    } => {
                        let (Some(ba), Some(bb)) = (
                            read_bitstring_data(src, uniq_a),
                            read_bitstring_data(src, uniq_b),
                        ) else {
                            return false;
                        };
                        if ba.bit_len != bb.bit_len || cmp_bitstrings(&ba, &bb) != Ordering::Equal {
                            return false;
                        }
                        for (&x, &y) in env_a.iter().zip(env_b.iter()).rev() {
                            if x != y {
                                stack.push((x, y));
                            }
                        }
                        continue;
                    }
                    ClosureEq::PushEnv(ea, eb) => {
                        for (&x, &y) in ea.iter().zip(eb.iter()).rev() {
                            if x != y {
                                stack.push((x, y));
                            }
                        }
                        continue;
                    }
                }
            }
        }
        return false;
    }
    true
}

fn native_record_fields<'a>(
    src: &'a impl RawWordSource,
    tail: &'a [RawWord],
) -> Option<(&'a [RawWord], &'a [RawWord])> {
    let len = RawWord::header_payload(tail.first()?.0);
    let vals = tail.get(3..)?.get(..len)?;
    let keys_word = *tail.get(2)?;
    if len == 0 {
        return (keys_word == RawWord::EMPTY_TUPLE).then_some((&[], vals));
    }
    let keys = src.read_tail(keys_word, TAG_TUPLE)?;
    let (header, keys) = keys.split_first()?;
    if (header.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(header.0) != len {
        return None;
    }
    Some((keys.get(..len)?, vals))
}

fn map_key_rank(src: &impl RawWordSource, w: RawWord) -> u8 {
    if w.as_small().is_some() {
        return 0;
    }
    if w.0 == NIL_RAW {
        return 10;
    }
    if w.0 == EMPTY_TUPLE_RAW || is_tuple_like(w) {
        return 7;
    }
    if is_cons_like(w) {
        return 11;
    }
    match w.0 & IMM_BYTE_MASK {
        IMM_ATOM_TAG => return 2,
        IMM_PORT_TAG => return 5,
        IMM_PID_TAG => return 6,
        _ => {}
    }
    if let Some(tail) = src.read_tail(w, TAG_BOXED)
        && let Some(&hdr) = tail.first()
    {
        let sub = hdr.0 & HDR_SUBTAG_MASK;
        return match sub {
            HDR_BIG_INT => 0,
            HDR_FLOAT => 1,
            HDR_LOCAL_REF | HDR_COLD_HANDLE => 3,
            HDR_CLOSURE => 4,
            HDR_NATIVE_REC => 8,
            HDR_FLATMAP | HDR_HAMT_NODE => 9,
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => 12,
            HDR_EXTERNAL_ID => match HeaderWord(hdr.0).flags() & 0b11 {
                EXT_KIND_REF => 3,
                EXT_KIND_PORT => 5,
                _ => 6,
            },
            _ => 13,
        };
    }
    13
}

/// Bottom-up merge sort of map pairs. Key comparisons use the iterative ETF
/// term walker, including when a key itself contains a map.
fn sort_pairs_iter(
    src: &impl RawWordSource,
    atoms: Option<&AtomTable>,
    ctx: Option<EtfContext<'_>>,
    funs: Option<&FunIdentityTable>,
    pairs: &mut [(RawWord, RawWord)],
) {
    if pairs.len() <= 1 {
        return;
    }
    // Iterative bottom-up merge sort over `pairs`.
    let n = pairs.len();
    let mut width = 1usize;
    let mut scratch = Vec::with_capacity(n);
    while width < n {
        scratch.clear();
        let mut left = 0usize;
        while left < n {
            let mid = (left + width).min(n);
            let right = (left + 2 * width).min(n);
            let mut i = left;
            let mut j = mid;
            while i < mid && j < right {
                if let (Some(&pi), Some(&pj)) = (pairs.get(i), pairs.get(j)) {
                    if etf_map_key_cmp_with_ctx(src, atoms, ctx, funs, pi.0, pj.0)
                        != Ordering::Greater
                    {
                        scratch.push(pi);
                        i += 1;
                    } else {
                        scratch.push(pj);
                        j += 1;
                    }
                } else {
                    break;
                }
            }
            if let Some(rem_l) = pairs.get(i..mid) {
                scratch.extend_from_slice(rem_l);
            }
            if let Some(rem_r) = pairs.get(j..right) {
                scratch.extend_from_slice(rem_r);
            }
            left += 2 * width;
        }
        pairs.copy_from_slice(&scratch);
        width *= 2;
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum NodeCmpKey {
    Named(String, u32),
    LocalFallback,
    SlotFallback(u32),
}

fn resolve_node_cmp_key_local(ctx: Option<EtfContext<'_>>) -> NodeCmpKey {
    if let Some(c) = ctx {
        NodeCmpKey::Named(c.local_id.node_name.clone(), c.local_id.creation)
    } else {
        NodeCmpKey::LocalFallback
    }
}

fn resolve_node_cmp_key_slot(ctx: Option<EtfContext<'_>>, slot: NodeSlot) -> NodeCmpKey {
    if let Some(c) = ctx
        && let Some((name, cr)) = c.nodes.resolve(slot)
    {
        NodeCmpKey::Named(name, cr)
    } else {
        NodeCmpKey::SlotFallback(slot.0)
    }
}

fn cmp_atom_ids(atoms: Option<&AtomTable>, ia: u32, ib: u32) -> Ordering {
    if ia == ib {
        return Ordering::Equal;
    }
    if let Some(tbl) = atoms
        && let (Some(sa), Some(sb)) = (tbl.resolve(ia), tbl.resolve(ib))
    {
        sa.as_bytes().cmp(sb.as_bytes())
    } else {
        ia.cmp(&ib)
    }
}

/// Equality of two `HDR_EXTERNAL_ID` objects given from their headers on.
///
/// Pids and ports compare their two words. References compare node and ids, with
/// missing ids equal to zero, as OTP's `eq` does (`erts/emulator/beam/utils.c`
/// `ref_common`), whichever layout either side uses.
pub fn external_ids_equal(ta: &[RawWord], tb: &[RawWord]) -> bool {
    match (
        dreamvm_core_word::erly_bridge::external_ref_parts(ta),
        dreamvm_core_word::erly_bridge::external_ref_parts(tb),
    ) {
        (Some((sa, ia, _)), Some((sb, ib, _))) => sa == sb && ia == ib,
        (None, None) => ta.first() == tb.first() && ta.get(1) == tb.get(1),
        _ => false,
    }
}

fn identity_node_cmp_key(
    ctx: Option<EtfContext<'_>>,
    node: crate::compare::IdentityNode,
) -> NodeCmpKey {
    match node {
        crate::compare::IdentityNode::Local => resolve_node_cmp_key_local(ctx),
        crate::compare::IdentityNode::Remote(slot) => resolve_node_cmp_key_slot(ctx, slot),
    }
}

fn read_ref_cmp_tuple(
    src: &impl RawWordSource,
    w: RawWord,
    ctx: Option<EtfContext<'_>>,
) -> Option<(NodeCmpKey, [u32; 5])> {
    let (node, ids) = crate::compare::ref_cmp_key(src.read_tail(w, TAG_BOXED)?)?;
    Some((identity_node_cmp_key(ctx, node), ids))
}

fn read_port_cmp_tuple(
    src: &impl RawWordSource,
    w: RawWord,
    ctx: Option<EtfContext<'_>>,
) -> Option<(NodeCmpKey, u64)> {
    let (node, number) = crate::compare::port_cmp_key(w, src.read_tail(w, TAG_BOXED))?;
    Some((identity_node_cmp_key(ctx, node), number))
}

fn read_pid_cmp_tuple(
    src: &impl RawWordSource,
    w: RawWord,
    ctx: Option<EtfContext<'_>>,
) -> Option<(u32, u32, NodeCmpKey)> {
    let (serial, number, node) = crate::compare::pid_cmp_key(w, src.read_tail(w, TAG_BOXED))?;
    Some((serial, number, identity_node_cmp_key(ctx, node)))
}

enum CmpState {
    ComparePair(RawWord, RawWord),
    SortMapPair {
        pa: Vec<(RawWord, RawWord)>,
        pb: Vec<(RawWord, RawWord)>,
        phase: MapSortPhase,
        width: usize,
        left: usize,
        i: usize,
        j: usize,
        scratch: Vec<(RawWord, RawWord)>,
    },
}

#[derive(Clone, Copy)]
enum MapSortPhase {
    SortA,
    SortB,
}

/// Iterative exact map-key ordering for terms in the same source.
///
/// Atoms use their names when the table resolves them, and their IDs otherwise.
/// This helper orders node identities by local identity or node slot. Wire
/// emission has the VM context and uses node names and creations instead.
pub fn etf_map_key_cmp(
    src: &impl RawWordSource,
    atoms: Option<&AtomTable>,
    a_root: RawWord,
    b_root: RawWord,
) -> Ordering {
    etf_map_key_cmp_with_ctx(src, atoms, None, None, a_root, b_root)
}

fn etf_map_key_cmp_with_ctx(
    src: &impl RawWordSource,
    atoms: Option<&AtomTable>,
    ctx: Option<EtfContext<'_>>,
    funs: Option<&FunIdentityTable>,
    a_root: RawWord,
    b_root: RawWord,
) -> Ordering {
    let atoms = atoms.or_else(|| ctx.map(|c| c.atoms));
    let funs = funs.or_else(|| atoms.and_then(AtomTable::fun_table));
    if a_root == b_root {
        return Ordering::Equal;
    }
    let mut stack: Vec<CmpState> = vec![CmpState::ComparePair(a_root, b_root)];
    let mut last_ord = Ordering::Equal;

    while let Some(state) = stack.pop() {
        match state {
            CmpState::SortMapPair {
                mut pa,
                mut pb,
                phase,
                mut width,
                mut left,
                mut i,
                mut j,
                mut scratch,
            } => {
                // Consume the comparison result from the top of the stack, or advance merge step.
                let active_len = match phase {
                    MapSortPhase::SortA => pa.len(),
                    MapSortPhase::SortB => pb.len(),
                };
                if width > 0 && left < active_len {
                    let arr = match phase {
                        MapSortPhase::SortA => &pa,
                        MapSortPhase::SortB => &pb,
                    };
                    if let (Some(&pi), Some(&pj)) = (arr.get(i), arr.get(j)) {
                        if last_ord != Ordering::Greater {
                            scratch.push(pi);
                            i += 1;
                        } else {
                            scratch.push(pj);
                            j += 1;
                        }
                    }
                    // Continue merging without returning to parent until a new pair comparison is needed.
                    let mut next_needed: Option<(RawWord, RawWord)> = None;
                    while width < active_len {
                        while left < active_len {
                            let mid2 = (left + width).min(active_len);
                            let right2 = (left + 2 * width).min(active_len);
                            let arr2 = match phase {
                                MapSortPhase::SortA => &pa,
                                MapSortPhase::SortB => &pb,
                            };
                            if i < mid2
                                && j < right2
                                && let (Some(&pi), Some(&pj)) = (arr2.get(i), arr2.get(j))
                            {
                                next_needed = Some((pi.0, pj.0));
                                break;
                            }
                            if let Some(rl) = arr2.get(i..mid2) {
                                scratch.extend_from_slice(rl);
                            }
                            if let Some(rr) = arr2.get(j..right2) {
                                scratch.extend_from_slice(rr);
                            }
                            left += 2 * width;
                            i = left;
                            j = (left + width).min(active_len);
                        }
                        if next_needed.is_some() {
                            break;
                        }
                        let dst = match phase {
                            MapSortPhase::SortA => &mut pa,
                            MapSortPhase::SortB => &mut pb,
                        };
                        dst.clear();
                        dst.extend_from_slice(&scratch);
                        scratch.clear();
                        width *= 2;
                        left = 0;
                        i = 0;
                        j = width.min(active_len);
                    }
                    if let Some((ka, kb)) = next_needed {
                        stack.push(CmpState::SortMapPair {
                            pa,
                            pb,
                            phase,
                            width,
                            left,
                            i,
                            j,
                            scratch,
                        });
                        stack.push(CmpState::ComparePair(ka, kb));
                        continue;
                    }
                }

                match phase {
                    MapSortPhase::SortA => {
                        if pb.len() > 1 {
                            let blen = pb.len();
                            let mut init_left = 0usize;
                            let mut init_i = 0usize;
                            let mut init_j = 1usize.min(blen);
                            let mut need = None;
                            while init_left < blen {
                                let mid = (init_left + 1).min(blen);
                                let right = (init_left + 2).min(blen);
                                if init_i < mid
                                    && init_j < right
                                    && let (Some(&p0), Some(&p1)) = (pb.get(init_i), pb.get(init_j))
                                {
                                    need = Some((p0.0, p1.0));
                                    break;
                                }
                                if let Some(rl) = pb.get(init_i..mid) {
                                    scratch.extend_from_slice(rl);
                                }
                                init_left += 2;
                                init_i = init_left;
                                init_j = (init_left + 1).min(blen);
                            }
                            if let Some((ka, kb)) = need {
                                stack.push(CmpState::SortMapPair {
                                    pa,
                                    pb,
                                    phase: MapSortPhase::SortB,
                                    width: 1,
                                    left: init_left,
                                    i: init_i,
                                    j: init_j,
                                    scratch,
                                });
                                stack.push(CmpState::ComparePair(ka, kb));
                                continue;
                            }
                        }
                        // Reset `last_ord` after internal sort steps before comparing sorted map pairs!
                        last_ord = Ordering::Equal;
                        for ((_, va), (_, vb)) in pa.iter().zip(pb.iter()).rev() {
                            if va != vb {
                                stack.push(CmpState::ComparePair(*va, *vb));
                            }
                        }
                        for ((ka, _), (kb, _)) in pa.iter().zip(pb.iter()).rev() {
                            if ka != kb {
                                stack.push(CmpState::ComparePair(*ka, *kb));
                            }
                        }
                    }
                    MapSortPhase::SortB => {
                        last_ord = Ordering::Equal;
                        for ((_, va), (_, vb)) in pa.iter().zip(pb.iter()).rev() {
                            if va != vb {
                                stack.push(CmpState::ComparePair(*va, *vb));
                            }
                        }
                        for ((ka, _), (kb, _)) in pa.iter().zip(pb.iter()).rev() {
                            if ka != kb {
                                stack.push(CmpState::ComparePair(*ka, *kb));
                            }
                        }
                    }
                }
            }
            CmpState::ComparePair(mut a, mut b) => {
                while is_cons_like(a) && is_cons_like(b) {
                    if a == b {
                        break;
                    }
                    let (Some(pa), Some(pb)) = (
                        src.read_tail(a, TAG_CONS).and_then(|s| s.get(..2)),
                        src.read_tail(b, TAG_CONS).and_then(|s| s.get(..2)),
                    ) else {
                        last_ord = a.0.cmp(&b.0);
                        break;
                    };
                    if pa[1] != pb[1] {
                        stack.push(CmpState::ComparePair(pa[1], pb[1]));
                    }
                    a = pa[0];
                    b = pb[0];
                }
                if a == b {
                    last_ord = Ordering::Equal;
                    continue;
                }
                let ra = map_key_rank(src, a);
                let rb = map_key_rank(src, b);
                let ord_opt: Option<Ordering> = match ra {
                    _ if ra != rb => Some(ra.cmp(&rb)),
                    0 => match (as_int_view(src, a), as_int_view(src, b)) {
                        (Some(ia), Some(ib)) => Some(cmp_int_views(&ia, &ib)),
                        _ => Some(a.0.cmp(&b.0)),
                    },
                    1 => match (read_float_word(src, a), read_float_word(src, b)) {
                        (Some(fa), Some(fb)) => Some(fa.total_cmp(&fb)),
                        _ => Some(a.0.cmp(&b.0)),
                    },
                    2 => {
                        let ia = a.as_atom().unwrap_or(0);
                        let ib = b.as_atom().unwrap_or(0);
                        Some(cmp_atom_ids(atoms, ia, ib))
                    }
                    3 => match (
                        read_ref_cmp_tuple(src, a, ctx),
                        read_ref_cmp_tuple(src, b, ctx),
                    ) {
                        (Some(ka), Some(kb)) => Some(ka.cmp(&kb)),
                        _ => Some(Ordering::Equal),
                    },
                    4 => {
                        if let (Some(ta), Some(tb)) =
                            (src.read_tail(a, TAG_BOXED), src.read_tail(b, TAG_BOXED))
                            && let (Some(&ha), Some(&hb)) = (ta.first(), tb.first())
                        {
                            let fa = ((ha.0 >> 7) & 0xFF) as u8;
                            let fb = ((hb.0 >> 7) & 0xFF) as u8;
                            let ext_a = (fa & CLOSURE_FLAG_EXT_FUN) != 0;
                            let ext_b = (fb & CLOSURE_FLAG_EXT_FUN) != 0;
                            if ext_a && ext_b {
                                let pa = ta.get(1).map_or(0, |w| w.0);
                                let pb = tb.get(1).map_or(0, |w| w.0);
                                let ar_a = ta.get(2).and_then(|w| w.as_small()).unwrap_or(0);
                                let ar_b = tb.get(2).and_then(|w| w.as_small()).unwrap_or(0);
                                let c = cmp_atom_ids(atoms, (pa >> 32) as u32, (pb >> 32) as u32)
                                    .then_with(|| cmp_atom_ids(atoms, pa as u32, pb as u32))
                                    .then_with(|| ar_a.cmp(&ar_b));
                                Some(c)
                            } else if ext_a != ext_b {
                                Some(ext_a.cmp(&ext_b))
                            } else {
                                let (c, ea, eb) =
                                    match (local_fun_entry(ta, funs), local_fun_entry(tb, funs)) {
                                        (Some(ia), Some(ib)) => (
                                            cmp_atom_ids(atoms, ia.module_atom, ib.module_atom)
                                                .then_with(|| ia.index.cmp(&ib.index))
                                                .then_with(|| match (ia.old_uniq, ib.old_uniq) {
                                                    (Some(a), Some(b)) => a.cmp(&b),
                                                    _ => Ordering::Equal,
                                                })
                                                .then_with(|| ia.env_len.cmp(&ib.env_len)),
                                            ta.get(ia.env_start..ia.env_start + ia.env_len),
                                            tb.get(ib.env_start..ib.env_start + ib.env_len),
                                        ),
                                        _ => {
                                            let la = RawWord::header_payload(ha.0);
                                            let lb = RawWord::header_payload(hb.0);
                                            (
                                                (fa, ta.get(1).map(|w| w.0))
                                                    .cmp(&(fb, tb.get(1).map(|w| w.0)))
                                                    .then(la.cmp(&lb)),
                                                ta.get(2..2 + la),
                                                tb.get(2..2 + lb),
                                            )
                                        }
                                    };
                                if c != Ordering::Equal {
                                    Some(c)
                                } else {
                                    last_ord = Ordering::Equal;
                                    if let (Some(ea), Some(eb)) = (ea, eb) {
                                        for (&x, &y) in ea.iter().zip(eb.iter()).rev() {
                                            if x != y {
                                                stack.push(CmpState::ComparePair(x, y));
                                            }
                                        }
                                    }
                                    None
                                }
                            }
                        } else {
                            Some(Ordering::Equal)
                        }
                    }
                    5 => match (
                        read_port_cmp_tuple(src, a, ctx),
                        read_port_cmp_tuple(src, b, ctx),
                    ) {
                        (Some(ka), Some(kb)) => Some(ka.cmp(&kb)),
                        _ => Some(Ordering::Equal),
                    },
                    6 => match (
                        read_pid_cmp_tuple(src, a, ctx),
                        read_pid_cmp_tuple(src, b, ctx),
                    ) {
                        (Some(ka), Some(kb)) => Some(ka.cmp(&kb)),
                        _ => Some(Ordering::Equal),
                    },
                    7 => {
                        if a.0 == EMPTY_TUPLE_RAW {
                            Some(Ordering::Less)
                        } else if b.0 == EMPTY_TUPLE_RAW {
                            Some(Ordering::Greater)
                        } else if let (Some(ta), Some(tb)) =
                            (src.read_tail(a, TAG_TUPLE), src.read_tail(b, TAG_TUPLE))
                        {
                            let aa = ta.first().map_or(0, |h| RawWord::header_payload(h.0));
                            let ab = tb.first().map_or(0, |h| RawWord::header_payload(h.0));
                            if aa != ab {
                                Some(aa.cmp(&ab))
                            } else {
                                last_ord = Ordering::Equal;
                                if let (Some(ea), Some(eb)) = (ta.get(1..1 + aa), tb.get(1..1 + ab))
                                {
                                    for (&x, &y) in ea.iter().zip(eb.iter()).rev() {
                                        if x != y {
                                            stack.push(CmpState::ComparePair(x, y));
                                        }
                                    }
                                }
                                None
                            }
                        } else {
                            Some(Ordering::Equal)
                        }
                    }
                    8 => {
                        if let (Some(ta), Some(tb)) =
                            (src.read_tail(a, TAG_BOXED), src.read_tail(b, TAG_BOXED))
                            && let (Some([ha, pa, ..]), Some([hb, pb, ..])) =
                                (ta.get(..2), tb.get(..2))
                            && let (Some((ka, va)), Some((kb, vb))) =
                                (native_record_fields(src, ta), native_record_fields(src, tb))
                        {
                            let c = cmp_atom_ids(atoms, (pa.0 >> 32) as u32, (pb.0 >> 32) as u32)
                                .then_with(|| cmp_atom_ids(atoms, pa.0 as u32, pb.0 as u32))
                                .then_with(|| {
                                    RawWord::native_rec_is_exported(ha.0)
                                        .cmp(&RawWord::native_rec_is_exported(hb.0))
                                })
                                .then_with(|| ka.len().cmp(&kb.len()));
                            if c == Ordering::Equal {
                                last_ord = Ordering::Equal;
                                for (&x, &y) in
                                    va.iter().zip(vb).rev().chain(ka.iter().zip(kb).rev())
                                {
                                    if x != y {
                                        stack.push(CmpState::ComparePair(x, y));
                                    }
                                }
                                None
                            } else {
                                Some(c)
                            }
                        } else {
                            Some(a.0.cmp(&b.0))
                        }
                    }
                    9 => {
                        if let (Some(pa), Some(pb)) = (
                            collect_map_pairs_iter(src, a),
                            collect_map_pairs_iter(src, b),
                        ) {
                            if pa.len() != pb.len() {
                                Some(pa.len().cmp(&pb.len()))
                            } else if pa.is_empty() {
                                Some(Ordering::Equal)
                            } else if pa.len() == 1 {
                                last_ord = Ordering::Equal;
                                let (ka, va) = pa
                                    .first()
                                    .copied()
                                    .unwrap_or((RawWord::nil(), RawWord::nil()));
                                let (kb, vb) = pb
                                    .first()
                                    .copied()
                                    .unwrap_or((RawWord::nil(), RawWord::nil()));
                                if va != vb {
                                    stack.push(CmpState::ComparePair(va, vb));
                                }
                                if ka != kb {
                                    stack.push(CmpState::ComparePair(ka, kb));
                                }
                                None
                            } else {
                                let alen = pa.len();
                                let scratch = Vec::with_capacity(alen.max(pb.len()));
                                if let (Some(&p0), Some(&p1)) = (pa.first(), pa.get(1)) {
                                    stack.push(CmpState::SortMapPair {
                                        pa,
                                        pb,
                                        phase: MapSortPhase::SortA,
                                        width: 1,
                                        left: 0,
                                        i: 0,
                                        j: 1,
                                        scratch,
                                    });
                                    stack.push(CmpState::ComparePair(p0.0, p1.0));
                                }
                                None
                            }
                        } else {
                            Some(Ordering::Equal)
                        }
                    }
                    10 => Some(Ordering::Equal),
                    12 => match (read_bitstring_data(src, a), read_bitstring_data(src, b)) {
                        (Some(ba), Some(bb)) => Some(cmp_bitstrings(&ba, &bb)),
                        _ => Some(a.0.cmp(&b.0)),
                    },
                    _ => Some(a.0.cmp(&b.0)),
                };
                if let Some(c) = ord_opt {
                    if c != Ordering::Equal {
                        // The first decisive field completes this comparison.
                        while let Some(CmpState::ComparePair(_, _)) = stack.last() {
                            stack.pop();
                        }
                        if stack.is_empty() {
                            return c;
                        }
                    }
                    last_ord = c;
                }
            }
        }
    }
    last_ord
}

// ============================================================================
// Iterative `term_to_binary` Encoder (`encode_etf_v131`, 0 Rust Recursion!)
// ============================================================================

/// Metadata resolved from `CodeModule::lambdas` when serializing a local `make_fun3` closure
/// as `TAG_NEW_FUN_EXT` (`112`).
#[derive(Clone, Copy, Debug)]
pub struct LocalFunWireMeta {
    pub mod_atom: u32,
    pub arity: u8,
    pub uniq: [u8; 16],
    pub index: u32,
    pub old_index: i32,
    pub old_uniq: i32,
}

/// How the encoder writes this VM's local funs as `TAG_NEW_FUN_EXT`.
pub trait LocalFunEncoder {
    /// The defining module's lambda metadata for a local closure's `flags` and
    /// `packed` word, or `None` when the module is not loaded.
    fn lambda(&self, flags: u8, packed: u64) -> Option<LocalFunWireMeta>;

    /// The creator pid every local fun carries, received funs included: this
    /// VM's `init` process since OTP 27 (`external.c`, `erts_init_process_id`).
    /// `None` before the VM has an `init` process.
    fn creator(&self) -> Option<RawWord>;
}

pub type ResolveLocalFunFn<'a> = &'a dyn LocalFunEncoder;

/// Resolves a decoded `NEW_FUN_EXT` to this VM's own representation of that fun.
pub trait LocalFunDecoder {
    /// The closure `(flags, packed)` of the local fun whose code is `module`'s generation
    /// with MD5 `uniq` and a lambda at `index` taking `arity` arguments over `num_free`
    /// free variables, or `None` when no such generation is known, as ERTS finds the fun
    /// entry the term names.
    fn local_fun(
        &self,
        module: u32,
        index: u32,
        arity: u8,
        uniq: &[u8; 16],
        old_uniq: u32,
        num_free: usize,
    ) -> Option<(u8, u64)>;
}

/// A VM-wide [`LocalFunEncoder`] that distribution encoders keep per connection.
pub type SharedLocalFunResolver = std::sync::Arc<dyn LocalFunEncoder + Send + Sync>;

/// Encodes a term from `TurnRead<'_, '_>` or `&HeapMut<'_>` into ETF v131 bytes
/// using an explicit work stack. A heap source can include spilled terms.
///
/// The supported round-trip domain is the decoder's: the encode side admits
/// integer magnitudes up to the `LARGE_BIG_EXT` field width while decoding
/// caps one magnitude at [`MAX_BIGINT_BYTES`], so a term past a decoder cap
/// does not round-trip. Plain encoding resolves atoms and nodes read-only;
/// distribution encoding (a cache attached through
/// [`FragmentFramer::encode_dist_frames`]) interns node names into the atom
/// table and claims cache slots, so it can mutate the supplied identity
/// tables.
pub fn encode_etf_v131(
    src: &impl RawWordSource,
    root: RawWord,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    opts: EtfEncodeOpts,
) -> Result<Vec<u8>, EtfEncodeErr> {
    encode_etf_v131_with_funs(src, root, atoms, nodes, local_id, opts, None)
}

pub fn encode_etf_v131_with_funs(
    src: &impl RawWordSource,
    root: RawWord,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    opts: EtfEncodeOpts,
    resolve_fun: Option<ResolveLocalFunFn<'_>>,
) -> Result<Vec<u8>, EtfEncodeErr> {
    let mut out = Vec::with_capacity(64);
    out.push(ETF_VERSION_MAGIC);
    let ctx = EtfContext {
        atoms,
        nodes,
        local_id,
        cold_table: None,
    };
    encode_term_body_with_cache(src, root, ctx, opts, None, resolve_fun, &mut out)?;
    Ok(out)
}

/// Appends one ETF term. On error the output keeps its original contents.
pub fn encode_etf_v131_into(
    src: &impl RawWordSource,
    root: RawWord,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    opts: EtfEncodeOpts,
    out: &mut Vec<u8>,
) -> Result<(), EtfEncodeErr> {
    let original_len = out.len();
    out.push(ETF_VERSION_MAGIC);
    let ctx = EtfContext {
        atoms,
        nodes,
        local_id,
        cold_table: None,
    };
    let result = encode_term_body_with_cache(src, root, ctx, opts, None, None, out);
    if result.is_err() {
        out.truncate(original_len);
    }
    result
}

enum EncodeWork {
    Term(RawWord),
    ListSpine(RawWord),
    TupleElems {
        tuple_word: RawWord,
        next: usize,
        arity: usize,
    },
    MapPairs {
        pairs: Vec<(RawWord, RawWord)>,
        next: usize,
    },
    PatchNewFunSize {
        size_offset: usize,
    },
}

struct DistCacheEncoder<'a> {
    out_cache: &'a OutAtomCache,
    scratch: &'a mut AttabScratch,
    cache_hdr_target: usize,
}

fn encode_term_body_with_cache(
    src: &impl RawWordSource,
    root: RawWord,
    ctx: EtfContext<'_>,
    opts: EtfEncodeOpts,
    mut dist_cache: Option<DistCacheEncoder<'_>>,
    resolve_fun: Option<ResolveLocalFunFn<'_>>,
    out: &mut Vec<u8>,
) -> Result<(), EtfEncodeErr> {
    let EtfContext {
        atoms,
        nodes,
        local_id,
        cold_table: _,
    } = ctx;
    let mut stack = vec![EncodeWork::Term(root)];

    while let Some(work) = stack.pop() {
        match work {
            EncodeWork::ListSpine(cur) => {
                if is_cons_like(cur) {
                    let pair = src
                        .read_tail(cur, TAG_CONS)
                        .and_then(|s| s.get(..2))
                        .ok_or(EtfEncodeErr::BadTerm)?;
                    stack.push(EncodeWork::ListSpine(pair[1]));
                    stack.push(EncodeWork::Term(pair[0]));
                } else if cur.0 == NIL_RAW {
                    out.push(TAG_NIL_EXT);
                } else {
                    stack.push(EncodeWork::Term(cur));
                }
            }
            EncodeWork::TupleElems {
                tuple_word,
                next,
                arity,
            } => {
                let tail = src
                    .read_tail(tuple_word, TAG_TUPLE)
                    .ok_or(EtfEncodeErr::BadTerm)?;
                let elems = tail.get(1..1 + arity).ok_or(EtfEncodeErr::BadTerm)?;
                let elem = *elems.get(next).ok_or(EtfEncodeErr::BadTerm)?;
                if next + 1 < arity {
                    stack.push(EncodeWork::TupleElems {
                        tuple_word,
                        next: next + 1,
                        arity,
                    });
                }
                stack.push(EncodeWork::Term(elem));
            }
            EncodeWork::MapPairs { pairs, next } => {
                let &(k, v) = pairs.get(next).ok_or(EtfEncodeErr::BadTerm)?;
                if next + 1 < pairs.len() {
                    stack.push(EncodeWork::MapPairs {
                        pairs,
                        next: next + 1,
                    });
                }
                stack.push(EncodeWork::Term(v));
                stack.push(EncodeWork::Term(k));
            }
            EncodeWork::PatchNewFunSize { size_offset } => {
                let byte_len = out
                    .len()
                    .checked_sub(size_offset)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(EtfEncodeErr::SystemLimit)?;
                let dst = out
                    .get_mut(size_offset..size_offset + 4)
                    .ok_or(EtfEncodeErr::BadTerm)?;
                dst.copy_from_slice(&byte_len.to_be_bytes());
            }
            EncodeWork::Term(w) => {
                if let Some(v) = w.as_small() {
                    encode_small_i64(v, out);
                    continue;
                }
                if w.0 == NIL_RAW {
                    out.push(TAG_NIL_EXT);
                    continue;
                }
                if w.0 == EMPTY_TUPLE_RAW {
                    out.push(TAG_SMALL_TUPLE_EXT);
                    out.push(0);
                    continue;
                }
                if let Some(atom_id) = w.as_atom() {
                    encode_atom_id(atom_id, atoms, dist_cache.as_deref_mut(), out)?;
                    continue;
                }
                if let Some((local_pid_id, serial)) = w.local_pid_numbers() {
                    out.push(TAG_NEW_PID_EXT);
                    let creation = encode_local_node(
                        local_id,
                        opts.local,
                        atoms,
                        dist_cache.as_deref_mut(),
                        out,
                    )?;
                    out.extend_from_slice(&local_pid_id.to_be_bytes());
                    out.extend_from_slice(&serial.to_be_bytes());
                    out.extend_from_slice(&creation.to_be_bytes());
                    continue;
                }
                if let Some(number) = w.as_port_number() {
                    out.push(TAG_V4_PORT_EXT);
                    let creation = encode_local_node(
                        local_id,
                        opts.local,
                        atoms,
                        dist_cache.as_deref_mut(),
                        out,
                    )?;
                    out.extend_from_slice(&number.to_be_bytes());
                    out.extend_from_slice(&creation.to_be_bytes());
                    continue;
                }
                if is_cons_like(w) {
                    let (len, string) = measure_list(src, w)?;
                    if let Some(str_bytes) = string {
                        out.push(TAG_STRING_EXT);
                        out.extend_from_slice(&(str_bytes.len() as u16).to_be_bytes());
                        out.extend_from_slice(&str_bytes);
                        continue;
                    }
                    out.push(TAG_LIST_EXT);
                    out.extend_from_slice(&len.to_be_bytes());
                    stack.push(EncodeWork::ListSpine(w));
                    continue;
                }
                if is_tuple_like(w) {
                    let tail = src.read_tail(w, TAG_TUPLE).ok_or(EtfEncodeErr::BadTerm)?;
                    let hdr = tail.first().ok_or(EtfEncodeErr::BadTerm)?.0;
                    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                        return Err(EtfEncodeErr::BadTerm);
                    }
                    let arity = RawWord::header_payload(hdr);
                    if arity == 0 {
                        out.push(TAG_SMALL_TUPLE_EXT);
                        out.push(0);
                    } else {
                        if let Ok(a8) = u8::try_from(arity) {
                            out.push(TAG_SMALL_TUPLE_EXT);
                            out.push(a8);
                        } else if let Ok(a32) = u32::try_from(arity) {
                            out.push(TAG_LARGE_TUPLE_EXT);
                            out.extend_from_slice(&a32.to_be_bytes());
                        } else {
                            return Err(EtfEncodeErr::SystemLimit);
                        }
                        if tail.get(1..1 + arity).is_none() {
                            return Err(EtfEncodeErr::BadTerm);
                        }
                        stack.push(EncodeWork::TupleElems {
                            tuple_word: w,
                            next: 0,
                            arity,
                        });
                    }
                    continue;
                }
                if is_boxed_like(w) {
                    let tail = src.read_tail(w, TAG_BOXED).ok_or(EtfEncodeErr::BadTerm)?;
                    let hdr = tail.first().ok_or(EtfEncodeErr::BadTerm)?.0;
                    match hdr & HDR_SUBTAG_MASK {
                        HDR_FLOAT => {
                            let bits = tail.get(1).ok_or(EtfEncodeErr::BadTerm)?.0;
                            let f = f64::from_bits(bits);
                            if !f.is_finite() {
                                return Err(EtfEncodeErr::BadTerm);
                            }
                            out.push(TAG_NEW_FLOAT_EXT);
                            out.extend_from_slice(&bits.to_be_bytes());
                        }
                        HDR_BIG_INT => {
                            let limb_count = RawWord::header_payload(hdr);
                            let is_neg = ((hdr >> 7) & 1) != 0;
                            let limbs = tail.get(1..1 + limb_count).ok_or(EtfEncodeErr::BadTerm)?;
                            encode_bigint_limbs(is_neg, limbs, out)?;
                        }
                        HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                            let bin = read_bitstring_data(src, w).ok_or(EtfEncodeErr::BadTerm)?;
                            let slice = bin.bytes.as_ref();
                            if bin.bit_len.is_multiple_of(8) {
                                let byte_len = bin.bit_len / 8;
                                let len32 = u32::try_from(byte_len)
                                    .map_err(|_| EtfEncodeErr::SystemLimit)?;
                                out.push(TAG_BINARY_EXT);
                                out.extend_from_slice(&len32.to_be_bytes());
                                if let Some(exact) = slice.get(..byte_len) {
                                    out.extend_from_slice(exact);
                                }
                            } else {
                                let byte_len = bin.bit_len.div_ceil(8);
                                let tail_bits = (bin.bit_len % 8) as u8;
                                let len32 = u32::try_from(byte_len)
                                    .map_err(|_| EtfEncodeErr::SystemLimit)?;
                                out.push(TAG_BIT_BINARY_EXT);
                                out.extend_from_slice(&len32.to_be_bytes());
                                out.push(tail_bits);
                                if byte_len > 1
                                    && let Some(prefix) = slice.get(..byte_len - 1)
                                {
                                    out.extend_from_slice(prefix);
                                }
                                let last = slice.get(byte_len - 1).copied().unwrap_or(0);
                                let masked = last & (0xFFu8 << (8 - tail_bits));
                                out.push(masked);
                            }
                        }
                        HDR_FLATMAP | HDR_HAMT_NODE => {
                            let mut pairs =
                                collect_map_pairs_iter(src, w).ok_or(EtfEncodeErr::BadTerm)?;
                            let len32 = u32::try_from(pairs.len())
                                .map_err(|_| EtfEncodeErr::SystemLimit)?;
                            if opts.deterministic && pairs.len() > 1 {
                                sort_pairs_iter(src, Some(atoms), Some(ctx), None, &mut pairs);
                            }
                            out.push(TAG_MAP_EXT);
                            out.extend_from_slice(&len32.to_be_bytes());
                            if !pairs.is_empty() {
                                stack.push(EncodeWork::MapPairs { pairs, next: 0 });
                            }
                        }
                        HDR_LOCAL_REF | HDR_COLD_HANDLE => {
                            let word1 = tail.get(1).ok_or(EtfEncodeErr::BadTerm)?.0;
                            let numbers = local_ref_wire_numbers(hdr, word1);
                            out.push(TAG_NEWER_REFERENCE_EXT);
                            out.extend_from_slice(&3u16.to_be_bytes());
                            let creation = encode_local_node(
                                local_id,
                                opts.local,
                                atoms,
                                dist_cache.as_deref_mut(),
                                out,
                            )?;
                            out.extend_from_slice(&creation.to_be_bytes());
                            for number in numbers {
                                out.extend_from_slice(&number.to_be_bytes());
                            }
                        }
                        HDR_EXTERNAL_ID => {
                            let kind = HeaderWord(hdr).flags() & 0b11;
                            let word1 = tail.get(1).ok_or(EtfEncodeErr::BadTerm)?.0;
                            let payload = RawWord::header_payload(hdr) as u64;
                            match kind {
                                EXT_KIND_PID => {
                                    let slot = NodeSlot(payload as u32);
                                    let (node_name, creation) = nodes
                                        .resolve(slot)
                                        .ok_or(EtfEncodeErr::UnknownNode(slot.0))?;
                                    let id = word1 as u32;
                                    let serial = (word1 >> 32) as u32;
                                    out.push(TAG_NEW_PID_EXT);
                                    encode_node_name(
                                        &node_name,
                                        atoms,
                                        dist_cache.as_deref_mut(),
                                        out,
                                    )?;
                                    out.extend_from_slice(&id.to_be_bytes());
                                    out.extend_from_slice(&serial.to_be_bytes());
                                    out.extend_from_slice(&creation.to_be_bytes());
                                }
                                EXT_KIND_PORT => {
                                    let slot = NodeSlot(payload as u32);
                                    let (node_name, creation) = nodes
                                        .resolve(slot)
                                        .ok_or(EtfEncodeErr::UnknownNode(slot.0))?;
                                    out.push(TAG_V4_PORT_EXT);
                                    encode_node_name(
                                        &node_name,
                                        atoms,
                                        dist_cache.as_deref_mut(),
                                        out,
                                    )?;
                                    out.extend_from_slice(&word1.to_be_bytes());
                                    out.extend_from_slice(&creation.to_be_bytes());
                                }
                                EXT_KIND_REF => {
                                    let (slot, ids, len) =
                                        dreamvm_core_word::erly_bridge::external_ref_parts(tail)
                                            .ok_or(EtfEncodeErr::BadTerm)?;
                                    let (node_name, creation) = nodes
                                        .resolve(slot)
                                        .ok_or(EtfEncodeErr::UnknownNode(slot.0))?;
                                    out.push(TAG_NEWER_REFERENCE_EXT);
                                    out.extend_from_slice(&(len as u16).to_be_bytes());
                                    encode_node_name(
                                        &node_name,
                                        atoms,
                                        dist_cache.as_deref_mut(),
                                        out,
                                    )?;
                                    out.extend_from_slice(&creation.to_be_bytes());
                                    for id in ids.iter().take(len) {
                                        out.extend_from_slice(&id.to_be_bytes());
                                    }
                                }
                                _ => return Err(EtfEncodeErr::BadTerm),
                            }
                        }
                        HDR_CLOSURE => {
                            let flags = ((hdr >> 7) & 0xFF) as u8;
                            let payload = RawWord::header_payload(hdr);
                            let packed = tail.get(1).ok_or(EtfEncodeErr::BadTerm)?.0;
                            if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                                let arity_w = tail.get(2).ok_or(EtfEncodeErr::BadTerm)?;
                                let arity_i64 = arity_w.as_small().ok_or(EtfEncodeErr::BadTerm)?;
                                let m_atom = (packed >> 32) as u32;
                                let f_atom = packed as u32;
                                out.push(TAG_EXPORT_EXT);
                                encode_atom_id(m_atom, atoms, dist_cache.as_deref_mut(), out)?;
                                encode_atom_id(f_atom, atoms, dist_cache.as_deref_mut(), out)?;
                                // The arity is an ordinary integer term.
                                match u8::try_from(arity_i64) {
                                    Ok(arity) => {
                                        out.push(TAG_SMALL_INTEGER_EXT);
                                        out.push(arity);
                                    }
                                    Err(_) => {
                                        let arity = i32::try_from(arity_i64)
                                            .map_err(|_| EtfEncodeErr::BadTerm)?;
                                        out.push(TAG_INTEGER_EXT);
                                        out.extend_from_slice(&arity.to_be_bytes());
                                    }
                                }
                            } else if (flags & CLOSURE_FLAG_NATIVE_FUN) != 0 {
                                if payload != 1 {
                                    return Err(EtfEncodeErr::BadTerm);
                                }
                                let m_atom = (packed >> 32) as u32;
                                let arity = (packed & 0xFF) as u8;
                                let fv = *tail.get(2).ok_or(EtfEncodeErr::BadTerm)?;
                                let creator_w = resolve_fun
                                    .and_then(LocalFunEncoder::creator)
                                    .unwrap_or_else(|| RawWord::local_pid(0, 1, 0));
                                out.push(TAG_NEW_FUN_EXT);
                                let size_offset = out.len();
                                out.extend_from_slice(&[0u8; 4]);
                                out.push(arity);
                                out.extend_from_slice(&NATIVE_FUN_WIRE_MAGIC);
                                out.extend_from_slice(&0u32.to_be_bytes());
                                out.extend_from_slice(&1u32.to_be_bytes());
                                encode_atom_id(m_atom, atoms, dist_cache.as_deref_mut(), out)?;
                                encode_small_i64(i64::from(arity), out);
                                encode_small_i64(0, out);
                                stack.push(EncodeWork::PatchNewFunSize { size_offset });
                                stack.push(EncodeWork::Term(fv));
                                stack.push(EncodeWork::Term(creator_w));
                            } else if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 {
                                if payload < 4 {
                                    return Err(EtfEncodeErr::BadTerm);
                                }
                                let env_len = payload - 4;
                                let index = (packed >> 32) as u32;
                                let m_atom = packed as u32;
                                let meta0 = tail
                                    .get(2)
                                    .and_then(|w| w.as_small())
                                    .ok_or(EtfEncodeErr::BadTerm)?;
                                let arity = ((meta0 >> 32) & 0xFF) as u8;
                                let old_index = (meta0 as u32) as i32;
                                let old_uniq = tail
                                    .get(3)
                                    .and_then(|w| w.as_small())
                                    .ok_or(EtfEncodeErr::BadTerm)?
                                    as i32;
                                let uniq_w = *tail.get(4).ok_or(EtfEncodeErr::BadTerm)?;
                                let uniq_bd = read_bitstring_data(src, uniq_w)
                                    .ok_or(EtfEncodeErr::BadTerm)?;
                                if uniq_bd.bit_len != 128 {
                                    return Err(EtfEncodeErr::BadTerm);
                                }
                                let uniq: [u8; 16] = uniq_bd
                                    .bytes
                                    .as_ref()
                                    .try_into()
                                    .map_err(|_| EtfEncodeErr::BadTerm)?;
                                let creator_w = resolve_fun
                                    .and_then(LocalFunEncoder::creator)
                                    .unwrap_or(*tail.get(5).ok_or(EtfEncodeErr::BadTerm)?);
                                let free_vars =
                                    tail.get(6..6 + env_len).ok_or(EtfEncodeErr::BadTerm)?;
                                out.push(TAG_NEW_FUN_EXT);
                                let size_offset = out.len();
                                out.extend_from_slice(&[0u8; 4]);
                                out.push(arity);
                                out.extend_from_slice(&uniq);
                                out.extend_from_slice(&index.to_be_bytes());
                                out.extend_from_slice(&(env_len as u32).to_be_bytes());
                                encode_atom_id(m_atom, atoms, dist_cache.as_deref_mut(), out)?;
                                encode_small_i64(i64::from(old_index), out);
                                encode_small_i64(i64::from(old_uniq), out);
                                stack.push(EncodeWork::PatchNewFunSize { size_offset });
                                for &fv in free_vars.iter().rev() {
                                    stack.push(EncodeWork::Term(fv));
                                }
                                stack.push(EncodeWork::Term(creator_w));
                            } else {
                                let (meta, creator) = resolve_fun
                                    .and_then(|r| Some((r.lambda(flags, packed)?, r.creator()?)))
                                    .ok_or(EtfEncodeErr::UnsupportedTerm)?;
                                let free_vars =
                                    tail.get(2..2 + payload).ok_or(EtfEncodeErr::BadTerm)?;
                                out.push(TAG_NEW_FUN_EXT);
                                let size_offset = out.len();
                                out.extend_from_slice(&[0u8; 4]);
                                out.push(meta.arity);
                                out.extend_from_slice(&meta.uniq);
                                out.extend_from_slice(&meta.index.to_be_bytes());
                                out.extend_from_slice(&(free_vars.len() as u32).to_be_bytes());
                                encode_atom_id(
                                    meta.mod_atom,
                                    atoms,
                                    dist_cache.as_deref_mut(),
                                    out,
                                )?;
                                encode_small_i64(i64::from(meta.old_index), out);
                                encode_small_i64(i64::from(meta.old_uniq), out);
                                stack.push(EncodeWork::PatchNewFunSize { size_offset });
                                for &fv in free_vars.iter().rev() {
                                    stack.push(EncodeWork::Term(fv));
                                }
                                stack.push(EncodeWork::Term(creator));
                            }
                        }
                        HDR_NATIVE_REC => {
                            let len = RawWord::header_payload(hdr);
                            let field_count_u32 =
                                u32::try_from(len).map_err(|_| EtfEncodeErr::SystemLimit)?;
                            let is_exp = RawWord::native_rec_is_exported(hdr);
                            let packed = tail.get(1).ok_or(EtfEncodeErr::BadTerm)?.0;
                            let m_atom = (packed >> 32) as u32;
                            let n_atom = packed as u32;
                            let (keys, vals) =
                                native_record_fields(src, tail).ok_or(EtfEncodeErr::BadTerm)?;
                            out.push(TAG_RECORD_EXT);
                            out.extend_from_slice(&field_count_u32.to_be_bytes());
                            out.push(u8::from(is_exp));
                            encode_atom_id(m_atom, atoms, dist_cache.as_deref_mut(), out)?;
                            encode_atom_id(n_atom, atoms, dist_cache.as_deref_mut(), out)?;
                            for key in keys {
                                let fa = key.as_atom().ok_or(EtfEncodeErr::BadTerm)?;
                                encode_atom_id(fa, atoms, dist_cache.as_deref_mut(), out)?;
                            }
                            for &v in vals.iter().rev() {
                                stack.push(EncodeWork::Term(v));
                            }
                        }
                        _ => return Err(EtfEncodeErr::UnsupportedTerm),
                    }
                    continue;
                }
                return Err(EtfEncodeErr::BadTerm);
            }
        }
    }
    Ok(())
}

impl<'a> DistCacheEncoder<'a> {
    fn as_deref_mut(&mut self) -> DistCacheEncoder<'_> {
        DistCacheEncoder {
            out_cache: self.out_cache,
            scratch: self.scratch,
            cache_hdr_target: self.cache_hdr_target,
        }
    }
}

trait OptDistCacheExt {
    fn as_deref_mut(&mut self) -> Option<DistCacheEncoder<'_>>;
}

impl OptDistCacheExt for Option<DistCacheEncoder<'_>> {
    fn as_deref_mut(&mut self) -> Option<DistCacheEncoder<'_>> {
        self.as_mut().map(|d| d.as_deref_mut())
    }
}

#[inline]
fn encode_small_i64(v: i64, out: &mut Vec<u8>) {
    if (0..=255).contains(&v) {
        out.push(TAG_SMALL_INTEGER_EXT);
        out.push(v as u8);
    } else if let Ok(v32) = i32::try_from(v) {
        out.push(TAG_INTEGER_EXT);
        out.extend_from_slice(&v32.to_be_bytes());
    } else {
        let mag = v.unsigned_abs();
        let le = mag.to_le_bytes();
        let n_bytes = (8 - (mag.leading_zeros() / 8)) as usize;
        out.push(TAG_SMALL_BIG_EXT);
        out.push(n_bytes as u8);
        out.push(u8::from(v < 0));
        if let Some(slice) = le.get(..n_bytes) {
            out.extend_from_slice(slice);
        }
    }
}

fn encode_bigint_limbs(
    is_neg: bool,
    limbs: &[RawWord],
    out: &mut Vec<u8>,
) -> Result<(), EtfEncodeErr> {
    let active = active_limb_slice(limbs);
    if active.is_empty() {
        out.push(TAG_SMALL_INTEGER_EXT);
        out.push(0);
        return Ok(());
    }
    if active.len() == 1
        && let Some(only) = active.first()
    {
        let mag = only.0;
        if !is_neg && mag <= i32::MAX as u64 {
            encode_small_i64(mag as i64, out);
            return Ok(());
        }
        if is_neg && mag <= (i32::MIN as i64).unsigned_abs() {
            let signed = if mag == (i32::MIN as i64).unsigned_abs() {
                i64::from(i32::MIN)
            } else {
                -(mag as i64)
            };
            encode_small_i64(signed, out);
            return Ok(());
        }
    }
    let Some((&top, body)) = active.split_last() else {
        out.push(TAG_SMALL_INTEGER_EXT);
        out.push(0);
        return Ok(());
    };
    let top_bytes = (8 - (top.0.leading_zeros() / 8)) as usize;
    let total_bytes = body
        .len()
        .checked_mul(8)
        .and_then(|b| b.checked_add(top_bytes))
        .ok_or(EtfEncodeErr::SystemLimit)?;
    if let Ok(n8) = u8::try_from(total_bytes) {
        out.push(TAG_SMALL_BIG_EXT);
        out.push(n8);
    } else if let Ok(n32) = u32::try_from(total_bytes) {
        out.push(TAG_LARGE_BIG_EXT);
        out.extend_from_slice(&n32.to_be_bytes());
    } else {
        return Err(EtfEncodeErr::SystemLimit);
    }
    out.push(u8::from(is_neg));
    for limb in body {
        out.extend_from_slice(&limb.0.to_le_bytes());
    }
    let top_le = top.0.to_le_bytes();
    if let Some(slice) = top_le.get(..top_bytes) {
        out.extend_from_slice(slice);
    }
    Ok(())
}

/// A binary payload an iovec encoding references instead of copying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IovecMark {
    /// Offset of the payload's first byte in the encoded buffer.
    pub start: usize,
    /// Payload length in bytes.
    pub len: usize,
    /// The binary term the payload is.
    pub source: RawWord,
}

/// Writes this VM's node for a local pid, port or reference and returns the
/// creation to follow it. A `local` encoding names the node `NIL` with creation
/// 0 (`external.c` `INTERNAL_LOCAL_SYSNAME`).
fn encode_local_node(
    local_id: &VmIdentity,
    local: bool,
    atoms: &AtomTable,
    dist_cache: Option<DistCacheEncoder<'_>>,
    out: &mut Vec<u8>,
) -> Result<u32, EtfEncodeErr> {
    if local {
        out.push(TAG_NIL_EXT);
        Ok(0)
    } else {
        encode_atom_id(local_id.node_atom_id, atoms, dist_cache, out)?;
        Ok(local_id.creation)
    }
}

fn encode_atom_id(
    atom_id: u32,
    atoms: &AtomTable,
    dist_cache: Option<DistCacheEncoder<'_>>,
    out: &mut Vec<u8>,
) -> Result<(), EtfEncodeErr> {
    let text = atoms
        .resolve(atom_id)
        .ok_or(EtfEncodeErr::UnknownAtom(atom_id))?;
    let bytes = text.as_bytes();
    if let Some(dc) = dist_cache
        && let Some(tix) =
            dc.scratch
                .probe_or_claim(atom_id, bytes.len(), dc.out_cache, dc.cache_hdr_target)
    {
        out.push(TAG_ATOM_CACHE_REF);
        out.push(tix);
        return Ok(());
    }
    encode_atom_utf8_inline(bytes, out)
}

fn encode_node_name(
    node_name: &str,
    atoms: &AtomTable,
    dist_cache: Option<DistCacheEncoder<'_>>,
    out: &mut Vec<u8>,
) -> Result<(), EtfEncodeErr> {
    if let Some(dc) = dist_cache {
        let atom_id = atoms.intern(node_name);
        return encode_atom_id(atom_id, atoms, Some(dc), out);
    }
    encode_atom_utf8_inline(node_name.as_bytes(), out)
}

#[inline]
fn encode_atom_utf8_inline(bytes: &[u8], out: &mut Vec<u8>) -> Result<(), EtfEncodeErr> {
    if let Ok(len8) = u8::try_from(bytes.len()) {
        out.push(TAG_SMALL_ATOM_UTF8_EXT);
        out.push(len8);
    } else if let Ok(len16) = u16::try_from(bytes.len()) {
        out.push(TAG_ATOM_UTF8_EXT);
        out.extend_from_slice(&len16.to_be_bytes());
    } else {
        return Err(EtfEncodeErr::SystemLimit);
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn measure_list(
    src: &impl RawWordSource,
    head_cons: RawWord,
) -> Result<(u32, Option<Vec<u8>>), EtfEncodeErr> {
    let mut cur = head_cons;
    let mut count = 0u32;
    let mut string = Some(Vec::new());
    while is_cons_like(cur) {
        let pair = src
            .read_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
            .ok_or(EtfEncodeErr::BadTerm)?;
        count = count.checked_add(1).ok_or(EtfEncodeErr::SystemLimit)?;
        if let Some(bytes) = &mut string {
            if count <= u32::from(u16::MAX)
                && let Some(byte) = pair[0].as_small().and_then(|n| u8::try_from(n).ok())
            {
                bytes.push(byte);
            } else {
                string = None;
            }
        }
        cur = pair[1];
    }
    Ok((count, string.filter(|_| cur == RawWord::nil())))
}

// ============================================================================
// Zero-AST Iterative `binary_to_term` Decoder (`HeapMut` & `DetachedEtfSlab`)
// ============================================================================

struct HeapRollbackCheckpoint {
    young_top: usize,
    needs_gc: bool,
    overflow_len: Option<usize>,
}

impl HeapRollbackCheckpoint {
    #[inline]
    fn capture(heap: &HeapMut<'_>) -> Self {
        Self {
            young_top: heap.young_top,
            needs_gc: heap.needs_gc,
            overflow_len: heap.overflow.as_ref().map(|ov| ov.words.len()),
        }
    }

    #[inline]
    fn restore(self, heap: &mut HeapMut<'_>) {
        heap.young_top = self.young_top;
        heap.needs_gc = self.needs_gc;
        match self.overflow_len {
            Some(len) => {
                if let Some(ov) = heap.overflow.as_mut() {
                    ov.words.truncate(len);
                }
            }
            None => heap.overflow = None,
        }
    }
}

/// Decodes ETF v131 bytes directly into `HeapMut<'_>` using an explicit work stack.
///
/// `cold_table` is this VM's resource table: an encoded cold handle decodes to the handle while
/// the table keeps it alive, and to a plain reference otherwise (see `local_ref_words`).
/// On failure, heap words, binary backing, and handle custody are unchanged.
/// The VM atom, node, and export tables may retain entries resolved during decoding.
pub fn decode_etf_v131_to_heap(
    bytes: &[u8],
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    cold_table: Option<&SharedColdResourceTable>,
    opts: EtfDecodeOpts,
) -> Result<EtfDecoded, EtfDecodeErr> {
    decode_etf_v131_to_heap_checked(
        bytes, heap, atoms, nodes, local_id, cold_table, opts, None, None,
    )
}

/// [`decode_etf_v131_to_heap`] that resolves each `EXPORT_EXT` through `exports` and
/// decodes each fun `local_funs` resolves as that local fun.
///
/// `exports` and `opts.safe` are separate controls: `safe` restricts atom
/// resolution to existing atoms, while the `EXPORT_EXT` policy is whatever
/// `exports` supplies — `None` accepts every export.
#[allow(clippy::too_many_arguments)]
pub fn decode_etf_v131_to_heap_checked(
    bytes: &[u8],
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    cold_table: Option<&SharedColdResourceTable>,
    opts: EtfDecodeOpts,
    exports: Option<ExportEntries<'_>>,
    local_funs: Option<&dyn LocalFunDecoder>,
) -> Result<EtfDecoded, EtfDecodeErr> {
    let Some((&ver, rest)) = bytes.split_first() else {
        return Err(EtfDecodeErr::Truncated);
    };
    if ver != ETF_VERSION_MAGIC {
        return Err(EtfDecodeErr::InvalidVersion(ver));
    }
    let ckpt = HeapRollbackCheckpoint::capture(heap);
    let mut cursor = EtfDecodeCursor::default();
    let res = {
        let mut arena = HeapMutArena::new(heap, cold_table, exports, local_funs);
        let ctx = EtfContext {
            atoms,
            nodes,
            local_id,
            cold_table,
        };
        let result = decode_body_slice(rest, &mut cursor, &mut arena, ctx, &[], opts, u64::MAX);
        if matches!(result, Ok(DecodeSlice::Done { .. })) {
            arena.commit();
        }
        result
    };
    match res {
        Ok(DecodeSlice::Done { root, used }) => Ok(EtfDecoded {
            root,
            bytes_consumed: 1 + used,
            units: cursor.units,
        }),
        Ok(DecodeSlice::Paused) => unreachable!("an unbounded decode runs to its end"),
        Err(e) => {
            ckpt.restore(heap);
            Err(e)
        }
    }
}

/// Decodes ETF v131 bytes into a new detached slab. `cold_table` resolves
/// encoded cold handles as in [`decode_etf_v131_to_heap`]. The slab keeps their custody.
pub fn decode_etf_v131_to_detached(
    bytes: &[u8],
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    cold_table: Option<&SharedColdResourceTable>,
    opts: EtfDecodeOpts,
) -> Result<(DetachedEtfSlab, usize), EtfDecodeErr> {
    let mut slab = DetachedEtfSlab::new();
    let decoded = decode_etf_v131_to_detached_into(
        bytes, &mut slab, atoms, nodes, local_id, cold_table, opts,
    )?;
    slab.root = decoded.root;
    Ok((slab, decoded.bytes_consumed))
}

/// Decodes ETF v131 bytes into an existing `DetachedEtfSlab`.
/// On failure the slab keeps its previous root, words, binary backing, and custody.
pub fn decode_etf_v131_to_detached_into(
    bytes: &[u8],
    slab: &mut DetachedEtfSlab,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    cold_table: Option<&SharedColdResourceTable>,
    opts: EtfDecodeOpts,
) -> Result<EtfDecoded, EtfDecodeErr> {
    decode_etf_v131_to_detached_checked(bytes, slab, atoms, nodes, local_id, cold_table, opts, None)
}

/// [`decode_etf_v131_to_detached_into`] with [`decode_etf_v131_to_heap_checked`]'s
/// safe-mode export check.
#[allow(clippy::too_many_arguments)]
pub fn decode_etf_v131_to_detached_checked(
    bytes: &[u8],
    slab: &mut DetachedEtfSlab,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    cold_table: Option<&SharedColdResourceTable>,
    opts: EtfDecodeOpts,
    exports: Option<ExportEntries<'_>>,
) -> Result<EtfDecoded, EtfDecodeErr> {
    let Some((&ver, rest)) = bytes.split_first() else {
        return Err(EtfDecodeErr::Truncated);
    };
    if ver != ETF_VERSION_MAGIC {
        return Err(EtfDecodeErr::InvalidVersion(ver));
    }
    let saved_words_len = slab.words.len();
    let saved_cold_len = slab.cold_refs.len();
    let saved_root = slab.root;
    let mut cursor = EtfDecodeCursor::default();
    let res = {
        let mut arena = DetachedSlabArena {
            slab,
            pending_bins: Some(OffHeapBinTable::new()),
            local_funs: None,
            cold_table,
            exports,
        };
        let ctx = EtfContext {
            atoms,
            nodes,
            local_id,
            cold_table,
        };
        let result = decode_body_slice(rest, &mut cursor, &mut arena, ctx, &[], opts, u64::MAX);
        if matches!(result, Ok(DecodeSlice::Done { .. }))
            && let Some(mut bins) = arena.pending_bins.take()
        {
            if arena.slab.bins.slots.is_empty() {
                arena.slab.bins = bins;
            } else {
                arena.slab.bins.slots.append(&mut bins.slots);
            }
        }
        result
    };
    match res {
        Ok(DecodeSlice::Done { root, used }) => {
            slab.root = root;
            Ok(EtfDecoded {
                root,
                bytes_consumed: 1 + used,
                units: cursor.units,
            })
        }
        Ok(DecodeSlice::Paused) => unreachable!("an unbounded decode runs to its end"),
        Err(e) => {
            slab.words.truncate(saved_words_len);
            slab.cold_refs.truncate(saved_cold_len);
            slab.root = saved_root;
            Err(e)
        }
    }
}

/// Decodes a distribution message body (without `131`, resolving `ATOM_CACHE_REF` via `attab`)
/// directly into `HeapMut<'_>`. Consumes the control term and, when requested,
/// one payload term from the start of the body. Additional bytes are ignored.
///
/// Every `attab` entry must be an atom id of `ctx.atoms`, as
/// [`decode_dist_atom_cache_section`] builds it; a cache reference is trusted
/// against that attachment without re-resolving a name.
///
/// A distribution decode makes a stub for each `EXPORT_EXT` through `exports`, as OTP's
/// `dec_term` does for a decode that is not `safe`.
pub fn decode_dist_body_to_heap(
    body: &[u8],
    attab: &[u32],
    has_payload: bool,
    heap: &mut HeapMut<'_>,
    ctx: EtfContext<'_>,
    opts: EtfDecodeOpts,
    exports: Option<ExportEntries<'_>>,
) -> Result<(RawWord, Option<RawWord>), EtfDecodeErr> {
    let ckpt = HeapRollbackCheckpoint::capture(heap);
    let res = (|| {
        let mut arena = HeapMutArena::new(heap, ctx.cold_table, exports, None);
        let (ctrl, used) = decode_term_body_with_arena(
            body,
            &mut arena,
            ctx.atoms,
            ctx.nodes,
            ctx.local_id,
            attab,
            opts,
        )?;
        let payload = if has_payload {
            let rest = body.get(used..).ok_or(EtfDecodeErr::Truncated)?;
            let (payload, _) = decode_term_body_with_arena(
                rest,
                &mut arena,
                ctx.atoms,
                ctx.nodes,
                ctx.local_id,
                attab,
                opts,
            )?;
            Some(payload)
        } else {
            None
        };
        arena.commit();
        Ok((ctrl, payload))
    })();
    if res.is_err() {
        ckpt.restore(heap);
    }
    res
}

/// Decodes a distribution message body (without `131`, resolving `ATOM_CACHE_REF` via `attab`)
/// directly into a `SPACE_DETACHED` `DetachedEtfSlab`. Consumes the control term
/// and, when requested, one payload term from the start of the body.
/// Additional bytes are ignored.
///
/// Every `attab` entry must be an atom id of `ctx.atoms`, as
/// [`decode_dist_atom_cache_section`] builds it; a cache reference is trusted
/// against that attachment without re-resolving a name.
///
/// A distribution decode makes a stub for each `EXPORT_EXT` through `exports`, as OTP's
/// `dec_term` does for a decode that is not `safe`.
pub fn decode_dist_body_to_detached(
    body: &[u8],
    attab: &[u32],
    has_payload: bool,
    ctx: EtfContext<'_>,
    opts: EtfDecodeOpts,
    exports: Option<ExportEntries<'_>>,
) -> Result<(DetachedEtfSlab, RawWord, Option<RawWord>), EtfDecodeErr> {
    let mut slab = DetachedEtfSlab::new();
    let mut arena = DetachedSlabArena {
        slab: &mut slab,
        pending_bins: None,
        local_funs: None,
        cold_table: ctx.cold_table,
        exports,
    };
    let (ctrl, used) = decode_term_body_with_arena(
        body,
        &mut arena,
        ctx.atoms,
        ctx.nodes,
        ctx.local_id,
        attab,
        opts,
    )?;
    let payload = if has_payload {
        let rest = body.get(used..).ok_or(EtfDecodeErr::Truncated)?;
        let (p, _) = decode_term_body_with_arena(
            rest,
            &mut arena,
            ctx.atoms,
            ctx.nodes,
            ctx.local_id,
            attab,
            opts,
        )?;
        slab.root = p;
        Some(p)
    } else {
        slab.root = ctrl;
        None
    };
    Ok((slab, ctrl, payload))
}

/// The value of a `FLOAT_EXT` string, by `sys_chars_to_double`'s grammar
/// (`sys_float.c`): `[+-]digits[.,]digits` with an optional
/// `[eE][+-]digits` exponent and nothing else. Overflow is an error; underflow
/// is zero.
fn float_ext_value(text: &[u8]) -> Option<f64> {
    let digits = |at: usize| text[at..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut at = usize::from(matches!(text.first(), Some(b'+' | b'-')));
    let int = digits(at);
    if int == 0 {
        return None;
    }
    at += int;
    let radix = at;
    if !matches!(text.get(at), Some(b'.' | b',')) {
        return None;
    }
    at += 1;
    let frac = digits(at);
    if frac == 0 {
        return None;
    }
    at += frac;
    if matches!(text.get(at), Some(b'e' | b'E')) {
        at += 1;
        at += usize::from(matches!(text.get(at), Some(b'+' | b'-')));
        let exp = digits(at);
        if exp == 0 {
            return None;
        }
        at += exp;
    }
    if at != text.len() {
        return None;
    }
    // `f64::parse` only accepts `.` as the radix point; an already-ordinary
    // text parses in place instead of copying.
    let value: f64 = if text[radix] == b'.' {
        core::str::from_utf8(text).ok()?.parse().ok()?
    } else {
        let mut normalized = text.to_vec();
        normalized[radix] = b'.';
        core::str::from_utf8(&normalized).ok()?.parse().ok()?
    };
    value.is_finite().then_some(value)
}

/// The OTP reference numbers, lowest first, that a local reference or cold
/// handle with header `hdr` and body word `word1` travels and prints as.
///
/// A local reference's are [`dreamvm_core_word::local_ref_numbers`]. A cold
/// handle (a resource or magic reference) is the low 18 bits of its slot, then
/// the rest of its slot above its kind — whose spare bit 22 carries the
/// generation's bit 31 — then its generation's low 31 bits with bit 31 set as
/// the cold-handle marker, so a generation of `2^31` or above round-trips as
/// its handle too. Its first number stays below `MAX_REFERENCE`, as every
/// reference of this node's does, and varies from handle to handle as an OTP
/// magic reference's does, which `phash2/1` hashes.
pub fn local_ref_wire_numbers(hdr: u64, word1: u64) -> [u32; 3] {
    if hdr & HDR_SUBTAG_MASK == HDR_COLD_HANDLE {
        let slot = word1 as u32;
        let generation = RawWord::header_payload(hdr) as u32;
        [
            slot & (dreamvm_core_word::MAX_REFERENCE - 1),
            ((slot >> 18) << 8)
                | u32::from(HeaderWord(hdr).flags())
                | ((generation & 0x8000_0000) >> 9),
            0x8000_0000 | (generation & 0x7FFF_FFFF),
        ]
    } else {
        dreamvm_core_word::local_ref_numbers(RawWord::header_payload(hdr) as u64, word1)
    }
}

/// The boxed words of a local reference with OTP reference `numbers` read from
/// the wire, with the custody that keeps the handle alive when they name one.
/// `None` when the first number is not below `MAX_REFERENCE`, which OTP's
/// decoder rejects in a reference of its own node (`dec_term`, `external.c`).
///
/// Numbers in a cold handle's form ([`local_ref_wire_numbers`]) decode back to
/// that handle only while `cold_table` still holds that slot generation alive,
/// as OTP's decoder finds a magic reference's binary again by its number and
/// makes an ordinary reference when the lookup fails (`erts_magic_ref_lookup_bin`
/// in `dec_term`). A released or reused slot, or a decode without a table,
/// yields a plain local reference from the same three numbers, so it still
/// prints, compares, and re-encodes as before. The generation's bit 31 travels
/// in the second number's spare bit 22 ([`local_ref_wire_numbers`]); references
/// this VM creates leave bit 31 of the third number clear.
fn local_ref_words(
    numbers: [u32; 3],
    cold_table: Option<&SharedColdResourceTable>,
) -> Option<(RawWord, RawWord, Option<ColdRef>)> {
    let [n0, n1, n2] = numbers;
    let (payload, word1) = dreamvm_core_word::local_ref_from_numbers(numbers)?;
    let slot_idx = n0 | ((n1 >> 8) << 18);
    let generation = (n2 & 0x7FFF_FFFF) | ((n1 & 0x0040_0000) << 9);
    if n2 & 0x8000_0000 != 0
        && n1 >> 23 == 0
        && let Some(kind) = ColdKind::from_u8(n1 as u8)
        && let Some(table) = cold_table
        && let Some(cold) = table.custody(ColdHandleId {
            slot_idx,
            generation,
            kind,
        })
    {
        return Some((
            cold_handle_header(kind, generation),
            RawWord(u64::from(slot_idx)),
            Some(cold),
        ));
    }
    Some((
        RawWord(HeaderWord::new(HeaderSubtag::LocalRef, 0, payload).0),
        RawWord(word1),
        None,
    ))
}

/// The local reference with OTP reference `numbers`, as `list_to_ref/1` builds it:
/// the live resource or magic reference they name in `cold_table`, with its
/// custody and binary charge (`erts_magic_ref_lookup_bin` in `list_to_ref_1`),
/// or else an ordinary reference. `None` when the first number is not below
/// `MAX_REFERENCE`.
pub fn alloc_local_ref_from_numbers(
    heap: &mut HeapMut<'_>,
    numbers: [u32; 3],
    cold_table: Option<&SharedColdResourceTable>,
) -> Option<RawWord> {
    if let (_, _, Some(cold)) = local_ref_words(numbers, cold_table)? {
        return Some(crate::cold_resources::alloc_cold_handle_in_heap(
            heap, &cold,
        ));
    }
    HeapMutArena::new(heap, None, None, None).alloc_local_ref(numbers)
}

fn resolve_export_entry(exports: Option<ExportEntries<'_>>, m: u32, f: u32, arity: u32) -> bool {
    match exports {
        None => true,
        Some(ExportEntries::Active(active)) => active(m, f, arity),
        Some(ExportEntries::MakeStub(make_stub)) => {
            make_stub(m, f, arity);
            true
        }
    }
}

trait DecodeArena: RawWordSource {
    fn alloc_cons(&mut self, head: RawWord, tail: RawWord) -> RawWord;
    fn alloc_tuple(&mut self, elems: &[RawWord]) -> RawWord;
    fn alloc_float(&mut self, val: f64) -> RawWord;
    fn alloc_bigint(&mut self, is_neg: bool, limbs: &[RawWord]) -> RawWord;
    fn alloc_heap_bin(&mut self, bytes: &[u8]) -> RawWord;
    fn alloc_refc_bin(&mut self, bytes: TrackedBinBox) -> RawWord;
    fn alloc_sub_bin_bits(&mut self, orig: RawWord, byte_len: usize, tail_bits: u8) -> RawWord;
    /// A local reference with OTP reference `numbers`, or `None` when their first
    /// is not below `MAX_REFERENCE` ([`local_ref_words`]).
    fn alloc_local_ref(&mut self, numbers: [u32; 3]) -> Option<RawWord>;
    fn alloc_external_id(&mut self, kind: u8, payload: u64, word1: u64) -> RawWord;
    /// Allocates a boxed object whose header and body are `words`.
    fn alloc_boxed_words(&mut self, words: &[RawWord]) -> RawWord;
    fn alloc_export_fun(&mut self, m_atom: u32, f_atom: u32, arity: u32) -> RawWord;
    /// Allocates the wire form of a fun. A `NATIVE_FUN_WIRE_MAGIC` payload
    /// carries `(module atom, arity)` metadata while its single free variable
    /// is the captured custody reference that identifies the callable; that the
    /// callable exists, is of the expected kind, and is owned here is verified
    /// at invocation, so decoding an unresolvable one stays silent and dispatch
    /// fails explicitly. The custody reference decodes like any cold-handle
    /// reference and keeps that custody alive while the fun stays reachable.
    #[allow(clippy::too_many_arguments)]
    fn alloc_wire_fun(
        &mut self,
        m_atom: u32,
        index: u32,
        arity: u8,
        old_index: i32,
        old_uniq: u32,
        uniq: &[u8; 16],
        creator_pid: RawWord,
        free_vars: &[RawWord],
    ) -> RawWord;
    fn alloc_native_rec(
        &mut self,
        m_atom: u32,
        n_atom: u32,
        is_exported: bool,
        field_atoms: &[u32],
        vals: &[RawWord],
    ) -> RawWord;
    fn alloc_flatmap(&mut self, pairs: &[(RawWord, RawWord)]) -> Result<RawWord, EtfDecodeErr>;
    /// A large-map node: its header, then its words (a head's size word, then children).
    fn alloc_hamt_node(&mut self, hdr: RawWord, words: &[RawWord]) -> RawWord;
    /// Whether `m:f/arity` may decode: always without an export table, only an active entry
    /// for a safe decode, and after making its stub for a trusted one.
    fn export_entry(&self, _m_atom: u32, _f_atom: u32, _arity: u32) -> bool {
        true
    }
}

struct HeapMutArena<'a, 'h> {
    heap: &'a mut HeapMut<'h>,
    local_funs: Option<&'a dyn LocalFunDecoder>,
    cold_table: Option<&'a SharedColdResourceTable>,
    exports: Option<ExportEntries<'a>>,
    pending_bins: Vec<(RawWord, Arc<TrackedBinBox>)>,
    pending_cold: ColdCustodyTable,
}

impl<'a, 'h> HeapMutArena<'a, 'h> {
    fn new(
        heap: &'a mut HeapMut<'h>,
        cold_table: Option<&'a SharedColdResourceTable>,
        exports: Option<ExportEntries<'a>>,
        local_funs: Option<&'a dyn LocalFunDecoder>,
    ) -> Self {
        Self {
            heap,
            cold_table,
            exports,
            local_funs,
            pending_bins: Vec::new(),
            pending_cold: ColdCustodyTable::new(),
        }
    }

    // Only an accepted term publishes off-heap ownership. Replace each
    // decode-local binary index with its slot in the destination's table.
    fn commit(self) {
        for (word, bytes) in self.pending_bins {
            self.heap.note_refc_bin_young(bytes.len());
            let id = RawWord(u64::from(self.heap.bins.alloc_shared_arc(bytes)));
            if let Some((_, idx)) = word.as_overflow_ref() {
                self.heap.overflow_mut().words[idx + 1] = id;
            } else {
                self.heap.young[word.ptr_index() + 1] = id;
            }
        }
        for cold in self.pending_cold.iter_carriers() {
            self.heap.cold.insert_clone(cold);
        }
    }
}

/// Builds DREAM's large-map trie from unique key-value pairs.
pub(crate) fn build_hamt_in_heap_with_atoms(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    pairs: &[(RawWord, RawWord)],
) -> RawWord {
    build_hamt_iter_with_atoms(
        &mut HeapMutArena::new(heap, None, None, None),
        atoms,
        None,
        pairs,
        atoms.and_then(AtomTable::fun_table),
    )
}

impl RawWordSource for HeapMutArena<'_, '_> {
    #[inline(always)]
    fn read_tail(&self, word: RawWord, expected_tag: u64) -> Option<&[RawWord]> {
        self.heap.object_tail(word, expected_tag)
    }

    #[inline(always)]
    fn read_bin_slice(&self, bin_id: u32, byte_len: usize) -> Option<&[u8]> {
        // Decode compares only terms from this invocation. The shared HAMT
        // builder uses existing heap terms and leaves pending_bins empty.
        if self.pending_bins.is_empty() {
            self.heap.bins.get_slice(bin_id, byte_len)
        } else {
            self.pending_bins.get(bin_id as usize)?.1.get(..byte_len)
        }
    }
}

impl DecodeArena for HeapMutArena<'_, '_> {
    fn export_entry(&self, m_atom: u32, f_atom: u32, arity: u32) -> bool {
        resolve_export_entry(self.exports, m_atom, f_atom, arity)
    }

    fn alloc_cons(&mut self, head: RawWord, tail: RawWord) -> RawWord {
        self.heap.alloc_cons(head, tail)
    }

    fn alloc_tuple(&mut self, elems: &[RawWord]) -> RawWord {
        if elems.is_empty() {
            RawWord::EMPTY_TUPLE
        } else {
            self.heap.alloc_tuple(elems)
        }
    }

    fn alloc_float(&mut self, val: f64) -> RawWord {
        self.heap.alloc_float(val)
    }

    fn alloc_bigint(&mut self, is_neg: bool, limbs: &[RawWord]) -> RawWord {
        let hdr =
            RawWord(HeaderWord::new(HeaderSubtag::BigInt, u8::from(is_neg), limbs.len() as u64).0);
        let total = 1 + limbs.len();
        let top = self.heap.young_top;
        if let Some(end) = top.checked_add(total)
            && let Some(dst) = self.heap.young.get_mut(top..end)
        {
            dst[0] = hdr;
            if let Some(payload) = dst.get_mut(1..) {
                payload.copy_from_slice(limbs);
            }
            self.heap.young_top = end;
            return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
        }
        let ov = self.heap.overflow_mut();
        let idx = ov.words.len();
        ov.words.reserve(total);
        ov.words.push(hdr);
        ov.words.extend_from_slice(limbs);
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    fn alloc_heap_bin(&mut self, bytes: &[u8]) -> RawWord {
        let data_words = bytes.len().div_ceil(8);
        let total = 1 + data_words;
        let top = self.heap.young_top;
        if let Some(end) = top.checked_add(total)
            && let Some(dst) = self.heap.young.get_mut(top..end)
        {
            dst[0] = RawWord::heap_bin_header(bytes.len());
            if let Some(payload) = dst.get_mut(1..) {
                pack_bytes_le_into_slice(payload, bytes);
            }
            self.heap.young_top = end;
            return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
        }
        self.heap.overflow_mut().alloc_heap_bin(bytes)
    }

    fn alloc_refc_bin(&mut self, bytes: TrackedBinBox) -> RawWord {
        let bin_id = self.pending_bins.len() as u32;
        let top = self.heap.young_top;
        let word = if let Some(end) = top.checked_add(2)
            && let Some(dst) = self.heap.young.get_mut(top..end)
        {
            dst[0] = RawWord::refc_bin_header(bytes.len());
            dst[1] = RawWord(bin_id as u64);
            self.heap.young_top = end;
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
        } else {
            self.heap.overflow_mut().alloc_refc_bin(bytes.len(), bin_id)
        };
        self.pending_bins.push((word, Arc::new(bytes)));
        word
    }

    fn alloc_sub_bin_bits(&mut self, orig: RawWord, byte_len: usize, tail_bits: u8) -> RawWord {
        alloc_sub_bin_raw(self.heap, tail_bits, 0, orig, 0, byte_len).unwrap_or(orig)
    }

    fn alloc_local_ref(&mut self, numbers: [u32; 3]) -> Option<RawWord> {
        let (hdr, word1, cold) = local_ref_words(numbers, self.cold_table)?;
        if let Some(cold) = cold {
            self.pending_cold.insert(cold);
        }
        let top = self.heap.young_top;
        if let Some(end) = top.checked_add(2)
            && let Some(dst) = self.heap.young.get_mut(top..end)
        {
            dst[0] = hdr;
            dst[1] = word1;
            self.heap.young_top = end;
            return Some(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top));
        }
        let ov = self.heap.overflow_mut();
        let idx = ov.words.len();
        ov.words.push(hdr);
        ov.words.push(word1);
        Some(RawWord::overflow_ref(TAG_BOXED, idx))
    }

    fn alloc_external_id(&mut self, kind: u8, payload: u64, word1: u64) -> RawWord {
        let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, kind & 0b11, payload).0);
        let w1 = RawWord(word1);
        let top = self.heap.young_top;
        if let Some(end) = top.checked_add(2)
            && let Some(dst) = self.heap.young.get_mut(top..end)
        {
            dst[0] = hdr;
            dst[1] = w1;
            self.heap.young_top = end;
            return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
        }
        let ov = self.heap.overflow_mut();
        let idx = ov.words.len();
        ov.words.push(hdr);
        ov.words.push(w1);
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    fn alloc_boxed_words(&mut self, words: &[RawWord]) -> RawWord {
        let top = self.heap.young_top;
        if let Some(end) = top.checked_add(words.len())
            && let Some(dst) = self.heap.young.get_mut(top..end)
        {
            dst.copy_from_slice(words);
            self.heap.young_top = end;
            return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
        }
        let ov = self.heap.overflow_mut();
        let idx = ov.words.len();
        ov.words.extend_from_slice(words);
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    fn alloc_export_fun(&mut self, m_atom: u32, f_atom: u32, arity: u32) -> RawWord {
        let packed = (u64::from(m_atom) << 32) | u64::from(f_atom);
        self.heap.alloc_closure(
            CLOSURE_FLAG_EXT_FUN,
            packed,
            &[RawWord::small(i64::from(arity))],
        )
    }

    fn alloc_wire_fun(
        &mut self,
        m_atom: u32,
        index: u32,
        arity: u8,
        old_index: i32,
        old_uniq: u32,
        uniq: &[u8; 16],
        creator_pid: RawWord,
        free_vars: &[RawWord],
    ) -> RawWord {
        if uniq == &NATIVE_FUN_WIRE_MAGIC && free_vars.len() == 1 {
            let packed = (u64::from(m_atom) << 32) | u64::from(arity);
            return self
                .heap
                .alloc_closure(CLOSURE_FLAG_NATIVE_FUN, packed, free_vars);
        }
        if let Some(local) = self
            .local_funs
            .and_then(|funs| funs.local_fun(m_atom, index, arity, uniq, old_uniq, free_vars.len()))
        {
            return self.heap.alloc_closure(local.0, local.1, free_vars);
        }
        let uniq_bin = self.alloc_heap_bin(uniq);
        let packed = (u64::from(index) << 32) | u64::from(m_atom);
        let meta0 = RawWord::small((i64::from(arity) << 32) | i64::from(old_index as u32));
        let meta1 = RawWord::small(i64::from(old_uniq as i32));
        let mut payload = Vec::with_capacity(4 + free_vars.len());
        payload.push(meta0);
        payload.push(meta1);
        payload.push(uniq_bin);
        payload.push(creator_pid);
        payload.extend_from_slice(free_vars);
        self.heap
            .alloc_closure(CLOSURE_FLAG_WIRE_FUN, packed, &payload)
    }

    fn alloc_native_rec(
        &mut self,
        m_atom: u32,
        n_atom: u32,
        is_exported: bool,
        field_atoms: &[u32],
        vals: &[RawWord],
    ) -> RawWord {
        let keys: Vec<RawWord> = field_atoms.iter().map(|&a| RawWord::atom(a)).collect();
        let kt_word = alloc_flatmap_keys(self.heap, &keys);
        let packed = (u64::from(m_atom) << 32) | u64::from(n_atom);
        let any_ov = (kt_word.0 & TAG_MASK) == TAG_OVERFLOW
            || vals.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
        let need = 3 + vals.len();
        let top = self.heap.young_top;
        if !any_ov
            && let Some(end) = top.checked_add(need)
            && let Some(dst) = self.heap.young.get_mut(top..end)
        {
            dst[0] = RawWord::native_rec_header(vals.len(), is_exported);
            dst[1] = RawWord(packed);
            dst[2] = kt_word;
            if let Some(p) = dst.get_mut(3..) {
                p.copy_from_slice(vals);
            }
            self.heap.young_top = end;
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
        } else {
            let ov = self.heap.overflow_mut();
            let idx = ov.words.len();
            ov.words
                .push(RawWord::native_rec_header(vals.len(), is_exported));
            ov.words.push(RawWord(packed));
            ov.words.push(kt_word);
            ov.words.extend_from_slice(vals);
            RawWord::overflow_ref(TAG_BOXED, idx)
        }
    }

    fn alloc_flatmap(&mut self, pairs: &[(RawWord, RawWord)]) -> Result<RawWord, EtfDecodeErr> {
        // The finalizer supplies storage order for both atom-only and mixed maps.
        let n = pairs.len();
        if n == 0 {
            return crate::flatmap::alloc_flatmap_pairs_raw(self.heap, pairs)
                .map_err(|_| EtfDecodeErr::SystemLimit);
        }
        if n > MAX_FLATMAP_ARITY {
            return Err(EtfDecodeErr::SystemLimit);
        }
        let mut keys = [RawWord::nil(); MAX_FLATMAP_ARITY];
        let mut vals = [RawWord::nil(); MAX_FLATMAP_ARITY];
        for (i, &(k, v)) in pairs.iter().enumerate() {
            keys[i] = k;
            vals[i] = v;
        }
        let flags = compute_flatmap_flags(&keys[..n]);
        let kt_word = alloc_flatmap_keys(self.heap, &keys[..n]);
        crate::flatmap::alloc_flatmap_with_descriptor_raw(self.heap, flags, kt_word, &vals[..n])
            .map_err(|_| EtfDecodeErr::SystemLimit)
    }

    fn alloc_hamt_node(&mut self, hdr: RawWord, words: &[RawWord]) -> RawWord {
        let any_overflow = words.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
        let total = 1 + words.len();
        let top = self.heap.young_top;
        if !any_overflow
            && let Some(end) = top.checked_add(total)
            && let Some(dst) = self.heap.young.get_mut(top..end)
        {
            dst[0] = hdr;
            if let Some(payload) = dst.get_mut(1..) {
                payload.copy_from_slice(words);
            }
            self.heap.young_top = end;
            return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
        }
        self.heap.overflow_mut().alloc_hamt_node(hdr, words)
    }
}

/// Decodes into a `DetachedEtfSlab`: a term's coordinate is its
/// `SPACE_DETACHED` index into `slab.words`, and a decode-local binary is a
/// `pending_bins` slot offset by the slab's existing bin count — in contrast
/// to [`HeapMutArena`]'s young/overflow coordinates. Both arenas write the
/// same semantic object layouts through the `RawWord` header helpers but keep
/// their allocation owners and spill rules separate.
struct DetachedSlabArena<'a> {
    slab: &'a mut DetachedEtfSlab,
    // Existing slabs hold these slots aside until a checked append succeeds.
    pending_bins: Option<OffHeapBinTable>,
    local_funs: Option<&'a dyn LocalFunDecoder>,
    cold_table: Option<&'a SharedColdResourceTable>,
    exports: Option<ExportEntries<'a>>,
}

impl RawWordSource for DetachedSlabArena<'_> {
    #[inline(always)]
    fn read_tail(&self, word: RawWord, expected_tag: u64) -> Option<&[RawWord]> {
        if word.tag() != expected_tag {
            return None;
        }
        self.slab.words.get(word.ptr_index()..)
    }

    #[inline(always)]
    fn read_bin_slice(&self, bin_id: u32, byte_len: usize) -> Option<&[u8]> {
        if let Some(pending) = &self.pending_bins
            && let Some(index) = (bin_id as usize).checked_sub(self.slab.bins.slots.len())
        {
            pending.get_slice(index as u32, byte_len)
        } else {
            self.slab.bins.get_slice(bin_id, byte_len)
        }
    }
}

impl DecodeArena for DetachedSlabArena<'_> {
    fn export_entry(&self, m_atom: u32, f_atom: u32, arity: u32) -> bool {
        resolve_export_entry(self.exports, m_atom, f_atom, arity)
    }

    fn alloc_cons(&mut self, head: RawWord, tail: RawWord) -> RawWord {
        self.slab.alloc_obj(TAG_CONS, &[head, tail])
    }

    fn alloc_tuple(&mut self, elems: &[RawWord]) -> RawWord {
        if elems.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        let idx = self.slab.words.len();
        self.slab.words.push(RawWord::tuple_header(elems.len()));
        self.slab.words.extend_from_slice(elems);
        RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
    }

    fn alloc_float(&mut self, val: f64) -> RawWord {
        self.slab.alloc_obj(
            TAG_BOXED,
            &[RawWord::float_header(), RawWord(val.to_bits())],
        )
    }

    fn alloc_bigint(&mut self, is_neg: bool, limbs: &[RawWord]) -> RawWord {
        let hdr =
            RawWord(HeaderWord::new(HeaderSubtag::BigInt, u8::from(is_neg), limbs.len() as u64).0);
        let idx = self.slab.words.len();
        self.slab.words.push(hdr);
        self.slab.words.extend_from_slice(limbs);
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    }

    fn alloc_heap_bin(&mut self, bytes: &[u8]) -> RawWord {
        let idx = self.slab.words.len();
        self.slab.words.push(RawWord::heap_bin_header(bytes.len()));
        pack_bytes_le_into_proc_vec(&mut self.slab.words, bytes);
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    }

    fn alloc_refc_bin(&mut self, bytes: TrackedBinBox) -> RawWord {
        let len = bytes.len();
        let bytes = Arc::new(bytes);
        let bin_id = if let Some(pending) = &mut self.pending_bins {
            self.slab.bins.slots.len() as u32 + pending.alloc_shared_arc(bytes)
        } else {
            self.slab.bins.alloc_shared_arc(bytes)
        };
        self.slab.alloc_obj(
            TAG_BOXED,
            &[RawWord::refc_bin_header(len), RawWord(bin_id as u64)],
        )
    }

    fn alloc_sub_bin_bits(&mut self, orig: RawWord, byte_len: usize, tail_bits: u8) -> RawWord {
        self.slab.alloc_obj(
            TAG_BOXED,
            &[
                RawWord::sub_bin_header(tail_bits, 0),
                orig,
                RawWord(0),
                RawWord(byte_len as u64),
            ],
        )
    }

    fn alloc_local_ref(&mut self, numbers: [u32; 3]) -> Option<RawWord> {
        let (hdr, w1, cold) = local_ref_words(numbers, self.cold_table)?;
        if let Some(cold) = cold
            && !self.slab.cold_refs.iter().any(|c| c.same_custody(&cold))
        {
            self.slab.cold_refs.push(cold);
        }
        Some(self.slab.alloc_obj(TAG_BOXED, &[hdr, w1]))
    }

    fn alloc_external_id(&mut self, kind: u8, payload: u64, word1: u64) -> RawWord {
        let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, kind & 0b11, payload).0);
        self.slab.alloc_obj(TAG_BOXED, &[hdr, RawWord(word1)])
    }

    fn alloc_boxed_words(&mut self, words: &[RawWord]) -> RawWord {
        self.slab.alloc_obj(TAG_BOXED, words)
    }

    fn alloc_export_fun(&mut self, m_atom: u32, f_atom: u32, arity: u32) -> RawWord {
        let packed = (u64::from(m_atom) << 32) | u64::from(f_atom);
        self.slab.alloc_obj(
            TAG_BOXED,
            &[
                RawWord::closure_header(1, CLOSURE_FLAG_EXT_FUN),
                RawWord(packed),
                RawWord::small(i64::from(arity)),
            ],
        )
    }

    fn alloc_wire_fun(
        &mut self,
        m_atom: u32,
        index: u32,
        arity: u8,
        old_index: i32,
        old_uniq: u32,
        uniq: &[u8; 16],
        creator_pid: RawWord,
        free_vars: &[RawWord],
    ) -> RawWord {
        if uniq == &NATIVE_FUN_WIRE_MAGIC && free_vars.len() == 1 {
            let packed = (u64::from(m_atom) << 32) | u64::from(arity);
            let idx = self.slab.words.len();
            self.slab
                .words
                .push(RawWord::closure_header(1, CLOSURE_FLAG_NATIVE_FUN));
            self.slab.words.push(RawWord(packed));
            self.slab.words.push(free_vars[0]);
            return RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx);
        }
        if let Some((flags, packed)) = self
            .local_funs
            .and_then(|funs| funs.local_fun(m_atom, index, arity, uniq, old_uniq, free_vars.len()))
        {
            let idx = self.slab.words.len();
            self.slab
                .words
                .push(RawWord::closure_header(free_vars.len(), flags));
            self.slab.words.push(RawWord(packed));
            self.slab.words.extend_from_slice(free_vars);
            return RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx);
        }
        let uniq_bin = self.alloc_heap_bin(uniq);
        let packed = (u64::from(index) << 32) | u64::from(m_atom);
        let meta0 = RawWord::small((i64::from(arity) << 32) | i64::from(old_index as u32));
        let meta1 = RawWord::small(i64::from(old_uniq as i32));
        let idx = self.slab.words.len();
        self.slab.words.push(RawWord::closure_header(
            4 + free_vars.len(),
            CLOSURE_FLAG_WIRE_FUN,
        ));
        self.slab.words.push(RawWord(packed));
        self.slab.words.push(meta0);
        self.slab.words.push(meta1);
        self.slab.words.push(uniq_bin);
        self.slab.words.push(creator_pid);
        self.slab.words.extend_from_slice(free_vars);
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    }

    fn alloc_native_rec(
        &mut self,
        m_atom: u32,
        n_atom: u32,
        is_exported: bool,
        field_atoms: &[u32],
        vals: &[RawWord],
    ) -> RawWord {
        let kt_word = if field_atoms.is_empty() {
            RawWord::EMPTY_TUPLE
        } else {
            let keys: Vec<RawWord> = field_atoms.iter().map(|&a| RawWord::atom(a)).collect();
            let kt_idx = self.slab.words.len();
            self.slab.words.push(RawWord::tuple_header(keys.len()));
            self.slab.words.extend_from_slice(&keys);
            RawWord::direct(TAG_TUPLE, SPACE_DETACHED, kt_idx)
        };
        let packed = (u64::from(m_atom) << 32) | u64::from(n_atom);
        let idx = self.slab.words.len();
        self.slab
            .words
            .push(RawWord::native_rec_header(vals.len(), is_exported));
        self.slab.words.push(RawWord(packed));
        self.slab.words.push(kt_word);
        self.slab.words.extend_from_slice(vals);
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    }

    fn alloc_flatmap(&mut self, pairs: &[(RawWord, RawWord)]) -> Result<RawWord, EtfDecodeErr> {
        if pairs.is_empty() {
            return Ok(self.slab.alloc_obj(
                TAG_BOXED,
                &[
                    RawWord::flatmap_header(0, FLATMAP_FLAG_ALL_ATOMS | FLATMAP_FLAG_SORTED_CANON),
                    RawWord::EMPTY_TUPLE,
                ],
            ));
        }
        let kt_idx = self.slab.words.len();
        self.slab.words.push(RawWord::tuple_header(pairs.len()));
        self.slab.words.extend(pairs.iter().map(|&(key, _)| key));
        let flags = compute_flatmap_flags(&self.slab.words[kt_idx + 1..]);
        let kt_word = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, kt_idx);

        let fm_idx = self.slab.words.len();
        self.slab
            .words
            .push(RawWord::flatmap_header(pairs.len(), flags));
        self.slab.words.push(kt_word);
        self.slab
            .words
            .extend(pairs.iter().map(|&(_, value)| value));
        Ok(RawWord::direct(TAG_BOXED, SPACE_DETACHED, fm_idx))
    }

    fn alloc_hamt_node(&mut self, hdr: RawWord, words: &[RawWord]) -> RawWord {
        let idx = self.slab.words.len();
        self.slab.words.push(hdr);
        self.slab.words.extend_from_slice(words);
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    }
}

struct WireReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    #[inline(always)]
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    #[inline(always)]
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    #[inline(always)]
    fn peek_u8(&self) -> Result<u8, EtfDecodeErr> {
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or(EtfDecodeErr::Truncated)
    }

    fn read_u8(&mut self) -> Result<u8, EtfDecodeErr> {
        let b = *self.bytes.get(self.pos).ok_or(EtfDecodeErr::Truncated)?;
        self.pos += 1;
        Ok(b)
    }

    #[inline(always)]
    fn read_u16_be(&mut self) -> Result<u16, EtfDecodeErr> {
        let slice = self.read_slice(2)?;
        let (chunk, _) = slice
            .split_first_chunk::<2>()
            .ok_or(EtfDecodeErr::Truncated)?;
        Ok(u16::from_be_bytes(*chunk))
    }

    #[inline(always)]
    fn read_u32_be(&mut self) -> Result<u32, EtfDecodeErr> {
        let slice = self.read_slice(4)?;
        let (chunk, _) = slice
            .split_first_chunk::<4>()
            .ok_or(EtfDecodeErr::Truncated)?;
        Ok(u32::from_be_bytes(*chunk))
    }

    #[inline(always)]
    fn read_i32_be(&mut self) -> Result<i32, EtfDecodeErr> {
        let slice = self.read_slice(4)?;
        let (chunk, _) = slice
            .split_first_chunk::<4>()
            .ok_or(EtfDecodeErr::Truncated)?;
        Ok(i32::from_be_bytes(*chunk))
    }

    #[inline(always)]
    fn read_u64_be(&mut self) -> Result<u64, EtfDecodeErr> {
        let slice = self.read_slice(8)?;
        let (chunk, _) = slice
            .split_first_chunk::<8>()
            .ok_or(EtfDecodeErr::Truncated)?;
        Ok(u64::from_be_bytes(*chunk))
    }

    #[inline(always)]
    fn read_slice(&mut self, n: usize) -> Result<&'a [u8], EtfDecodeErr> {
        let end = self.pos.checked_add(n).ok_or(EtfDecodeErr::Truncated)?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(EtfDecodeErr::Truncated)?;
        self.pos = end;
        Ok(slice)
    }
}

enum DecodeFrame {
    Tuple {
        elems: Vec<RawWord>,
        arity: usize,
    },
    List {
        elems: Vec<RawWord>,
        len: usize,
    },
    Map {
        pairs: Vec<(RawWord, RawWord)>,
        arity: usize,
        pending_key: Option<RawWord>,
    },
    NewFun {
        m_atom: u32,
        index: u32,
        arity: u8,
        old_index: i32,
        old_uniq: u32,
        uniq: [u8; 16],
        creator_pid: Option<RawWord>,
        free_vars: Vec<RawWord>,
        num_free: usize,
    },
    NativeRec {
        m_atom: u32,
        n_atom: u32,
        is_exported: bool,
        field_atoms: Vec<u32>,
        vals: Vec<RawWord>,
        arity: usize,
    },
}

fn lookup_node_readonly(
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
) -> Option<NodeSlot> {
    let mut idx = 0u32;
    while let Some((name, cr)) = nodes.resolve(NodeSlot(idx)) {
        if name == node_name && cr == creation {
            return Some(NodeSlot(idx));
        }
        idx = idx.checked_add(1)?;
    }
    None
}

fn validate_utf8_atom_str(raw: &[u8]) -> Result<&str, EtfDecodeErr> {
    if raw.len() > MAX_ATOM_CHARACTERS * 4 {
        return Err(EtfDecodeErr::BadArg);
    }
    let s = core::str::from_utf8(raw).map_err(|_| EtfDecodeErr::BadArg)?;
    if s.chars().count() > MAX_ATOM_CHARACTERS {
        return Err(EtfDecodeErr::BadArg);
    }
    Ok(s)
}

/// The node of a pid, port or reference on the wire. Inside `LOCAL_EXT` a `NIL`
/// node means this VM; the flag says the creation that follows must be 0.
fn resolve_wire_node(
    r: &mut WireReader<'_>,
    atoms: &AtomTable,
    attab: &[u32],
    opts: EtfDecodeOpts,
    local_id: &VmIdentity,
) -> Result<(u32, String, bool), EtfDecodeErr> {
    if opts.local && r.peek_u8()? == TAG_NIL_EXT {
        r.read_u8()?;
        return Ok((local_id.node_atom_id, local_id.node_name.clone(), true));
    }
    let (atom_id, name) = resolve_wire_atom(r, atoms, attab, opts.safe)?;
    Ok((atom_id, name, false))
}

/// The creation after a node written by [`resolve_wire_node`].
fn wire_creation(read: u32, nil_node: bool, local_id: &VmIdentity) -> Result<u32, EtfDecodeErr> {
    match (nil_node, read) {
        (false, creation) => Ok(creation),
        (true, 0) => Ok(local_id.creation),
        (true, _) => Err(EtfDecodeErr::BadArg),
    }
}

fn resolve_wire_atom(
    r: &mut WireReader<'_>,
    atoms: &AtomTable,
    attab: &[u32],
    safe: bool,
) -> Result<(u32, String), EtfDecodeErr> {
    let tag = r.read_u8()?;
    match tag {
        TAG_ATOM_CACHE_REF => {
            let tix = r.read_u8()? as usize;
            let &atom_id = attab.get(tix).ok_or(EtfDecodeErr::BadArg)?;
            let name = atoms.resolve(atom_id).ok_or(EtfDecodeErr::BadArg)?;
            Ok((atom_id, name))
        }
        TAG_SMALL_ATOM_UTF8_EXT | TAG_ATOM_UTF8_EXT => {
            let len = if tag == TAG_SMALL_ATOM_UTF8_EXT {
                usize::from(r.read_u8()?)
            } else {
                usize::from(r.read_u16_be()?)
            };
            let raw = r.read_slice(len)?;
            let s = validate_utf8_atom_str(raw)?;
            let atom_id = if safe {
                atoms.lookup(s).ok_or(EtfDecodeErr::BadArg)?
            } else {
                atoms.try_intern(s).map_err(|_| EtfDecodeErr::SystemLimit)?
            };
            Ok((atom_id, s.to_owned()))
        }
        TAG_SMALL_ATOM_EXT | TAG_ATOM_EXT => {
            let len = if tag == TAG_SMALL_ATOM_EXT {
                usize::from(r.read_u8()?)
            } else {
                usize::from(r.read_u16_be()?)
            };
            let raw = r.read_slice(len)?;
            if raw.len() > MAX_ATOM_CHARACTERS {
                return Err(EtfDecodeErr::BadArg);
            }
            let mut s = String::with_capacity(raw.len());
            for &b in raw {
                s.push(char::from(b));
            }
            let atom_id = if safe {
                atoms.lookup(&s).ok_or(EtfDecodeErr::BadArg)?
            } else {
                atoms
                    .try_intern(&s)
                    .map_err(|_| EtfDecodeErr::SystemLimit)?
            };
            Ok((atom_id, s))
        }
        _ => Err(EtfDecodeErr::BadArg),
    }
}

fn intern_or_lookup_node(
    node_atom_id: u32,
    node_name: &str,
    creation: u32,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    safe: bool,
) -> Result<Option<NodeSlot>, EtfDecodeErr> {
    if node_atom_id == local_id.node_atom_id && creation == local_id.creation {
        return Ok(None);
    }
    if safe {
        let slot = lookup_node_readonly(nodes, node_name, creation).ok_or(EtfDecodeErr::BadArg)?;
        Ok(Some(slot))
    } else {
        Ok(Some(nodes.intern(node_name, creation)))
    }
}

fn decode_term_body_with_arena(
    bytes: &[u8],
    arena: &mut impl DecodeArena,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    attab: &[u32],
    opts: EtfDecodeOpts,
) -> Result<(RawWord, usize), EtfDecodeErr> {
    let mut cursor = EtfDecodeCursor::default();
    let ctx = EtfContext {
        atoms,
        nodes,
        local_id,
        cold_table: None,
    };
    match decode_body_slice(bytes, &mut cursor, arena, ctx, attab, opts, u64::MAX)? {
        DecodeSlice::Done { root, used } => Ok((root, used)),
        DecodeSlice::Paused => unreachable!("an unbounded decode runs to its end"),
    }
}

/// Where a decode that gave up its slice stands: the reader position, the
/// containers still open, and the work units spent so far.
///
/// Units follow OTP's `binary_to_term` trap (`external.c`): a term costs one
/// in the size pass and one in the decode pass, a tuple its arity, a list
/// or string its length, and binary and bit-binary payloads a unit per 8 bytes.
#[derive(Default)]
pub struct EtfDecodeCursor {
    pos: usize,
    frames: Vec<DecodeFrame>,
    pending_containers: usize,
    units: u64,
}

impl EtfDecodeCursor {
    /// The work units spent so far.
    #[must_use]
    pub fn units(&self) -> u64 {
        self.units
    }
}

/// What a slice of a decode ended with.
pub enum DecodeSlice {
    /// The term is decoded at `root`, from `used` body bytes.
    Done { root: RawWord, used: usize },
    /// The slice's units ran out; the cursor resumes the decode.
    Paused,
}

/// OTP's `binary_to_term` work units per reduction (`B2T_BYTES_PER_REDUCTION`).
pub const ETF_DECODE_UNITS_PER_REDUCTION: u64 = 128;

/// Bytes a binary's copy costs per work unit (`B2T_MEMCPY_FACTOR`).
const ETF_DECODE_COPY_BYTES_PER_UNIT: u64 = 8;

/// Decodes the ETF v131 body `body` (without its version byte) into `slab`
/// until it is done or the work reaches `units_limit` at a tag boundary. The
/// work of decoding an individual tag can cross that limit. A paused
/// decode resumes by calling again with the same `body`, `cursor` and `slab`.
/// The slab's words live outside any process heap, so a collection while the
/// decode is paused has nothing of it to trace. `exports` and `local_funs`
/// are consulted afresh by each slice, against the code loaded at that
/// moment; each fun `local_funs` resolves decodes as that local fun. The
/// cursor carries only position, units, and container state: each call
/// re-clamps `opts` (`max_bytes` to [`MAX_ETF_BYTES`], `max_containers` to
/// [`MAX_ETF_CONTAINERS`]) and re-reads `ctx`'s identity owners, so a resume
/// must pass the same options and identity owners the decode started with.
///
/// `units_limit` is an absolute ceiling on the cursor's cumulative units for
/// this decode, not a per-slice allowance; a caller derives it from the
/// cursor's current units plus its turn's budget and bills the difference.
///
/// # Errors
/// Returns [`EtfDecodeErr`] as [`decode_etf_v131_to_detached`] does; the slab
/// then holds partial words and both it and the cursor must be discarded (read
/// [`EtfDecodeCursor::units`] first if billing work spent, never resume from it).
#[allow(clippy::too_many_arguments)]
pub fn decode_etf_body_slice_to_detached(
    body: &[u8],
    cursor: &mut EtfDecodeCursor,
    slab: &mut DetachedEtfSlab,
    ctx: EtfContext<'_>,
    opts: EtfDecodeOpts,
    exports: Option<ExportEntries<'_>>,
    local_funs: Option<&dyn LocalFunDecoder>,
    units_limit: u64,
) -> Result<DecodeSlice, EtfDecodeErr> {
    let slice = {
        let mut arena = DetachedSlabArena {
            slab: &mut *slab,
            pending_bins: None,
            local_funs,
            cold_table: ctx.cold_table,
            exports,
        };
        decode_body_slice(body, cursor, &mut arena, ctx, &[], opts, units_limit)?
    };
    if let DecodeSlice::Done { root, .. } = slice {
        slab.root = root;
    }
    Ok(slice)
}

impl DetachedEtfSlab {
    /// Copies the term at `self.root` into `heap`, retaining its reachable
    /// binary backing and cold-handle custody in the destination.
    pub fn copy_root_to_heap(&self, heap: &mut HeapMut<'_>) -> RawWord {
        crate::ets_full::copy_term_source_to_heap(self, self.root, heap)
    }
}

impl<'a> crate::ets_full::TermSource<'a> for &'a DetachedEtfSlab {
    fn ptr_tag(self, word: RawWord) -> Option<u64> {
        word.is_direct_ptr().then(|| word.tag())
    }

    fn object_tail(self, word: RawWord, expected_tag: u64) -> Option<&'a [RawWord]> {
        if word.tag() != expected_tag || word.ptr_space() != SPACE_DETACHED {
            return None;
        }
        self.words.get(word.ptr_index()..)
    }

    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.bins.get_slice(bin_id, byte_len)
    }

    fn refc_arc_or_copy(
        self,
        _word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        match self.bins.slots.get(bin_id as usize)?.backing.as_ref()? {
            BinBacking::Shared(arc) if byte_len == arc.len() => Some(Arc::clone(arc)),
            BinBacking::Shared(arc) => Some(Arc::new(arc.prefix(byte_len)?)),
            BinBacking::Writable(bytes) => {
                Some(Arc::new(alloc_tracked_bin_box(bytes.get(..byte_len)?)))
            }
        }
    }

    fn each_cold_carrier(
        self,
        _word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        for cold in &self.cold_refs {
            let id = cold.id();
            if id.slot_idx == slot_idx && id.generation == generation {
                f(cold);
            }
        }
    }
}

fn decode_body_slice(
    bytes: &[u8],
    cursor: &mut EtfDecodeCursor,
    arena: &mut impl DecodeArena,
    ctx: EtfContext<'_>,
    attab: &[u32],
    opts: EtfDecodeOpts,
    units_limit: u64,
) -> Result<DecodeSlice, EtfDecodeErr> {
    let EtfContext {
        atoms,
        nodes,
        local_id,
        cold_table: _,
    } = ctx;
    let max_bytes = opts.max_bytes.min(MAX_ETF_BYTES);
    let max_containers = opts.max_containers.min(MAX_ETF_CONTAINERS);
    if bytes.len() > max_bytes {
        return Err(EtfDecodeErr::SystemLimit);
    }
    let mut r = WireReader::new(bytes);
    r.pos = cursor.pos;
    let mut frames = core::mem::take(&mut cursor.frames);
    let mut pending_containers = cursor.pending_containers;

    loop {
        if cursor.units >= units_limit {
            cursor.pos = r.pos;
            cursor.frames = frames;
            cursor.pending_containers = pending_containers;
            return Ok(DecodeSlice::Paused);
        }
        // One unit in OTP's size pass and one in its decode pass.
        cursor.units += 2;
        let tag = r.read_u8()?;
        let produced: Option<RawWord> = match tag {
            TAG_SMALL_INTEGER_EXT => {
                let v = r.read_u8()?;
                Some(RawWord::small(i64::from(v)))
            }
            TAG_INTEGER_EXT => {
                let v = r.read_i32_be()?;
                Some(RawWord::small(i64::from(v)))
            }
            TAG_NEW_FLOAT_EXT => {
                let bits = r.read_u64_be()?;
                let f = f64::from_bits(bits);
                if !f.is_finite() {
                    return Err(EtfDecodeErr::BadArg);
                }
                Some(arena.alloc_float(f))
            }
            TAG_FLOAT_EXT => {
                // OTP reads the field as a C string, through its NUL even when
                // that lies past the 31 bytes (`sys_chars_to_double`).
                let text = r.bytes.get(r.pos..).unwrap_or_default();
                let text = &text[..text
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or(EtfDecodeErr::BadArg)?];
                r.read_slice(31)?;
                Some(arena.alloc_float(float_ext_value(text).ok_or(EtfDecodeErr::BadArg)?))
            }
            TAG_SMALL_BIG_EXT | TAG_LARGE_BIG_EXT => {
                let len = if tag == TAG_SMALL_BIG_EXT {
                    usize::from(r.read_u8()?)
                } else {
                    usize::try_from(r.read_u32_be()?).map_err(|_| EtfDecodeErr::SystemLimit)?
                };
                if len > MAX_BIGINT_BYTES {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                if len > r.remaining() {
                    return Err(EtfDecodeErr::Truncated);
                }
                let sign = r.read_u8()?;
                if sign > 1 {
                    return Err(EtfDecodeErr::BadArg);
                }
                let mag_le = r.read_slice(len)?;
                let is_neg = sign == 1;
                if let Some(small) = try_small_from_le_mag(is_neg, mag_le) {
                    Some(small)
                } else {
                    let limbs = pack_le_bytes_to_u64_limbs(mag_le);
                    if limbs.is_empty() {
                        Some(RawWord::small(0))
                    } else {
                        Some(arena.alloc_bigint(is_neg, &limbs))
                    }
                }
            }
            TAG_ATOM_CACHE_REF => {
                let tix = r.read_u8()? as usize;
                let &atom_id = attab.get(tix).ok_or(EtfDecodeErr::BadArg)?;
                Some(RawWord::atom(atom_id))
            }
            TAG_SMALL_ATOM_UTF8_EXT | TAG_ATOM_UTF8_EXT => {
                let len = if tag == TAG_SMALL_ATOM_UTF8_EXT {
                    usize::from(r.read_u8()?)
                } else {
                    usize::from(r.read_u16_be()?)
                };
                if len > r.remaining() {
                    return Err(EtfDecodeErr::Truncated);
                }
                let raw = r.read_slice(len)?;
                let s = validate_utf8_atom_str(raw)?;
                let atom_id = if opts.safe {
                    atoms.lookup(s).ok_or(EtfDecodeErr::BadArg)?
                } else {
                    atoms.try_intern(s).map_err(|_| EtfDecodeErr::SystemLimit)?
                };
                Some(RawWord::atom(atom_id))
            }
            TAG_SMALL_ATOM_EXT | TAG_ATOM_EXT => {
                let len = if tag == TAG_SMALL_ATOM_EXT {
                    usize::from(r.read_u8()?)
                } else {
                    usize::from(r.read_u16_be()?)
                };
                if len > r.remaining() {
                    return Err(EtfDecodeErr::Truncated);
                }
                let raw = r.read_slice(len)?;
                if raw.len() > MAX_ATOM_CHARACTERS {
                    return Err(EtfDecodeErr::BadArg);
                }
                let mut s = String::with_capacity(raw.len());
                for &b in raw {
                    s.push(char::from(b));
                }
                let atom_id = if opts.safe {
                    atoms.lookup(&s).ok_or(EtfDecodeErr::BadArg)?
                } else {
                    atoms
                        .try_intern(&s)
                        .map_err(|_| EtfDecodeErr::SystemLimit)?
                };
                Some(RawWord::atom(atom_id))
            }
            TAG_NIL_EXT => Some(RawWord::nil()),
            TAG_STRING_EXT => {
                let len = usize::from(r.read_u16_be()?);
                if len > r.remaining() {
                    return Err(EtfDecodeErr::Truncated);
                }
                let raw = r.read_slice(len)?;
                cursor.units += len as u64;
                let mut list = RawWord::nil();
                for &b in raw.iter().rev() {
                    list = arena.alloc_cons(RawWord::small(i64::from(b)), list);
                }
                Some(list)
            }
            TAG_BINARY_EXT | TAG_BIT_BINARY_EXT => {
                let len =
                    usize::try_from(r.read_u32_be()?).map_err(|_| EtfDecodeErr::SystemLimit)?;
                if len > max_bytes {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                let partial_tag = tag == TAG_BIT_BINARY_EXT;
                if len.saturating_add(usize::from(partial_tag)) > r.remaining() {
                    return Err(EtfDecodeErr::Truncated);
                }
                let tail_bits = if partial_tag {
                    let bits = r.read_u8()?;
                    if len == 0 || !(1..=8).contains(&bits) {
                        return Err(EtfDecodeErr::BadArg);
                    }
                    bits
                } else {
                    8
                };
                let data = r.read_slice(len)?;
                cursor.units += len as u64 / ETF_DECODE_COPY_BYTES_PER_UNIT;
                let mask = 0xFF << (8 - tail_bits);
                let orig = if len > ON_HEAP_BIN_LIMIT {
                    let mut bytes = alloc_tracked_bin_vec(data, 0);
                    bytes[len - 1] &= mask;
                    arena.alloc_refc_bin(bytes.into())
                } else if tail_bits == 8 {
                    arena.alloc_heap_bin(data)
                } else {
                    let mut bytes = [0; ON_HEAP_BIN_LIMIT];
                    let bytes = &mut bytes[..len];
                    bytes.copy_from_slice(data);
                    bytes[len - 1] &= mask;
                    arena.alloc_heap_bin(bytes)
                };
                Some(if tail_bits == 8 {
                    orig
                } else {
                    arena.alloc_sub_bin_bits(orig, len - 1, tail_bits)
                })
            }
            TAG_NEW_PID_EXT | TAG_PID_EXT => {
                let (node_atom_id, node_name, nil_node) =
                    resolve_wire_node(&mut r, atoms, attab, opts, local_id)?;
                let id = r.read_u32_be()?;
                let serial = r.read_u32_be()?;
                let creation = if tag == TAG_NEW_PID_EXT {
                    r.read_u32_be()?
                } else {
                    u32::from(r.read_u8()?)
                };
                let creation = wire_creation(creation, nil_node, local_id)?;
                if let Some(slot) = intern_or_lookup_node(
                    node_atom_id,
                    &node_name,
                    creation,
                    nodes,
                    local_id,
                    opts.safe,
                )? {
                    let packed = (u64::from(serial) << 32) | u64::from(id);
                    Some(arena.alloc_external_id(EXT_KIND_PID, u64::from(slot.0), packed))
                } else if id > MAX_INTERNAL_PID_NUMBER {
                    // `dec_pid`: this node's pid number must fit an internal pid.
                    return Err(EtfDecodeErr::BadArg);
                } else if let Some(pid) = RawWord::local_pid_from_numbers(id, serial) {
                    Some(pid)
                } else {
                    let slot = if opts.safe {
                        lookup_node_readonly(nodes, &node_name, creation)
                            .ok_or(EtfDecodeErr::BadArg)?
                    } else {
                        nodes.intern(&node_name, creation)
                    };
                    let packed = (u64::from(serial) << 32) | u64::from(id);
                    Some(arena.alloc_external_id(EXT_KIND_PID, u64::from(slot.0), packed))
                }
            }
            TAG_V4_PORT_EXT | TAG_NEW_PORT_EXT | TAG_PORT_EXT => {
                let (node_atom_id, node_name, nil_node) =
                    resolve_wire_node(&mut r, atoms, attab, opts, local_id)?;
                let port_id: u64 = if tag == TAG_V4_PORT_EXT {
                    r.read_u64_be()?
                } else {
                    u64::from(r.read_u32_be()?)
                };
                let creation = if tag == TAG_PORT_EXT {
                    u32::from(r.read_u8()?)
                } else {
                    r.read_u32_be()?
                };
                let creation = wire_creation(creation, nil_node, local_id)?;
                if let Some(slot) = intern_or_lookup_node(
                    node_atom_id,
                    &node_name,
                    creation,
                    nodes,
                    local_id,
                    opts.safe,
                )? {
                    Some(arena.alloc_external_id(EXT_KIND_PORT, u64::from(slot.0), port_id))
                } else if port_id > MAX_INTERNAL_PORT_NUMBER {
                    // This node's port number must fit an internal port.
                    return Err(EtfDecodeErr::BadArg);
                } else if let Some(port) = RawWord::port_from_number(port_id) {
                    Some(port)
                } else {
                    let slot = if opts.safe {
                        lookup_node_readonly(nodes, &node_name, creation)
                            .ok_or(EtfDecodeErr::BadArg)?
                    } else {
                        nodes.intern(&node_name, creation)
                    };
                    Some(arena.alloc_external_id(EXT_KIND_PORT, u64::from(slot.0), port_id))
                }
            }
            TAG_NEWER_REFERENCE_EXT | TAG_NEW_REFERENCE_EXT => {
                let id_count = usize::from(r.read_u16_be()?);
                if id_count == 0 || id_count > MAX_REF_IDS {
                    return Err(EtfDecodeErr::BadArg);
                }
                let (node_atom_id, node_name, nil_node) =
                    resolve_wire_node(&mut r, atoms, attab, opts, local_id)?;
                let creation = if tag == TAG_NEWER_REFERENCE_EXT {
                    r.read_u32_be()?
                } else {
                    u32::from(r.read_u8()?)
                };
                let creation = wire_creation(creation, nil_node, local_id)?;
                if id_count.saturating_mul(4) > r.remaining() {
                    return Err(EtfDecodeErr::Truncated);
                }
                let mut ids = [0u32; MAX_REF_IDS];
                for dst in ids.iter_mut().take(id_count) {
                    *dst = r.read_u32_be()?;
                }
                // `NEW_REFERENCE_EXT` bounds the first word whichever node it names.
                if tag == TAG_NEW_REFERENCE_EXT && ids[0] >= MAX_REFERENCE {
                    return Err(EtfDecodeErr::BadArg);
                }
                if let Some(slot) = intern_or_lookup_node(
                    node_atom_id,
                    &node_name,
                    creation,
                    nodes,
                    local_id,
                    opts.safe,
                )? {
                    let ids = ids.get(..id_count).ok_or(EtfDecodeErr::BadArg)?;
                    let encoded = dreamvm_core_word::erly_bridge::external_ref_words(slot, ids)
                        .map_err(|_| EtfDecodeErr::BadArg)?;
                    Some(arena.alloc_boxed_words(encoded.as_words()))
                } else {
                    // The local allocator also enforces OTP's first-word limit.
                    // DREAM's local reference identity is the first three
                    // declared words ([`local_ref_words`]); this VM never
                    // produces a wider local identity, and one on the wire
                    // decodes as that three-word reference.
                    let ref_w = arena.alloc_local_ref([ids[0], ids[1], ids[2]]);
                    Some(ref_w.ok_or(EtfDecodeErr::BadArg)?)
                }
            }
            TAG_REFERENCE_EXT => {
                let (node_atom_id, node_name) = resolve_wire_atom(&mut r, atoms, attab, opts.safe)?;
                let id0 = r.read_u32_be()?;
                if id0 >= MAX_REFERENCE {
                    return Err(EtfDecodeErr::BadArg);
                }
                let creation = u32::from(r.read_u8()?);
                if creation > 3 {
                    return Err(EtfDecodeErr::BadArg);
                }
                if let Some(slot) = intern_or_lookup_node(
                    node_atom_id,
                    &node_name,
                    creation,
                    nodes,
                    local_id,
                    opts.safe,
                )? {
                    let encoded = dreamvm_core_word::erly_bridge::external_ref_words(slot, &[id0])
                        .map_err(|_| EtfDecodeErr::BadArg)?;
                    Some(arena.alloc_boxed_words(encoded.as_words()))
                } else {
                    let ref_w = arena.alloc_local_ref([id0, 0, 0]);
                    Some(ref_w.ok_or(EtfDecodeErr::BadArg)?)
                }
            }
            TAG_NEW_FUN_EXT => {
                // The size field is historical: pinned OTP skips it here and
                // ignores it in its size pass for writer compatibility
                // (`dec_term` / `decoded_size`, `external.c`). DREAM's writer
                // patches it (`EncodeWork::PatchNewFunSize`); the reader only
                // advances past it and validates the remaining fields.
                let _size = r.read_u32_be()?;
                let arity = r.read_u8()?;
                let uniq: [u8; 16] = r
                    .read_slice(16)?
                    .try_into()
                    .map_err(|_| EtfDecodeErr::Truncated)?;
                let index = r.read_u32_be()?;
                let num_free_u32 = r.read_u32_be()?;
                if num_free_u32 > 255 {
                    return Err(EtfDecodeErr::BadArg);
                }
                let num_free = num_free_u32 as usize;
                let (m_atom, _) = resolve_wire_atom(&mut r, atoms, attab, opts.safe)?;
                let old_index: i32 = match r.read_u8()? {
                    TAG_SMALL_INTEGER_EXT => i32::from(r.read_u8()?),
                    TAG_INTEGER_EXT => r.read_i32_be()?,
                    _ => return Err(EtfDecodeErr::BadArg),
                };
                let old_uniq: u32 = match r.read_u8()? {
                    TAG_SMALL_INTEGER_EXT => u32::from(r.read_u8()?),
                    TAG_INTEGER_EXT => r.read_i32_be()? as u32,
                    _ => return Err(EtfDecodeErr::BadArg),
                };
                if r.remaining() == 0 {
                    return Err(EtfDecodeErr::Truncated);
                }
                let peek_pid_tag = *r.bytes.get(r.pos).ok_or(EtfDecodeErr::Truncated)?;
                if !matches!(peek_pid_tag, TAG_NEW_PID_EXT | TAG_PID_EXT) {
                    return Err(EtfDecodeErr::BadArg);
                }
                let needed_min = num_free + 1;
                if needed_min > r.remaining() {
                    return Err(EtfDecodeErr::Truncated);
                }
                pending_containers = pending_containers
                    .checked_add(needed_min)
                    .ok_or(EtfDecodeErr::SystemLimit)?;
                if pending_containers > max_containers {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                frames.push(DecodeFrame::NewFun {
                    m_atom,
                    index,
                    arity,
                    old_index,
                    old_uniq,
                    uniq,
                    creator_pid: None,
                    free_vars: Vec::with_capacity(num_free),
                    num_free,
                });
                None
            }
            TAG_RECORD_EXT => {
                let field_count =
                    usize::try_from(r.read_u32_be()?).map_err(|_| EtfDecodeErr::SystemLimit)?;
                pending_containers = pending_containers
                    .checked_add(field_count)
                    .filter(|&slots| slots <= max_containers)
                    .ok_or(EtfDecodeErr::SystemLimit)?;
                let is_exp_b = r.read_u8()?;
                if is_exp_b > 1 {
                    return Err(EtfDecodeErr::BadArg);
                }
                let (m_atom, _) = resolve_wire_atom(&mut r, atoms, attab, opts.safe)?;
                let (n_atom, _) = resolve_wire_atom(&mut r, atoms, attab, opts.safe)?;
                if field_count.saturating_mul(3) > r.remaining() {
                    return Err(EtfDecodeErr::Truncated);
                }
                let mut field_atoms = Vec::with_capacity(field_count.min(256));
                for _ in 0..field_count {
                    let (fa, _) = resolve_wire_atom(&mut r, atoms, attab, opts.safe)?;
                    field_atoms.push(fa);
                }
                let has_dup_field = if field_atoms.len() <= 16 {
                    (1..field_atoms.len()).any(|i| field_atoms[..i].contains(&field_atoms[i]))
                } else {
                    let mut sorted = field_atoms.clone();
                    sorted.sort_unstable();
                    sorted.windows(2).any(|w| w[0] == w[1])
                };
                if has_dup_field {
                    return Err(EtfDecodeErr::BadArg);
                }
                if field_count == 0 {
                    Some(arena.alloc_native_rec(m_atom, n_atom, is_exp_b != 0, &[], &[]))
                } else {
                    frames.push(DecodeFrame::NativeRec {
                        m_atom,
                        n_atom,
                        is_exported: is_exp_b != 0,
                        field_atoms,
                        vals: Vec::with_capacity(field_count.min(256)),
                        arity: field_count,
                    });
                    None
                }
            }
            TAG_EXPORT_EXT => {
                let (m_atom, _) = resolve_wire_atom(&mut r, atoms, attab, opts.safe)?;
                let (f_atom, _) = resolve_wire_atom(&mut r, atoms, attab, opts.safe)?;
                let arity_tag = r.read_u8()?;
                // Any non-negative integer arity names an export entry, which
                // trusted decoding creates on demand (`dec_term` `EXPORT_EXT`).
                let arity = match arity_tag {
                    TAG_SMALL_INTEGER_EXT => u32::from(r.read_u8()?),
                    TAG_INTEGER_EXT => {
                        u32::try_from(r.read_i32_be()?).map_err(|_| EtfDecodeErr::BadArg)?
                    }
                    _ => return Err(EtfDecodeErr::BadArg),
                };
                if !arena.export_entry(m_atom, f_atom, arity) {
                    return Err(EtfDecodeErr::BadArg);
                }
                Some(arena.alloc_export_fun(m_atom, f_atom, arity))
            }
            TAG_SMALL_TUPLE_EXT | TAG_LARGE_TUPLE_EXT => {
                let arity = if tag == TAG_SMALL_TUPLE_EXT {
                    usize::from(r.read_u8()?)
                } else {
                    usize::try_from(r.read_u32_be()?).map_err(|_| EtfDecodeErr::SystemLimit)?
                };
                if arity == 0 {
                    Some(RawWord::EMPTY_TUPLE)
                } else {
                    if arity > r.remaining() {
                        return Err(EtfDecodeErr::Truncated);
                    }
                    pending_containers = pending_containers
                        .checked_add(arity)
                        .ok_or(EtfDecodeErr::SystemLimit)?;
                    if pending_containers > max_containers {
                        return Err(EtfDecodeErr::SystemLimit);
                    }
                    cursor.units += arity as u64;
                    frames.push(DecodeFrame::Tuple {
                        elems: Vec::with_capacity(arity.min(256)),
                        arity,
                    });
                    None
                }
            }
            TAG_LIST_EXT => {
                let len =
                    usize::try_from(r.read_u32_be()?).map_err(|_| EtfDecodeErr::SystemLimit)?;
                let needed_min = len.checked_add(1).ok_or(EtfDecodeErr::SystemLimit)?;
                if needed_min > r.remaining() {
                    return Err(EtfDecodeErr::Truncated);
                }
                pending_containers = pending_containers
                    .checked_add(needed_min)
                    .ok_or(EtfDecodeErr::SystemLimit)?;
                if pending_containers > max_containers {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                cursor.units += len as u64;
                frames.push(DecodeFrame::List {
                    elems: Vec::with_capacity(len.min(256)),
                    len,
                });
                None
            }
            TAG_MAP_EXT => {
                let arity =
                    usize::try_from(r.read_u32_be()?).map_err(|_| EtfDecodeErr::SystemLimit)?;
                if arity == 0 {
                    Some(arena.alloc_flatmap(&[])?)
                } else {
                    let min_bytes = arity.checked_mul(2).ok_or(EtfDecodeErr::SystemLimit)?;
                    if min_bytes > r.remaining() {
                        return Err(EtfDecodeErr::Truncated);
                    }
                    pending_containers = pending_containers
                        .checked_add(min_bytes)
                        .ok_or(EtfDecodeErr::SystemLimit)?;
                    if pending_containers > max_containers {
                        return Err(EtfDecodeErr::SystemLimit);
                    }
                    frames.push(DecodeFrame::Map {
                        pairs: Vec::with_capacity(arity.min(256)),
                        arity,
                        pending_key: None,
                    });
                    None
                }
            }
            other => return Err(EtfDecodeErr::UnsupportedTag(other)),
        };

        let Some(mut val) = produced else {
            continue;
        };

        loop {
            let Some(top) = frames.last_mut() else {
                return Ok(DecodeSlice::Done {
                    root: val,
                    used: r.pos,
                });
            };
            match top {
                DecodeFrame::Tuple { elems, arity } => {
                    elems.push(val);
                    if elems.len() < *arity {
                        break;
                    }
                    let Some(DecodeFrame::Tuple { elems, .. }) = frames.pop() else {
                        return Err(EtfDecodeErr::BadArg);
                    };
                    pending_containers = pending_containers.saturating_sub(elems.len());
                    val = arena.alloc_tuple(&elems);
                }
                DecodeFrame::List { elems, len } => {
                    if elems.len() < *len {
                        elems.push(val);
                        break;
                    }
                    let Some(DecodeFrame::List { elems, len }) = frames.pop() else {
                        return Err(EtfDecodeErr::BadArg);
                    };
                    pending_containers = pending_containers.saturating_sub(len.saturating_add(1));
                    let mut list = val;
                    for &elem in elems.iter().rev() {
                        list = arena.alloc_cons(elem, list);
                    }
                    val = list;
                }
                DecodeFrame::Map {
                    pairs,
                    arity,
                    pending_key,
                } => {
                    if let Some(k) = pending_key.take() {
                        pairs.push((k, val));
                        if pairs.len() < *arity {
                            break;
                        }
                        let Some(DecodeFrame::Map { mut pairs, .. }) = frames.pop() else {
                            return Err(EtfDecodeErr::BadArg);
                        };
                        pending_containers =
                            pending_containers.saturating_sub(pairs.len().saturating_mul(2));
                        let ctx = EtfContext {
                            atoms,
                            nodes,
                            local_id,
                            cold_table: None,
                        };
                        val = finalize_decoded_map(arena, ctx, &mut pairs)?;
                    } else {
                        *pending_key = Some(val);
                        break;
                    }
                }
                DecodeFrame::NewFun {
                    creator_pid,
                    free_vars,
                    num_free,
                    ..
                } => {
                    if creator_pid.is_none() {
                        *creator_pid = Some(val);
                        if *num_free > 0 {
                            break;
                        }
                    } else {
                        free_vars.push(val);
                        if free_vars.len() < *num_free {
                            break;
                        }
                    }
                    let Some(DecodeFrame::NewFun {
                        m_atom,
                        index,
                        arity,
                        old_index,
                        old_uniq,
                        uniq,
                        creator_pid,
                        free_vars,
                        num_free,
                    }) = frames.pop()
                    else {
                        return Err(EtfDecodeErr::BadArg);
                    };
                    let cpid = creator_pid.ok_or(EtfDecodeErr::BadArg)?;
                    pending_containers = pending_containers.saturating_sub(num_free + 1);
                    val = arena.alloc_wire_fun(
                        m_atom, index, arity, old_index, old_uniq, &uniq, cpid, &free_vars,
                    );
                }
                DecodeFrame::NativeRec { vals, arity, .. } => {
                    vals.push(val);
                    if vals.len() < *arity {
                        break;
                    }
                    let Some(DecodeFrame::NativeRec {
                        m_atom,
                        n_atom,
                        is_exported,
                        field_atoms,
                        vals,
                        arity,
                    }) = frames.pop()
                    else {
                        return Err(EtfDecodeErr::BadArg);
                    };
                    pending_containers = pending_containers.saturating_sub(arity);
                    val = arena.alloc_native_rec(m_atom, n_atom, is_exported, &field_atoms, &vals);
                }
            }
        }
    }
}

fn finalize_decoded_map(
    arena: &mut impl DecodeArena,
    ctx: EtfContext<'_>,
    pairs: &mut [(RawWord, RawWord)],
) -> Result<RawWord, EtfDecodeErr> {
    let funs = ctx.atoms.fun_table();
    if pairs.len() > 1 {
        if pairs.len() <= MAX_FLATMAP_ARITY && pairs.iter().all(|(key, _)| key.is_atom()) {
            pairs.sort_unstable_by_key(|(key, _)| key.0);
        } else {
            sort_pairs_iter(arena, None, Some(ctx), funs, pairs);
        }
        for pair_win in pairs.array_windows::<2>() {
            let [(k0, _), (k1, _)] = pair_win;
            if etf_term_eq_exact_with_ctx(arena, funs, Some(ctx), *k0, *k1) {
                return Err(EtfDecodeErr::BadArg);
            }
        }
    }
    if pairs.len() <= MAX_FLATMAP_ARITY {
        arena.alloc_flatmap(pairs)
    } else {
        Ok(build_hamt_iter_with_atoms(
            arena,
            Some(ctx.atoms),
            Some(ctx),
            pairs,
            funs,
        ))
    }
}

enum HamtBuildTask {
    Build {
        shift: u32,
        start: usize,
        end: usize,
    },
    Assemble {
        /// The map size, for the head (root) node.
        head_size: Option<usize>,
        datamap: u32,
        nodemap: u32,
        inline_pool_start: usize,
        inline_kv_words: usize,
        subnode_count: usize,
    },
}

/// Builds DREAM's 32-way CHAMP large-map trie over `pairs` (unique keys) without recursion
/// and with zero `TAG_CONS` leaf allocations.
fn build_hamt_iter_with_atoms(
    arena: &mut impl DecodeArena,
    atoms: Option<&AtomTable>,
    ctx: Option<EtfContext<'_>>,
    pairs: &[(RawWord, RawWord)],
    funs: Option<&FunIdentityTable>,
) -> RawWord {
    let mut entries: Vec<(u64, RawWord, RawWord)> = pairs
        .iter()
        .map(|&(k, v)| {
            (
                crate::hamt::dream_map_hash64_with_funs(arena, k, funs),
                k,
                v,
            )
        })
        .collect();

    let mut tasks = vec![HamtBuildTask::Build {
        shift: 0,
        start: 0,
        end: entries.len(),
    }];
    let mut results: Vec<RawWord> = Vec::new();
    let mut inline_pool: Vec<RawWord> = Vec::with_capacity(2 * entries.len());
    let mut words = [RawWord::nil(); 66];

    while let Some(task) = tasks.pop() {
        match task {
            HamtBuildTask::Assemble {
                head_size,
                datamap,
                nodemap,
                inline_pool_start,
                inline_kv_words,
                subnode_count,
            } => {
                debug_assert_eq!(subnode_count, nodemap.count_ones() as usize);
                debug_assert_eq!(inline_kv_words, 2 * datamap.count_ones() as usize);
                debug_assert_eq!(inline_pool.len(), inline_pool_start + inline_kv_words);
                let split = results.len() - subnode_count;
                let child_slice = &results[split..];
                let mut pos = 0usize;
                if let Some(size) = head_size {
                    words[0] = RawWord::small(size as i64);
                    pos = 1;
                }
                if nodemap != 0 {
                    words[pos] = crate::hamt::champ_meta_word(nodemap);
                    pos += 1;
                }
                words[pos..pos + inline_kv_words]
                    .copy_from_slice(&inline_pool[inline_pool_start..]);
                pos += inline_kv_words;
                words[pos..pos + subnode_count].copy_from_slice(child_slice);
                pos += subnode_count;
                let hdr = crate::hamt::champ_header(head_size.is_some(), datamap, nodemap);
                inline_pool.truncate(inline_pool_start);
                results.truncate(split);
                results.push(arena.alloc_hamt_node(hdr, &words[..pos]));
            }
            HamtBuildTask::Build { shift, start, end } => {
                if shift >= 65 {
                    let pair_cnt = end.saturating_sub(start);
                    if let Some(slice) = entries.get_mut(start..end) {
                        slice.sort_by(|(_, ka, _), (_, kb, _)| {
                            etf_map_key_cmp_with_ctx(arena, atoms, ctx, funs, *ka, *kb)
                        });
                    }
                    let mut coll_words = Vec::with_capacity(1 + 2 * pair_cnt);
                    coll_words.push(crate::hamt::champ_collision_meta_word(pair_cnt));
                    for &(_, k, v) in entries.get(start..end).unwrap_or(&[]) {
                        coll_words.push(k);
                        coll_words.push(v);
                    }
                    let hdr = crate::hamt::champ_collision_header(pair_cnt);
                    results.push(arena.alloc_hamt_node(hdr, &coll_words));
                    continue;
                }
                if let Some(slice) = entries.get_mut(start..end) {
                    slice.sort_by_key(|(h, _, _)| h.unbounded_shr(shift) & 31);
                }
                let mut sub_runs = [(0usize, 0usize); 32];
                let mut sub_len = 0usize;
                let inline_pool_start = inline_pool.len();
                let mut datamap = 0u32;
                let mut nodemap = 0u32;
                let mut cursor = start;
                while let Some(&(h0, k0, v0)) = entries.get(cursor).filter(|_| cursor < end) {
                    let bucket = h0.unbounded_shr(shift) & 31;
                    let run_start = cursor;
                    cursor += 1;
                    while entries.get(cursor).is_some_and(|&(hc, _, _)| {
                        cursor < end && hc.unbounded_shr(shift) & 31 == bucket
                    }) {
                        cursor += 1;
                    }
                    if cursor - run_start == 1 {
                        datamap |= 1u32 << bucket;
                        inline_pool.push(k0);
                        inline_pool.push(v0);
                    } else {
                        nodemap |= 1u32 << bucket;
                        sub_runs[sub_len] = (run_start, cursor);
                        sub_len += 1;
                    }
                }
                let inline_kv_words = inline_pool.len() - inline_pool_start;
                tasks.push(HamtBuildTask::Assemble {
                    head_size: (shift == 0).then_some(end - start),
                    datamap,
                    nodemap,
                    inline_pool_start,
                    inline_kv_words,
                    subnode_count: sub_len,
                });
                for &(rs, re) in sub_runs[..sub_len].iter().rev() {
                    tasks.push(HamtBuildTask::Build {
                        shift: shift + 5,
                        start: rs,
                        end: re,
                    });
                }
            }
        }
    }

    results.pop().unwrap_or_else(|| {
        arena.alloc_hamt_node(crate::hamt::champ_header(true, 0, 0), &[RawWord::small(0)])
    })
}

// ============================================================================
// Erlang Distribution `OutAtomCache` / `InAtomCache` & `DIST_HEADER (68)`
// ============================================================================

/// 2048-slot direct-mapped per-connection outbound atom cache (`slot = atom_id % 2039`).
pub struct OutAtomCache {
    slots: Box<[u32; ATOM_CACHE_SIZE]>,
    pub hits: u64,
    pub misses: u64,
    pub collisions: u64,
}

impl Default for OutAtomCache {
    fn default() -> Self {
        Self::new()
    }
}

impl OutAtomCache {
    pub fn new() -> Self {
        Self {
            slots: Box::new([EMPTY_ATOM_SLOT; ATOM_CACHE_SIZE]),
            hits: 0,
            misses: 0,
            collisions: 0,
        }
    }

    pub fn occupied_count(&self) -> usize {
        self.slots.iter().filter(|&&v| v != EMPTY_ATOM_SLOT).count()
    }

    #[inline(always)]
    fn slot_for(&self, cix: usize) -> Option<u32> {
        self.slots.get(cix).copied()
    }

    fn commit(&mut self, scratch: &AttabScratch) {
        for entry in scratch.entries.iter().take(scratch.len) {
            if entry.is_new {
                if let Some(slot) = self.slots.get_mut(entry.cix as usize) {
                    *slot = entry.atom_id;
                }
                self.misses += 1;
            } else {
                self.hits += 1;
            }
        }
        self.collisions += scratch.collisions;
    }
}

#[derive(Clone, Copy)]
struct AttabEntry {
    cix: u16,
    is_new: bool,
    atom_id: u32,
}

/// Reusable per-message `DIST_HEADER` atom cache scratch with up to 255 entries.
/// The slot index is allocated once at construction.
pub struct AttabScratch {
    tix_by_cix: Box<[u8; ATOM_CACHE_SIZE]>,
    entries: [AttabEntry; MAX_ATOM_CACHE_ENTRIES_PER_MSG],
    len: usize,
    long_atoms: bool,
    pending_new_atom_bytes: usize,
    collisions: u64,
}

impl Default for AttabScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl AttabScratch {
    pub fn new() -> Self {
        Self {
            tix_by_cix: Box::new([UNCLAIMED_TIX; ATOM_CACHE_SIZE]),
            entries: [AttabEntry {
                cix: 0,
                is_new: false,
                atom_id: EMPTY_ATOM_SLOT,
            }; MAX_ATOM_CACHE_ENTRIES_PER_MSG],
            len: 0,
            long_atoms: false,
            pending_new_atom_bytes: 0,
            collisions: 0,
        }
    }

    pub fn reset(&mut self) {
        for entry in self.entries.iter().take(self.len) {
            if let Some(slot) = self.tix_by_cix.get_mut(entry.cix as usize) {
                *slot = UNCLAIMED_TIX;
            }
        }
        self.len = 0;
        self.long_atoms = false;
        self.pending_new_atom_bytes = 0;
        self.collisions = 0;
    }

    #[inline]
    fn staged_cache_hdr_bytes(&self) -> usize {
        if self.len == 0 {
            1
        } else {
            let flag_bytes = (self.len / 2) + 1;
            let len_width = if self.long_atoms { 2 } else { 1 };
            let new_count = self
                .entries
                .iter()
                .take(self.len)
                .filter(|e| e.is_new)
                .count();
            1 + flag_bytes + self.len + (new_count * len_width) + self.pending_new_atom_bytes
        }
    }

    #[inline]
    fn probe_or_claim(
        &mut self,
        atom_id: u32,
        utf8_len: usize,
        out_cache: &OutAtomCache,
        cache_hdr_target: usize,
    ) -> Option<u8> {
        let cix = (atom_id as usize) % ATOM_CACHE_HASH_MOD;
        let existing_tix = self.tix_by_cix.get(cix).copied().unwrap_or(UNCLAIMED_TIX);
        if existing_tix != UNCLAIMED_TIX {
            if let Some(entry) = self.entries.get(existing_tix as usize)
                && entry.atom_id == atom_id
            {
                return Some(existing_tix);
            }
            // Intra-message slot collision: encode inline UTF-8 to avoid `DuplicateNewEntry`.
            self.collisions += 1;
            return None;
        }
        if self.len >= MAX_ATOM_CACHE_ENTRIES_PER_MSG {
            return None;
        }
        let cached = out_cache.slot_for(cix).unwrap_or(EMPTY_ATOM_SLOT);
        if cached == atom_id {
            let tix = self.len as u8;
            if let Some(slot) = self.entries.get_mut(self.len) {
                *slot = AttabEntry {
                    cix: cix as u16,
                    is_new: false,
                    atom_id,
                };
            }
            if let Some(tix_slot) = self.tix_by_cix.get_mut(cix) {
                *tix_slot = tix;
            }
            self.len += 1;
            Some(tix)
        } else if cached == EMPTY_ATOM_SLOT {
            // The target guides fresh claims. Hits and switching to long
            // atom lengths can grow the final section beyond it.
            let extra_hdr = 3 + utf8_len;
            if self.staged_cache_hdr_bytes().saturating_add(extra_hdr) > cache_hdr_target {
                return None;
            }
            if utf8_len > 255 {
                self.long_atoms = true;
            }
            let tix = self.len as u8;
            if let Some(slot) = self.entries.get_mut(self.len) {
                *slot = AttabEntry {
                    cix: cix as u16,
                    is_new: true,
                    atom_id,
                };
            }
            if let Some(tix_slot) = self.tix_by_cix.get_mut(cix) {
                *tix_slot = tix;
            }
            self.len += 1;
            self.pending_new_atom_bytes = self.pending_new_atom_bytes.saturating_add(utf8_len);
            Some(tix)
        } else {
            self.collisions += 1;
            None
        }
    }

    fn serialize_cache_section(
        &self,
        atoms: &AtomTable,
        out: &mut Vec<u8>,
    ) -> Result<(), EtfEncodeErr> {
        let n = self.len;
        out.push(n as u8);
        if n == 0 {
            return Ok(());
        }
        let flag_bytes = (n / 2) + 1;
        let mut flags = [0u8; (MAX_ATOM_CACHE_ENTRIES_PER_MSG / 2) + 1];
        for (tix, entry) in self.entries.iter().take(n).enumerate() {
            let mut nibble = ((entry.cix >> 8) as u8) & 0x07;
            if entry.is_new {
                nibble |= 0x08;
            }
            let byte_idx = tix / 2;
            let bit_shift = (tix & 1) * 4;
            if let Some(slot) = flags.get_mut(byte_idx) {
                *slot |= nibble << bit_shift;
            }
        }
        if self.long_atoms {
            let long_byte_idx = n / 2;
            let long_bit_shift = (n & 1) * 4;
            if let Some(slot) = flags.get_mut(long_byte_idx) {
                *slot |= 0x01 << long_bit_shift;
            }
        }
        if let Some(fslice) = flags.get(..flag_bytes) {
            out.extend_from_slice(fslice);
        }
        for entry in self.entries.iter().take(n) {
            out.push((entry.cix & 0xFF) as u8);
            if entry.is_new {
                let text = atoms
                    .resolve(entry.atom_id)
                    .ok_or(EtfEncodeErr::UnknownAtom(entry.atom_id))?;
                let bytes = text.as_bytes();
                if self.long_atoms {
                    let len16 =
                        u16::try_from(bytes.len()).map_err(|_| EtfEncodeErr::SystemLimit)?;
                    out.extend_from_slice(&len16.to_be_bytes());
                } else {
                    let len8 = u8::try_from(bytes.len()).map_err(|_| EtfEncodeErr::SystemLimit)?;
                    out.push(len8);
                }
                out.extend_from_slice(bytes);
            }
        }
        Ok(())
    }
}

/// 2048-slot per-connection inbound atom cache (`InAtomCache`).
pub struct InAtomCache {
    slots: Box<[u32; ATOM_CACHE_SIZE]>,
    pub hits: u64,
    pub misses: u64,
}

impl Default for InAtomCache {
    fn default() -> Self {
        Self::new()
    }
}

impl InAtomCache {
    pub fn new() -> Self {
        Self {
            slots: Box::new([EMPTY_ATOM_SLOT; ATOM_CACHE_SIZE]),
            hits: 0,
            misses: 0,
        }
    }

    pub fn occupied_count(&self) -> usize {
        self.slots.iter().filter(|&&v| v != EMPTY_ATOM_SLOT).count()
    }
}

/// Parses the OTP `DIST_HEADER` / `DIST_FRAG_HEADER` atom cache table starting at `NumberOfAtomCacheRefs`.
/// Cache slots and statistics advance in wire order. Discard the connection's
/// cache on error, since it can contain updates from a rejected header.
pub fn decode_dist_atom_cache_section(
    bytes: &[u8],
    atoms: &AtomTable,
    in_cache: &mut InAtomCache,
    safe: bool,
) -> Result<(Vec<u32>, usize), EtfDecodeErr> {
    let mut r = WireReader::new(bytes);
    let n = usize::from(r.read_u8()?);
    if n == 0 {
        return Ok((Vec::new(), r.pos));
    }
    let flag_bytes = (n / 2) + 1;
    let flags = r.read_slice(flag_bytes)?;
    let long_byte_idx = n / 2;
    let long_bit_shift = (n & 1) * 4;
    let long_flag_byte = *flags.get(long_byte_idx).ok_or(EtfDecodeErr::BadFraming)?;
    let long_atoms = ((long_flag_byte >> long_bit_shift) & 0x01) != 0;

    let mut seen_new = [0u64; ATOM_CACHE_SIZE / 64];
    let mut attab = Vec::with_capacity(n);

    for tix in 0..n {
        let byte_idx = tix / 2;
        let bit_shift = (tix & 1) * 4;
        let fbyte = *flags.get(byte_idx).ok_or(EtfDecodeErr::BadFraming)?;
        let nibble = (fbyte >> bit_shift) & 0x0F;
        let is_new = (nibble & 0x08) != 0;
        let upper_cix = u16::from(nibble & 0x07);
        let lower_cix = u16::from(r.read_u8()?);
        let cix = (upper_cix << 8) | lower_cix;
        if (cix as usize) >= ATOM_CACHE_SIZE {
            return Err(EtfDecodeErr::BadFraming);
        }

        if is_new {
            let w_idx = (cix as usize) / 64;
            let bit = 1u64 << ((cix as usize) % 64);
            if let Some(word) = seen_new.get_mut(w_idx) {
                if (*word & bit) != 0 {
                    return Err(EtfDecodeErr::BadFraming);
                }
                *word |= bit;
            }
            let atom_len = if long_atoms {
                usize::from(r.read_u16_be()?)
            } else {
                usize::from(r.read_u8()?)
            };
            let raw = r.read_slice(atom_len)?;
            let s = validate_utf8_atom_str(raw)?;
            let atom_id = if safe {
                atoms.lookup(s).ok_or(EtfDecodeErr::BadArg)?
            } else {
                atoms.try_intern(s).map_err(|_| EtfDecodeErr::SystemLimit)?
            };
            if let Some(slot) = in_cache.slots.get_mut(cix as usize) {
                *slot = atom_id;
            }
            in_cache.misses += 1;
            attab.push(atom_id);
        } else {
            let cached = in_cache
                .slots
                .get(cix as usize)
                .copied()
                .unwrap_or(EMPTY_ATOM_SLOT);
            if cached == EMPTY_ATOM_SLOT {
                return Err(EtfDecodeErr::UnknownCacheSlot(cix));
            }
            in_cache.hits += 1;
            attab.push(cached);
        }
    }

    Ok((attab, r.pos))
}

// ============================================================================
// `DFLAG_FRAGMENTS` `FragmentFramer` & `FragmentReassembler`
// ============================================================================

/// Encodes Erlang distribution terms and splits the encoded body into frames.
pub struct FragmentFramer {
    pub out_cache: OutAtomCache,
    pub next_seq_id: u64,
    /// Target frame payload size, including headers. The first fragment can
    /// exceed it to keep the complete control term together.
    pub fragment_size: usize,
    /// Resolves local closures to `NEW_FUN_EXT` metadata; without it a local fun in a
    /// control message or payload is unencodable.
    pub local_funs: Option<SharedLocalFunResolver>,
    scratch: AttabScratch,
}

impl Default for FragmentFramer {
    fn default() -> Self {
        Self::new()
    }
}

impl FragmentFramer {
    pub fn new() -> Self {
        Self::with_fragment_size(DIST_FRAGMENT_SIZE)
    }

    pub fn with_fragment_size(fragment_size: usize) -> Self {
        Self {
            out_cache: OutAtomCache::new(),
            next_seq_id: 1,
            fragment_size: fragment_size.max(256),
            local_funs: None,
            scratch: AttabScratch::new(),
        }
    }

    #[inline(always)]
    pub const fn encode_heartbeat_tick() -> [u8; 4] {
        [0, 0, 0, 0]
    }

    /// Encodes `ctrl` (+ optional `payload`) in a single pass with `OutAtomCache`, returning
    /// either 1 `'D'` (`DIST_HEADER`) frame or `N` `'E'`/`'F'` (`DIST_FRAG_HEADER`/`CONT`) frames.
    pub fn encode_dist_frames(
        &mut self,
        src: &impl RawWordSource,
        ctrl: RawWord,
        payload: Option<RawWord>,
        ctx: EtfContext<'_>,
        opts: EtfEncodeOpts,
    ) -> Result<Vec<Vec<u8>>, EtfEncodeErr> {
        self.scratch.reset();
        let cache_hdr_target = (self.fragment_size / 2).max(64);
        let mut body = Vec::with_capacity(128);

        let dc = DistCacheEncoder {
            out_cache: &self.out_cache,
            scratch: &mut self.scratch,
            cache_hdr_target,
        };
        let local_funs = self.local_funs.clone();
        let resolve_fun = local_funs.as_deref().map(|f| f as &dyn LocalFunEncoder);
        encode_term_body_with_cache(src, ctrl, ctx, opts, Some(dc), resolve_fun, &mut body)?;
        let ctrl_len = body.len();
        if let Some(pay) = payload {
            let dc2 = DistCacheEncoder {
                out_cache: &self.out_cache,
                scratch: &mut self.scratch,
                cache_hdr_target,
            };
            encode_term_body_with_cache(src, pay, ctx, opts, Some(dc2), resolve_fun, &mut body)?;
        }

        let mut cache_hdr = Vec::with_capacity(self.scratch.staged_cache_hdr_bytes());
        self.scratch
            .serialize_cache_section(ctx.atoms, &mut cache_hdr)?;

        let unfrag_len = 2usize
            .saturating_add(cache_hdr.len())
            .saturating_add(body.len());
        if unfrag_len <= self.fragment_size {
            u32::try_from(unfrag_len).map_err(|_| EtfEncodeErr::SystemLimit)?;
            let mut frame = Vec::with_capacity(unfrag_len);
            frame.push(ETF_VERSION_MAGIC);
            frame.push(DIST_HEADER_TAG);
            frame.extend_from_slice(&cache_hdr);
            frame.extend_from_slice(&body);
            self.out_cache.commit(&self.scratch);
            return Ok(vec![frame]);
        }

        let seq_id = self.next_seq_id;

        let first_body_cap = self
            .fragment_size
            .saturating_sub(DIST_FRAG_HDR_OVERHEAD.saturating_add(cache_hdr.len()))
            .max(ctrl_len)
            .max(1);
        let cont_body_cap = self
            .fragment_size
            .saturating_sub(DIST_FRAG_HDR_OVERHEAD)
            .max(1);

        let first_split = body.len().min(first_body_cap);
        let (first_body, rest_body) = body
            .split_at_checked(first_split)
            .ok_or(EtfEncodeErr::BadTerm)?;
        let first_len = DIST_FRAG_HDR_OVERHEAD + cache_hdr.len() + first_body.len();
        u32::try_from(first_len).map_err(|_| EtfEncodeErr::SystemLimit)?;
        if !rest_body.is_empty() {
            let max_cont_len = DIST_FRAG_HDR_OVERHEAD + cont_body_cap.min(rest_body.len());
            u32::try_from(max_cont_len).map_err(|_| EtfEncodeErr::SystemLimit)?;
        }
        let cont_count = rest_body.chunks(cont_body_cap).len();
        let total_frags = 1u64.saturating_add(cont_count as u64);

        let mut frames = Vec::with_capacity(1 + cont_count);

        let mut first_frame = Vec::with_capacity(first_len);
        first_frame.push(ETF_VERSION_MAGIC);
        first_frame.push(DIST_FRAG_HEADER_TAG);
        first_frame.extend_from_slice(&seq_id.to_be_bytes());
        first_frame.extend_from_slice(&total_frags.to_be_bytes());
        first_frame.extend_from_slice(&cache_hdr);
        first_frame.extend_from_slice(first_body);
        frames.push(first_frame);

        let mut frag_id = total_frags.saturating_sub(1);
        for chunk in rest_body.chunks(cont_body_cap) {
            let mut cont_frame = Vec::with_capacity(DIST_FRAG_HDR_OVERHEAD + chunk.len());
            cont_frame.push(ETF_VERSION_MAGIC);
            cont_frame.push(DIST_FRAG_CONT_TAG);
            cont_frame.extend_from_slice(&seq_id.to_be_bytes());
            cont_frame.extend_from_slice(&frag_id.to_be_bytes());
            cont_frame.extend_from_slice(chunk);
            frames.push(cont_frame);
            frag_id = frag_id.saturating_sub(1);
        }

        self.next_seq_id = seq_id.wrapping_add(1).max(1);
        self.out_cache.commit(&self.scratch);
        Ok(frames)
    }

    /// Encodes `ctrl` (+ optional `payload`) as length-prefixed (`u32 BE`) wire frames.
    pub fn encode_dist_wire_stream(
        &mut self,
        src: &impl RawWordSource,
        ctrl: RawWord,
        payload: Option<RawWord>,
        ctx: EtfContext<'_>,
        opts: EtfEncodeOpts,
    ) -> Result<Vec<u8>, EtfEncodeErr> {
        let frames = self.encode_dist_frames(src, ctrl, payload, ctx, opts)?;
        let total: usize = frames.iter().map(|f| 4 + f.len()).sum();
        let mut wire = Vec::with_capacity(total);
        for frame in frames {
            let len32 = frame.len() as u32; // Admitted before send state is committed.
            wire.extend_from_slice(&len32.to_be_bytes());
            wire.extend_from_slice(&frame);
        }
        Ok(wire)
    }
}

/// One complete distribution message: the connection's atom cache attachment
/// for its header and the message body that follows it. Every `attab` entry
/// is an atom id of the decoding context's atom table, as
/// [`decode_dist_atom_cache_section`] builds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedDistFrame {
    pub attab: Vec<u32>,
    pub body: Vec<u8>,
}

impl CompletedDistFrame {
    pub fn decode_to_detached(
        &self,
        has_payload: bool,
        ctx: EtfContext<'_>,
        opts: EtfDecodeOpts,
    ) -> Result<(DetachedEtfSlab, RawWord, Option<RawWord>), EtfDecodeErr> {
        decode_dist_body_to_detached(&self.body, &self.attab, has_payload, ctx, opts, None)
    }

    pub fn decode_to_heap(
        &self,
        has_payload: bool,
        heap: &mut HeapMut<'_>,
        ctx: EtfContext<'_>,
        opts: EtfDecodeOpts,
    ) -> Result<(RawWord, Option<RawWord>), EtfDecodeErr> {
        decode_dist_body_to_heap(&self.body, &self.attab, has_payload, heap, ctx, opts, None)
    }
}

struct InFlightFrag {
    expected_frag_id: u64,
    attab: Vec<u32>,
    body: Vec<u8>,
}

/// Buffers interleaved fragmented messages and maintains the connection's atom cache.
///
/// An error is terminal for the connection. Discard the reassembler, including
/// its cache and in-flight fragments, before decoding a new connection.
pub struct FragmentReassembler {
    pub in_cache: InAtomCache,
    in_flight: HashMap<u64, InFlightFrag>,
    pub max_inflight_streams: usize,
    /// Maximum received body bytes per reassembled message. The length-prefixed
    /// stream helper also applies it to each frame payload, including headers.
    /// A buffered stream can reserve storage ahead of its received bytes.
    pub max_message_bytes: usize,
    pub ticks_received: u64,
}

impl Default for FragmentReassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl FragmentReassembler {
    pub fn new() -> Self {
        Self {
            in_cache: InAtomCache::new(),
            in_flight: HashMap::new(),
            max_inflight_streams: DEFAULT_MAX_INFLIGHT_FRAG_STREAMS,
            max_message_bytes: MAX_ETF_BYTES,
            ticks_received: 0,
        }
    }

    pub fn inflight_count(&self) -> usize {
        self.in_flight.len()
    }

    /// Feeds one complete frame body (stripped of the 4-byte BE length prefix).
    pub fn push_frame(
        &mut self,
        frame_body: &[u8],
        atoms: &AtomTable,
        safe: bool,
    ) -> Result<Option<CompletedDistFrame>, EtfDecodeErr> {
        let Some((&[ver, tag], rest)) = frame_body.split_first_chunk::<2>() else {
            return Err(EtfDecodeErr::Truncated);
        };
        if ver != ETF_VERSION_MAGIC {
            return Err(EtfDecodeErr::InvalidVersion(ver));
        }
        match tag {
            DIST_HEADER_TAG => {
                let (attab, hdr_used) =
                    decode_dist_atom_cache_section(rest, atoms, &mut self.in_cache, safe)?;
                let body_slice = rest.get(hdr_used..).ok_or(EtfDecodeErr::BadFraming)?;
                if body_slice.len() > self.max_message_bytes {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                Ok(Some(CompletedDistFrame {
                    attab,
                    body: body_slice.to_vec(),
                }))
            }
            DIST_FRAG_HEADER_TAG => {
                let Some((hdr_bytes, after_frag)) = rest.split_first_chunk::<16>() else {
                    return Err(EtfDecodeErr::Truncated);
                };
                let (seq_b, frag_b) = hdr_bytes
                    .split_first_chunk::<8>()
                    .ok_or(EtfDecodeErr::Truncated)?;
                let (frag_arr, _) = frag_b
                    .split_first_chunk::<8>()
                    .ok_or(EtfDecodeErr::Truncated)?;
                let seq_id = u64::from_be_bytes(*seq_b);
                let frag_id = u64::from_be_bytes(*frag_arr);
                if frag_id == 0 || self.in_flight.contains_key(&seq_id) {
                    return Err(EtfDecodeErr::BadFraming);
                }
                if frag_id > 1 && self.in_flight.len() >= self.max_inflight_streams {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                let (attab, hdr_used) =
                    decode_dist_atom_cache_section(after_frag, atoms, &mut self.in_cache, safe)?;
                let chunk = after_frag.get(hdr_used..).ok_or(EtfDecodeErr::BadFraming)?;
                if chunk.len() > self.max_message_bytes {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                if frag_id == 1 {
                    return Ok(Some(CompletedDistFrame {
                        attab,
                        body: chunk.to_vec(),
                    }));
                }
                let est_frags = usize::try_from(frag_id).unwrap_or(usize::MAX).min(256);
                let est_cap = est_frags
                    .saturating_mul(DIST_FRAGMENT_SIZE)
                    .min(self.max_message_bytes)
                    .max(chunk.len());
                let mut body = Vec::with_capacity(est_cap);
                body.extend_from_slice(chunk);
                self.in_flight.insert(
                    seq_id,
                    InFlightFrag {
                        expected_frag_id: frag_id - 1,
                        attab,
                        body,
                    },
                );
                Ok(None)
            }
            DIST_FRAG_CONT_TAG => {
                let Some((hdr_bytes, chunk)) = rest.split_first_chunk::<16>() else {
                    return Err(EtfDecodeErr::Truncated);
                };
                let (seq_b, frag_b) = hdr_bytes
                    .split_first_chunk::<8>()
                    .ok_or(EtfDecodeErr::Truncated)?;
                let (frag_arr, _) = frag_b
                    .split_first_chunk::<8>()
                    .ok_or(EtfDecodeErr::Truncated)?;
                let seq_id = u64::from_be_bytes(*seq_b);
                let frag_id = u64::from_be_bytes(*frag_arr);
                let Some(entry) = self.in_flight.get_mut(&seq_id) else {
                    return Err(EtfDecodeErr::BadFraming);
                };
                if frag_id == 0 || frag_id != entry.expected_frag_id {
                    self.in_flight.remove(&seq_id);
                    return Err(EtfDecodeErr::BadFraming);
                }
                let new_len = entry.body.len().saturating_add(chunk.len());
                if new_len > self.max_message_bytes {
                    self.in_flight.remove(&seq_id);
                    return Err(EtfDecodeErr::SystemLimit);
                }
                entry.body.extend_from_slice(chunk);
                if frag_id == 1 {
                    let done = self
                        .in_flight
                        .remove(&seq_id)
                        .ok_or(EtfDecodeErr::BadFraming)?;
                    Ok(Some(CompletedDistFrame {
                        attab: done.attab,
                        body: done.body,
                    }))
                } else {
                    entry.expected_frag_id = frag_id - 1;
                    Ok(None)
                }
            }
            _ => Err(EtfDecodeErr::BadFraming),
        }
    }

    /// Consumes as many complete length-prefixed (`u32 BE`) frames as available from `stream`,
    /// counting `0`-length keepalive ticks and returning `(completed_messages, bytes_consumed)`.
    /// Keep any suffix beyond `bytes_consumed` for the next call. On error,
    /// completed messages from this call are dropped and the connection must close.
    pub fn feed_length_prefixed_stream(
        &mut self,
        stream: &[u8],
        atoms: &AtomTable,
        safe: bool,
    ) -> Result<(Vec<CompletedDistFrame>, usize), EtfDecodeErr> {
        let mut completed = Vec::new();
        let mut pos = 0usize;
        while let Some(rest) = stream.get(pos..) {
            let Some((len_bytes, after_len)) = rest.split_first_chunk::<4>() else {
                break;
            };
            let len = u32::from_be_bytes(*len_bytes) as usize;
            if len > self.max_message_bytes {
                return Err(EtfDecodeErr::SystemLimit);
            }
            if len == 0 {
                self.ticks_received += 1;
                pos += 4;
                continue;
            }
            let Some((frame_body, _)) = after_len.split_at_checked(len) else {
                break;
            };
            if let Some(msg) = self.push_frame(frame_body, atoms, safe)? {
                completed.push(msg);
            }
            pos += 4 + len;
        }
        Ok((completed, pos))
    }
}

#[cfg(test)]
mod wire_decode_tests {
    use super::*;

    #[test]
    fn local_ref_equality_uses_all_three_wire_numbers() {
        let atoms = AtomTable::new();
        let nodes = NodeIdentityTable::new();
        let local = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let mut owner = crate::RegionOwner::with_capacity(64, 0);
        owner
            .with_heap_mut(|heap| {
                let mut decode = |third: u32| {
                    let mut wire = b"\x83\x5a\x00\x03\x77\x0dnonode@nohost".to_vec();
                    for number in [0, 17, 23, third] {
                        wire.extend_from_slice(&number.to_be_bytes());
                    }
                    decode_etf_v131_to_heap(
                        &wire,
                        heap,
                        &atoms,
                        &nodes,
                        &local,
                        None,
                        EtfDecodeOpts::default(),
                    )
                    .unwrap()
                    .root
                };
                let low = decode(0);
                let high = decode(1 << 14);
                let high_again = decode(1 << 14);
                assert!(crate::compare::beam_eq_exact_in_heap(
                    heap, high, high_again
                ));
                assert!(!crate::compare::beam_eq_exact_in_heap(heap, low, high));
                assert!(!etf_term_eq_exact(heap, low, high));
                assert_eq!(
                    crate::compare::beam_cmp_in_heap(heap, low, high, true),
                    Ordering::Less
                );
            })
            .unwrap();
    }

    #[test]
    fn legacy_remote_ref_keeps_its_single_wire_number() {
        let atoms = AtomTable::new();
        let nodes = NodeIdentityTable::new();
        let local = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let mut owner = crate::RegionOwner::with_capacity(64, 0);
        owner
            .with_heap_mut(|heap| {
                let root = decode_etf_v131_to_heap(
                    b"\x83\x65\x77\x08remote@x\x00\x00\x00\x11\x01",
                    heap,
                    &atoms,
                    &nodes,
                    &local,
                    None,
                    EtfDecodeOpts::default(),
                )
                .unwrap()
                .root;
                let encoded =
                    encode_etf_v131(heap, root, &atoms, &nodes, &local, EtfEncodeOpts::default())
                        .unwrap();
                assert_eq!(
                    encoded,
                    b"\x83\x5a\x00\x01\x77\x08remote@x\x00\x00\x00\x01\x00\x00\x00\x11",
                );
                assert!(matches!(
                    decode_etf_v131_to_heap(
                        b"\x83\x65\x77\x08remote@x\x00\x00\x00\x11\x04",
                        heap,
                        &atoms,
                        &nodes,
                        &local,
                        None,
                        EtfDecodeOpts::default(),
                    ),
                    Err(EtfDecodeErr::BadArg)
                ));
            })
            .unwrap();
    }

    #[test]
    fn typed_local_ref_matches_the_heap_and_wire_encoding_after_collection() {
        use dreamvm_core_word::erly_bridge::erly_ref_to_identity;
        use erly_symbols::{Atom, Ref};

        let atoms = AtomTable::new();
        let nodes = NodeIdentityTable::new();
        let node = Atom::known("nonode@nohost");
        let local = VmIdentity::new(&atoms, node.as_str(), 0);
        let reference = Ref::new(node.clone(), 0, &[17, 23, 0, 68, 1]).unwrap();
        let encoded = erly_ref_to_identity(&nodes, node.as_str(), 0, &reference).unwrap();
        let wire = b"\x83\x5a\x00\x03\x77\x0dnonode@nohost\0\0\0\0\0\0\0\x11\0\0\0\x17\0\0\0\0";
        let mut owner = crate::RegionOwner::with_capacity(64, 0);
        let (mut roots, overflow) = owner
            .with_heap_mut(|heap| {
                let mut arena = HeapMutArena::new(heap, None, None, None);
                let bridge = arena.alloc_boxed_words(encoded.as_words());
                let allocated = arena.alloc_local_ref([17, 23, 0]).unwrap();
                let allocated_words = arena.read_tail(allocated, TAG_BOXED).unwrap();
                assert_eq!(encoded.as_words(), &allocated_words[..2]);
                let decoded = decode_etf_v131_to_heap(
                    wire,
                    heap,
                    &atoms,
                    &nodes,
                    &local,
                    None,
                    EtfDecodeOpts::default(),
                )
                .unwrap()
                .root;
                [bridge, decoded]
            })
            .unwrap();
        owner.collect_full(&mut roots, overflow.as_ref(), false);
        owner
            .with_heap_mut(|heap| {
                assert!(crate::compare::beam_eq_exact_in_heap(
                    heap, roots[0], roots[1]
                ));
                assert!(etf_term_eq_exact(heap, roots[0], roots[1]));
                let encoded = encode_etf_v131(
                    heap,
                    roots[0],
                    &atoms,
                    &nodes,
                    &local,
                    EtfEncodeOpts::default(),
                )
                .unwrap();
                assert_eq!(encoded, wire);
            })
            .unwrap();
    }

    #[test]
    fn float_ext_strings_follow_otp_grammar() {
        assert_eq!(float_ext_value(b"2,5"), Some(2.5));
        assert_eq!(float_ext_value(b"2.5"), Some(2.5));
        assert_eq!(float_ext_value(b"-1.5e-3"), Some(-1.5e-3));
        assert_eq!(float_ext_value(b"1.0e-400"), Some(0.0));
        for rejected in [
            &b" 3.14"[..],
            b"3.14 ",
            b"3e5",
            b"3.",
            b".5",
            b"1.0e999",
            b"1.0e",
            b"",
        ] {
            assert_eq!(float_ext_value(rejected), None, "{rejected:?}");
        }
    }

    #[test]
    fn a_live_cold_handle_reference_decodes_back_to_the_handle() {
        let table = SharedColdResourceTable::new();
        let cold = table.alloc_resource(7u64);
        let id = cold.id();
        let hdr = cold_handle_header(ColdKind::Resource, id.generation);
        let word1 = RawWord(u64::from(id.slot_idx));
        let numbers = local_ref_wire_numbers(hdr.0, word1.0);
        assert_eq!(
            numbers,
            [
                id.slot_idx & 0x3FFFF,
                ((id.slot_idx >> 18) << 8) | ColdKind::Resource as u32,
                0x8000_0000 | id.generation
            ]
        );
        let (decoded_hdr, slot, decoded) = local_ref_words(numbers, Some(&table)).unwrap();
        assert_eq!(decoded_hdr, hdr);
        assert_eq!(slot, word1);
        assert!(decoded.is_some_and(|d| d.same_custody(&cold)));
    }

    #[test]
    fn a_restored_high_bit_generation_round_trips_through_the_wire_numbers() {
        let table = SharedColdResourceTable::new();
        // A restored boot descriptor can carry bit 31 in its slot generation.
        let id = ColdHandleId {
            slot_idx: 0,
            generation: 0x8000_0001,
            kind: ColdKind::MagicRef,
        };
        let cold = table
            .restore_boot_descriptor_at(
                id,
                &crate::cold_resources::BootColdDescriptor::MagicCounters { values: Vec::new() },
            )
            .unwrap();
        let hdr = cold_handle_header(id.kind, id.generation);
        let word1 = RawWord(u64::from(id.slot_idx));
        let numbers = local_ref_wire_numbers(hdr.0, word1.0);
        // Bit 31 of the generation travels in the second number's spare bit 22.
        assert_eq!(
            numbers,
            [
                0,
                u32::from(ColdKind::MagicRef as u8) | 0x0040_0000,
                0x8000_0000 | 1,
            ]
        );
        let (decoded_hdr, slot, decoded) = local_ref_words(numbers, Some(&table)).unwrap();
        assert_eq!(decoded_hdr, hdr);
        assert_eq!(slot, word1);
        assert!(decoded.is_some_and(|d| d.same_custody(&cold)));

        // A low generation keeps the second number's carry bit clear, so its
        // wire bytes are exactly what they were before the bit-31 carry.
        let low = local_ref_wire_numbers(cold_handle_header(id.kind, 1).0, word1.0);
        assert_eq!(low[1] & 0x0040_0000, 0);
        assert_eq!(low[2], 0x8000_0000 | 1);
    }

    #[test]
    fn a_released_or_unresolved_cold_handle_decodes_to_a_plain_reference() {
        let table = SharedColdResourceTable::new();
        let id = table.alloc_resource(7u64).id();
        assert_eq!(
            table.live_count(),
            0,
            "the last custody drop retires the slot"
        );
        let numbers = local_ref_wire_numbers(
            cold_handle_header(ColdKind::Resource, id.generation).0,
            u64::from(id.slot_idx),
        );
        for cold_table in [Some(&table), None] {
            let (hdr, word1, decoded) = local_ref_words(numbers, cold_table).unwrap();
            assert!(decoded.is_none());
            assert_eq!(hdr.0 & HDR_SUBTAG_MASK, HDR_LOCAL_REF);
            // The same three numbers print, compare and re-encode as before.
            assert_eq!(local_ref_wire_numbers(hdr.0, word1.0), numbers);
        }
        // An ordinary local reference keeps its three numbers.
        let (hdr, word1, _) = local_ref_words([1, 2, 3], Some(&table)).unwrap();
        assert_eq!(hdr.0 & HDR_SUBTAG_MASK, HDR_LOCAL_REF);
        assert_eq!(local_ref_wire_numbers(hdr.0, word1.0), [1, 2, 3]);
        // A slot above 18 bits keeps its high part beside the kind.
        let wide = cold_handle_header(ColdKind::Resource, 3);
        let wide_numbers = local_ref_wire_numbers(wide.0, (5 << 18) | 9);
        assert_eq!(
            wide_numbers,
            [9, (5 << 8) | ColdKind::Resource as u32, 0x8000_0003]
        );
        let (hdr, word1, _) = local_ref_words(wide_numbers, None).unwrap();
        assert_eq!(local_ref_wire_numbers(hdr.0, word1.0), wide_numbers);
        // Bit 31 with an unknown kind is not a cold handle.
        let (hdr, _, _) = local_ref_words([1, 7, 0x8000_0003], Some(&table)).unwrap();
        assert_eq!(hdr.0 & HDR_SUBTAG_MASK, HDR_LOCAL_REF);
        // OTP rejects a first number of 2^18 or more in its own node's reference.
        assert!(local_ref_words([1 << 18, 0, 0], Some(&table)).is_none());
    }

    /// `{[1, 2], "ab", <<"xyzw">>, #{0 => 0, ..., 39 => 39}}`: a tuple, list,
    /// string, binary and a 40-pair map for exercising cursor resumption.
    fn mixed_term_v131() -> Vec<u8> {
        let mut b = vec![ETF_VERSION_MAGIC, TAG_SMALL_TUPLE_EXT, 4];
        b.extend([TAG_LIST_EXT, 0, 0, 0, 2, TAG_SMALL_INTEGER_EXT, 1]);
        b.extend([TAG_SMALL_INTEGER_EXT, 2, TAG_NIL_EXT]);
        b.extend([TAG_STRING_EXT, 0, 2, b'a', b'b']);
        b.extend([TAG_BINARY_EXT, 0, 0, 0, 4, b'x', b'y', b'z', b'w']);
        b.extend([TAG_MAP_EXT, 0, 0, 0, 40]);
        for i in 0..40 {
            b.extend([TAG_SMALL_INTEGER_EXT, i, TAG_SMALL_INTEGER_EXT, i]);
        }
        b
    }

    #[test]
    fn a_decode_in_one_unit_slices_builds_the_same_term_and_reports_work() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let ctx = EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &local_id,
            cold_table: None,
        };
        let bytes = mixed_term_v131();
        let (whole, used) = decode_etf_v131_to_detached(
            &bytes,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default(),
        )
        .expect("whole decode");
        assert_eq!(used, bytes.len());

        let mut cursor = EtfDecodeCursor::default();
        let mut slab = DetachedEtfSlab::new();
        let mut slices = 0;
        let used_body = loop {
            slices += 1;
            let limit = cursor.units() + 1;
            match decode_etf_body_slice_to_detached(
                &bytes[1..],
                &mut cursor,
                &mut slab,
                ctx,
                EtfDecodeOpts::default(),
                None,
                None,
                limit,
            )
            .expect("sliced decode")
            {
                DecodeSlice::Done { used, .. } => break used,
                DecodeSlice::Paused => {}
            }
        };
        assert_eq!(1 + used_body, bytes.len());
        assert_eq!(slab.root, whole.root);
        assert_eq!(slab.words, whole.words);
        assert!(cursor.units() > 0);
        assert!(
            slices > 1,
            "one-unit slices must yield across terms: {slices}"
        );
    }

    #[test]
    fn fragment_reassembler_presizes_and_clamps_untrusted_frag_ids() {
        let atoms = AtomTable::with_bootstrap();
        let mut reasm = FragmentReassembler::new();

        // A 4-fragment header requests capacity ahead of the first body chunk.
        let mut hdr4 = vec![ETF_VERSION_MAGIC, DIST_FRAG_HEADER_TAG];
        hdr4.extend_from_slice(&1u64.to_be_bytes());
        hdr4.extend_from_slice(&4u64.to_be_bytes());
        hdr4.push(0); // 0 atom cache entries
        hdr4.extend_from_slice(&[0xAAu8; 64]);
        assert!(reasm.push_frame(&hdr4, &atoms, false).unwrap().is_none());
        let cap4 = reasm.in_flight.get(&1).unwrap().body.capacity();
        assert!(cap4 >= 4 * DIST_FRAGMENT_SIZE);

        // The message cap bounds the reserve requested for a large fragment ID.
        reasm.max_message_bytes = 512 * 1024;
        let mut hdr_huge = vec![ETF_VERSION_MAGIC, DIST_FRAG_HEADER_TAG];
        hdr_huge.extend_from_slice(&2u64.to_be_bytes());
        hdr_huge.extend_from_slice(&u64::MAX.to_be_bytes());
        hdr_huge.push(0);
        hdr_huge.extend_from_slice(&[0xBBu8; 16]);
        assert!(
            reasm
                .push_frame(&hdr_huge, &atoms, false)
                .unwrap()
                .is_none()
        );
        let cap_huge = reasm.in_flight.get(&2).unwrap().body.capacity();
        assert_eq!(cap_huge, reasm.max_message_bytes);
    }

    #[test]
    fn failed_append_preserves_existing_etf_output() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let mut slab = DetachedEtfSlab::new();
        let term = slab.alloc_obj(
            TAG_TUPLE,
            &[
                RawWord::tuple_header(2),
                RawWord::small(7),
                RawWord::atom(u32::MAX),
            ],
        );
        let mut out = vec![ETF_VERSION_MAGIC, TAG_NIL_EXT];
        assert_eq!(
            encode_etf_v131_into(
                &slab.as_turn_read(),
                term,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default(),
                &mut out,
            ),
            Err(EtfEncodeErr::UnknownAtom(u32::MAX))
        );
        assert_eq!(out, [ETF_VERSION_MAGIC, TAG_NIL_EXT]);
    }

    #[test]
    fn wire_fun_key_order_uses_environment_and_requires_full_uniq() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let module = atoms.intern("wire_fun");
        let mut slab = DetachedEtfSlab::new();
        let mut arena = DetachedSlabArena {
            slab: &mut slab,
            pending_bins: None,
            local_funs: None,
            cold_table: None,
            exports: None,
        };
        let a = arena.alloc_wire_fun(
            module,
            1,
            0,
            1,
            2,
            &[0; 16],
            RawWord::local_pid(0, 0, 2),
            &[RawWord::small(1)],
        );
        let b = arena.alloc_wire_fun(
            module,
            1,
            0,
            1,
            2,
            &[0; 16],
            RawWord::local_pid(0, 0, 1),
            &[RawWord::small(2)],
        );
        assert_eq!(etf_map_key_cmp(&arena, Some(&atoms), a, b), Ordering::Less);
        let uniq = slab.words[a.ptr_index() + 4];
        let partial = slab.alloc_obj(
            TAG_BOXED,
            &[RawWord::sub_bin_header(7, 0), uniq, RawWord(0), RawWord(15)],
        );
        slab.words[a.ptr_index() + 4] = partial;
        assert_eq!(
            encode_etf_v131(
                &slab.as_turn_read(),
                a,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default()
            ),
            Err(EtfEncodeErr::BadTerm)
        );
    }

    #[test]
    fn record_fields_obey_pending_slot_limit_before_interning() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let wire = b"\x83\x43\0\0\0\x01\0w\x02m1w\x02r1w\x09new_fielda\x01";
        let result = decode_etf_v131_to_detached(
            wire,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts {
                max_containers: 0,
                ..EtfDecodeOpts::default()
            },
        );
        assert_eq!(result.err(), Some(EtfDecodeErr::SystemLimit));
        assert_eq!(atoms.lookup("new_field"), None);
    }

    #[test]
    fn failed_decode_releases_binary_backing_and_cold_custody() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let opts = EtfDecodeOpts::default();
        let cold_table = SharedColdResourceTable::new();
        let cold = cold_table.alloc_resource(7u64);
        let id = cold.id();
        let numbers = local_ref_wire_numbers(
            cold_handle_header(id.kind, id.generation).0,
            u64::from(id.slot_idx),
        );
        let mut binary = vec![ETF_VERSION_MAGIC, TAG_BINARY_EXT];
        let size = ON_HEAP_BIN_LIMIT + 1;
        binary.extend((size as u32).to_be_bytes());
        binary.extend(vec![7; size]);
        let mut incomplete = vec![ETF_VERSION_MAGIC, TAG_SMALL_TUPLE_EXT, 3];
        incomplete.extend(&binary[1..]);
        incomplete.extend([TAG_NEWER_REFERENCE_EXT, 0, 3]);
        encode_atom_utf8_inline(local_id.node_name.as_bytes(), &mut incomplete).unwrap();
        incomplete.extend(local_id.creation.to_be_bytes());
        for number in numbers {
            incomplete.extend(number.to_be_bytes());
        }
        incomplete.push(TAG_SMALL_INTEGER_EXT);

        let mut owner = crate::RegionOwner::with_capacity(4, 16);
        owner
            .with_heap_mut(|heap| {
                decode_etf_v131_to_heap(&binary, heap, &atoms, &nodes, &local_id, None, opts)
                    .unwrap();
                let before = heap.bins.live_binary_infos();
                assert_eq!(
                    decode_etf_v131_to_heap(
                        &incomplete,
                        heap,
                        &atoms,
                        &nodes,
                        &local_id,
                        Some(&cold_table),
                        opts
                    ),
                    Err(EtfDecodeErr::Truncated),
                );
                assert_eq!(heap.bins.live_binary_infos(), before);
                assert!(heap.cold.is_empty());
            })
            .unwrap();
    }

    #[test]
    fn failed_decode_into_existing_slab_releases_binary_backing() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let opts = EtfDecodeOpts::default();
        let mut binary = vec![ETF_VERSION_MAGIC, TAG_BINARY_EXT];
        let size = ON_HEAP_BIN_LIMIT + 1;
        binary.extend((size as u32).to_be_bytes());
        binary.extend(vec![7; size]);
        let mut incomplete = vec![ETF_VERSION_MAGIC, TAG_SMALL_TUPLE_EXT, 2];
        incomplete.extend(&binary[1..]);
        incomplete.push(TAG_SMALL_INTEGER_EXT);

        let (mut slab, _) =
            decode_etf_v131_to_detached(&binary, &atoms, &nodes, &local_id, None, opts).unwrap();
        let before = slab.bins.live_binary_infos();
        assert_eq!(
            decode_etf_v131_to_detached_into(
                &incomplete,
                &mut slab,
                &atoms,
                &nodes,
                &local_id,
                None,
                opts
            ),
            Err(EtfDecodeErr::Truncated),
        );
        assert_eq!(slab.bins.live_binary_infos(), before);
    }

    #[test]
    fn copied_slab_keeps_custody_after_the_source_drops() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let table = SharedColdResourceTable::new();
        let cold = table.alloc_resource(7u64);
        let id = cold.id();
        let mut slab = DetachedEtfSlab::new();
        let handle = slab.alloc_obj(
            TAG_BOXED,
            &[
                cold_handle_header(ColdKind::Resource, id.generation),
                RawWord(u64::from(id.slot_idx)),
            ],
        );
        slab.root = slab.alloc_obj(TAG_TUPLE, &[RawWord::tuple_header(1), handle]);
        slab.cold_refs.push(cold);
        let mut owner = crate::RegionOwner::with_capacity(32, 16);
        owner
            .with_heap_mut(|heap| {
                let copied = slab.copy_root_to_heap(heap);
                drop(slab);
                assert_eq!(table.live_count(), 1);
                let encoded = encode_etf_v131(
                    heap,
                    copied,
                    &atoms,
                    &nodes,
                    &local_id,
                    EtfEncodeOpts::default(),
                )
                .unwrap();
                assert_eq!(encoded[3], TAG_NEWER_REFERENCE_EXT);
            })
            .unwrap();
        drop(owner);
        assert_eq!(table.live_count(), 0);
    }

    #[test]
    fn bit_binary_charges_for_copy_and_clears_unused_bits() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let ctx = EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &local_id,
            cold_table: None,
        };
        for len in [8, ON_HEAP_BIN_LIMIT + 1] {
            for tail_bits in [3, 8] {
                let mut body = vec![TAG_BIT_BINARY_EXT];
                body.extend((len as u32).to_be_bytes());
                body.push(tail_bits);
                body.extend(vec![255; len]);
                let mut cursor = EtfDecodeCursor::default();
                let mut slab = DetachedEtfSlab::new();
                let DecodeSlice::Done { root, used } = decode_etf_body_slice_to_detached(
                    &body,
                    &mut cursor,
                    &mut slab,
                    ctx,
                    EtfDecodeOpts::default(),
                    None,
                    None,
                    u64::MAX,
                )
                .unwrap() else {
                    panic!("complete term")
                };
                assert_eq!(used, body.len());
                assert_eq!(
                    cursor.units(),
                    2 + len as u64 / ETF_DECODE_COPY_BYTES_PER_UNIT
                );
                let read = slab.as_turn_read();
                let (bytes, bits) = read_bitstring(&read, root).unwrap();
                assert_eq!(bits, (len - 1) * 8 + usize::from(tail_bits));
                assert_eq!(bytes[len - 1], 255 << (8 - tail_bits));
            }
        }
    }
}
