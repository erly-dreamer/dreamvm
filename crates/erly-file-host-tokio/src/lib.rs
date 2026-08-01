//! Serve BEAM `file` / `prim_file` requests from a tokio-driven Rust node.
//!
//! This crate wires [`erly_file_host_core::FileHost`] into the
//! [`erly_node_tokio::Node`] drive loop. It re-exports the core host types,
//! exposes a concrete [`FileHost`] wrapper pinned to the tokio async mailbox,
//! and provides an async [`handle_mailbox_event`] helper that offloads
//! filesystem work without holding the node substrate lock.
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
//! the tokio binding: a concrete [`FileHost`] wrapper around the
//! `FileHost<AsyncMailbox>` core and the
//! `handle_mailbox_event` adapter that the drive loop calls once per drained
//! mailbox event.
//!
//! ## Main entry points
//!
//! - [`FileHost`] - the host handle, pinned to the tokio async mailbox.
//!   Construct via [`FileHost::with_substrate`] inside a substrate guard;
//!   drive it by feeding drained events to [`handle_mailbox_event`].
//! - [`handle_mailbox_event`] - async helper that lifts one [`MailboxEvent`]
//!   into a substrate event, runs synchronous filesystem work on Tokio's
//!   blocking pool, then briefly acquires the substrate to reply.
//! - [`FileHostConfig`] / [`FileRoot`] - re-exported from
//!   [`erly_file_host_core`]; `FileHostConfig::default()` is read-only.
//! - [`TokioFileHostError`] - drive error distinguishing core/substrate
//!   failures from blocking-task failures.
//! - [`FileHostError`] - re-exported core construction error.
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
//! Tokio. Filesystem calls run through `spawn_blocking`; the node substrate
//! lock is acquired only after they finish. Each host owns at most one
//! filesystem task, preserving `file_server_2` mailbox order. Cancelling a
//! call leaves that task in the host so the next drive call finishes it first.
//!
//! Limitations: this bridge drives only the `file_server_2` mailbox. Request
//! decoding, filesystem sandboxing, POSIX error mapping, and the streaming
//! device state machine all live in [`erly_file_host_core`]. Streaming
//! `file:open` device driving is not yet available through this public
//! wrapper. Callers that need it today must compose
//! [`erly_file_host_core::FileHost`] directly; adding an async device drive
//! path here is a documented follow-on.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_file_host_core::{FileHostConfig, FileHostError, FileRoot, Term};

use erly_file_host_core::CompletedFileEvent;
use erly_node_substrate::SubstrateEvent;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `GenCallEnvelope`, `LinkTarget`, `SendTarget`,
// `SpawnOptions`, `SpawnResponse`, `TimerError`, `Atom`,
// `MonitorTarget` and `Ref`.
pub use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse, TimerError,
};
pub use erly_node_tokio::{AsyncMailbox, MailboxEvent, Node, NodeError};
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
use tokio::task::JoinHandle;

/// A `file_server_2` host bound to the tokio node.
///
/// The wrapper owns the substrate-generic core host plus at most one blocking
/// filesystem task. Keeping that task in the host preserves the registered
/// file server's mailbox order even if a caller cancels
/// [`handle_mailbox_event`]: the next call finishes the earlier request before
/// starting another.
pub struct FileHost {
    core: erly_file_host_core::FileHost<AsyncMailbox>,
    running: Option<JoinHandle<CompletedFileEvent>>,
    ready: Option<CompletedFileEvent>,
}

impl FileHost {
    /// Construct and register a tokio file host as `file_server_2`.
    ///
    /// # Errors
    ///
    /// Returns [`FileHostError::Substrate`] when the substrate cannot spawn
    /// and register the host process.
    pub fn with_substrate<S: NodeSubstrate<Mailbox = AsyncMailbox>>(
        substrate: &mut S,
        root: FileRoot,
        config: FileHostConfig,
    ) -> Result<Self, FileHostError<S::Error>> {
        Ok(Self {
            core: erly_file_host_core::FileHost::with_substrate(substrate, root, config)?,
            running: None,
            ready: None,
        })
    }

    /// The registered `file_server_2` process identity.
    pub fn pid(&self) -> &Pid {
        self.core.pid()
    }

    /// The async mailbox drained by the caller's drive loop.
    pub fn mailbox(&mut self) -> &mut AsyncMailbox {
        self.core.mailbox()
    }
}

