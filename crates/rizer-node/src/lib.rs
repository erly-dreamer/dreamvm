//! Mode-B / Mode-C Rust-side BEAM node.
//!
//! A `rizer-node` instance participates in the Erlang distribution as a real
//! BEAM node: it binds a TCP listener, registers with EPMD, accepts inbound
//! dist connections, and drives a poll loop that dispatches inbound messages
//! to per-pid [`Mailbox`]es. It is the foundation for tool builders who need
//! a long-running Rust-side peer in an OTP cluster.
//!
//! # Chunk delivery
//!
//! The crate is built in five chunks that together constitute the complete
//! scope-doc surface (see `docs/crates/rizer-node.md`):
//!
//! - **Chunk 1** (this commit): type scaffold, identity allocation
//!   (subsystem 1), named-process registry (subsystem 7).
//! - **Chunk 2**: `Node::start`, TCP listener bind, EPMD registration,
//!   Mode B acceptor (subsystems 3-4).
//! - **Chunk 3**: mailbox manager, `send`, link / monitor / exit
//!   (subsystems 2, 5-6).
//! - **Chunk 4**: `SPAWN_REQUEST` handler, `net_kernel` / `global` /
//!   `sys` message responders (subsystems 6-7).
//! - **Chunk 5**: real-OTP integration tests, status flip to `ready`.
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`. Blocking, sans-io,
//! sequential drive loop at v0.1.
//!
//! See `docs/crates/rizer-node.md` for full scope, design notes, and
//! open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod config;
mod error;
mod events;
mod gen_call;
mod global;
#[doc(hidden)]
pub mod identity;
mod mailbox;
#[doc(hidden)]
pub mod names;
mod node;
mod send_target;
mod spawn;
mod system;

pub use config::{NetKernelStrategy, NodeConfig, NodeMode};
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
    NodeReplyHandle, ReplyError, SpawnDecision, SpawnHandler, SpawnMfa, SpawnOpts, SpawnRequest,
    SpawnRequestHandle, SpawnResponse,
};
pub use system::{SystemMessage, SystemMessageHandler, SystemMessageKind};
