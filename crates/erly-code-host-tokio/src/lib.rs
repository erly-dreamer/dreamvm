//! Tokio-runtime bridge for `erly-code-host-core`.
//!
//! `erly-code-host-tokio` is a thin convenience layer that wires
//! [`erly_code_host_core::CodeHost`] into the `erly-node-tokio` drive loop.
//! It re-exports the core types you need to operate the host and provides a
//! concrete [`CodeHost`] type alias (hiding the mailbox type parameter) plus
//! an async [`handle_mailbox_event`] helper.
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use erly_code_host_tokio::{CodeHost, CodeHostError, ModuleEntry, handle_mailbox_event};
//! use erly_node_tokio::{Node, NodeConfig};
//!
//! let node = Node::new(config)?;
//! let modules = vec![ModuleEntry { .. }];
//! let mut host = {
//!     let mut sub = node.substrate().await;
//!     CodeHost::with_substrate(&mut sub, modules)?
//! }; // guard dropped after construction; host persists as CodeHost<AsyncMailbox>
//!
//! loop {
//!     let event = host.mailbox().recv().await?;
//!     handle_mailbox_event(&mut host, &node, event).await?;
//! }
//! ```
//!
//! See `docs/crates/erly-code-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-code-host-core` (8), `erly-node-tokio` (7),
//! and `erly-node-substrate` (6).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_code_host_core::{CodeHostError, CodeHostEvent, ModuleEntry};

/// A `code_server` host bound to the tokio `Node`'s async mailbox type.
///
/// This is a concrete type alias over
/// `erly_code_host_core::CodeHost<erly_node_tokio::AsyncMailbox>`. Consumers
/// use this alias rather than the generic form; the mailbox type parameter is
/// hidden at the bridge tier.
pub type CodeHost = erly_code_host_core::CodeHost<erly_node_tokio::AsyncMailbox>;

use erly_node_substrate::SubstrateEvent;
use erly_node_tokio::{MailboxEvent, Node, NodeError};

/// Feed one [`MailboxEvent`] from the host's async mailbox into the host.
///
/// The tokio node delivers inbound `'$gen_call'` messages as structured
/// [`MailboxEvent::GenCall`] variants (mirroring `erly-node-blocking`), so
/// this bridge lifts the event to a [`SubstrateEvent`] via the
/// `From<MailboxEvent>` impl in `erly-node-tokio::substrate_event` and
/// dispatches to [`CodeHost::handle_event`].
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
///
/// [`NodeSubstrateGuard`]: erly_node_tokio::NodeSubstrateGuard
pub async fn handle_mailbox_event(
    host: &mut CodeHost,
    node: &Node,
    event: MailboxEvent,
) -> Result<Option<CodeHostEvent>, CodeHostError<NodeError>> {
    let mut sub = node.substrate().await;
    host.handle_event(&mut sub, SubstrateEvent::from(event))
}
