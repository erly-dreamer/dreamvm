//! `DREAM_GRAIN_SNAP_V1`: dual-lane virtual-actor snapshot packer and resilience verifier.
//!
//! Pure-data grain states (immediates, lists, tuples, flatmaps, 32-way HAMTs, bigints,
//! floats, and inline/refc/sub-binaries) pack into a self-contained `[RawWord]` fast lane
//! with `SPACE_LITERAL` and `SPACE_OLD` evacuated into `SPACE_YOUNG`, UTF-8 names
//! for referenced atoms beyond the shared bootstrap, deduplicated `RefcBin` payloads,
//! a code hash, and a Castagnoli `CRC32C` checksum.
//!
//! States containing non-teleport terms (`HDR_CLOSURE`, `Pid`, `Port`, `LocalRef`,
//! `ExternalId`, `ColdHandle`, `MatchCtx`, or `NativeRecord`) use portable ETF v131
//! when the encoder supports those terms.

use core::fmt;
use std::collections::{HashMap, HashSet};

use dreamvm_core_word::{
    AtomTable, AtomTableFull, BOOTSTRAP_ATOMS, EMPTY_TUPLE_RAW, FLATMAP_FLAG_ALL_ATOMS,
    HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_MATCH_CTX, HDR_NATIVE_REC, HDR_REFC_BIN,
    HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, HeaderWord, IMM_ATOM_TAG, IMM_BYTE_MASK,
    IMM_EMPTY_TUPLE_TAG, IMM_NIL_TAG, IMM_PID_TAG, IMM_PORT_TAG, NodeIdentityTable, RawWord,
    SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_HEADER, TAG_IMM, TAG_SMALL,
    TAG_TUPLE,
};

use crate::binary::ON_HEAP_BIN_LIMIT;
use crate::compare::beam_cmp_in_heap;
use crate::etf_wire::{
    EtfDecodeErr, EtfDecodeOpts, EtfEncodeErr, EtfEncodeOpts, VmIdentity, decode_etf_v131_to_heap,
    encode_etf_v131,
};
use crate::flatmap::{MAX_FLATMAP_ARITY, alloc_flatmap_keys};
use crate::hamt::{HAMT_MAX_PATH, HamtNodeView, alloc_hamt_from_pairs, decode_hamt_node};
use crate::region::{
    RegionOwner, TurnRead, compute_flatmap_flags, decode_header_layout, vheap_charge,
};

/// 8-byte wire magic identifying `DREAM_GRAIN_SNAP_V1` frames.
pub const DREAM_GRAIN_SNAP_MAGIC: [u8; 8] = *b"DGSNAP01";
/// Container format version (`1`).
pub const DREAM_GRAIN_SNAP_VERSION: u8 = 1;
/// Header flag bit indicating the `[RawWord]` fast-lane section is present.
pub const FLAG_HAS_FAST_LANE: u8 = 1 << 0;
/// Header flag bit indicating the portable ETF v131 fallback section is present.
pub const FLAG_HAS_PORTABLE_ETF: u8 = 1 << 1;

const KNOWN_FLAGS_MASK: u8 = FLAG_HAS_FAST_LANE | FLAG_HAS_PORTABLE_ETF;
const OUTER_HEADER_BYTES: usize = 58;
const OUTER_TRAILER_CRC_BYTES: usize = 4;
const FAST_LANE_HEADER_BYTES: usize = 20;

/// Hard upper bound on fast-lane `RawWord` count (`16 Mi` words = `128 MiB`).
pub const MAX_FAST_LANE_WORDS: usize = 16 * 1024 * 1024;
/// Hard upper bound on atom names recorded in one snapshot.
pub const MAX_DELTA_ATOMS: usize = 1_048_576;
/// Hard upper bound on off-heap `RefcBin` entries in one snapshot.
pub const MAX_REFC_BINS: usize = 1_048_576;

/// Snapshot packing strategy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrainSnapPackMode {
    /// Emits only the `[RawWord]` fast lane when the state is pure-data eligible,
    /// falling back to portable ETF only when the graph holds non-fast-lane terms.
    TeleportOnly,
    /// Emits both the `[RawWord]` fast lane (when pure-data eligible) and the portable
    /// ETF fallback payload so checkpoints wake fast on matching code hashes while
    /// remaining upgradable across `.beam` releases.
    DurableDualLane,
}

/// Lane selected when restoring a snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapLane {
    FastLane,
    PortableEtf,
}

/// Validated outer metadata decoded from a `DREAM_GRAIN_SNAP_V1` frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrainSnapHeader {
    pub version: u8,
    pub flags: u8,
    pub schema: u32,
    /// Opaque 32-byte code digest. This crate only compares the bytes; the algorithm is
    /// the host's choice (the shipped host mixes the module name and schema under SHA-256),
    /// and both packer and restorer must be given the same digest to agree on fast-lane
    /// compatibility.
    pub code_digest: [u8; 32],
    pub frozen_atom_ceiling: u32,
    pub fast_lane_len: u32,
    pub etf_lane_len: u32,
}

/// Result returned by [`restore_grain_snapshot_v1`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestoredGrainSnap {
    pub root: RawWord,
    pub schema: u32,
    pub lane: SnapLane,
}

/// Errors produced by packing, inspecting, verifying, or restoring a grain snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrainSnapError {
    CorruptSnapshot(&'static str),
    IncompatibleFastLane,
    AtomTableFull,
    EtfEncode(EtfEncodeErr),
    EtfDecode(EtfDecodeErr),
    HeapInvalid,
}

impl fmt::Display for GrainSnapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CorruptSnapshot(reason) => write!(f, "corrupt grain snapshot: {reason}"),
            Self::IncompatibleFastLane => {
                f.write_str("fast lane incompatible and no portable ETF fallback present")
            }
            Self::AtomTableFull => f.write_str("target atom table reached capacity"),
            Self::EtfEncode(e) => write!(f, "portable ETF encode failed: {e:?}"),
            Self::EtfDecode(e) => write!(f, "portable ETF decode failed: {e:?}"),
            Self::HeapInvalid => f.write_str("source or target heap slice invalid"),
        }
    }
}

impl std::error::Error for GrainSnapError {}

// ============================================================================
// Safe Castagnoli CRC32C (`0x82F6_3B78`)
// ============================================================================

const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x82F6_3B78;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Computes the Castagnoli `CRC32C` checksum over `bytes`.
#[inline]
#[must_use]
pub fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32C_TABLE[idx];
    }
    !crc
}

// ============================================================================
// Packing (`pack_grain_snapshot_v1`)
// ============================================================================

enum FastPackOutcome {
    Packed(FastLaneData),
    Ineligible,
}

struct FastLaneData {
    root: RawWord,
    lane_bytes: usize,
    words: Vec<RawWord>,
    atom_names: Vec<(u32, String)>,
    refc_bins: Vec<Vec<u8>>,
}

struct FastPacker<'a> {
    young: &'a [RawWord],
    old: &'a [RawWord],
    lit: &'a [RawWord],
    bins: &'a crate::region::OffHeapBinTable,
    atoms: &'a AtomTable,
    lane_bytes: usize,
    words: Vec<RawWord>,
    visited: HashMap<(usize, usize), RawWord>,
    atoms_seen: HashSet<u32>,
    atom_names: Vec<(u32, String)>,
    refc_seen: HashMap<(u32, usize), u32>,
    refc_bins: Vec<Vec<u8>>,
    work: Vec<(usize, RawWord)>,
}

