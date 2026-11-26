//! Encoders for the EPMD responses a daemon sends.
//!
//! These produce the wire responses read by the client decoders.
//!
//! Unlike requests, EPMD responses carry **no** 2-byte length prefix:
//! the daemon writes the reply bytes directly and (for one-shot
//! transactions) closes the socket. Reference: `epmd_srv.c::reply`
//! writes exactly `len` bytes with no framing.

use std::io::Write as _;

use crate::{EpmdError, NameLimitKind, tags};

use crate::host::registry::NodeRecord;

/// Encode an `ALIVE2_*_RESP` registration reply.
///
/// Selects the response shape from the node's highest advertised version,
/// exactly as `epmd_srv.c:821-830`: version 6+ yields `ALIVE2_X_RESP`
/// (tag 118, 32-bit creation, 6 bytes); older yields `ALIVE2_RESP`
/// (tag 121, 16-bit creation, 4 bytes). `result` is 0 for accepted, 1 for
/// refused; on refusal OTP sends `creation = 99` (`:819`).
///
/// Returns a conversion error if a legacy reply's creation exceeds 16 bits.
///
/// Reference: `epmd_srv.c:817-832`.
pub fn encode_alive2_resp(
    result: u8,
    creation: u32,
    highest_version: u16,
) -> Result<Vec<u8>, std::num::TryFromIntError> {
    if highest_version >= 6 {
        let mut buf = Vec::with_capacity(6);
        buf.push(tags::ALIVE2_X_RESP);
        buf.push(result);
        buf.extend_from_slice(&creation.to_be_bytes());
        Ok(buf)
    } else {
        let creation = u16::try_from(creation)?;
        let mut buf = Vec::with_capacity(4);
        buf.push(tags::ALIVE2_RESP);
        buf.push(result);
        buf.extend_from_slice(&creation.to_be_bytes());
        Ok(buf)
    }
}

/// Encode a successful `PORT2_RESP` echoing a node's full registration.
///
/// Layout (after tag + result=0): port(2) nodetype(1) protocol(1)
/// highvsn(2) lowvsn(2) nlen(2) name(nlen) elen(2) extra(elen).
///
/// Returns `EpmdError::NameLengthExceeded` or
/// `EpmdError::ExtraLengthExceeded` if a byte length exceeds 16 bits.
///
/// Reference: `epmd_srv.c:875-891`.
pub fn encode_port2_resp_found(rec: &NodeRecord, name: &str) -> Result<Vec<u8>, EpmdError> {
    let name_bytes = name.as_bytes();
    let name_len = u16::try_from(name_bytes.len()).map_err(|_| EpmdError::NameLengthExceeded {
        kind: NameLimitKind::Bytes,
        len: name_bytes.len(),
        max: usize::from(u16::MAX),
    })?;
    let extra_len = u16::try_from(rec.extra.len()).map_err(|_| EpmdError::ExtraLengthExceeded {
        len: rec.extra.len(),
        max: usize::from(u16::MAX),
    })?;
    let mut buf = Vec::with_capacity(12 + name_bytes.len() + 2 + rec.extra.len());
    buf.push(tags::PORT2_RESP);
    buf.push(0); // result: ok
    buf.extend_from_slice(&rec.port.to_be_bytes());
    buf.push(rec.node_type as u8);
    buf.push(rec.protocol as u8);
    buf.extend_from_slice(&rec.highest_version.to_be_bytes());
    buf.extend_from_slice(&rec.lowest_version.to_be_bytes());
    buf.extend_from_slice(&name_len.to_be_bytes());
    buf.extend_from_slice(name_bytes);
    buf.extend_from_slice(&extra_len.to_be_bytes());
    buf.extend_from_slice(&rec.extra);
    Ok(buf)
}

/// Encode a `PORT2_RESP` for a node that is not registered: tag + a
/// non-zero result byte. OTP emits exactly 2 bytes with `result = 1`
/// (`epmd_srv.c:901-902`).
pub fn encode_port2_resp_not_found() -> Vec<u8> {
    vec![tags::PORT2_RESP, 1]
}

/// Encode a `NAMES_RESP` reply.
///
/// Layout: a 4-byte big-endian EPMD port, then one
/// `name <Name> at port <Port>\n` line per registered node.
///
/// Reference: `epmd_srv.c:912-950`. The line syntax must match exactly:
/// `erl_epmd.erl` parses it, and `epmd_srv.c:931-937` carries the
/// matching "CAREFUL!!!" warning.
pub fn encode_names_resp<'a, I>(epmd_port: u16, entries: I) -> Vec<u8>
where
    I: IntoIterator<Item = (&'a str, u16)>,
{
    let mut buf = Vec::new();
    buf.extend_from_slice(&u32::from(epmd_port).to_be_bytes());
    for (name, port) in entries {
        // Format straight into the reply buffer instead of allocating a
        // temporary String per registered node. `writeln!` into a Vec<u8>
        // dispatches to `std::io::Write::write_fmt`, which is infallible
        // for Vec (it cannot fail short of a capacity-overflow OOM).
        writeln!(&mut buf, "name {name} at port {port}").expect("write to Vec is infallible");
    }
    buf
}

/// The `STOP_REQ` reply when the named node existed and was stopped:
/// `b"STOPPED"` (`epmd_srv.c:1075`).
pub fn encode_stop_resp_stopped() -> Vec<u8> {
    b"STOPPED".to_vec()
}

/// The `STOP_REQ` reply when the named node did not exist:
/// `b"NOEXIST"` (`epmd_srv.c:1062`).
pub fn encode_stop_resp_noexist() -> Vec<u8> {
    b"NOEXIST".to_vec()
}
