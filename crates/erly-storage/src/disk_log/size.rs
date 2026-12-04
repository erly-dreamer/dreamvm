//! Wrap-log `.siz` sidecar parser.
//!
//! Reference: OTP's `read_size_file_version/1` in `disk_log_1.erl`
//! (the canonical decoder). Only two on-disk versions exist; length
//! is the discriminator.

use crate::disk_log::error::DiskLogError;

/// `?VERSION = 2` (`disk_log.hrl`). The current `.siz` shape.
const VERSION_TWO: u8 = 2;

/// Parsed `.siz` content.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLogSize {
    /// On-disk format version (1 or 2).
    pub version: u8,
    /// Maximum bytes per segment file.
    pub max_size: u64,
    /// Configured maximum number of segment files (`MaxFiles`), the
    /// latest configuration recorded in the size file. OTP rewrites
    /// the file on resize (`disk_log_1.erl:1573-1582`) and keeps
    /// traversing with the previous limit until a shrink completes,
    /// so this is the latest recorded configuration, not necessarily
    /// the limit an in-flight wrap traversal uses, and never a count
    /// of segment files observed on disk.
    pub max_files: u32,
}

/// Parse a wrap-log `.siz` sidecar.
///
/// Matches OTP's `read_size_file_version/1`: recognised shapes are
/// v2 (13 bytes, leading `?VERSION` byte) and v1 (8 bytes). Any other
/// content -- including empty, wrong-length, or 13 bytes with a
/// non-`?VERSION` leading byte -- returns the OTP catch-all default
/// `{{0, 0}, ?VERSION}` (`max_size=0, max_files=0, version=2`) rather
/// than an error.
pub fn parse_size(bytes: &[u8]) -> Result<DiskLogSize, DiskLogError> {
    match bytes.len() {
        // v2: <<Version:8, MaxSize:64, MaxFiles:32>>. The leading
        // version-byte guard is forward-compatibility headroom: a
        // future v3 with the same 13-byte length but a different
        // leading byte falls through to the OTP default below rather
        // than being silently decoded as v2.
        13 if bytes[0] == VERSION_TWO => Ok(DiskLogSize {
            version: 2,
            max_size: u64::from_be_bytes([
                bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8],
            ]),
            max_files: u32::from_be_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]),
        }),
        // v1: <<MaxSize:32, MaxFiles:32>>.
        8 => Ok(DiskLogSize {
            version: 1,
            max_size: u64::from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
            max_files: u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }),
        // OTP's `_ ->` catch-all (`disk_log_1.erl:1459-1462`) returns
        // `{{0, 0}, ?VERSION}` for any unrecognised or absent content,
        // including crash-truncated files. Return the same default so
        // callers get the same fallback values OTP produces.
        _ => Ok(default_size()),
    }
}

/// OTP's canonical "no usable size" result: `{{0, 0}, ?VERSION}`.
/// Returned for empty, wrong-length, or otherwise unrecognised `.siz`
/// content.
fn default_size() -> DiskLogSize {
    DiskLogSize {
        version: 2,
        max_size: 0,
        max_files: 0,
    }
}
