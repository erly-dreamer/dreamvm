//! Tokio async BEAM distribution node.
//!
//! `erly-node-tokio` is the async counterpart to `erly-node-blocking`. Per
//! ADR 0028 it is a rewrite, not a port: ownership is `Arc<tokio::sync::Mutex<
//! NodeCore>>` (not `Rc<RefCell<NodeCore>>`), making `Node` `Send + Sync`.
//! Per-peer state machines run in task-per-peer drive loops interleaved via
//! `tokio::select!`.
//!
//! The node supports Mode A (initiator-only), Mode B (inbound acceptor
//! without EPMD), and Mode C (EPMD-registered visible or hidden cluster
//! member). See `docs/crates/erly-node-tokio.md`.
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
mod links;
mod mailbox;
#[doc(hidden)]
pub mod names;
mod node;
mod outbound_capture;
mod spawn;
pub mod substrate_event;
pub mod substrate_impl;

pub use config::{NodeConfig, NodeMode};
pub use conn::PeerConnError;
pub use error::NodeError;
pub use events::{NodeDownCause, NodeEvent, PeerDirection, node_down_reason_term};
pub use gen_call::{GenCallEnvelope, GenCallTag, decode_gen_call};
pub use mailbox::{
    AsyncMailbox, MailboxError, MailboxEvent, MailboxOptions, MailboxOverflowPolicy,
};
pub use node::{Node, NodePeerHandle};
pub use outbound_capture::{CapturedMessage, CapturedSend};
// Re-export MonitorTarget so callers can use it without depending on erly-erldist directly.
pub use erly_erldist::MonitorTarget;
pub use erly_node_substrate::{LinkTarget, NodeSubstrate, SendTarget, SystemMessage};
pub use spawn::{SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse};
pub use substrate_impl::NodeSubstrateGuard;
