//! The gen_server dispatch surface, reply application, and the blocking driver.
//!
//! The crate is generic over [`NodeSubstrate`](erly_node_substrate::NodeSubstrate)
//! (ADR 0034). Three pieces compose the substrate-neutral surface a foreign
//! driver (DREAM) reuses unchanged:
//!
//! - [`spawn_genserver`] -- run the OTP-faithful `gen_server:init_it/6`
//!   sequence (spawn the named pid, `G::init`, tear down via
//!   [`NodeSubstrate::terminate_local`] on init failure) over the substrate.
//! - [`dispatch_event`] -- map one [`SubstrateEvent`] through the
//!   [`GenServer`] callbacks into an [`Outcome`].
//! - [`apply_outcome`] -- perform the reply I/O an [`Outcome`] carries and
//!   report whether the loop continues.
//!
//! [`run_drive_loop`] is the **concrete blocking convenience driver**: it owns
//! the wait (`Mailbox::recv`) against `erly-node-blocking`'s concrete `Node`,
//! converting each `MailboxEvent` into a `SubstrateEvent` and threading it
//! through `dispatch_event` + `apply_outcome`. A foreign substrate writes its
//! own loop over those two generic functions; only the waiting differs.

use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{Mailbox, MailboxError, Node};
use erly_node_substrate::{
    GenCallEnvelope, GenCallTag, NodeSubstrate, SpawnOptions, SubstrateEvent, SystemMessage,
};
use erly_symbols::{Atom, Pid};

use crate::callback::{CallReply, CastReply, GenServer, InfoReply, SysReply};
use crate::error::GenServerError;

/// How long the drive loop blocks waiting for a mailbox message.
const RECV_TIMEOUT: Duration = Duration::from_millis(10);

fn gen_cast_atom() -> Atom {
    Atom::from_utf8(b"$gen_cast").expect("static atom")
}

/// Attempt to decode a `{'$gen_cast', Msg}` envelope.
fn try_decode_cast(term: &Term) -> Option<Term> {
    let els = match term {
        Term::Tuple(e) if e.len() == 2 => e,
        _ => return None,
    };
    match &els[0] {
        Term::Atom(a) if a == &gen_cast_atom() => {}
        _ => return None,
    }
    Some(els[1].clone())
}

/// Spawn a hosted gen_server process, generic over the substrate.
///
/// Runs the OTP-faithful `gen_server:init_it/6` sequence
/// (gen_server.erl:2249-2272) over any [`NodeSubstrate`]:
///
/// 1. Allocate a fresh local pid and register it under `name` atomically via
///    [`NodeSubstrate::spawn_local_named`], so no peer can race a
///    `gen_server:call` to the name before the mailbox is live.
/// 2. Call `G::init(init_args)` on the current thread. On failure, tear the
///    process down via [`NodeSubstrate::terminate_local`] -- which unregisters
///    the name AND frees the mailbox slot, exactly as OTP's `init_it/6` does --
///    and return [`GenServerError::InitFailed`]. A bare `unregister` would leak
///    one process slot per failed init under a supervisor restart loop.
/// 3. Hand `(mailbox, state, pid)` to `thread_fn` for the consumer to drive.
///
/// # Threading model
///
/// For the concrete-`Node` substrate, `Node` is `!Send` (`Rc<RefCell<...>>`
/// internals), so the reply path ([`run_drive_loop`] -> `reply_gen_call`) runs
/// on the `Node` owner's thread. Two integration patterns:
///
/// **Single-threaded (recommended):** run `Node::poll` and the gen_server in
/// the same loop. Pass `&mut node` to [`run_drive_loop`] directly.
///
/// **Multi-threaded (deferred replies):** the worker enqueues
/// `(envelope, reply_term)` pairs over a channel; the main thread drains it
/// after `Node::poll` and calls `Node::reply_gen_call`. The `GenCallEnvelope`
/// is `Send`, so the worker hands it back to the owning thread rather than
/// replying through a node handle (ADR 0023, as realised by the event model).
///
/// # Returns
///
/// The allocated `Pid` on success (`thread_fn` consumes the mailbox), or
/// [`GenServerError`] -- `Substrate(E)` if pid allocation / name registration
/// fails, or `InitFailed { reason }` if `G::init` returns `Err`.
pub fn spawn_genserver<G: GenServer, S: NodeSubstrate>(
    substrate: &mut S,
    name: Atom,
    init_args: Term,
    thread_fn: impl FnOnce(S::Mailbox, G::State, Pid),
) -> Result<Pid, GenServerError<S::Error>> {
    let options = SpawnOptions { trap_exit: false };
    let (pid, mailbox) = substrate
        .spawn_local_named(name, options)
        .map_err(GenServerError::Substrate)?;

    let state = match G::init(init_args) {
        Ok(s) => s,
        Err(reason) => {
            // OTP's gen_server:init_it/6 unregisters the name AND exits the
            // process on init failure (gen_server.erl:2249-2272), freeing the
            // mailbox. `terminate_local` does both: a bare `unregister` would
            // leave the subscribed mailbox slot leaked in the substrate.
            substrate.terminate_local(&pid);
            return Err(GenServerError::InitFailed { reason });
        }
    };

    thread_fn(mailbox, state, pid.clone());
    Ok(pid)
}

