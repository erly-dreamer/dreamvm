//! Tokio-runtime bridge for `erly-file-host-core`.
//!
//! `erly-file-host-tokio` is a thin convenience layer that wires
//! [`erly_file_host_core::FileHost`] into the `erly-node-tokio` drive loop.
//! It re-exports the core types you need to operate the host and provides a
//! concrete [`FileHost`] type alias (hiding the mailbox type parameter) plus
//! an async [`handle_mailbox_event`] helper.
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use erly_file_host_tokio::{FileHost, FileHostConfig, FileRoot, handle_mailbox_event};
//! use erly_node_tokio::{Node, NodeConfig};
//!
//! let node = Node::start(config).await?;
//! let root = FileRoot::new(std::path::PathBuf::from("/srv/beam"));
//! let mut host = {
//!     let mut sub = node.substrate().await;
//!     FileHost::with_substrate(&mut sub, root, FileHostConfig::default())?
//! }; // guard dropped after construction; host persists as FileHost<AsyncMailbox>
//!
//! loop {
//!     let event = host.mailbox().recv().await?;
//!     handle_mailbox_event(&mut host, &node, event).await?;
//! }
//! ```
//!
//! See `docs/crates/erly-file-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-file-host-core` (8), `erly-node-tokio` (7),
//! and `erly-node-substrate` (6).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_file_host_core::{FileHostConfig, FileHostError, FileRoot};

/// A `file_server_2` host bound to the tokio `Node`'s async mailbox type.
///
/// This is a concrete type alias over
/// `erly_file_host_core::FileHost<erly_node_tokio::AsyncMailbox>`. Consumers
/// use this alias rather than the generic form; the mailbox type parameter
/// is hidden at the bridge tier.
pub type FileHost = erly_file_host_core::FileHost<erly_node_tokio::AsyncMailbox>;

use erly_node_substrate::SubstrateEvent;
use erly_node_tokio::{MailboxEvent, Node, NodeError};

/// Feed one [`MailboxEvent`] from the host's async mailbox into the host.
///
/// The tokio node delivers inbound `'$gen_call'` messages as structured
/// [`MailboxEvent::GenCall`] variants (mirroring `erly-node-blocking`), so
/// this bridge lifts the event to [`SubstrateEvent`] via the
/// `From<MailboxEvent>` impl in `erly-node-tokio::substrate_event` and
/// dispatches to [`FileHost::handle_event`].
///
/// Non-gen_call events are silently ignored by the host.
///
/// # Errors
///
/// Returns `FileHostError::Substrate(e)` only if the underlying
/// `reply_gen_call` substrate operation fails.
///
/// [`NodeSubstrateGuard`]: erly_node_tokio::NodeSubstrateGuard
pub async fn handle_mailbox_event(
    host: &mut FileHost,
    node: &Node,
    event: MailboxEvent,
) -> Result<(), FileHostError<NodeError>> {
    let mut sub = node.substrate().await;
    host.handle_event(&mut sub, SubstrateEvent::from(event))
}
