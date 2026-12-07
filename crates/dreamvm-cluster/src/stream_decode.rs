//! Zero-AST, chunk-resumable distribution inbound decoder (`EtfStreamDecoder` + `StreamFragTable`).
//!
//! Streams unfragmented `'D'` (`DIST_HEADER`) and multi-fragment `'E'`/`'F'`
//! (`DIST_FRAG_HEADER` / `DIST_FRAG_CONT`) frames incrementally per wire slice directly
//! into `SPACE_DETACHED` [`DetachedEtfSlab`] without intermediate `FragmentBuffer::body: Vec<u8>`
//! reassembly or `erly_etf::Term` AST materialization:
//! - Updates [`InAtomCache`] immediately upon `'E'` arrival (`attab: [u32; 255]` `O(1)` lookup),
//!   making newly cached atoms visible to interleaved Lane 1 `'D'` frames.
//! - Streams `> 64 B` `BINARY_EXT` / `BIT_BINARY_EXT` slices directly into a single
//!   `OriginAlloc<Binary>`-tracked [`TrackedBinVec`] -> `Arc<TrackedBinBox>` (`0` double buffering).
//! - Supports `discard_only` early-drop pre-filtering after control-tuple decode (e.g. `DOP_REG_SEND`
//!   targeting an unknown or unregistered name, or stale-incarnation local PIDs), validating wire
//!   ETF framing with a bounded container stack and without retaining payload words or binaries.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT;
use dreamvm_core_heap::compare::{beam_cmp, beam_eq_exact};
use dreamvm_core_heap::etf_wire::{
    DEFAULT_MAX_INFLIGHT_FRAG_STREAMS, DIST_FRAG_CONT_TAG, DIST_FRAG_HEADER_TAG, DIST_HEADER_TAG,
    DetachedEtfSlab, ETF_VERSION_MAGIC, EXT_KIND_PID, EXT_KIND_PORT, EXT_KIND_REF,
    EXT_REF_NODE_SLOT_MASK, EtfContext, EtfDecodeErr, EtfDecodeOpts, ExportEntries, InAtomCache,
    MAX_ATOM_CACHE_ENTRIES_PER_MSG, MAX_ATOM_CHARACTERS, MAX_BIGINT_BYTES, MAX_ETF_BYTES,
    MAX_ETF_CONTAINERS, MAX_REF_IDS, TAG_ATOM_CACHE_REF, TAG_ATOM_EXT, TAG_ATOM_UTF8_EXT,
    TAG_BINARY_EXT, TAG_BIT_BINARY_EXT, TAG_EXPORT_EXT, TAG_FLOAT_EXT, TAG_INTEGER_EXT,
    TAG_LARGE_BIG_EXT, TAG_LARGE_TUPLE_EXT, TAG_LIST_EXT, TAG_MAP_EXT, TAG_NEW_FLOAT_EXT,
    TAG_NEW_FUN_EXT, TAG_NEW_PID_EXT, TAG_NEW_PORT_EXT, TAG_NEW_REFERENCE_EXT,
    TAG_NEWER_REFERENCE_EXT, TAG_NIL_EXT, TAG_PID_EXT, TAG_PORT_EXT, TAG_RECORD_EXT,
    TAG_REFERENCE_EXT, TAG_SMALL_ATOM_EXT, TAG_SMALL_ATOM_UTF8_EXT, TAG_SMALL_BIG_EXT,
    TAG_SMALL_INTEGER_EXT, TAG_SMALL_TUPLE_EXT, TAG_STRING_EXT, TAG_V4_PORT_EXT, VmIdentity,
    decode_dist_atom_cache_section,
};
use dreamvm_core_heap::flatmap::MAX_FLATMAP_ARITY;
use dreamvm_core_heap::hamt::{
    champ_collision_header, champ_collision_meta_word, champ_header, champ_meta_word,
    dream_map_hash64,
};
use dreamvm_core_heap::region::{
    TrackedBinBox, TrackedBinVec, alloc_tracked_bin_vec, compute_flatmap_flags,
    pack_bytes_le_into_proc_vec,
};
use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_WIRE_FUN, FLATMAP_FLAG_ALL_ATOMS,
    FLATMAP_FLAG_SORTED_CANON, HeaderSubtag, HeaderWord, MAX_REFERENCE, NodeIdentityTable,
    NodeSlot, RawWord, SMALL_MAX, SMALL_MIN, SPACE_DETACHED, TAG_BOXED, TAG_CONS, TAG_TUPLE,
    local_ref_from_numbers,
};

const MAX_INTERNAL_PID_NUMBER: u32 = (1 << 28) - 1;
const MAX_INTERNAL_PORT_NUMBER: u64 = (1 << 60) - 1;
const INITIAL_REFC_RESERVE_CAP: usize = 256 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExpectedConstraint {
    None,
    AtomOnly,
    Int32Only,
    PidOnly,
}

#[derive(Clone, Copy)]
enum FixedTailKind {
    Pid {
        node_atom_id: u32,
        is_new_pid: bool,
    },
    Port {
        node_atom_id: u32,
        tag: u8,
    },
    NewRef {
        node_atom_id: u32,
        is_newer: bool,
        id_count: u8,
    },
    OldRef {
        node_atom_id: u32,
    },
}

enum ActiveLeaf {
    None,
    SkipBytes {
        remaining: usize,
    },
    AtomBytes {
        is_latin1: bool,
        len: usize,
        buf: Vec<u8>,
    },
    StringBytes {
        len: usize,
        buf: Vec<u8>,
    },
    BigIntBytes {
        is_neg: bool,
        len: usize,
        buf: Vec<u8>,
    },
    HeapBin {
        len: u8,
        filled: u8,
        tail_bits: u8,
        buf: [u8; ON_HEAP_BIN_LIMIT],
    },
    RefcBin {
        total_len: usize,
        tail_bits: u8,
        buf: TrackedBinVec,
    },
    FixedTail {
        kind: FixedTailKind,
        len: u8,
        filled: u8,
        buf: [u8; 24],
    },
}

enum StreamContainer {
    SkipItems {
        remaining: usize,
    },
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
    PidNode {
        is_new_pid: bool,
    },
    PortNode {
        tag: u8,
    },
    NewRefNode {
        is_newer: bool,
        id_count: u8,
    },
    OldRefNode,
    Export {
        m_atom: Option<u32>,
        f_atom: Option<u32>,
    },
    NewFun {
        arity: u8,
        uniq: [u8; 16],
        index: u32,
        num_free: usize,
        m_atom: Option<u32>,
        old_index: Option<i32>,
        old_uniq: Option<u32>,
        creator_pid: Option<RawWord>,
        free_vars: Vec<RawWord>,
    },
    NativeRec {
        is_exported: bool,
        arity: usize,
        m_atom: Option<u32>,
        n_atom: Option<u32>,
        field_atoms: Vec<u32>,
        vals_seen: usize,
        vals: Vec<RawWord>,
    },
}

/// Outcome of feeding a byte chunk into [`EtfStreamDecoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamTermStep {
    /// Need more wire bytes to complete the current root ETF term.
    NeedMore {
        /// Number of bytes consumed from the passed slice (`== chunk.len()`).
        consumed: usize,
    },
    /// Completed one root ETF term at `root`, consuming `consumed` bytes from `chunk`.
    Done {
        /// Root word in `SPACE_DETACHED` (or `RawWord::NIL` when `discard_only == true`).
        root: RawWord,
        /// Bytes consumed from `chunk` (any remainder belongs to the following payload term).
        consumed: usize,
    },
}

/// Chunk-resumable zero-AST ETF v131 body decoder writing directly into [`DetachedEtfSlab`].
pub struct EtfStreamDecoder {
    /// Target `SPACE_DETACHED` slab (`OriginAlloc<Processes>` words + `OriginAlloc<Binary>` bins).
    pub slab: DetachedEtfSlab,
    attab: [u32; MAX_ATOM_CACHE_ENTRIES_PER_MSG],
    attab_len: u8,
    hdr_buf: [u8; 32],
    hdr_len: u8,
    active_leaf: ActiveLeaf,
    frames: Vec<StreamContainer>,
    pending_containers: usize,
    bytes_seen: usize,
    max_bytes: usize,
    max_containers: usize,
    safe: bool,
    discard_only: bool,
    constraint: ExpectedConstraint,
    last_raw_i32: Option<i32>,
}

impl EtfStreamDecoder {
    /// Creates a new streaming decoder with an inline `attab` slice (`<= 255` entries).
    ///
    /// # Errors
    /// Returns [`EtfDecodeErr::BadFraming`] if `attab_slice.len() > 255`.
    pub fn new(attab_slice: &[u32], opts: EtfDecodeOpts) -> Result<Self, EtfDecodeErr> {
        if attab_slice.len() > MAX_ATOM_CACHE_ENTRIES_PER_MSG {
            return Err(EtfDecodeErr::BadFraming);
        }
        let mut attab = [0u32; MAX_ATOM_CACHE_ENTRIES_PER_MSG];
        if let Some(dst) = attab.get_mut(..attab_slice.len()) {
            dst.copy_from_slice(attab_slice);
        }
        Ok(Self {
            slab: DetachedEtfSlab::new(),
            attab,
            attab_len: attab_slice.len() as u8,
            hdr_buf: [0u8; 32],
            hdr_len: 0,
            active_leaf: ActiveLeaf::None,
            frames: Vec::new(),
            pending_containers: 0,
            bytes_seen: 0,
            max_bytes: opts.max_bytes.min(MAX_ETF_BYTES),
            max_containers: opts.max_containers.min(MAX_ETF_CONTAINERS),
            safe: opts.safe,
            discard_only: false,
            constraint: ExpectedConstraint::None,
            last_raw_i32: None,
        })
    }

    /// Between top-level terms, releases slab storage and switches the decoder to
    /// validating payload framing without materializing the decoded value.
    pub fn enter_discard_mode(&mut self) {
        debug_assert!(self.is_idle());
        self.discard_only = true;
        self.slab = DetachedEtfSlab::new();
    }

