//! Mode-B / Mode-C Rust-side BEAM node.
//!
//! A `erly-node-blocking` instance participates in the Erlang distribution
//! as a real BEAM node: it binds a TCP listener, registers with EPMD, accepts
//! inbound dist connections, and drives a poll loop that dispatches inbound
//! messages to per-pid [`Mailbox`]es. It is the foundation for tool builders
//! who need a long-running Rust-side peer in an OTP cluster.
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`. Blocking, sans-io,
//! sequential drive loop at v0.1.
//!
//! See `docs/crates/erly-node-blocking.md` for full scope, design notes, and
//! open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client_host;
mod config;
mod conn;
mod error;
mod events;
mod gen_call;
mod global;
mod handler;
#[doc(hidden)]
pub mod identity;
mod links;
mod mailbox;
#[doc(hidden)]
pub mod names;
mod node;
mod peers;
mod send_target;
mod spawn;
mod substrate_event;
mod substrate_impl;
mod system;

pub use client_host::NodePeerHandle;
pub use config::{NetKernelStrategy, NodeConfig, NodeMode};
pub use conn::PeerConnError;
pub use erly_erldist_blocking::DistConnection;
pub use error::NodeError;
pub use events::{
    HandlerContext, HandlerKind, NetKernelQueryKind, NodeDownReason, NodeEvent, PeerDirection,
};
pub use gen_call::{GenCallEnvelope, GenCallTag};
pub use global::{GlobalHandler, GlobalPhase, GlobalPhaseKind, GlobalResponse, GlobalStrategy};
pub use mailbox::{Mailbox, MailboxError, MailboxEvent, MailboxOptions, MailboxOverflowPolicy};
pub use node::Node;
pub use send_target::{LinkTarget, SendTarget};
pub use spawn::{
    NodeReplyHandle, SpawnDecision, SpawnHandler, SpawnMfa, SpawnOpts, SpawnRequest,
    SpawnRequestHandle, SpawnResponse,
};
pub use system::{SystemMessage, SystemMessageHandler, SystemMessageKind};
