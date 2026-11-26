#![forbid(unsafe_code)]

//! Deterministic, zero-copy-friendly pre-indexed base atom table (`FrozenAtomBase`).
//!
//! `FrozenAtomBase` assigns:
//! - `1..=48`: DREAM's canonical [`BOOTSTRAP_ATOMS`] in exact index order so every
//!   `const fn static_atom(...)` constant remains invariant across minimal, embedded,
//!   and AOT builds.
//! - `49..=N_frozen`: remaining unique names in lexical order for a newly built
//!   base, or in their original ID order for a sealed snapshot base.
//!
//! Dynamic runtime atoms interned into an [`crate::AtomTable`] seeded with a
//! `FrozenAtomBase` are assigned strictly at `>= N_frozen + 1` in admission order.

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use crate::erly_bridge::atom_name_fits;
use crate::{AtomLimit, BOOTSTRAP_ATOMS};

/// 8-byte binary header magic for serialized `FrozenAtomBase` blobs (`frozen_atoms.bin`).
pub const FROZEN_ATOMS_MAGIC: [u8; 8] = *b"DRMFAT01";

/// Header flag indicating IDs `49..=N_frozen` preserve exact boot-time admission order
/// (sealed at snapshot capture so all pre-boot atom IDs remain bit-for-bit invariant).
pub const FROZEN_ATOM_FLAG_ORDERED_SEALED: u32 = 1;

const HEADER_LEN: usize = 24;

/// Errors returned when constructing or validating a [`FrozenAtomBase`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrozenAtomError {
    /// Serialized blob is shorter than the header or its declared section bounds.
    Truncated,
    /// Magic header bytes did not match [`FROZEN_ATOMS_MAGIC`].
    BadMagic,
    /// Header flags contain bits outside the defined flags.
    UnsupportedHeaderFlags,
    /// Atom count is below `BOOTSTRAP_ATOMS.len()` or exceeds `AtomLimit::MAX_REQUEST`.
    InvalidCount(u32),
    /// Open-addressed hash table capacity is invalid (`mask + 1` must be a power of two `> count`).
    InvalidTableMask(u32),
    /// Byte offsets array is not monotonic or ends outside `utf8_len`.
    InvalidOffsets,
    /// String data is invalid UTF-8 or contains a name longer than 255 Unicode scalar values.
    InvalidName,
    /// IDs `1..=48` do not match [`BOOTSTRAP_ATOMS`].
    BootstrapMismatch { id: u32 },
    /// A tail name is duplicated or out of order in a lexical table.
    InvalidTail { id: u32 },
    /// The hash index contains a malformed bucket or cannot resolve every atom.
    /// The slot is present when one bucket can be identified.
    CorruptBucket { slot: Option<usize> },
    /// Scanning a `.beam` container failed while building a frozen table.
    BeamScan(FrozenAtomScanError),
}

impl core::fmt::Display for FrozenAtomError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Truncated => f.write_str("frozen atom table is truncated"),
            Self::BadMagic => f.write_str("frozen atom table has invalid magic header"),
            Self::UnsupportedHeaderFlags => {
                f.write_str("frozen atom table carries unsupported header flags")
            }
            Self::InvalidCount(n) => write!(f, "frozen atom count {n} is out of valid range"),
            Self::InvalidTableMask(m) => write!(f, "frozen atom hash mask {m:#x} is invalid"),
            Self::InvalidOffsets => f.write_str("frozen atom byte offsets are non-monotonic"),
            Self::InvalidName => {
                f.write_str("frozen atom data has invalid UTF-8 or a name exceeds 255 characters")
            }
            Self::BootstrapMismatch { id } => {
                write!(f, "frozen atom id {id} does not match BOOTSTRAP_ATOMS")
            }
            Self::InvalidTail { id } => {
                write!(f, "frozen atom id {id} is duplicated or out of order")
            }
            Self::CorruptBucket { slot: Some(slot) } => {
                write!(f, "frozen atom hash bucket {slot} is corrupt")
            }
            Self::CorruptBucket { slot: None } => {
                f.write_str("frozen atom hash index is inconsistent")
            }
            Self::BeamScan(err) => write!(f, "failed to scan .beam atom chunk: {err}"),
        }
    }
}

