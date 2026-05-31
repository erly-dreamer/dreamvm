//! The async gen_server drive loop and [`spawn_genserver`] entry point.

use std::future::Future;

use erly_etf::Term;
use erly_node_tokio::{
    AsyncMailbox, GenCallEnvelope, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node,
    decode_gen_call,
};
use erly_symbols::{Atom, Pid};

use crate::callback::{CallReply, CastReply, InfoReply};
use crate::error::GenServerError;

fn gen_cast_atom() -> Atom {
    Atom::from_utf8(b"$gen_cast").expect("static atom")
}

fn normal_atom() -> Term {
    Term::Atom(Atom::from_utf8(b"normal").expect("static atom"))
}

/// Try to decode a `{'$gen_cast', Msg}` envelope.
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

// ---------------------------------------------------------------------------
// AsyncGenServer trait
// ---------------------------------------------------------------------------

/// Callback trait for an async gen_server-style process.
///
/// Implement this trait and call [`spawn_genserver`] to host the process as a
/// tokio task. The drive loop calls these callbacks for each inbound event.
///
/// # gen_call detection
///
/// Inbound dist `'$gen_call'` messages arrive pre-decoded as
/// `MailboxEvent::GenCall { envelope }` and route directly to `handle_call`.
/// For local-delivery paths that arrive as a raw `MailboxEvent::Message`, the
/// drive loop calls [`decode_gen_call`] to detect `'$gen_call'` envelopes; on
/// match, `handle_call` is invoked. Non-matching messages fall through to
/// `handle_cast` (if `{'$gen_cast', _}`) or `handle_info`.
///
/// # EXIT signals
///
/// When the mailbox has `trap_exit = true`, `MailboxEvent::Exit { from, reason }`
/// is surfaced as `{'EXIT', from_pid, reason}` to `handle_info`. The mailbox
/// option is not set by default in `spawn_genserver`; consumers that want to
/// trap exits should use a custom `MailboxOptions` and wire the drive loop
/// manually.
///
/// # Error handling
///
/// Callbacks return reply enums, not `Result`. A callback that needs to surface
/// an error should encode it in the state or use a `Stop` variant. Panics
/// inside a callback abort the tokio task (the mailbox channel is dropped;
/// peer-side callers see their gen:call time out).
pub trait AsyncGenServer: Send + 'static {
    /// Per-callback state type.
    type State: Send + 'static;

    /// Initialise the server state from `args`.
    ///
    /// Called once before the drive loop starts. Return `Ok(state)` to start
    /// the loop or `Err(reason)` to abort (the pid is unregistered and the
    /// task exits).
    fn init(args: Term) -> impl Future<Output = Result<Self::State, Term>> + Send
    where
        Self: Sized;

    /// Handle an inbound `gen_server:call` request.
    fn handle_call(
        state: Self::State,
        envelope: GenCallEnvelope,
    ) -> impl Future<Output = CallReply<Self::State>> + Send
    where
        Self: Sized;

    /// Handle an inbound `gen_server:cast` message.
    ///
    /// The raw `{'$gen_cast', Msg}` envelope has been stripped; `msg` is the
    /// inner payload.
    fn handle_cast(
        state: Self::State,
        msg: Term,
    ) -> impl Future<Output = CastReply<Self::State>> + Send
    where
        Self: Sized;

    /// Handle any other inbound message (including EXIT signals converted to
    /// `{'EXIT', From, Reason}` tuples when `trap_exit` is active).
    fn handle_info(
        state: Self::State,
        msg: Term,
    ) -> impl Future<Output = InfoReply<Self::State>> + Send
    where
        Self: Sized;

    /// Called when the server is stopping.
    ///
    /// Default: no-op.
    fn terminate(_reason: Term, _state: Self::State) -> impl Future<Output = ()> + Send
    where
        Self: Sized,
    {
        async {}
    }
}

// ---------------------------------------------------------------------------
// spawn_genserver
// ---------------------------------------------------------------------------

/// Spawn a hosted async gen_server process.
///
/// 1. Allocates a fresh local pid and registers it under `name` atomically via
///    `Node::spawn_local_named`.
/// 2. Calls `G::init(init_args)`. On failure, unregisters the name and returns
///    `Err(GenServerError::InitFailed)`.
/// 3. Spawns the drive loop as a tokio task. The task runs until a `Stop`
///    callback variant fires or the mailbox channel is closed.
///
/// # Tokio runtime
///
/// `spawn_genserver` must be called from within a tokio runtime context (e.g.,
/// from inside a `#[tokio::main]` or `#[tokio::test]` function, or from within
/// a spawned task). The drive loop task is spawned on the current runtime.
///
/// # Returns
///
/// Returns the allocated `Pid` on success. The `Node` handle is cloned into the
/// spawned task; the original `Node` handle is not consumed.
pub async fn spawn_genserver<G: AsyncGenServer>(
    node: &Node,
    name: Atom,
    init_args: Term,
) -> Result<Pid, GenServerError> {
    let options = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    let (pid, mailbox) = node.spawn_local_named(name.clone(), options).await?;

    let state = match G::init(init_args).await {
        Ok(s) => s,
        Err(reason) => {
            let _ = node.unregister_name(name).await;
            return Err(GenServerError::InitFailed { reason });
        }
    };

    let node_clone = node.clone();
    tokio::spawn(async move {
        run_drive_loop::<G>(node_clone, mailbox, state).await;
    });

    Ok(pid)
}

