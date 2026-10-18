//! OTP packet framing: line, length-prefixed, asn1, sunrm, cdr, fcgi, tpkt.

use super::*;

/// How `socket_recv_framed` resolves one frame from the leftover buffer.
///
/// Mirrors the inet driver's `tcp_remain` packet split for the framed
/// `{packet, _}` modes DREAM honours on the passive `recv` path.
#[derive(Debug)]
pub(crate) enum FrameMode {
    /// `{packet, line}` -- one line per frame, delimiter (`\n`) included, just
    /// like OTP's `TCP_PB_LINE`. `recv` returns each line up to and including
    /// the first `\n`.
    Line,
    /// `{packet, 1 | 2 | 4}` -- an N-byte big-endian length prefix; the prefix
    /// is stripped and the payload returned. `TCP_PB_1`/`TCP_PB_2`/`TCP_PB_4`.
    LenPrefix(u8),
    /// `{packet, http | http_bin}` -- one HTTP line per recv, parsed into a
    /// `{http_request | http_response | http_header | http_eoh | http_error}`
    /// structure via [`crate::http_parser`]. `binary` is `true` for `http_bin`
    /// (strings rendered as binaries) and `false` for `http` (charlists).
    /// `TCP_PB_HTTP` / `TCP_PB_HTTP_BIN`.
    Http { binary: bool },
    /// `{packet, sunrm}` -- Sun RPC record marking (`TCP_PB_RM`). A 4-byte
    /// big-endian header whose top bit is a last-fragment marker and whose low
    /// 31 bits are the record length: `plen = get_int32 & 0x7fffffff`. The frame
    /// returned is the **whole record including the 4-byte header** -- OTP's
    /// `packet_get_body` leaves `TCP_PB_RM` "as is" (`packet_parser.h:152`), and
    /// the fragment marker bit is never coalesced (each record is one frame).
    /// `packet_parser.c:286`.
    Sunrm,
    /// `{packet, tpkt}` -- ISO 8073 / RFC 1006 (`TCP_PB_TPKT`). A 4-byte header
    /// `03 00 LenHi LenLo` where `Len` (big-endian, bytes 2..4) is the total
    /// packet length **including** the 4-byte header. The whole packet (header +
    /// body) is returned. `packet_parser.c:451`.
    Tpkt,
    /// `{packet, asn1}` -- BER/DER TLV (`TCP_PB_ASN1`). Reads the tag (short or
    /// long `0x1f` form) and the definite-length encoding (short or long form)
    /// to find the total TLV length; the whole TLV (tag + length + content) is
    /// returned. `packet_parser.c:324`.
    Asn1,
    /// `{packet, cdr}` -- CORBA GIOP (`TCP_PB_CDR`). A 12-byte GIOP header
    /// (`GIOP` magic + major + minor + flags + message_type + 4-byte
    /// message_size) where flags bit 0 selects the byte order of `message_size`.
    /// The whole message (12-byte header + body) is returned. `packet_parser.c:365`.
    Cdr,
    /// `{packet, fcgi}` -- FastCGI record (`TCP_PB_FCGI`). An 8-byte header
    /// (version, type, requestId(2), contentLength(2), paddingLength, reserved).
    /// The frame returned is the 8-byte header + `contentLength` bytes; the
    /// trailing `paddingLength` bytes are stripped (OTP's `packet_get_body`
    /// subtracts `paddingLength`, `packet_parser.h:158`). `packet_parser.c:379`.
    Fcgi,
    /// The pinned packet decoder rejects an unrecognized enum after input arrives.
    Invalid,
}

