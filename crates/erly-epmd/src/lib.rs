//! Find the port of a running Erlang or Elixir node, or register a node so
//! others can find it. The Erlang Port Mapper Daemon (EPMD) keeps the directory
//! of node names on a host. From Rust, you can use the protocol directly or
//! let a TCP client send requests and read replies for you.
//!
//! # Quick start
//!
//! ```toml
//! [dependencies]
//! erly-epmd = "0.1"
//! ```
//!
//! Decode the reply behind an `epmd -names` listing. The wire format starts
//! with EPMD's own port, followed by one line per registered node.
//!
//! ```rust
//! use erly_epmd::decode_names_response;
//!
//! let mut reply = 4369_u32.to_be_bytes().to_vec();
//! reply.extend_from_slice(b"name orders at port 51234\n");
//!
//! let names = decode_names_response(&reply)?;
//! assert_eq!(names.epmd_port, 4369);
//! assert_eq!(names.entries[0].name, "orders");
//! assert_eq!(names.entries[0].port, 51234);
//! # Ok::<(), erly_epmd::EpmdError>(())
//! ```
//!
//! Port 4369 belongs to the directory service. A peer can now open a
//! distribution connection to `orders` on port 51234 of the same host.
//!
//! # Requests and replies
//!
//! - To list the directory, send [`encode_names`] and pass the reply bytes
//!   to [`decode_names_response`]. For one node, use [`encode_port_please`]
//!   and [`decode_port_response`].
//! - To publish a name and port, pass a [`RegisterRequest`] to
//!   [`encode_register`] and check [`decode_register_response`]. Keep the
//!   registration connection open for as long as the name should be visible.
//! - [`encode_kill`] requests daemon shutdown. [`decode_kill_response`]
//!   tells you whether EPMD accepted it.
//!
//! # Feature flags
//!
//! - `cookie` (default) reads or creates the Erlang cookie used to authenticate
//!   distribution connections.
//! - `blocking` and `tokio` provide synchronous and asynchronous TCP clients.
//!   Their registration handles keep the registration connection alive.
//! - `host` provides the daemon's registry and request handling. Add `tokio`
//!   to serve requests over TCP.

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
