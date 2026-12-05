//! Decoders for the EPMD requests a daemon receives.
//!
//! Each function takes a request *body* (the bytes after the 2-byte
//! big-endian length prefix; the I/O driver does length framing) and
//! returns a typed request. These are the server-side mirror of this
//! crate's client encoders: `decode_alive2_req` parses what
//! `erly_epmd::encode_register` produced, and so on.
//!
//! Field offsets and validation mirror `epmd_srv.c::do_request`.

use crate::tags;
use crate::{NameLimitKind, NodeType, Protocol};

use crate::host::error::RequestError;

const MAXSYMLEN: usize = 1020;
const ALIVE2_MAX_CHARS: usize = 255;
const PORT2_MAX_CHARS: usize = 254;

/// A decoded EPMD request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// `ALIVE2_REQ`: register a node. Reference: `epmd_srv.c:760-843`.
    Alive2(Alive2Req),
    /// `PORT_PLEASE2_REQ`: look up a node by name. Reference:
    /// `epmd_srv.c:845-910`.
    PortPlease2 {
        /// The node name to look up.
        name: String,
    },
    /// `NAMES_REQ`: dump every registered name. Reference:
    /// `epmd_srv.c:912-950`.
    Names,
    /// `KILL_REQ`: ask the daemon to terminate. Reference:
    /// `epmd_srv.c:1017-1037`.
    Kill,
    /// `STOP_REQ`: force-unregister a node by name. Reference:
    /// `epmd_srv.c:1039-1082`.
    Stop {
        /// The node name to force-unregister.
        name: String,
    },
}

/// A decoded `ALIVE2_REQ` registration payload.
///
/// Mirrors `erly_epmd::RegisterRequest`; kept distinct so the daemon's
/// validated, server-side view is its own type (the client type carries
/// encode-time concerns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alive2Req {
    /// Short node name.
    pub name: String,
    /// Distribution-protocol listen port.
    pub port: u16,
    /// Node type.
    pub node_type: NodeType,
    /// Distribution protocol.
    pub protocol: Protocol,
    /// Highest distribution protocol version supported.
    pub highest_version: u16,
    /// Lowest distribution protocol version supported.
    pub lowest_version: u16,
    /// Free-form extra bytes.
    pub extra: Vec<u8>,
}

/// Largest request-frame body the daemon accepts, in bytes.
///
/// OTP's epmd reads every request into one fixed buffer of `INBUF_SIZE`
/// (`3 * MAXSYMLEN`, where `MAXSYMLEN` is `255 * 4`; `epmd_int.h:262,275`).
/// When the two-byte length prefix declares a frame that does not fit, it
/// logs "invalid packet size" and closes the connection without reading the
/// body (`epmd_srv.c:673-682`: `want = get_int16(buf) + 2`, rejected when
/// `want < 3 || want >= INBUF_SIZE`). `want` counts the length prefix
/// itself, so the largest body OTP will read is `INBUF_SIZE - 3`.
///
/// Drivers apply this *before* allocating a body buffer (the tokio
/// driver's `read_frame` gates the declared length against this cap): the
/// 16-bit prefix otherwise lets any client that can open a TCP connection
/// make the driver allocate 64 KiB per frame, twenty times what OTP would
/// ever read. The decoder itself applies no frame-size cap; it sees only
/// the body the driver hands it after that gate.
pub const MAX_REQUEST_BODY: usize = 3 * (255 * 4) - 3;

/// Decode one request body (tag byte + payload) into a [`Request`].
///
/// The 2-byte length prefix has already been consumed by the driver;
/// `body` starts at the tag byte. Returns a [`RequestError`] for an empty
/// frame, an unknown tag, a frame shorter than the tag's fixed header, or
/// an internal length field that overruns the frame: the conditions on
/// which OTP's `do_request` abandons the request.
pub fn decode_request(body: &[u8]) -> Result<Request, RequestError> {
    let &tag = body.first().ok_or(RequestError::Empty)?;
    match tag {
        tags::ALIVE2_REQ => decode_alive2_req(body).map(Request::Alive2),
        tags::PORT2_REQ => decode_port_please2_req(body).map(|name| Request::PortPlease2 { name }),
        tags::NAMES_REQ => Ok(Request::Names),
        tags::KILL_REQ => Ok(Request::Kill),
        tags::STOP_REQ => decode_stop_req(body).map(|name| Request::Stop { name }),
        tag => Err(RequestError::UnknownTag { tag }),
    }
}

