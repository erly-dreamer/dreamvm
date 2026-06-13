//! EPMD request encoders.
//!
//! Each function constructs a complete EPMD request frame (2-byte
//! big-endian length prefix + tag + body) ready to write to the wire.
//! Inputs are validated before any bytes are produced; a malformed
//! request never reaches the wire.

use crate::error::{EpmdError, NameLimitKind};
use crate::types::RegisterRequest;

// Tag constants from `erts/epmd/src/epmd.h`, shared via `crate::tags`.
use crate::tags::{ALIVE2_REQ as TAG_ALIVE2_REQ, KILL_REQ as TAG_KILL_REQ};
use crate::tags::{NAMES_REQ as TAG_NAMES_REQ, PORT2_REQ as TAG_PORT2_REQ};

/// Validate a node name for `ALIVE2_REQ` (register): reject empty names,
/// names exceeding the daemon's two-tier length cap, and names containing
/// NUL bytes.
///
/// OTP's daemon applies a two-tier check:
/// (1) byte length <= 1020 (MAXSYMLEN = 255 * 4; 4-byte UTF-8 max for 255
///     Unicode code points) -- `epmd_srv.c:1378-1380`.
/// (2) character (code-point) count <= 255 -- `verify_utf8` called with the
///     exact `namelen` (no tag byte), so the effective cap is 255.
/// Empty names are rejected (`epmd_srv.c:771-775`; `bsize <= 13` path).
fn validate_name_register(name: &str) -> Result<(), EpmdError> {
    if name.is_empty() {
        return Err(EpmdError::EmptyNodeName);
    }
    let bytes = name.as_bytes();
    let byte_len = bytes.len();
    // Byte cap: 255 code points * 4 bytes each = 1020.
    const MAX_BYTES: usize = 1020;
    if byte_len > MAX_BYTES {
        return Err(EpmdError::NameLengthExceeded {
            kind: NameLimitKind::Bytes,
            len: byte_len,
            max: MAX_BYTES,
        });
    }
    // Character cap: 255 Unicode code points (ALIVE2_REQ passes exact namelen
    // to verify_utf8; no off-by-one).
    const MAX_CHARS: usize = 255;
    let char_count = name.chars().count();
    if char_count > MAX_CHARS {
        return Err(EpmdError::NameLengthExceeded {
            kind: NameLimitKind::Chars,
            len: char_count,
            max: MAX_CHARS,
        });
    }
    if let Some(position) = bytes.iter().position(|&b| b == 0) {
        return Err(EpmdError::NameContainsNul { position });
    }
    Ok(())
}

/// Validate a node name for `PORT_PLEASE2_REQ`: same as `validate_name_register`
/// except the character cap is 254, not 255.
///
/// The PORT2_REQ handler in `epmd_srv.c` does `name = &buf[1]` (skips the tag
/// byte) but then calls `verify_utf8(name, bsize, 0)` passing `bsize` which
/// still counts the tag byte.  `verify_utf8` returns `nsz = namelen + 1`
/// because of the extra byte, and the guard `255 < nsz` rejects at 255 chars
/// -- making the effective cap 254.  ALIVE2_REQ (epmd_srv.c:1378) passes the
/// exact `namelen`, so its cap is correctly 255.
fn validate_name_port_please(name: &str) -> Result<(), EpmdError> {
    if name.is_empty() {
        return Err(EpmdError::EmptyNodeName);
    }
    let bytes = name.as_bytes();
    let byte_len = bytes.len();
    const MAX_BYTES: usize = 1020;
    if byte_len > MAX_BYTES {
        return Err(EpmdError::NameLengthExceeded {
            kind: NameLimitKind::Bytes,
            len: byte_len,
            max: MAX_BYTES,
        });
    }
    // Character cap: 254 (effective cap for PORT_PLEASE2_REQ due to the
    // tag-byte off-by-one in epmd_srv.c's verify_utf8 call).
    const MAX_CHARS: usize = 254;
    let char_count = name.chars().count();
    if char_count > MAX_CHARS {
        return Err(EpmdError::NameLengthExceeded {
            kind: NameLimitKind::Chars,
            len: char_count,
            max: MAX_CHARS,
        });
    }
    if let Some(position) = bytes.iter().position(|&b| b == 0) {
        return Err(EpmdError::NameContainsNul { position });
    }
    Ok(())
}

