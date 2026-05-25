//! Mode-A (initiator-only) tokio async BEAM distribution node.
//!
//! `rizer-node-tokio` is the async counterpart to `rizer-node-blocking`. Per
//! ADR 0028 it is a rewrite, not a port: ownership is `Arc<tokio::sync::Mutex<
//! NodeCore>>` (not `Rc<RefCell<NodeCore>>`), making `Node` `Send + Sync`.
//! Per-peer state machines run in task-per-peer drive loops interleaved via
//! `tokio::select!`.
//!
//! **v0.1 scope: Mode A only.** The node does not bind a TCP listener or
//! register with EPMD. Mode B/C (inbound acceptor + EPMD registration) are
//! deferred until the async acceptor-path handshake bug in
//! `rizer-erldist-tokio` is fixed. See `docs/crates/rizer-node-tokio.md`.
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod config;
mod conn;
mod core;
mod error;
mod events;
mod gen_call;
#[doc(hidden)]
pub mod identity;
mod mailbox;
#[doc(hidden)]
pub mod names;
mod node;
mod send_target;
mod spawn;

pub use config::{NodeConfig, NodeMode};
pub use conn::PeerConnError;
pub use error::NodeError;
pub use events::{NodeDownReason, NodeEvent, PeerDirection};
pub use gen_call::{GenCallEnvelope, GenCallTag, decode_gen_call};
pub use mailbox::{
    AsyncMailbox, MailboxError, MailboxEvent, MailboxOptions, MailboxOverflowPolicy,
};
pub use node::{Node, NodePeerHandle};
// Re-export MonitorTarget so callers can use it without depending on rizer-erldist directly.
pub use rizer_erldist::MonitorTarget;
pub use send_target::SendTarget;
pub use spawn::{SpawnDecision, SpawnHandler, SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse};
