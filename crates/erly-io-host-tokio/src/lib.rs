//! Tokio-runtime bridge for `erly-io-host-core`.
//!
//! `erly-io-host-tokio` is a thin convenience layer that wires
//! [`erly_io_host_core::IoHost`] into the `erly-node-tokio` drive loop.
//! It re-exports the core types you need to operate the host and provides a
//! concrete [`IoHost`] type alias (hiding the mailbox type parameter) plus an
//! async [`handle_mailbox_event`] helper.
//!
//! ## Asymmetry vs the blocking bridge
//!
//! `erly-node-blocking` surfaces inbound `'$gen_call'` messages as
//! structured `MailboxEvent::GenCall` variants. `erly-node-tokio` does NOT:
//! its [`MailboxEvent`] has no `GenCall` variant. However, the io_protocol
//! (`{io_request, From, MRef, Request}`) is a **plain message**, not a
//! `'$gen_call'`, so this asymmetry is irrelevant here. Both bridges route
//! inbound messages through [`SubstrateEvent::Message`] identically.
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use erly_io_host_tokio::{IoHost, IoRequest, IoSink, handle_mailbox_event};
//! use erly_node_tokio::{Node, NodeConfig};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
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
//! let mut io = {
//!     let mut sub = node.substrate().await;
//!     IoHost::with_substrate(&mut sub, StderrSink)?
//! }; // guard dropped; host persists as IoHost<AsyncMailbox, StderrSink>
//!
//! loop {
//!     let event = io.mailbox().recv().await.expect("mailbox alive");
//!     handle_mailbox_event(&mut io, &node, event).await?;
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Shutdown
//!
//! `Drop` does **not** unregister the `group_leader` name -- async teardown
//! is not possible in `Drop`. Call the core's `IoHost::shutdown` explicitly
//! (via [`IoHost::shutdown`]) before dropping if the node will be reused or
//! another `IoHost` will be started on the same node.
//!
//! See `docs/crates/erly-io-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-io-host-core` (8), `erly-node-tokio` (7),
//! and `erly-node-substrate` (6).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_io_host_core::{IoHostError, IoRequest, IoSink};

use erly_node_substrate::SubstrateEvent;
use erly_node_tokio::{MailboxEvent, Node, NodeError};

/// An io_protocol group-leader host bound to the tokio `Node`'s async mailbox
/// type.
///
/// This is a concrete type alias over
/// `erly_io_host_core::IoHost<erly_node_tokio::AsyncMailbox, S>`. Consumers
/// use this alias rather than the generic form; the mailbox type parameter is
/// hidden at the bridge tier.
pub type IoHost<S> = erly_io_host_core::IoHost<erly_node_tokio::AsyncMailbox, S>;

/// Feed one [`MailboxEvent`] from the host's async mailbox into the host.
///
/// Maps `MailboxEvent::Message(t)` -> `SubstrateEvent::Message(t)` and
/// dispatches to [`IoHost::handle_event`]. All other event types (Exit,
/// Killed, MonitorDown) are silently ignored -- the io host only acts on
/// plain `{io_request, ...}` messages.
///
/// The io_protocol uses plain `!` messages, NOT `'$gen_call'`; no
/// `decode_gen_call` step is needed here (unlike `erly-code-host-tokio`).
///
/// # Errors
///
/// Returns [`IoHostError::Substrate`] only if an outbound `send` fails.
pub async fn handle_mailbox_event<S: IoSink>(
    host: &mut IoHost<S>,
    node: &Node,
    event: MailboxEvent,
) -> Result<(), IoHostError<NodeError>> {
    let MailboxEvent::Message(term) = event else {
        return Ok(());
    };
    let mut sub = node.substrate().await;
    host.handle_event(&mut sub, SubstrateEvent::Message(term))
}