impl<'a> FastPacker<'a> {
    fn source_slice(&self, space: usize) -> Result<&'a [RawWord], GrainSnapError> {
        match space {
            SPACE_YOUNG => Ok(self.young),
            SPACE_OLD => Ok(self.old),
            SPACE_LITERAL => Ok(self.lit),
            _ => Err(GrainSnapError::HeapInvalid),
        }
    }

    fn append_words(&mut self, words: &[RawWord]) -> Result<usize, GrainSnapError> {
        let dst = self.words.len();
        if words.len() > MAX_FAST_LANE_WORDS - dst {
            return Err(GrainSnapError::HeapInvalid);
        }
        self.lane_bytes = fast_lane_size_add(self.lane_bytes, words.len() * 8)?;
        self.words.extend_from_slice(words);
        Ok(dst)
    }

    fn record_atom(&mut self, atom_id: u32) -> Result<(), GrainSnapError> {
        if atom_id == 0 || (atom_id as usize) > self.atoms.count() {
            return Err(GrainSnapError::HeapInvalid);
        }
        if atom_id as usize > BOOTSTRAP_ATOMS.len() && !self.atoms_seen.contains(&atom_id) {
            if self.atom_names.len() == MAX_DELTA_ATOMS {
                return Err(GrainSnapError::HeapInvalid);
            }
            let name = self
                .atoms
                .resolve(atom_id)
                .ok_or(GrainSnapError::HeapInvalid)?;
            let name_len = u16::try_from(name.len()).map_err(|_| GrainSnapError::HeapInvalid)?;
            self.lane_bytes = fast_lane_size_add(self.lane_bytes, 6 + usize::from(name_len))?;
            self.atoms_seen.insert(atom_id);
            self.atom_names.push((atom_id, name));
        }
        Ok(())
    }

    fn reserve_refc_bin(&mut self, byte_len: usize) -> Result<u32, GrainSnapError> {
        let slot = self.refc_bins.len();
        if slot == MAX_REFC_BINS {
            return Err(GrainSnapError::HeapInvalid);
        }
        self.lane_bytes = fast_lane_size_add(fast_lane_size_add(self.lane_bytes, 4)?, byte_len)?;
        Ok(slot as u32)
    }

    /// Copies a refc payload into the snapshot lane. Deduplication is identity-based:
    /// payloads are shared by `(source binary slot, visible length)`, so equal bytes
    /// living in distinct source backings are stored separately.
    fn copy_refc_bin(&mut self, old_bin_id: u32, byte_len: usize) -> Result<u32, GrainSnapError> {
        if let Some(&mapped) = self.refc_seen.get(&(old_bin_id, byte_len)) {
            return Ok(mapped);
        }
        let slice = self
            .bins
            .get_slice(old_bin_id, byte_len)
            .ok_or(GrainSnapError::HeapInvalid)?;
        let new_id = self.reserve_refc_bin(byte_len)?;
        self.refc_bins.push(slice.to_vec());
        self.refc_seen.insert((old_bin_id, byte_len), new_id);
        Ok(new_id)
    }

    fn copy_large_literal_bin(
        &mut self,
        tail: &[RawWord],
        byte_len: usize,
    ) -> Result<RawWord, GrainSnapError> {
        let data_words = byte_len.div_ceil(8);
        let limb_slice = tail
            .get(1..1 + data_words)
            .ok_or(GrainSnapError::HeapInvalid)?;
        let snap_bin_id = self.reserve_refc_bin(byte_len)?;
        let dst = self.append_words(&[
            RawWord::refc_bin_header(byte_len),
            RawWord(u64::from(snap_bin_id)),
        ])?;
        let mut bytes = Vec::with_capacity(byte_len);
        for (i, w) in limb_slice.iter().enumerate() {
            let le = w.0.to_le_bytes();
            let take = (byte_len - i * 8).min(8);
            bytes.extend_from_slice(&le[..take]);
        }
        self.refc_bins.push(bytes);
        Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, dst))
    }

    fn copy_node(&mut self, word: RawWord) -> Result<Option<RawWord>, GrainSnapError> {
        if !word.is_direct_ptr() {
            match word.tag() {
                TAG_SMALL => return Ok(Some(word)),
                TAG_IMM => match word.0 & IMM_BYTE_MASK {
                    IMM_NIL_TAG | IMM_EMPTY_TUPLE_TAG => return Ok(Some(word)),
                    IMM_ATOM_TAG => {
                        let id = word.as_atom().ok_or(GrainSnapError::HeapInvalid)?;
                        self.record_atom(id)?;
                        return Ok(Some(word));
                    }
                    IMM_PID_TAG | IMM_PORT_TAG => return Ok(None),
                    _ => return Err(GrainSnapError::HeapInvalid),
                },
                _ => return Err(GrainSnapError::HeapInvalid),
            }
        }

        let space = word.ptr_space();
        let src_idx = word.ptr_index();
        if let Some(&copied) = self.visited.get(&(space, src_idx)) {
            return Ok(Some(copied));
        }

        let src = self.source_slice(space)?;
        let ptr_tag = word.tag();

        if ptr_tag == TAG_CONS {
            let pair = src
                .get(src_idx..src_idx + 2)
                .ok_or(GrainSnapError::HeapInvalid)?;
            let dst = self.append_words(pair)?;
            let new_ptr = RawWord::direct(TAG_CONS, SPACE_YOUNG, dst);
            self.visited.insert((space, src_idx), new_ptr);
            self.work.push((dst + 1, pair[1]));
            self.work.push((dst, pair[0]));
            return Ok(Some(new_ptr));
        }

        let tail = src.get(src_idx..).ok_or(GrainSnapError::HeapInvalid)?;
        let hdr = tail.first().ok_or(GrainSnapError::HeapInvalid)?.0;

        if ptr_tag == TAG_TUPLE {
            if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return Err(GrainSnapError::HeapInvalid);
            }
            let arity = RawWord::header_payload(hdr);
            let obj = tail.get(..1 + arity).ok_or(GrainSnapError::HeapInvalid)?;
            let dst = self.append_words(obj)?;
            let new_ptr = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, dst);
            self.visited.insert((space, src_idx), new_ptr);
            for i in (0..arity).rev() {
                self.work.push((dst + 1 + i, obj[1 + i]));
            }
            return Ok(Some(new_ptr));
        }

        if ptr_tag != TAG_BOXED {
            return Err(GrainSnapError::HeapInvalid);
        }

        match hdr & HDR_SUBTAG_MASK {
            HDR_FLOAT => {
                let pair = tail.get(..2).ok_or(GrainSnapError::HeapInvalid)?;
                let dst = self.append_words(pair)?;
                let new_ptr = RawWord::direct(TAG_BOXED, SPACE_YOUNG, dst);
                self.visited.insert((space, src_idx), new_ptr);
                Ok(Some(new_ptr))
            }
            HDR_BIG_INT => {
                let limbs = RawWord::header_payload(hdr);
                if limbs == 0 {
                    return Err(GrainSnapError::HeapInvalid);
                }
                let obj = tail.get(..1 + limbs).ok_or(GrainSnapError::HeapInvalid)?;
                let dst = self.append_words(obj)?;
                let new_ptr = RawWord::direct(TAG_BOXED, SPACE_YOUNG, dst);
                self.visited.insert((space, src_idx), new_ptr);
                Ok(Some(new_ptr))
            }
            HDR_HEAP_BIN => {
                let byte_len = RawWord::header_payload(hdr);
                if byte_len > ON_HEAP_BIN_LIMIT {
                    // Evacuate oversized literal pool binaries as deduplicated RefcBins.
                    let new_ptr = self.copy_large_literal_bin(tail, byte_len)?;
                    self.visited.insert((space, src_idx), new_ptr);
                    return Ok(Some(new_ptr));
                }
                let data_words = byte_len.div_ceil(8);
                let obj = tail
                    .get(..1 + data_words)
                    .ok_or(GrainSnapError::HeapInvalid)?;
                let dst = self.append_words(obj)?;
                let new_ptr = RawWord::direct(TAG_BOXED, SPACE_YOUNG, dst);
                self.visited.insert((space, src_idx), new_ptr);
                Ok(Some(new_ptr))
            }
            HDR_REFC_BIN => {
                let pair = tail.get(..2).ok_or(GrainSnapError::HeapInvalid)?;
                let byte_len = RawWord::header_payload(hdr);
                let old_bin_id = pair[1].0 as u32;
                let snap_bin_id = self.copy_refc_bin(old_bin_id, byte_len)?;
                let dst = self.append_words(&[
                    RawWord::refc_bin_header(byte_len),
                    RawWord(u64::from(snap_bin_id)),
                ])?;
                let new_ptr = RawWord::direct(TAG_BOXED, SPACE_YOUNG, dst);
                self.visited.insert((space, src_idx), new_ptr);
                Ok(Some(new_ptr))
            }
            HDR_SUB_BIN => {
                let quad = tail.get(..4).ok_or(GrainSnapError::HeapInvalid)?;
                let dst = self.append_words(quad)?;
                let new_ptr = RawWord::direct(TAG_BOXED, SPACE_YOUNG, dst);
                self.visited.insert((space, src_idx), new_ptr);
                self.work.push((dst + 1, quad[1]));
                Ok(Some(new_ptr))
            }
            HDR_FLATMAP => {
                let arity = RawWord::header_payload(hdr);
                if arity > MAX_FLATMAP_ARITY {
                    return Err(GrainSnapError::HeapInvalid);
                }
                let obj = tail.get(..2 + arity).ok_or(GrainSnapError::HeapInvalid)?;
                let dst = self.append_words(obj)?;
                let new_ptr = RawWord::direct(TAG_BOXED, SPACE_YOUNG, dst);
                self.visited.insert((space, src_idx), new_ptr);
                for i in (0..arity).rev() {
                    self.work.push((dst + 2 + i, obj[2 + i]));
                }
                self.work.push((dst + 1, obj[1]));
                Ok(Some(new_ptr))
            }
            HDR_HAMT_NODE => {
                let view = decode_hamt_node(tail).ok_or(GrainSnapError::HeapInvalid)?;
                let total = RawWord::hamt_node_words(hdr);
                let obj = tail.get(..total).ok_or(GrainSnapError::HeapInvalid)?;
                let dst = self.append_words(obj)?;
                let new_ptr = RawWord::direct(TAG_BOXED, SPACE_YOUNG, dst);
                self.visited.insert((space, src_idx), new_ptr);

                let c_off = RawWord::hamt_children_offset(hdr);
                match view {
                    HamtNodeView::Champ {
                        nodemap,
                        inline_kvs,
                        subnodes,
                        ..
                    } => {
                        let kv_start = c_off + usize::from(nodemap != 0);
                        let sub_start = kv_start + inline_kvs.len();
                        for i in (0..subnodes.len()).rev() {
                            self.work.push((dst + sub_start + i, subnodes[i]));
                        }
                        for i in (0..inline_kvs.len()).rev() {
                            self.work.push((dst + kv_start + i, inline_kvs[i]));
                        }
                    }
                    HamtNodeView::Collision { inline_kvs, .. } => {
                        let kv_start = c_off + 1;
                        for i in (0..inline_kvs.len()).rev() {
                            self.work.push((dst + kv_start + i, inline_kvs[i]));
                        }
                    }
                }
                Ok(Some(new_ptr))
            }
            HDR_CLOSURE | HDR_LOCAL_REF | HDR_EXTERNAL_ID | HDR_COLD_HANDLE | HDR_MATCH_CTX
            | HDR_NATIVE_REC => Ok(None),
            _ => Err(GrainSnapError::HeapInvalid),
        }
    }

    fn run(mut self, root: RawWord) -> Result<FastPackOutcome, GrainSnapError> {
        let Some(new_root) = self.copy_node(root)? else {
            return Ok(FastPackOutcome::Ineligible);
        };
        while let Some((patch_slot, child)) = self.work.pop() {
            let Some(copied) = self.copy_node(child)? else {
                return Ok(FastPackOutcome::Ineligible);
            };
            self.words[patch_slot] = copied;
        }
        Ok(FastPackOutcome::Packed(FastLaneData {
            root: new_root,
            lane_bytes: self.lane_bytes,
            words: self.words,
            atom_names: self.atom_names,
            refc_bins: self.refc_bins,
        }))
    }
}

