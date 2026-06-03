//! [`IoHost`]: the substrate-generic io_protocol group-leader host.
//!
//! Registers `group_leader` on a [`NodeSubstrate`], routes inbound
//! [`SubstrateEvent`] messages for the `{io_request, From, MRef, Request}`
//! plain-message protocol, dispatches recognised requests to the consumer-
//! supplied [`IoSink`], and replies through the substrate. Generic over the
//! mailbox type `M` (ADR 0034). Never bound to a concrete `erly-node`;
//! DREAM consumes this crate directly without pulling in `erly-node-blocking`
//! or `erly-node-tokio`.
//!
//! Reference: `stdlib/src/io.erl:1668-1671` (`execute_request`) and
//! `kernel/src/group.erl` (the group-leader recv loop).

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_symbols::{Atom, Pid, Ref};

use crate::error::IoHostError;
use crate::protocol::{IoEnvelope, IoRequest, try_decode_envelope};

// ---------------------------------------------------------------------------
// IoSink
// ---------------------------------------------------------------------------

/// Consumer-supplied sink for decoded io_protocol requests.
///
/// The host calls [`IoSink::handle`] for each decoded io request before
/// replying to the sender. Unsupported request shapes are still observable by
/// the sink as [`IoRequest::Other`] and receive `{error, request}`.
/// The sink is synchronous; if it blocks, the io reply is delayed.
///
/// # Tokio runtime note
///
/// On an async runtime, `handle` runs on the calling task; a blocking sink
/// starves other tasks on that executor thread, not just this host -- keep
/// it non-blocking.
pub trait IoSink: Send {
    /// Handle one decoded io request.
    ///
    /// Error reporting from the sink is out of scope at v0.1.
    fn handle(&mut self, req: &IoRequest);
}

// ---------------------------------------------------------------------------
// IoHost
// ---------------------------------------------------------------------------

/// Convenience alias: the substrate-error-flavoured `IoHostError` for `S`.
type SubErr<S> = IoHostError<<S as NodeSubstrate>::Error>;

/// A substrate-generic group-leader host that receives io_protocol messages
/// from peer processes.
///
/// `IoHost` registers a local pid as the `group_leader` name on the node.
/// Peer-side processes whose `group_leader()` BIF field is set to our
/// group-leader pid will have their `io:format/2`, `io:write/2`, etc. routed
/// here.
///
/// # Wire protocol
///
/// Inbound: `{io_request, FromPid, MRef, Request}` -- a plain `!` message.
/// This is NOT a `'$gen_call'` message; the tokio bridge does NOT need
/// `decode_gen_call`. Any `SubstrateEvent::Message` is matched against the
/// `io_request` shape; all other shapes (including `SubstrateEvent::GenCall`)
/// are silently ignored.
///
/// Outbound reply: `{io_reply, MRef, ok | {error, request}}`
///
/// Reference: `stdlib/src/io.erl:1668-1671` (`execute_request`).
///
/// # Why parameterized by the mailbox type `M`, not the substrate `S`
///
/// The host owns a spawned pid and must hold that pid's mailbox to receive
/// inbound events. The natural shape would be `IoHost<S: NodeSubstrate>`
/// storing `S::Mailbox` -- but that breaks the tokio runtime:
/// `erly-node-tokio` implements `NodeSubstrate` on a **transient**
/// `NodeSubstrateGuard<'a>` (a lock guard re-acquired per drive iteration),
/// so `IoHost<NodeSubstrateGuard<'a>>` would be bound to a single lock
/// acquisition's lifetime and could never persist. Parameterizing by the
/// mailbox type `M` (which carries no lifetime: `Mailbox` for blocking,
/// `AsyncMailbox` for tokio, `()` for a foreign stub) keeps the host
/// long-lived while the substrate-touching methods stay generic over any
/// `S: NodeSubstrate<Mailbox = M>` acquired transiently at call time. This is
/// the pattern every mailbox-owning substrate-generic host must use; see
/// `erly_code_host_core::CodeHost`'s doc comment for the canonical
/// explanation (that crate is not a dependency; see the code-host-core scope
/// doc).
///
/// Layer 8 per `crates/xtask/src/main.rs::layer_map`.
pub struct IoHost<M, S: IoSink> {
    /// The local pid registered as `group_leader`.
    pub(crate) self_pid: Pid,
    /// The mailbox owned by the host's self pid.
    pub(crate) mailbox: M,
    /// The consumer's sink.
    sink: S,
}

