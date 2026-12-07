//! Segment file (halt-log or one wrap-log segment) parser plus
//! per-entry iterator. Internal-format only.
//!
//! Reference: the `disk_log.hrl` constants and OTP's `handle_chunk_ro`
//! scanner in `disk_log_1.erl`, which this iterator follows.

use md5::{Digest as _, Md5};

use crate::disk_log::entry::DiskLogEntry;
use crate::disk_log::error::DiskLogError;

/// Framing constants shared by the reader, the whole-file writer
/// ([`crate::disk_log::write`]), and the probe. This module owns the
/// on-disk spellings; each value is per `disk_log.hrl`.
pub(crate) const LOGMAGIC: [u8; 4] = [1, 2, 3, 4];
/// `?CLOSED = <<99,88,77,11>>`.
pub(crate) const CLOSED: [u8; 4] = [99, 88, 77, 11];
/// `?OPENED = <<6,7,8,9>>`.
pub(crate) const OPENED: [u8; 4] = [6, 7, 8, 9];
/// Current per-item frame magic, `?BIGMAGICINT`.
pub(crate) const BIGMAGIC: [u8; 4] = [98, 87, 76, 65];
/// Legacy per-item frame magic, `?MAGICINT`. Recognised on read for
/// files written by pre-2a OTP.
pub(crate) const LEGACY_MAGIC: [u8; 4] = [12, 33, 44, 55];
/// `?MIN_MD5_TERM`. Entries with declared size at or above this
/// threshold carry an additional 16-byte MD5 of the size word
/// between the entry header and the payload.
pub(crate) const MIN_MD5_TERM: u32 = 65_528;

/// The same five values as big-endian words, for the word-at-a-time
/// reads below. Derived from the byte arrays so the on-disk
/// spellings stay the single source.
const LOGMAGIC_WORD: u32 = u32::from_be_bytes(LOGMAGIC);
const CLOSED_WORD: u32 = u32::from_be_bytes(CLOSED);
const OPENED_WORD: u32 = u32::from_be_bytes(OPENED);
const BIGMAGIC_WORD: u32 = u32::from_be_bytes(BIGMAGIC);
const LEGACY_MAGIC_WORD: u32 = u32::from_be_bytes(LEGACY_MAGIC);

/// Eight-byte file header, `?HEADSZ = 8` (`disk_log.hrl`).
const HEADER_LEN: usize = 8;
/// Eight-byte per-entry frame header, `?HEADERSZ = 8`.
const FRAME_HEADER_LEN: usize = 8;
/// Sixteen-byte MD5 trailer for large entries.
const MD5_LEN: usize = 16;

/// Segment open/closed status from the file header.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentStatus {
    /// `?CLOSED`. Cleanly flushed and closed.
    Closed,
    /// `?OPENED`. The log was open or a writer crashed mid-write.
    /// OTP's `read_only` mode still consumes the file; we follow.
    Opened,
}

/// Parsed segment-file header.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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
            resyncing: false,
        }
    }
}

/// Parse a single disk_log segment file.
///
/// # Errors
///
/// Returns [`DiskLogError::SegmentHeaderTruncated`] when fewer than 8
/// bytes are supplied, [`DiskLogError::NotASegmentFile`] when the
/// leading magic word is not `?LOGMAGIC`, and
/// [`DiskLogError::InvalidStatus`] when the status word is neither
/// `?CLOSED` nor `?OPENED`.
pub fn parse_segment(bytes: &[u8]) -> Result<DiskLogSegment<'_>, DiskLogError> {
    if bytes.len() < HEADER_LEN {
        return Err(DiskLogError::SegmentHeaderTruncated { len: bytes.len() });
    }
    let magic = read_u32(bytes, 0);
    if magic != LOGMAGIC_WORD {
        return Err(DiskLogError::NotASegmentFile { magic });
    }
    let status_raw = read_u32(bytes, 4);
    let status = match status_raw {
        CLOSED_WORD => SegmentStatus::Closed,
        OPENED_WORD => SegmentStatus::Opened,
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
    /// Whether the cursor sits inside bytes an earlier error already
    /// reported, rather than at a frame boundary.
    resyncing: bool,
}

impl Iterator for EntryIter<'_> {
    type Item = Result<DiskLogEntry, DiskLogError>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.next_frame()?;
        self.resyncing = matches!(
            item,
            Err(DiskLogError::EntryBadMagic { .. }
                | DiskLogError::EntryBadMd5 { .. }
                | DiskLogError::EntrySizeOverflow { .. })
        );
        Some(item)
    }
}

