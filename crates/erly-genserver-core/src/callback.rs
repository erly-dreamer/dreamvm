//! The [`GenServer`] callback trait and its reply types.

use erly_etf::Term;
use erly_node_substrate::{GenCallEnvelope, SystemMessage};

use crate::timeout::Timeout;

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
    /// Defer the reply: hand off the `GenCallEnvelope` to a worker thread
    /// (or anywhere), reply later via `Node::reply_gen_call`, and continue
    /// with the new state.
    ///
    /// This mirrors OTP's `{reply, Reply, State}` / `{noreply, State}` split:
    /// use `Defer` when the reply requires work that should not block the
    /// gen_server's drive loop.
    Defer {
        /// The envelope to reply to later. Call `Node::reply_gen_call` with
        /// this envelope from any thread.
        envelope: GenCallEnvelope,
        /// The next state.
        state: S,
    },
    /// Defer the reply and arm a receive-timeout.
    ///
    /// OTP's `{noreply, State, Timeout}` returned from `handle_call`
    /// (gen_server.erl:148): reply later (the consumer holds the envelope) and
    /// deliver the atom `timeout` to [`GenServer::handle_info`] after `after_ms`
    /// ms if no other message arrives first.
    DeferTimeout {
        /// The envelope to reply to later, from any thread.
        envelope: GenCallEnvelope,
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Stop the server after replying. The drive loop exits after sending the
    /// reply; [`GenServer::terminate`] is called with `reason`.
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
    /// The caller hangs waiting for a reply until its timeout fires. Use this
    /// when the server must stop but the design intends no reply to be sent --
    /// for example, when the call itself triggered an unrecoverable error and
    /// the caller is expected to handle the timeout.
    ///
    /// OTP reference: `gen_server.erl:2561-2562` -- `{ok, {stop, Reason, NState}}`
    /// terminates without sending a reply.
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
    /// `after_ms` ms if no other message arrives first -- a self-rearming
    /// timeout loop. `infinity` is the plain [`Continue`](Self::Continue)
    /// variant. See [`Timeout`].
    ContinueTimeout {
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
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
    /// Drop the sys message silently. The peer's `sys:` call times out.
    Ignore {
        /// The unchanged state.
        state: S,
    },
}

/// Callback trait for a blocking gen_server-style process.
///
/// Implement this trait and call [`spawn_genserver`](crate::spawn_genserver) to host the process.
/// The drive loop runs on a thread you supply and calls these callbacks for
/// each inbound event.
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
/// Callbacks are not `Result`-returning: a callback that needs to surface an
/// error should encode it in the state and/or stop the server with a reason
/// term. Panics inside a callback are propagated to the drive loop, which
/// unwinds the thread (the pid's mailbox becomes dead-letter; peer-side links
/// fire a DOWN/EXIT with reason `killed`). For graceful error handling, use
/// `Stop` variants.
pub trait GenServer: Send + 'static {
    /// Per-callback state type.
    type State: Send + 'static;

    /// Initialise the server state from `args`. Called once before the drive
    /// loop starts on the worker thread.
    ///
    /// Return `Ok(state)` to start the loop or `Err(reason)` to abort before
    /// the loop starts (the pid is unregistered and the thread exits).
    fn init(args: Term) -> Result<Self::State, Term>
    where
        Self: Sized;

    /// The receive-timeout to arm immediately after a successful [`init`](Self::init),
    /// OTP's `init` return `{ok, State, Timeout}` (gen_server.erl:2240-2247).
    ///
    /// Default: [`Timeout::Infinity`] -- the `{ok, State}` shape, no init-time
    /// timer. Override to arm a timeout from `init`; the initialised `state` is
    /// passed so the deadline can derive from it (the common case -- a poll
    /// interval or deadline the server just computed lives in its state).
    ///
    /// This is split from [`init`](Self::init) rather than folded into its
    /// return so the overwhelmingly common no-timeout `init` stays
    /// `Result<State, Term>` -- the same "keep the common path clean, opt into
    /// the timeout surface" shape as the `…Timeout` reply variants. A timeout
    /// that depends on a value computed in `init` but neither stored in `state`
    /// nor derivable from `args` is the one shape this cannot express; no
    /// consumer needs that today.
    fn init_timeout(_state: &Self::State) -> Timeout
    where
        Self: Sized,
    {
        Timeout::Infinity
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
    /// When `true` (the default), EXIT signals from linked processes are
    /// converted to `{'EXIT', From, Reason}` messages and delivered via
    /// [`GenServer::handle_info`], matching OTP's `gen_server` behaviour:
    /// OTP spawns gen_server processes via `proc_lib`, which sets
    /// `process_flag(trap_exit, true)` before calling `init` so the
    /// supervisor link does not kill the gen_server on a linked-process exit.
    ///
    /// Override to return `false` if the process should propagate EXIT signals
    /// instead of converting them to messages.
    fn trap_exit() -> bool {
        true
    }

    /// Called when the server is stopping. `reason` is the stop reason
    /// (e.g., `atom("normal")` for a clean exit, `atom("shutdown")` for a
    /// supervisor-initiated stop, or any term from a `Stop` reply variant).
    ///
    /// Default: no-op.
    fn terminate(_reason: Term, _state: Self::State) {}
}
