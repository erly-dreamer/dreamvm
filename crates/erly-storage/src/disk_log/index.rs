//! Wrap-log `.idx` sidecar parser.
//!
//! Reference: OTP's `read_index_file/1` in `disk_log_1.erl` (the
//! canonical decoder and its fallback). Three on-disk versions exist;
//! the leading bytes discriminate.

use crate::disk_log::error::DiskLogError;

/// `?VERSION = 2` (`disk_log.hrl`). The current `.idx` shape.
const VERSION_TWO: u8 = 2;

/// OTP's per-instance file cap, `?MAX_FILES = 65000` in
/// `disk_log.hrl`. Applies to v1 and v2 `.idx` formats; v0 has no
/// such bound.
const MAX_FILES: u32 = 65000;

/// Parsed `.idx` content. The `cur_file` field names the segment
/// currently being written. Per OTP's `find_first_file/1`
/// (`disk_log_1.erl:1473-1482`), reading starts from the candidate
/// `(cur_file mod max_files) + 1` and then skips forward over absent
/// segment files until one exists or the current file is reached.
/// The formula names the oldest segment only while the ring size is
/// stable: while a shrink to a smaller `max_files` is in progress,
/// OTP keeps traversing with the previous limit
/// (`disk_log_1.erl:985-996`), so the candidate computed from the
/// new limit can differ from the segment OTP reads first.
/// Filesystem enumeration stays caller-side for this byte-only
/// parser.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLogIndex {
    /// On-disk format version (0, 1, or 2). Note: the parser's
    /// fallback for an empty or unrecognised `.idx` is OTP's
    /// `{1, 0, 0, 0}`, surfaced as `version: 0` with `cur_file: 1`
    /// and no counters, shape-identical to a minimal recognised
    /// legacy v0 file, so `version == 0` alone cannot distinguish a
    /// fallback result from real legacy data.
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
    // OTP's guard is `0 < CurF, CurF < ?MAX_FILES`
    // (`disk_log_1.erl:1253-1255`). When the guard fails OTP falls
    // through to the next pattern -- it does NOT error. A CurF that
    // is zero or >= MAX_FILES causes both conditions below to fail,
    // letting the v1 and v0 branches (and the final fallback) run.
    if bytes.len() >= 10 && bytes[0] == 0 && bytes[1..5] == [0, 0, 0, 0] && bytes[5] == VERSION_TWO
    {
        let cur_file = read_u32(bytes, 6);
        if cur_file > 0 && cur_file < MAX_FILES {
            let mut file_counters = Vec::with_capacity((bytes.len() - 10) / 8);
            let mut cursor = 10usize;
            while cursor + 8 <= bytes.len() {
                file_counters.push(read_u64(bytes, cursor));
                cursor += 8;
            }
            // A torn write can leave residual bytes shorter than a full
            // 8-byte counter. OTP's production reader treats EOF-with-
            // residual as corruption: its final `parse_index/8` clause
            // returns `{1, 0, 0, 0}` rather than the partial counter set
            // (`disk_log_1.erl:1283-1292` -- clean EOF returns the parsed
            // counters only `when 0 =:= byte_size(B)`; otherwise the
            // `_ErrorOrEof -> {1, 0, 0, 0}` fallback discards everything).
            // OTP's `case` commits to a version once its discriminator
            // matches, so a residual here returns the default directly --
            // it does NOT retry the buffer as a lower-version `.idx`.
            return Ok(if cursor == bytes.len() {
                DiskLogIndex {
                    version: 2,
                    cur_file,
                    file_counters,
                }
            } else {
                default_index()
            });
        }
    }

    // v1 discriminator: `<<0:8, CurF:32, [Sz:32 ...]>>`. 5 bytes
    // minimum. OTP's guard is `0 < CurF, CurF < ?MAX_FILES`
    // (`disk_log_1.erl:1257-1258`). Same fall-through posture as v2:
    // when the guard fails OTP proceeds to v0, then the fallback.
    if bytes.len() >= 5 && bytes[0] == 0 {
        let cur_file = read_u32(bytes, 1);
        if cur_file > 0 && cur_file < MAX_FILES {
            let mut file_counters = Vec::with_capacity((bytes.len() - 5) / 4);
            let mut cursor = 5usize;
            while cursor + 4 <= bytes.len() {
                file_counters.push(u64::from(read_u32(bytes, cursor)));
                cursor += 4;
            }
            // Residual bytes shorter than a 4-byte counter -> OTP's
            // production `parse_index/8` discards all and returns the
            // default (`disk_log_1.erl:1283-1292`). See the v2 path above.
            return Ok(if cursor == bytes.len() {
                DiskLogIndex {
                    version: 1,
                    cur_file,
                    file_counters,
                }
            } else {
                default_index()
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
        let mut file_counters = Vec::with_capacity((bytes.len() - 1) / 4);
        let mut cursor = 1usize;
        while cursor + 4 <= bytes.len() {
            file_counters.push(u64::from(read_u32(bytes, cursor)));
            cursor += 4;
        }
        // OTP reads v0 via `parse_index(CurF, 1, ...)`
        // (`disk_log_1.erl:1260`), i.e. with 32-bit counters, so a torn
        // v0 counter hits the same `{1, 0, 0, 0}` residual fallback.
        return Ok(if cursor == bytes.len() {
            DiskLogIndex {
                version: 0,
                cur_file,
                file_counters,
            }
        } else {
            default_index()
        });
    }

    // An empty or unrecognised .idx falls back to OTP's canonical
    // `read_index_file/1` return value of `{1, 0, 0, 0}` --
    // `CurFileNo = 1`, zero counters (`disk_log_1.erl:1262-1268`).
    Ok(default_index())
}

/// OTP's canonical "no usable index" result: `{1, 0, 0, 0}` --
/// `CurFileNo = 1` with zero counters. Returned for an empty or
/// unrecognised `.idx` and for any torn write that leaves a partial
/// trailing counter.
fn default_index() -> DiskLogIndex {
    DiskLogIndex {
        version: 0,
        cur_file: 1,
        file_counters: Vec::new(),
    }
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
