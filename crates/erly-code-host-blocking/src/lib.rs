//! Blocking-runtime bridge for `erly-code-host-core`.
//!
//! `erly-code-host-blocking` is a thin convenience layer that wires
//! [`erly_code_host_core::CodeHost`] into the `erly-node-blocking` drive loop.
//! It re-exports the core types you need to operate the host and provides a
//! concrete [`CodeHost`] type alias (hiding the mailbox type parameter) plus a
//! [`handle_mailbox_event`] helper that converts a blocking [`MailboxEvent`]
//! into a [`SubstrateEvent`] and dispatches it to the host.
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_code_host_blocking::{CodeHost, CodeHostError, ModuleEntry, handle_mailbox_event};
//! use erly_node_blocking::{Node, NodeConfig};
//!
//! let mut node = Node::start_no_epmd(config)?;
//! let modules = vec![ModuleEntry { .. }];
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
//! See `docs/crates/erly-code-host-blocking.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-code-host-core` (8) and
//! `erly-node-blocking` (7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_code_host_core::{CodeHostError, CodeHostEvent, ModuleEntry};

/// A `code_server` host bound to the blocking `Node`'s mailbox type.
///
/// This is a concrete type alias over
/// `erly_code_host_core::CodeHost<erly_node_blocking::Mailbox>`. Consumers
/// use this alias rather than the generic form; the mailbox type parameter
/// is hidden at the bridge tier.
pub type CodeHost = erly_code_host_core::CodeHost<erly_node_blocking::Mailbox>;

use erly_node_blocking::{MailboxEvent, Node, NodeError};
use erly_node_substrate::SubstrateEvent;

/// Feed one drained [`MailboxEvent`] into the host on a blocking [`Node`].
///
/// The blocking node already structures inbound `'$gen_call'` messages as
/// [`MailboxEvent::GenCall`], so this lifts the event to a [`SubstrateEvent`]
/// (via the existing `From<MailboxEvent>` impl in `erly-node-blocking`) and
/// dispatches it to [`CodeHost::handle_event`].
///
/// Only `Message({code_call, ...})` and `GenCall` events drive any work.
/// All other [`SubstrateEvent`] variants -- `Exit`, `MonitorDown`,
/// `SysCall`, `SpawnRequest`, `NodeUp`, `NodeDown`, and any future
/// variants -- are silently ignored by the host. Notably this includes
/// `Message(_)` payloads that are not a `{code_call, _, _}` tuple.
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