impl FrameMode {
    /// Map a stored [`PacketMode`] to a framed-recv mode, or `None` for raw
    /// (`{packet, 0 | raw}`), which uses the plain [`socket_recv`] path.
    ///
    /// Unknown named modes return `None` and use raw passthrough.
    ///
    /// `http`/`httph` map to `Http { binary: false }` and `http_bin`/`httph_bin`
    /// to `Http { binary: true }`. OTP exposes only `http` and `http_bin` as the
    /// user-set option (the `httph*` variants are internal driver states), but
    /// `prim_inet` accepts them as aliases, so we map them too.
    pub(crate) fn from_packet_mode(mode: &PacketMode) -> Option<FrameMode> {
        match mode {
            PacketMode::DriverWord(_) => Some(FrameMode::Invalid),
            PacketMode::Size(0) => None,
            PacketMode::Size(n @ (1 | 2 | 4)) => Some(FrameMode::LenPrefix(*n)),
            PacketMode::Size(_) => None,
            PacketMode::Named(s) if s == "line" => Some(FrameMode::Line),
            PacketMode::Named(s) if s == "http" || s == "httph" => {
                Some(FrameMode::Http { binary: false })
            }
            PacketMode::Named(s) if s == "http_bin" || s == "httph_bin" => {
                Some(FrameMode::Http { binary: true })
            }
            PacketMode::Named(s) if s == "sunrm" => Some(FrameMode::Sunrm),
            PacketMode::Named(s) if s == "tpkt" => Some(FrameMode::Tpkt),
            PacketMode::Named(s) if s == "asn1" => Some(FrameMode::Asn1),
            PacketMode::Named(s) if s == "cdr" => Some(FrameMode::Cdr),
            PacketMode::Named(s) if s == "fcgi" => Some(FrameMode::Fcgi),
            PacketMode::Named(s) if s == "raw" => None,
            PacketMode::Named(_) => None,
        }
    }
}

/// Split one line (up to and including the first occurrence of `delim`) out of
/// `buf`, leaving the remainder in place. `None` if `delim` is not present
/// yet.
///
/// Shared by `{packet, line}` (where `delim` is the socket's current
/// `line_delimiter`, defaulting to `\n`) and the `{packet, http*}` line
/// tokeniser (which always uses `\n`). The HTTP parser strips the trailing
/// CRLF itself.
///
/// OTP: the `TCP_PB_LINE_LF` framing mode includes the delimiter in the
/// returned frame. `INET_LOPT_LINE_DELIM` controls the delimiter byte.
pub(super) fn try_extract_line(buf: &mut Vec<u8>, delim: u8) -> Option<Vec<u8>> {
    let pos = buf.iter().position(|&b| b == delim)?;
    // Include the delimiter, matching OTP's TCP_PB_LINE.
    Some(buf.drain(..=pos).collect())
}

