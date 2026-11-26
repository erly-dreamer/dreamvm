//! EPMD response decoders.
//!
//! Each function takes a complete reply buffer (`&[u8]`) and returns a
//! typed value. Socket adapters read registration and kill replies to
//! their fixed widths. Lookup and listing replies end at EOF.

use crate::error::EpmdError;
use crate::types::{
    KillResponse, NamesEntry, NamesResponse, NodeRegistration, NodeType, PortResponse, Protocol,
    RegisterResponse,
};

// Expected tag bytes for each transaction type, shared via `crate::tags`.
use crate::tags::{
    ALIVE2_RESP as TAG_ALIVE2_RESP, ALIVE2_X_RESP as TAG_ALIVE2_X_RESP,
    PORT2_RESP as TAG_PORT2_RESP,
};

pub(crate) fn register_reply_len(tag: u8) -> Result<usize, EpmdError> {
    match tag {
        TAG_ALIVE2_X_RESP => Ok(6),
        TAG_ALIVE2_RESP => Ok(4),
        got => Err(EpmdError::BadResponseTag {
            expected: &[TAG_ALIVE2_X_RESP, TAG_ALIVE2_RESP],
            got,
        }),
    }
}

/// Decode an `ALIVE2_X_RESP` (tag 118, 32-bit creation) or legacy
/// `ALIVE2_RESP` (tag 121, 16-bit creation) reply into a
/// `RegisterResponse`.
///
/// The 16-bit creation in the legacy response is widened to `u32` so
/// callers do not branch on tag age.
///
/// Returns `Err(EpmdError::Truncated)` if the buffer is too short,
/// `Err(EpmdError::BadResponseTag)` if the leading tag is not 118 or
/// 121, and `Err(EpmdError::TrailingBytes)` if the buffer exceeds the
/// reply width for its tag.
///
/// Reference: `erts/epmd/src/epmd_srv.c:817-830` (daemon-side tag
/// selection) and `lib/kernel/src/erl_epmd.erl:489-510`
/// (client-side parser).
pub fn decode_register_response(bytes: &[u8]) -> Result<RegisterResponse, EpmdError> {
    // Need at least tag + result.
    if bytes.len() < 2 {
        return Err(EpmdError::Truncated {
            needed: 2,
            got: bytes.len(),
        });
    }

    let tag = bytes[0];
    let expected = register_reply_len(tag)?;
    if bytes.len() < expected {
        return Err(EpmdError::Truncated {
            needed: expected,
            got: bytes.len(),
        });
    }
    if bytes.len() > expected {
        return Err(EpmdError::TrailingBytes {
            decoder: if tag == TAG_ALIVE2_X_RESP {
                "ALIVE2_X_RESP"
            } else {
                "ALIVE2_RESP"
            },
            expected,
            actual: bytes.len(),
        });
    }
    let creation = if tag == TAG_ALIVE2_X_RESP {
        u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]])
    } else {
        u32::from(u16::from_be_bytes([bytes[2], bytes[3]]))
    };
    Ok(RegisterResponse {
        raw_result: bytes[1],
        creation,
    })
}

/// Decode a `PORT2_RESP` (tag 119) into a `PortResponse`.
///
/// Returns `PortResponse::Found(NodeRegistration)` when `Result == 0`
/// or `PortResponse::NotFound { result }` when `Result > 0`.
///
/// Returns `Err(EpmdError::Truncated)` if the buffer is too short,
/// `Err(EpmdError::BadResponseTag)` if the leading tag is not 119,
/// `Err(EpmdError::BadUtf8InResponse)` if the node name field is not
/// valid UTF-8, `Err(EpmdError::TrailingBytes)` if bytes follow the
/// reply, or `Err(EpmdError::UnknownNodeType)` /
/// `Err(EpmdError::UnknownProtocol)` for unsupported field values.
///
/// Reference: `erts/epmd/src/epmd_srv.c:875-907`.
pub fn decode_port_response(bytes: &[u8]) -> Result<PortResponse, EpmdError> {
    // Need at least tag + result.
    if bytes.len() < 2 {
        return Err(EpmdError::Truncated {
            needed: 2,
            got: bytes.len(),
        });
    }

    let tag = bytes[0];
    if tag != TAG_PORT2_RESP {
        return Err(EpmdError::BadResponseTag {
            expected: &[TAG_PORT2_RESP],
            got: tag,
        });
    }

    let result = bytes[1];
    if result != 0 {
        // Error path: daemon emits exactly 2 bytes [tag][result>0]
        // (epmd_srv.c:901-902).
        if bytes.len() > 2 {
            return Err(EpmdError::TrailingBytes {
                decoder: "PORT2_RESP",
                expected: 2,
                actual: bytes.len(),
            });
        }
        return Ok(PortResponse::NotFound { result });
    }

    // Success path: [tag][result=0][port:u16][nodetype:u8][protocol:u8]
    //               [highvsn:u16][lowvsn:u16][nlen:u16][name:nlen bytes]
    //               [elen:u16][extra:elen bytes]
    // Minimum for the fixed-width header portion (before variable-length fields):
    // 2 (tag+result) + 2 (port) + 1 (nodetype) + 1 (protocol)
    // + 2 (highvsn) + 2 (lowvsn) + 2 (nlen) = 12 bytes.
    if bytes.len() < 12 {
        return Err(EpmdError::Truncated {
            needed: 12,
            got: bytes.len(),
        });
    }

    let port = u16::from_be_bytes([bytes[2], bytes[3]]);
    let nodetype_byte = bytes[4];
    let protocol_byte = bytes[5];
    let highest_version = u16::from_be_bytes([bytes[6], bytes[7]]);
    let lowest_version = u16::from_be_bytes([bytes[8], bytes[9]]);
    let nlen = u16::from_be_bytes([bytes[10], bytes[11]]) as usize;

    let name_start = 12;
    let name_end = name_start + nlen;

    if bytes.len() < name_end + 2 {
        return Err(EpmdError::Truncated {
            needed: name_end + 2,
            got: bytes.len(),
        });
    }

    let name = std::str::from_utf8(&bytes[name_start..name_end])
        .map_err(|source| EpmdError::BadUtf8InResponse { source })?;

    let elen = u16::from_be_bytes([bytes[name_end], bytes[name_end + 1]]) as usize;
    let extra_start = name_end + 2;
    let extra_end = extra_start + elen;

    if bytes.len() < extra_end {
        return Err(EpmdError::Truncated {
            needed: extra_end,
            got: bytes.len(),
        });
    }
    if bytes.len() > extra_end {
        return Err(EpmdError::TrailingBytes {
            decoder: "PORT2_RESP",
            expected: extra_end,
            actual: bytes.len(),
        });
    }

    // Decode NodeType and Protocol via TryFrom<u8>.
    let node_type = NodeType::try_from(nodetype_byte)?;
    let protocol = Protocol::try_from(protocol_byte)?;

    Ok(PortResponse::Found(NodeRegistration {
        port,
        node_type,
        protocol,
        highest_version,
        lowest_version,
        name: name.to_owned(),
        extra: bytes[extra_start..extra_end].to_vec(),
    }))
}

