//! Per-entry parsed value type.

use erly_etf::Term;

/// One entry from an internal-format disk_log segment.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLogEntry {
    /// The decoded ETF term.
    pub term: Term,
    /// On-disk byte offset of the entry header (the 4-byte size
    /// word). Useful for forensic tools that want to correlate
    /// entries with raw byte regions.
    pub offset: u64,
    /// File-absolute start offset of the raw ETF payload bytes.
    /// Immediately follows the frame header (and MD5 bytes, for
    /// large entries).
    pub payload_offset: u64,
    /// Byte length of the raw ETF payload.
    pub payload_size: u32,
    /// The 16-byte MD5 stored in the frame header, present only
    /// for large entries (declared size >= `MIN_MD5_TERM = 65528`).
    /// `None` for small entries and legacy frames. The scanner
    /// verifies this digest against `md5(<<Size:32>>)` during
    /// iteration (matching OTP's `handle_chunk_ro`), so for any entry
    /// returned as `Ok` this value is guaranteed to match the declared
    /// size; a mismatch surfaces as [`crate::disk_log::DiskLogError::EntryBadMd5`]
    /// instead.
    pub stored_md5: Option<[u8; 16]>,
}