    /// Returns `true` when the decoder is between top-level terms with no buffered partial state.
    ///
    /// Only the byte ledger spans the decoder's lifetime; idleness does not reset
    /// it. Completed items release their pending-container capacity, including
    /// between top-level terms. `discard_only` mode stays engaged until the
    /// decoder is dropped.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.hdr_len == 0 && matches!(self.active_leaf, ActiveLeaf::None) && self.frames.is_empty()
    }

    /// Feeds `chunk` (raw ETF body bytes without leading `131` version byte) until either one
    /// root term completes (`StreamTermStep::Done`) or `chunk` is exhausted (`NeedMore`).
    ///
    /// # Errors
    /// Returns [`EtfDecodeErr`] on malformed framing, invalid tags, or exceeded
    /// byte or container caps. Discard the decoder after any error.
    pub fn feed_term_chunk(
        &mut self,
        chunk: &[u8],
        ctx: EtfContext<'_>,
        exports: Option<ExportEntries<'_>>,
    ) -> Result<StreamTermStep, EtfDecodeErr> {
        let mut pos = 0usize;

        while pos < chunk.len() || self.can_step_without_input() {
            // 1. Advance any active multi-byte leaf first.
            if !matches!(self.active_leaf, ActiveLeaf::None) {
                let rem = chunk.get(pos..).unwrap_or(&[]);
                let remaining = match &self.active_leaf {
                    ActiveLeaf::None => 0,
                    ActiveLeaf::SkipBytes { remaining } => *remaining,
                    ActiveLeaf::AtomBytes { len, buf, .. }
                    | ActiveLeaf::StringBytes { len, buf }
                    | ActiveLeaf::BigIntBytes { len, buf, .. } => len - buf.len(),
                    ActiveLeaf::HeapBin { len, filled, .. }
                    | ActiveLeaf::FixedTail { len, filled, .. } => usize::from(len - filled),
                    ActiveLeaf::RefcBin { total_len, buf, .. } => total_len - buf.len(),
                };
                self.charge_bytes(remaining.min(rem.len()))?;
                let (used, maybe_val) = self.step_active_leaf(rem, ctx)?;
                pos += used;
                let Some(val) = maybe_val else {
                    return Ok(StreamTermStep::NeedMore { consumed: pos });
                };
                if let Some(root) = self.deliver_value(val, ctx, exports)? {
                    return Ok(StreamTermStep::Done {
                        root,
                        consumed: pos,
                    });
                }
                continue;
            }

            // 2. Read tag + fixed-width header bytes into `hdr_buf`.
            if self.hdr_len == 0 {
                let Some(&tag) = chunk.get(pos) else {
                    return Ok(StreamTermStep::NeedMore { consumed: pos });
                };
                self.charge_bytes(1)?;
                self.check_tag_constraint(tag)?;
                self.hdr_buf[0] = tag;
                self.hdr_len = 1;
                pos += 1;
            }

            let tag = self.hdr_buf[0];
            let needed_hdr = header_byte_len(tag)?;
            if (self.hdr_len as usize) < needed_hdr {
                let want = needed_hdr - (self.hdr_len as usize);
                let avail = chunk.len().saturating_sub(pos);
                let take = want.min(avail);
                if take > 0 {
                    self.charge_bytes(take)?;
                    let h_start = self.hdr_len as usize;
                    if let (Some(dst), Some(src)) = (
                        self.hdr_buf.get_mut(h_start..h_start + take),
                        chunk.get(pos..pos + take),
                    ) {
                        dst.copy_from_slice(src);
                    }
                    self.hdr_len += take as u8;
                    pos += take;
                }
                if (self.hdr_len as usize) < needed_hdr {
                    return Ok(StreamTermStep::NeedMore { consumed: pos });
                }
            }

            // Full fixed header for `tag` is now in `self.hdr_buf[..needed_hdr]`.
            let hdr_copy = self.hdr_buf;
            self.hdr_len = 0;
            self.last_raw_i32 = None;

            let produced =
                self.dispatch_header(tag, &hdr_copy[..needed_hdr], chunk, &mut pos, ctx)?;
            if let Some(val) = produced
                && let Some(root) = self.deliver_value(val, ctx, exports)?
            {
                return Ok(StreamTermStep::Done {
                    root,
                    consumed: pos,
                });
            }
        }

        Ok(StreamTermStep::NeedMore { consumed: pos })
    }

    #[inline]
    fn can_step_without_input(&self) -> bool {
        match &self.active_leaf {
            ActiveLeaf::SkipBytes { remaining: 0, .. }
            | ActiveLeaf::AtomBytes { len: 0, .. }
            | ActiveLeaf::StringBytes { len: 0, .. }
            | ActiveLeaf::BigIntBytes { len: 0, .. } => true,
            ActiveLeaf::HeapBin { len, filled, .. } => *len == 0 && *filled == 0,
            _ => false,
        }
    }

    #[inline]
    fn charge_bytes(&mut self, n: usize) -> Result<(), EtfDecodeErr> {
        let total = self
            .bytes_seen
            .checked_add(n)
            .ok_or(EtfDecodeErr::SystemLimit)?;
        if total > self.max_bytes {
            return Err(EtfDecodeErr::SystemLimit);
        }
        self.bytes_seen = total;
        Ok(())
    }

    #[inline]
    fn check_tag_constraint(&mut self, tag: u8) -> Result<(), EtfDecodeErr> {
        let c = self.constraint;
        self.constraint = ExpectedConstraint::None;
        match c {
            ExpectedConstraint::None => Ok(()),
            ExpectedConstraint::AtomOnly => {
                if matches!(
                    tag,
                    TAG_ATOM_CACHE_REF
                        | TAG_SMALL_ATOM_UTF8_EXT
                        | TAG_ATOM_UTF8_EXT
                        | TAG_SMALL_ATOM_EXT
                        | TAG_ATOM_EXT
                ) {
                    Ok(())
                } else {
                    Err(EtfDecodeErr::BadArg)
                }
            }
            ExpectedConstraint::Int32Only => {
                if matches!(tag, TAG_SMALL_INTEGER_EXT | TAG_INTEGER_EXT) {
                    Ok(())
                } else {
                    Err(EtfDecodeErr::BadArg)
                }
            }
            ExpectedConstraint::PidOnly => {
                if matches!(tag, TAG_NEW_PID_EXT | TAG_PID_EXT) {
                    Ok(())
                } else {
                    Err(EtfDecodeErr::BadArg)
                }
            }
        }
    }

    fn dispatch_header(
        &mut self,
        tag: u8,
        hdr: &[u8],
        chunk: &[u8],
        pos: &mut usize,
        ctx: EtfContext<'_>,
    ) -> Result<Option<RawWord>, EtfDecodeErr> {
        match tag {
            TAG_SMALL_INTEGER_EXT => {
                let v = i32::from(hdr[1]);
                self.last_raw_i32 = Some(v);
                Ok(Some(RawWord::small(i64::from(v))))
            }
            TAG_INTEGER_EXT => {
                let v = i32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
                self.last_raw_i32 = Some(v);
                Ok(Some(RawWord::small(i64::from(v))))
            }
            TAG_NEW_FLOAT_EXT => {
                let bits = u64::from_be_bytes([
                    hdr[1], hdr[2], hdr[3], hdr[4], hdr[5], hdr[6], hdr[7], hdr[8],
                ]);
                let f = f64::from_bits(bits);
                if !f.is_finite() {
                    return Err(EtfDecodeErr::BadArg);
                }
                if self.discard_only {
                    Ok(Some(RawWord::NIL))
                } else {
                    Ok(Some(alloc_slab_float(&mut self.slab, f)))
                }
            }
            TAG_FLOAT_EXT => {
                let text_area = &hdr[1..32];
                let nul_at = text_area
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or(EtfDecodeErr::BadArg)?;
                let f = parse_float_ext(&text_area[..nul_at]).ok_or(EtfDecodeErr::BadArg)?;
                if self.discard_only {
                    Ok(Some(RawWord::NIL))
                } else {
                    Ok(Some(alloc_slab_float(&mut self.slab, f)))
                }
            }
            TAG_SMALL_BIG_EXT | TAG_LARGE_BIG_EXT => {
                let (len, sign) = if tag == TAG_SMALL_BIG_EXT {
                    (usize::from(hdr[1]), hdr[2])
                } else {
                    let l = usize::try_from(u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]))
                        .map_err(|_| EtfDecodeErr::SystemLimit)?;
                    (l, hdr[5])
                };
                if len > MAX_BIGINT_BYTES {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                if sign > 1 {
                    return Err(EtfDecodeErr::BadArg);
                }
                if self.discard_only {
                    self.active_leaf = ActiveLeaf::SkipBytes { remaining: len };
                    return Ok(None);
                }
                // Fast inline slice when all `len` bytes are already in `chunk[*pos..]`.
                if let Some(mag_le) = chunk.get(*pos..*pos + len) {
                    self.charge_bytes(len)?;
                    *pos += len;
                    return Ok(Some(finish_bigint(&mut self.slab, sign == 1, mag_le)));
                }
                self.active_leaf = ActiveLeaf::BigIntBytes {
                    is_neg: sign == 1,
                    len,
                    buf: Vec::with_capacity(len.min(4096)),
                };
                Ok(None)
            }
            TAG_ATOM_CACHE_REF => {
                let tix = usize::from(hdr[1]);
                if tix >= usize::from(self.attab_len) {
                    return Err(EtfDecodeErr::BadArg);
                }
                let atom_id = self.attab[tix];
                Ok(Some(RawWord::atom(atom_id)))
            }
            TAG_SMALL_ATOM_UTF8_EXT | TAG_ATOM_UTF8_EXT | TAG_SMALL_ATOM_EXT | TAG_ATOM_EXT => {
                let is_latin1 = matches!(tag, TAG_SMALL_ATOM_EXT | TAG_ATOM_EXT);
                let len = match tag {
                    TAG_SMALL_ATOM_UTF8_EXT | TAG_SMALL_ATOM_EXT => usize::from(hdr[1]),
                    _ => usize::from(u16::from_be_bytes([hdr[1], hdr[2]])),
                };
                let max_raw = if is_latin1 {
                    MAX_ATOM_CHARACTERS
                } else {
                    MAX_ATOM_CHARACTERS * 4
                };
                if len > max_raw {
                    return Err(EtfDecodeErr::BadArg);
                }
                if let Some(raw) = chunk.get(*pos..*pos + len) {
                    self.charge_bytes(len)?;
                    *pos += len;
                    let atom_id = intern_wire_atom_bytes(ctx.atoms, raw, is_latin1, self.safe)?;
                    return Ok(Some(RawWord::atom(atom_id)));
                }
                self.active_leaf = ActiveLeaf::AtomBytes {
                    is_latin1,
                    len,
                    buf: Vec::with_capacity(len),
                };
                Ok(None)
            }
            TAG_NIL_EXT => Ok(Some(RawWord::nil())),
            TAG_STRING_EXT => {
                let len = usize::from(u16::from_be_bytes([hdr[1], hdr[2]]));
                if self.discard_only {
                    self.active_leaf = ActiveLeaf::SkipBytes { remaining: len };
                    return Ok(None);
                }
                if let Some(raw) = chunk.get(*pos..*pos + len) {
                    self.charge_bytes(len)?;
                    *pos += len;
                    return Ok(Some(alloc_slab_byte_list(&mut self.slab, raw)));
                }
                self.active_leaf = ActiveLeaf::StringBytes {
                    len,
                    buf: Vec::with_capacity(len.min(4096)),
                };
                Ok(None)
            }
            TAG_BINARY_EXT | TAG_BIT_BINARY_EXT => {
                let len = usize::try_from(u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]))
                    .map_err(|_| EtfDecodeErr::SystemLimit)?;
                let tail_bits = if tag == TAG_BIT_BINARY_EXT {
                    let tb = hdr[5];
                    if len == 0 || tb == 0 || tb > 8 {
                        return Err(EtfDecodeErr::BadArg);
                    }
                    tb
                } else {
                    8
                };
                if len > MAX_ETF_BYTES {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                if self.discard_only {
                    self.active_leaf = ActiveLeaf::SkipBytes { remaining: len };
                    return Ok(None);
                }
                if len <= ON_HEAP_BIN_LIMIT {
                    if let Some(data) = chunk.get(*pos..*pos + len) {
                        self.charge_bytes(len)?;
                        *pos += len;
                        return Ok(Some(finish_small_bin(&mut self.slab, data, tail_bits)));
                    }
                    self.active_leaf = ActiveLeaf::HeapBin {
                        len: len as u8,
                        filled: 0,
                        tail_bits,
                        buf: [0u8; ON_HEAP_BIN_LIMIT],
                    };
                    Ok(None)
                } else {
                    // Stream directly into a single `TrackedBinVec` (`OriginAlloc<Binary>`) with
                    // bounded upfront reservation, so multi-fragment payloads assemble into one
                    // contiguous tracked buffer instead of per-fragment buffers being joined.
                    let avail = chunk.len().saturating_sub(*pos);
                    let take = len.min(avail);
                    let first_slice = chunk.get(*pos..*pos + take).unwrap_or(&[]);
                    self.charge_bytes(take)?;
                    *pos += take;
                    let rem_after = len - take;
                    let budget_rem = self.max_bytes.saturating_sub(self.bytes_seen);
                    let extra_cap = rem_after.min(budget_rem).min(INITIAL_REFC_RESERVE_CAP);
                    let mut buf = alloc_tracked_bin_vec(first_slice, extra_cap);
                    if buf.len() == len {
                        return Ok(Some(finish_refc_bin(&mut self.slab, &mut buf, tail_bits)));
                    }
                    self.active_leaf = ActiveLeaf::RefcBin {
                        total_len: len,
                        tail_bits,
                        buf,
                    };
                    Ok(None)
                }
            }
            TAG_NEW_PID_EXT | TAG_PID_EXT => {
                self.push_containers(1)?;
                self.constraint = ExpectedConstraint::AtomOnly;
                self.frames.push(StreamContainer::PidNode {
                    is_new_pid: tag == TAG_NEW_PID_EXT,
                });
                Ok(None)
            }
            TAG_V4_PORT_EXT | TAG_NEW_PORT_EXT | TAG_PORT_EXT => {
                self.push_containers(1)?;
                self.constraint = ExpectedConstraint::AtomOnly;
                self.frames.push(StreamContainer::PortNode { tag });
                Ok(None)
            }
            TAG_NEWER_REFERENCE_EXT | TAG_NEW_REFERENCE_EXT => {
                let id_count = usize::from(u16::from_be_bytes([hdr[1], hdr[2]]));
                if id_count == 0 || id_count > MAX_REF_IDS {
                    return Err(EtfDecodeErr::BadArg);
                }
                self.push_containers(1)?;
                self.constraint = ExpectedConstraint::AtomOnly;
                self.frames.push(StreamContainer::NewRefNode {
                    is_newer: tag == TAG_NEWER_REFERENCE_EXT,
                    id_count: id_count as u8,
                });
                Ok(None)
            }
            TAG_REFERENCE_EXT => {
                self.push_containers(1)?;
                self.constraint = ExpectedConstraint::AtomOnly;
                self.frames.push(StreamContainer::OldRefNode);
                Ok(None)
            }
            TAG_EXPORT_EXT => {
                self.push_containers(3)?;
                self.constraint = ExpectedConstraint::AtomOnly;
                self.frames.push(StreamContainer::Export {
                    m_atom: None,
                    f_atom: None,
                });
                Ok(None)
            }
            TAG_NEW_FUN_EXT => {
                let arity = hdr[5];
                let mut uniq = [0u8; 16];
                uniq.copy_from_slice(&hdr[6..22]);
                let index = u32::from_be_bytes([hdr[22], hdr[23], hdr[24], hdr[25]]);
                let num_free_u32 = u32::from_be_bytes([hdr[26], hdr[27], hdr[28], hdr[29]]);
                if num_free_u32 > 255 {
                    return Err(EtfDecodeErr::BadArg);
                }
                let num_free = num_free_u32 as usize;
                self.push_containers(4 + num_free)?;
                self.constraint = ExpectedConstraint::AtomOnly;
                self.frames.push(StreamContainer::NewFun {
                    arity,
                    uniq,
                    index,
                    num_free,
                    m_atom: None,
                    old_index: None,
                    old_uniq: None,
                    creator_pid: None,
                    free_vars: Vec::with_capacity(if self.discard_only { 0 } else { num_free }),
                });
                Ok(None)
            }
            TAG_RECORD_EXT => {
                let field_count =
                    usize::try_from(u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]))
                        .map_err(|_| EtfDecodeErr::SystemLimit)?;
                let is_exp_b = hdr[5];
                if is_exp_b > 1 {
                    return Err(EtfDecodeErr::BadArg);
                }
                let sub_items = field_count
                    .checked_mul(2)
                    .and_then(|n| n.checked_add(2))
                    .ok_or(EtfDecodeErr::SystemLimit)?;
                self.push_containers(sub_items)?;
                self.constraint = ExpectedConstraint::AtomOnly;
                self.frames.push(StreamContainer::NativeRec {
                    is_exported: is_exp_b != 0,
                    arity: field_count,
                    m_atom: None,
                    n_atom: None,
                    field_atoms: Vec::with_capacity(field_count.min(256)),
                    vals_seen: 0,
                    vals: Vec::with_capacity(if self.discard_only {
                        0
                    } else {
                        field_count.min(256)
                    }),
                });
                Ok(None)
            }
            TAG_SMALL_TUPLE_EXT | TAG_LARGE_TUPLE_EXT => {
                let arity = if tag == TAG_SMALL_TUPLE_EXT {
                    usize::from(hdr[1])
                } else {
                    usize::try_from(u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]))
                        .map_err(|_| EtfDecodeErr::SystemLimit)?
                };
                if arity == 0 {
                    return Ok(Some(RawWord::EMPTY_TUPLE));
                }
                self.push_containers(arity)?;
                if self.discard_only {
                    self.frames
                        .push(StreamContainer::SkipItems { remaining: arity });
                } else {
                    self.frames.push(StreamContainer::Tuple {
                        elems: Vec::with_capacity(arity.min(256)),
                        arity,
                    });
                }
                Ok(None)
            }
            TAG_LIST_EXT => {
                let len = usize::try_from(u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]))
                    .map_err(|_| EtfDecodeErr::SystemLimit)?;
                let total = len.checked_add(1).ok_or(EtfDecodeErr::SystemLimit)?;
                self.push_containers(total)?;
                if self.discard_only {
                    self.frames
                        .push(StreamContainer::SkipItems { remaining: total });
                } else {
                    self.frames.push(StreamContainer::List {
                        elems: Vec::with_capacity(len.min(256)),
                        len,
                    });
                }
                Ok(None)
            }
            TAG_MAP_EXT => {
                let arity = usize::try_from(u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]))
                    .map_err(|_| EtfDecodeErr::SystemLimit)?;
                if arity == 0 {
                    if self.discard_only {
                        return Ok(Some(RawWord::NIL));
                    }
                    return Ok(Some(alloc_slab_flatmap(&mut self.slab, &[])));
                }
                let sub_items = arity.checked_mul(2).ok_or(EtfDecodeErr::SystemLimit)?;
                self.push_containers(sub_items)?;
                if self.discard_only {
                    self.frames.push(StreamContainer::SkipItems {
                        remaining: sub_items,
                    });
                } else {
                    self.frames.push(StreamContainer::Map {
                        pairs: Vec::with_capacity(arity.min(256)),
                        arity,
                        pending_key: None,
                    });
                }
                Ok(None)
            }
            other => Err(EtfDecodeErr::UnsupportedTag(other)),
        }
    }

    #[inline]
    fn push_containers(&mut self, count: usize) -> Result<(), EtfDecodeErr> {
        let total = self
            .pending_containers
            .checked_add(count)
            .ok_or(EtfDecodeErr::SystemLimit)?;
        if total > self.max_containers {
            return Err(EtfDecodeErr::SystemLimit);
        }
        self.pending_containers = total;
        Ok(())
    }

    fn step_active_leaf(
        &mut self,
        rem: &[u8],
        ctx: EtfContext<'_>,
    ) -> Result<(usize, Option<RawWord>), EtfDecodeErr> {
        match &mut self.active_leaf {
            ActiveLeaf::None => Ok((0, None)),
            ActiveLeaf::SkipBytes { remaining, .. } => {
                let take = (*remaining).min(rem.len());
                *remaining -= take;
                if *remaining == 0 {
                    self.active_leaf = ActiveLeaf::None;
                    Ok((take, Some(RawWord::NIL)))
                } else {
                    Ok((take, None))
                }
            }
            ActiveLeaf::AtomBytes {
                is_latin1,
                len,
                buf,
            } => {
                let need = len.saturating_sub(buf.len());
                let take = need.min(rem.len());
                if let Some(src) = rem.get(..take) {
                    buf.extend_from_slice(src);
                }
                if buf.len() < *len {
                    return Ok((take, None));
                }
                let latin1 = *is_latin1;
                let bytes = core::mem::take(buf);
                self.active_leaf = ActiveLeaf::None;
                let atom_id = intern_wire_atom_bytes(ctx.atoms, &bytes, latin1, self.safe)?;
                Ok((take, Some(RawWord::atom(atom_id))))
            }
            ActiveLeaf::StringBytes { len, buf } => {
                let need = len.saturating_sub(buf.len());
                let take = need.min(rem.len());
                if let Some(src) = rem.get(..take) {
                    buf.extend_from_slice(src);
                }
                if buf.len() < *len {
                    return Ok((take, None));
                }
                let bytes = core::mem::take(buf);
                self.active_leaf = ActiveLeaf::None;
                let word = alloc_slab_byte_list(&mut self.slab, &bytes);
                Ok((take, Some(word)))
            }
            ActiveLeaf::BigIntBytes { is_neg, len, buf } => {
                let need = len.saturating_sub(buf.len());
                let take = need.min(rem.len());
                if let Some(src) = rem.get(..take) {
                    buf.extend_from_slice(src);
                }
                if buf.len() < *len {
                    return Ok((take, None));
                }
                let neg = *is_neg;
                let bytes = core::mem::take(buf);
                self.active_leaf = ActiveLeaf::None;
                let word = finish_bigint(&mut self.slab, neg, &bytes);
                Ok((take, Some(word)))
            }
            ActiveLeaf::HeapBin {
                len,
                filled,
                tail_bits,
                buf,
            } => {
                let total = usize::from(*len);
                let cur = usize::from(*filled);
                let take = (total - cur).min(rem.len());
                if let (Some(dst), Some(src)) = (buf.get_mut(cur..cur + take), rem.get(..take)) {
                    dst.copy_from_slice(src);
                }
                *filled += take as u8;
                if usize::from(*filled) < total {
                    return Ok((take, None));
                }
                let copy = *buf;
                let tb = *tail_bits;
                self.active_leaf = ActiveLeaf::None;
                let word = finish_small_bin(&mut self.slab, &copy[..total], tb);
                Ok((take, Some(word)))
            }
            ActiveLeaf::RefcBin {
                total_len,
                tail_bits,
                buf,
            } => {
                let need = total_len.saturating_sub(buf.len());
                let take = need.min(rem.len());
                if take > 0
                    && let Some(src) = rem.get(..take)
                {
                    let spare = buf.capacity().saturating_sub(buf.len());
                    if spare < take {
                        let next_reserve = need.min(INITIAL_REFC_RESERVE_CAP).max(take);
                        buf.reserve(next_reserve);
                    }
                    buf.extend_from_slice(src);
                }
                if buf.len() < *total_len {
                    return Ok((take, None));
                }
                let tb = *tail_bits;
                let mut taken_leaf = ActiveLeaf::None;
                core::mem::swap(&mut self.active_leaf, &mut taken_leaf);
                let ActiveLeaf::RefcBin { mut buf, .. } = taken_leaf else {
                    return Err(EtfDecodeErr::BadFraming);
                };
                let word = finish_refc_bin(&mut self.slab, &mut buf, tb);
                Ok((take, Some(word)))
            }
            ActiveLeaf::FixedTail {
                kind,
                len,
                filled,
                buf,
            } => {
                let total = usize::from(*len);
                let cur = usize::from(*filled);
                let take = (total - cur).min(rem.len());
                if let (Some(dst), Some(src)) = (buf.get_mut(cur..cur + take), rem.get(..take)) {
                    dst.copy_from_slice(src);
                }
                *filled += take as u8;
                if usize::from(*filled) < total {
                    return Ok((take, None));
                }
                let k = *kind;
                let tail = *buf;
                self.active_leaf = ActiveLeaf::None;
                let word = finish_fixed_tail(
                    &mut self.slab,
                    k,
                    &tail[..total],
                    ctx,
                    self.safe,
                    self.discard_only,
                )?;
                Ok((take, Some(word)))
            }
        }
    }

    fn deliver_value(
        &mut self,
        mut val: RawWord,
        ctx: EtfContext<'_>,
        exports: Option<ExportEntries<'_>>,
    ) -> Result<Option<RawWord>, EtfDecodeErr> {
        loop {
            let Some(top) = self.frames.last_mut() else {
                self.slab.root = val;
                return Ok(Some(val));
            };
            match top {
                StreamContainer::SkipItems { remaining } => {
                    *remaining = remaining.saturating_sub(1);
                    self.pending_containers = self.pending_containers.saturating_sub(1);
                    if *remaining > 0 {
                        return Ok(None);
                    }
                    self.frames.pop();
                    val = RawWord::NIL;
                }
                StreamContainer::PidNode { is_new_pid } => {
                    let node_atom_id = val.as_atom().ok_or(EtfDecodeErr::BadArg)?;
                    let new_pid = *is_new_pid;
                    self.frames.pop();
                    self.pending_containers = self.pending_containers.saturating_sub(1);
                    self.active_leaf = ActiveLeaf::FixedTail {
                        kind: FixedTailKind::Pid {
                            node_atom_id,
                            is_new_pid: new_pid,
                        },
                        len: if new_pid { 12 } else { 9 },
                        filled: 0,
                        buf: [0u8; 24],
                    };
                    return Ok(None);
                }
                StreamContainer::PortNode { tag } => {
                    let node_atom_id = val.as_atom().ok_or(EtfDecodeErr::BadArg)?;
                    let t = *tag;
                    self.frames.pop();
                    self.pending_containers = self.pending_containers.saturating_sub(1);
                    let len = match t {
                        TAG_V4_PORT_EXT => 12,
                        TAG_NEW_PORT_EXT => 8,
                        _ => 5,
                    };
                    self.active_leaf = ActiveLeaf::FixedTail {
                        kind: FixedTailKind::Port {
                            node_atom_id,
                            tag: t,
                        },
                        len,
                        filled: 0,
                        buf: [0u8; 24],
                    };
                    return Ok(None);
                }
                StreamContainer::NewRefNode { is_newer, id_count } => {
                    let node_atom_id = val.as_atom().ok_or(EtfDecodeErr::BadArg)?;
                    let newer = *is_newer;
                    let cnt = *id_count;
                    self.frames.pop();
                    self.pending_containers = self.pending_containers.saturating_sub(1);
                    let len = (if newer { 4 } else { 1 }) + cnt * 4;
                    self.active_leaf = ActiveLeaf::FixedTail {
                        kind: FixedTailKind::NewRef {
                            node_atom_id,
                            is_newer: newer,
                            id_count: cnt,
                        },
                        len,
                        filled: 0,
                        buf: [0u8; 24],
                    };
                    return Ok(None);
                }
                StreamContainer::OldRefNode => {
                    let node_atom_id = val.as_atom().ok_or(EtfDecodeErr::BadArg)?;
                    self.frames.pop();
                    self.pending_containers = self.pending_containers.saturating_sub(1);
                    self.active_leaf = ActiveLeaf::FixedTail {
                        kind: FixedTailKind::OldRef { node_atom_id },
                        len: 5,
                        filled: 0,
                        buf: [0u8; 24],
                    };
                    return Ok(None);
                }
                StreamContainer::Export { m_atom, f_atom } => {
                    if m_atom.is_none() {
                        *m_atom = Some(val.as_atom().ok_or(EtfDecodeErr::BadArg)?);
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        self.constraint = ExpectedConstraint::AtomOnly;
                        return Ok(None);
                    }
                    if f_atom.is_none() {
                        *f_atom = Some(val.as_atom().ok_or(EtfDecodeErr::BadArg)?);
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        self.constraint = ExpectedConstraint::Int32Only;
                        return Ok(None);
                    }
                    let raw_arity = self.last_raw_i32.ok_or(EtfDecodeErr::BadArg)?;
                    let arity = u32::try_from(raw_arity).map_err(|_| EtfDecodeErr::BadArg)?;
                    let m = m_atom.ok_or(EtfDecodeErr::BadArg)?;
                    let f = f_atom.ok_or(EtfDecodeErr::BadArg)?;
                    self.frames.pop();
                    self.pending_containers = self.pending_containers.saturating_sub(1);
                    if !check_export_entry(exports, m, f, arity, self.discard_only) {
                        return Err(EtfDecodeErr::BadArg);
                    }
                    val = if self.discard_only {
                        RawWord::NIL
                    } else {
                        alloc_slab_export_fun(&mut self.slab, m, f, arity)
                    };
                }
                StreamContainer::NewFun {
                    m_atom,
                    old_index,
                    old_uniq,
                    creator_pid,
                    free_vars,
                    num_free,
                    ..
                } => {
                    if m_atom.is_none() {
                        *m_atom = Some(val.as_atom().ok_or(EtfDecodeErr::BadArg)?);
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        self.constraint = ExpectedConstraint::Int32Only;
                        return Ok(None);
                    }
                    if old_index.is_none() {
                        *old_index = Some(self.last_raw_i32.ok_or(EtfDecodeErr::BadArg)?);
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        self.constraint = ExpectedConstraint::Int32Only;
                        return Ok(None);
                    }
                    if old_uniq.is_none() {
                        *old_uniq = Some(self.last_raw_i32.ok_or(EtfDecodeErr::BadArg)? as u32);
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        self.constraint = ExpectedConstraint::PidOnly;
                        return Ok(None);
                    }
                    if creator_pid.is_none() {
                        *creator_pid = Some(val);
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        if *num_free > 0 {
                            return Ok(None);
                        }
                    } else {
                        if !self.discard_only {
                            free_vars.push(val);
                        }
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        let done = if self.discard_only {
                            // Track remaining free vars via `free_vars` len cap or counter:
                            free_vars.push(RawWord::NIL);
                            free_vars.len() >= *num_free
                        } else {
                            free_vars.len() >= *num_free
                        };
                        if !done {
                            return Ok(None);
                        }
                    }
                    let Some(StreamContainer::NewFun {
                        arity,
                        uniq,
                        index,
                        m_atom: Some(m),
                        old_index: Some(oi),
                        old_uniq: Some(ou),
                        creator_pid: Some(cpid),
                        free_vars,
                        ..
                    }) = self.frames.pop()
                    else {
                        return Err(EtfDecodeErr::BadArg);
                    };
                    val = if self.discard_only {
                        RawWord::NIL
                    } else {
                        alloc_slab_wire_fun(
                            &mut self.slab,
                            m,
                            index,
                            arity,
                            oi,
                            ou,
                            &uniq,
                            cpid,
                            &free_vars,
                        )
                    };
                }
                StreamContainer::NativeRec {
                    arity,
                    m_atom,
                    n_atom,
                    field_atoms,
                    vals_seen,
                    vals,
                    ..
                } => {
                    if m_atom.is_none() {
                        *m_atom = Some(val.as_atom().ok_or(EtfDecodeErr::BadArg)?);
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        self.constraint = ExpectedConstraint::AtomOnly;
                        return Ok(None);
                    }
                    if n_atom.is_none() {
                        *n_atom = Some(val.as_atom().ok_or(EtfDecodeErr::BadArg)?);
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        if *arity > 0 {
                            self.constraint = ExpectedConstraint::AtomOnly;
                            return Ok(None);
                        }
                    } else if field_atoms.len() < *arity {
                        let fa = val.as_atom().ok_or(EtfDecodeErr::BadArg)?;
                        field_atoms.push(fa);
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        if field_atoms.len() < *arity {
                            self.constraint = ExpectedConstraint::AtomOnly;
                            return Ok(None);
                        }
                        if has_duplicate_u32(field_atoms) {
                            return Err(EtfDecodeErr::BadArg);
                        }
                        return Ok(None);
                    } else {
                        if !self.discard_only {
                            vals.push(val);
                        }
                        *vals_seen += 1;
                        self.pending_containers = self.pending_containers.saturating_sub(1);
                        if *vals_seen < *arity {
                            return Ok(None);
                        }
                    }
                    let Some(StreamContainer::NativeRec {
                        is_exported,
                        m_atom: Some(m),
                        n_atom: Some(n),
                        field_atoms,
                        vals,
                        ..
                    }) = self.frames.pop()
                    else {
                        return Err(EtfDecodeErr::BadArg);
                    };
                    val = if self.discard_only {
                        RawWord::NIL
                    } else {
                        alloc_slab_native_rec(
                            &mut self.slab,
                            m,
                            n,
                            is_exported,
                            &field_atoms,
                            &vals,
                        )
                    };
                }
                StreamContainer::Tuple { elems, arity } => {
                    elems.push(val);
                    self.pending_containers = self.pending_containers.saturating_sub(1);
                    if elems.len() < *arity {
                        return Ok(None);
                    }
                    let Some(StreamContainer::Tuple { elems, .. }) = self.frames.pop() else {
                        return Err(EtfDecodeErr::BadArg);
                    };
                    val = alloc_slab_tuple(&mut self.slab, &elems);
                }
                StreamContainer::List { elems, len } => {
                    self.pending_containers = self.pending_containers.saturating_sub(1);
                    if elems.len() < *len {
                        elems.push(val);
                        return Ok(None);
                    }
                    let Some(StreamContainer::List { elems, .. }) = self.frames.pop() else {
                        return Err(EtfDecodeErr::BadArg);
                    };
                    let mut list = val;
                    for &elem in elems.iter().rev() {
                        list = alloc_slab_cons(&mut self.slab, elem, list);
                    }
                    val = list;
                }
                StreamContainer::Map {
                    pairs,
                    arity,
                    pending_key,
                } => {
                    self.pending_containers = self.pending_containers.saturating_sub(1);
                    if let Some(k) = pending_key.take() {
                        pairs.push((k, val));
                        if pairs.len() < *arity {
                            return Ok(None);
                        }
                        let Some(StreamContainer::Map { mut pairs, .. }) = self.frames.pop() else {
                            return Err(EtfDecodeErr::BadArg);
                        };
                        val = if self.discard_only {
                            RawWord::NIL
                        } else {
                            finalize_slab_map(&mut self.slab, ctx.atoms, &mut pairs)?
                        };
                    } else {
                        *pending_key = Some(val);
                        return Ok(None);
                    }
                }
            }
        }
    }
}

