//! Answer `code:get_object_code/1` and `code:all_loaded/0` queries from
//! peer BEAM nodes against a Rust-supplied module table, from a
//! tokio-driven Rust node.
//!
//! This crate wires [`erly_code_host_core::CodeHost`] into the
//! [`erly_node_tokio::Node`] drive loop. It re-exports the core host types,
//! exposes a concrete [`CodeHost`] alias pinned to the tokio async mailbox,
//! and provides an async [`handle_mailbox_event`] helper that turns a drained
//! [`MailboxEvent`] into the substrate event the host understands.
//!
//! ## Quick start
//!
//! Construct the host over a tokio [`Node`] with a substrate guard, then drain
//! mailbox events from your task and feed each one through
//! [`handle_mailbox_event`].
//!
//! ```no_run
//! use erly_code_host_tokio::{CodeHost, ModuleEntry, handle_mailbox_event};
//! use erly_node_tokio::{Node, NodeConfig};
//! use erly_symbols::Atom;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let node = Node::new(NodeConfig::default())?;
//!
//! let modules = vec![ModuleEntry {
//!     module: Atom::known("mymod"),
//!     object_code: b"BEAM".to_vec(),
//!     source_path: "/srv/beam/mymod.beam".into(),
//! }];
//! let mut host = {
//!     let mut sub = node.substrate().await;
//!     CodeHost::with_substrate(&mut sub, modules)?
//! };
//!
//! while let Ok(event) = host.mailbox().recv().await {
//!     let _ = handle_mailbox_event(&mut host, &node, event).await?;
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! [`erly_code_host_core`] implements the `code_server` state machine and
//! explains the BEAM code-loading concept this host serves. This bridge
//! exists because the drive loop that pumps events into the host has a
//! runtime shape: asynchronous here under tokio, blocking in the
//! `-blocking` sibling. Runtime-specific glue cannot live in the runtime-
//! neutral core, so this crate re-exports the core's public types and
//! supplies the one adapter function that turns a tokio [`MailboxEvent`]
//! into the substrate-neutral event the core consumes.
//!
//! ## Main entry points
//!
//! - [`CodeHost`] - the host handle, pinned to the tokio async mailbox.
//!   Construct via [`CodeHost::with_substrate`] inside a substrate guard;
//!   drive it by feeding drained events to [`handle_mailbox_event`].
//! - [`handle_mailbox_event`] - async helper that lifts one [`MailboxEvent`]
//!   into a substrate event and dispatches it to the host.
//! - [`ModuleEntry`], [`CodeHostError`], [`CodeHostEvent`] - re-exported from
//!   [`erly_code_host_core`].
//!
//! ## Related crates
//!
//! - `erly-code-host-core` - the substrate-generic `code_server` host this
//!   crate drives.
//! - `erly-code-host-blocking` - the blocking sibling, for `!Send`
//!   single-threaded drivers.
//! - `erly-node-tokio` - the tokio node whose mailbox and substrate this
//!   bridge binds to.
//! - `erly-code` - the client-side codec for querying a *remote* BEAM node's
//!   `code` module.
//!
//! ## Runtime stance
//!
//! Tokio. The host runs inside your tokio task; [`handle_mailbox_event`]
//! acquires the node's substrate lock per call and releases it across each
//! `.await`. The public async surface is cancellation-safe: dropping the
//! future leaves the host state consistent.
//!
//! Limitations: this crate is a thin bridge. Request decoding, the module
//! table, and reply shaping all live in [`erly_code_host_core`]; see that
//! crate for the full request surface.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_code_host_core::{CodeHostError, CodeHostEvent, ModuleEntry};

/// A `code_server` host bound to the tokio `Node`'s async mailbox type.
///
/// Concrete alias for `erly_code_host_core::CodeHost<erly_node_tokio::AsyncMailbox>`.
/// Use this rather than the generic form; the mailbox type parameter is an
/// internal detail of the substrate layer.
pub type CodeHost = erly_code_host_core::CodeHost<erly_node_tokio::AsyncMailbox>;

use erly_node_substrate::SubstrateEvent;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_node_tokio::{AsyncMailbox, MailboxEvent, Node, NodeError};

/// Feed one [`MailboxEvent`] drained from the host's async mailbox into the host.
///
/// The tokio node delivers inbound `'$gen_call'` messages as structured
/// [`MailboxEvent::GenCall`] values, so this helper lifts each event into a
/// [`SubstrateEvent`] (via the `From<MailboxEvent>` impl in `erly-node-tokio`)
/// and dispatches it to [`CodeHost::handle_event`].
///
/// Only `Message({code_call, ...})` and `GenCall` events drive any work; all
/// other events are silently ignored, matching OTP's `gen_server` default
/// clause. This includes `Message(_)` payloads that are not a
/// `{code_call, _, _}` tuple.
///
/// Ignored variants (`Exit`, `MonitorDown`, `Cast`, `SysCall`) return
/// `Ok(None)` without acquiring the node substrate lock, so they do not
/// contend the central mutex. Only `Message` and `GenCall` acquire the lock.
///
/// On success returns `Some(`[`CodeHostEvent::Replied`]`)` when a
/// `{code_call, ...}` message was handled and a reply was sent, and `None`
/// for all other paths (gen_call replies, ignored events, no-reply paths).
///
/// # Errors
///
/// Returns [`CodeHostError::Substrate`] only when a substrate `send` or
/// `reply_gen_call` operation fails.
pub async fn handle_mailbox_event(
    host: &mut CodeHost,
    node: &Node,
    event: MailboxEvent,
) -> Result<Option<CodeHostEvent>, CodeHostError<NodeError>> {
    let event = SubstrateEvent::from(event);
    // `CodeHost::handle_event` acts on exactly these two variants and returns
    // `Ok(None)` for the rest without touching the substrate, so filtering
    // here is behaviour-preserving and keeps ignored events off the lock.
    if !matches!(
        event,
        SubstrateEvent::Message(_) | SubstrateEvent::GenCall { .. }
    ) {
        return Ok(None);
    }
    let mut sub = node.substrate().await;
    host.handle_event(&mut sub, event)
}
