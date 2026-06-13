//! Internal-format halt-log writer: the byte-exact inverse of
//! [`crate::parse_segment`] / the entry iterator.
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
//! Each item frame mirrors OTP's `logl/3` (`disk_log_1.erl:95-107`):
//!
//! ```text
//! <<Size:32, ?BIGMAGICHEAD:32, Term/binary>>                  (Size <  ?MIN_MD5_TERM)
//! <<Size:32, ?BIGMAGICHEAD:32, md5(<<Size:32>>):128, Term>>   (Size >= ?MIN_MD5_TERM)
//! ```
//!
//! `Size` is `byte_size(Term)` -- the length of the already-encoded
//! payload binary (for ETF, that is `term_to_binary(T)`, version byte
//! included). The 16-byte MD5 on large entries is `md5(<<Size:32>>)`,
//! the digest of the size word only, exactly as the parser verifies in
//! [`crate::DiskLogSegment::entries`].
//!
//! # File-header status word
//!
//! OTP opens an internal log by writing `[?LOGMAGIC, ?OPENED]` and, on
//! clean close, overwrites the status word at offset 4 with `?CLOSED`
//! (`new_int_file/2` -> `disk_log_1.erl:404-411`; `mark/3` -> `:481-483`,
//! reached from `close/3` -> `:317-323`). A whole-file writer has no
//! crash window between those two states, so it writes the terminal
//! `?CLOSED` status directly: the bytes are identical to what OTP leaves
//! behind after a clean `disk_log:close/1`.
//!
//! # Sans-io
//!
//! [`encode_halt_log`] is pure: items in, bytes out, no filesystem.
//! [`write_halt_log`] is the thin `std::fs` whole-file wrapper, mirroring
//! the [`crate::parse_segment`] (sans-io) / consumer-side I/O split.

use std::io;
use std::path::Path;

use md5::{Digest as _, Md5};

/// `?LOGMAGIC = <<1,2,3,4>>` (`disk_log.hrl:47`).
const LOGMAGIC: [u8; 4] = [1, 2, 3, 4];
/// `?CLOSED = <<99,88,77,11>>` (`disk_log.hrl:49`). Terminal status of a
/// cleanly-closed log.
const CLOSED: [u8; 4] = [99, 88, 77, 11];
/// `?BIGMAGICHEAD = <<98,87,76,65>>` (`disk_log.hrl:37`). Current per-item
/// frame magic.
const BIGMAGICHEAD: [u8; 4] = [98, 87, 76, 65];
/// `?MIN_MD5_TERM = 65528` (`disk_log.hrl:39`). Items whose payload is at
/// or above this size carry the `md5(<<Size:32>>)` digest.
const MIN_MD5_TERM: usize = 65_528;

/// Append one item frame for `payload` to `out`, mirroring OTP's `logl/3`
/// (`disk_log_1.erl:95-107`).
///
/// `payload` is the already-encoded item binary (e.g. `term_to_binary(T)`).
/// The caller owns the encoding; this function owns only the framing.
///
/// Returns the number of payload bytes (so callers can track totals); the
/// framing overhead is `?HEADERSZ` (+16 for large items).
fn append_item_frame(out: &mut Vec<u8>, payload: &[u8]) {
    let size = payload.len() as u32;
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&BIGMAGICHEAD);
    if payload.len() >= MIN_MD5_TERM {
        // OTP: `MD5 = erlang:md5(BSz)` where `BSz = <<Sz:32>>`
        // (`disk_log_1.erl:102`). The digest covers the 4-byte size word
        // only, never the payload -- the same thing the parser verifies.
        let md5: [u8; 16] = Md5::digest(size.to_be_bytes()).into();
        out.extend_from_slice(&md5);
    }
    out.extend_from_slice(payload);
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
/// round-trips exactly through [`crate::parse_segment`].
pub fn encode_halt_log<I, B>(items: I) -> Vec<u8>
where
    I: IntoIterator<Item = B>,
    B: AsRef<[u8]>,
{
    let mut out = Vec::new();
    out.extend_from_slice(&LOGMAGIC);
    out.extend_from_slice(&CLOSED);
    for item in items {
        append_item_frame(&mut out, item.as_ref());
    }
    out
}

/// Encode a halt-log and write it to `path` as a single whole-file
/// `std::fs::write` (no in-place buddy-style updates).
///
/// Thin I/O wrapper over [`encode_halt_log`]; the framing is identical.
/// Any pre-existing file at `path` is truncated and replaced, matching the
/// `{repair, truncate}` posture `ets:tab2file` opens a fresh log with
/// (`ets.erl:2894` -> `disk_log:open([... {repair, truncate}])`).
pub fn write_halt_log<P, I, B>(path: P, items: I) -> io::Result<()>
where
    P: AsRef<Path>,
    I: IntoIterator<Item = B>,
    B: AsRef<[u8]>,
{
    let bytes = encode_halt_log(items);
    std::fs::write(path, bytes)
}