// ============================================================================
// Multi-Stream `'D'` / `'E'` / `'F'` Incremental Frame Engine (`StreamFragTable`)
// ============================================================================

/// Pre-filter decision returned by `CoreDistPeer` right after decoding the control tuple.
pub enum PreFilterDecision<E> {
    /// Decode the message payload into `DetachedEtfSlab` for delivery.
    DecodePayload,
    /// Skip slab/binary allocations while validating wire ETF syntax, returning `event` on completion.
    DiscardPayload {
        /// Event emitted once the final fragment (`frag_id == 1`) completes.
        event: Option<E>,
    },
}

/// Completed inbound distribution frame decoded straight into `SPACE_DETACHED`.
pub enum StreamCompletedFrame<E> {
    /// Decoded control tuple (+ optional payload) ready for `CoreDistPeer` dispatch.
    Decoded {
        /// Opcode extracted from element 1 of the control tuple.
        opcode: u8,
        /// `SPACE_DETACHED` slab owning control + payload words and `RefcBin`s.
        slab: DetachedEtfSlab,
        /// Root word of the control tuple inside `slab`.
        ctrl_word: RawWord,
        /// Optional root word of the message payload inside `slab`.
        payload_word: Option<RawWord>,
    },
    /// Payload was validated without materializing a term after matching an early-drop pre-filter.
    Discarded {
        /// Pre-computed event to report on completion.
        event: Option<E>,
    },
}

