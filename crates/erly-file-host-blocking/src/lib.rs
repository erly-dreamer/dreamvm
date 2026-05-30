//! Blocking-runtime bridge for `erly-file-host-core`.
//!
//! `erly-file-host-blocking` is a thin convenience layer that wires
//! [`erly_file_host_core::FileHost`] into the `erly-node-blocking` drive loop.
//! It re-exports the core types you need to operate the host and provides a
//! concrete [`FileHost`] type alias (hiding the mailbox type parameter) plus a
//! [`handle_mailbox_event`] helper that converts a blocking
//! [`MailboxEvent`] into a [`SubstrateEvent`] and dispatches it to
//! the host.
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_file_host_blocking::{FileHost, FileHostConfig, FileRoot, handle_mailbox_event};
//! use erly_node_blocking::{Node, NodeConfig};
//!
//! let mut node = Node::start_no_epmd(config)?;
//! let root = FileRoot::new(std::path::PathBuf::from("/srv/beam"));
//! let config = FileHostConfig::default(); // read-only
//! let mut host = FileHost::with_substrate(&mut node, root, config)?;
//!
//! loop {
//!     node.poll(Duration::from_millis(100));
//!     while let Ok(Some(ev)) = host.mailbox().try_recv() {
//!         handle_mailbox_event(&mut host, &mut node, ev)?;
//!     }
//! }
//! ```
//!
//! See `docs/crates/erly-file-host-blocking.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-file-host-core` (8) and `erly-node-blocking`
//! (7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_file_host_core::{FileHostConfig, FileHostError, FileRoot};

/// A `file_server_2` host bound to the blocking `Node`'s mailbox type.
///
/// This is a concrete type alias over
/// `erly_file_host_core::FileHost<erly_node_blocking::Mailbox>`. Consumers
/// use this alias rather than the generic form; the mailbox type parameter
/// is hidden at the bridge tier.
pub type FileHost = erly_file_host_core::FileHost<erly_node_blocking::Mailbox>;

use erly_node_blocking::{MailboxEvent, Node, NodeError};
use erly_node_substrate::SubstrateEvent;

/// Feed one drained [`MailboxEvent`] into the host on a blocking [`Node`].
///
/// The blocking node already structures inbound `'$gen_call'` messages as
/// [`MailboxEvent::GenCall`], so this lifts the event to
/// [`SubstrateEvent`] (via the existing `From<MailboxEvent>` impl in
/// `erly-node-blocking`) and dispatches it to `FileHost::handle_event`.
///
/// Non-gen_call events are silently ignored by the host (OTP `gen_server`
/// default clause).
///
/// # Errors
///
/// Returns `FileHostError::Substrate(e)` only if the underlying
/// `reply_gen_call` substrate operation fails.
pub fn handle_mailbox_event(
    host: &mut FileHost,
    node: &mut Node,
    event: MailboxEvent,
) -> Result<(), FileHostError<NodeError>> {
    host.handle_event(node, SubstrateEvent::from(event))
}
