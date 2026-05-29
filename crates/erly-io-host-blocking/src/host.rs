//! [`IoHost`]: the group-leader io_protocol host.

use erly_etf::Term;
use erly_node_blocking::{Mailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node};
use erly_symbols::{Atom, Pid, Ref};

use crate::error::IoHostError;
use crate::protocol::{IoEnvelope, IoRequest, try_decode_envelope};

/// Consumer-supplied sink for decoded io_protocol requests.
///
/// The host calls [`IoSink::handle`] for each decoded io request before
/// replying to the sender. Unsupported request shapes are still observable by
/// the sink as [`IoRequest::Other`] and receive `{error, request}`.
/// The sink is synchronous; if it blocks, the io reply is delayed.
pub trait IoSink: Send {
    /// Handle one decoded io request.
    ///
    /// Error reporting from the sink is out of scope at v0.1.
    fn handle(&mut self, req: &IoRequest);
}

/// A group-leader host that receives io_protocol messages from peer processes.
///
/// `IoHost` registers a local pid as the `group_leader` name on the node.
/// Peer-side processes whose `group_leader` is set to our node's group-leader
/// pid will have their `io:format/2`, `io:write/2`, etc. routed here.
///
/// # Wire protocol
///
/// Inbound: `{io_request, FromPid, MRef, Request}`
/// Outbound reply: `{io_reply, MRef, ok | {error, request}}`
///
/// Reference: `stdlib/src/io.erl:1668-1671` (`execute_request`).
///
/// # Drive loop integration
///
/// ```ignore
/// let mut io = IoHost::with_node(&mut node, MySink)?;
/// loop {
///     let _ = node.poll(timeout);
///     while let Ok(Some(event)) = io.mailbox().try_recv() {
///         io.handle_mailbox_event(event, &mut node)?;
///     }
/// }
/// ```
///
/// # OTP version compatibility
///
/// The `io_protocol` wire shape has been stable since OTP R12. This host
/// implements the subset used by `io:put_chars/2` and `io:format/2`, which
/// covers the logging-redirect use case (see scope doc).
///
/// Layer 8 per `crates/xtask/src/main.rs::layer_map`.
pub struct IoHost<S: IoSink> {
    /// The local pid registered as `group_leader`.
    pub(crate) self_pid: Pid,
    /// The mailbox for incoming io_request messages.
    pub(crate) mailbox: Mailbox,
    /// The consumer's sink.
    sink: S,
}

impl<S: IoSink> IoHost<S> {
    /// Create an `IoHost`: allocate a local pid, subscribe its mailbox, and
    /// register the pid under the `group_leader` atom. Returns
    /// `Err(AlreadyRegistered)` if the name is already taken.
    ///
    /// The name registration is a DISCOVERY convenience (so a peer can fetch
    /// the host pid via `{group_leader, ErlyNode}` / `whereis`); it does NOT
    /// route any process's I/O here. OTP resolves I/O through the per-process
    /// `group_leader()` BIF, not a registered name, so the consumer must point
    /// target processes' group leader at [`pid`](Self::pid) on the OTP side
    /// (e.g. `erlang:group_leader/2`). See the crate-level docs for the full
    /// routing contract.
    ///
    /// # Parameters
    ///
    /// - `node`: the blocking node to host the group leader in.
    /// - `sink`: the consumer-supplied handler for decoded io requests.
    pub fn with_node(node: &mut Node, sink: S) -> Result<Self, IoHostError> {
        let gl_atom = group_leader_atom();
        let self_pid = node.local_pid();
        let options = MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        };
        let mailbox = node
            .subscribe_with_options(self_pid.clone(), options)
            .expect("fresh pid should not already have a mailbox");

        // Register as `group_leader`. Fails if already taken.
        node.register_name(gl_atom, self_pid.clone())
            .map_err(|_| IoHostError::AlreadyRegistered)?;

        Ok(IoHost {
            self_pid,
            mailbox,
            sink,
        })
    }

    /// Return a reference to the host's mailbox.
    ///
    /// The consumer calls `mailbox().try_recv()` in their drive loop and
    /// passes events to [`IoHost::handle_mailbox_event`].
    pub fn mailbox(&mut self) -> &mut Mailbox {
        &mut self.mailbox
    }

    /// Return the group_leader pid.
    pub fn pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Process a single mailbox event.
    ///
    /// Handles `MailboxEvent::Message(term)` shaped as `{io_request, ...}`.
    /// Decodes the request, calls the sink, and sends an io reply back to the
    /// sender.
    ///
    /// All other event types (monitor, exit, gen_call, etc.) are silently
    /// ignored; they are not expected on a group-leader pid.
    pub fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &mut Node,
    ) -> Result<(), IoHostError> {
        // Non-io_request messages (other MailboxEvent variants) are silently ignored.
        if let MailboxEvent::Message(term) = event
            && let Some(env) = try_decode_envelope(&term)
        {
            self.dispatch(env, node)?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn dispatch(&mut self, env: IoEnvelope, node: &mut Node) -> Result<(), IoHostError> {
        let reply = IoReply::for_request(&env.request);
        self.sink.handle(&env.request);

        self.send_io_reply(node, &env.from, &env.mref, reply)?;
        Ok(())
    }

    /// Send `{io_reply, MRef, Reply}` to `from`.
    ///
    /// Reference: `stdlib/src/io.erl:1671` -- the receiver pattern-matches
    /// `{io_reply, Mref, Reply}`.
    fn send_io_reply(
        &mut self,
        node: &mut Node,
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
            erly_node_blocking::SendTarget::LocalPid(from.clone())
        } else {
            erly_node_blocking::SendTarget::RemotePid(from.clone())
        };
        node.send(target, reply)?;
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