struct InFlightStream<E> {
    expected_frag_id: u64,
    opcode: u8,
    ctrl_word: Option<RawWord>,
    discard_event: Option<Option<E>>,
    decoder: EtfStreamDecoder,
    accounted_bytes: usize,
}

/// Per-connection incremental `'D'` / `'E'` / `'F'` streaming decoder table.
pub struct StreamFragTable<E> {
    in_flight: HashMap<u64, InFlightStream<E>>,
    /// Maximum concurrent in-flight `'E'`/`'F'` sequences accepted.
    pub max_inflight_streams: usize,
    /// Aggregate wire-byte ceiling across in-flight streams that are still materializing terms.
    pub max_peer_frag_bytes: usize,
}

impl<E> Default for StreamFragTable<E> {
    fn default() -> Self {
        Self::new(MAX_ETF_BYTES)
    }
}

impl<E> StreamFragTable<E> {
    /// Creates an empty streaming fragment table with `max_peer_frag_bytes` aggregate cap.
    #[must_use]
    pub fn new(max_peer_frag_bytes: usize) -> Self {
        Self {
            in_flight: HashMap::new(),
            max_inflight_streams: DEFAULT_MAX_INFLIGHT_FRAG_STREAMS,
            max_peer_frag_bytes,
        }
    }

