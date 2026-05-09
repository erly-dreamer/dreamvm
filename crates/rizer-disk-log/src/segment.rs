//! Segment file (halt-log or one wrap-log segment) parser plus
//! per-entry iterator. Internal-format only at v0.1.
//!
//! Reference: `disk_log.hrl:31-49` (constants), `disk_log_1.erl:230-310`
//! (the `handle_chunk_ro` scanner this iterator follows).

use crate::entry::DiskLogEntry;
use crate::error::DiskLogError;

/// `?LOGMAGIC = <<1,2,3,4>>` (`disk_log.hrl:47`).
const LOGMAGIC: u32 = 0x0102_0304;
/// `?CLOSED = <<99,88,77,11>>` (`disk_log.hrl:49`).
const CLOSED: u32 = 0x6358_4d0b;
/// `?OPENED = <<6,7,8,9>>` (`disk_log.hrl:48`).
const OPENED: u32 = 0x0607_0809;

/// Current frame magic, `?BIGMAGICINT = 1649888321`
/// (`disk_log.hrl:38`).
const BIGMAGIC: u32 = 1_649_888_321;
/// Legacy frame magic, `?MAGICINT = 203500599` (`disk_log.hrl:36`).
/// Recognised on read for files written by pre-2a OTP.
const LEGACY_MAGIC: u32 = 203_500_599;
/// `?MIN_MD5_TERM = 65528` (`disk_log.hrl:39`). Entries with
/// declared size at or above this threshold carry an additional
/// 16-byte MD5 of the size word between the entry header and the
/// payload.
const MIN_MD5_TERM: u32 = 65_528;

/// Eight-byte file header, `?HEADSZ = 8` (`disk_log.hrl:31`).
const HEADER_LEN: usize = 8;
/// Eight-byte per-entry frame header, `?HEADERSZ = 8`.
const FRAME_HEADER_LEN: usize = 8;
/// Sixteen-byte MD5 trailer for large entries.
const MD5_LEN: usize = 16;

/// Segment open/closed status from the file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentStatus {
    /// `?CLOSED`. Cleanly flushed and closed.
    Closed,
    /// `?OPENED`. The log was open or a writer crashed mid-write.
    /// OTP's `read_only` mode still consumes the file; we follow.
    Opened,
}

/// Parsed segment-file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentHeader {
    /// Status flag from the 4-byte status word at offset 4.
    pub status: SegmentStatus,
}

/// A parsed disk_log segment.
#[derive(Debug, Clone)]
pub struct DiskLogSegment<'a> {
    bytes: &'a [u8],
    header: SegmentHeader,
}

impl<'a> DiskLogSegment<'a> {
    /// Parsed file-header fields.
    pub fn header(&self) -> &SegmentHeader {
        &self.header
    }

    /// The underlying byte slice, returned at the original borrow
    /// lifetime.
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Iterate every entry after the 8-byte file header.
    pub fn entries(&self) -> impl Iterator<Item = Result<DiskLogEntry, DiskLogError>> + '_ {
        EntryIter {
            bytes: self.bytes,
            cursor: HEADER_LEN as u64,
        }
    }
}

/// Parse a single disk_log segment file.
pub fn parse_segment(bytes: &[u8]) -> Result<DiskLogSegment<'_>, DiskLogError> {
    if bytes.len() < HEADER_LEN {
        return Err(DiskLogError::SegmentHeaderTruncated { len: bytes.len() });
    }
    let magic = read_u32(bytes, 0);
    if magic != LOGMAGIC {
        return Err(DiskLogError::NotASegmentFile { magic });
    }
    let status_raw = read_u32(bytes, 4);
    let status = match status_raw {
        CLOSED => SegmentStatus::Closed,
        OPENED => SegmentStatus::Opened,
        other => return Err(DiskLogError::InvalidStatus { status: other }),
    };
    Ok(DiskLogSegment {
        bytes,
        header: SegmentHeader { status },
    })
}

/// Iterator over decoded entries. Tracks an absolute byte cursor
/// so per-entry offsets in `Result<DiskLogEntry, DiskLogError>`
/// are file-absolute.
struct EntryIter<'a> {
    bytes: &'a [u8],
    cursor: u64,
}

