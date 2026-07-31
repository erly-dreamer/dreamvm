//! Blocking-runtime drive loop for the substrate-generic `file_server_2`
//! host.
//!
//! Wires [`erly_file_host_core::FileHost`] onto [`erly_node_blocking::Node`]
//! so a Rust-side BEAM node can answer peer `file:` / `prim_file:` requests
//! against a local filesystem root under blocking I/O. The request decoding,
//! reply shaping, and filesystem access live in the core crate; this bridge
//! adds a concrete [`FileHost`] type alias (hiding the mailbox type
//! parameter) and a [`handle_mailbox_event`] helper that lifts a blocking
//! [`MailboxEvent`] into a [`SubstrateEvent`] and dispatches it to the host.
//!
//! Bring-your-own-substrate callers link [`erly_file_host_core`] directly.
//!
//! ## Quick start
//!
//! Construct the host over a blocking [`Node`], then drain mailbox events
//! from your poll loop and feed each one through [`handle_mailbox_event`].
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_file_host_blocking::{FileHost, FileHostConfig, FileRoot, handle_mailbox_event};
//! use erly_node_blocking::{Node, NodeConfig};
//!
//! let mut node = Node::start_no_epmd(NodeConfig::default())?;
//! let root = FileRoot::new("/srv/beam".into());
//! let mut host = FileHost::with_substrate(&mut node, root, FileHostConfig::default())?;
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
//! [`erly_file_host_core`] implements the `file_server_2` state machine and
//! explains the BEAM file-I/O concept this host serves. This bridge exists
//! because the drive loop that pumps events into the host has a runtime
//! shape: blocking here, asynchronous under tokio. Such runtime-specific
//! glue cannot live in the runtime-neutral core, so the bridge re-exports
//! the core's public types and supplies the one adapter function that turns
//! a blocking [`MailboxEvent`] into the substrate-neutral event the core
//! consumes.
//!
//! ## Main types
//!
//! - [`FileHost`] - the host handle bound to the blocking `Node`'s mailbox
//!   type. Construct via [`FileHost::with_substrate`].
//! - [`handle_mailbox_event`] - feeds one drained [`MailboxEvent`] into the
//!   host.
//! - [`FileHostConfig`], [`FileRoot`], [`FileHostError`] - re-exported from
//!   [`erly_file_host_core`].
//!
//! ## Related crates
//!
//! - `erly-file-host-core` - the substrate-generic `file_server_2` host this
//!   bridge drives.
//! - `erly-file-host-tokio` - asynchronous sibling over `erly-node-tokio`.
//! - `erly-file` - client-side codec for querying a remote node's `file`
//!   module.
//! - `erly-node-blocking` - the concrete substrate used here.
//!
//! ## Runtime stance
//!
//! Blocking. Depends on `erly-node-blocking` for the concrete substrate and
//! `erly-file-host-core` for the host logic. The crate is
//! `forbid(unsafe_code)`. For an asynchronous drive loop, use the `-tokio`
//! sibling.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_file_host_core::{FileHostConfig, FileHostError, FileRoot};

/// A `file_server_2` host bound to the blocking `Node`'s mailbox type.
///
/// This is a concrete type alias over
/// `erly_file_host_core::FileHost<erly_node_blocking::Mailbox>`. Callers
/// use this alias rather than the generic form; the mailbox type parameter
/// is hidden at the bridge tier.
pub type FileHost = erly_file_host_core::FileHost<erly_node_blocking::Mailbox>;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_node_blocking::{Mailbox, MailboxEvent, Node, NodeError};

use erly_node_substrate::SubstrateEvent;

/// Feed one drained [`MailboxEvent`] into the host on a blocking [`Node`].
///
/// The blocking node already structures inbound `'$gen_call'` messages as
/// [`MailboxEvent::GenCall`], so this lifts the event to a [`SubstrateEvent`]
/// (via the existing `From<MailboxEvent>` impl in `erly-node-blocking`) and
/// dispatches it to [`FileHost::handle_event`].
///
/// Non-gen_call events are silently ignored by the host (matching OTP's
/// `gen_server` default clause).
///
/// # Errors
///
/// Returns [`FileHostError::Substrate`] only if a substrate `reply_gen_call`
/// operation fails. Filesystem errors are encoded into the reply term as
/// `{error, PosixAtom}` and are never lifted into [`FileHostError`].
pub fn handle_mailbox_event(
    host: &mut FileHost,
    node: &mut Node,
    event: MailboxEvent,
) -> Result<(), FileHostError<NodeError>> {
    host.handle_event(node, SubstrateEvent::from(event))
}