    /// Number of currently active multi-fragment `'E'`/`'F'` streams.
    #[must_use]
    pub fn inflight_count(&self) -> usize {
        self.in_flight.len()
    }

    /// Wire bytes admitted for active streams that are still materializing terms.
    #[must_use]
    pub fn inflight_bytes(&self) -> usize {
        self.in_flight.values().map(|s| s.accounted_bytes).sum()
    }

    /// Resets all in-flight streams (`on_nodedown`).
    pub fn clear(&mut self) {
        self.in_flight.clear();
    }

    /// Feeds one complete length-delimited distribution frame body (`[131, 'D'|'E'|'F', ...]`),
    /// updating `in_cache` immediately on `'D'` and `'E'` and invoking `pre_filter` as soon as
    /// a control tuple announcing a payload decodes. Like OTP, the decoder
    /// ignores bytes in the final frame after the control and optional payload.
    ///
    /// # Errors
    /// Returns `Err` on malformed distribution headers, invalid ETF payloads,
    /// resource limits, or pre-filter rejection. Aggregate admission refusal
    /// leaves all active sequences intact.
    #[allow(clippy::too_many_arguments)]
    pub fn push_dist_frame<Err, F>(
        &mut self,
        frame_body: &[u8],
        in_cache: &mut InAtomCache,
        ctx: EtfContext<'_>,
        safe: bool,
        exports: Option<ExportEntries<'_>>,
        probe_opcode: impl Fn(u8) -> Result<bool, Err>,
        mut pre_filter: F,
    ) -> Result<Option<StreamCompletedFrame<E>>, Err>
    where
        Err: From<EtfDecodeErr>,
        F: FnMut(&DetachedEtfSlab, u8, RawWord, bool) -> Result<PreFilterDecision<E>, Err>,
    {
        let Some((&[ver, tag], rest)) = frame_body.split_first_chunk::<2>() else {
            return Err(EtfDecodeErr::BadFraming.into());
        };
        if ver != ETF_VERSION_MAGIC {
            return Err(EtfDecodeErr::InvalidVersion(ver).into());
        }

        let opts = EtfDecodeOpts {
            safe,
            max_bytes: self.max_peer_frag_bytes.min(MAX_ETF_BYTES),
            ..EtfDecodeOpts::default()
        };

        match tag {
            DIST_HEADER_TAG => {
                let (attab, cache_used) =
                    decode_dist_atom_cache_section(rest, ctx.atoms, in_cache, safe)?;
                let body = rest.get(cache_used..).ok_or(EtfDecodeErr::Truncated)?;
                let mut dec = EtfStreamDecoder::new(&attab, opts)?;
                let StreamTermStep::Done {
                    root: ctrl_word,
                    consumed,
                } = dec.feed_term_chunk(body, ctx, exports)?
                else {
                    return Err(EtfDecodeErr::Truncated.into());
                };
                let opcode =
                    extract_ctrl_opcode(&dec.slab, ctrl_word).ok_or(EtfDecodeErr::BadArg)?;
                let has_payload = probe_opcode(opcode)?;
                if !has_payload {
                    return Ok(Some(StreamCompletedFrame::Decoded {
                        opcode,
                        slab: dec.slab,
                        ctrl_word,
                        payload_word: None,
                    }));
                }
                let pay_bytes = body.get(consumed..).ok_or(EtfDecodeErr::Truncated)?;
                let discard = match pre_filter(&dec.slab, opcode, ctrl_word, true)? {
                    PreFilterDecision::DiscardPayload { event } => {
                        dec.enter_discard_mode();
                        Some(event)
                    }
                    PreFilterDecision::DecodePayload => None,
                };
                let StreamTermStep::Done { root, .. } =
                    dec.feed_term_chunk(pay_bytes, ctx, exports)?
                else {
                    return Err(EtfDecodeErr::Truncated.into());
                };
                Ok(Some(match discard {
                    Some(event) => StreamCompletedFrame::Discarded { event },
                    None => StreamCompletedFrame::Decoded {
                        opcode,
                        slab: dec.slab,
                        ctrl_word,
                        payload_word: Some(root),
                    },
                }))
            }
            DIST_FRAG_HEADER_TAG => {
                let Some((hdr16, after_hdr)) = rest.split_first_chunk::<16>() else {
                    return Err(EtfDecodeErr::Truncated.into());
                };
                let seq_id = u64::from_be_bytes([
                    hdr16[0], hdr16[1], hdr16[2], hdr16[3], hdr16[4], hdr16[5], hdr16[6], hdr16[7],
                ]);
                let frag_id = u64::from_be_bytes([
                    hdr16[8], hdr16[9], hdr16[10], hdr16[11], hdr16[12], hdr16[13], hdr16[14],
                    hdr16[15],
                ]);
                if frag_id == 0 || self.in_flight.contains_key(&seq_id) {
                    return Err(EtfDecodeErr::BadFraming.into());
                }
                if frag_id > 1 && self.in_flight.len() >= self.max_inflight_streams {
                    return Err(EtfDecodeErr::SystemLimit.into());
                }
                let cur_total = self.inflight_bytes();
                if frag_id > 1
                    && cur_total.saturating_add(after_hdr.len()) > self.max_peer_frag_bytes
                {
                    return Err(EtfDecodeErr::SystemLimit.into());
                }

                let (attab, cache_used) =
                    decode_dist_atom_cache_section(after_hdr, ctx.atoms, in_cache, safe)?;
                let chunk0 = after_hdr.get(cache_used..).ok_or(EtfDecodeErr::Truncated)?;
                let mut stream = InFlightStream {
                    expected_frag_id: frag_id.saturating_sub(1),
                    opcode: 0,
                    ctrl_word: None,
                    discard_event: None,
                    decoder: EtfStreamDecoder::new(&attab, opts)?,
                    accounted_bytes: after_hdr.len(),
                };

                let finished = Self::advance_stream_chunk(
                    &mut stream,
                    chunk0,
                    frag_id == 1,
                    ctx,
                    exports,
                    &probe_opcode,
                    &mut pre_filter,
                )?;
                if frag_id == 1 {
                    let Some(done) = finished else {
                        return Err(EtfDecodeErr::Truncated.into());
                    };
                    return Ok(Some(done));
                }
                if finished.is_some() {
                    // Message finished early before expected continuation fragments!
                    return Err(EtfDecodeErr::BadFraming.into());
                }
                self.in_flight.insert(seq_id, stream);
                Ok(None)
            }
            DIST_FRAG_CONT_TAG => {
                let Some((hdr16, chunk)) = rest.split_first_chunk::<16>() else {
                    return Err(EtfDecodeErr::Truncated.into());
                };
                let seq_id = u64::from_be_bytes([
                    hdr16[0], hdr16[1], hdr16[2], hdr16[3], hdr16[4], hdr16[5], hdr16[6], hdr16[7],
                ]);
                let frag_id = u64::from_be_bytes([
                    hdr16[8], hdr16[9], hdr16[10], hdr16[11], hdr16[12], hdr16[13], hdr16[14],
                    hdr16[15],
                ]);
                let stream = self
                    .in_flight
                    .get(&seq_id)
                    .ok_or(EtfDecodeErr::BadFraming)?;
                let charge = if stream.discard_event.is_some() {
                    0
                } else {
                    chunk.len()
                };
                if charge != 0
                    && self.inflight_bytes().saturating_add(charge) > self.max_peer_frag_bytes
                {
                    return Err(EtfDecodeErr::SystemLimit.into());
                }
                let mut stream = self
                    .in_flight
                    .remove(&seq_id)
                    .ok_or(EtfDecodeErr::BadFraming)?;
                if frag_id == 0 || frag_id != stream.expected_frag_id {
                    return Err(EtfDecodeErr::BadFraming.into());
                }
                stream.expected_frag_id = frag_id - 1;
                stream.accounted_bytes += charge;

                let is_last = frag_id == 1;
                let finished = Self::advance_stream_chunk(
                    &mut stream,
                    chunk,
                    is_last,
                    ctx,
                    exports,
                    &probe_opcode,
                    &mut pre_filter,
                )?;
                if is_last {
                    let Some(done) = finished else {
                        return Err(EtfDecodeErr::Truncated.into());
                    };
                    Ok(Some(done))
                } else {
                    if finished.is_some() {
                        return Err(EtfDecodeErr::BadFraming.into());
                    }
                    self.in_flight.insert(seq_id, stream);
                    Ok(None)
                }
            }
            _ => Err(EtfDecodeErr::BadFraming.into()),
        }
    }

    fn advance_stream_chunk<Err, F>(
        stream: &mut InFlightStream<E>,
        mut chunk: &[u8],
        is_last_frag: bool,
        ctx: EtfContext<'_>,
        exports: Option<ExportEntries<'_>>,
        probe_opcode: &impl Fn(u8) -> Result<bool, Err>,
        pre_filter: &mut F,
    ) -> Result<Option<StreamCompletedFrame<E>>, Err>
    where
        Err: From<EtfDecodeErr>,
        F: FnMut(&DetachedEtfSlab, u8, RawWord, bool) -> Result<PreFilterDecision<E>, Err>,
    {
        if stream.ctrl_word.is_none() {
            match stream.decoder.feed_term_chunk(chunk, ctx, exports)? {
                StreamTermStep::NeedMore { .. } => return Ok(None),
                StreamTermStep::Done { root, consumed } => {
                    let opcode = extract_ctrl_opcode(&stream.decoder.slab, root)
                        .ok_or(EtfDecodeErr::BadArg)?;
                    let has_payload = probe_opcode(opcode)?;
                    stream.opcode = opcode;
                    stream.ctrl_word = Some(root);
                    chunk = &chunk[consumed..];

                    if !has_payload {
                        if !is_last_frag {
                            return Err(EtfDecodeErr::BadFraming.into());
                        }
                        let slab = core::mem::take(&mut stream.decoder.slab);
                        return Ok(Some(StreamCompletedFrame::Decoded {
                            opcode,
                            slab,
                            ctrl_word: root,
                            payload_word: None,
                        }));
                    }

                    if let PreFilterDecision::DiscardPayload { event } =
                        pre_filter(&stream.decoder.slab, opcode, root, true)?
                    {
                        stream.discard_event = Some(event);
                        stream.decoder.enter_discard_mode();
                        stream.accounted_bytes = 0;
                    }
                }
            }
        }

        if chunk.is_empty() && !stream.decoder.can_step_without_input() {
            return Ok(None);
        }
        match stream.decoder.feed_term_chunk(chunk, ctx, exports)? {
            StreamTermStep::NeedMore { .. } => Ok(None),
            StreamTermStep::Done { root, .. } => {
                if !is_last_frag {
                    return Err(EtfDecodeErr::BadFraming.into());
                }
                if let Some(event) = stream.discard_event.take() {
                    Ok(Some(StreamCompletedFrame::Discarded { event }))
                } else {
                    let ctrl_word = stream.ctrl_word.ok_or(EtfDecodeErr::BadFraming)?;
                    let slab = core::mem::take(&mut stream.decoder.slab);
                    Ok(Some(StreamCompletedFrame::Decoded {
                        opcode: stream.opcode,
                        slab,
                        ctrl_word,
                        payload_word: Some(root),
                    }))
                }
            }
        }
    }
}