impl std::error::Error for FrozenAtomError {}

/// Errors returned when scanning `AtU8` / `Atom` chunks from a `.beam` IFF container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrozenAtomScanError {
    /// Input does not begin with `FOR1....BEAM` or has a truncated form size.
    InvalidBeamForm,
    /// An IFF chunk header or payload extends past the `FOR1` boundary.
    TruncatedChunk,
    /// Neither `AtU8` nor `Atom` was present in the `.beam` container.
    MissingAtomChunk,
    /// The `AtU8` or `Atom` payload is structurally truncated or uses an invalid length prefix.
    MalformedAtomChunk,
    /// An `AtU8` entry is invalid UTF-8 or exceeds 255 Unicode scalar values.
    InvalidAtomName,
}

impl core::fmt::Display for FrozenAtomScanError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidBeamForm => f.write_str("invalid FOR1/BEAM IFF container"),
            Self::TruncatedChunk => f.write_str("truncated IFF chunk in BEAM container"),
            Self::MissingAtomChunk => f.write_str("BEAM container has no AtU8 or Atom chunk"),
            Self::MalformedAtomChunk => f.write_str("malformed AtU8/Atom chunk payload"),
            Self::InvalidAtomName => {
                f.write_str("AtU8 atom has invalid UTF-8 or exceeds 255 characters")
            }
        }
    }
}

impl std::error::Error for FrozenAtomScanError {}

impl From<FrozenAtomScanError> for FrozenAtomError {
    fn from(err: FrozenAtomScanError) -> Self {
        Self::BeamScan(err)
    }
}

enum FrozenBacking {
    Static(&'static [u8]),
    Owned(Box<[u8]>),
}

impl FrozenBacking {
    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(s) => s,
            Self::Owned(b) => b,
        }
    }
}

/// Immutable, pre-indexed base atom table (`1..=N_frozen`) backed by a flat validated
/// byte buffer (`&'static [u8]` from `include_bytes!` or owned `Box<[u8]>`).
///
/// Lookups and ID resolution borrow from the backing without locking or
/// allocating. [`Self::as_string_slice`] lazily builds a separate owned view.
pub struct FrozenAtomBase {
    backing: FrozenBacking,
    count: u32,
    table_mask: usize,
    offsets_start: usize,
    buckets_start: usize,
    utf8_start: usize,
    utf8_end: usize,
    lazy_strings: OnceLock<Box<[String]>>,
}

impl core::fmt::Debug for FrozenAtomBase {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FrozenAtomBase")
            .field("count", &self.count)
            .field("table_cap", &(self.table_mask + 1))
            .field("byte_len", &self.backing.as_slice().len())
            .finish()
    }
}

impl PartialEq for FrozenAtomBase {
    fn eq(&self, other: &Self) -> bool {
        self.count == other.count && self.backing.as_slice() == other.backing.as_slice()
    }
}

impl Eq for FrozenAtomBase {}

/// Fast, deterministic 32-bit hash over atom UTF-8 bytes (`!= 0` not required because
/// `id == 0` marks empty buckets).
#[inline(always)]
pub const fn hash_atom_bytes(bytes: &[u8]) -> u32 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    // Final Murmur3/SplitMix64 avalanche so short ASCII names disperse evenly in low bits.
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    (h as u32) ^ ((h >> 32) as u32)
}

#[inline(always)]
fn read_u32_le(bytes: &[u8], byte_offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[byte_offset],
        bytes[byte_offset + 1],
        bytes[byte_offset + 2],
        bytes[byte_offset + 3],
    ])
}

