//! The [`GenServer`] callback trait and its reply types.

use crate::substrate::{GenCallEnvelope, SystemMessage};
use erly_etf::Term;

use crate::genserver::timeout::Timeout;

/// The reply returned by [`GenServer::handle_call`].
pub enum CallReply<S> {
    /// Reply immediately and continue with the new state.
    ///
    /// `reply_term` is sent back to the caller via `Node::reply_gen_call`.
    Reply {
        /// The term to send back to the caller.
        reply_term: Term,
        /// The next state.
        state: S,
    },
    /// Reply immediately, continue, and arm a receive-timeout.
    ///
    /// OTP's `{reply, Reply, State, Timeout}` (gen_server.erl:139): send
    /// `reply_term`, continue with `state`, and deliver the atom `timeout` to
    /// [`GenServer::handle_info`] after `after_ms` ms if no other message
    /// arrives first. `infinity` is expressed by the plain [`Reply`](Self::Reply)
    /// variant (no timer); `after_ms == 0` is the immediate-timeout case. See
    /// [`Timeout`].
    ReplyTimeout {
        /// The term to send back to the caller.
        reply_term: Term,
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Reply immediately, then hibernate while waiting for the next message.
    ///
    /// This is OTP's `{reply, Reply, State, hibernate}` action. Runtime bridges
    /// that can compact process state should do so after sending the reply and
    /// before waiting. Other bridges may treat hibernation as an ordinary
    /// blocking wait without changing callback behavior.
    ReplyHibernate {
        /// The term to send back to the caller.
        reply_term: Term,
        /// The next state.
        state: S,
    },
    /// Continue with the new state and let the callback arrange a later reply.
    ///
    /// Retain a copy of the envelope in server state or hand it to the work
    /// that will reply. The driver discards the returned envelope. Reply via
    /// [`NodeSubstrate::reply_gen_call`](crate::substrate::NodeSubstrate::reply_gen_call)
    /// according to the substrate's threading rules, using its owner's thread
    /// when the substrate is single-threaded.
    Defer {
        /// Returned envelope, discarded by the driver.
        envelope: GenCallEnvelope,
        /// The next state.
        state: S,
    },
    /// Defer the reply and arm a receive-timeout.
    ///
    /// Retain the reply route as for [`Self::Defer`]. The receive-timeout
    /// delivers `timeout` to [`GenServer::handle_info`] if the wait expires.
    DeferTimeout {
        /// Returned envelope, discarded by the driver.
        envelope: GenCallEnvelope,
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Defer the reply, then hibernate while waiting for the next message.
    ///
    /// Retain the reply route as for [`Self::Defer`].
    DeferHibernate {
        /// Returned envelope, discarded by the driver.
        envelope: GenCallEnvelope,
        /// The next state.
        state: S,
    },
    /// Stop the server and reply. The drive loop calls [`GenServer::terminate`]
    /// with `reason`, then attempts the reply before exiting.
    Stop {
        /// The term to send back to the caller.
        reply_term: Term,
        /// The exit reason, delivered to [`GenServer::terminate`].
        reason: Term,
        /// The final state, delivered to [`GenServer::terminate`].
        state: S,
    },
    /// Stop the server without replying to the caller.
    ///
    /// The driver calls [`GenServer::terminate`] with `reason`. The caller's
    /// monitor and timeout contract determines how it observes the stop.
    StopNoReply {
        /// The exit reason, delivered to [`GenServer::terminate`].
        reason: Term,
        /// The final state, delivered to [`GenServer::terminate`].
        state: S,
    },
}

/// The reply returned by [`GenServer::handle_cast`].
pub enum CastReply<S> {
    /// Continue with the new state.
    Continue {
        /// The next state.
        state: S,
    },
    /// Continue and arm a receive-timeout.
    ///
    /// OTP's `{noreply, State, Timeout}` returned from `handle_cast`: continue
    /// with `state` and deliver the atom `timeout` to [`GenServer::handle_info`]
    /// after `after_ms` ms if no other message arrives first. `infinity` is the
    /// plain [`Continue`](Self::Continue) variant. See [`Timeout`].
    ContinueTimeout {
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Hibernate while waiting for the next message.
    ///
    /// This is OTP's `{noreply, State, hibernate}` action.
    Hibernate {
        /// The next state.
        state: S,
    },
    /// Stop the server. [`GenServer::terminate`] is called with `reason`.
    Stop {
        /// The exit reason, delivered to [`GenServer::terminate`].
        reason: Term,
        /// The final state, delivered to [`GenServer::terminate`].
        state: S,
    },
}

/// The reply returned by [`GenServer::handle_info`].
pub enum InfoReply<S> {
    /// Continue with the new state.
    Continue {
        /// The next state.
        state: S,
    },
    /// Continue and arm a receive-timeout.
    ///
    /// OTP's `{noreply, State, Timeout}` returned from `handle_info`: continue
    /// with `state` and deliver the atom `timeout` to `handle_info` after
    /// `after_ms` ms if no other message arrives first, a self-rearming
    /// timeout loop. `infinity` is the plain [`Continue`](Self::Continue)
    /// variant. See [`Timeout`].
    ContinueTimeout {
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Hibernate while waiting for the next message.
    ///
    /// This is OTP's `{noreply, State, hibernate}` action.
    Hibernate {
        /// The next state.
        state: S,
    },
    /// Stop the server. [`GenServer::terminate`] is called with `reason`.
    Stop {
        /// The exit reason, delivered to [`GenServer::terminate`].
        reason: Term,
        /// The final state, delivered to [`GenServer::terminate`].
        state: S,
    },
}

/// The reply returned by [`GenServer::handle_sys`].
pub enum SysReply<S> {
    /// Reply to the sys caller and continue.
    ///
    /// `reply_term` is the full, verbatim reply term for the command, sent
    /// unchanged. The drive loop does NOT add a `{ok, _}` wrapper: OTP's
    /// `sys:handle_system_msg` forwards `do_cmd`'s per-command reply via
    /// `gen:reply(From, Reply)` with no extra wrapping (sys.erl:830-840), and
    /// each command has its own reply shape:
    ///
    /// - `suspend` / `resume` / `{terminate, _}` -> `ok`
    /// - `get_state` / `{replace_state, _}` -> `{ok, State}`
    /// - `get_status` -> the status term (no `{ok, _}` wrapper)
    ///
    /// Return the term the command expects. For example, answering
    /// `SystemMessage::GetState` yields `{ok, State}`; answering
    /// `SystemMessage::Suspend` yields the bare atom `ok`.
    Reply {
        /// The full reply term, sent to the caller verbatim.
        reply_term: Term,
        /// The next state.
        state: S,
    },
    /// Leave the sys message to the driver. This module's event dispatch
    /// drops it, so the peer's `sys:` call times out; a driver with built-in
    /// `sys` handling, such as a host raw gen_server, answers with that
    /// default instead.
    Ignore {
        /// The unchanged state.
        state: S,
    },
}

/// The reply returned by [`GenServer::handle_continue`].
///
/// A continue can chain another instruction, stop the server, or return to
/// the mailbox with an optional receive-timeout or hibernation. Deferred
/// call replies use a retained envelope through the substrate.
pub enum ContinueReply<S> {
    /// Continue with the new state; return to the mailbox
    /// (OTP `{noreply, State}`).
    NoReply {
        /// The next state.
        state: S,
    },
    /// Continue and arm a receive-timeout (OTP `{noreply, State, Timeout}`).
    ///
    /// `infinity` is the plain [`NoReply`](Self::NoReply) variant. See
    /// [`Timeout`].
    NoReplyTimeout {
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Hibernate while waiting for the next message (OTP `{noreply, State,
    /// hibernate}`).
    Hibernate {
        /// The next state.
        state: S,
    },
    /// Chain another continue: run [`GenServer::handle_continue`] again with
    /// `cont` before touching the mailbox (OTP `{noreply, State, {continue,
    /// Continue}}` from within `handle_continue`, `gen_server.erl:441`).
    Continue {
        /// The next state.
        state: S,
        /// The continue instruction to dispatch next.
        cont: Term,
    },
    /// Stop the server. [`GenServer::terminate`] is called with `reason`
    /// (OTP `{stop, Reason, State}`).
    Stop {
        /// The exit reason, delivered to [`GenServer::terminate`].
        reason: Term,
        /// The final state, delivered to [`GenServer::terminate`].
        state: S,
    },
}

/// Callback trait for a `gen_server`-style process with synchronous callbacks.
///
/// Implement this trait and drive it via
/// [`spawn_genserver`](crate::genserver::spawn_genserver) to host the process. Your
/// drive loop calls these callbacks for each inbound event.
///
/// # Sys message handling
///
/// `sys:get_state` and `sys:get_status` are the two most common sys messages
/// a hosted process needs to answer. The default [`GenServer::handle_sys`]
/// ignores all sys messages (the peer's `sys:` call times out). Override it
/// to answer the messages your process supports.
///
/// # Error handling
///
/// `init` returns an error term on startup failure. For a graceful stop during
/// a turn, return a `Stop` action carrying the reason term. The runtime driver
/// owns callback execution, unwind handling, and process exit notifications.
pub trait GenServer: Send + 'static {
    /// Per-callback state type.
    type State: Send + 'static;

    /// Initialise the server state from `args` before the mailbox loop starts.
    ///
    /// Return `Ok(state)` to start the loop or `Err(reason)` to abort startup.
    /// [`spawn_genserver`](crate::genserver::spawn_genserver) calls this on its
    /// caller's thread and tears down the named process on failure.
    fn init(args: Term) -> Result<Self::State, Term>
    where
        Self: Sized;

    /// The initial receive-timeout for startup that goes straight to the
    /// mailbox. This corresponds to OTP's `{ok, State, Timeout}` init result.
    ///
    /// Default: [`Timeout::Infinity`], the `{ok, State}` shape with no init-time
    /// timer. Override to arm a timeout from `init`; the initialised `state` is
    /// passed so the deadline can derive from it (the common case: a poll
    /// interval or deadline the server just computed lives in its state).
    ///
    fn init_timeout(_state: &Self::State) -> Timeout
    where
        Self: Sized,
    {
        Timeout::Infinity
    }

    /// The continue instruction to dispatch immediately after a successful
    /// [`init`](Self::init), OTP's `init` return `{ok, State, {continue,
    /// Continue}}` (`gen_server.erl:2247`).
    ///
    /// A driver can acknowledge startup once `init` succeeds and run expensive
    /// startup work in [`handle_continue`](Self::handle_continue). Mailbox
    /// requests, including `sys:get_state`, wait until the continue chain settles.
    ///
    /// A returned `Some` selects the continue as the startup action. The
    /// continue chain's final action determines the first mailbox wait and any
    /// timeout. The default `None` leaves the initial wait to
    /// [`init_timeout`](Self::init_timeout).
    fn init_continue(_state: &Self::State) -> Option<Term>
    where
        Self: Sized,
    {
        None
    }

    /// Handle a continue instruction (OTP's `handle_continue/2`, OTP 21+,
    /// `gen_server.erl:1160-1179`).
    ///
    /// Invoked when [`init_continue`](Self::init_continue) returns `Some` or a
    /// previous `handle_continue` returns [`ContinueReply::Continue`]. It runs before
    /// the process handles its next mailbox message, so a `gen_server:call` that
    /// arrives during start-up waits in the mailbox until the continue chain
    /// settles, matching OTP's ordering.
    ///
    /// The argument order follows this crate's state-first callback convention
    /// (`handle_call` / `handle_cast` / `handle_info` all take `state` first),
    /// not OTP's `(Continue, State)` order.
    ///
    /// Default: **stop loud**. OTP crashes a process that returns a continue but
    /// does not export `handle_continue/2` (an `undef`); this default is the
    /// typed analogue: a server that returns a continue shape MUST override
    /// this, and until it does the server stops with an explicit
    /// `{bad_continue, Msg}` reason rather than silently dropping the deferred
    /// work.
    fn handle_continue(state: Self::State, msg: Term) -> ContinueReply<Self::State>
    where
        Self: Sized,
    {
        ContinueReply::Stop {
            reason: Term::Tuple(vec![
                Term::Atom(erly_symbols::Atom::known("bad_continue")),
                msg,
            ]),
            state,
        }
    }

    /// Handle an inbound `gen_server:call` request.
    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State>;

    /// Handle an inbound `gen_server:cast` message.
    ///
    /// The raw `{'$gen_cast', Msg}` envelope has been stripped; `msg` is the
    /// inner payload.
    fn handle_cast(state: Self::State, msg: Term) -> CastReply<Self::State>;

    /// Handle any other inbound message.
    fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State>;

    /// Handle an inbound `sys`-protocol message.
    ///
    /// Default: ignore all sys messages (the peer's `sys:` call times out).
    /// Override to answer `sys:get_state`, `sys:get_status`, etc.
    fn handle_sys(state: Self::State, _message: SystemMessage) -> SysReply<Self::State> {
        SysReply::Ignore { state }
    }

    /// Whether the process should trap EXIT signals.
    ///
    /// When `true`, EXIT signals from linked processes are
    /// converted to `{'EXIT', From, Reason}` messages and delivered via
    /// [`GenServer::handle_info`].
    ///
    /// The default is `false`, matching OTP's ordinary process default.
    /// `proc_lib` links a `gen_server` to its parent but does not enable
    /// `trap_exit`; an abnormal exit from a linked process therefore stops the
    /// server unless its callback explicitly opts in.
    fn trap_exit() -> bool {
        false
    }

    /// Called when the server is stopping. `reason` is the stop reason
    /// (e.g., `atom("normal")` for a clean exit, `atom("shutdown")` for a
    /// supervisor-initiated stop, or any term from a `Stop` reply variant).
    ///
    /// Default: no-op.
    fn terminate(_reason: Term, _state: Self::State) {}
}
