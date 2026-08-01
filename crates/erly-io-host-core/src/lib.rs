//! Server-side io_protocol group-leader host over any [`NodeSubstrate`].
//!
//! Register a pid as `group_leader` on a Rust-side BEAM node, receive
//! `{io_request, From, ReplyAs, Request}` messages from peer processes, decode
//! them into typed [`IoRequest`]s, and hand them to a caller-supplied
//! [`IoSink`]. The host sends the `{io_reply, ReplyAs, Reply}` reply on its
//! own.
//!
//! ## Quick start
//!
//! The host is generic over [`erly_node_substrate::NodeSubstrate`]: you
//! construct it with your concrete substrate (blocking or tokio) and drive
//! it from your event loop.
//!
//! ```ignore
//! use erly_io_host_core::{IoHost, IoRequest, IoSink};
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
//! let mut host = IoHost::with_substrate(&mut substrate, StderrSink)?;
//!
//! // In the drive loop, when an io request arrives:
//! host.handle_event(&mut substrate, event)?;
//! ```
//!
//! The `blocking` and `tokio` sibling crates provide ready-made drive
//! loops. Use this core crate directly only if you have a custom substrate.
//!
//! ## Background
//!
//! In Erlang, process output (`io:format/2`, `io:put_chars/2`, etc.) is not
//! written to a file descriptor. Each process carries a *group leader* pid;
//! `io` requests are sent to that pid as `{io_request, From, ReplyAs, Request}`
//! messages, and the group leader produces the side effect and replies
//! `{io_reply, ReplyAs, Reply}`. `ReplyAs` is an arbitrary correlation term
//! that is echoed unchanged. OTP's default group leader writes to the
//! controlling terminal; this crate lets a Rust-side BEAM node intercept
//! that traffic for any peer whose group leader is set to the host's pid.
//!
//! If you are coming from Rust: think of the group leader as a per-process
//! `Write` handle that is itself a BEAM process. Setting a peer's group
//! leader to the host's pid (via `erlang:group_leader/2` on the OTP side)
//! routes its `io:` output here.
//!
//! *Substrate-generic* means the host logic does not depend on a specific
//! runtime. The [`erly_node_substrate::NodeSubstrate`] trait supplies the
//! primitives the host needs (spawn a local pid, register a name, send a
//! message). The blocking and tokio crates provide concrete substrates; a
//! caller with a custom runtime implements the trait once and gets the
//! host with no porting effort.
//!
//! ## Main types
//!
//! - [`IoHost`] - the host handle. Construct via
//!   [`IoHost::with_substrate`]. Drive via [`IoHost::handle_event`] in your
//!   event loop.
//! - [`IoSink`] - the trait your sink implements. The host calls
//!   [`IoSink::handle`] for each decoded request before replying.
//! - [`IoRequest`] - the decoded request enum (`PutChars`, `Requests`
//!   batch, `Other` for unrecognised shapes).
//! - [`IoHostError`] - typed errors from substrate operations.
//!
//! ## Related crates
//!
//! - `erly-io-host-blocking` - blocking drive loop over
//!   `erly-node-blocking`.
//! - `erly-io-host-tokio` - async drive loop over `erly-node-tokio`.
//! - `erly-node-substrate` - the runtime abstraction this host is generic
//!   over.
//! - `erly-io-lib` - the `io_lib:format/2` control-sequence interpreter
//!   used to render MFA-formatted put_chars requests.
//!
//! ## Runtime stance
//!
//! Substrate-generic. No direct runtime dependency; the host calls
//! [`erly_node_substrate::NodeSubstrate`] methods for pid allocation, name
//! registration, and message sending. `forbid(unsafe_code)`; no `unsafe` in
//! the crate.
//!
//! [`NodeSubstrate`]: erly_node_substrate::NodeSubstrate

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod protocol;

pub use error::IoHostError;
pub use host::{IoHost, IoSink};
pub use protocol::IoRequest;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `GenCallEnvelope`, `LinkTarget`, `SendTarget`,
// `SpawnOptions`, `SpawnResponse`, `TimerError`, `Atom`,
// `MonitorTarget` and `Ref`.
pub use erly_etf::Term;
pub use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent, TimerError,
};
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
