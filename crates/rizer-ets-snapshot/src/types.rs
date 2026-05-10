//! Public types for the ETS snapshot API.

use std::path::{Path, PathBuf};

use md5::{Digest as _, Md5};
use rizer_etf::Term;
use rizer_symbols::Atom;

/// A parsed ETS snapshot.
///
/// Carries the header metadata, the sequence of stored objects (each as the
/// ETF-decoded term that was written), and the optional trailer
/// (`object_count` plus `md5sum` digest).
///
/// The path is populated by [`crate::open`] and absent when [`crate::parse`]
/// was called on a raw byte slice.
#[derive(Debug, Clone)]
pub struct EtsSnapshot {
    /// The filesystem path this snapshot was opened from, when `open` was used.
    pub(crate) path: Option<PathBuf>,
    /// Parsed header from the first disk_log item.
    pub(crate) header: EtsHeader,
    /// Object terms, one per disk_log item following the header.
    pub(crate) objects: Vec<Term>,
    /// Trailer parsed from the last item when `extended_info` was non-empty.
    pub(crate) trailer: Option<EtsTrailer>,
    /// Raw input bytes, retained for MD5 verification. Stored as `Vec<u8>` so
    /// `EtsSnapshot` is self-contained; the copy is bounded by the file size,
    /// which is typically small for ETS snapshots.
    pub(crate) raw_bytes: Vec<u8>,
    /// (payload_offset, payload_size) for the header item followed by each
    /// object item, in file order. Used by `verify_md5` to reconstruct the
    /// byte ranges that OTP feeds to md5/1 when computing the trailer digest.
    /// The trailer item itself is excluded, per ets.erl lines 2958-2963.
    pub(crate) item_ranges: Vec<(u64, u32)>,
}

impl EtsSnapshot {
    /// The filesystem path this snapshot was opened from, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Header metadata parsed from the first disk_log item.
    pub fn header(&self) -> &EtsHeader {
        &self.header
    }

    /// The stored objects in file order. Each element is the ETF-decoded term
    /// that was written to the table. Shape is user-dependent (a tuple whose
    /// `keypos`-th element is the key).
    pub fn objects(&self) -> &[Term] {
        &self.objects
    }

    /// The trailer, present when `extended_info` was non-empty at write time.
    pub fn trailer(&self) -> Option<&EtsTrailer> {
        self.trailer.as_ref()
    }

    /// Verify the trailer's `{count, N}` against the actual object count.
    ///
    /// Returns `true` when the trailer's count matches `objects().len()`.
    /// Returns `false` when no count trailer was recorded (either no trailer
    /// at all, or `object_count` was not in `extended_info`).
    pub fn verify_count(&self) -> bool {
        match self.trailer.as_ref().and_then(|t| t.object_count) {
            Some(n) => n == self.objects.len() as u64,
            None => false,
        }
    }

    /// Verify the trailer's `{md5, Digest}` against the raw ETF bytes of the
    /// header item and each object item.
    ///
    /// OTP computes `md5(HeaderEtfBytes ++ Object1EtfBytes ++ ... ++ ObjectNEtfBytes)`.
    /// The trailer item itself is excluded from the digest (ets.erl lines
    /// 2958-2963).
    ///
    /// Returns:
    /// - `Some(true)` if the trailer carries an md5 and the recomputed digest
    ///   matches.
    /// - `Some(false)` if the trailer carries an md5 but the digest does not
    ///   match.
    /// - `None` if no md5 was recorded in the trailer (either no trailer at
    ///   all, or `md5sum` was not in `extended_info`).
    pub fn verify_md5(&self) -> Option<bool> {
        let stored = self.trailer.as_ref()?.md5?;
        let mut hasher = Md5::new();
        for &(offset, size) in &self.item_ranges {
            let start = offset as usize;
            let end = start + size as usize;
            // Bounds are recorded at parse time from the segment's byte
            // slice. The raw_bytes copy is identical in length; the slice
            // is always valid.
            hasher.update(&self.raw_bytes[start..end]);
        }
        let computed: [u8; 16] = hasher.finalize().into();
        Some(computed == stored)
    }
}

/// Header metadata parsed from the first disk_log item.
///
/// The on-disk header is a tuple of 2-tuples `{ {k1, v1}, {k2, v2}, ... }`
/// (the result of `list_to_tuple/1` over a proplist of pairs). Canonical
/// keys are surfaced as typed fields; the rest are collected into
/// [`EtsHeader::extras`] for forward compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtsHeader {
    /// Table name atom.
    pub name: Atom,
    /// Table type: `set`, `bag`, `duplicate_bag`, or `ordered_set`.
    pub kind: EtsKind,
    /// Access protection: `public`, `protected`, or `private`.
    pub protection: EtsProtection,
    /// Whether the table was created with the `named_table` option.
    pub named_table: bool,
    /// Key position (1-based per Erlang convention).
    pub keypos: u32,
    /// Object count at dump start. Informational; may differ from the actual
    /// object count for `public` tables modified mid-dump.
    pub size: u64,
    /// File-format major version. Always `1` since STDLIB 1.5.1; older files
    /// report `0`. Defaults to `0` when the key is absent.
    pub major_version: u32,
    /// File-format minor version. Defaults to `0` when the key is absent.
    pub minor_version: u32,
    /// `extended_info` keys requested at write time (may be empty).
    pub extended_info: Vec<EtsExtendedInfo>,
    /// All header keys not recognised as canonical fields, stored verbatim.
    /// Includes runtime-specific values such as `node`, `owner`, `heir`,
    /// `memory`, `compressed`, and any keys added by future OTP versions.
    pub extras: Vec<(Atom, Term)>,
}

/// ETS table type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EtsKind {
    /// `set` -- each key appears at most once.
    Set,
    /// `bag` -- a key may appear multiple times with distinct values.
    Bag,
    /// `duplicate_bag` -- a key may appear multiple times with identical values.
    DuplicateBag,
    /// `ordered_set` -- ordered by key comparison; each key appears at most once.
    OrderedSet,
}

/// ETS access protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EtsProtection {
    /// Any process may read and write.
    Public,
    /// Any process may read; only the owner may write.
    Protected,
    /// Only the owner may read or write.
    Private,
}

/// Extended-info flag recorded in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EtsExtendedInfo {
    /// The trailer records `{count, N}` -- object count at dump end.
    ObjectCount,
    /// The trailer records `{md5, <<16-byte-digest>>}`.
    Md5Sum,
}

/// Trailer item: `['$end_of_table', [{count,N}, {md5,Digest}]]`.
///
/// Present only when `extended_info` was non-empty at write time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtsTrailer {
    /// Object count from `{count, N}`. `None` when `object_count` was not in
    /// `extended_info`.
    pub object_count: Option<u64>,
    /// MD5 digest from `{md5, <<16-byte binary>>}`. `None` when `md5sum` was
    /// not in `extended_info`.
    pub md5: Option<[u8; 16]>,
}
