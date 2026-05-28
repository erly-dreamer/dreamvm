//! `io_protocol` group-leader host for `erly-node-blocking`.
//!
//! [`IoHost`] registers a local pid as the group leader and handles inbound
//! `io_protocol` messages from peer processes (peer-side `io:format/1,2`,
//! `io:write/1,2`, etc.). Each decoded request is dispatched to a
//! consumer-supplied [`IoSink`] trait implementation.
//!
//! # Wire protocol
//!
//! OTP's io protocol sends: `{io_request, FromPid, MRef, Request}` to the
//! group-leader pid. The host decodes the `Request` field, dispatches to the
//! consumer's sink, and sends `{io_reply, MRef, ok}` back to `FromPid` for
//! supported requests. Unsupported request shapes reply
//! `{io_reply, MRef, {error, request}}`.
//!
//! Reference: `stdlib/src/io.erl:1668-1671` (`execute_request`) and
//! `kernel/src/group.erl` for the group-leader recv loop.
//!
//! # Drive loop
//!
//! ```ignore
//! use erly_io_host_blocking::{IoHost, IoSink, IoRequest};
//!
//! struct StderrSink;
//! impl IoSink for StderrSink {
//!     fn handle(&mut self, req: &IoRequest) {
//!         if let IoRequest::PutChars { text, .. } = req {
//!             eprint!("{text}");
//!         }
//!     }
//! }
//!
//! let mut node = Node::start_no_epmd(config)?;
//! let mut io = IoHost::with_node(&mut node, StderrSink)?;
//!
//! loop {
//!     let _ = node.poll(timeout);
//!     while let Ok(Some(event)) = io.mailbox().try_recv() {
//!         io.handle_mailbox_event(event, &mut node)?;
//!     }
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-blocking` (layer 7). See
//! `docs/crates/erly-io-host-blocking.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod protocol;

pub use error::IoHostError;
pub use host::{IoHost, IoSink};
pub use protocol::IoRequest;