fn snapshot_buffer(len: usize) -> Result<Vec<u8>, GrainSnapError> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| GrainSnapError::HeapInvalid)?;
    Ok(bytes)
}

fn fast_lane_size_add(total: usize, extra: usize) -> Result<usize, GrainSnapError> {
    total
        .checked_add(extra)
        .filter(|&len| u32::try_from(len).is_ok() && len <= isize::MAX as usize)
        .ok_or(GrainSnapError::HeapInvalid)
}

fn encode_fast_lane(data: &FastLaneData) -> Result<Vec<u8>, GrainSnapError> {
    if !fast_lane_counts_fit(
        data.words.len(),
        data.atom_names.len(),
        data.refc_bins.len(),
    ) {
        return Err(GrainSnapError::HeapInvalid);
    }
    let word_count = data.words.len() as u32;
    let atom_count = data.atom_names.len() as u32;
    let refc_count = data.refc_bins.len() as u32;

    let mut out = snapshot_buffer(data.lane_bytes)?;

    out.extend_from_slice(&data.root.0.to_le_bytes());
    out.extend_from_slice(&word_count.to_le_bytes());
    out.extend_from_slice(&atom_count.to_le_bytes());
    out.extend_from_slice(&refc_count.to_le_bytes());

    for &w in &data.words {
        out.extend_from_slice(&w.0.to_le_bytes());
    }
    for (atom_id, name) in &data.atom_names {
        let len_u16 = name.len() as u16;
        out.extend_from_slice(&atom_id.to_le_bytes());
        out.extend_from_slice(&len_u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
    }
    for bin in &data.refc_bins {
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(bin);
    }
    debug_assert_eq!(out.len(), data.lane_bytes);
    Ok(out)
}

/// Packs `root` on `owner` into a `DREAM_GRAIN_SNAP_V1` container.
///
/// `root` must resolve within the region's live young/old prefixes (or the literal
/// slice selected below), with objects at their canonical start coordinates as this
/// crate produces them. Pure-data terms pack into `[RawWord]` fast-lane form
/// (evacuating `SPACE_LITERAL` and `SPACE_OLD` into `SPACE_YOUNG`); `literal_override`,
/// when given, replaces the region's literal snapshot as the `SPACE_LITERAL` source and
/// must contain whatever literals the graph references. Under
/// [`GrainSnapPackMode::DurableDualLane`], the portable `etf_wire` v131 payload is also
/// emitted; [`GrainSnapPackMode::TeleportOnly`] emits the ETF payload only when the
/// graph holds non-fast-lane terms, so a pure-data teleport container carries no ETF
/// lane. `code_digest` is an opaque digest this crate stores and compares but
/// never computes. If the reachable graph contains non-fast-lane terms (`HDR_CLOSURE`,
/// `Pid`, `Port`, `LocalRef`, `ExternalId`, `ColdHandle`, `MatchCtx`, or
/// `NativeRecord`), packing uses the portable ETF encoder and returns its error if the
/// term cannot be encoded. A fast lane that exceeds the size or count limits returns
/// [`GrainSnapError::HeapInvalid`].
///
/// Returns the container and whether it carries a fast lane.
#[allow(clippy::too_many_arguments)]
pub fn pack_grain_snapshot_v1(
    owner: &RegionOwner,
    literal_override: Option<&[RawWord]>,
    root: RawWord,
    schema: u32,
    code_digest: [u8; 32],
    mode: GrainSnapPackMode,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
) -> Result<(Vec<u8>, bool), GrainSnapError> {
    let young = owner
        .young
        .get(..owner.young_top)
        .ok_or(GrainSnapError::HeapInvalid)?;
    let old = owner
        .old
        .get(..owner.old_top)
        .ok_or(GrainSnapError::HeapInvalid)?;
    let lit = literal_override.unwrap_or(&owner.lit);
    let frozen_ceiling = u32::try_from(atoms.frozen_len()).unwrap_or(u32::MAX);

    let packer = FastPacker {
        young,
        old,
        lit,
        bins: &owner.bins,
        atoms,
        lane_bytes: FAST_LANE_HEADER_BYTES,
        words: Vec::new(),
        visited: HashMap::new(),
        atoms_seen: HashSet::new(),
        atom_names: Vec::new(),
        refc_seen: HashMap::new(),
        refc_bins: Vec::new(),
        work: Vec::new(),
    };

    let fast_bytes = match packer.run(root)? {
        FastPackOutcome::Packed(data) => Some(encode_fast_lane(&data)?),
        FastPackOutcome::Ineligible => None,
    };

    let need_etf = matches!(mode, GrainSnapPackMode::DurableDualLane) || fast_bytes.is_none();
    let etf_bytes = if need_etf {
        let read = TurnRead::new([young, old, lit, &[]], &owner.bins);
        Some(
            encode_etf_v131(
                &read,
                root,
                atoms,
                nodes,
                local_id,
                EtfEncodeOpts::default(),
            )
            .map_err(GrainSnapError::EtfEncode)?,
        )
    } else {
        None
    };

    let mut flags = 0u8;
    let fast_slice = fast_bytes.as_deref().unwrap_or(&[]);
    let etf_slice = etf_bytes.as_deref().unwrap_or(&[]);
    if fast_bytes.is_some() {
        flags |= FLAG_HAS_FAST_LANE;
    }
    if etf_bytes.is_some() {
        flags |= FLAG_HAS_PORTABLE_ETF;
    }

    let fast_len_u32 = u32::try_from(fast_slice.len()).map_err(|_| GrainSnapError::HeapInvalid)?;
    let etf_len_u32 = u32::try_from(etf_slice.len()).map_err(|_| GrainSnapError::HeapInvalid)?;

    let total_len = (OUTER_HEADER_BYTES + OUTER_TRAILER_CRC_BYTES)
        .checked_add(fast_slice.len())
        .and_then(|len| len.checked_add(etf_slice.len()))
        .ok_or(GrainSnapError::HeapInvalid)?;
    let mut out = snapshot_buffer(total_len)?;
    out.extend_from_slice(&DREAM_GRAIN_SNAP_MAGIC);
    out.push(DREAM_GRAIN_SNAP_VERSION);
    out.push(flags);
    out.extend_from_slice(&schema.to_le_bytes());
    out.extend_from_slice(&code_digest);
    out.extend_from_slice(&frozen_ceiling.to_le_bytes());
    out.extend_from_slice(&fast_len_u32.to_le_bytes());
    out.extend_from_slice(&etf_len_u32.to_le_bytes());
    out.extend_from_slice(fast_slice);
    out.extend_from_slice(etf_slice);

    let checksum = crc32c(&out);
    out.extend_from_slice(&checksum.to_le_bytes());
    Ok((out, fast_bytes.is_some()))
}

// ============================================================================
// Verification & Restore (`restore_grain_snapshot_v1`)
// ============================================================================

struct ParsedEnvelope<'a> {
    header: GrainSnapHeader,
    fast_lane: &'a [u8],
    etf_lane: &'a [u8],
}

fn read_u16_le(bytes: &[u8], off: &mut usize, ctx: &'static str) -> Result<u16, GrainSnapError> {
    let slice = bytes
        .get(*off..*off + 2)
        .ok_or(GrainSnapError::CorruptSnapshot(ctx))?;
    *off += 2;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], off: &mut usize, ctx: &'static str) -> Result<u32, GrainSnapError> {
    let slice = bytes
        .get(*off..*off + 4)
        .ok_or(GrainSnapError::CorruptSnapshot(ctx))?;
    *off += 4;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(bytes: &[u8], off: &mut usize, ctx: &'static str) -> Result<u64, GrainSnapError> {
    let slice = bytes
        .get(*off..*off + 8)
        .ok_or(GrainSnapError::CorruptSnapshot(ctx))?;
    *off += 8;
    let mut arr = [0u8; 8];
    arr.copy_from_slice(slice);
    Ok(u64::from_le_bytes(arr))
}

