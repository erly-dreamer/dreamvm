//! Error types for disk_log parsing.

use thiserror::Error;

/// disk_log parse / decode error.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DiskLogError {
    /// Segment file shorter than the 8-byte file header.
    #[error("segment header truncated ({len} bytes; need at least 8)")]
    SegmentHeaderTruncated {
        /// Length of the supplied byte slice.
        len: usize,
    },
    /// Segment magic did not match `?LOGMAGIC = <<1,2,3,4>>`.
    #[error("not a disk_log segment file (magic 0x{magic:08x} != 0x01020304)")]
    NotASegmentFile {
        /// Observed magic word.
        magic: u32,
    },
    /// Status word was neither `?CLOSED` nor `?OPENED`.
    #[error("invalid disk_log status word 0x{status:08x}")]
    InvalidStatus {
        /// Observed status word.
        status: u32,
    },
    /// An entry's frame magic did not match `?BIGMAGICHEAD` or
    /// the legacy `?MAGICHEAD` (pre-2a). Surfaced per-entry; the
    /// iterator continues past it.
    #[error("disk_log entry at 0x{offset:08x} has bad magic 0x{magic:08x}")]
    EntryBadMagic {
        /// On-disk byte offset of the bad-magic frame header.
        offset: u64,
        /// Observed magic word.
        magic: u32,
    },
    /// A large entry's stored MD5 did not match `md5(<<Size:32>>)`.
    /// Per OTP's `handle_chunk_ro`, a mismatched MD5 means the size
    /// word itself is untrustworthy, so the scanner does NOT consume
    /// the declared payload: it counts the entry Bad and resumes 25
    /// bytes past the entry start (8-byte header + 16-byte MD5 + 1
    /// byte). Surfaced per-entry; the iterator continues past it, except
    /// that a mismatch with nothing after the MD5 is a truncated tail: the
    /// iterator yields this one diagnostic and stops.
    #[error("disk_log large entry at 0x{offset:08x} has wrong MD5 (declared size {declared})")]
    EntryBadMd5 {
        /// On-disk byte offset of the corrupt large-entry header.
        offset: u64,
        /// Declared size word whose MD5 did not verify.
        declared: u32,
    },
    /// An entry's declared size exceeded the remaining file.
    #[error(
        "disk_log entry at 0x{offset:08x} declares {declared} bytes but only \
         {remaining} remain"
    )]
    EntrySizeOverflow {
        /// On-disk byte offset of the entry header.
        offset: u64,
        /// Declared size in the entry's size word.
        declared: u32,
        /// Remaining bytes when the overflow was detected. Phase-
        /// dependent by construction: normally counted from the
        /// payload start (after the 8-byte frame header and, for a
        /// large entry, its 16-byte MD5), but when a large entry's
        /// MD5 itself is truncated the count starts at the MD5
        /// position instead. Diagnostic context, not a layout offset.
        remaining: u64,
    },
    /// Fewer than eight bytes follow a complete frame: an unfinished frame
    /// header, not a clean end. OTP's read-only scan counts these bytes as
    /// bad. Iteration ends after this item.
    #[error("disk_log has {remaining} byte(s) of an unfinished frame header at 0x{offset:08x}")]
    EntryHeaderTruncated {
        /// On-disk byte offset where the unfinished header starts.
        offset: u64,
        /// Bytes present from `offset` to the end of the segment.
        remaining: u64,
    },
    /// An item payload is longer than the 32-bit frame size word can state.
    #[error("disk_log item of {len} bytes exceeds the 32-bit frame size limit")]
    ItemTooLarge {
        /// Payload length that could not be framed.
        len: usize,
    },
    /// ETF decode of an entry payload failed.
    #[error("ETF decode at 0x{offset:08x}: {source}")]
    Etf {
        /// On-disk byte offset of the entry payload.
        offset: u64,
        /// Underlying ETF decode error.
        #[source]
        source: erly_etf::DecodeError,
    },
}