// ============================================================================
// Pure Helper Functions (`#![forbid(unsafe_code)]`, 0 Recursion)
// ============================================================================

#[inline]
fn header_byte_len(tag: u8) -> Result<usize, EtfDecodeErr> {
    match tag {
        TAG_NIL_EXT | TAG_NEW_PID_EXT | TAG_PID_EXT | TAG_V4_PORT_EXT | TAG_NEW_PORT_EXT
        | TAG_PORT_EXT | TAG_REFERENCE_EXT | TAG_EXPORT_EXT => Ok(1),
        TAG_SMALL_INTEGER_EXT
        | TAG_ATOM_CACHE_REF
        | TAG_SMALL_ATOM_UTF8_EXT
        | TAG_SMALL_ATOM_EXT
        | TAG_SMALL_TUPLE_EXT => Ok(2),
        TAG_ATOM_UTF8_EXT
        | TAG_ATOM_EXT
        | TAG_STRING_EXT
        | TAG_SMALL_BIG_EXT
        | TAG_NEWER_REFERENCE_EXT
        | TAG_NEW_REFERENCE_EXT => Ok(3),
        TAG_INTEGER_EXT | TAG_BINARY_EXT | TAG_LARGE_TUPLE_EXT | TAG_LIST_EXT | TAG_MAP_EXT => {
            Ok(5)
        }
        TAG_LARGE_BIG_EXT | TAG_BIT_BINARY_EXT | TAG_RECORD_EXT => Ok(6),
        TAG_NEW_FLOAT_EXT => Ok(9),
        TAG_NEW_FUN_EXT => Ok(30),
        TAG_FLOAT_EXT => Ok(32),
        other => Err(EtfDecodeErr::UnsupportedTag(other)),
    }
}

fn extract_ctrl_opcode(slab: &DetachedEtfSlab, ctrl_word: RawWord) -> Option<u8> {
    if ctrl_word.tag() != TAG_TUPLE {
        return None;
    }
    let idx = ctrl_word.ptr_index();
    let hdr = slab.words.get(idx)?.0;
    let arity = RawWord::header_payload(hdr);
    if arity == 0 {
        return None;
    }
    let op_word = *slab.words.get(idx + 1)?;
    op_word.as_small().and_then(|v| u8::try_from(v).ok())
}

fn intern_wire_atom_bytes(
    atoms: &AtomTable,
    raw: &[u8],
    is_latin1: bool,
    safe: bool,
) -> Result<u32, EtfDecodeErr> {
    if is_latin1 {
        if raw.len() > MAX_ATOM_CHARACTERS {
            return Err(EtfDecodeErr::BadArg);
        }
        if raw.is_ascii() {
            let s = core::str::from_utf8(raw).map_err(|_| EtfDecodeErr::BadArg)?;
            return if safe {
                atoms.lookup(s).ok_or(EtfDecodeErr::BadArg)
            } else {
                atoms.try_intern(s).map_err(|_| EtfDecodeErr::SystemLimit)
            };
        }
        let mut s = String::with_capacity(raw.len() * 2);
        for &b in raw {
            s.push(char::from(b));
        }
        if safe {
            atoms.lookup(&s).ok_or(EtfDecodeErr::BadArg)
        } else {
            atoms.try_intern(&s).map_err(|_| EtfDecodeErr::SystemLimit)
        }
    } else {
        if raw.len() > MAX_ATOM_CHARACTERS * 4 {
            return Err(EtfDecodeErr::BadArg);
        }
        let s = core::str::from_utf8(raw).map_err(|_| EtfDecodeErr::BadArg)?;
        if s.chars().count() > MAX_ATOM_CHARACTERS {
            return Err(EtfDecodeErr::BadArg);
        }
        if safe {
            atoms.lookup(s).ok_or(EtfDecodeErr::BadArg)
        } else {
            atoms.try_intern(s).map_err(|_| EtfDecodeErr::SystemLimit)
        }
    }
}

fn finish_fixed_tail(
    slab: &mut DetachedEtfSlab,
    kind: FixedTailKind,
    tail: &[u8],
    ctx: EtfContext<'_>,
    safe: bool,
    discard_only: bool,
) -> Result<RawWord, EtfDecodeErr> {
    match kind {
        FixedTailKind::Pid {
            node_atom_id,
            is_new_pid,
        } => {
            let id = u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]);
            let serial = u32::from_be_bytes([tail[4], tail[5], tail[6], tail[7]]);
            let creation = if is_new_pid {
                u32::from_be_bytes([tail[8], tail[9], tail[10], tail[11]])
            } else {
                u32::from(tail[8])
            };
            let node_name = ctx
                .atoms
                .resolve(node_atom_id)
                .ok_or(EtfDecodeErr::BadArg)?;
            if let Some(slot) = intern_or_lookup_node(
                node_atom_id,
                &node_name,
                creation,
                ctx.nodes,
                ctx.local_id,
                safe,
            )? {
                if discard_only {
                    return Ok(RawWord::NIL);
                }
                let packed = (u64::from(serial) << 32) | u64::from(id);
                Ok(alloc_slab_ext_id(
                    slab,
                    EXT_KIND_PID,
                    u64::from(slot.0),
                    packed,
                ))
            } else if id > MAX_INTERNAL_PID_NUMBER {
                Err(EtfDecodeErr::BadArg)
            } else if let Some(pid) = RawWord::local_pid_from_numbers(id, serial) {
                Ok(pid)
            } else {
                let slot = lookup_or_intern_slot(ctx.nodes, &node_name, creation, safe)?;
                if discard_only {
                    return Ok(RawWord::NIL);
                }
                let packed = (u64::from(serial) << 32) | u64::from(id);
                Ok(alloc_slab_ext_id(
                    slab,
                    EXT_KIND_PID,
                    u64::from(slot.0),
                    packed,
                ))
            }
        }
        FixedTailKind::Port { node_atom_id, tag } => {
            let (port_id, creation) = match tag {
                TAG_V4_PORT_EXT => {
                    let pid = u64::from_be_bytes([
                        tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7],
                    ]);
                    let cr = u32::from_be_bytes([tail[8], tail[9], tail[10], tail[11]]);
                    (pid, cr)
                }
                TAG_NEW_PORT_EXT => {
                    let pid = u64::from(u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]));
                    let cr = u32::from_be_bytes([tail[4], tail[5], tail[6], tail[7]]);
                    (pid, cr)
                }
                _ => {
                    let pid = u64::from(u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]));
                    let cr = u32::from(tail[4]);
                    (pid, cr)
                }
            };
            let node_name = ctx
                .atoms
                .resolve(node_atom_id)
                .ok_or(EtfDecodeErr::BadArg)?;
            if let Some(slot) = intern_or_lookup_node(
                node_atom_id,
                &node_name,
                creation,
                ctx.nodes,
                ctx.local_id,
                safe,
            )? {
                if discard_only {
                    return Ok(RawWord::NIL);
                }
                Ok(alloc_slab_ext_id(
                    slab,
                    EXT_KIND_PORT,
                    u64::from(slot.0),
                    port_id,
                ))
            } else if port_id > MAX_INTERNAL_PORT_NUMBER {
                Err(EtfDecodeErr::BadArg)
            } else if let Some(port) = RawWord::port_from_number(port_id) {
                Ok(port)
            } else {
                let slot = lookup_or_intern_slot(ctx.nodes, &node_name, creation, safe)?;
                if discard_only {
                    return Ok(RawWord::NIL);
                }
                Ok(alloc_slab_ext_id(
                    slab,
                    EXT_KIND_PORT,
                    u64::from(slot.0),
                    port_id,
                ))
            }
        }
        FixedTailKind::NewRef {
            node_atom_id,
            is_newer,
            id_count,
        } => {
            let (creation, ids_start) = if is_newer {
                (
                    u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]),
                    4usize,
                )
            } else {
                (u32::from(tail[0]), 1usize)
            };
            let cnt = usize::from(id_count);
            let mut ids = [0u32; MAX_REF_IDS];
            for (i, dst) in ids.iter_mut().take(cnt).enumerate() {
                let off = ids_start + i * 4;
                *dst = u32::from_be_bytes([tail[off], tail[off + 1], tail[off + 2], tail[off + 3]]);
            }
            if !is_newer && ids[0] >= MAX_REFERENCE {
                return Err(EtfDecodeErr::BadArg);
            }
            let node_name = ctx
                .atoms
                .resolve(node_atom_id)
                .ok_or(EtfDecodeErr::BadArg)?;
            if let Some(slot) = intern_or_lookup_node(
                node_atom_id,
                &node_name,
                creation,
                ctx.nodes,
                ctx.local_id,
                safe,
            )? {
                let encoded = dreamvm_core_word::erly_bridge::external_ref_words(slot, &ids[..cnt])
                    .map_err(|_| EtfDecodeErr::BadArg)?;
                if discard_only {
                    return Ok(RawWord::NIL);
                }
                Ok(alloc_slab_boxed(slab, encoded.as_words()))
            } else {
                let (payload, w1) =
                    local_ref_from_numbers([ids[0], ids[1], ids[2]]).ok_or(EtfDecodeErr::BadArg)?;
                if discard_only {
                    return Ok(RawWord::NIL);
                }
                Ok(alloc_slab_local_ref(slab, payload, w1))
            }
        }
        FixedTailKind::OldRef { node_atom_id } => {
            let id0 = u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]);
            if id0 >= MAX_REFERENCE {
                return Err(EtfDecodeErr::BadArg);
            }
            let creation = u32::from(tail[4]);
            let node_name = ctx
                .atoms
                .resolve(node_atom_id)
                .ok_or(EtfDecodeErr::BadArg)?;
            if let Some(slot) = intern_or_lookup_node(
                node_atom_id,
                &node_name,
                creation,
                ctx.nodes,
                ctx.local_id,
                safe,
            )? {
                if u64::from(slot.0) > EXT_REF_NODE_SLOT_MASK {
                    return Err(EtfDecodeErr::SystemLimit);
                }
                if discard_only {
                    return Ok(RawWord::NIL);
                }
                Ok(alloc_slab_ext_id(
                    slab,
                    EXT_KIND_REF,
                    u64::from(slot.0),
                    u64::from(id0),
                ))
            } else {
                let (payload, w1) =
                    local_ref_from_numbers([id0, 0, 0]).ok_or(EtfDecodeErr::BadArg)?;
                if discard_only {
                    return Ok(RawWord::NIL);
                }
                Ok(alloc_slab_local_ref(slab, payload, w1))
            }
        }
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
    lookup_or_intern_slot(nodes, node_name, creation, safe).map(Some)
}

