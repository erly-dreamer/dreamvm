//! Serve BEAM `file` / `prim_file` requests from a tokio-driven Rust node.
//!
//! This crate wires [`erly_file_host_core::FileHost`] into the
//! [`erly_node_tokio::Node`] drive loop. It re-exports the core host types,
//! exposes a concrete [`FileHost`] alias pinned to the tokio async mailbox,
//! and provides an async [`handle_mailbox_event`] helper that turns a drained
//! [`MailboxEvent`] into the substrate event the host understands.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_file_host_tokio::{
//!     FileHost, FileHostConfig, FileRoot, handle_mailbox_event,
//! };
//! use erly_node_tokio::Node;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let node = Node::new(erly_node_tokio::NodeConfig::default())?;
//!
//! let root = FileRoot::new("/srv/beam".into());
//! let mut host = {
//!     let mut sub = node.substrate().await;
//!     FileHost::with_substrate(&mut sub, root, FileHostConfig::default())?
//! };
//!
//! while let Ok(event) = host.mailbox().recv().await {
//!     handle_mailbox_event(&mut host, &node, event).await?;
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! OTP's `file` module is fronted by a `file_server_2` process that answers
//! `{io_request, Sender, ReplyAs, Request}` messages with
//! `{io_reply, ReplyAs, Result}`. [`erly_file_host_core`] implements the
//! server side of that exchange against a sandboxed local filesystem root,
//! generic over a [`erly_node_substrate::NodeSubstrate`]. This crate supplies
//! the tokio binding: a concrete `FileHost<AsyncMailbox>` alias and the
//! `handle_mailbox_event` adapter that the drive loop calls once per drained
//! mailbox event.
//!
//! ## Main entry points
//!
//! - [`FileHost`] - the host handle, pinned to the tokio async mailbox.
//!   Construct via [`FileHost::with_substrate`] inside a substrate guard;
//!   drive it by feeding drained events to [`handle_mailbox_event`].
//! - [`handle_mailbox_event`] - async helper that lifts one [`MailboxEvent`]
//!   into a substrate event and dispatches it to the host.
//! - [`FileHostConfig`] / [`FileRoot`] - re-exported from
//!   [`erly_file_host_core`]; `FileHostConfig::default()` is read-only.
//! - [`FileHostError`] - re-exported typed error.
//!
//! ## Related crates
//!
//! - `erly-file-host-core` - the substrate-generic host this crate drives.
//! - `erly-file-host-blocking` - the blocking sibling, for `!Send`
//!   single-threaded drivers.
//! - `erly-node-tokio` - the tokio node whose mailbox and substrate this
//!   bridge binds to.
//! - `erly-file` - the client-side codec for calling a *remote* BEAM node's
//!   `file` module.
//!
//! ## Runtime stance
//!
//! Tokio. The host runs inside your tokio task; [`handle_mailbox_event`]
//! acquires the node's substrate lock per call and releases it across each
//! `.await`. The public async surface is cancellation-safe: dropping the
//! future leaves the host state consistent.
//!
//! Limitations: this crate is a thin bridge. Request decoding, filesystem
//! sandboxing, and POSIX error mapping all live in [`erly_file_host_core`];
//! see that crate for the full request surface.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_file_host_core::{FileHostConfig, FileHostError, FileRoot};

/// A `file_server_2` host bound to the tokio `Node`'s async mailbox type.
///
/// Concrete alias for `erly_file_host_core::FileHost<erly_node_tokio::AsyncMailbox>`.
/// Use this rather than the generic form; the mailbox type parameter is an
/// internal detail of the substrate layer.
pub type FileHost = erly_file_host_core::FileHost<erly_node_tokio::AsyncMailbox>;

use erly_node_substrate::SubstrateEvent;
use erly_node_tokio::{MailboxEvent, Node, NodeError};

/// Feed one [`MailboxEvent`] drained from the host's async mailbox into the host.
///
/// The tokio node delivers inbound `'$gen_call'` messages as structured
/// [`MailboxEvent::GenCall`] values, so this helper lifts each event into a
/// [`SubstrateEvent`] (via the `From<MailboxEvent>` impl in
/// `erly-node-tokio`) and dispatches it to [`FileHost::handle_event`].
///
/// Non-gen_call events are silently ignored by the host, matching OTP's
/// `gen_server` default clause.
///
/// # Errors
///
/// Returns [`FileHostError::Substrate`] only when the underlying
/// `reply_gen_call` substrate operation fails. Filesystem errors are encoded
/// as `{error, PosixAtom}` reply terms and never lifted into the `Err`
/// variant.
pub async fn handle_mailbox_event(
    host: &mut FileHost,
    node: &Node,
    event: MailboxEvent,
) -> Result<(), FileHostError<NodeError>> {
    let mut sub = node.substrate().await;
    host.handle_event(&mut sub, SubstrateEvent::from(event))
}