impl FrozenAtomBase {
    /// Returns the process-wide default bootstrap base containing `BOOTSTRAP_ATOMS` (`1..=48`).
    #[must_use]
    pub fn bootstrap() -> &'static Arc<Self> {
        static BOOTSTRAP: OnceLock<Arc<FrozenAtomBase>> = OnceLock::new();
        BOOTSTRAP.get_or_init(|| {
            Arc::new(
                FrozenAtomBase::from_atoms(core::iter::empty::<&str>())
                    .expect("BOOTSTRAP_ATOMS always form a valid FrozenAtomBase"),
            )
        })
    }

    /// Builds a deterministic `FrozenAtomBase` seeded with `BOOTSTRAP_ATOMS` (`1..=48`),
    /// followed by all remaining unique names from `atoms` sorted lexically (`49..=N_frozen`).
    pub fn from_atoms<I, S>(atoms: I) -> Result<Self, FrozenAtomError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut tail: Vec<S> = atoms.into_iter().collect();
        tail.sort_unstable_by(|a, b| a.as_ref().cmp(b.as_ref()));
        tail.dedup_by(|a, b| a.as_ref() == b.as_ref());
        Self::encode_lexical_tail(tail.iter().map(AsRef::as_ref))
    }

    fn encode_lexical_tail<'a>(
        names: impl Iterator<Item = &'a str>,
    ) -> Result<Self, FrozenAtomError> {
        let ordered: Vec<&str> = BOOTSTRAP_ATOMS
            .into_iter()
            .chain(names.filter(|name| !BOOTSTRAP_ATOMS.contains(name)))
            .collect();
        Self::encode_sequence(&ordered, 0)
    }

    /// Seals an exact 1-based sequence of unique atoms (`1..=N_frozen`, starting with
    /// `BOOTSTRAP_ATOMS` at `1..=48`) into a `FrozenAtomBase` without reordering
    /// IDs `49..=N_frozen`. Used by build-time heap snapshots so every atom ID already
    /// embedded in heap words, literals, ETS tables, and bytecode remains invariant.
    pub fn from_ordered_atoms<I, S>(atoms_1based: I) -> Result<Self, FrozenAtomError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let ordered: Vec<S> = atoms_1based.into_iter().collect();
        if ordered.len() < BOOTSTRAP_ATOMS.len() {
            return Err(FrozenAtomError::InvalidCount(ordered.len() as u32));
        }
        for (idx0, &expected) in BOOTSTRAP_ATOMS.iter().enumerate() {
            if ordered[idx0].as_ref() != expected {
                return Err(FrozenAtomError::BootstrapMismatch {
                    id: (idx0 + 1) as u32,
                });
            }
        }
        Self::encode_sequence(&ordered, FROZEN_ATOM_FLAG_ORDERED_SEALED)
    }

    fn encode_sequence(
        ordered: &[impl AsRef<str>],
        header_flags: u32,
    ) -> Result<Self, FrozenAtomError> {
        let total_count = ordered.len();
        if total_count < BOOTSTRAP_ATOMS.len() || total_count as u64 > AtomLimit::MAX_REQUEST {
            return Err(FrozenAtomError::InvalidCount(
                u32::try_from(total_count).unwrap_or(u32::MAX),
            ));
        }
        let count_u32 = total_count as u32;

        // Keep load factor <= 0.5 for single-cache-line linear probing.
        let min_cap = total_count
            .checked_mul(2)
            .and_then(usize::checked_next_power_of_two)
            .ok_or(FrozenAtomError::InvalidTableMask(u32::MAX))?
            .max(128);
        let table_mask_u32 =
            u32::try_from(min_cap - 1).map_err(|_| FrozenAtomError::InvalidTableMask(u32::MAX))?;
        let table_mask = min_cap - 1;

        let utf8_len = ordered.iter().try_fold(0usize, |bytes, name| {
            let name = name.as_ref();
            if !atom_name_fits(name) {
                return Err(FrozenAtomError::InvalidName);
            }
            bytes
                .checked_add(name.len())
                .ok_or(FrozenAtomError::InvalidOffsets)
        })?;
        let utf8_len_u32 = u32::try_from(utf8_len).map_err(|_| FrozenAtomError::InvalidOffsets)?;

        let offsets_bytes = (total_count + 1)
            .checked_mul(4)
            .ok_or(FrozenAtomError::InvalidOffsets)?;
        let buckets_bytes = min_cap
            .checked_mul(8)
            .ok_or(FrozenAtomError::InvalidTableMask(table_mask_u32))?;
        let total_bytes = HEADER_LEN
            .checked_add(offsets_bytes)
            .and_then(|n| n.checked_add(buckets_bytes))
            .and_then(|n| n.checked_add(utf8_len))
            .ok_or(FrozenAtomError::InvalidOffsets)?;

        let mut buf = vec![0u8; total_bytes];
        buf[0..8].copy_from_slice(&FROZEN_ATOMS_MAGIC);
        buf[8..12].copy_from_slice(&count_u32.to_le_bytes());
        buf[12..16].copy_from_slice(&table_mask_u32.to_le_bytes());
        buf[16..20].copy_from_slice(&utf8_len_u32.to_le_bytes());
        buf[20..24].copy_from_slice(&header_flags.to_le_bytes());

        let offsets_start = HEADER_LEN;
        let buckets_start = offsets_start + offsets_bytes;
        let utf8_start = buckets_start + buckets_bytes;

        let mut cur_utf8 = 0usize;
        buf[offsets_start..offsets_start + 4].copy_from_slice(&0u32.to_le_bytes());

        for (idx0, name) in ordered.iter().enumerate() {
            let id = (idx0 + 1) as u32;
            let name = name.as_ref();
            let bytes = name.as_bytes();
            let dst_start = utf8_start + cur_utf8;
            let dst_end = dst_start + bytes.len();
            buf[dst_start..dst_end].copy_from_slice(bytes);
            cur_utf8 += bytes.len();

            let off_pos = offsets_start + (idx0 + 1) * 4;
            buf[off_pos..off_pos + 4].copy_from_slice(&(cur_utf8 as u32).to_le_bytes());

            let h = hash_atom_bytes(bytes);
            let mut slot = (h as usize) & table_mask;
            loop {
                let b_pos = buckets_start + slot * 8;
                let existing_id = read_u32_le(&buf, b_pos + 4);
                if existing_id == 0 {
                    buf[b_pos..b_pos + 4].copy_from_slice(&h.to_le_bytes());
                    buf[b_pos + 4..b_pos + 8].copy_from_slice(&id.to_le_bytes());
                    break;
                }
                if read_u32_le(&buf, b_pos) == h
                    && ordered[(existing_id - 1) as usize].as_ref() == name
                {
                    return Err(FrozenAtomError::InvalidTail { id });
                }
                slot = (slot + 1) & table_mask;
            }
        }
        debug_assert_eq!(cur_utf8, utf8_len);

        Ok(Self {
            backing: FrozenBacking::Owned(buf.into_boxed_slice()),
            count: count_u32,
            table_mask,
            offsets_start,
            buckets_start,
            utf8_start,
            utf8_end: utf8_start + utf8_len,
            lazy_strings: OnceLock::new(),
        })
    }

    /// Scans `AtU8`/`Atom` chunks from uncompressed `.beam` IFF containers and builds
    /// a deterministic `FrozenAtomBase` covering `BOOTSTRAP_ATOMS` plus all module atoms.
    pub fn from_beam_iff_slices<'a, I>(beams: I) -> Result<Self, FrozenAtomError>
    where
        I: IntoIterator<Item = &'a [u8]>,
    {
        let mut names = BTreeSet::<String>::new();
        for beam in beams {
            scan_beam_iff_atoms(beam, &mut names)?;
        }
        Self::encode_lexical_tail(names.iter().map(String::as_str))
    }

    /// Builds a new `FrozenAtomBase` containing every atom in `self` plus `extra_atoms`,
    /// preserving `1..=48` (`BOOTSTRAP_ATOMS`) and sorting `49..=N` lexically.
    pub fn extend_with_atoms<I, S>(&self, extra_atoms: I) -> Result<Self, FrozenAtomError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut combined = BTreeSet::<String>::new();
        combined.extend(
            self.iter()
                .skip(BOOTSTRAP_ATOMS.len())
                .map(|(_, name)| name.to_owned()),
        );
        for s in extra_atoms {
            let s = s.as_ref();
            combined.insert(s.to_owned());
        }
        Self::encode_lexical_tail(combined.iter().map(String::as_str))
    }

    /// Validates and wraps a `'static` serialized `frozen_atoms.bin` buffer with zero copying.
    pub fn from_static_bytes(bytes: &'static [u8]) -> Result<Self, FrozenAtomError> {
        Self::parse_and_validate(FrozenBacking::Static(bytes))
    }

    /// Validates and copies a serialized `frozen_atoms.bin` slice into an owned `FrozenAtomBase`.
    ///
    /// `bytes` is copied before validation, so rejected input costs one
    /// throwaway allocation. For zero-copy validation of a `'static` buffer
    /// use [`Self::from_static_bytes`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FrozenAtomError> {
        Self::parse_and_validate(FrozenBacking::Owned(bytes.to_vec().into_boxed_slice()))
    }

    fn parse_and_validate(backing: FrozenBacking) -> Result<Self, FrozenAtomError> {
        let bytes = backing.as_slice();
        if bytes.len() < HEADER_LEN {
            return Err(FrozenAtomError::Truncated);
        }
        if bytes[0..8] != FROZEN_ATOMS_MAGIC {
            return Err(FrozenAtomError::BadMagic);
        }
        let count = read_u32_le(bytes, 8);
        let table_mask_u32 = read_u32_le(bytes, 12);
        let utf8_len = read_u32_le(bytes, 16) as usize;
        let header_flags = read_u32_le(bytes, 20);
        if header_flags & !FROZEN_ATOM_FLAG_ORDERED_SEALED != 0 {
            return Err(FrozenAtomError::UnsupportedHeaderFlags);
        }
        let ordered_sealed = (header_flags & FROZEN_ATOM_FLAG_ORDERED_SEALED) != 0;
        if (count as usize) < BOOTSTRAP_ATOMS.len() || (count as u64) > AtomLimit::MAX_REQUEST {
            return Err(FrozenAtomError::InvalidCount(count));
        }
        let table_cap = (table_mask_u32 as usize)
            .checked_add(1)
            .ok_or(FrozenAtomError::InvalidTableMask(table_mask_u32))?;
        if !table_cap.is_power_of_two() || table_cap <= count as usize {
            return Err(FrozenAtomError::InvalidTableMask(table_mask_u32));
        }

        let offsets_bytes = (count as usize + 1)
            .checked_mul(4)
            .ok_or(FrozenAtomError::Truncated)?;
        let buckets_bytes = table_cap.checked_mul(8).ok_or(FrozenAtomError::Truncated)?;
        let offsets_start = HEADER_LEN;
        let buckets_start = offsets_start
            .checked_add(offsets_bytes)
            .ok_or(FrozenAtomError::Truncated)?;
        let utf8_start = buckets_start
            .checked_add(buckets_bytes)
            .ok_or(FrozenAtomError::Truncated)?;
        let utf8_end = utf8_start
            .checked_add(utf8_len)
            .ok_or(FrozenAtomError::Truncated)?;
        if utf8_end != bytes.len() {
            return Err(FrozenAtomError::Truncated);
        }

        let utf8_str = core::str::from_utf8(&bytes[utf8_start..utf8_end])
            .map_err(|_| FrozenAtomError::InvalidName)?;

        if read_u32_le(bytes, offsets_start) != 0 {
            return Err(FrozenAtomError::InvalidOffsets);
        }
        let mut prev_off = 0usize;
        let mut prev_tail_str: Option<&str> = None;
        for idx0 in 0..(count as usize) {
            let end_off = read_u32_le(bytes, offsets_start + (idx0 + 1) * 4) as usize;
            if end_off < prev_off || end_off > utf8_len || !utf8_str.is_char_boundary(end_off) {
                return Err(FrozenAtomError::InvalidOffsets);
            }
            let s = &utf8_str[prev_off..end_off];
            if !atom_name_fits(s) {
                return Err(FrozenAtomError::InvalidName);
            }
            let id = (idx0 + 1) as u32;
            if let Some(&expected_boot) = BOOTSTRAP_ATOMS.get(idx0) {
                if s != expected_boot {
                    return Err(FrozenAtomError::BootstrapMismatch { id });
                }
            } else if !ordered_sealed {
                if let Some(prev) = prev_tail_str
                    && prev >= s
                {
                    return Err(FrozenAtomError::InvalidTail { id });
                }
                prev_tail_str = Some(s);
            }
            prev_off = end_off;
        }
        if prev_off != utf8_len {
            return Err(FrozenAtomError::InvalidOffsets);
        }

        let mut non_empty_buckets = 0usize;
        for slot in 0..table_cap {
            let b_pos = buckets_start + slot * 8;
            let b_hash = read_u32_le(bytes, b_pos);
            let b_id = read_u32_le(bytes, b_pos + 4);
            if b_id == 0 {
                if b_hash != 0 {
                    return Err(FrozenAtomError::CorruptBucket { slot: Some(slot) });
                }
                continue;
            }
            if b_id > count {
                return Err(FrozenAtomError::CorruptBucket { slot: Some(slot) });
            }
            let idx0 = (b_id - 1) as usize;
            let s_start = read_u32_le(bytes, offsets_start + idx0 * 4) as usize;
            let s_end = read_u32_le(bytes, offsets_start + (idx0 + 1) * 4) as usize;
            let expected_hash = hash_atom_bytes(&bytes[utf8_start + s_start..utf8_start + s_end]);
            if b_hash != expected_hash {
                return Err(FrozenAtomError::CorruptBucket { slot: Some(slot) });
            }
            non_empty_buckets += 1;
        }
        if non_empty_buckets != count as usize {
            return Err(FrozenAtomError::CorruptBucket { slot: None });
        }

        let base = Self {
            backing,
            count,
            table_mask: table_mask_u32 as usize,
            offsets_start,
            buckets_start,
            utf8_start,
            utf8_end,
            lazy_strings: OnceLock::new(),
        };
        // Verify every entry is reachable via open-addressed probe (catches displaced probe chains).
        for (id, s) in base.iter() {
            match base.lookup(s) {
                Some(found) if found == id => {}
                Some(_) => return Err(FrozenAtomError::InvalidTail { id }),
                None => return Err(FrozenAtomError::CorruptBucket { slot: None }),
            }
        }
        Ok(base)
    }

    /// Total number of frozen atoms (`N_frozen >= 48`, occupying IDs `1..=N_frozen`).
    #[inline(always)]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count as usize
    }

    /// Always `false` (`FrozenAtomBase` always contains at least `1..=48` `BOOTSTRAP_ATOMS`).
    #[inline(always)]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Serialized `frozen_atoms.bin` bytes backing this table.
    #[inline(always)]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.backing.as_slice()
    }

    /// Owned copy of the canonical `frozen_atoms.bin` encoding.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.backing.as_slice().to_vec()
    }

    /// Total UTF-8 string bytes stored across `1..=N_frozen`.
    #[inline(always)]
    #[must_use]
    pub const fn utf8_byte_len(&self) -> usize {
        self.utf8_end - self.utf8_start
    }

    #[inline(always)]
    fn utf8_str(&self) -> &str {
        let bytes = &self.backing.as_slice()[self.utf8_start..self.utf8_end];
        // Validated once in `from_atoms` / `parse_and_validate`; `from_utf8` in safe Rust.
        core::str::from_utf8(bytes).expect("FrozenAtomBase utf8 section validated at construction")
    }

    #[inline(always)]
    fn get_bytes_unchecked_valid(&self, id: u32) -> &[u8] {
        let bytes = self.backing.as_slice();
        let idx0 = (id - 1) as usize;
        let start = read_u32_le(bytes, self.offsets_start + idx0 * 4) as usize;
        let end = read_u32_le(bytes, self.offsets_start + (idx0 + 1) * 4) as usize;
        &bytes[self.utf8_start + start..self.utf8_start + end]
    }

    /// Resolves a frozen atom ID by its offsets, checking UTF-8 in the selected name.
    #[inline]
    #[must_use]
    pub fn get_str(&self, id: u32) -> Option<&str> {
        if id == 0 || id > self.count {
            return None;
        }
        if id <= BOOTSTRAP_ATOMS.len() as u32 {
            return Some(BOOTSTRAP_ATOMS[(id - 1) as usize]);
        }
        let s_bytes = self.get_bytes_unchecked_valid(id);
        core::str::from_utf8(s_bytes).ok()
    }

    /// Hashes the name bytes and probes the open-addressed index until it finds a
    /// match or an empty bucket.
    #[inline]
    #[must_use]
    pub fn lookup(&self, name: &str) -> Option<u32> {
        let target = name.as_bytes();
        let h = hash_atom_bytes(target);
        let bytes = self.backing.as_slice();
        let mask = self.table_mask;
        let mut slot = (h as usize) & mask;
        loop {
            let b_pos = self.buckets_start + slot * 8;
            let b_id = read_u32_le(bytes, b_pos + 4);
            if b_id == 0 {
                return None;
            }
            let b_hash = read_u32_le(bytes, b_pos);
            if b_hash == h && self.get_bytes_unchecked_valid(b_id) == target {
                return Some(b_id);
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Iterates `(id, name)` for `id` in `1..=self.len()`.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &str)> + '_ {
        let utf8 = self.utf8_str();
        let bytes = self.backing.as_slice();
        let offsets_start = self.offsets_start;
        (0..self.count as usize).map(move |idx0| {
            let start = read_u32_le(bytes, offsets_start + idx0 * 4) as usize;
            let end = read_u32_le(bytes, offsets_start + (idx0 + 1) * 4) as usize;
            ((idx0 + 1) as u32, &utf8[start..end])
        })
    }

    /// Lazily materializes `[String; N_frozen + 1]` (`[0] == ""`, `[1..=N_frozen]` = names)
    /// at most once per `FrozenAtomBase` instance for `AtomTable::with_read_slice` callers.
    #[inline]
    pub fn as_string_slice(&self) -> &[String] {
        self.lazy_strings.get_or_init(|| {
            let mut vec = Vec::with_capacity(self.len() + 1);
            vec.push(String::new());
            for (_, name) in self.iter() {
                vec.push(name.to_owned());
            }
            vec.into_boxed_slice()
        })
    }
}