/// Try to split one complete frame out of `buf`, returning it and leaving the
/// remainder in place. `None` means the buffer does not yet hold a full frame
/// and more bytes must be read from the socket.
///
/// `delim` is the line-split byte used by `FrameMode::Line` (from
/// `SoftOpts::line_delimiter`). `FrameMode::Http` always uses `\n`: the
/// HTTP parser expects LF-terminated lines regardless of any `{line_delimiter,
/// C}` setopts.
/// Passive-recv fast path: if a complete frame is already buffered in
/// `recv_buf` from a prior read, extract and return its bytes synchronously,
/// with no socket read, no `NativeOutcome::Trap`, no tokio task spawn (the
/// per-op trap/scheduler round-trip). `None` means "trap as usual" (the buffer
/// has no complete frame yet, or the fast path must not run).
///
/// Fires only when BOTH guards hold:
/// - **Passive** (`active_budget == 0`): an active socket's reader task owns the
///   read half and `recv_buf` and delivers frames itself, so a synchronous
///   passive extract here would race it / double-deliver. Passive recv is the
///   only `recv_buf` user when the budget is 0.
/// - **`recv_buf.try_lock()` succeeds**: we run on the scheduler slot and must
///   never `.await`; `try_lock` is non-blocking. A held lock (a concurrent
///   framed recv, or an active reader mid-drain) falls back to the trap.
///
/// `Http` is excluded: its payload is a parsed `{http_request,...}` tuple built
/// on the trap's http path from a parsed line, not raw frame bytes. Raw
/// (`{packet, 0}`, `mode == None`) is not a caller here; it has no frame
/// boundary to pre-extract; the caller only consults this for a framed mode.
///
/// Because the caller builds the payload term from these bytes IN the BIF body
/// (on-slot, arena installed), the resulting cons cells (list mode) land in the
/// process young region and are GC-reclaimable, unlike the trap path, whose
/// off-slot build + `copy_into(off_heap)` leaks. So the fast path is also
/// leak-free for buffered frames.
pub(crate) fn try_buffered_frame(inner: &SocketInner, mode: &FrameMode) -> Option<Vec<u8>> {
    use std::sync::atomic::Ordering;
    if matches!(mode, FrameMode::Http { .. }) {
        return None;
    }
    if inner.active_budget.load(Ordering::SeqCst) != 0 {
        return None; // active socket: the reader delivers; do not race it.
    }
    let mut leftover = inner.recv_buf.try_lock().ok()?;
    let delim = inner.line_delimiter.load(Ordering::Relaxed);
    let packet_size = inner.packet_size.load(Ordering::Relaxed);
    let frame = try_extract_frame_limited(&mut leftover, mode, delim, packet_size)
        .ok()
        .flatten()?;
    record_passive_port_body(inner, frame.len());
    Some(frame)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameError {
    PacketTooLarge,
}

/// Extract one frame after applying OTP's `packet_size` rule.
///
/// The limit is checked from the framing header before the body is buffered.
/// That is both the inet-driver behavior and an important allocation bound:
/// a peer cannot make DREAM retain gigabytes merely by declaring a huge frame.
pub(crate) fn try_extract_frame_limited(
    buf: &mut Vec<u8>,
    mode: &FrameMode,
    delim: u8,
    packet_size: u32,
) -> Result<Option<Vec<u8>>, FrameError> {
    if !buf.is_empty() && matches!(mode, FrameMode::Invalid) {
        return Err(FrameError::PacketTooLarge);
    }
    if header_is_malformed(buf, mode) {
        return Err(FrameError::PacketTooLarge);
    }
    if packet_size != 0 && packet_size_exceeded(buf, mode, delim, packet_size as usize) {
        return Err(FrameError::PacketTooLarge);
    }
    Ok(try_extract_frame(buf, mode, delim))
}

/// A complete header that can never become valid. OTP's `packet_parser`
/// takes its `error` branch for these and `tcp_remain` fails the receive with
/// `emsgsize`; a truncated header is still "more".
pub(super) fn header_is_malformed(buf: &[u8], mode: &FrameMode) -> bool {
    match mode {
        FrameMode::Tpkt => {
            buf.len() >= 4
                && (buf[0] != 3 || {
                    let total = u32::from(u16::from_be_bytes([buf[2], buf[3]]));
                    length_wraps(4, total.wrapping_sub(4))
                })
        }
        FrameMode::Cdr => {
            buf.len() >= 12
                && (&buf[..4] != b"GIOP" || {
                    let bytes = [buf[8], buf[9], buf[10], buf[11]];
                    let plen = if buf[6] & 1 == 1 {
                        u32::from_le_bytes(bytes)
                    } else {
                        u32::from_be_bytes(bytes)
                    };
                    length_wraps(12, plen)
                })
        }
        FrameMode::Fcgi => buf.len() >= 8 && buf[0] != 1,
        FrameMode::LenPrefix(width) => declared_be_len(buf, *width as usize)
            .is_some_and(|plen| length_wraps(*width as usize, plen as u32)),
        FrameMode::Sunrm => buf.len() >= 4 && length_wraps(4, be32(buf, 0) & 0x7fff_ffff),
        FrameMode::Asn1 => asn1_length_index(buf).is_some_and(|idx| {
            buf.get(idx).is_some_and(|first| {
                let width = (first & 0x7f) as usize;
                if first & 0x80 == 0 {
                    return false;
                }
                if width > 4 {
                    return buf.len() > idx + width;
                }
                declared_be_len(&buf[idx + 1..], width)
                    .is_some_and(|plen| length_wraps(idx + 1 + width, plen as u32))
            })
        }),
        _ => false,
    }
}

/// OTP's wrap-around protection in `packet_parser`'s `remain`: the signed
/// `hlen + plen` total must not fall below the header length.
pub(super) fn length_wraps(header_len: usize, plen: u32) -> bool {
    ((header_len as u32).wrapping_add(plen) as i32) < header_len as i32
}

pub(super) fn packet_size_exceeded(buf: &[u8], mode: &FrameMode, delim: u8, max: usize) -> bool {
    match mode {
        FrameMode::Invalid => false,
        FrameMode::Line => line_size_exceeded(buf, delim, max, false),
        FrameMode::Http { .. } => line_size_exceeded(buf, b'\n', max, true),
        FrameMode::LenPrefix(width) => {
            declared_be_len(buf, *width as usize).is_some_and(|n| n > max)
        }
        FrameMode::Sunrm => (buf.len() >= 4)
            .then(|| (be32(buf, 0) & 0x7fff_ffff) as usize)
            .is_some_and(|n| n > max),
        FrameMode::Tpkt => {
            if buf.len() < 4 || buf[0] != 3 {
                false
            } else {
                let total = u16::from_be_bytes([buf[2], buf[3]]) as usize;
                total >= 4 && total - 4 > max
            }
        }
        FrameMode::Asn1 => asn1_body_len(buf).is_some_and(|n| n > max),
        FrameMode::Cdr => {
            if buf.len() < 12 || &buf[..4] != b"GIOP" {
                false
            } else {
                let bytes = [buf[8], buf[9], buf[10], buf[11]];
                let n = if buf[6] & 1 == 1 {
                    u32::from_le_bytes(bytes)
                } else {
                    u32::from_be_bytes(bytes)
                };
                n as usize > max
            }
        }
        FrameMode::Fcgi => {
            if buf.len() < 8 || buf[0] != 1 {
                false
            } else {
                let content = u16::from_be_bytes([buf[4], buf[5]]) as usize;
                content + buf[6] as usize > max
            }
        }
    }
}

pub(super) fn line_size_exceeded(buf: &[u8], delim: u8, max: usize, http: bool) -> bool {
    match buf.iter().position(|&b| b == delim) {
        Some(pos) => pos + 1 > max,
        // `packet_parser.c` uses `n > max_plen` for line mode, but `n >=
        // max_plen` for HTTP while it waits for a newline.
        None => {
            if http {
                buf.len() >= max
            } else {
                buf.len() > max
            }
        }
    }
}

pub(super) fn declared_be_len(buf: &[u8], width: usize) -> Option<usize> {
    if buf.len() < width {
        return None;
    }
    Some(
        buf[..width]
            .iter()
            .fold(0usize, |length, &byte| (length << 8) | byte as usize),
    )
}

/// Index of the ASN.1 length field once the whole tag has arrived.
pub(super) fn asn1_length_index(buf: &[u8]) -> Option<usize> {
    if buf.len() < 2 {
        return None;
    }
    let mut idx = 0;
    if buf[idx] & 0x1f == 0x1f {
        idx += 1;
        while idx < buf.len() && buf[idx] & 0x80 != 0 {
            idx += 1;
        }
        if idx + 1 >= buf.len() {
            return None;
        }
        idx += 1;
    } else {
        idx += 1;
    }
    Some(idx)
}

pub(super) fn asn1_body_len(buf: &[u8]) -> Option<usize> {
    let idx = asn1_length_index(buf)?;
    let first = *buf.get(idx)?;
    if first & 0x80 == 0 {
        return Some(first as usize);
    }
    let width = (first & 0x7f) as usize;
    if width > 4 || idx + 1 + width > buf.len() {
        return None;
    }
    declared_be_len(&buf[idx + 1..], width)
}

pub(super) fn try_extract_frame(buf: &mut Vec<u8>, mode: &FrameMode, delim: u8) -> Option<Vec<u8>> {
    match mode {
        FrameMode::Invalid => None,
        FrameMode::Line => try_extract_line(buf, delim),
        FrameMode::Http { .. } => try_extract_line(buf, b'\n'),
        FrameMode::LenPrefix(n) => {
            let n = *n as usize;
            if buf.len() < n {
                return None;
            }
            let mut len: usize = 0;
            for &b in &buf[..n] {
                len = (len << 8) | b as usize;
            }
            if buf.len() < n + len {
                return None;
            }
            // Return exactly `len` payload bytes, then remove the whole frame.
            let frame = buf[n..n + len].to_vec();
            buf.drain(..n + len);
            Some(frame)
        }
        FrameMode::Sunrm => try_extract_sunrm(buf),
        FrameMode::Tpkt => try_extract_tpkt(buf),
        FrameMode::Asn1 => try_extract_asn1(buf),
        FrameMode::Cdr => try_extract_cdr(buf),
        FrameMode::Fcgi => try_extract_fcgi(buf),
    }
}

/// Read a 4-byte big-endian integer from `buf[off..off+4]`.
pub(super) fn be32(buf: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// Split off a complete frame of `total` bytes from the front of `buf`, or
/// `None` if fewer than `total` bytes are buffered. The whole frame (header
/// included) is returned, matching OTP's `packet_get_body` "return as is"
/// default.
pub(super) fn take_total(buf: &mut Vec<u8>, total: usize) -> Option<Vec<u8>> {
    if buf.len() < total {
        return None;
    }
    Some(buf.drain(..total).collect())
}

/// `{packet, sunrm}` (`TCP_PB_RM`): 4-byte big-endian header, top bit a
/// last-fragment marker, low 31 bits the record length. Frame = 4-byte header +
/// `plen` payload bytes, returned whole.
pub(super) fn try_extract_sunrm(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    const HLEN: usize = 4;
    if buf.len() < HLEN {
        return None;
    }
    let plen = (be32(buf, 0) & 0x7fff_ffff) as usize;
    take_total(buf, HLEN + plen)
}

/// `{packet, tpkt}` (`TCP_PB_TPKT`): header `03 00 LenHi LenLo`; `Len` (bytes
/// 2..4, big-endian) is the total length *including* the 4-byte header. A
/// header whose version byte is not `3` never frames; `header_is_malformed`
/// turns it into `emsgsize` before this runs.
pub(super) fn try_extract_tpkt(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    const HLEN: usize = 4;
    if buf.len() < HLEN {
        return None;
    }
    if buf[0] != 3 {
        // Bad TPKT version: OTP errors. Refuse to frame (no progress).
        return None;
    }
    let total = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if total < HLEN {
        return None;
    }
    take_total(buf, total)
}

/// `{packet, asn1}` (`TCP_PB_ASN1`): BER/DER TLV. Decode the tag (short, or long
/// `0x1f` form with continuation bytes) and the definite-length encoding (short
/// form `0x00..0x7f`, or long form `0x8N` with N length bytes). Returns the
/// whole TLV (tag + length + content).
pub(super) fn try_extract_asn1(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    // Need at least a tag byte and a length byte.
    if buf.len() < 2 {
        return None;
    }
    let mut idx = 0usize; // cursor over the header (tag + length bytes)
    // Tag: long form if the low 5 bits are all set (0x1f).
    if buf[idx] & 0x1f == 0x1f {
        idx += 1;
        // Skip continuation bytes (high bit set).
        while idx < buf.len() && buf[idx] & 0x80 == 0x80 {
            idx += 1;
        }
        // One more tag byte (the final low-bit-clear octet) must be present,
        // plus a following length byte.
        if idx + 1 >= buf.len() {
            return None;
        }
        idx += 1; // consume the final tag octet
    } else {
        idx += 1; // single-byte tag
    }
    // `idx` now points at the length field; one length byte must be present.
    if idx >= buf.len() {
        return None;
    }
    let len_byte = buf[idx];
    let plen: usize;
    if len_byte & 0x80 == 0x80 {
        // Long length form: low 7 bits = number of subsequent length bytes.
        let num = (len_byte & 0x7f) as usize;
        idx += 1;
        if num > 4 {
            // OTP errors on >4 length bytes; refuse to frame.
            return None;
        }
        if idx + num > buf.len() {
            return None;
        }
        let mut v: usize = 0;
        for &b in &buf[idx..idx + num] {
            v = (v << 8) | b as usize;
        }
        plen = v;
        idx += num;
    } else {
        // Short length form: the byte IS the length.
        plen = len_byte as usize;
        idx += 1;
    }
    take_total(buf, idx + plen)
}

/// `{packet, cdr}` (`TCP_PB_CDR`): 12-byte GIOP header. `message_size` (bytes
/// 8..12) is read in big- or little-endian per flags bit 0 (byte 6). The whole
/// message (12-byte header + `message_size` body) is returned.
pub(super) fn try_extract_cdr(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    const HLEN: usize = 12;
    if buf.len() < HLEN {
        return None;
    }
    if &buf[0..4] != b"GIOP" {
        // Bad magic: OTP errors. Refuse to frame.
        return None;
    }
    let flags = buf[6];
    let size_bytes = [buf[8], buf[9], buf[10], buf[11]];
    let plen = if flags & 0x01 == 0x01 {
        u32::from_le_bytes(size_bytes)
    } else {
        u32::from_be_bytes(size_bytes)
    } as usize;
    take_total(buf, HLEN + plen)
}

/// `{packet, fcgi}` (`TCP_PB_FCGI`): 8-byte record header. The total record is
/// header + `contentLength` (bytes 4..6, big-endian) + `paddingLength` (byte 6),
/// but the delivered frame STRIPS the trailing padding (OTP's `packet_get_body`
/// subtracts `paddingLength`): the frame returned is the
/// 8-byte header + `contentLength` content bytes.
pub(super) fn try_extract_fcgi(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    const HLEN: usize = 8;
    if buf.len() < HLEN {
        return None;
    }
    if buf[0] != 1 {
        // Bad FastCGI version (must be FCGI_VERSION_1). OTP errors; refuse.
        return None;
    }
    let content_len = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let padding_len = buf[6] as usize;
    let total = HLEN + content_len + padding_len;
    if buf.len() < total {
        return None;
    }
    // Drain the whole record off the buffer (header + content + padding), but
    // return only header + content (padding stripped from the payload).
    let mut frame: Vec<u8> = buf.drain(..total).collect();
    frame.truncate(HLEN + content_len);
    Some(frame)
}
