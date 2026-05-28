//! `io_protocol` group-leader host for `erly-node-tokio`.
//!
//! [`IoHost`] registers a local pid as the group leader and handles inbound
//! `io_protocol` messages from peer processes. Each decoded request is
//! dispatched to a consumer-supplied [`IoSink`] trait implementation.
//!
//! # Wire protocol
//!
//! OTP's io protocol sends: `{io_request, FromPid, MRef, Request}` to the
//! group-leader pid. The host decodes the `Request` field, dispatches to the
//! consumer's sink, and sends `{io_reply, MRef, ok}` back to `FromPid` for
//! supported requests. Unsupported request shapes reply
//! `{io_reply, MRef, {error, request}}`.
//!
//! Reference: `stdlib/src/io.erl:1668-1671` (`execute_request`).
//!
//! # Drive loop
//!
//! ```ignore
//! use erly_io_host_tokio::{IoHost, IoSink, IoRequest};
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
//! let node = Node::new(config)?;
//! let mut io = IoHost::with_node(&node, StderrSink).await?;
//!
//! loop {
//!     let event = io.mailbox().recv().await.expect("mailbox alive");
//!     io.handle_mailbox_event(event, &node).await?;
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-tokio` (layer 7). See
//! `docs/crates/erly-io-host-tokio.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod protocol;

pub use error::IoHostError;
pub use host::{IoHost, IoSink};
pub use protocol::IoRequest;