/// Scans the `AtU8` (or fallback Latin-1 `Atom`) chunk of an uncompressed `.beam` IFF
/// container (`FOR1....BEAM`), appending decoded UTF-8 atom strings into `out`.
/// A failed scan leaves `out` untouched.
///
/// Mirrors `ParsedBeam::parse_executable` chunk precedence: final chunk occurrence wins,
/// and modern `AtU8` (both classic `u8`-length and OTP 28+ negative-count varint-length)
/// supersedes legacy `Atom`. Only that precedence is mirrored; the executable parser's
/// stricter framing (signed declared sizes and printable chunk IDs; both readers accept a
/// final payload whose implied 4-byte alignment pad extends past the declared form) is not
/// enforced here.
pub fn scan_beam_iff_atoms(
    bytes: &[u8],
    out: &mut impl Extend<String>,
) -> Result<(), FrozenAtomScanError> {
    if bytes.len() < 12 || &bytes[0..4] != b"FOR1" || &bytes[8..12] != b"BEAM" {
        return Err(FrozenAtomScanError::InvalidBeamForm);
    }
    let declared = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let form_end = 8usize
        .checked_add(declared)
        .filter(|&end| (12..=bytes.len()).contains(&end))
        .ok_or(FrozenAtomScanError::InvalidBeamForm)?;

    let mut pos = 12usize;
    let mut last_atu8: Option<&[u8]> = None;
    let mut last_atom: Option<&[u8]> = None;

    while pos < form_end {
        if form_end - pos < 8 {
            return Err(FrozenAtomScanError::TruncatedChunk);
        }
        let id = &bytes[pos..pos + 4];
        let size = u32::from_be_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(size)
            .filter(|&end| end <= form_end)
            .ok_or(FrozenAtomScanError::TruncatedChunk)?;
        let payload = &bytes[data_start..data_end];
        if id == b"AtU8" {
            last_atu8 = Some(payload);
        } else if id == b"Atom" {
            last_atom = Some(payload);
        }
        let pad = (4 - (size % 4)) % 4;
        pos = data_end.saturating_add(pad);
    }

    let mut names = Vec::new();
    if let Some(atu8) = last_atu8 {
        decode_atu8_into(atu8, &mut names)?;
    } else if let Some(atom_latin1) = last_atom {
        decode_atom_latin1_into(atom_latin1, &mut names)?;
    } else {
        return Err(FrozenAtomScanError::MissingAtomChunk);
    }
    out.extend(names);
    Ok(())
}