/// Decode an `ALIVE2_REQ` body.
///
/// Layout (after the tag): port(2) nodetype(1) protocol(1) highvsn(2)
/// lowvsn(2) nlen(2) name(nlen) elen(2) extra(elen).
///
/// Reference: `epmd_srv.c:771-816`. The `bsize <= 13` guard (`:771`)
/// requires at least one name character; the `namelen + 13 > bsize`
/// (`:796`) and `extralen + namelen + 13 > bsize` (`:802`) guards reject
/// overrunning length fields.
fn decode_alive2_req(body: &[u8]) -> Result<Alive2Req, RequestError> {
    // OTP's bsize counts the tag byte; `bsize <= 13` means a body shorter
    // than 14 (tag + 11-byte fixed header + >=1 name byte + 2-byte elen).
    // Fixed header through nlen is tag(1)+port(2)+nt(1)+proto(1)
    // +hv(2)+lv(2)+nlen(2) = 11 bytes.
    if body.len() <= 13 {
        return Err(RequestError::Truncated {
            tag: tags::ALIVE2_REQ,
            needed: 14,
            got: body.len(),
        });
    }

    let port = u16::from_be_bytes([body[1], body[2]]);
    let nodetype_byte = body[3];
    let protocol_byte = body[4];
    let highest_version = u16::from_be_bytes([body[5], body[6]]);
    let lowest_version = u16::from_be_bytes([body[7], body[8]]);
    let namelen = u16::from_be_bytes([body[9], body[10]]) as usize;

    // `namelen + 13 > bsize` in OTP terms (bsize = body.len() including tag).
    let name_start = 11;
    let name_end = name_start + namelen;
    if name_end + 2 > body.len() {
        return Err(RequestError::FieldOverrun { field: "name" });
    }

    let name_bytes = &body[name_start..name_end];
    if name_bytes.len() > MAXSYMLEN {
        return Err(RequestError::NameLengthExceeded {
            kind: NameLimitKind::Bytes,
            len: name_bytes.len(),
            max: MAXSYMLEN,
        });
    }
    if let Some(position) = name_bytes.iter().position(|&b| b == 0) {
        return Err(RequestError::NameContainsNul { position });
    }
    // Validate the borrowed name fully before allocating the accepted
    // representation; a rejected frame never allocates the name.
    let name_str = std::str::from_utf8(name_bytes).map_err(|_| RequestError::BadUtf8InName)?;
    let char_count = name_str.chars().count();
    if char_count > ALIVE2_MAX_CHARS {
        return Err(RequestError::NameLengthExceeded {
            kind: NameLimitKind::Chars,
            len: char_count,
            max: ALIVE2_MAX_CHARS,
        });
    }

    let elen = u16::from_be_bytes([body[name_end], body[name_end + 1]]) as usize;
    let extra_start = name_end + 2;
    let extra_end = extra_start + elen;
    if extra_end > body.len() {
        return Err(RequestError::FieldOverrun { field: "extra" });
    }
    if elen > MAXSYMLEN {
        return Err(RequestError::ExtraLengthExceeded {
            len: elen,
            max: MAXSYMLEN,
        });
    }
    let extra = body[extra_start..extra_end].to_vec();

    let node_type =
        NodeType::try_from(nodetype_byte).map_err(|_| RequestError::UnknownNodeType {
            value: nodetype_byte,
        })?;
    let protocol =
        Protocol::try_from(protocol_byte).map_err(|_| RequestError::UnknownProtocol {
            value: protocol_byte,
        })?;

    Ok(Alive2Req {
        name: name_str.to_owned(),
        port,
        node_type,
        protocol,
        highest_version,
        lowest_version,
        extra,
    })
}

/// Decode a `PORT_PLEASE2_REQ` body: tag + name (raw UTF-8, no length
/// prefix, possibly NUL-terminated on the wire).
///
/// Reference: `epmd_srv.c:845-873`. OTP strips a trailing NUL
/// (`:848-849`), requires `bsize > 1` (`:851`), rejects embedded NUL
/// (`:857-862`), and runs `verify_utf8` (`:869`).
fn decode_port_please2_req(body: &[u8]) -> Result<String, RequestError> {
    let mut name_bytes = &body[1..];
    // Strip a single trailing NUL (OTP's `buf[bsize-1] == '\000'` skip).
    if name_bytes.last() == Some(&0) {
        name_bytes = &name_bytes[..name_bytes.len() - 1];
    }
    if name_bytes.is_empty() {
        // A frame of only the tag (or tag + trailing NUL, which OTP strips
        // before its `bsize > 1` guard, `epmd_srv.c:877-884`) normalizes to
        // an empty name. `got` reports the normalized extent (tag + name
        // bytes), so the diagnostic reads as a short frame rather than
        // "needed 2, got 2".
        return Err(RequestError::Truncated {
            tag: tags::PORT2_REQ,
            needed: 2,
            got: name_bytes.len() + 1,
        });
    }
    if let Some(position) = name_bytes.iter().position(|&b| b == 0) {
        return Err(RequestError::NameContainsNul { position });
    }
    // Validate the borrowed name before allocating the accepted
    // representation; a rejected frame never allocates the name.
    let name_str = std::str::from_utf8(name_bytes).map_err(|_| RequestError::BadUtf8InName)?;
    let char_count = name_str.chars().count();
    if char_count > PORT2_MAX_CHARS {
        return Err(RequestError::NameLengthExceeded {
            kind: NameLimitKind::Chars,
            len: char_count,
            max: PORT2_MAX_CHARS,
        });
    }
    Ok(name_str.to_owned())
}

/// Decode a `STOP_REQ` body: tag + name.
///
/// Reference: `epmd_srv.c:1050-1057`. Requires `bsize > 1` (`:1050`); the
/// name is NUL-terminated for `strcmp` in `node_unreg`.
fn decode_stop_req(body: &[u8]) -> Result<String, RequestError> {
    let mut name_bytes = &body[1..];
    if let Some(position) = name_bytes.iter().position(|&b| b == 0) {
        name_bytes = &name_bytes[..position];
    }
    if name_bytes.is_empty() {
        // A bare tag, or a NUL at the first name byte, normalizes to an
        // empty name; `got` reports the normalized extent (tag + name
        // bytes) for the same reason as `decode_port_please2_req`.
        return Err(RequestError::Truncated {
            tag: tags::STOP_REQ,
            needed: 2,
            got: name_bytes.len() + 1,
        });
    }
    let name = std::str::from_utf8(name_bytes)
        .map_err(|_| RequestError::BadUtf8InName)?
        .to_owned();
    Ok(name)
}