impl Iterator for EntryIter<'_> {
    type Item = Result<DiskLogEntry, DiskLogError>;

    fn next(&mut self) -> Option<Self::Item> {
        let total = self.bytes.len() as u64;
        // Need at least one full frame header to attempt a
        // decode; anything shorter is end-of-stream.
        if self.cursor + FRAME_HEADER_LEN as u64 > total {
            return None;
        }
        let pos = self.cursor as usize;
        let size = read_u32(self.bytes, pos);
        let magic = read_u32(self.bytes, pos + 4);

        if magic == BIGMAGIC {
            if size < MIN_MD5_TERM {
                Some(self.consume_small(size))
            } else {
                Some(self.consume_large(size))
            }
        } else if magic == LEGACY_MAGIC {
            // Legacy framing: same shape as small BIGMAGIC --
            // no MD5 regardless of size (pre-2a predates MD5).
            Some(self.consume_small(size))
        } else {
            // Bad magic: per OTP `handle_chunk_ro`'s catch-all,
            // advance one byte. Surface the error item but keep
            // iterating on the next call.
            let bad = DiskLogError::EntryBadMagic {
                offset: self.cursor,
                magic,
            };
            self.cursor += 1;
            Some(Err(bad))
        }
    }
}

impl EntryIter<'_> {
    /// Consume an entry whose frame is `[size:32, magic:32, payload]`
    /// (no MD5).
    fn consume_small(&mut self, size: u32) -> Result<DiskLogEntry, DiskLogError> {
        let entry_offset = self.cursor;
        let total = self.bytes.len() as u64;
        let payload_start = entry_offset + FRAME_HEADER_LEN as u64;
        let payload_end = match payload_start.checked_add(u64::from(size)) {
            Some(v) if v <= total => v,
            _ => {
                let remaining = total.saturating_sub(payload_start);
                // Advance one byte so subsequent calls can recover
                // any valid frames following the broken one --
                // matching the bad-magic arm's posture rather than
                // silently terminating iteration.
                self.cursor = entry_offset + 1;
                return Err(DiskLogError::EntrySizeOverflow {
                    offset: entry_offset,
                    declared: size,
                    remaining,
                });
            }
        };
        let payload = &self.bytes[payload_start as usize..payload_end as usize];
        let term = rizer_etf::decode_with_prefix(payload).map_err(|source| DiskLogError::Etf {
            offset: payload_start,
            source,
        });
        self.cursor = payload_end;
        term.map(|term| DiskLogEntry {
            term,
            offset: entry_offset,
        })
    }

    /// Consume an entry whose frame is
    /// `[size:32, magic:32, md5:16, payload]`. MD5 verification
    /// is deferred at v0.1 (no hash crate dependency); we read
    /// past the digest and trust the size.
    fn consume_large(&mut self, size: u32) -> Result<DiskLogEntry, DiskLogError> {
        let entry_offset = self.cursor;
        let total = self.bytes.len() as u64;
        let payload_start = entry_offset + (FRAME_HEADER_LEN + MD5_LEN) as u64;
        let payload_end = match payload_start.checked_add(u64::from(size)) {
            Some(v) if v <= total => v,
            _ => {
                let remaining = total.saturating_sub(payload_start);
                self.cursor = entry_offset + 1;
                return Err(DiskLogError::EntrySizeOverflow {
                    offset: entry_offset,
                    declared: size,
                    remaining,
                });
            }
        };
        let payload = &self.bytes[payload_start as usize..payload_end as usize];
        let term = rizer_etf::decode_with_prefix(payload).map_err(|source| DiskLogError::Etf {
            offset: payload_start,
            source,
        });
        self.cursor = payload_end;
        term.map(|term| DiskLogEntry {
            term,
            offset: entry_offset,
        })
    }
}

/// Read a 4-byte big-endian u32 at `offset`. The caller has
/// already bounds-checked the slice (`bytes.len() >= offset + 4`);
/// we re-assert to keep the trust-model claim "all bounds-checked"
/// honest under future refactors.
fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    let slice: [u8; 4] = bytes[offset..offset + 4]
        .try_into()
        .expect("caller guarded bytes.len() >= offset + 4");
    u32::from_be_bytes(slice)
}
