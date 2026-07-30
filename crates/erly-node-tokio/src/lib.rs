//! Async tokio BEAM distribution node.
//!
//! Drive a Rust-side participant in an Erlang or Elixir cluster: allocate
//! pids and references, register names, exchange messages over the
//! distribution protocol, and model links, monitors, and exit signals. Each
//! peer runs in its own tokio task; per-pid async mailboxes deliver inbound
//! messages as typed [`MailboxEvent`] values.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_node_tokio::{Node, NodeConfig, NodeMode};
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let node = Node::new(NodeConfig {
//!     name: NodeName::parse("erly@127.0.0.1").unwrap(),
//!     cookie: "secret".to_string(),
//!     mode: NodeMode::Hidden,
//!     ..NodeConfig::default()
//! })?;
//!
//! // Allocate a local pid with an async mailbox.
//! let (pid, mut mailbox) = node.spawn_local(Default::default()).await;
//!
//! // Connect to a peer over the distribution protocol.
//! let _peer = node
//!     .connect_to(NodeName::parse("target@127.0.0.1").unwrap())
//!     .await?;
//!
//! // Receive typed events: messages, EXIT signals, monitor DOWN, gen_call.
//! while let Ok(event) = mailbox.recv().await {
//!     // handle event
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! A BEAM node is a named participant in the distribution protocol: it owns a
//! node name (`name@host`), a creation counter, a cookie for authentication,
//! and a pool of local processes identified by pids. OTP's `net_kernel` runs
//! this inside the VM; this crate runs it as a library so a Rust application
//! can appear as a peer node without hosting a BEAM instance.
//!
//! If you are coming from the BEAM side: `Node` is the rough analog of
//! `net_kernel`, but you drive it explicitly. You allocate pids, subscribe
//! mailboxes, and handle each inbound signal in your own task. There is no
//! scheduler, no process dictionary, and no code loading.
//!
//! ## Main entry points
//!
//! - [`Node`] - the node handle. `Clone`; every clone shares the same core.
//!   Build with [`Node::new`] (initiator-only, no listener) or [`Node::start`]
//!   (EPMD-registered, accepts inbound peers).
//! - [`AsyncMailbox`] - per-pid async message queue, obtained via
//!   [`Node::spawn_local`] or [`Node::subscribe`].
//! - [`NodeClientAdapter`] - a private inbound route and Node-owned pid over
//!   an existing peer connection. Obtain one through [`Node::start_rpc`] or
//!   use a typed `Node::start_<family>_tokio` capability constructor.
//! - [`NodeEvent`] - peer lifecycle events (connect, disconnect, inbound
//!   spawn requests). Drain with [`Node::take_pending_events`] or await
//!   [`Node::pending_events_notified`].
//! - [`NodeConfig`] / [`NodeMode`] - node configuration and visibility.
//!
//! ## Related crates
//!
//! - `erly-node-blocking` - the blocking sibling (single-threaded, `!Send`).
//! - `erly-erldist-tokio` - the tokio dist adapter and handshake this node
//!   drives.
//! - `erly-node-substrate` - the substrate-neutral trait and shared value
//!   types a generic host (gen_server, pg) builds on.
//!
//! ## Runtime stance
//!
//! Tokio. `Node` is `Send + Sync`: shared state lives behind
//! `Arc<tokio::sync::Mutex<NodeCore>>`, held briefly for routing and released
//! across every `.await`. Each peer connection runs in its own tokio task.
//!
//! Limitations: the node models the distribution signal surface (send, link,
//! monitor, exit, spawn_request) but does not run BEAM bytecode, so an
//! inbound `request_apply` returns [`NodeError::ApplyUnsupported`]. Inbound
//! alias-addressed messages for ordinary mailboxes are dropped (no public
//! alias registry); Node-bound capability clients correlate their own RPC
//! aliases through [`NodeClientAdapter`]. Only the `Unbounded` mailbox
//! overflow policy is wired.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client_host;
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

pub use client_host::NodeClientAdapter;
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