fn lookup_or_intern_slot(
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
    safe: bool,
) -> Result<NodeSlot, EtfDecodeErr> {
    if safe {
        let mut idx = 0u32;
        while let Some((name, cr)) = nodes.resolve(NodeSlot(idx)) {
            if name == node_name && cr == creation {
                return Ok(NodeSlot(idx));
            }
            idx = idx.checked_add(1).ok_or(EtfDecodeErr::BadArg)?;
        }
        Err(EtfDecodeErr::BadArg)
    } else {
        Ok(nodes.intern(node_name, creation))
    }
}

/// Whether an `EXPORT_EXT` entry may decode. A safe decode's lookup is read-only,
/// so it still judges a payload being discarded. A trusted decode's stub maker
/// creates export entries, which no discarded payload may do.
fn check_export_entry(
    exports: Option<ExportEntries<'_>>,
    m: u32,
    f: u32,
    arity: u32,
    discarding: bool,
) -> bool {
    match exports {
        None => true,
        Some(ExportEntries::Active(active)) => active(m, f, arity),
        Some(ExportEntries::MakeStub(make_stub)) => {
            if !discarding {
                make_stub(m, f, arity);
            }
            true
        }
    }
}

fn has_duplicate_u32(items: &[u32]) -> bool {
    if items.len() <= 16 {
        (1..items.len()).any(|i| items[..i].contains(&items[i]))
    } else {
        let mut sorted = items.to_vec();
        sorted.sort_unstable();
        sorted.windows(2).any(|w| w[0] == w[1])
    }
}

fn finish_small_bin(slab: &mut DetachedEtfSlab, data: &[u8], tail_bits: u8) -> RawWord {
    if tail_bits == 8 {
        alloc_slab_heap_bin(slab, data)
    } else {
        let mut masked = [0u8; ON_HEAP_BIN_LIMIT];
        if let Some(dst) = masked.get_mut(..data.len()) {
            dst.copy_from_slice(data);
            if let Some(last) = dst.last_mut() {
                *last &= 0xFFu8 << (8 - tail_bits);
            }
        }
        let orig = alloc_slab_heap_bin(slab, &masked[..data.len()]);
        alloc_slab_sub_bin(slab, orig, data.len().saturating_sub(1), tail_bits)
    }
}

fn finish_refc_bin(slab: &mut DetachedEtfSlab, buf: &mut TrackedBinVec, tail_bits: u8) -> RawWord {
    if tail_bits < 8
        && let Some(last) = buf.last_mut()
    {
        *last &= 0xFFu8 << (8 - tail_bits);
    }
    let byte_len = buf.len();
    let owned_vec = core::mem::replace(buf, alloc_tracked_bin_vec(&[], 0));
    let arc = Arc::new(TrackedBinBox::from(owned_vec));
    let bin_id = slab.bins.alloc_shared_arc(arc);
    let orig = alloc_slab_boxed(
        slab,
        &[
            RawWord::refc_bin_header(byte_len),
            RawWord(u64::from(bin_id)),
        ],
    );
    if tail_bits == 8 {
        orig
    } else {
        alloc_slab_sub_bin(slab, orig, byte_len.saturating_sub(1), tail_bits)
    }
}

fn finish_bigint(slab: &mut DetachedEtfSlab, is_neg: bool, mag_le: &[u8]) -> RawWord {
    let mut active = mag_le.len();
    while active > 0 && mag_le.get(active - 1).copied() == Some(0) {
        active -= 1;
    }
    if active == 0 {
        return RawWord::small(0);
    }
    if active <= 8 {
        let mut b8 = [0u8; 8];
        if let (Some(dst), Some(src)) = (b8.get_mut(..active), mag_le.get(..active)) {
            dst.copy_from_slice(src);
        }
        let mag = u64::from_le_bytes(b8);
        if !is_neg && mag <= SMALL_MAX as u64 {
            return RawWord::small(mag as i64);
        }
        if is_neg && mag <= SMALL_MIN.unsigned_abs() {
            return RawWord::small((mag as i64).wrapping_neg());
        }
    }
    let trimmed = &mag_le[..active];
    let (chunks, rem) = trimmed.as_chunks::<8>();
    let limb_count = chunks.len() + usize::from(!rem.is_empty());
    let idx = slab.words.len();
    slab.words.reserve(1 + limb_count);
    slab.words.push(RawWord(
        HeaderWord::new(HeaderSubtag::BigInt, u8::from(is_neg), limb_count as u64).0,
    ));
    for chunk in chunks {
        slab.words.push(RawWord(u64::from_le_bytes(*chunk)));
    }
    if !rem.is_empty() {
        let mut b8 = [0u8; 8];
        if let Some(dst) = b8.get_mut(..rem.len()) {
            dst.copy_from_slice(rem);
        }
        slab.words.push(RawWord(u64::from_le_bytes(b8)));
    }
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

fn parse_float_ext(text: &[u8]) -> Option<f64> {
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
    let mut normalized = text.to_vec();
    normalized[radix] = b'.';
    let value: f64 = core::str::from_utf8(&normalized).ok()?.parse().ok()?;
    value.is_finite().then_some(value)
}

fn finalize_slab_map(
    slab: &mut DetachedEtfSlab,
    atoms: &AtomTable,
    pairs: &mut [(RawWord, RawWord)],
) -> Result<RawWord, EtfDecodeErr> {
    if pairs.len() > 1 {
        let read = slab.as_turn_read();
        pairs.sort_by(|&(ka, _), &(kb, _)| beam_cmp(read, Some(atoms), ka, kb, true));
        for win in pairs.array_windows::<2>() {
            let [(k0, _), (k1, _)] = win;
            if beam_eq_exact(read, Some(atoms), *k0, *k1) {
                return Err(EtfDecodeErr::BadArg);
            }
        }
    }
    if pairs.len() <= MAX_FLATMAP_ARITY {
        Ok(alloc_slab_flatmap(slab, pairs))
    } else {
        Ok(build_slab_champ_hamt(slab, atoms, pairs))
    }
}

fn build_slab_champ_hamt(
    slab: &mut DetachedEtfSlab,
    atoms: &AtomTable,
    pairs: &[(RawWord, RawWord)],
) -> RawWord {
    enum Task {
        Build {
            shift: u32,
            start: usize,
            end: usize,
        },
        Assemble {
            head_size: Option<usize>,
            datamap: u32,
            nodemap: u32,
            inline_pool_start: usize,
            inline_kv_words: usize,
            subnode_count: usize,
        },
    }

    let mut entries: Vec<(u64, RawWord, RawWord)> = {
        let read = slab.as_turn_read();
        pairs
            .iter()
            .map(|&(k, v)| (dream_map_hash64(&read, k, atoms.fun_table()), k, v))
            .collect()
    };

    let mut tasks = vec![Task::Build {
        shift: 0,
        start: 0,
        end: entries.len(),
    }];
    let mut results: Vec<RawWord> = Vec::new();
    let mut inline_pool: Vec<RawWord> = Vec::with_capacity(2 * entries.len());
    let mut words = [RawWord::nil(); 66];

    while let Some(task) = tasks.pop() {
        match task {
            Task::Assemble {
                head_size,
                datamap,
                nodemap,
                inline_pool_start,
                inline_kv_words,
                subnode_count,
            } => {
                let split = results.len().saturating_sub(subnode_count);
                let child_slice = results.get(split..).unwrap_or(&[]);
                let n = child_slice.len().min(32);
                let mut pos = 0usize;
                if let Some(size) = head_size {
                    words[0] = RawWord::small(size as i64);
                    pos = 1;
                }
                if nodemap != 0 {
                    words[pos] = champ_meta_word(nodemap);
                    pos += 1;
                }
                if let Some(inline_slice) =
                    inline_pool.get(inline_pool_start..inline_pool_start + inline_kv_words)
                {
                    words[pos..pos + inline_kv_words].copy_from_slice(inline_slice);
                }
                pos += inline_kv_words;
                words[pos..pos + n].copy_from_slice(&child_slice[..n]);
                pos += n;
                let hdr = champ_header(head_size.is_some(), datamap, nodemap);
                inline_pool.truncate(inline_pool_start);
                results.truncate(split);
                let idx = slab.words.len();
                slab.words.push(hdr);
                slab.words.extend_from_slice(&words[..pos]);
                results.push(RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx));
            }
            Task::Build { shift, start, end } => {
                if shift >= 65 {
                    let pair_cnt = end.saturating_sub(start);
                    {
                        let read = slab.as_turn_read();
                        if let Some(slice) = entries.get_mut(start..end) {
                            slice.sort_by(|(_, ka, _), (_, kb, _)| {
                                beam_cmp(read, Some(atoms), *ka, *kb, true)
                            });
                        }
                    }
                    let idx = slab.words.len();
                    slab.words.reserve(2 + 2 * pair_cnt);
                    slab.words.push(champ_collision_header(pair_cnt));
                    slab.words.push(champ_collision_meta_word(pair_cnt));
                    for &(_, k, v) in entries.get(start..end).unwrap_or(&[]) {
                        slab.words.push(k);
                        slab.words.push(v);
                    }
                    results.push(RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx));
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
                tasks.push(Task::Assemble {
                    head_size: (shift == 0).then_some(end - start),
                    datamap,
                    nodemap,
                    inline_pool_start,
                    inline_kv_words,
                    subnode_count: sub_len,
                });
                for &(rs, re) in sub_runs[..sub_len].iter().rev() {
                    tasks.push(Task::Build {
                        shift: shift + 5,
                        start: rs,
                        end: re,
                    });
                }
            }
        }
    }

    results.pop().unwrap_or_else(|| {
        let idx = slab.words.len();
        slab.words.push(champ_header(true, 0, 0));
        slab.words.push(RawWord::small(0));
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    })
}

#[inline]
fn alloc_slab_cons(slab: &mut DetachedEtfSlab, head: RawWord, tail: RawWord) -> RawWord {
    let idx = slab.words.len();
    slab.words.push(head);
    slab.words.push(tail);
    RawWord::direct(TAG_CONS, SPACE_DETACHED, idx)
}

#[inline]
fn alloc_slab_tuple(slab: &mut DetachedEtfSlab, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    let idx = slab.words.len();
    slab.words.push(RawWord::tuple_header(elems.len()));
    slab.words.extend_from_slice(elems);
    RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
}

#[inline]
fn alloc_slab_boxed(slab: &mut DetachedEtfSlab, words: &[RawWord]) -> RawWord {
    let idx = slab.words.len();
    slab.words.extend_from_slice(words);
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

#[inline]
fn alloc_slab_float(slab: &mut DetachedEtfSlab, f: f64) -> RawWord {
    alloc_slab_boxed(slab, &[RawWord::float_header(), RawWord(f.to_bits())])
}

#[inline]
fn alloc_slab_heap_bin(slab: &mut DetachedEtfSlab, bytes: &[u8]) -> RawWord {
    let idx = slab.words.len();
    slab.words.push(RawWord::heap_bin_header(bytes.len()));
    pack_bytes_le_into_proc_vec(&mut slab.words, bytes);
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

#[inline]
fn alloc_slab_sub_bin(
    slab: &mut DetachedEtfSlab,
    orig: RawWord,
    byte_len: usize,
    tail_bits: u8,
) -> RawWord {
    alloc_slab_boxed(
        slab,
        &[
            RawWord::sub_bin_header(tail_bits, 0),
            orig,
            RawWord(0),
            RawWord(byte_len as u64),
        ],
    )
}

#[inline]
fn alloc_slab_ext_id(slab: &mut DetachedEtfSlab, kind: u8, payload: u64, word1: u64) -> RawWord {
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, kind & 0b11, payload).0);
    alloc_slab_boxed(slab, &[hdr, RawWord(word1)])
}