// ---------------------------------------------------------------------------
// Drive loop internals
// ---------------------------------------------------------------------------

/// Outcomes from dispatching one mailbox event.
enum Outcome<S> {
    Continue(S),
    Stop {
        reason: Term,
        state: S,
    },
    Reply {
        envelope: GenCallEnvelope,
        reply_term: Term,
        state: S,
    },
    StopWithReply {
        envelope: GenCallEnvelope,
        reply_term: Term,
        reason: Term,
        state: S,
    },
    /// Mailbox killed: `terminate` was already called in `dispatch_event`.
    Killed,
}

async fn run_drive_loop<G: AsyncGenServer>(
    node: Node,
    mut mailbox: AsyncMailbox,
    mut state: G::State,
) {
    loop {
        let event = match mailbox.recv().await {
            Ok(ev) => ev,
            Err(_closed) => {
                G::terminate(normal_atom(), state).await;
                return;
            }
        };

        let outcome = dispatch_event::<G>(event, state).await;
        match outcome {
            Outcome::Continue(next) => {
                state = next;
            }
            Outcome::Stop { reason, state: s } => {
                G::terminate(reason, s).await;
                return;
            }
            Outcome::Reply {
                envelope,
                reply_term,
                state: next,
            } => {
                let _ = node.reply_gen_call(&envelope, reply_term).await;
                state = next;
            }
            Outcome::StopWithReply {
                envelope,
                reply_term,
                reason,
                state: s,
            } => {
                let _ = node.reply_gen_call(&envelope, reply_term).await;
                G::terminate(reason, s).await;
                return;
            }
            Outcome::Killed => {
                // terminate was already called in dispatch_event.
                return;
            }
        }
    }
}

async fn dispatch_event<G: AsyncGenServer>(
    event: MailboxEvent,
    state: G::State,
) -> Outcome<G::State> {
    match event {
        MailboxEvent::Message(term) => {
            // Check for gen_call first.
            if let Some(envelope) = decode_gen_call(&term) {
                let reply_envelope = envelope.clone();
                match G::handle_call(state, envelope).await {
                    CallReply::Reply { reply_term, state } => Outcome::Reply {
                        envelope: reply_envelope,
                        reply_term,
                        state,
                    },
                    CallReply::Defer { envelope: _, state } => Outcome::Continue(state),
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
            } else if let Some(cast_msg) = try_decode_cast(&term) {
                match G::handle_cast(state, cast_msg).await {
                    CastReply::Continue { state } => Outcome::Continue(state),
                    CastReply::Stop { reason, state } => Outcome::Stop { reason, state },
                }
            } else {
                handle_info_to_outcome::<G>(state, term).await
            }
        }

        MailboxEvent::Exit { from, reason } => {
            // Deliver as {'EXIT', From, Reason} to handle_info.
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"EXIT").expect("static")),
                Term::Pid(from),
                reason,
            ]);
            handle_info_to_outcome::<G>(state, msg).await
        }

        MailboxEvent::Killed { from: _, reason } => {
            // The mailbox was killed externally. Call terminate immediately;
            // the outer loop receives Killed and exits without a second call.
            G::terminate(reason, state).await;
            Outcome::Killed
        }

        MailboxEvent::MonitorDown {
            ref_,
            target,
            reason,
        } => {
            // Surface as the canonical OTP shape
            // `{'DOWN', MonitorRef, Type, Object, Reason}` per
            // `erlang.erl:4546-4560`. `target` is already the `Object`
            // term built at the node layer (`Pid` for pid monitors,
            // `{Name, Node}` for named monitors). Type is always
            // `process` at v0.1.
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"DOWN").expect("static")),
                Term::Reference(ref_),
                Term::Atom(Atom::from_utf8(b"process").expect("static")),
                target,
                reason,
            ]);
            handle_info_to_outcome::<G>(state, msg).await
        }

        MailboxEvent::GenCall { envelope } => {
            // The node decoded the gen_call envelope before mailbox delivery.
            // Route directly to handle_call without re-decoding.
            let reply_envelope = envelope.clone();
            match G::handle_call(state, envelope).await {
                CallReply::Reply { reply_term, state } => Outcome::Reply {
                    envelope: reply_envelope,
                    reply_term,
                    state,
                },
                CallReply::Defer { envelope: _, state } => Outcome::Continue(state),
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

        // SysCall: sys-protocol message handling is deferred for the tokio
        // genserver (the blocking genserver has handle_sys; adding the same
        // to AsyncGenServer is follow-on work). Drop silently for now.
        MailboxEvent::SysCall { .. } => Outcome::Continue(state),
    }
}

async fn handle_info_to_outcome<G: AsyncGenServer>(
    state: G::State,
    msg: Term,
) -> Outcome<G::State> {
    match G::handle_info(state, msg).await {
        InfoReply::Continue { state } => Outcome::Continue(state),
        InfoReply::Stop { reason, state } => Outcome::Stop { reason, state },
    }
}