fn decode_atu8_into(data: &[u8], out: &mut Vec<String>) -> Result<(), FrozenAtomScanError> {
    if data.len() < 4 {
        return Err(FrozenAtomScanError::MalformedAtomChunk);
    }
    let raw = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let signed = raw as i32;
    let (count, long_form) = if signed < 0 {
        (signed.unsigned_abs() as usize, true)
    } else {
        (raw as usize, false)
    };
    let mut pos = 4usize;
    for _ in 0..count {
        let (name_len, next_pos) = if long_form {
            decode_beam_varint_len(data, pos).ok_or(FrozenAtomScanError::MalformedAtomChunk)?
        } else {
            let len = *data
                .get(pos)
                .ok_or(FrozenAtomScanError::MalformedAtomChunk)? as usize;
            (len, pos + 1)
        };
        pos = next_pos;
        let end = pos
            .checked_add(name_len)
            .filter(|&e| e <= data.len())
            .ok_or(FrozenAtomScanError::MalformedAtomChunk)?;
        let s = core::str::from_utf8(&data[pos..end])
            .map_err(|_| FrozenAtomScanError::InvalidAtomName)?;
        if !atom_name_fits(s) {
            return Err(FrozenAtomScanError::InvalidAtomName);
        }
        out.push(s.to_owned());
        pos = end;
    }
    Ok(())
}

fn decode_beam_varint_len(data: &[u8], pos: usize) -> Option<(usize, usize)> {
    let b = *data.get(pos)?;
    if b & 0x08 == 0 {
        Some((((b >> 4) as usize) & 0x0F, pos + 1))
    } else if b & 0x10 == 0 {
        let next = *data.get(pos + 1)? as usize;
        Some(((((b >> 5) as usize) << 8) | next, pos + 2))
    } else {
        None
    }
}

fn decode_atom_latin1_into(data: &[u8], out: &mut Vec<String>) -> Result<(), FrozenAtomScanError> {
    if data.len() < 4 {
        return Err(FrozenAtomScanError::MalformedAtomChunk);
    }
    let count = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let mut pos = 4usize;
    for _ in 0..count {
        let name_len = *data
            .get(pos)
            .ok_or(FrozenAtomScanError::MalformedAtomChunk)? as usize;
        pos += 1;
        let end = pos
            .checked_add(name_len)
            .filter(|&e| e <= data.len())
            .ok_or(FrozenAtomScanError::MalformedAtomChunk)?;
        let s: String = data[pos..end].iter().map(|&b| b as char).collect();
        out.push(s);
        pos = end;
    }
    Ok(())
}
