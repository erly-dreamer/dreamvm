//! [`IoHost`]: the async group-leader io_protocol host.

use erly_etf::Term;
use erly_node_tokio::{AsyncMailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node};
use erly_symbols::{Atom, Pid, Ref};

use crate::error::IoHostError;
use crate::protocol::{IoEnvelope, IoRequest, try_decode_envelope};

/// Consumer-supplied async sink for decoded io_protocol requests.
///
/// The host calls [`IoSink::handle`] for each decoded io request before
/// replying to the sender. Unsupported request shapes are still observable by
/// the sink as [`IoRequest::Other`] and receive `{error, request}`.
pub trait IoSink: Send {
    /// Handle one decoded io request.
    ///
    /// This is a synchronous call on the host's task context; do not perform
    /// slow blocking I/O here.
    fn handle(&mut self, req: &IoRequest);
}

/// An async group-leader host that receives io_protocol messages from peer
/// processes.
///
/// `IoHost` registers a local pid as the `group_leader` name on the node.
/// Peer-side processes whose group_leader resolves to our group-leader pid
/// will have their `io:format/2`, `io:put_chars/2`, etc. routed here.
///
/// # Wire protocol
///
/// Inbound: `{io_request, FromPid, MRef, Request}`
/// Outbound reply: `{io_reply, MRef, ok | {error, request}}`
///
/// Reference: `stdlib/src/io.erl:1668-1671`.
///
/// # Drive loop integration
///
/// ```ignore
/// let mut io = IoHost::with_node(&node, MySink).await?;
/// loop {
///     let event = io.mailbox().recv().await.expect("mailbox alive");
///     io.handle_mailbox_event(event, &node).await?;
/// }
/// io.shutdown(&node).await?;
/// ```
///
/// # Teardown
///
/// `Drop` does **not** unregister the `group_leader` name -- async teardown
/// is not possible in `Drop`. Call [`IoHost::shutdown`] explicitly before
/// dropping if the node will be reused or another `IoHost` will be started.
/// A second `with_node` on the same node without a prior `shutdown` returns
/// [`IoHostError::AlreadyRegistered`].
///
/// Layer 8 per `crates/xtask/src/main.rs::layer_map`.
pub struct IoHost<S: IoSink> {
    /// The local pid registered as `group_leader`.
    pub(crate) self_pid: Pid,
    /// The async mailbox for incoming io_request messages.
    pub(crate) mailbox: AsyncMailbox,
    /// The consumer's sink.
    sink: S,
}

impl<S: IoSink> IoHost<S> {
    /// Create an `IoHost`: allocate a local pid, subscribe an async mailbox,
    /// and register the pid under the `group_leader` atom. Returns
    /// `Err(AlreadyRegistered)` if the name is already taken.
    ///
    /// The name registration is a DISCOVERY convenience (so a peer can fetch
    /// the host pid via `{group_leader, ErlyNode}` / `whereis`); it does NOT
    /// route any process's I/O here. OTP resolves I/O through the per-process
    /// `group_leader()` BIF, not a registered name, so the consumer must point
    /// target processes' group leader at [`pid`](Self::pid) on the OTP side
    /// (e.g. `erlang:group_leader/2`). See the crate-level docs for the full
    /// routing contract.
    pub async fn with_node(node: &Node, sink: S) -> Result<Self, IoHostError> {
        let gl_atom = group_leader_atom();
        let (self_pid, mailbox) = node
            .spawn_local(MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            })
            .await;

        node.register_name(gl_atom, self_pid.clone())
            .await
            .map_err(|_| IoHostError::AlreadyRegistered)?;

        Ok(IoHost {
            self_pid,
            mailbox,
            sink,
        })
    }

    /// Unregister the `group_leader` name and tear down the host.
    ///
    /// Unregisters the name that was registered in [`IoHost::with_node`],
    /// allowing a fresh `IoHost` to be started on the same node. This is the
    /// only supported teardown path: `Drop` cannot do async work, so the
    /// name stays registered until this method is called.
    ///
    /// Returns an error only if the underlying `Node::unregister_name` call
    /// fails (e.g. the node has already been shut down and the name was
    /// automatically cleared).
    pub async fn shutdown(self, node: &Node) -> Result<(), IoHostError> {
        let gl_atom = group_leader_atom();
        node.unregister_name(gl_atom).await?;
        Ok(())
    }

    /// Return a reference to the host's async mailbox.
    pub fn mailbox(&mut self) -> &mut AsyncMailbox {
        &mut self.mailbox
    }

    /// Return the group_leader pid.
    pub fn pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Process a single mailbox event asynchronously.
    ///
    /// Handles `MailboxEvent::Message(term)` shaped as `{io_request, ...}`.
    /// Decodes the request, calls the sink, and sends an io reply back to the
    /// sender.
    ///
    /// All other event types are silently ignored.
    pub async fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &Node,
    ) -> Result<(), IoHostError> {
        if let MailboxEvent::Message(term) = event
            && let Some(env) = try_decode_envelope(&term)
        {
            self.dispatch(env, node).await?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    async fn dispatch(&mut self, env: IoEnvelope, node: &Node) -> Result<(), IoHostError> {
        let reply = IoReply::for_request(&env.request);
        self.sink.handle(&env.request);
        self.send_io_reply(node, &env.from, &env.mref, reply)
            .await?;
        Ok(())
    }

    async fn send_io_reply(
        &mut self,
        node: &Node,
        from: &Pid,
        mref: &Ref,
        io_reply: IoReply,
    ) -> Result<(), IoHostError> {
        let io_reply_atom = Atom::from_utf8(b"io_reply").expect("static atom");
        let reply = Term::Tuple(vec![
            Term::Atom(io_reply_atom),
            Term::Reference(mref.clone()),
            io_reply.into_term(),
        ]);

        let target = if from.node().as_str() == node.name().as_str() {
            erly_node_tokio::SendTarget::LocalPid(from.clone())
        } else {
            erly_node_tokio::SendTarget::RemotePid(from.clone())
        };
        node.send(target, reply).await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IoReply {
    Ok,
    ErrorRequest,
}

impl IoReply {
    fn for_request(request: &IoRequest) -> Self {
        if request.is_supported() {
            IoReply::Ok
        } else {
            IoReply::ErrorRequest
        }
    }

    fn into_term(self) -> Term {
        match self {
            IoReply::Ok => Term::Atom(Atom::from_utf8(b"ok").expect("static atom")),
            IoReply::ErrorRequest => Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"error").expect("static atom")),
                Term::Atom(Atom::from_utf8(b"request").expect("static atom")),
            ]),
        }
    }
}

fn group_leader_atom() -> Atom {
    Atom::from_utf8(b"group_leader").expect("static atom")
}