impl EntryIter<'_> {
    fn next_frame(&mut self) -> Option<Result<DiskLogEntry, DiskLogError>> {
        let total = self.bytes.len() as u64;
        if self.cursor >= total {
            return None;
        }
        // Fewer bytes than a frame header: a clean end only when nothing
        // remains. A tail an earlier error is still walking was reported
        // there; a tail after a complete frame is an unfinished header.
        if self.cursor + FRAME_HEADER_LEN as u64 > total {
            if self.resyncing {
                return None;
            }
            let unfinished = DiskLogError::EntryHeaderTruncated {
                offset: self.cursor,
                remaining: total - self.cursor,
            };
            self.cursor = total;
            return Some(Err(unfinished));
        }
        let pos = self.cursor as usize;
        let size = read_u32(self.bytes, pos);
        let magic = read_u32(self.bytes, pos + 4);

        if magic == BIGMAGIC_WORD {
            if size < MIN_MD5_TERM {
                Some(self.consume_small(size))
            } else {
                Some(self.consume_large(size))
            }
        } else if magic == LEGACY_MAGIC_WORD {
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
                // A recognized frame whose payload is not fully present is a
                // truncated tail: OTP's read-only chunker keeps the frame
                // boundary and re-reads, never scanning inside it. End the
                // scan so bytes of the partial payload are not parsed as
                // frames.
                self.cursor = total;
                return Err(DiskLogError::EntrySizeOverflow {
                    offset: entry_offset,
                    declared: size,
                    remaining,
                });
            }
        };
        let payload = &self.bytes[payload_start as usize..payload_end as usize];
        let term = erly_etf::decode_with_prefix(payload).map_err(|source| DiskLogError::Etf {
            offset: payload_start,
            source,
        });
        self.cursor = payload_end;
        term.map(|term| DiskLogEntry {
            term,
            offset: entry_offset,
            payload_offset: payload_start,
            payload_size: size,
            stored_md5: None,
        })
    }

    /// Consume an entry whose frame is
    /// `[size:32, magic:32, md5:16, payload]`. The 16-byte MD5
    /// is the digest of the 4-byte big-endian size word
    /// (`md5(<<Size:32>>)`); we read it and verify it against the size
    /// word inline before trusting the declared payload length.
    ///
    /// OTP's `handle_chunk_ro` verifies the stored MD5 against
    /// `md5(<<Size:32>>)` *before* trusting the size word. We follow
    /// the same clause order:
    ///
    /// - MD5 matches and the full payload is present -> consume it.
    /// - MD5 matches but the payload is incomplete -> `EntrySizeOverflow`
    ///   and the scan ends. The verified size word makes this a truncated
    ///   final entry (OTP keeps it as a continuation and re-reads more
    ///   bytes), so its partial payload is not searched for frames.
    /// - MD5 does NOT match -> the size word is untrustworthy, so we do
    ///   NOT consume `size` bytes. Per OTP's
    ///   `<<_BadMD5:16/binary, _:1/unit:8, Tail2/binary>>` clause, count
    ///   the entry Bad and resume scanning 25 bytes past the entry start
    ///   (8 header + 16 MD5 + 1).
    fn consume_large(&mut self, size: u32) -> Result<DiskLogEntry, DiskLogError> {
        let entry_offset = self.cursor;
        let total = self.bytes.len() as u64;
        // The MD5 sits between the frame header and the payload.
        let md5_start = entry_offset + FRAME_HEADER_LEN as u64;
        let payload_start = md5_start + MD5_LEN as u64;

        // The 16-byte MD5 must be fully present to verify it. If it is not,
        // the entry is a truncated tail (the scan ends there, as for any
        // incomplete frame); report the size overflow against the bytes that
        // would have followed.
        if payload_start > total {
            let remaining = total.saturating_sub(md5_start);
            self.cursor = total;
            return Err(DiskLogError::EntrySizeOverflow {
                offset: entry_offset,
                declared: size,
                remaining,
            });
        }

        let md5_slice = &self.bytes[md5_start as usize..payload_start as usize];
        let mut stored_md5 = [0u8; 16];
        stored_md5.copy_from_slice(md5_slice);

        // Verify the MD5 against the size word before trusting `size`.
        let expected: [u8; 16] = Md5::digest(size.to_be_bytes()).into();
        if stored_md5 != expected {
            // OTP advances 8 + 16 + 1 = 25 bytes from the entry start on a
            // wrong MD5 (the `_:1/unit:8` after `_BadMD5:16`). It only does so
            // when at least one byte follows the MD5; with nothing after the
            // MD5 the entry is a truncated tail and the scan ends.
            self.cursor = if payload_start < total {
                entry_offset + (FRAME_HEADER_LEN + MD5_LEN + 1) as u64
            } else {
                total
            };
            return Err(DiskLogError::EntryBadMd5 {
                offset: entry_offset,
                declared: size,
            });
        }

        let payload_end = match payload_start.checked_add(u64::from(size)) {
            Some(v) if v <= total => v,
            _ => {
                let remaining = total.saturating_sub(payload_start);
                self.cursor = total;
                return Err(DiskLogError::EntrySizeOverflow {
                    offset: entry_offset,
                    declared: size,
                    remaining,
                });
            }
        };

        let payload = &self.bytes[payload_start as usize..payload_end as usize];
        let term = erly_etf::decode_with_prefix(payload).map_err(|source| DiskLogError::Etf {
            offset: payload_start,
            source,
        });
        self.cursor = payload_end;
        term.map(|term| DiskLogEntry {
            term,
            offset: entry_offset,
            payload_offset: payload_start,
            payload_size: size,
            stored_md5: Some(stored_md5),
        })
    }
}

/// Read a 4-byte big-endian u32 at `offset`. The caller has
/// already bounds-checked the slice (`bytes.len() >= offset + 4`);
/// the `try_into` re-asserts that invariant so a future refactor
/// that touches one caller without checking it panics here rather
/// than reading out of bounds.
fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    let slice: [u8; 4] = bytes[offset..offset + 4]
        .try_into()
        .expect("caller guarded bytes.len() >= offset + 4");
    u32::from_be_bytes(slice)
}