fn parse_and_verify_envelope(bytes: &[u8]) -> Result<ParsedEnvelope<'_>, GrainSnapError> {
    if bytes.len() < OUTER_HEADER_BYTES + OUTER_TRAILER_CRC_BYTES {
        return Err(GrainSnapError::CorruptSnapshot("frame shorter than header"));
    }
    if bytes[..8] != DREAM_GRAIN_SNAP_MAGIC {
        return Err(GrainSnapError::CorruptSnapshot("invalid snapshot magic"));
    }
    let crc_split = bytes.len() - OUTER_TRAILER_CRC_BYTES;
    let stored_crc = u32::from_le_bytes([
        bytes[crc_split],
        bytes[crc_split + 1],
        bytes[crc_split + 2],
        bytes[crc_split + 3],
    ]);
    if crc32c(&bytes[..crc_split]) != stored_crc {
        return Err(GrainSnapError::CorruptSnapshot("crc32c mismatch"));
    }

    let payload = &bytes[..crc_split];
    let version = payload[8];
    if version != DREAM_GRAIN_SNAP_VERSION {
        return Err(GrainSnapError::CorruptSnapshot("unsupported version"));
    }
    let flags = payload[9];
    if (flags & !KNOWN_FLAGS_MASK) != 0 || flags == 0 {
        return Err(GrainSnapError::CorruptSnapshot("invalid lane flags"));
    }

    let mut off = 10usize;
    let schema = read_u32_le(payload, &mut off, "schema")?;
    let mut code_digest = [0u8; 32];
    code_digest.copy_from_slice(&payload[off..off + 32]);
    off += 32;
    let frozen_atom_ceiling = read_u32_le(payload, &mut off, "frozen_atom_ceiling")?;
    let fast_lane_len = read_u32_le(payload, &mut off, "fast_lane_len")?;
    let etf_lane_len = read_u32_le(payload, &mut off, "etf_lane_len")?;

    if ((flags & FLAG_HAS_FAST_LANE) == 0 && fast_lane_len != 0)
        || ((flags & FLAG_HAS_FAST_LANE) != 0 && fast_lane_len == 0)
    {
        return Err(GrainSnapError::CorruptSnapshot(
            "fast lane flag/length mismatch",
        ));
    }
    if ((flags & FLAG_HAS_PORTABLE_ETF) == 0 && etf_lane_len != 0)
        || ((flags & FLAG_HAS_PORTABLE_ETF) != 0 && etf_lane_len == 0)
    {
        return Err(GrainSnapError::CorruptSnapshot(
            "etf lane flag/length mismatch",
        ));
    }

    let fast_end = off
        .checked_add(fast_lane_len as usize)
        .ok_or(GrainSnapError::CorruptSnapshot("fast lane length overflow"))?;
    let etf_end = fast_end
        .checked_add(etf_lane_len as usize)
        .ok_or(GrainSnapError::CorruptSnapshot("etf lane length overflow"))?;
    if etf_end != payload.len() {
        return Err(GrainSnapError::CorruptSnapshot(
            "lane lengths do not match frame",
        ));
    }

    Ok(ParsedEnvelope {
        header: GrainSnapHeader {
            version,
            flags,
            schema,
            code_digest,
            frozen_atom_ceiling,
            fast_lane_len,
            etf_lane_len,
        },
        fast_lane: &payload[off..fast_end],
        etf_lane: &payload[fast_end..etf_end],
    })
}

