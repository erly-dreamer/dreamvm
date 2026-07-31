//! Intercept peer processes' `io` output on a tokio-driven Rust node and route
//! it to a caller-supplied sink.
//!
//! This crate wires [`erly_io_host_core::IoHost`] into the
//! [`erly_node_tokio::Node`] drive loop. It re-exports the core host types,
//! exposes a concrete [`IoHost`] alias pinned to the tokio async mailbox, and
//! provides an async [`handle_mailbox_event`] helper that turns a drained
//! [`MailboxEvent`] into the substrate event the host understands.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_io_host_tokio::{IoHost, IoRequest, IoSink, handle_mailbox_event};
//! use erly_node_tokio::{Node, NodeConfig};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! struct StderrSink;
//! impl IoSink for StderrSink {
//!     fn handle(&mut self, req: &IoRequest) {
//!         if let IoRequest::PutChars { text, .. } = req {
//!             eprint!("{text}");
//!         }
//!     }
//! }
//!
//! let node = Node::new(NodeConfig::default())?;
//! let mut io = {
//!     let mut sub = node.substrate().await;
//!     IoHost::with_substrate(&mut sub, StderrSink)?
//! };
//!
//! while let Ok(event) = io.mailbox().recv().await {
//!     handle_mailbox_event(&mut io, &node, event).await?;
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! [`erly_io_host_core`] implements the io_protocol group-leader state machine
//! and explains the BEAM `io` / group-leader concept the host serves. This
//! bridge exists because the drive loop that pumps events into the host has a
//! runtime shape: asynchronous under tokio, blocking in the sibling crate.
//! Such runtime-specific glue cannot live in the runtime-neutral core, so the
//! bridge re-exports the core's public types and supplies the one adapter
//! function that turns a tokio [`MailboxEvent`] into the substrate event the
//! core consumes.
//!
//! ## Main entry points
//!
//! - [`IoHost`] - the host handle bound to the tokio `Node`'s async mailbox,
//!   generic over your [`IoSink`] impl `S`. Construct via
//!   [`IoHost::with_substrate`] inside a substrate guard; drive it by feeding
//!   drained events to [`handle_mailbox_event`].
//! - [`handle_mailbox_event`] - async helper that lifts one [`MailboxEvent`]
//!   into a substrate event and dispatches it to the host.
//! - [`IoRequest`], [`IoSink`], [`IoHostError`] - re-exported from
//!   [`erly_io_host_core`].
//!
//! ## Related crates
//!
//! - `erly-io-host-core` - the substrate-generic io_protocol group-leader host
//!   this bridge drives.
//! - `erly-io-host-blocking` - the blocking sibling, for `!Send`
//!   single-threaded drivers.
//! - `erly-node-tokio` - the tokio node whose mailbox and substrate this
//!   bridge binds to.
//!
//! ## Runtime stance
//!
//! Tokio. The host runs inside your tokio task; [`handle_mailbox_event`]
//! acquires the node's substrate lock per call and releases it across each
//! `.await`. The public async surface is cancellation-safe: dropping the
//! future leaves the host state consistent.
//!
//! Limitations: this crate is a thin bridge. Request decoding, the [`IoSink`]
//! contract, and reply shaping all live in [`erly_io_host_core`]; see that
//! crate for the full request surface. Teardown is manual: [`IoHost::shutdown`]
//! must be called explicitly before the host is dropped if the node will be
//! reused or another host will bind the `group_leader` name, because `Drop`
//! cannot perform the async unregister.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_io_host_core::{IoHostError, IoRequest, IoSink};

use erly_node_substrate::SubstrateEvent;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_node_tokio::{AsyncMailbox, MailboxEvent, Node, NodeError};

/// An io_protocol group-leader host bound to the tokio `Node`'s async mailbox
/// type.
///
/// Concrete alias for `erly_io_host_core::IoHost<erly_node_tokio::AsyncMailbox, S>`.
/// Use this rather than the generic form; the mailbox type parameter is an
/// internal detail of the substrate layer.
pub type IoHost<S> = erly_io_host_core::IoHost<erly_node_tokio::AsyncMailbox, S>;

/// Feed one [`MailboxEvent`] drained from the host's async mailbox into the host.
///
/// Lifts the event into a [`SubstrateEvent`] (via the
/// `From<MailboxEvent>` impl in `erly-node-tokio`) and dispatches it to
/// [`IoHost::handle_event`]. Only `Message({io_request, ...})` events drive
/// any work; all other variants (`Cast`, `Exit`, `MonitorDown`, `GenCall`,
/// `SysCall`) are silently ignored and return `Ok(())` without acquiring the
/// node substrate lock, so they do not contend the central mutex.
///
/// The io_protocol is carried by plain `!` messages rather than
/// `'$gen_call'`, so no gen_call decoding is needed.
///
/// # Errors
///
/// Returns [`IoHostError::Substrate`] only if an outbound `send` fails.
pub async fn handle_mailbox_event<S: IoSink>(
    host: &mut IoHost<S>,
    node: &Node,
    event: MailboxEvent,
) -> Result<(), IoHostError<NodeError>> {
    let event = SubstrateEvent::from(event);
    // `IoHost::handle_event` acts on exactly `Message` and returns `Ok(())`
    // for the rest without touching the substrate, so filtering here is
    // behaviour-preserving and keeps ignored events off the lock. A
    // `{io_request, ...}` is a 4-tuple, so the `From` impl's `'$gen_cast'`
    // pre-decode never diverts one into `Cast`.
    if !matches!(event, SubstrateEvent::Message(_)) {
        return Ok(());
    }
    let mut sub = node.substrate().await;
    host.handle_event(&mut sub, event)
}
