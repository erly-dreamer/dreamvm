//! Per-entry parsed value type.

use rizer_etf::Term;

/// One entry from an internal-format disk_log segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLogEntry {
    /// The decoded ETF term.
    pub term: Term,
    /// On-disk byte offset of the entry header (the 4-byte size
    /// word). Useful for forensic tools that want to correlate
    /// entries with raw byte regions.
    pub offset: u64,
}