/// Encode a `RegisterRequest` into an `ALIVE2_REQ` frame.
///
/// Frame layout: 2-byte big-endian length prefix (covering tag and body),
/// tag byte 120, then body fields in the order specified by
/// `erl_dist_protocol.md`.
///
/// Returns `Err(EpmdError::EmptyNodeName)` for an empty name,
/// `Err(EpmdError::NameLengthExceeded)` for names exceeding the byte or
/// character cap, `Err(EpmdError::NameContainsNul)` for names containing
/// NUL bytes, `Err(EpmdError::ExtraLengthExceeded)` for an `extra` field
/// exceeding MAXSYMLEN (1020 bytes), and `Err(EpmdError::RequestTooLong)`
/// if the total body length would overflow the 2-byte length prefix.
///
/// Reference: `lib/kernel/src/erl_epmd.erl:438-447`.
pub fn encode_register(req: &RegisterRequest) -> Result<Vec<u8>, EpmdError> {
    validate_name_register(&req.name)?;

    // Validate extra against MAXSYMLEN (epmd_int.h:262). The daemon's
    // node_reg2 rejects extralen > MAXSYMLEN with a generic result=1 /
    // creation=99 response that is indistinguishable from a duplicate-name
    // error; reject here so the caller sees a typed error instead.
    const MAX_EXTRA: usize = 1020;
    let elen_usize = req.extra.len();
    if elen_usize > MAX_EXTRA {
        return Err(EpmdError::ExtraLengthExceeded {
            len: elen_usize,
            max: MAX_EXTRA,
        });
    }

    let name_bytes = req.name.as_bytes();
    let nlen_usize = name_bytes.len();
    // elen_usize already bound above for the MAX_EXTRA check.

    // Body length: tag(1) + port(2) + nodetype(1) + protocol(1)
    //              + highvsn(2) + lowvsn(2) + nlen(2) + name + elen(2) + extra
    // Reference: erl_epmd.erl:437 Len = 1+2+1+1+2+2+2+length(Name)+2+Elen
    // The fixed 13-byte overhead plus the two variable-length fields.
    // Use checked arithmetic to avoid wrapping before the u16 cast.
    let body_len_usize: usize = 13usize
        .checked_add(nlen_usize)
        .and_then(|n| n.checked_add(elen_usize))
        .ok_or(EpmdError::RequestTooLong {
            body_len: usize::MAX,
            max: u16::MAX as usize,
        })?;
    let body_len: u16 = body_len_usize
        .try_into()
        .map_err(|_| EpmdError::RequestTooLong {
            body_len: body_len_usize,
            max: u16::MAX as usize,
        })?;

    // After the body_len narrowing succeeds, both nlen and elen also fit
    // in u16: nlen <= 1020 (validated by validate_name_register) and
    // elen <= 1020 (validated by the MAX_EXTRA check above).
    let nlen = nlen_usize as u16;
    let elen = elen_usize as u16;

    let mut buf = Vec::with_capacity(2 + body_len as usize);

    // 2-byte big-endian length prefix covering everything from the tag byte on.
    buf.extend_from_slice(&body_len.to_be_bytes());
    buf.push(TAG_ALIVE2_REQ);
    buf.extend_from_slice(&req.port.to_be_bytes());
    buf.push(req.node_type as u8);
    buf.push(req.protocol as u8);
    buf.extend_from_slice(&req.highest_version.to_be_bytes());
    buf.extend_from_slice(&req.lowest_version.to_be_bytes());
    buf.extend_from_slice(&nlen.to_be_bytes());
    buf.extend_from_slice(name_bytes);
    buf.extend_from_slice(&elen.to_be_bytes());
    buf.extend_from_slice(&req.extra);

    Ok(buf)
}

/// Encode a `PORT_PLEASE2_REQ` frame for the given node name.
///
/// Frame layout: 2-byte big-endian length prefix, tag byte 122, then
/// the name as raw UTF-8 bytes (no NUL terminator on the wire).
///
/// Returns `Err(EpmdError::NameLengthExceeded)` for names longer than
/// 1020 bytes (MAXSYMLEN) or 254 characters (effective daemon cap for
/// `PORT_PLEASE2_REQ`; see `validate_name_port_please` for the off-by-one
/// reason), and `Err(EpmdError::NameContainsNul)` for names containing
/// NUL bytes.
///
/// Reference: `erts/epmd/src/epmd_srv.c:845-872`.
pub fn encode_port_please(name: &str) -> Result<Vec<u8>, EpmdError> {
    validate_name_port_please(name)?;

    let name_bytes = name.as_bytes();
    // Body length: tag(1) + name bytes.
    let body_len = (1 + name_bytes.len()) as u16;

    let mut buf = Vec::with_capacity(2 + body_len as usize);
    buf.extend_from_slice(&body_len.to_be_bytes());
    buf.push(TAG_PORT2_REQ);
    buf.extend_from_slice(name_bytes);

    Ok(buf)
}

/// Encode a `NAMES_REQ` frame.
///
/// Frame layout: 2-byte big-endian length prefix + single tag byte 110.
///
/// Reference: `lib/kernel/src/erl_epmd.erl:660-661`.
pub fn encode_names() -> Vec<u8> {
    vec![0x00, 0x01, TAG_NAMES_REQ]
}

/// Encode a `KILL_REQ` frame.
///
/// Frame layout: 2-byte big-endian length prefix + single tag byte 107.
///
/// Reference: `erts/epmd/src/epmd.h:37`.
pub fn encode_kill() -> Vec<u8> {
    vec![0x00, 0x01, TAG_KILL_REQ]
}
