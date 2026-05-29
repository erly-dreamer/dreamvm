//! The gen_server drive loop and [`spawn_genserver`] entry point.

use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GenCallEnvelope, GenCallTag, Mailbox, MailboxError, MailboxEvent, MailboxOptions,
    MailboxOverflowPolicy, Node, SystemMessage,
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

/// Spawn a hosted gen_server process.
///
/// 1. Allocates a fresh local pid and registers it under `name` atomically via
///    `Node::spawn_local_named`.
/// 2. Calls `G::init(init_args)` on the current thread. On failure, cleans up
///    the name registration and returns `Err(GenServerError::InitFailed)`.
/// 3. Hands `(mailbox, state, pid)` to `thread_fn` for the consumer to drive.
///
/// # Threading model
///
/// `Node` is `!Send` (`Rc<RefCell<...>>` internals). The drive loop's reply
/// path (`Node::reply_gen_call`) therefore needs `&mut Node` on the same thread
/// as the `Node` owner. Two integration patterns:
///
/// **Single-threaded (recommended):** run `Node::poll` and the gen_server in
/// the same loop, draining the mailbox with `try_recv` after each poll. Pass
/// `&mut node` to `run_drive_loop` directly.
///
/// **Multi-threaded (deferred replies):** have the worker thread enqueue
/// `(envelope, reply_term)` pairs over a channel; the main thread drains the
/// channel after `Node::poll` and calls `Node::reply_gen_call`.
///
/// # Returns
///
/// Returns the allocated `Pid` on success. Keep the `Node` alive for the
/// duration of the gen_server's lifetime.
pub fn spawn_genserver<G: GenServer>(
    node: &mut Node,
    name: Atom,
    init_args: Term,
    thread_fn: impl FnOnce(Mailbox, G::State, Pid),
) -> Result<Pid, GenServerError> {
    let options = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    let (pid, mailbox) = node.spawn_local_named(name.clone(), options)?;

    let state = match G::init(init_args) {
        Ok(s) => s,
        Err(reason) => {
            // OTP's gen_server:init_it/6 unregisters the name AND exits the
            // process on init failure (gen_server.erl:2249-2272), freeing the
            // mailbox. `terminate_local` does both: a bare `unregister_name`
            // would leave the subscribed mailbox slot leaked in the Node.
            node.terminate_local(&pid);
            return Err(GenServerError::InitFailed { reason });
        }
    };

    thread_fn(mailbox, state, pid.clone());
    Ok(pid)
}

/// Drive a gen_server mailbox loop to completion.
///
/// - `node`: reference to the Node used to send gen_call and sys replies.
///   Must be on the same thread as the Node owner.
/// - `mailbox`: obtained from [`spawn_genserver`]'s `thread_fn`.
/// - `state`: initial state from `G::init`.
///
/// Returns when a `Stop` callback variant fires or the mailbox is killed.
///
/// For consumers using the single-threaded pattern, call this from within the
/// poll loop:
///
/// ```ignore
/// // Allocate the mailbox and initial state via spawn_genserver's thread_fn.
/// loop {
///     let _events = node.poll(Duration::from_millis(10));
///     // handle NodeEvents ...
///     if run_drive_loop_step::<MyServer>(&mut node, &mut mailbox, &mut state) {
///         break; // server stopped
///     }
/// }
/// ```
///
/// Or let the loop block itself on `Mailbox::recv`:
///
/// ```ignore
/// run_drive_loop::<MyServer>(&mut node, &mut mailbox, state);
/// ```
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
                match dispatch_event::<G>(event, state) {
                    Outcome::Continue(next) => {
                        state = next;
                    }
                    Outcome::Stop { reason, state: s } => {
                        G::terminate(reason, s);
                        return;
                    }
                    Outcome::Reply {
                        envelope,
                        reply_term,
                        state: next,
                    } => {
                        // Fire-and-forget: a disconnected peer is not fatal.
                        let _ = node.reply_gen_call(&envelope, reply_term);
                        state = next;
                    }
                    Outcome::StopWithReply {
                        envelope,
                        reply_term,
                        reason,
                        state: s,
                    } => {
                        let _ = node.reply_gen_call(&envelope, reply_term);
                        G::terminate(reason, s);
                        return;
                    }
                    Outcome::SysReply {
                        envelope,
                        reply_term,
                        state: next,
                    } => {
                        // Send the handler's reply term verbatim. sys.erl's
                        // `handle_system_msg` forwards `do_cmd`'s per-command
                        // reply via `gen:reply(From, Reply)` with NO extra
                        // wrapping (sys.erl:830-840). The `{ok, _}` the caller-
                        // side `send_system_msg` unwraps (sys.erl:750) is
                        // gen:call's own transport envelope, applied by
                        // `reply_gen_call`'s `{Tag, reply}` framing -- not an
                        // extra wrapper the responder adds. Each sys command
                        // carries its own reply shape: `ok` (suspend / resume /
                        // {terminate,_}), `{ok, State}` (get_state /
                        // replace_state), the status term (get_status). The
                        // handler produces the full term; the drive loop does
                        // not reshape it.
                        let _ = node.reply_gen_call(&envelope, reply_term);
                        state = next;
                    }
                }
            }
        }
    }
}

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
    SysReply {
        envelope: GenCallEnvelope,
        reply_term: Term,
        state: S,
    },
}

fn dispatch_event<G: GenServer>(event: MailboxEvent, state: G::State) -> Outcome<G::State> {
    match event {
        MailboxEvent::GenCall { envelope } => {
            // Clone the envelope before handing ownership to the callback so
            // the drive loop retains the reply tag for the Reply path.
            let reply_envelope = envelope.clone();
            match G::handle_call(state, envelope) {
                CallReply::Reply { reply_term, state } => Outcome::Reply {
                    envelope: reply_envelope,
                    reply_term,
                    state,
                },
                CallReply::Defer { envelope: _, state } => {
                    // Consumer holds the envelope; drive loop does not reply.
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

        MailboxEvent::Message(term) => {
            if let Some(cast_msg) = try_decode_cast(&term) {
                match G::handle_cast(state, cast_msg) {
                    CastReply::Continue { state } => Outcome::Continue(state),
                    CastReply::Stop { reason, state } => Outcome::Stop { reason, state },
                }
            } else {
                handle_info_to_outcome::<G>(state, term)
            }
        }

        MailboxEvent::SysCall {
            from_pid,
            tag,
            message,
        } => dispatch_sys::<G>(state, from_pid, tag, message),

        // EXIT and MonitorDown are surfaced as handle_info so the callback can
        // react (e.g., a linked child exited; the genserver decides to stop).
        MailboxEvent::Exit { from, reason } => {
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"EXIT").expect("static")),
                Term::Pid(from),
                reason,
            ]);
            handle_info_to_outcome::<G>(state, msg)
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
        MailboxEvent::NodeUp(node_name) => {
            let name_atom =
                Atom::from_utf8(node_name.as_str().as_bytes()).expect("node name is valid UTF-8");
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"nodeup").expect("static")),
                Term::Atom(name_atom),
            ]);
            handle_info_to_outcome::<G>(state, msg)
        }
        MailboxEvent::NodeDown { node, reason: _ } => {
            let name_atom =
                Atom::from_utf8(node.as_str().as_bytes()).expect("node name is valid UTF-8");
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(b"nodedown").expect("static")),
                Term::Atom(name_atom),
            ]);
            handle_info_to_outcome::<G>(state, msg)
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
