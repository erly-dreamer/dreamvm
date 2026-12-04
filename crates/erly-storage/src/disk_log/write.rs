//! Internal-format halt-log writer: the inverse of
//! [`crate::disk_log::parse_segment`] / the entry iterator. Bytes produced here
//! parse back through [`crate::disk_log::parse_segment`].
//!
//! # What this produces
//!
//! A complete, cleanly-closed `disk_log` halt-log file in internal
//! format. The output is the same container the parser consumes:
//!
//! ```text
//! [?LOGMAGIC:32][?CLOSED:32]          -- 8-byte file header
//! <item frame> <item frame> ...        -- one frame per logged binary
//! ```
//!
//! Each item frame mirrors OTP's `logl/3`:
//!
//! ```text
//! <<Size:32, ?BIGMAGICHEAD:32, Term/binary>>                  (Size <  ?MIN_MD5_TERM)
//! <<Size:32, ?BIGMAGICHEAD:32, md5(<<Size:32>>):128, Term>>   (Size >= ?MIN_MD5_TERM)
//! ```
//!
//! `Size` is `byte_size(Term)` -- the length of the already-encoded
//! payload binary (for ETF, that is `term_to_binary(T)`, version byte
//! included). The 16-byte MD5 on large entries is `md5(<<Size:32>>)`,
//! the digest of the size word only, matching what the parser verifies
//! in [`crate::disk_log::DiskLogSegment::entries`].
//!
//! # File-header status word
//!
//! OTP opens an internal log by writing `[?LOGMAGIC, ?OPENED]` and, on
//! a clean close, overwrites the status word at offset 4 with `?CLOSED`.
//! A whole-file writer has no crash window between those two states, so
//! it writes the terminal `?CLOSED` status directly: bytes returned by
//! [`encode_halt_log`] are identical to what OTP leaves behind after a
//! clean `disk_log:close/1`. That completion guarantee covers the
//! in-memory buffer only: [`write_halt_log`]'s single
//! `std::fs::write` is not atomic, and an I/O failure mid-write can
//! leave a truncated file at `path` (whose readers then see whatever
//! prefix reached disk, per OTP's opened/truncated-file semantics).
//!
//! # Sans-io
//!
//! [`encode_halt_log`] is pure: items in, bytes out, no filesystem.
//! [`write_halt_log`] is the thin `std::fs` whole-file wrapper, mirroring
//! the [`crate::disk_log::parse_segment`] (sans-io) / caller-side I/O split.

use std::io;
use std::path::Path;

use md5::{Digest as _, Md5};

use crate::disk_log::segment::{BIGMAGIC, CLOSED, LOGMAGIC};

/// The MD5 threshold in the writer's length domain. The on-disk
/// value is owned by the segment parser's shared constants; `u32 ->
/// usize` is lossless on every supported target.
const MIN_MD5_TERM: usize = crate::disk_log::segment::MIN_MD5_TERM as usize;

const FILE_HEADER_LEN: usize = LOGMAGIC.len() + CLOSED.len();
const ITEM_FRAME_HEADER_LEN: usize = size_of::<u32>() + BIGMAGIC.len();

/// Append one item frame for `payload` to `out`, mirroring OTP's `logl/3`.
///
/// `payload` is the already-encoded item binary (e.g. `term_to_binary(T)`).
/// The caller owns the encoding; this function owns only the framing.
fn append_item_frame(out: &mut Vec<u8>, payload: &[u8]) {
    let size = payload.len() as u32;
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&BIGMAGIC);
    if payload.len() >= MIN_MD5_TERM {
        // OTP: `MD5 = erlang:md5(BSz)` where `BSz = <<Sz:32>>`
        // (`disk_log_1.erl:102`). The digest covers the 4-byte size word
        // only, never the payload -- the same thing the parser verifies.
        let md5: [u8; 16] = Md5::digest(size.to_be_bytes()).into();
        out.extend_from_slice(&md5);
    }
    out.extend_from_slice(payload);
}

/// Incremental encoder for a cleanly closed internal-format halt log.
///
/// Callers that produce item payloads one at a time can append each payload
/// directly instead of retaining every encoded item until the log is framed.
#[derive(Debug)]
pub struct HaltLogEncoder {
    out: Vec<u8>,
}

impl HaltLogEncoder {
    /// Start a halt log with its cleanly closed file header.
    pub fn new() -> Self {
        let mut out = Vec::with_capacity(FILE_HEADER_LEN);
        out.extend_from_slice(&LOGMAGIC);
        out.extend_from_slice(&CLOSED);
        Self { out }
    }

    /// Append one already-encoded item payload.
    pub fn append_item(&mut self, payload: &[u8]) {
        append_item_frame(&mut self.out, payload);
    }

    /// Finish the log and return its encoded bytes.
    pub fn finish(self) -> Vec<u8> {
        self.out
    }
}

impl Default for HaltLogEncoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Encode a cleanly-closed internal-format halt-log from already-encoded
/// item payloads (sans-io).
///
/// Each element of `items` is one item's payload binary, framed in order.
/// For an ETS snapshot the payloads are `term_to_binary(Header)` followed by
/// `term_to_binary(Object_i)` and the optional trailer; this crate does not
/// interpret them -- it only frames bytes.
///
/// The result begins with the 8-byte `[?LOGMAGIC][?CLOSED]` file header and
/// round-trips through [`crate::disk_log::parse_segment`].
pub fn encode_halt_log<I, B>(items: I) -> Vec<u8>
where
    I: IntoIterator<Item = B>,
    B: AsRef<[u8]>,
{
    let items = items.into_iter();
    let mut encoder = HaltLogEncoder::new();
    let frame_headers = items.size_hint().0.saturating_mul(ITEM_FRAME_HEADER_LEN);
    // Payload lengths are not available without buffering the iterator.
    // Reserve the guaranteed frame bytes and let payload appends grow as needed.
    let _ = encoder.out.try_reserve(frame_headers);
    for item in items {
        encoder.append_item(item.as_ref());
    }
    encoder.finish()
}

/// Encode a halt-log and write it to `path` as a single whole-file
/// `std::fs::write` (no in-place buddy-style updates).
///
/// Thin I/O wrapper over [`encode_halt_log`]; the framing is identical.
/// Any pre-existing file at `path` is truncated and replaced, matching
/// the `{repair, truncate}` posture `ets:tab2file/2,3` opens a fresh
/// log with.
///
/// # Filesystem caveat
///
/// The write is a single truncating `std::fs::write`, not an atomic
/// publication: an I/O failure mid-write can leave a truncated file
/// whose 8-byte header already carries the terminal `?CLOSED` status.
/// Readers recover per OTP's opened/truncated-file semantics; callers
/// that need all-or-nothing publication stage the bytes themselves.
pub fn write_halt_log<P, I, B>(path: P, items: I) -> io::Result<()>
where
    P: AsRef<Path>,
    I: IntoIterator<Item = B>,
    B: AsRef<[u8]>,
{
    let bytes = encode_halt_log(items);
    std::fs::write(path, bytes)
}