#[inline]
fn alloc_slab_local_ref(slab: &mut DetachedEtfSlab, payload: u64, word1: u64) -> RawWord {
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::LocalRef, 0, payload).0);
    alloc_slab_boxed(slab, &[hdr, RawWord(word1)])
}

#[inline]
fn alloc_slab_byte_list(slab: &mut DetachedEtfSlab, bytes: &[u8]) -> RawWord {
    let mut list = RawWord::nil();
    for &b in bytes.iter().rev() {
        list = alloc_slab_cons(slab, RawWord::small(i64::from(b)), list);
    }
    list
}

#[inline]
fn alloc_slab_export_fun(slab: &mut DetachedEtfSlab, m: u32, f: u32, arity: u32) -> RawWord {
    let packed = (u64::from(m) << 32) | u64::from(f);
    alloc_slab_boxed(
        slab,
        &[
            RawWord::closure_header(1, CLOSURE_FLAG_EXT_FUN),
            RawWord(packed),
            RawWord::small(i64::from(arity)),
        ],
    )
}

#[allow(clippy::too_many_arguments)]
fn alloc_slab_wire_fun(
    slab: &mut DetachedEtfSlab,
    m_atom: u32,
    index: u32,
    arity: u8,
    old_index: i32,
    old_uniq: u32,
    uniq: &[u8; 16],
    creator_pid: RawWord,
    free_vars: &[RawWord],
) -> RawWord {
    let uniq_bin = alloc_slab_heap_bin(slab, uniq);
    let packed = (u64::from(index) << 32) | u64::from(m_atom);
    let meta0 = RawWord::small((i64::from(arity) << 32) | i64::from(old_index as u32));
    let meta1 = RawWord::small(i64::from(old_uniq as i32));
    let idx = slab.words.len();
    slab.words.push(RawWord::closure_header(
        4 + free_vars.len(),
        CLOSURE_FLAG_WIRE_FUN,
    ));
    slab.words.push(RawWord(packed));
    slab.words.push(meta0);
    slab.words.push(meta1);
    slab.words.push(uniq_bin);
    slab.words.push(creator_pid);
    slab.words.extend_from_slice(free_vars);
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

fn alloc_slab_native_rec(
    slab: &mut DetachedEtfSlab,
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
        alloc_slab_tuple(slab, &keys)
    };
    let packed = (u64::from(m_atom) << 32) | u64::from(n_atom);
    let idx = slab.words.len();
    slab.words
        .push(RawWord::native_rec_header(vals.len(), is_exported));
    slab.words.push(RawWord(packed));
    slab.words.push(kt_word);
    slab.words.extend_from_slice(vals);
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

fn alloc_slab_flatmap(slab: &mut DetachedEtfSlab, pairs: &[(RawWord, RawWord)]) -> RawWord {
    if pairs.is_empty() {
        return alloc_slab_boxed(
            slab,
            &[
                RawWord::flatmap_header(0, FLATMAP_FLAG_ALL_ATOMS | FLATMAP_FLAG_SORTED_CANON),
                RawWord::EMPTY_TUPLE,
            ],
        );
    }
    let mut sorted_pairs = pairs.to_vec();
    for i in 1..sorted_pairs.len() {
        let mut j = i;
        while j > 0
            && let (Some(&prev), Some(&cur)) = (sorted_pairs.get(j - 1), sorted_pairs.get(j))
            && prev.0.immediate_key_cmp(cur.0).is_gt()
        {
            sorted_pairs.swap(j - 1, j);
            j -= 1;
        }
    }
    let keys: Vec<RawWord> = sorted_pairs.iter().map(|(k, _)| *k).collect();
    let flags = compute_flatmap_flags(&keys);
    let kt_word = alloc_slab_tuple(slab, &keys);
    let fm_idx = slab.words.len();
    slab.words
        .push(RawWord::flatmap_header(sorted_pairs.len(), flags));
    slab.words.push(kt_word);
    for (_, v) in sorted_pairs {
        slab.words.push(v);
    }
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, fm_idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_context(test: impl FnOnce(EtfContext<'_>)) {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let id = VmIdentity::new(&atoms, "stream@localhost", 1);
        test(EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &id,
            cold_table: None,
        });
    }

    #[test]
    fn rejected_split_leaf_keeps_its_backing_and_byte_count() {
        with_context(|ctx| {
            let mut decoder = EtfStreamDecoder::new(
                &[],
                EtfDecodeOpts {
                    max_bytes: 6,
                    ..EtfDecodeOpts::default()
                },
            )
            .unwrap();
            assert_eq!(
                decoder.feed_term_chunk(&[TAG_STRING_EXT, 0, 4, b'a'], ctx, None),
                Ok(StreamTermStep::NeedMore { consumed: 4 })
            );
            assert_eq!(
                decoder.feed_term_chunk(b"bcd", ctx, None),
                Err(EtfDecodeErr::SystemLimit)
            );
            assert_eq!(decoder.bytes_seen, 4);
            assert!(
                matches!(&decoder.active_leaf, ActiveLeaf::StringBytes { buf, .. } if buf == b"a")
            );
        });
    }

    #[test]
    fn rejected_container_budget_does_not_charge_pending_items() {
        with_context(|ctx| {
            let mut decoder = EtfStreamDecoder::new(
                &[],
                EtfDecodeOpts {
                    max_containers: 1,
                    ..EtfDecodeOpts::default()
                },
            )
            .unwrap();
            assert_eq!(
                decoder.feed_term_chunk(&[TAG_SMALL_TUPLE_EXT, 2], ctx, None),
                Err(EtfDecodeErr::SystemLimit)
            );
            assert_eq!(decoder.pending_containers, 0);
        });
    }

    const CONTROL: &[u8] = &[TAG_SMALL_TUPLE_EXT, 1, TAG_SMALL_INTEGER_EXT, 1];

    fn fragment(tag: u8, seq: u64, remaining: u64, chunk: &[u8]) -> Vec<u8> {
        let mut body = vec![ETF_VERSION_MAGIC, tag];
        body.extend_from_slice(&seq.to_be_bytes());
        body.extend_from_slice(&remaining.to_be_bytes());
        body.extend_from_slice(chunk);
        body
    }

    fn push(
        table: &mut StreamFragTable<()>,
        ctx: EtfContext<'_>,
        body: &[u8],
        has_payload: bool,
        discard: bool,
    ) -> Result<Option<StreamCompletedFrame<()>>, EtfDecodeErr> {
        table.push_dist_frame(
            body,
            &mut InAtomCache::new(),
            ctx,
            false,
            None,
            |_| Ok(has_payload),
            |_, _, _, _| {
                Ok(if discard {
                    PreFilterDecision::DiscardPayload { event: None }
                } else {
                    PreFilterDecision::DecodePayload
                })
            },
        )
    }

    #[test]
    fn complete_frames_ignore_bytes_after_the_last_term() {
        with_context(|ctx| {
            for (has_payload, discard) in [(false, false), (true, false), (true, true)] {
                let mut chunk = vec![0];
                chunk.extend_from_slice(CONTROL);
                if has_payload {
                    chunk.push(TAG_NIL_EXT);
                }
                chunk.push(TAG_NIL_EXT);

                let mut normal = vec![ETF_VERSION_MAGIC, DIST_HEADER_TAG];
                normal.extend_from_slice(&chunk);
                assert!(
                    push(
                        &mut StreamFragTable::default(),
                        ctx,
                        &normal,
                        has_payload,
                        discard
                    )
                    .unwrap()
                    .is_some()
                );

                let mut table = StreamFragTable::default();
                let start = fragment(DIST_FRAG_HEADER_TAG, 1, 2, &chunk[..3]);
                let finish = fragment(DIST_FRAG_CONT_TAG, 1, 1, &chunk[3..]);
                assert!(
                    push(&mut table, ctx, &start, has_payload, discard)
                        .unwrap()
                        .is_none()
                );
                assert!(
                    push(&mut table, ctx, &finish, has_payload, discard)
                        .unwrap()
                        .is_some()
                );
            }
        });
    }

    #[test]
    fn discarded_export_makes_no_stub_but_a_safe_lookup_still_judges_it() {
        use std::cell::Cell;
        const EXPORT: &[u8] = &[
            TAG_EXPORT_EXT,
            TAG_SMALL_ATOM_UTF8_EXT,
            1,
            b'm',
            TAG_SMALL_ATOM_UTF8_EXT,
            1,
            b'f',
            TAG_SMALL_INTEGER_EXT,
            2,
        ];
        with_context(|ctx| {
            let decode = |discard: bool, exports: ExportEntries<'_>| {
                let mut decoder = EtfStreamDecoder::new(&[], EtfDecodeOpts::default()).unwrap();
                if discard {
                    decoder.enter_discard_mode();
                }
                decoder.feed_term_chunk(EXPORT, ctx, Some(exports))
            };
            let stubs = Cell::new(0u32);
            let make_stub = |_: u32, _: u32, _: u32| stubs.set(stubs.get() + 1);

            assert!(decode(false, ExportEntries::MakeStub(&make_stub)).is_ok());
            assert_eq!(stubs.get(), 1, "a decoded export makes its stub");
            assert!(decode(true, ExportEntries::MakeStub(&make_stub)).is_ok());
            assert_eq!(stubs.get(), 1, "a discarded export makes none");

            let none = |_: u32, _: u32, _: u32| false;
            assert_eq!(
                decode(true, ExportEntries::Active(&none)).unwrap_err(),
                EtfDecodeErr::BadArg
            );
        });
    }

    #[test]
    fn discarded_stream_does_not_charge_later_chunks_to_the_aggregate() {
        with_context(|ctx| {
            let mut table = StreamFragTable::new(16);
            let start = fragment(
                DIST_FRAG_HEADER_TAG,
                1,
                3,
                &[&[0], CONTROL, &[TAG_BINARY_EXT, 0, 0, 0, 3]].concat(),
            );
            assert!(push(&mut table, ctx, &start, true, true).unwrap().is_none());
            let next = fragment(DIST_FRAG_CONT_TAG, 1, 2, &[0]);
            assert!(push(&mut table, ctx, &next, true, true).unwrap().is_none());
            assert_eq!(table.inflight_count(), 1);
            assert_eq!(table.inflight_bytes(), 0);
            let last = fragment(DIST_FRAG_CONT_TAG, 1, 1, &[0, 0]);
            assert!(matches!(
                push(&mut table, ctx, &last, true, true),
                Ok(Some(StreamCompletedFrame::Discarded { .. }))
            ));
        });
    }

    #[test]
    fn aggregate_refusal_retains_existing_fragment_sequences() {
        with_context(|ctx| {
            let mut table = StreamFragTable::new(12);
            for seq in 1..=2 {
                let start = fragment(DIST_FRAG_HEADER_TAG, seq, 2, &[&[0], CONTROL].concat());
                assert!(
                    push(&mut table, ctx, &start, true, false)
                        .unwrap()
                        .is_none()
                );
            }
            let refused = fragment(
                DIST_FRAG_CONT_TAG,
                1,
                1,
                &[TAG_SMALL_TUPLE_EXT, 1, TAG_NIL_EXT],
            );
            assert!(matches!(
                push(&mut table, ctx, &refused, true, false),
                Err(EtfDecodeErr::SystemLimit)
            ));
            assert_eq!(table.inflight_count(), 2);
            let last = fragment(DIST_FRAG_CONT_TAG, 2, 1, &[TAG_NIL_EXT]);
            assert!(push(&mut table, ctx, &last, true, false).unwrap().is_some());
            assert!(
                push(&mut table, ctx, &refused, true, false)
                    .unwrap()
                    .is_some()
            );
        });
    }
}