/// Decode a `NAMES_RESP` reply into a `NamesResponse`.
///
/// The reply starts with a 4-byte big-endian EPMD port number followed
/// by zero or more `name <Name> at port <Port>\n` lines. An
/// unterminated final fragment is discarded, as in OTP's `scan_line`.
///
/// Returns `Err(EpmdError::Truncated)` if the buffer is shorter than
/// 4 bytes, `Err(EpmdError::BadUtf8InResponse)` for invalid UTF-8 in
/// a complete line, or `Err(EpmdError::MalformedNamesLine)` for a
/// nonempty complete line that does not match the expected format.
///
/// Reference: the `parse_line` / `parse_name` loop at
/// `lib/kernel/src/erl_epmd.erl:691-721`.
pub fn decode_names_response(bytes: &[u8]) -> Result<NamesResponse, EpmdError> {
    if bytes.len() < 4 {
        return Err(EpmdError::Truncated {
            needed: 4,
            got: bytes.len(),
        });
    }

    let epmd_port = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    decode_names_body(epmd_port, &bytes[4..])
}

pub(crate) fn decode_names_body(epmd_port: u32, body: &[u8]) -> Result<NamesResponse, EpmdError> {
    let complete_len = body
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |i| i + 1);
    let rest = std::str::from_utf8(&body[..complete_len])
        .map_err(|source| EpmdError::BadUtf8InResponse { source })?;

    let mut entries = Vec::new();
    for line in rest.split_terminator('\n') {
        if line.is_empty() {
            continue;
        }
        let entry = parse_names_line(line).ok_or_else(|| {
            const PREVIEW_BYTES: usize = 128;
            let line = if line.len() <= PREVIEW_BYTES {
                line.to_owned()
            } else {
                let end = line.floor_char_boundary(PREVIEW_BYTES - 3);
                format!("{}...", &line[..end])
            };
            EpmdError::MalformedNamesLine { line }
        })?;
        entries.push(entry);
    }

    Ok(NamesResponse { epmd_port, entries })
}

/// Parse a single line from a `NAMES_RESP` body.
///
/// Expected format: `name <Name> at port <Port>` (no trailing newline;
/// the caller strips the delimiter). Returns `None` for any deviation.
///
/// Reference: `erl_epmd.erl:708-726` (`parse_line` / `parse_name`).
fn parse_names_line(line: &str) -> Option<NamesEntry> {
    let (name, port) = line.strip_prefix("name ")?.split_once(' ')?;
    let port = port.strip_prefix("at port ")?.parse().ok()?;
    Some(NamesEntry {
        name: name.to_owned(),
        port,
    })
}

/// Decode a KILL reply into a `KillResponse`.
///
/// Expects exactly 2 bytes: `b"OK"` maps to `KillResponse::Ok`,
/// `b"NO"` maps to `KillResponse::Refused`.
///
/// Returns `Err(EpmdError::Truncated)` if the buffer is shorter than 2
/// bytes, `Err(EpmdError::TrailingBytes)` if it is longer, or
/// `Err(EpmdError::KillResponseUnknown)` for an unrecognized 2-byte reply.
///
/// Reference: `erts/epmd/src/epmd_srv.c:1018-1037`.
pub fn decode_kill_response(bytes: &[u8]) -> Result<KillResponse, EpmdError> {
    if bytes.len() < 2 {
        return Err(EpmdError::Truncated {
            needed: 2,
            got: bytes.len(),
        });
    }

    if bytes.len() > 2 {
        return Err(EpmdError::TrailingBytes {
            decoder: "KILL_RESP",
            expected: 2,
            actual: bytes.len(),
        });
    }

    match &bytes[..2] {
        b"OK" => Ok(KillResponse::Ok),
        b"NO" => Ok(KillResponse::Refused),
        other => Err(EpmdError::KillResponseUnknown {
            // Safety: we just sliced exactly 2 bytes from `bytes`.
            bytes: [other[0], other[1]],
        }),
    }
}
