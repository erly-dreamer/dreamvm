//! [`IoHost`]: the async group-leader io_protocol host.

use rizer_etf::Term;
use rizer_node_tokio::{AsyncMailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node};
use rizer_symbols::{Atom, Pid, Ref};

use crate::error::IoHostError;
use crate::protocol::{IoEnvelope, IoRequest, try_decode_envelope};

/// Consumer-supplied async sink for decoded io_protocol requests.
///
/// The host calls [`IoSink::handle`] for each recognised io request before
/// sending the `{io_reply, MRef, ok}` acknowledgement back to the sender.
pub trait IoSink: Send {
    /// Handle one decoded io request.
    ///
    /// The host always replies `ok` regardless. This is a synchronous call
    /// on the host's task context; do not perform slow blocking I/O here.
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
/// Outbound reply: `{io_reply, MRef, ok}`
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
/// ```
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
    /// Create an `IoHost` and register it as `group_leader` on the node.
    ///
    /// Allocates a local pid, subscribes an async mailbox, and registers the
    /// pid under the `group_leader` atom. Returns `Err(AlreadyRegistered)` if
    /// the name is already taken.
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
    /// Decodes the request, calls the sink, and sends `{io_reply, MRef, ok}`
    /// back to the sender.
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
        self.sink.handle(&env.request);
        self.send_io_reply(node, &env.from, &env.mref).await?;
        Ok(())
    }

    async fn send_io_reply(
        &mut self,
        node: &Node,
        from: &Pid,
        mref: &Ref,
    ) -> Result<(), IoHostError> {
        let io_reply_atom = Atom::from_utf8(b"io_reply").expect("static atom");
        let ok_atom = Atom::from_utf8(b"ok").expect("static atom");
        let reply = Term::Tuple(vec![
            Term::Atom(io_reply_atom),
            Term::Reference(mref.clone()),
            Term::Atom(ok_atom),
        ]);

        let target = if from.node().as_str() == node.name().as_str() {
            rizer_node_tokio::SendTarget::LocalPid(from.clone())
        } else {
            rizer_node_tokio::SendTarget::RemotePid(from.clone())
        };
        node.send(target, reply).await?;
        Ok(())
    }
}

fn group_leader_atom() -> Atom {
    Atom::from_utf8(b"group_leader").expect("static atom")
}