impl<M, S: IoSink> IoHost<M, S> {
    /// Create an `IoHost`: allocate a local pid, subscribe its mailbox, and
    /// register the pid under the `group_leader` atom. Returns
    /// `Err(AlreadyRegistered)` if the name is already taken.
    ///
    /// The name registration is a DISCOVERY convenience (so a peer can fetch
    /// the host pid via `{group_leader, ErlyNode}` / `whereis`); it does NOT
    /// route any process's I/O here. OTP resolves I/O through the per-process
    /// `group_leader()` BIF, not a registered name, so the consumer must point
    /// target processes' group leader at [`pid`](Self::pid) on the OTP side
    /// (e.g. `erlang:group_leader/2`).
    ///
    /// Generic over any `S: NodeSubstrate` whose `Mailbox` is this host's `M`,
    /// so the returned host outlives the (possibly transient) substrate borrow.
    ///
    /// # Errors
    ///
    /// Returns [`IoHostError::AlreadyRegistered`] if `group_leader` is already
    /// registered. Returns [`IoHostError::Substrate`] if the underlying
    /// `spawn_local` fails (e.g. process table exhausted).
    pub fn with_substrate<Sub: NodeSubstrate<Mailbox = M>>(
        substrate: &mut Sub,
        sink: S,
    ) -> Result<Self, SubErr<Sub>> {
        let options = SpawnOptions { trap_exit: false };
        let (self_pid, mailbox) = substrate
            .spawn_local(options)
            .map_err(IoHostError::Substrate)?;

        // Register as `group_leader`. Fails if the name is already taken.
        substrate
            .register(group_leader_atom(), self_pid.clone())
            .map_err(|_| IoHostError::AlreadyRegistered)?;

        Ok(IoHost {
            self_pid,
            mailbox,
            sink,
        })
    }

    /// Unregister the `group_leader` name and tear down the host.
    ///
    /// Allows a fresh `IoHost` to be started on the same substrate. This is
    /// the only supported teardown path for runtimes where `Drop` cannot do
    /// async work (the tokio runtime). Callers that drop the host without
    /// calling `shutdown` will leave the `group_leader` name registered.
    ///
    /// Returns [`IoHostError::Substrate`] only if the underlying
    /// `unregister` call fails (e.g. the substrate has already cleaned up the
    /// name -- typically on node shutdown).
    pub fn shutdown<Sub: NodeSubstrate<Mailbox = M>>(
        self,
        substrate: &mut Sub,
    ) -> Result<(), SubErr<Sub>> {
        substrate
            .unregister(group_leader_atom())
            .map_err(IoHostError::Substrate)
    }

    /// Return the group_leader pid.
    pub fn pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Return a mutable reference to the host's mailbox handle.
    ///
    /// A real driver reads this to produce [`SubstrateEvent`]s; a stub test
    /// driver feeds synthetic events directly via
    /// [`handle_event`](Self::handle_event).
    pub fn mailbox(&mut self) -> &mut M {
        &mut self.mailbox
    }