/// Drive a gen_server mailbox loop to completion on a concrete `Node`.
///
/// The **blocking convenience driver**: it owns the wait. Internally it
/// converts each concrete `MailboxEvent` into a [`SubstrateEvent`] and threads
/// it through the substrate-neutral [`dispatch_event`] + [`apply_outcome`]. A
/// foreign substrate (DREAM) writes its own loop over those two generic
/// functions -- producing `SubstrateEvent`s by yielding on its own scheduler
/// rather than blocking on `Mailbox::recv` -- and reuses the gen_server
/// callback model unchanged.
///
/// - `node`: the concrete `Node` used to send gen_call and sys replies. Must
///   be on the same thread as the `Node` owner.
/// - `mailbox`: the hosted pid's mailbox from [`spawn_genserver`].
/// - `state`: the initial state produced by the caller's `G::init`.
///
/// Returns when a `Stop` callback variant fires or the mailbox is killed.
pub fn run_drive_loop<G: GenServer>(node: &mut Node, mailbox: &mut Mailbox, mut state: G::State) {
    loop {
        match mailbox.recv(RECV_TIMEOUT) {
            Err(MailboxError::Killed { reason }) => {
                // OTP's gen_server passes the parent EXIT signal's actual
                // reason verbatim to `terminate` (gen_server.erl:2377-2379:
                // `{'EXIT',Parent,Reason} -> terminate(..., Reason, ...)`).
                // `MailboxError::Killed` carries the real exit reason
                // (`shutdown`, `killed`, or a crash term); forward it rather
                // than synthesising `normal`.
                G::terminate(reason, state);
                return;
            }
            Ok(None) => continue,
            Ok(Some(event)) => {
                let outcome = dispatch_event::<G>(SubstrateEvent::from(event), state);
                match apply_outcome::<G, Node>(node, outcome) {
                    ApplyResult::Continue(next) => state = next,
                    ApplyResult::Stop { reason, state } => {
                        G::terminate(reason, state);
                        return;
                    }
                }
            }
        }
    }
}

/// The outcome of dispatching one [`SubstrateEvent`] through the callbacks.
///
/// Carries the next state and, for reply-bearing variants, the
/// [`GenCallEnvelope`] and reply term [`apply_outcome`] sends back to the
/// caller. The substrate-neutral product of [`dispatch_event`]: a foreign
/// driver inspects it directly or feeds it to [`apply_outcome`].
pub enum Outcome<S> {
    /// Continue with the new state; no reply.
    Continue(S),
    /// Stop the server; `reason` goes to [`GenServer::terminate`].
    Stop {
        /// The exit reason.
        reason: Term,
        /// The final state.
        state: S,
    },
    /// Reply to a `'$gen_call'` and continue.
    Reply {
        /// The envelope to reply to.
        envelope: GenCallEnvelope,
        /// The reply term.
        reply_term: Term,
        /// The next state.
        state: S,
    },
    /// Reply to a `'$gen_call'`, then stop.
    StopWithReply {
        /// The envelope to reply to.
        envelope: GenCallEnvelope,
        /// The reply term.
        reply_term: Term,
        /// The exit reason.
        reason: Term,
        /// The final state.
        state: S,
    },
    /// Reply to a `sys`-protocol call and continue.
    SysReply {
        /// The reconstructed envelope to reply to.
        envelope: GenCallEnvelope,
        /// The reply term.
        reply_term: Term,
        /// The next state.
        state: S,
    },
}

