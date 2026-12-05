//! Sans-io codec for the Erlang Port Mapper Daemon (EPMD) protocol.
//!
//! Encode the four EPMD request frames into byte buffers and decode
//! EPMD replies into typed values. The codec owns no sockets, no
//! timers, no runtime; your code does the I/O and feeds bytes in.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_epmd::{RegisterRequest, encode_register, decode_register_response};
//!
//! // Register this node with the local EPMD.
//! let req = RegisterRequest::new("mynode", 12345);
//! let bytes = encode_register(&req).unwrap();
//!
//! // Write `bytes` to your TCP connection to EPMD, read the reply
//! // buffer, then decode it:
//! //
//! //   let resp = decode_register_response(&reply).unwrap();
//! //   if resp.accepted() {
//! //       println!("creation: {}", resp.creation);
//! //   }
//! //
//! // Keep that registration socket open: the daemon unregisters the
//! // node as soon as it closes. The `blocking` and `tokio` adapters
//! // hold this lease for you behind their registration handles.
//! ```
//!
//! ## Background
//!
//! EPMD is the Erlang Port Mapper Daemon, a small name service that
//! every Erlang node registers with on startup. A node sends
//! `ALIVE2_REQ` to publish its name and distribution port; peers look
//! it up with `PORT_PLEASE2_REQ` to discover where to open the
//! distribution connection. `NAMES_REQ` lists every node registered
//! on the host; `KILL_REQ` asks the daemon to terminate (it refuses
//! when any nodes are still registered).
//!
//! **Sans-io** means the codec does not own a socket or a runtime.
//! You call an encoder to produce bytes, write them yourself, read
//! the reply, then call the matching decoder. The benefit is runtime
//! neutrality: the same codec works under blocking I/O, tokio, or any
//! custom transport.
//!
//! If you do not need direct protocol control, enable the `blocking`
//! (`erly_epmd::blocking`) or `tokio` (`erly_epmd::tokio`) feature, which own the socket
//! and drive the codec for you.
//!
//! ## Main entry points
//!
//! - [`encode_register`] / [`decode_register_response`] - register a
//!   node with EPMD (`ALIVE2_REQ` against `ALIVE2_X_RESP` or the
//!   legacy `ALIVE2_RESP`).
//! - [`encode_port_please`] / [`decode_port_response`] - look up a
//!   node by name (`PORT_PLEASE2_REQ` against `PORT2_RESP`).
//! - [`encode_names`] / [`decode_names_response`] - list every
//!   registered node on the host (`NAMES_REQ`).
//! - [`encode_kill`] / [`decode_kill_response`] - ask the daemon to
//!   terminate (`KILL_REQ`).
//! - [`RegisterRequest`] - the input to [`encode_register`]; build it
//!   with [`RegisterRequest::new`] for defaults or a struct literal
//!   for hidden-node registration or non-default version fields.
//! - [`best_version`] - compute the negotiated distribution protocol
//!   version from the local and peer version ranges.
//!
//! ## Related modules and crates
//!
//! - `blocking` (`feature = "blocking"`) - blocking EPMD client over `std::net` TCP.
//! - `tokio` (`feature = "tokio"`) - async EPMD client over tokio TCP.
//! - `host` (`feature = "host"`) - the sans-io server-side EPMD daemon,
//!   this module's counterpart: it decodes the requests the client codec
//!   encodes and encodes the responses it decodes.
//! - `tokio::host` (`features = ["host", "tokio"]`) - tokio driver for that
//!   daemon: accepts TCP connections, strips the length prefix, and drives it.
//! - `erly-dist` - the distribution protocol crate that consumes
//!   the port and creation values this crate returns.
//!
//! ## Runtime stance
//!
//! The codec is sans-io: no sockets, no runtime, no threads, no
//! logging. (The feature-gated `blocking`, `tokio`, and `host` drivers
//! are the exceptions: they own sockets and timeouts.) The decoders
//! return [`EpmdError`] for malformed or unexpected reply bytes.
//! [`encode_register`] and [`encode_port_please`] validate names and
//! `extra` at encode time so a bad input never reaches the wire.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "blocking")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod blocking;
#[cfg(feature = "cookie")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod cookie;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
mod decode;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
mod encode;
mod error;
#[cfg(feature = "host")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod host;
mod negotiate;
pub mod tags;
#[cfg(feature = "tokio")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod tokio;
mod types;

pub use decode::{
    decode_kill_response, decode_names_response, decode_port_response, decode_register_response,
};
pub use encode::{encode_kill, encode_names, encode_port_please, encode_register};
pub use error::{EpmdError, NameLimitKind};
pub use negotiate::{OUR_DIST_HIGH, OUR_DIST_LOW, best_version};
pub use types::{
    KillResponse, NamesEntry, NamesResponse, NodeRegistration, NodeType, PortResponse, Protocol,
    RegisterRequest, RegisterResponse,
};

// PORT2's fixed fields and two independently sized u16 fields.
#[cfg(any(feature = "blocking", feature = "tokio"))]
const MAX_PORT_REPLY: usize = 14 + 2 * u16::MAX as usize;

// NAMES has no length field. Leave room for 1024 maximum-width names and
// their line framing, then cap accumulation independently of the daemon.
#[cfg(any(feature = "blocking", feature = "tokio"))]
const MAX_NAMES_BODY: usize = 2 * 1024 * 1024;

#[cfg(any(feature = "blocking", feature = "tokio"))]
fn append_reply_bytes(buf: &mut Vec<u8>, bytes: &[u8], limit: usize) -> std::io::Result<()> {
    let needed = buf.len() + bytes.len();
    if needed > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("EPMD reply exceeds the {limit}-byte limit"),
        ));
    }
    if needed > buf.capacity() {
        let capacity = (2 * buf.capacity()).max(needed).min(limit);
        buf.reserve_exact(capacity - buf.len());
    }
    buf.extend_from_slice(bytes);
    Ok(())
}