    /// Handle one substrate-fed event.
    ///
    /// Dispatches:
    ///
    /// - [`SubstrateEvent::Message`] containing `{io_request, From, MRef, Request}`:
    ///   decodes the request, calls the sink, and sends an io reply back to
    ///   the sender.
    /// - All other event types are silently ignored; they are not expected on
    ///   a group-leader pid.
    ///
    /// Returns `Ok(())` for all silently-ignored event types (unknown message
    /// shapes, non-Message events). Returns `Err(IoHostError::Substrate)` only
    /// if an outbound send fails.
    pub fn handle_event<Sub: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut Sub,
        event: SubstrateEvent,
    ) -> Result<(), SubErr<Sub>> {
        if let SubstrateEvent::Message(term) = event
            && let Some(env) = try_decode_envelope(&term)
        {
            self.dispatch(substrate, env)?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn dispatch<Sub: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut Sub,
        env: IoEnvelope,
    ) -> Result<(), SubErr<Sub>> {
        let reply = match &env.request {
            // Batch: iterate sub-requests sequentially. Call sink.handle for
            // each sub-request individually and stop at the first failure.
            // This mirrors OTP's putc_requests/4 short-circuit at
            // group.erl:669-678: a failure for any sub-request aborts the
            // batch and the sink never observes subsequent sub-requests.
            IoRequest::Requests { requests } => {
                let mut batch_reply = IoReply::Ok;
                for sub in requests {
                    let sub_reply = IoReply::for_request(sub);
                    self.sink.handle(sub);
                    if sub_reply != IoReply::Ok {
                        batch_reply = sub_reply;
                        break;
                    }
                }
                batch_reply
            }
            req => {
                let reply = IoReply::for_request(req);
                self.sink.handle(req);
                reply
            }
        };
        self.send_io_reply(substrate, &env.from, &env.mref, reply)?;
        Ok(())
    }

    /// Send `{io_reply, MRef, Reply}` to `from`.
    ///
    /// Reference: `stdlib/src/io.erl:1671` -- the receiver pattern-matches
    /// `{io_reply, Mref, Reply}`.
    fn send_io_reply<Sub: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut Sub,
        from: &Pid,
        mref: &Ref,
        io_reply: IoReply,
    ) -> Result<(), SubErr<Sub>> {
        let io_reply_atom = Atom::from_utf8(b"io_reply").expect("static atom");
        let reply = Term::Tuple(vec![
            Term::Atom(io_reply_atom),
            Term::Reference(mref.clone()),
            io_reply.into_term(),
        ]);

        let target = if substrate.is_local_pid(from) {
            erly_node_substrate::SendTarget::LocalPid(from.clone())
        } else {
            erly_node_substrate::SendTarget::RemotePid(from.clone())
        };
        substrate
            .send(target, reply)
            .map_err(IoHostError::Substrate)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Internal reply enum
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum IoReply {
    Ok,
    /// `{error, request}` -- unrecognized request shape.
    ErrorRequest,
    /// `{error, Reason}` -- OTP-faithful error reason for put_chars failures:
    /// - chardata decode failure: `{put_chars, Enc, Chars}`
    /// - MFA render failure: function atom (e.g. `format`, `write`)
    ErrorTerm(Term),
}

impl IoReply {
    fn for_request(request: &IoRequest) -> Self {
        match request {
            IoRequest::PutChars { .. } => IoReply::Ok,
            IoRequest::PutCharsFailed { error_reason } => IoReply::ErrorTerm(error_reason.clone()),
            IoRequest::Requests { requests } => {
                // All-ok check: used only for top-level Requests that bypass
                // the sequential dispatch path (should not occur at runtime --
                // dispatch handles Requests specially -- but is used in
                // is_supported for nested batch detection).
                if requests.iter().all(IoRequest::is_supported) {
                    IoReply::Ok
                } else {
                    IoReply::ErrorRequest
                }
            }
            IoRequest::Other(_) => IoReply::ErrorRequest,
        }
    }

    fn into_term(self) -> Term {
        let error_atom = || Atom::from_utf8(b"error").expect("static atom");
        match self {
            IoReply::Ok => Term::Atom(Atom::from_utf8(b"ok").expect("static atom")),
            IoReply::ErrorRequest => Term::Tuple(vec![
                Term::Atom(error_atom()),
                Term::Atom(Atom::from_utf8(b"request").expect("static atom")),
            ]),
            IoReply::ErrorTerm(reason) => Term::Tuple(vec![Term::Atom(error_atom()), reason]),
        }
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn group_leader_atom() -> Atom {
    Atom::from_utf8(b"group_leader").expect("static atom")
}