/// The result of applying an [`Outcome`]'s reply I/O.
///
/// [`apply_outcome`] returns this so the driver knows whether to keep looping
/// (`Continue`) or run [`GenServer::terminate`] and exit (`Stop`).
pub enum ApplyResult<S> {
    /// The loop continues with this state.
    Continue(S),
    /// The loop stops; `reason` goes to [`GenServer::terminate`].
    Stop {
        /// The exit reason.
        reason: Term,
        /// The final state to hand to [`GenServer::terminate`].
        state: S,
    },
}

/// Map one driver-fed [`SubstrateEvent`] through the [`GenServer`] callbacks.
///
/// The substrate-neutral heart of the gen_server model: it performs **no** I/O
/// and touches no substrate. It returns an [`Outcome`] the driver applies via
/// [`apply_outcome`]. A foreign driver calls this exactly as
/// [`run_drive_loop`] does.
pub fn dispatch_event<G: GenServer>(event: SubstrateEvent, state: G::State) -> Outcome<G::State> {
    match event {
        SubstrateEvent::GenCall { envelope } => {
            // Clone the envelope before handing ownership to the callback so
            // the reply path retains the reply tag.
            let reply_envelope = envelope.clone();
            match G::handle_call(state, envelope) {
                CallReply::Reply { reply_term, state } => Outcome::Reply {
                    envelope: reply_envelope,
                    reply_term,
                    state,
                },
                CallReply::Defer { envelope: _, state } => {
                    // Consumer holds the envelope; the driver does not reply.
                    Outcome::Continue(state)
                }
                CallReply::Stop {
                    reply_term,
                    reason,
                    state,
                } => Outcome::StopWithReply {
                    envelope: reply_envelope,
                    reply_term,
                    reason,
                    state,
                },
            }
        }

        SubstrateEvent::Message(term) => {
            if let Some(cast_msg) = try_decode_cast(&term) {
                match G::handle_cast(state, cast_msg) {
                    CastReply::Continue { state } => Outcome::Continue(state),
                    CastReply::Stop { reason, state } => Outcome::Stop { reason, state },
                }
            } else {
                handle_info_to_outcome::<G>(state, term)
            }
        }

        SubstrateEvent::SysCall {
            from_pid,
            tag,
            message,
        } => dispatch_sys::<G>(state, from_pid, tag, message),

        // EXIT and MonitorDown are surfaced as handle_info so the callback can
        // react (e.g., a linked child exited; the genserver decides to stop).
        SubstrateEvent::Exit { from, reason } => {
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"EXIT").expect("static")),
                Term::Pid(from),
                reason,
            ]);
            handle_info_to_outcome::<G>(state, msg)
        }
        SubstrateEvent::MonitorDown {
            ref_,
            target,
            reason,
        } => {
            // Surface as the canonical OTP shape
            // `{'DOWN', MonitorRef, Type, Object, Reason}` per
            // `erlang.erl:4546-4560`. `target` is already the `Object`
            // term built at the node layer (`Pid` for pid monitors,
            // `{Name, Node}` for named monitors). Type is always
            // `process` at v0.1 (port / time_offset monitors are not
            // yet wired through).
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"DOWN").expect("static")),
                Term::Reference(ref_),
                Term::Atom(Atom::from_utf8(b"process").expect("static")),
                target,
                reason,
            ]);
            handle_info_to_outcome::<G>(state, msg)
        }
        SubstrateEvent::NodeUp(node_name) => {
            let name_atom =
                Atom::from_utf8(node_name.as_str().as_bytes()).expect("node name is valid UTF-8");
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"nodeup").expect("static")),
                Term::Atom(name_atom),
            ]);
            handle_info_to_outcome::<G>(state, msg)
        }
        SubstrateEvent::NodeDown { node, reason: _ } => {
            let name_atom =
                Atom::from_utf8(node.as_str().as_bytes()).expect("node name is valid UTF-8");
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"nodedown").expect("static")),
                Term::Atom(name_atom),
            ]);
            handle_info_to_outcome::<G>(state, msg)
        }
        // A gen_server is not a spawn host; an inbound SPAWN_REQUEST is the erpc
        // host's concern (the consumer routes it there, not here). A gen_server
        // has no reply path for it, so ignore it rather than synthesising a bogus
        // handle_info message it could not answer.
        SubstrateEvent::SpawnRequest { .. } => Outcome::Continue(state),
    }
}

