//! Blocking-runtime drive loop for the substrate-generic `code_server` host.
//!
//! Wires [`erly_code_host_core::CodeHost`] onto [`erly_node_blocking::Node`]
//! so a Rust-side BEAM node can answer peer `code:get_object_code/1` and
//! `code:all_loaded/0` queries under blocking I/O. The module table, request
//! decoding, and reply shaping live in the core crate; this bridge adds a
//! concrete [`CodeHost`] type alias (hiding the mailbox type parameter) and a
//! [`handle_mailbox_event`] helper that lifts a blocking [`MailboxEvent`] into
//! a [`SubstrateEvent`] and dispatches it to the host.
//!
//! Bring-your-own-substrate callers link [`erly_code_host_core`] directly.
//!
//! ## Quick start
//!
//! Construct the host over a blocking [`Node`], then drain mailbox events
//! from your poll loop and feed each one through [`handle_mailbox_event`].
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_code_host_blocking::{CodeHost, ModuleEntry, handle_mailbox_event};
//! use erly_node_blocking::Node;
//! use erly_symbols::Atom;
//!
//! let mut node = Node::start_no_epmd(config)?;
//! let modules = vec![ModuleEntry {
//!     module: Atom::known("mymod"),
//!     object_code: beam_bytes.to_vec(),
//!     source_path: "/srv/beam/mymod.beam".into(),
//! }];
//! let mut host = CodeHost::with_substrate(&mut node, modules)?;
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
//! [`erly_code_host_core`] implements the `code_server` state machine and
//! explains the BEAM code-loading concept this host serves. This bridge
//! exists because the drive loop that pumps events into the host has a
//! runtime shape: blocking here, asynchronous under tokio. Such runtime-
//! specific glue cannot live in the runtime-neutral core, so the bridge
//! re-exports the core's public types and supplies the one adapter function
//! that turns a blocking [`MailboxEvent`] into the substrate-neutral event
//! the core consumes.
//!
//! ## Main types
//!
//! - [`CodeHost`] - the host handle bound to the blocking `Node`'s mailbox
//!   type. Construct via [`CodeHost::with_substrate`].
//! - [`handle_mailbox_event`] - feeds one drained [`MailboxEvent`] into the
//!   host.
//! - [`ModuleEntry`], [`CodeHostError`], [`CodeHostEvent`] - re-exported from
//!   [`erly_code_host_core`].
//!
//! ## Related crates
//!
//! - `erly-code-host-core` - the substrate-generic `code_server` host this
//!   bridge drives.
//! - `erly-code-host-tokio` - asynchronous sibling over `erly-node-tokio`.
//! - `erly-code` - client-side codec for querying a remote node's code
//!   module.
//! - `erly-node-blocking` - the concrete substrate used here.
//!
//! ## Runtime stance
//!
//! Blocking. Depends on `erly-node-blocking` for the concrete substrate and
//! `erly-code-host-core` for the host logic. The crate is
//! `forbid(unsafe_code)`. For an asynchronous drive loop, use the `-tokio`
//! sibling.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_code_host_core::{CodeHostError, CodeHostEvent, ModuleEntry};

/// A `code_server` host bound to the blocking `Node`'s mailbox type.
///
/// This is a concrete type alias over
/// `erly_code_host_core::CodeHost<erly_node_blocking::Mailbox>`. Callers
/// use this alias rather than the generic form; the mailbox type parameter
/// is hidden at the bridge tier.
pub type CodeHost = erly_code_host_core::CodeHost<erly_node_blocking::Mailbox>;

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
/// dispatches it to [`CodeHost::handle_event`].
///
/// Only `Message({code_call, ...})` and `GenCall` events drive any work.
/// All other [`SubstrateEvent`] variants (`Exit`, `MonitorDown`, `SysCall`,
/// `SpawnRequest`, `NodeUp`, `NodeDown`) are silently ignored by the host.
/// This includes `Message(_)` payloads that are not a `{code_call, _, _}`
/// tuple.
///
/// # Errors
///
/// Returns [`CodeHostError::Substrate`] only if a substrate `send` or
/// `reply_gen_call` operation fails.
pub fn handle_mailbox_event(
    host: &mut CodeHost,
    node: &mut Node,
    event: MailboxEvent,
) -> Result<Option<CodeHostEvent>, CodeHostError<NodeError>> {
    host.handle_event(node, SubstrateEvent::from(event))
}
