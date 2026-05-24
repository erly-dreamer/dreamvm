//! Wrap-log `.idx` sidecar parser.
//!
//! Reference: `disk_log_1.erl:1248-1268` (`read_index_file/1`, the
//! canonical decoder and its fallback).
//! Three on-disk versions exist; the leading bytes discriminate.

use crate::error::DiskLogError;

/// `?VERSION = 2` (`disk_log.hrl:27`). The current `.idx` shape.
const VERSION_TWO: u8 = 2;

/// OTP's per-instance file cap, per
/// `lib/kernel/src/disk_log.hrl:41` (`?MAX_FILES = 65000`).
/// Applies to v1 and v2 `.idx` formats; v0 has no such bound
/// (per `disk_log_1.erl:1248-1269`).
const MAX_FILES: u32 = 65000;

/// Parsed `.idx` content. The `cur_file` field names the currently
/// being-written segment; the oldest segment to read from is
/// `(cur_file mod max_files) + 1` per
/// `disk_log_1::find_first_file/1` (which is consumer-side
/// orchestration).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLogIndex {
    /// On-disk format version (0, 1, or 2).
    pub version: u8,
    /// 1-based current-file number.
    pub cur_file: u32,
    /// Per-segment entry-count counters in segment-number order.
    /// In v0 / v1 these are `u32`s on disk; in v2 they are `u64`s.
    /// Surfaced as `u64` regardless to keep the public API
    /// version-agnostic.
    pub file_counters: Vec<u64>,
}

/// Parse a wrap-log `.idx` sidecar.
pub fn parse_index(bytes: &[u8]) -> Result<DiskLogIndex, DiskLogError> {
    // v2 discriminator: `<<0:8, 0:32, 2:8, CurF:32, [Sz:64 ...]>>`.
    // 6-byte fixed prefix + 4-byte CurF = 10-byte minimum header.
    // OTP requires `0 < CurF, CurF < ?MAX_FILES`
    // (`disk_log_1.erl:1253-1255`); a zero CurF falls to the fallback.
    if bytes.len() >= 10 && bytes[0] == 0 && bytes[1..5] == [0, 0, 0, 0] && bytes[5] == VERSION_TWO
    {
        let cur_file = read_u32(bytes, 6);
        if cur_file >= MAX_FILES {
            return Err(DiskLogError::CurFileExceedsMax {
                cur_file,
                max: MAX_FILES,
                version: 2,
            });
        }
        if cur_file > 0 {
            let mut file_counters = Vec::new();
            let mut cursor = 10usize;
            while cursor + 8 <= bytes.len() {
                file_counters.push(read_u64(bytes, cursor));
                cursor += 8;
            }
            // Trailing bytes shorter than a u64 are ignored, matching
            // OTP's `loop_index/3` final clause.
            return Ok(DiskLogIndex {
                version: 2,
                cur_file,
                file_counters,
            });
        }
    }

    // v1 discriminator: `<<0:8, CurF:32, [Sz:32 ...]>>`. 5 bytes
    // minimum. OTP requires `0 < CurF, CurF < ?MAX_FILES`
    // (`disk_log_1.erl:1257-1258`); a zero CurF falls to the fallback.
    if bytes.len() >= 5 && bytes[0] == 0 {
        let cur_file = read_u32(bytes, 1);
        if cur_file >= MAX_FILES {
            return Err(DiskLogError::CurFileExceedsMax {
                cur_file,
                max: MAX_FILES,
                version: 1,
            });
        }
        if cur_file > 0 {
            let mut file_counters = Vec::new();
            let mut cursor = 5usize;
            while cursor + 4 <= bytes.len() {
                file_counters.push(u64::from(read_u32(bytes, cursor)));
                cursor += 4;
            }
            return Ok(DiskLogIndex {
                version: 1,
                cur_file,
                file_counters,
            });
        }
    }

    // v0 discriminator: `<<CurF:8, [Sz:32 ...]>>`. OTP requires
    // `0 < CurF` (`disk_log_1.erl:1260`); a zero first byte falls
    // to the fallback. An all-zero leading byte was already
    // classified as v1 above (and rejected there too when too short),
    // but an explicit zero guard here keeps the fallback semantics
    // correct regardless of ordering.
    if !bytes.is_empty() && bytes[0] != 0 {
        let cur_file = u32::from(bytes[0]);
        let mut file_counters = Vec::new();
        let mut cursor = 1usize;
        while cursor + 4 <= bytes.len() {
            file_counters.push(u64::from(read_u32(bytes, cursor)));
            cursor += 4;
        }
        return Ok(DiskLogIndex {
            version: 0,
            cur_file,
            file_counters,
        });
    }

    // An empty or unrecognised .idx falls back to OTP's canonical
    // `read_index_file/1` return value of `{1, 0, 0, 0}` --
    // `CurFileNo = 1`, zero counters (`disk_log_1.erl:1262-1268`).
    Ok(DiskLogIndex {
        version: 0,
        cur_file: 1,
        file_counters: Vec::new(),
    })
}

/// Read a 4-byte big-endian u32. Mirror of `segment.rs::read_u32`:
/// the caller has already bounds-checked the slice, but we
/// re-assert via `try_into` so a future refactor that touches one
/// helper without checking call sites does not open a panic path.
fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    let slice: [u8; 4] = bytes[offset..offset + 4]
        .try_into()
        .expect("caller guarded bytes.len() >= offset + 4");
    u32::from_be_bytes(slice)
}

/// Read an 8-byte big-endian u64. Same posture as [`read_u32`].
fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    let slice: [u8; 8] = bytes[offset..offset + 8]
        .try_into()
        .expect("caller guarded bytes.len() >= offset + 8");
    u64::from_be_bytes(slice)
}