/// Perform the reply I/O an [`Outcome`] carries and report loop continuation.
///
/// The substrate-neutral reply-application step a foreign driver reuses: on
/// the reply-bearing variants it calls [`NodeSubstrate::reply_gen_call`];
/// otherwise it is a pure state passthrough. Returns [`ApplyResult`] so the
/// driver knows whether to continue or run `terminate` and stop.
///
/// Reply sends are fire-and-forget: a disconnected peer is not fatal, matching
/// OTP `gen:reply`'s best-effort `!`.
pub fn apply_outcome<G: GenServer, S: NodeSubstrate>(
    substrate: &mut S,
    outcome: Outcome<G::State>,
) -> ApplyResult<G::State> {
    match outcome {
        Outcome::Continue(state) => ApplyResult::Continue(state),
        Outcome::Stop { reason, state } => ApplyResult::Stop { reason, state },
        Outcome::Reply {
            envelope,
            reply_term,
            state,
        } => {
            let _ = substrate.reply_gen_call(&envelope, reply_term);
            ApplyResult::Continue(state)
        }
        Outcome::StopWithReply {
            envelope,
            reply_term,
            reason,
            state,
        } => {
            let _ = substrate.reply_gen_call(&envelope, reply_term);
            ApplyResult::Stop { reason, state }
        }
        Outcome::SysReply {
            envelope,
            reply_term,
            state,
        } => {
            // Send the handler's reply term verbatim. sys.erl's
            // `handle_system_msg` forwards `do_cmd`'s per-command reply via
            // `gen:reply(From, Reply)` with NO extra wrapping (sys.erl:830-840).
            // The `{ok, _}` the caller-side `send_system_msg` unwraps
            // (sys.erl:750) is gen:call's own transport envelope, applied by
            // `reply_gen_call`'s `{Tag, reply}` framing -- not an extra wrapper
            // the responder adds. Each sys command carries its own reply shape:
            // `ok` (suspend / resume / {terminate,_}), `{ok, State}`
            // (get_state / replace_state), the status term (get_status). The
            // handler produces the full term; this step does not reshape it.
            let _ = substrate.reply_gen_call(&envelope, reply_term);
            ApplyResult::Continue(state)
        }
    }
}

fn handle_info_to_outcome<G: GenServer>(state: G::State, msg: Term) -> Outcome<G::State> {
    match G::handle_info(state, msg) {
        InfoReply::Continue { state } => Outcome::Continue(state),
        InfoReply::Stop { reason, state } => Outcome::Stop { reason, state },
    }
}

fn dispatch_sys<G: GenServer>(
    state: G::State,
    from_pid: Pid,
    tag: GenCallTag,
    message: SystemMessage,
) -> Outcome<G::State> {
    match G::handle_sys(state, message) {
        SysReply::Reply { reply_term, state } => {
            // Reconstruct a GenCallEnvelope from the SysCall fields.
            // The `request` field is unused for sys replies (the caller-side
            // reply routing only needs from_pid + tag).
            let envelope = GenCallEnvelope {
                from_pid,
                tag,
                request: Term::Nil,
            };
            Outcome::SysReply {
                envelope,
                reply_term,
                state,
            }
        }
        SysReply::Ignore { state } => Outcome::Continue(state),
    }
}
