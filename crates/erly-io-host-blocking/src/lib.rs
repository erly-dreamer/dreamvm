//! Blocking-runtime drive loop for the substrate-generic io_protocol
//! group-leader host.
//!
//! Wires [`erly_io_host_core::IoHost`] onto [`erly_node_blocking::Node`] so a
//! Rust-side BEAM node can intercept `io` requests that peer processes route
//! to the host's group-leader pid, under blocking I/O. The request decoding,
//! reply shaping, and [`IoSink`] trait live in the core crate; this bridge
//! adds a concrete [`IoHost`] type alias (hiding the mailbox type parameter)
//! and a [`handle_mailbox_event`] helper that lifts a blocking
//! [`MailboxEvent`] into a [`SubstrateEvent`] and dispatches it to the host.
//!
//! Bring-your-own-substrate callers link [`erly_io_host_core`] directly.
//!
//! ## Quick start
//!
//! Construct the host over a blocking [`Node`] with an [`IoSink`] impl, then
//! drain mailbox events from your poll loop and feed each one through
//! [`handle_mailbox_event`].
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_io_host_blocking::{IoHost, IoRequest, IoSink, handle_mailbox_event};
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
//! let mut node = Node::start_no_epmd(NodeConfig::default())?;
//! let mut host = IoHost::with_substrate(&mut node, StderrSink)?;
//!
//! loop {
//!     node.poll(Duration::from_millis(100));
//!     while let Ok(Some(ev)) = host.mailbox().try_recv() {
//!         handle_mailbox_event(&mut host, &mut node, ev)?;
//!     }
//! }
//! ```
//!
//! ## Background
//!
//! [`erly_io_host_core`] implements the io_protocol group-leader state
//! machine and explains the BEAM io concept this host serves. This bridge
//! exists because the drive loop that pumps events into the host has a
//! runtime shape: blocking here, asynchronous under tokio. Such
//! runtime-specific glue cannot live in the runtime-neutral core, so the
//! bridge re-exports the core's public types and supplies the one adapter
//! function that turns a blocking [`MailboxEvent`] into the substrate-neutral
//! event the core consumes.
//!
//! ## Main types
//!
//! - [`IoHost`] - the host handle bound to the blocking `Node`'s mailbox
//!   type, generic over your [`IoSink`] impl `S`. Construct via
//!   [`IoHost::with_substrate`].
//! - [`handle_mailbox_event`] - feeds one drained [`MailboxEvent`] into the
//!   host.
//! - [`IoRequest`], [`IoSink`], [`IoHostError`] - re-exported from
//!   [`erly_io_host_core`].
//!
//! ## Related crates
//!
//! - `erly-io-host-core` - the substrate-generic io_protocol group-leader
//!   host this bridge drives.
//! - `erly-io-host-tokio` - asynchronous sibling over `erly-node-tokio`.
//! - `erly-node-blocking` - the concrete substrate used here.
//!
//! ## Runtime stance
//!
//! Blocking. Depends on `erly-node-blocking` for the concrete substrate and
//! `erly-io-host-core` for the host logic. The crate is
//! `forbid(unsafe_code)`. For an asynchronous drive loop, use the `-tokio`
//! sibling.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_io_host_core::{IoHostError, IoRequest, IoSink};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_node_blocking::{Mailbox, MailboxEvent, Node, NodeError};

use erly_node_substrate::SubstrateEvent;

/// An io_protocol group-leader host bound to the blocking `Node`'s mailbox type.
///
/// This is a concrete type alias over
/// `erly_io_host_core::IoHost<erly_node_blocking::Mailbox, S>`. Callers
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
