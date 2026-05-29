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
    /// Per OTP's `handle_chunk_ro` (`disk_log_1.erl:286`), a mismatched
    /// MD5 means the size word itself is untrustworthy, so the scanner
    /// does NOT consume the declared payload: it counts the entry Bad and
    /// resumes 25 bytes past the entry start (8-byte header + 16-byte MD5
    /// + 1 byte). Surfaced per-entry; the iterator continues past it.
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
        /// Remaining bytes after the entry header.
        remaining: u64,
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
    /// `.siz` was the wrong length for either v1 (8 bytes) or
    /// v2 (13 bytes).
    #[error("disk_log .siz has unsupported length {len}")]
    SizeWrongLength {
        /// Observed length in bytes.
        len: usize,
    },
    /// v1 or v2 `.idx` carried a `CurF` value >= `?MAX_FILES` (65000).
    /// OTP's `read_index_file/1` rejects this at `disk_log_1.erl:1253-1258`.
    /// A v0 `.idx` has no such bound (byte-wide `CurF` cannot exceed 255).
    #[error(
        "disk_log .idx CurF {cur_file} >= MAX_FILES ({max}) in v{version} format; \
         .idx is corrupt or was written by a non-OTP implementation"
    )]
    CurFileExceedsMax {
        /// Observed `CurF` value.
        cur_file: u32,
        /// The OTP cap (`?MAX_FILES = 65000`).
        max: u32,
        /// `.idx` format version where the bound applies (1 or 2).
        version: u8,
    },
}
