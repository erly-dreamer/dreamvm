//! Tokio-runtime bridge for `erly-code-host-core`.
//!
//! `erly-code-host-tokio` is a thin convenience layer that wires
//! [`erly_code_host_core::CodeHost`] into the `erly-node-tokio` drive loop.
//! It re-exports the core types you need to operate the host and provides a
//! concrete [`CodeHost`] type alias (hiding the mailbox type parameter) plus
//! an async [`handle_mailbox_event`] helper.
//!
//! ## Asymmetry vs the blocking bridge
//!
//! `erly-node-blocking` decodes inbound `'$gen_call'` wire messages into
//! structured `MailboxEvent::GenCall` variants before they reach the mailbox.
//! **`erly-node-tokio` does NOT**: its [`MailboxEvent`] has no `GenCall`
//! variant; inbound `'$gen_call'` messages arrive as raw
//! [`MailboxEvent::Message`] terms.
//!
//! The bridge therefore inspects each `Message` term:
//!
//! - If it decodes as `{'$gen_call', ...}` via [`decode_gen_call`], it is
//!   forwarded to the core as [`SubstrateEvent::GenCall`].
//! - Otherwise it is forwarded as [`SubstrateEvent::Message`] (the code_call
//!   path) and the core handles or ignores it normally.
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
use erly_node_tokio::{MailboxEvent, Node, NodeError, decode_gen_call};

/// Feed one [`MailboxEvent`] from the host's async mailbox into the host.
///
/// The tokio node delivers all inbound messages -- including `'$gen_call'`
/// envelopes -- as raw [`MailboxEvent::Message`] terms (it has no structured
/// `GenCall` variant, unlike `erly-node-blocking`). This bridge inspects each
/// `Message` term: if it decodes as a `'$gen_call'` via [`decode_gen_call`],
/// it is forwarded to the core as [`SubstrateEvent::GenCall`]; otherwise it is
/// forwarded as [`SubstrateEvent::Message`] (the `code_call` path).
///
/// Non-message events are silently ignored -- the host only acts on messages
/// in its current form.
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
    let MailboxEvent::Message(term) = event else {
        return Ok(None);
    };

    // Check if this is a '$gen_call' before treating it as a code_call.
    let substrate_event = if let Some(envelope) = decode_gen_call(&term) {
        SubstrateEvent::GenCall { envelope }
    } else {
        SubstrateEvent::Message(term)
    };

    let mut sub = node.substrate().await;
    host.handle_event(&mut sub, substrate_event)
}