/// Validates the outer envelope and `CRC32C` checksum of a `DREAM_GRAIN_SNAP_V1` frame
/// without allocating into any actor heap.
pub fn inspect_grain_snapshot_v1(bytes: &[u8]) -> Result<GrainSnapHeader, GrainSnapError> {
    Ok(parse_and_verify_envelope(bytes)?.header)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ObjKind {
    Interior,
    Cons,
    Tuple(usize),
    FlatMap(usize),
    HamtHead,
    HamtInner,
    Float,
    BigInt,
    HeapBin(usize),
    RefcBin(usize),
    SubBin,
}

struct VerifiedFastLane<'a> {
    root: RawWord,
    words: Vec<RawWord>,
    delta_atoms: Vec<(u32, &'a str)>,
    refc_bins: Vec<&'a [u8]>,
    refc_slots: Vec<usize>,
    has_maps: bool,
}

fn verify_traced_word(
    w: RawWord,
    frozen_ceiling: u32,
    atom_ids: &HashSet<u32>,
    obj_kinds: &[ObjKind],
) -> Result<(), GrainSnapError> {
    if !w.is_direct_ptr() {
        match w.tag() {
            TAG_SMALL => return Ok(()),
            TAG_IMM => match w.0 & IMM_BYTE_MASK {
                IMM_NIL_TAG if w == RawWord::NIL => return Ok(()),
                IMM_EMPTY_TUPLE_TAG if w == RawWord::EMPTY_TUPLE => return Ok(()),
                IMM_ATOM_TAG => {
                    let id = w
                        .as_atom()
                        .ok_or(GrainSnapError::CorruptSnapshot("bad atom"))?;
                    if w != RawWord::atom(id) {
                        return Err(GrainSnapError::CorruptSnapshot("noncanonical atom"));
                    }
                    if id == 0 {
                        return Err(GrainSnapError::CorruptSnapshot("zero atom id"));
                    }
                    if id as usize <= BOOTSTRAP_ATOMS.len() || atom_ids.contains(&id) {
                        return Ok(());
                    }
                    if id <= frozen_ceiling {
                        return Err(GrainSnapError::IncompatibleFastLane);
                    }
                    return Err(GrainSnapError::CorruptSnapshot("unknown dynamic atom id"));
                }
                _ => return Err(GrainSnapError::CorruptSnapshot("forbidden immediate tag")),
            },
            _ => return Err(GrainSnapError::CorruptSnapshot("forbidden non-pointer tag")),
        }
    }

    if w.ptr_space() != SPACE_YOUNG {
        return Err(GrainSnapError::CorruptSnapshot(
            "non-young pointer in fast lane",
        ));
    }
    let idx = w.ptr_index();
    let kind = *obj_kinds.get(idx).ok_or(GrainSnapError::CorruptSnapshot(
        "pointer index out of bounds",
    ))?;
    match (w.tag(), kind) {
        (TAG_CONS, ObjKind::Cons) | (TAG_TUPLE, ObjKind::Tuple(_)) => Ok(()),
        (
            TAG_BOXED,
            ObjKind::FlatMap(_)
            | ObjKind::HamtHead
            | ObjKind::Float
            | ObjKind::BigInt
            | ObjKind::HeapBin(_)
            | ObjKind::RefcBin(_)
            | ObjKind::SubBin,
        ) => Ok(()),
        _ => Err(GrainSnapError::CorruptSnapshot(
            "pointer tag/target header mismatch",
        )),
    }
}

fn verify_sub_bin_range(
    words: &[RawWord],
    pos: usize,
    obj_kinds: &[ObjKind],
) -> Result<(), GrainSnapError> {
    let hdr = words[pos].0;
    let orig = words[pos + 1];
    if !orig.is_direct_ptr() || orig.tag() != TAG_BOXED || orig.ptr_space() != SPACE_YOUNG {
        return Err(GrainSnapError::CorruptSnapshot(
            "invalid sub_bin origin pointer",
        ));
    }
    let orig_bytes = match obj_kinds.get(orig.ptr_index()).copied() {
        Some(ObjKind::HeapBin(n) | ObjKind::RefcBin(n)) => n,
        _ => {
            return Err(GrainSnapError::CorruptSnapshot(
                "sub_bin must target root binary",
            ));
        }
    };
    let orig_bits = orig_bytes
        .checked_mul(8)
        .ok_or(GrainSnapError::CorruptSnapshot(
            "sub_bin origin bit overflow",
        ))?;
    let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
    let byte_off = usize::try_from(words[pos + 2].0)
        .map_err(|_| GrainSnapError::CorruptSnapshot("sub_bin offset overflow"))?;
    let byte_len = usize::try_from(words[pos + 3].0)
        .map_err(|_| GrainSnapError::CorruptSnapshot("sub_bin length overflow"))?;
    let base_bit_off = byte_off
        .checked_mul(8)
        .and_then(|b| b.checked_add(usize::from(bit_off_rem)))
        .ok_or(GrainSnapError::CorruptSnapshot(
            "sub_bin bit offset overflow",
        ))?;
    let total_bits = byte_len
        .checked_mul(8)
        .and_then(|b| b.checked_add(usize::from(bit_len_rem)))
        .ok_or(GrainSnapError::CorruptSnapshot(
            "sub_bin bit length overflow",
        ))?;
    let end_bits = base_bit_off
        .checked_add(total_bits)
        .ok_or(GrainSnapError::CorruptSnapshot(
            "sub_bin bit range overflow",
        ))?;
    if end_bits > orig_bits {
        return Err(GrainSnapError::CorruptSnapshot(
            "sub_bin range exceeds origin binary",
        ));
    }
    Ok(())
}

fn verify_hamt_subnodes(
    words: &[RawWord],
    pos: usize,
    obj_kinds: &[ObjKind],
) -> Result<(), GrainSnapError> {
    let total = RawWord::hamt_node_words(words[pos].0);
    let view = decode_hamt_node(&words[pos..pos + total])
        .ok_or(GrainSnapError::CorruptSnapshot("invalid hamt node"))?;
    if let HamtNodeView::Champ { subnodes, .. } = view {
        for &sub in subnodes {
            if !sub.is_direct_ptr() || sub.tag() != TAG_BOXED || sub.ptr_space() != SPACE_YOUNG {
                return Err(GrainSnapError::CorruptSnapshot(
                    "invalid hamt subnode pointer",
                ));
            }
            let sub_idx = sub.ptr_index();
            if !matches!(obj_kinds.get(sub_idx), Some(ObjKind::HamtInner)) {
                return Err(GrainSnapError::CorruptSnapshot(
                    "hamt subnode target mismatch",
                ));
            }
        }
    }
    Ok(())
}

fn push_dag_child(
    stack: &mut Vec<(usize, bool)>,
    color: &[u8],
    child: RawWord,
) -> Result<(), GrainSnapError> {
    if !child.is_direct_ptr() {
        return Ok(());
    }
    let idx = child.ptr_index();
    match color.get(idx).copied() {
        Some(1) => Err(GrainSnapError::CorruptSnapshot(
            "cyclic term graph in fast lane",
        )),
        Some(0) => {
            stack.push((idx, false));
            Ok(())
        }
        Some(_) => Ok(()),
        None => Err(GrainSnapError::CorruptSnapshot(
            "pointer index out of bounds",
        )),
    }
}

fn verify_acyclic_dag(
    words: &[RawWord],
    root: RawWord,
    obj_kinds: &[ObjKind],
) -> Result<(), GrainSnapError> {
    let mut color = vec![0u8; words.len()];
    let mut stack = Vec::new();
    // Bottom-up pair totals per trie node, allocated only when the lane holds one.
    let mut pair_totals = obj_kinds
        .iter()
        .any(|kind| matches!(kind, ObjKind::HamtHead | ObjKind::HamtInner))
        .then(|| vec![0u64; words.len()]);

    let mut run_dfs = |start_idx: usize| -> Result<(), GrainSnapError> {
        if color[start_idx] != 0 {
            return Ok(());
        }
        stack.push((start_idx, false));
        while let Some((idx, exiting)) = stack.pop() {
            if exiting {
                // Completed nodes store 2 plus the longest path through trie edges.
                // A shared subtree contributes the same height to every parent.
                let mut height = 0;
                let mut pairs = 0u64;
                if matches!(obj_kinds[idx], ObjKind::HamtHead | ObjKind::HamtInner) {
                    let total = RawWord::hamt_node_words(words[idx].0);
                    match decode_hamt_node(&words[idx..idx + total]) {
                        Some(HamtNodeView::Champ {
                            inline_kvs,
                            subnodes,
                            ..
                        }) => {
                            pairs += (inline_kvs.len() / 2) as u64;
                            for &sub in subnodes {
                                height = height.max(color[sub.ptr_index()] - 2 + 1);
                                pairs += pair_totals.as_ref().map_or(0, |t| t[sub.ptr_index()]);
                            }
                        }
                        Some(HamtNodeView::Collision { pair_cnt, .. }) => {
                            pairs += pair_cnt as u64;
                        }
                        None => {}
                    }
                }
                if usize::from(height) > HAMT_MAX_PATH {
                    return Err(GrainSnapError::CorruptSnapshot("hamt depth exceeds limit"));
                }
                color[idx] = height + 2;
                if let Some(totals) = pair_totals.as_mut() {
                    totals[idx] = pairs;
                }
                continue;
            }
            match color[idx] {
                2.. => continue,
                1 => {
                    return Err(GrainSnapError::CorruptSnapshot(
                        "cyclic term graph in fast lane",
                    ));
                }
                _ => {}
            }
            color[idx] = 1;
            stack.push((idx, true));

            match obj_kinds[idx] {
                ObjKind::Cons => {
                    push_dag_child(&mut stack, &color, words[idx])?;
                    push_dag_child(&mut stack, &color, words[idx + 1])?;
                }
                ObjKind::Tuple(arity) => {
                    for i in 0..arity {
                        push_dag_child(&mut stack, &color, words[idx + 1 + i])?;
                    }
                }
                ObjKind::FlatMap(arity) => {
                    push_dag_child(&mut stack, &color, words[idx + 1])?;
                    for i in 0..arity {
                        push_dag_child(&mut stack, &color, words[idx + 2 + i])?;
                    }
                }
                ObjKind::HamtHead | ObjKind::HamtInner => {
                    let total = RawWord::hamt_node_words(words[idx].0);
                    let view = decode_hamt_node(&words[idx..idx + total])
                        .ok_or(GrainSnapError::CorruptSnapshot("invalid hamt node"))?;
                    match view {
                        HamtNodeView::Champ {
                            inline_kvs,
                            subnodes,
                            ..
                        } => {
                            for &kv in inline_kvs {
                                push_dag_child(&mut stack, &color, kv)?;
                            }
                            for &sub in subnodes {
                                push_dag_child(&mut stack, &color, sub)?;
                            }
                        }
                        HamtNodeView::Collision { inline_kvs, .. } => {
                            for &kv in inline_kvs {
                                push_dag_child(&mut stack, &color, kv)?;
                            }
                        }
                    }
                }
                ObjKind::SubBin => {
                    push_dag_child(&mut stack, &color, words[idx + 1])?;
                }
                ObjKind::Float
                | ObjKind::BigInt
                | ObjKind::HeapBin(_)
                | ObjKind::RefcBin(_)
                | ObjKind::Interior => {}
            }
        }
        Ok(())
    };

    if root.is_direct_ptr() {
        run_dfs(root.ptr_index())?;
    }
    for (idx, kind) in obj_kinds.iter().enumerate() {
        if *kind != ObjKind::Interior {
            run_dfs(idx)?;
        }
    }

    // Every head's declared entry count must equal the pairs its subtrie holds.
    if let Some(totals) = &pair_totals {
        for (idx, kind) in obj_kinds.iter().enumerate() {
            if let ObjKind::HamtHead = kind {
                let size = words[idx + 1]
                    .as_small()
                    .ok_or(GrainSnapError::CorruptSnapshot("hamt head missing size"))?;
                if u64::try_from(size) != Ok(totals[idx]) {
                    return Err(GrainSnapError::CorruptSnapshot(
                        "hamt head size disagrees with entries",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn fast_lane_counts_fit(words: usize, atoms: usize, bins: usize) -> bool {
    words <= MAX_FAST_LANE_WORDS && atoms <= MAX_DELTA_ATOMS && bins <= MAX_REFC_BINS
}

fn parse_and_verify_fast_lane<'a>(
    fast_bytes: &'a [u8],
    frozen_ceiling: u32,
    atoms: &AtomTable,
) -> Result<VerifiedFastLane<'a>, GrainSnapError> {
    if fast_bytes.len() < FAST_LANE_HEADER_BYTES {
        return Err(GrainSnapError::CorruptSnapshot(
            "truncated fast lane header",
        ));
    }
    let mut off = 0usize;
    let root = RawWord(read_u64_le(fast_bytes, &mut off, "root_word")?);
    let word_count = read_u32_le(fast_bytes, &mut off, "word_count")? as usize;
    let atom_count = read_u32_le(fast_bytes, &mut off, "atom_name_count")? as usize;
    let refc_count = read_u32_le(fast_bytes, &mut off, "refc_bin_count")? as usize;

    if !fast_lane_counts_fit(word_count, atom_count, refc_count) {
        return Err(GrainSnapError::CorruptSnapshot(
            "fast lane count exceeds hard cap",
        ));
    }

    let words_bytes_len = word_count
        .checked_mul(8)
        .ok_or(GrainSnapError::CorruptSnapshot("words byte len overflow"))?;
    let words_slice = fast_bytes
        .get(off..off + words_bytes_len)
        .ok_or(GrainSnapError::CorruptSnapshot("truncated fast lane words"))?;
    off += words_bytes_len;

    let mut words = Vec::with_capacity(word_count);
    let (word_chunks, _) = words_slice.as_chunks::<8>();
    for chunk in word_chunks {
        words.push(RawWord(u64::from_le_bytes(*chunk)));
    }

    // Minimum metadata extents: each atom record needs at least its 4-byte id plus
    // 2-byte name length, each refc record its 4-byte length. Reject declared counts
    // whose minima cannot fit the remaining lane before staging any allocation.
    if atom_count.saturating_mul(6) > fast_bytes.len() - off {
        return Err(GrainSnapError::CorruptSnapshot(
            "atom table extent exceeds lane",
        ));
    }
    if refc_count.saturating_mul(4) > fast_bytes.len() - off {
        return Err(GrainSnapError::CorruptSnapshot(
            "refc table extent exceeds lane",
        ));
    }
    let mut delta_atoms = Vec::with_capacity(atom_count);
    let mut atom_ids = HashSet::with_capacity(atom_count);
    for _ in 0..atom_count {
        let old_id = read_u32_le(fast_bytes, &mut off, "recorded atom id")?;
        if old_id as usize <= BOOTSTRAP_ATOMS.len() || !atom_ids.insert(old_id) {
            return Err(GrainSnapError::CorruptSnapshot(
                "invalid or duplicate recorded atom id",
            ));
        }
        let name_len = usize::from(read_u16_le(fast_bytes, &mut off, "atom name len")?);
        let name_bytes = fast_bytes
            .get(off..off + name_len)
            .ok_or(GrainSnapError::CorruptSnapshot("truncated atom name"))?;
        off += name_len;
        let name = core::str::from_utf8(name_bytes)
            .map_err(|_| GrainSnapError::CorruptSnapshot("non-utf8 atom name"))?;
        if old_id <= frozen_ceiling {
            if atoms.frozen_base().get_str(old_id) != Some(name) {
                return Err(GrainSnapError::IncompatibleFastLane);
            }
        } else {
            delta_atoms.push((old_id, name));
        }
    }

    if refc_count.saturating_mul(4) > fast_bytes.len() - off {
        return Err(GrainSnapError::CorruptSnapshot(
            "refc table extent exceeds lane",
        ));
    }
    let mut refc_bins = Vec::with_capacity(refc_count);
    for _ in 0..refc_count {
        let bin_len = read_u32_le(fast_bytes, &mut off, "refc bin len")? as usize;
        let bin_bytes = fast_bytes
            .get(off..)
            .and_then(|tail| tail.get(..bin_len))
            .ok_or(GrainSnapError::CorruptSnapshot(
                "truncated refc bin payload",
            ))?;
        off += bin_len;
        refc_bins.push(bin_bytes);
    }

    if off != fast_bytes.len() {
        return Err(GrainSnapError::CorruptSnapshot(
            "trailing bytes in fast lane",
        ));
    }

    // Pass 1: validate linear object boundaries and header invariants across `words[0..word_count]`.
    let mut obj_kinds = vec![ObjKind::Interior; word_count];
    let mut refc_slots = Vec::new();
    let mut has_maps = false;
    let mut pos = 0usize;
    while pos < word_count {
        let w = words[pos];
        if w.tag() != TAG_HEADER {
            if pos + 2 > word_count {
                return Err(GrainSnapError::CorruptSnapshot("truncated cons cell"));
            }
            obj_kinds[pos] = ObjKind::Cons;
            pos += 2;
            continue;
        }
        let hdr = w.0;
        let subtag = hdr & HDR_SUBTAG_MASK;
        let layout = decode_header_layout(hdr)
            .ok_or(GrainSnapError::CorruptSnapshot("unknown header subtag"))?;
        if layout.total_words == 0 || pos + layout.total_words > word_count {
            return Err(GrainSnapError::CorruptSnapshot(
                "object header exceeds word bounds",
            ));
        }
        match subtag {
            HDR_TUPLE => {
                let arity = RawWord::header_payload(hdr);
                obj_kinds[pos] = ObjKind::Tuple(arity);
            }
            HDR_FLATMAP => {
                let arity = RawWord::header_payload(hdr);
                if arity > MAX_FLATMAP_ARITY {
                    return Err(GrainSnapError::CorruptSnapshot("flatmap arity exceeds 32"));
                }
                obj_kinds[pos] = ObjKind::FlatMap(arity);
                has_maps = true;
            }
            HDR_HAMT_NODE => {
                let view = decode_hamt_node(&words[pos..pos + layout.total_words])
                    .ok_or(GrainSnapError::CorruptSnapshot("malformed hamt node"))?;
                if matches!(view, HamtNodeView::Champ { is_head: true, .. }) {
                    let size = words[pos + 1]
                        .as_small()
                        .ok_or(GrainSnapError::CorruptSnapshot("hamt head missing size"))?;
                    if size < 0 {
                        return Err(GrainSnapError::CorruptSnapshot("negative hamt size"));
                    }
                    obj_kinds[pos] = ObjKind::HamtHead;
                    has_maps = true;
                } else {
                    obj_kinds[pos] = ObjKind::HamtInner;
                }
            }
            HDR_FLOAT => {
                if RawWord::header_payload(hdr) != 0 || HeaderWord(hdr).flags() != 0 {
                    return Err(GrainSnapError::CorruptSnapshot("invalid float header"));
                }
                obj_kinds[pos] = ObjKind::Float;
            }
            HDR_BIG_INT => {
                let limb_count = RawWord::header_payload(hdr);
                if limb_count == 0 {
                    return Err(GrainSnapError::CorruptSnapshot("zero-limb bigint"));
                }
                if words[pos + layout.total_words - 1].0 == 0 {
                    return Err(GrainSnapError::CorruptSnapshot("zero top bigint limb"));
                }
                obj_kinds[pos] = ObjKind::BigInt;
            }
            HDR_HEAP_BIN => {
                let byte_len = RawWord::header_payload(hdr);
                if byte_len > ON_HEAP_BIN_LIMIT {
                    return Err(GrainSnapError::CorruptSnapshot(
                        "heap_bin exceeds 64-byte inline limit",
                    ));
                }
                obj_kinds[pos] = ObjKind::HeapBin(byte_len);
            }
            HDR_REFC_BIN => {
                let byte_len = RawWord::header_payload(hdr);
                let bin_idx = usize::try_from(words[pos + 1].0)
                    .map_err(|_| GrainSnapError::CorruptSnapshot("refc bin index overflow"))?;
                let backing = refc_bins
                    .get(bin_idx)
                    .ok_or(GrainSnapError::CorruptSnapshot(
                        "refc bin index out of range",
                    ))?;
                if byte_len > backing.len() {
                    return Err(GrainSnapError::CorruptSnapshot(
                        "refc bin byte_len exceeds data",
                    ));
                }
                obj_kinds[pos] = ObjKind::RefcBin(byte_len);
                refc_slots.push(pos);
            }
            HDR_SUB_BIN => {
                obj_kinds[pos] = ObjKind::SubBin;
            }
            _ => {
                return Err(GrainSnapError::CorruptSnapshot(
                    "forbidden header in fast lane",
                ));
            }
        }
        pos += layout.total_words;
    }

    // Pass 2: validate `root` and every traced word / structural constraint.
    verify_traced_word(root, frozen_ceiling, &atom_ids, &obj_kinds)?;
    pos = 0;
    while pos < word_count {
        match obj_kinds[pos] {
            ObjKind::Cons => {
                verify_traced_word(words[pos], frozen_ceiling, &atom_ids, &obj_kinds)?;
                verify_traced_word(words[pos + 1], frozen_ceiling, &atom_ids, &obj_kinds)?;
                pos += 2;
            }
            ObjKind::Tuple(arity) => {
                for i in 0..arity {
                    verify_traced_word(words[pos + 1 + i], frozen_ceiling, &atom_ids, &obj_kinds)?;
                }
                pos += 1 + arity;
            }
            ObjKind::FlatMap(arity) => {
                let flags = HeaderWord(words[pos].0).flags();
                let kt = words[pos + 1];
                if arity == 0 {
                    if kt.0 != EMPTY_TUPLE_RAW {
                        return Err(GrainSnapError::CorruptSnapshot(
                            "empty flatmap must reference empty tuple",
                        ));
                    }
                } else {
                    if !kt.is_direct_ptr() || kt.tag() != TAG_TUPLE || kt.ptr_space() != SPACE_YOUNG
                    {
                        return Err(GrainSnapError::CorruptSnapshot(
                            "invalid flatmap keys pointer",
                        ));
                    }
                    if !matches!(obj_kinds.get(kt.ptr_index()), Some(ObjKind::Tuple(k)) if *k == arity)
                    {
                        return Err(GrainSnapError::CorruptSnapshot(
                            "flatmap keys arity mismatch",
                        ));
                    }
                    if (flags & FLATMAP_FLAG_ALL_ATOMS) != 0 {
                        let kt_base = kt.ptr_index() + 1;
                        for i in 0..arity {
                            if !words[kt_base + i].is_atom() {
                                return Err(GrainSnapError::CorruptSnapshot(
                                    "flatmap ALL_ATOMS flag set on non-atom key",
                                ));
                            }
                        }
                    }
                }
                for i in 0..arity {
                    verify_traced_word(words[pos + 2 + i], frozen_ceiling, &atom_ids, &obj_kinds)?;
                }
                pos += 2 + arity;
            }
            ObjKind::HamtHead | ObjKind::HamtInner => {
                let hdr = words[pos].0;
                let total = RawWord::hamt_node_words(hdr);
                let view = decode_hamt_node(&words[pos..pos + total])
                    .ok_or(GrainSnapError::CorruptSnapshot("invalid hamt node"))?;
                match view {
                    HamtNodeView::Champ { inline_kvs, .. } => {
                        for &kv in inline_kvs {
                            verify_traced_word(kv, frozen_ceiling, &atom_ids, &obj_kinds)?;
                        }
                        verify_hamt_subnodes(&words, pos, &obj_kinds)?;
                    }
                    HamtNodeView::Collision { inline_kvs, .. } => {
                        for &kv in inline_kvs {
                            verify_traced_word(kv, frozen_ceiling, &atom_ids, &obj_kinds)?;
                        }
                    }
                }
                pos += total;
            }
            ObjKind::SubBin => {
                verify_sub_bin_range(&words, pos, &obj_kinds)?;
                pos += 4;
            }
            ObjKind::Float | ObjKind::BigInt | ObjKind::HeapBin(_) | ObjKind::RefcBin(_) => {
                let layout = decode_header_layout(words[pos].0)
                    .ok_or(GrainSnapError::CorruptSnapshot("invalid scalar header"))?;
                pos += layout.total_words;
            }
            ObjKind::Interior => {
                return Err(GrainSnapError::CorruptSnapshot("unaligned object walk"));
            }
        }
    }

    verify_acyclic_dag(&words, root, &obj_kinds)?;

    Ok(VerifiedFastLane {
        root,
        words,
        delta_atoms,
        refc_bins,
        refc_slots,
        has_maps,
    })
}

fn patch_word_if_needed(w: RawWord, base_idx: usize, atom_remap: &HashMap<u32, u32>) -> RawWord {
    if w.is_direct_ptr() {
        return RawWord::direct(w.tag(), SPACE_YOUNG, base_idx + w.ptr_index());
    }
    if let Some(id) = w.as_atom()
        && let Some(&new_id) = atom_remap.get(&id)
    {
        return RawWord::atom(new_id);
    }
    w
}

fn patch_restored_words(slice: &mut [RawWord], base_idx: usize, atom_remap: &HashMap<u32, u32>) {
    let mut pos = 0usize;
    while pos < slice.len() {
        let w = slice[pos];
        if w.tag() != TAG_HEADER {
            slice[pos] = patch_word_if_needed(slice[pos], base_idx, atom_remap);
            slice[pos + 1] = patch_word_if_needed(slice[pos + 1], base_idx, atom_remap);
            pos += 2;
            continue;
        }
        let hdr = w.0;
        let subtag = hdr & HDR_SUBTAG_MASK;
        let Some(layout) = decode_header_layout(hdr) else {
            break;
        };
        if subtag == HDR_HAMT_NODE {
            let c_off = RawWord::hamt_children_offset(hdr);
            let skip_meta =
                if let Some(view) = decode_hamt_node(&slice[pos..pos + layout.total_words]) {
                    match view {
                        HamtNodeView::Champ { nodemap, .. } => usize::from(nodemap != 0),
                        HamtNodeView::Collision { .. } => 1,
                    }
                } else {
                    0
                };
            for slot in &mut slice[pos + c_off + skip_meta..pos + layout.total_words] {
                *slot = patch_word_if_needed(*slot, base_idx, atom_remap);
            }
        } else {
            for slot in &mut slice[pos + layout.traced_start..pos + layout.traced_end] {
                *slot = patch_word_if_needed(*slot, base_idx, atom_remap);
            }
        }
        pos += layout.total_words;
    }
}

fn push_snap_child(
    stack: &mut Vec<(usize, bool)>,
    color: &[u8],
    child: RawWord,
    base_idx: usize,
    snap_end: usize,
) {
    if !child.is_direct_ptr() {
        return;
    }
    let idx = child.ptr_index();
    if idx < base_idx || idx >= snap_end {
        return;
    }
    if color[idx - base_idx] == 0 {
        stack.push((idx, false));
    }
}

fn collect_snap_post_order(
    target: &RegionOwner,
    root: RawWord,
    base_idx: usize,
    word_len: usize,
) -> Result<Vec<usize>, GrainSnapError> {
    let snap_end = base_idx + word_len;
    let young_ro = target
        .young
        .get(..snap_end)
        .ok_or(GrainSnapError::HeapInvalid)?;
    let old_ro = target
        .old
        .get(..target.old_top)
        .ok_or(GrainSnapError::HeapInvalid)?;
    let read = TurnRead::new([young_ro, old_ro, &target.lit, &[]], &target.bins);

    let mut color = vec![0u8; word_len];
    let mut stack = Vec::new();
    let mut post_order = Vec::new();

    let mut visit_root = |start_idx: usize| -> Result<(), GrainSnapError> {
        if start_idx < base_idx || start_idx >= snap_end || color[start_idx - base_idx] != 0 {
            return Ok(());
        }
        stack.push((start_idx, false));
        while let Some((idx, exiting)) = stack.pop() {
            let rel = idx - base_idx;
            let w = young_ro[idx];
            if exiting {
                color[rel] = 2;
                let keep = if w.tag() != TAG_HEADER {
                    true
                } else {
                    matches!(
                        w.0 & HDR_SUBTAG_MASK,
                        HDR_TUPLE | HDR_FLATMAP | HDR_HAMT_NODE
                    )
                };
                if keep {
                    post_order.push(idx);
                }
                continue;
            }
            if color[rel] != 0 {
                continue;
            }
            color[rel] = 1;
            stack.push((idx, true));

            if w.tag() != TAG_HEADER {
                push_snap_child(&mut stack, &color, young_ro[idx], base_idx, snap_end);
                push_snap_child(&mut stack, &color, young_ro[idx + 1], base_idx, snap_end);
                continue;
            }
            let hdr = w.0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_TUPLE => {
                    let arity = RawWord::header_payload(hdr);
                    for i in 0..arity {
                        push_snap_child(
                            &mut stack,
                            &color,
                            young_ro[idx + 1 + i],
                            base_idx,
                            snap_end,
                        );
                    }
                }
                HDR_FLATMAP => {
                    let arity = RawWord::header_payload(hdr);
                    push_snap_child(&mut stack, &color, young_ro[idx + 1], base_idx, snap_end);
                    for i in 0..arity {
                        push_snap_child(
                            &mut stack,
                            &color,
                            young_ro[idx + 2 + i],
                            base_idx,
                            snap_end,
                        );
                    }
                }
                HDR_HAMT_NODE => {
                    let view =
                        decode_hamt_node(&young_ro[idx..]).ok_or(GrainSnapError::HeapInvalid)?;
                    if matches!(view, HamtNodeView::Champ { is_head: true, .. }) {
                        let ptr = RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx);
                        crate::hamt::for_each_hamt_pair_raw(&read, ptr, |k, v| {
                            push_snap_child(&mut stack, &color, k, base_idx, snap_end);
                            push_snap_child(&mut stack, &color, v, base_idx, snap_end);
                        })
                        .ok_or(GrainSnapError::HeapInvalid)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    };

    if root.is_direct_ptr() {
        visit_root(root.ptr_index())?;
    }
    let mut pos = base_idx;
    while pos < snap_end {
        let w = young_ro[pos];
        if w.tag() != TAG_HEADER {
            visit_root(pos)?;
            pos += 2;
            continue;
        }
        let layout = decode_header_layout(w.0).ok_or(GrainSnapError::HeapInvalid)?;
        let is_hamt_inner = (w.0 & HDR_SUBTAG_MASK) == HDR_HAMT_NODE
            && !matches!(
                decode_hamt_node(&young_ro[pos..pos + layout.total_words]),
                Some(HamtNodeView::Champ { is_head: true, .. })
            );
        if !is_hamt_inner {
            visit_root(pos)?;
        }
        pos += layout.total_words;
    }

    Ok(post_order)
}

fn rekey_remapped_maps_in_young(
    target: &mut RegionOwner,
    atoms: &AtomTable,
    root: &mut RawWord,
    base_idx: usize,
    word_len: usize,
) -> Result<(), GrainSnapError> {
    let post_order = collect_snap_post_order(target, *root, base_idx, word_len)?;
    let mut hamt_remap: HashMap<RawWord, RawWord> = HashMap::new();

    for idx in post_order {
        let w = target.young[idx];
        if w.tag() != TAG_HEADER {
            for slot in 0..2 {
                if let Some(&new_ptr) = hamt_remap.get(&target.young[idx + slot]) {
                    target.young[idx + slot] = new_ptr;
                }
            }
            continue;
        }

        let hdr = w.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_TUPLE => {
                let arity = RawWord::header_payload(hdr);
                for i in 0..arity {
                    if let Some(&new_ptr) = hamt_remap.get(&target.young[idx + 1 + i]) {
                        target.young[idx + 1 + i] = new_ptr;
                    }
                }
            }
            HDR_FLATMAP => {
                let arity = RawWord::header_payload(hdr);
                if arity == 0 {
                    continue;
                }
                let kt_idx = target.young[idx + 1].ptr_index();
                let mut pairs = Vec::with_capacity(arity);
                for i in 0..arity {
                    let k = target.young[kt_idx + 1 + i];
                    let v = target.young[idx + 2 + i];
                    let k_mapped = hamt_remap.get(&k).copied().unwrap_or(k);
                    let v_mapped = hamt_remap.get(&v).copied().unwrap_or(v);
                    pairs.push((k_mapped, v_mapped));
                }

                // Reserve up front so `alloc_flatmap_keys` never spills or runs `collect_minor`.
                target.reserve_young(1 + arity);
                let ((), overflow) = target
                    .with_heap_mut(|heap| {
                        if arity > 1 {
                            if pairs.iter().all(|(k, _)| k.is_atom()) {
                                pairs.sort_unstable_by_key(|(k, _)| k.0);
                            } else {
                                pairs.sort_by(|(ka, _), (kb, _)| {
                                    beam_cmp_in_heap(heap, Some(atoms), *ka, *kb, true)
                                });
                            }
                        }
                        let sorted_keys: Vec<RawWord> = pairs.iter().map(|(k, _)| *k).collect();
                        let new_flags = compute_flatmap_flags(&sorted_keys);
                        let new_kt = alloc_flatmap_keys(heap, &sorted_keys);
                        heap.young[idx] = RawWord::flatmap_header(arity, new_flags);
                        heap.young[idx + 1] = new_kt;
                        for (i, &(_, v)) in pairs.iter().enumerate() {
                            heap.young[idx + 2 + i] = v;
                        }
                    })
                    .ok_or(GrainSnapError::HeapInvalid)?;
                if overflow.is_some() {
                    return Err(GrainSnapError::HeapInvalid);
                }
            }
            HDR_HAMT_NODE => {
                let old_ptr = RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx);
                let mut pairs = Vec::new();
                {
                    let young_ro = target
                        .young
                        .get(..target.young_top)
                        .ok_or(GrainSnapError::HeapInvalid)?;
                    let old_ro = target
                        .old
                        .get(..target.old_top)
                        .ok_or(GrainSnapError::HeapInvalid)?;
                    let read = TurnRead::new([young_ro, old_ro, &target.lit, &[]], &target.bins);
                    crate::hamt::for_each_hamt_pair_raw(&read, old_ptr, |k, v| {
                        let k_mapped = hamt_remap.get(&k).copied().unwrap_or(k);
                        let v_mapped = hamt_remap.get(&v).copied().unwrap_or(v);
                        pairs.push((k_mapped, v_mapped));
                    })
                    .ok_or(GrainSnapError::HeapInvalid)?;
                }

                pairs.sort_by(|(ka, _), (kb, _)| {
                    let young_ro = &target.young[..target.young_top];
                    let old_ro = &target.old[..target.old_top];
                    let read = TurnRead::new([young_ro, old_ro, &target.lit, &[]], &target.bins);
                    crate::compare::beam_cmp(read, Some(atoms), *ka, *kb, true)
                });

                // Reserve staging capacity so `alloc_hamt_from_pairs` never spills or runs
                // `collect_minor` mid-rekey; the young region may grow geometrically past the
                // requested free words, and the replaced trie's words stay until the next
                // collection reclaims them.
                let est_words = pairs.len().saturating_mul(64).saturating_add(128);
                target.reserve_young(est_words);
                let (new_ptr, overflow) = target
                    .with_heap_mut(|heap| alloc_hamt_from_pairs(heap, Some(atoms), &pairs))
                    .ok_or(GrainSnapError::HeapInvalid)?;
                if overflow.is_some() {
                    return Err(GrainSnapError::HeapInvalid);
                }
                hamt_remap.insert(old_ptr, new_ptr);
            }
            _ => {}
        }
    }

    if let Some(&new_root) = hamt_remap.get(root) {
        *root = new_root;
    }
    Ok(())
}

fn materialize_fast_lane(
    verified: VerifiedFastLane<'_>,
    target: &mut RegionOwner,
    atoms: &AtomTable,
) -> Result<RawWord, GrainSnapError> {
    let VerifiedFastLane {
        mut root,
        mut words,
        delta_atoms,
        refc_bins,
        refc_slots,
        has_maps,
    } = verified;

    // 1. Intern dynamic atoms before mutating the target heap. The atom table is append-only.
    let mut atom_remap: HashMap<u32, u32> = HashMap::new();
    for (old_id, name) in delta_atoms {
        let new_id = atoms
            .try_intern(name)
            .map_err(|_: AtomTableFull| GrainSnapError::AtomTableFull)?;
        if new_id != old_id {
            atom_remap.insert(old_id, new_id);
        }
    }

    // 2. Register off-heap `RefcBin` slices and patch slot IDs before copying `words`.
    if !refc_bins.is_empty() {
        let mut bin_id_remap = Vec::with_capacity(refc_bins.len());
        for bytes in &refc_bins {
            let new_bin_id = target.bins.alloc_shared_bytes(bytes);
            target.bin_vheap_young = target
                .bin_vheap_young
                .saturating_add(vheap_charge(bytes.len()));
            bin_id_remap.push(new_bin_id);
        }
        for pos in refc_slots {
            let old_slot = words[pos + 1].0 as usize;
            words[pos + 1] = RawWord(bin_id_remap[old_slot] as u64);
        }
    }

    // 3. Copy `[RawWord]` slice into `target.young` (`memcpy` when `base_idx == 0` and no remap).
    let base_idx = target.young_top;
    let word_len = words.len();
    if word_len > 0 {
        target.reserve_young(word_len);
        target.young[base_idx..base_idx + word_len].copy_from_slice(&words);
        target.young_top = base_idx + word_len;
    }

    let any_atom_remapped = !atom_remap.is_empty();
    if base_idx > 0 || any_atom_remapped {
        root = patch_word_if_needed(root, base_idx, &atom_remap);
        if word_len > 0 {
            patch_restored_words(
                &mut target.young[base_idx..base_idx + word_len],
                base_idx,
                &atom_remap,
            );
        }
    }

    if any_atom_remapped && has_maps {
        rekey_remapped_maps_in_young(target, atoms, &mut root, base_idx, word_len)?;
    }

    Ok(root)
}

/// Verifies and restores a `DREAM_GRAIN_SNAP_V1` frame into `target`.
///
/// Fast-lane restore activates when `FLAG_HAS_FAST_LANE` is present and both
/// `code_digest` and `frozen_atom_ceiling` match `expected_code_digest` and
/// `atoms.frozen_len()`, and the names at all referenced frozen atom IDs agree.
/// Lane *selection* falls back: if the fast lane is incompatible — including a frozen
/// atom-name mismatch discovered while verifying the graph — the portable ETF lane can
/// restore into an empty target heap. Once a compatible fast lane is selected, its
/// further verification or materialization failure is returned directly without an
/// ETF fallback.
/// Portable restore may collect with only the decoded root. The fast lane verifies its
/// graph before materializing, staging and materializing the whole word region —
/// including objects the root does not reach — with per-lane count caps and every
/// record's extent bounds-checked before its backing storage is staged. Atom interning
/// is append-only, so atoms interned before a restore error remain in the table. A
/// fast-lane rekey error can leave unreachable allocations in the target.
pub fn restore_grain_snapshot_v1(
    bytes: &[u8],
    target: &mut RegionOwner,
    expected_code_digest: [u8; 32],
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    etf_opts: EtfDecodeOpts,
) -> Result<RestoredGrainSnap, GrainSnapError> {
    let parsed = parse_and_verify_envelope(bytes)?;
    let hdr = parsed.header;
    let target_frozen_ceiling = u32::try_from(atoms.frozen_len()).unwrap_or(u32::MAX);

    let fast_compatible = (hdr.flags & FLAG_HAS_FAST_LANE) != 0
        && hdr.code_digest == expected_code_digest
        && hdr.frozen_atom_ceiling == target_frozen_ceiling;

    if fast_compatible {
        match parse_and_verify_fast_lane(parsed.fast_lane, hdr.frozen_atom_ceiling, atoms) {
            Ok(verified) => {
                let root = materialize_fast_lane(verified, target, atoms)?;
                return Ok(RestoredGrainSnap {
                    root,
                    schema: hdr.schema,
                    lane: SnapLane::FastLane,
                });
            }
            Err(GrainSnapError::IncompatibleFastLane) => {}
            Err(err) => return Err(err),
        }
    }

    if (hdr.flags & FLAG_HAS_PORTABLE_ETF) != 0 {
        if target.young_top != 0 || target.old_top != 0 {
            return Err(GrainSnapError::HeapInvalid);
        }
        let (decoded_res, overflow) = target
            .with_heap_mut(|heap| {
                decode_etf_v131_to_heap(
                    parsed.etf_lane,
                    heap,
                    atoms,
                    nodes,
                    local_id,
                    None,
                    etf_opts,
                )
            })
            .ok_or(GrainSnapError::HeapInvalid)?;
        let mut root = decoded_res.map_err(GrainSnapError::EtfDecode)?.root;
        if overflow.is_some() {
            target.collect_minor(core::slice::from_mut(&mut root), overflow.as_ref());
        }
        return Ok(RestoredGrainSnap {
            root,
            schema: hdr.schema,
            lane: SnapLane::PortableEtf,
        });
    }

    Err(GrainSnapError::IncompatibleFastLane)
}

#[cfg(test)]
#[test]
fn grain_snap_writer_rejects_reader_count_limit() {
    let data = FastLaneData {
        root: RawWord::NIL,
        lane_bytes: FAST_LANE_HEADER_BYTES + (MAX_REFC_BINS + 1) * 4,
        words: Vec::new(),
        atom_names: Vec::new(),
        refc_bins: vec![Vec::new(); MAX_REFC_BINS + 1],
    };
    assert!(matches!(
        encode_fast_lane(&data),
        Err(GrainSnapError::HeapInvalid)
    ));
}
