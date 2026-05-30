//! Blocking-runtime bridge for `erly-io-host-core`.
//!
//! `erly-io-host-blocking` is a thin convenience layer that wires
//! [`erly_io_host_core::IoHost`] into the `erly-node-blocking` drive loop.
//! It re-exports the core types you need to operate the host and provides a
//! concrete [`IoHost`] type alias (hiding the mailbox type parameter) plus a
//! [`handle_mailbox_event`] helper that converts a blocking [`MailboxEvent`]
//! into a [`SubstrateEvent`] and dispatches it to the host.
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use erly_io_host_blocking::{IoHost, IoHostError, IoRequest, IoSink, handle_mailbox_event};
//! use erly_node_blocking::{Node, NodeConfig};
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
//! let mut io = IoHost::with_substrate(&mut node, StderrSink)?;
//!
//! loop {
//!     let _ = node.poll(timeout);
//!     while let Ok(Some(ev)) = io.mailbox().try_recv() {
//!         handle_mailbox_event(&mut io, &mut node, ev)?;
//!     }
//! }
//! ```
//!
//! See `docs/crates/erly-io-host-blocking.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-io-host-core` (8) and
//! `erly-node-blocking` (7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_io_host_core::{IoHostError, IoRequest, IoSink};

use erly_node_blocking::{MailboxEvent, Node, NodeError};
use erly_node_substrate::SubstrateEvent;

/// An io_protocol group-leader host bound to the blocking `Node`'s mailbox type.
///
/// This is a concrete type alias over
/// `erly_io_host_core::IoHost<erly_node_blocking::Mailbox, S>`. Consumers
/// use this alias rather than the generic form; the mailbox type parameter
/// is hidden at the bridge tier.
pub type IoHost<S> = erly_io_host_core::IoHost<erly_node_blocking::Mailbox, S>;

/// Feed one drained [`MailboxEvent`] into the host on a blocking [`Node`].
///
/// The blocking node already structures inbound messages as
/// [`MailboxEvent::Message`], so this lifts the event to a [`SubstrateEvent`]
/// (via the existing `From<MailboxEvent>` impl in `erly-node-blocking`) and
/// dispatches it to [`IoHost::handle_event`].
///
/// All non-`Message` events (exit, monitor-down, etc.) are silently ignored
/// by the io host.
///
/// # Errors
///
/// Returns [`IoHostError::Substrate`] only if an outbound `send` fails.
pub fn handle_mailbox_event<S: IoSink>(
    host: &mut IoHost<S>,
    node: &mut Node,
    event: MailboxEvent,
) -> Result<(), IoHostError<NodeError>> {
    host.handle_event(node, SubstrateEvent::from(event))
}