/// Errors from Tokio file-host event handling.
#[derive(Debug, thiserror::Error)]
pub enum TokioFileHostError {
    /// The substrate-generic host failed during completion or reply.
    #[error(transparent)]
    Host(#[from] FileHostError<NodeError>),
    /// Tokio could not complete the blocking filesystem task.
    #[error("file-host blocking task failed: {0}")]
    BlockingTask(#[from] tokio::task::JoinError),
}

/// Feed one [`MailboxEvent`] drained from the host's async mailbox into the host.
///
/// The tokio node delivers inbound `'$gen_call'` messages as structured
/// [`MailboxEvent::GenCall`] values, so this helper lifts each event into a
/// [`SubstrateEvent`] (via the `From<MailboxEvent>` impl in
/// `erly-node-tokio`) and dispatches it through the host.
///
/// Non-gen_call events are silently ignored by the host, matching OTP's
/// `gen_server` default clause.
///
/// # Errors
///
/// Returns [`TokioFileHostError::Host`] when a substrate operation fails and
/// [`TokioFileHostError::BlockingTask`] when Tokio cannot complete the
/// filesystem worker. Filesystem errors are encoded as `{error, PosixAtom}`
/// reply terms.
///
/// # Cancellation
///
/// Dropping this future does not cancel an already-started filesystem
/// operation. The host retains it and the next call completes that request
/// before starting another, preserving `file_server_2` mailbox order.
pub async fn handle_mailbox_event(
    host: &mut FileHost,
    node: &Node,
    event: MailboxEvent,
) -> Result<(), TokioFileHostError> {
    finish_in_flight(host, node).await?;

    let Some(prepared) = host.core.prepare_event(SubstrateEvent::from(event)) else {
        return Ok(());
    };
    debug_assert!(host.running.is_none() && host.ready.is_none());
    host.running = Some(tokio::task::spawn_blocking(move || prepared.execute()));
    finish_in_flight(host, node).await
}

async fn finish_in_flight(host: &mut FileHost, node: &Node) -> Result<(), TokioFileHostError> {
    if let Some(task) = host.running.as_mut() {
        let completed = match task.await {
            Ok(completed) => completed,
            Err(error) => {
                host.running = None;
                return Err(error.into());
            }
        };
        host.running = None;
        host.ready = Some(completed);
    }

    if host.ready.is_some() {
        // Acquire only after the blocking task is complete. If this future is
        // cancelled while waiting for the lock, the Ready value remains owned
        // by the host for the next call.
        let mut substrate = node.substrate().await;
        let Some(completed) = host.ready.take() else {
            unreachable!("in-flight state was checked immediately before take");
        };
        host.core.complete_event(&mut substrate, completed)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::future::Future;
    use std::io::Write as _;
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::process::Command;
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread;
    use std::time::Duration;

    use erly_etf::Term;
    use erly_node_substrate::GenCallEnvelope;
    use erly_node_tokio::{MailboxOverflowPolicy, NodeConfig, NodeMode};
    use erly_symbols::{Atom, NodeName};
    use tempfile::TempDir;

    use super::*;

    struct NoopWake;

    impl Wake for NoopWake {
        fn wake(self: Arc<Self>) {}
    }

    fn node_config() -> NodeConfig {
        NodeConfig {
            name: NodeName::parse("filehost_cancel_test@127.0.0.1").expect("valid name"),
            cookie: "test_cookie".to_string(),
            mode: NodeMode::Hidden,
            bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
            creation: 1,
            epmd_address: SocketAddr::from(([127, 0, 0, 1], 4369)),
            mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
            net_ticktime: Duration::from_secs(60),
            outbound_queue_capacity: 64,
            spawn_defer_timeout: None,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_retains_blocking_request_until_next_drive() {
        let node = Node::start_no_epmd(node_config()).await.expect("node");
        let dir = TempDir::new().expect("tempdir");
        let fifo = dir.path().join("cancelled");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("run mkfifo")
                .success(),
            "mkfifo succeeds"
        );

        let mut host = {
            let mut substrate = node.substrate().await;
            FileHost::with_substrate(
                &mut substrate,
                FileRoot::new(dir.path().to_path_buf()),
                FileHostConfig::default(),
            )
            .expect("host")
        };
        let from = node.local_pid().await;
        let tag = node.local_ref().await;
        let request = Term::Tuple(vec![
            Term::Atom(Atom::known("read_file")),
            Term::Binary(b"cancelled".to_vec()),
        ]);
        let envelope = GenCallEnvelope::try_from_term(&Term::Tuple(vec![
            Term::Atom(Atom::known("$gen_call")),
            Term::Tuple(vec![Term::Pid(from), Term::Reference(tag)]),
            request,
        ]))
        .expect("gen call");

        let mut future = Box::pin(handle_mailbox_event(
            &mut host,
            &node,
            MailboxEvent::GenCall { envelope },
        ));
        let waker = Waker::from(Arc::new(NoopWake));
        let mut context = Context::from_waker(&waker);
        assert!(matches!(
            Pin::as_mut(&mut future).poll(&mut context),
            Poll::Pending
        ));
        drop(future);
        assert!(
            host.running.is_some() || host.ready.is_some(),
            "dropping the future must leave the blocking request owned by the host"
        );

        let writer = thread::spawn(move || {
            let mut fifo = std::fs::OpenOptions::new()
                .write(true)
                .open(fifo)
                .expect("open FIFO writer");
            fifo.write_all(b"done").expect("write FIFO");
        });
        handle_mailbox_event(
            &mut host,
            &node,
            MailboxEvent::Message(Term::Atom(Atom::known("ignored"))),
        )
        .await
        .expect("next drive completes prior request");
        assert!(host.running.is_none() && host.ready.is_none());
        writer.join().expect("writer exits");
    }
}
