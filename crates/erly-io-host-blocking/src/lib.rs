//! `io_protocol` group-leader host for `erly-node-blocking`.
//!
//! [`IoHost`] subscribes a local pid that decodes inbound `io_protocol`
//! messages (peer-side `io:format/1,2`, `io:write/1,2`, etc.) and dispatches
//! each decoded request to a consumer-supplied [`IoSink`] trait
//! implementation.
//!
//! # Routing (the consumer's responsibility)
//!
//! OTP routes I/O via the per-process `group_leader()` BIF -- a PCB field read
//! directly (`erts/emulator/beam/bif.c`, `BIF_RET(BIF_P->group_leader)`), used
//! by `io:request/_` (`stdlib/src/io.erl`: `request(standard_io, ...) ->
//! request(group_leader(), ...)`). It is NOT a registered-name lookup; no OTP
//! code does `whereis(group_leader)`. So for a peer process's `io:format`
//! output to reach this host, that process's group leader must BE this host's
//! [`pid`](IoHost::pid). The consumer arranges that on the OTP side -- e.g.
//! `erlang:group_leader(HostPid, TargetPid)`, or by spawning the target under
//! a process tree whose group leader is already this pid.
//!
//! For discovery, `with_node` also registers the host pid under the
//! `group_leader` atom so a peer can fetch it via `{group_leader, ErlyNode}` /
//! `whereis`. The registration is a discovery convenience ONLY; it does not by
//! itself route any process's I/O here.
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
