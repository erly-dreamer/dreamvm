//! The gen_server dispatch surface and reply application.
//!
//! The crate is generic over [`NodeSubstrate`](crate::substrate::NodeSubstrate).
//! Three pieces compose the substrate-neutral surface a custom drive loop
//! reuses unchanged:
//!
//! - [`spawn_genserver`] - run an init+spawn sequence inspired by OTP's
//!   `gen_server:init_it/6` (spawn the named pid, `G::init`, tear down via
//!   [`NodeSubstrate::terminate_local`] on init failure) over the substrate.
//!   See the function doc for the simplifications relative to OTP.
//! - [`dispatch_event`] - map one [`SubstrateEvent`] through the
//!   [`GenServer`] callbacks into an [`Outcome`].
//! - [`apply_outcome`] - perform the reply I/O an [`Outcome`] carries and
//!   report whether the loop continues.
//!
//! [`classify`] routes events and the `outcome_from_*` helpers translate replies
//! for custom substrate drivers. DREAM's raw host driver shares callback and
//! protocol types and applies the replies in its own loop.

use crate::substrate::{
    GenCallEnvelope, GenCallTag, NodeSubstrate, SpawnOptions, SubstrateEvent, SystemMessage,
};
use erly_etf::Term;
use erly_symbols::{Atom, Pid};

use crate::genserver::callback::{
    CallReply, CastReply, ContinueReply, GenServer, InfoReply, SysReply,
};
use crate::genserver::error::GenServerError;
use crate::genserver::timeout::Timeout;

/// The routing decision: which callback an event drives and with what argument.
///
/// [`classify`] routes typed call, cast, and system events and recognizes a raw
/// `{'$gen_cast', Msg}` message. It projects exit, process monitor and node
/// notifications into info terms, including the two-element `{nodedown, Node}`.
pub enum Dispatch {
    /// An inbound `gen_server:call` request.
    Call(GenCallEnvelope),
    /// An inbound `gen_server:cast` message (inner payload, envelope stripped).
    Cast(Term),
    /// An arbitrary info message (raw term, or a synthesised EXIT/DOWN/node tuple).
    Info(Term),
    /// An inbound `sys`-protocol message.
    Sys {
        /// The pid to reply to.
        from_pid: Pid,
        /// The gen_call reply tag.
        tag: GenCallTag,
        /// The decoded sys command.
        message: SystemMessage,
    },
    /// Not routable to any gen_server callback; silently dropped.
    Ignore,
}

/// Route one [`SubstrateEvent`] to the appropriate callback slot.
///
/// Returns a [`Dispatch`] variant naming the callback and its argument. Pure:
/// performs no I/O, invokes no callbacks.
pub fn classify(event: SubstrateEvent) -> Dispatch {
    match event {
        SubstrateEvent::GenCall { envelope } => Dispatch::Call(envelope),

        SubstrateEvent::Cast { msg } => Dispatch::Cast(msg),

        SubstrateEvent::Message(mut term) => {
            // Custom substrates may deliver casts as ordinary message terms.
            if let Term::Tuple(els) = &mut term
                && matches!(els.as_slice(), [Term::Atom(tag), _] if tag.as_str() == "$gen_cast")
                && let Some(payload) = els.pop()
            {
                Dispatch::Cast(payload)
            } else {
                Dispatch::Info(term)
            }
        }

        SubstrateEvent::SysCall {
            from_pid,
            tag,
            message,
        } => Dispatch::Sys {
            from_pid,
            tag,
            message,
        },

        // EXIT and MonitorDown are surfaced as handle_info so the callback can
        // react (e.g., a linked child exited; the genserver decides to stop).
        SubstrateEvent::Exit { from, reason } => {
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::known("EXIT")),
                Term::Pid(from),
                reason,
            ]);
            Dispatch::Info(msg)
        }

        SubstrateEvent::MonitorDown {
            ref_,
            target,
            reason,
        } => {
            // Surface as the canonical OTP shape
            // `{'DOWN', MonitorRef, Type, Object, Reason}` per
            // `erlang.erl:4546-4560`. `target` is the typed `MonitorDownTarget`
            // (`Pid` for pid monitors, `Name { name, node }` for named
            // monitors); `to_term()` renders it to the wire `Object`.
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::known("DOWN")),
                Term::Reference(ref_),
                Term::Atom(Atom::known("process")),
                target.to_term(),
                reason,
            ]);
            Dispatch::Info(msg)
        }

        SubstrateEvent::NodeUp(node_name) => {
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::known("nodeup")),
                Term::Atom(node_name.into()),
            ]);
            Dispatch::Info(msg)
        }

        SubstrateEvent::NodeDown { node, reason: _ } => {
            // The canonical OTP `{nodedown, Node}` shape per net_kernel's
            // nodedown notification. The `reason` field is intentionally
            // discarded here: standard OTP receivers pattern-match on the
            // two-tuple and do not see the reason at this level.
            let msg = Term::Tuple(vec![
                Term::Atom(Atom::known("nodedown")),
                Term::Atom(node.into()),
            ]);
            Dispatch::Info(msg)
        }

        // A gen_server is not a spawn host; an inbound SPAWN_REQUEST is the erpc
        // host's concern (the caller routes it there, not here). A gen_server
        // has no reply path for it, so ignore it rather than synthesising a bogus
        // handle_info message it could not answer.
        SubstrateEvent::SpawnRequest { .. } => Dispatch::Ignore,
    }
}

/// Map a [`CallReply`] into an [`Outcome`].
///
/// `from_pid` and `tag` are the routing fields retained before handing the
/// original envelope to the callback. The request payload is deliberately not
/// retained: reply routing never reads it.
pub fn outcome_from_call_reply<St>(
    reply: CallReply<St>,
    from_pid: Pid,
    tag: GenCallTag,
) -> Outcome<St> {
    let reply_envelope = || GenCallEnvelope {
        from_pid,
        tag,
        request: Term::Nil,
    };
    match reply {
        CallReply::Reply { reply_term, state } => Outcome::Reply {
            envelope: reply_envelope(),
            reply_term,
            state,
        },
        CallReply::ReplyTimeout {
            reply_term,
            state,
            after_ms,
        } => Outcome::ReplyTimeout {
            envelope: reply_envelope(),
            reply_term,
            state,
            after_ms,
        },
        CallReply::ReplyHibernate { reply_term, state } => Outcome::ReplyHibernate {
            envelope: reply_envelope(),
            reply_term,
            state,
        },
        // Deferred-reply callbacks hold their own reply route.
        CallReply::Defer { state, .. } => Outcome::Continue(state),
        CallReply::DeferTimeout {
            state, after_ms, ..
        } => Outcome::ContinueTimeout { state, after_ms },
        CallReply::DeferHibernate { state, .. } => Outcome::Hibernate(state),
        CallReply::Stop {
            reply_term,
            reason,
            state,
        } => Outcome::StopWithReply {
            envelope: reply_envelope(),
            reply_term,
            reason,
            state,
        },
        CallReply::StopNoReply { reason, state } => {
            // No reply is sent to the caller. The caller hangs until its timeout
            // fires. OTP reference: gen_server.erl:2561-2562.
            Outcome::StopNoReply { reason, state }
        }
    }
}

/// Map a [`CastReply`] into an [`Outcome`].
pub fn outcome_from_cast_reply<St>(reply: CastReply<St>) -> Outcome<St> {
    match reply {
        CastReply::Continue { state } => Outcome::Continue(state),
        CastReply::ContinueTimeout { state, after_ms } => {
            Outcome::ContinueTimeout { state, after_ms }
        }
        CastReply::Hibernate { state } => Outcome::Hibernate(state),
        CastReply::Stop { reason, state } => Outcome::Stop { reason, state },
    }
}

/// Map an [`InfoReply`] into an [`Outcome`].
pub fn outcome_from_info_reply<St>(reply: InfoReply<St>) -> Outcome<St> {
    match reply {
        InfoReply::Continue { state } => Outcome::Continue(state),
        InfoReply::ContinueTimeout { state, after_ms } => {
            Outcome::ContinueTimeout { state, after_ms }
        }
        InfoReply::Hibernate { state } => Outcome::Hibernate(state),
        InfoReply::Stop { reason, state } => Outcome::Stop { reason, state },
    }
}

/// Map a [`SysReply`] into an [`Outcome`].
///
/// On `Reply`, reconstructs a [`GenCallEnvelope`] from the SysCall fields.
/// The `request` field is unused for sys replies (the caller-side reply routing
/// only needs `from_pid` + `tag`).
pub fn outcome_from_sys_reply<St>(
    reply: SysReply<St>,
    from_pid: Pid,
    tag: GenCallTag,
) -> Outcome<St> {
    match reply {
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

/// Map one driver-fed [`SubstrateEvent`] through the [`GenServer`] callbacks.
///
/// The helper invokes the application callback, which can have side effects,
/// and returns an [`Outcome`] for the driver to apply with [`apply_outcome`].
pub fn dispatch_event<G: GenServer>(event: SubstrateEvent, state: G::State) -> Outcome<G::State> {
    match classify(event) {
        Dispatch::Call(env) => {
            let reply_from_pid = env.from_pid.clone();
            let reply_tag = env.tag.clone();
            outcome_from_call_reply(G::handle_call(state, env), reply_from_pid, reply_tag)
        }
        Dispatch::Cast(msg) => outcome_from_cast_reply(G::handle_cast(state, msg)),
        Dispatch::Info(msg) => outcome_from_info_reply(G::handle_info(state, msg)),
        Dispatch::Sys {
            from_pid,
            tag,
            message,
        } => outcome_from_sys_reply(G::handle_sys(state, message), from_pid, tag),
        Dispatch::Ignore => Outcome::Continue(state),
    }
}

/// What a drive loop should do after dispatching one continue through
/// [`GenServer::handle_continue`] (or [`GenServer::init_continue`]).
///
/// The continue analogue of [`ApplyResult`]: a continue performs no reply I/O
/// (it never answers a caller), so unlike [`apply_outcome`] there is nothing to
/// send; this is a pure classification of the [`ContinueReply`] the callback
/// returned. A drive loop dispatches continues in a sub-loop, re-entering on
/// [`Chain`](Self::Chain) until the state settles, and only then returns to the
/// mailbox wait.
pub enum ContinueApply<S> {
    /// Return to the mailbox with this state (OTP `{noreply, State}`).
    Done {
        /// The next state.
        state: S,
    },
    /// Return to the mailbox and arm a receive-timeout `after_ms` out
    /// (OTP `{noreply, State, Timeout}`).
    Timeout {
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Hibernate while waiting for the next mailbox message.
    Hibernate {
        /// The state to retain while hibernating.
        state: S,
    },
    /// Dispatch [`GenServer::handle_continue`] again with `cont` before touching
    /// the mailbox (OTP `{noreply, State, {continue, Continue}}` chained from
    /// `handle_continue`).
    Chain {
        /// The state to carry into the next continue.
        state: S,
        /// The continue instruction to dispatch next.
        cont: Term,
    },
    /// Stop the server; `reason` goes to [`GenServer::terminate`].
    Stop {
        /// The exit reason.
        reason: Term,
        /// The final state to hand to [`GenServer::terminate`].
        state: S,
    },
}

/// Map a [`ContinueReply`] into a [`ContinueApply`] verdict.
///
/// Translates a reply value without invoking a callback or calling the substrate.
pub fn continue_apply_from_reply<S>(reply: ContinueReply<S>) -> ContinueApply<S> {
    match reply {
        ContinueReply::NoReply { state } => ContinueApply::Done { state },
        ContinueReply::NoReplyTimeout { state, after_ms } => {
            ContinueApply::Timeout { state, after_ms }
        }
        ContinueReply::Hibernate { state } => ContinueApply::Hibernate { state },
        ContinueReply::Continue { state, cont } => ContinueApply::Chain { state, cont },
        ContinueReply::Stop { reason, state } => ContinueApply::Stop { reason, state },
    }
}

/// Dispatch one continue instruction through [`GenServer::handle_continue`] and
/// classify the result into a [`ContinueApply`].
///
/// The callback can have side effects. This wrapper makes no substrate calls
/// of its own. A drive loop calls it when [`GenServer::init_continue`] returns
/// `Some` and loops on [`ContinueApply::Chain`] before waiting for mail.
pub fn dispatch_continue<G: GenServer>(state: G::State, cont: Term) -> ContinueApply<G::State> {
    continue_apply_from_reply(G::handle_continue(state, cont))
}

/// Spawn a hosted gen_server process, generic over the substrate.
///
/// Runs an init+spawn sequence inspired by OTP's `gen_server:init_it/6`
/// (gen_server.erl:2249-2272) with two deliberate simplifications:
///
/// 1. Allocate a fresh local pid and register it under `name` atomically via
///    [`NodeSubstrate::spawn_local_named`], so no peer can race a
///    `gen_server:call` to the name before the mailbox is live. The
///    `trap_exit` flag is taken from [`GenServer::trap_exit`] (default `false`,
///    matching OTP's ordinary process default).
/// 2. Call `G::init(init_args)` on the caller's thread. On failure, tear the
///    process down via [`NodeSubstrate::terminate_local`], which unregisters
///    the name AND frees the mailbox slot (exactly as OTP's `init_it/6` does),
///    and return [`GenServerError::InitFailed`]. Unwind from either startup
///    callback also frees the slot before unwinding continues. A bare `unregister` would leak
///    one process slot per failed init under a supervisor restart loop.
///    **Simplification:** `init` runs on the caller's thread before step 3's
///    `thread_fn` call; OTP runs `init` inside the spawned `proc_lib` process.
///    Substrate-generic init has no equivalent of `proc_lib`'s pid handshake,
///    so init is kept synchronous.
/// 3. Compute the init receive-timeout via [`GenServer::init_timeout`] (OTP's
///    `{ok, State, Timeout}`) and hand `(mailbox, state, pid, init_timeout)` to
///    `thread_fn` for the caller to drive. The custom driver calls
///    [`GenServer::init_continue`] on the received state. If it returns `Some`,
///    the continue chain determines the next action. If it returns `None`,
///    the driver uses the supplied `init_timeout` for the first mailbox wait.
///
/// **`init` return shape:** `Result<State, Term>` collapses OTP's five init
/// shapes into two: `Ok(State)` (= `{ok, State}`, no init-time action) and
/// `Err(reason)` (= `{stop, Reason}` semantics; the distinction from OTP's
/// `{error, Reason}` is not surfaced).
///
/// # Threading model
///
/// The reply path (`apply_outcome` -> `NodeSubstrate::reply_gen_call`) runs on
/// whatever thread or task the runtime's driver owns. The substrate owns the
/// concurrency contract; this function is substrate-generic and imposes none.
///
/// For a single-threaded `!Send` node substrate, the reply must happen on the
/// substrate owner's thread; deferred-reply drivers hand the reply back to
/// that thread before invoking `reply_gen_call`.
///
/// # Returns
///
/// The allocated `Pid` on success (`thread_fn` consumes the mailbox), or
/// [`GenServerError`]: `Substrate(E)` if pid allocation / name registration
/// fails, or `InitFailed { reason }` if `G::init` returns `Err`.
pub fn spawn_genserver<G: GenServer, S: NodeSubstrate>(
    substrate: &mut S,
    name: Atom,
    init_args: Term,
    thread_fn: impl FnOnce(S::Mailbox, G::State, Pid, Timeout),
) -> Result<Pid, GenServerError<S::Error>> {
    let options = SpawnOptions {
        trap_exit: G::trap_exit(),
    };
    let (pid, mailbox) = substrate
        .spawn_local_named(name, options)
        .map_err(GenServerError::Substrate)?;

    // Own the publication until both callbacks return successfully. Dropping
    // the mailbox alone is not a teardown operation on every substrate.
    struct Startup<'a, S: NodeSubstrate> {
        substrate: &'a mut S,
        pid: Option<&'a Pid>,
    }
    impl<S: NodeSubstrate> Drop for Startup<'_, S> {
        fn drop(&mut self) {
            if let Some(pid) = self.pid {
                self.substrate.terminate_local(pid);
            }
        }
    }
    let mut startup = Startup {
        substrate,
        pid: Some(&pid),
    };
    let state = G::init(init_args).map_err(|reason| GenServerError::InitFailed { reason })?;
    let init_timeout = G::init_timeout(&state);
    startup.pid = None;
    drop(startup);
    thread_fn(mailbox, state, pid.clone(), init_timeout);
    Ok(pid)
}

/// The outcome of dispatching one [`SubstrateEvent`] through the callbacks.
///
/// Carries the next state and, for reply-bearing variants, the
/// [`GenCallEnvelope`] and reply term [`apply_outcome`] sends back to the
/// caller. Reply envelopes retain only routing metadata; their request field is
/// [`Term::Nil`] because reply routing never reads the consumed request
/// payload. The substrate-neutral product of [`dispatch_event`]: a foreign
/// driver inspects it directly or feeds it to [`apply_outcome`].
pub enum Outcome<S> {
    /// Continue with the new state; no reply.
    Continue(S),
    /// Continue with the new state and arm a receive-timeout `after_ms` out.
    ///
    /// The reply-bearing continue with a timeout is [`ReplyTimeout`](Self::ReplyTimeout);
    /// this is the no-reply continue (from `handle_cast` / `handle_info`
    /// `{noreply, State, Timeout}`, or a call's deferred `{noreply, State,
    /// Timeout}`). The drive loop arms the timer via
    /// [`TimeoutTimer::arm`](crate::genserver::TimeoutTimer::arm) after `apply_outcome`.
    ContinueTimeout {
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Hibernate while waiting for the next message.
    Hibernate(S),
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
    /// Reply to a `'$gen_call'`, continue, and arm a receive-timeout.
    ///
    /// OTP's `{reply, Reply, State, Timeout}`. `apply_outcome` sends the reply
    /// and reports the timeout back as [`ApplyResult::ContinueTimeout`] so the
    /// drive loop arms it.
    ReplyTimeout {
        /// The envelope to reply to.
        envelope: GenCallEnvelope,
        /// The reply term.
        reply_term: Term,
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Reply to a `'$gen_call'`, then hibernate while waiting for the next
    /// message.
    ReplyHibernate {
        /// The envelope to reply to.
        envelope: GenCallEnvelope,
        /// The reply term.
        reply_term: Term,
        /// The state to retain while hibernating.
        state: S,
    },
    /// Stop the server without sending a reply to the `'$gen_call'` caller.
    ///
    /// The caller hangs waiting for a reply until its timeout fires.
    /// OTP reference: `gen_server.erl:2561-2562`. `{ok, {stop, Reason, NState}}`
    /// terminates without sending a reply to the caller.
    StopNoReply {
        /// The exit reason.
        reason: Term,
        /// The final state.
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
/// (`Continue`) or run [`GenServer::terminate`] and exit (`Stop` /
/// `StopWithReply`).
///
/// [`Self::StopWithReply`] leaves termination and the pending reply to the
/// drive loop.
pub enum ApplyResult<S> {
    /// The loop continues with this state.
    Continue(S),
    /// The loop continues with this state and must arm a receive-timeout
    /// `after_ms` out (any reply the outcome carried has already been sent).
    ///
    /// The drive loop threads this into
    /// [`TimeoutTimer::arm`](crate::genserver::TimeoutTimer::arm). A plain
    /// [`Continue`](Self::Continue) leaves the timer untouched, which is correct
    /// both after a real message (whose delivery already cancelled any pending
    /// timeout via [`TimeoutTimer::intercept`](crate::genserver::TimeoutTimer::intercept))
    /// and after a `sys` message (which OTP lets a pending timeout survive).
    ContinueTimeout {
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// The loop should hibernate while waiting for its next message.
    Hibernate(S),
    /// The loop stops with no pending reply; `reason` goes to
    /// [`GenServer::terminate`].
    Stop {
        /// The exit reason.
        reason: Term,
        /// The final state to hand to [`GenServer::terminate`].
        state: S,
    },
    /// The loop stops and must send a deferred reply after terminate.
    ///
    /// Invoke `G::terminate(reason, state)`, then attempt
    /// `substrate.reply_gen_call(&envelope, reply_term)` even if terminate
    /// unwinds. OTP attempts the reply in an `after` clause in `gen_server.erl`.
    /// The driver owns reporting any reply failure during shutdown.
    ///
    /// `envelope` is boxed to keep the variant size comparable to `Stop`
    /// (`GenCallEnvelope` is large; the boxing indirection is negligible since
    /// `ApplyResult` is consumed immediately in the drive loop's match arm).
    StopWithReply {
        /// The envelope to reply to (after terminate completes). Boxed to
        /// reduce the enum's stack footprint.
        envelope: Box<GenCallEnvelope>,
        /// The reply term to send.
        reply_term: Term,
        /// The exit reason for [`GenServer::terminate`].
        reason: Term,
        /// The final state for [`GenServer::terminate`].
        state: S,
    },
}

/// Perform the reply I/O an [`Outcome`] carries and report loop continuation.
///
/// The substrate-neutral reply-application step a custom drive loop reuses: on
/// the reply-bearing variants it calls [`NodeSubstrate::reply_gen_call`];
/// otherwise it is a pure state passthrough. Returns [`ApplyResult`] so the
/// driver knows whether to continue or run `terminate` and stop.
///
/// Immediate replies are best-effort. The helper discards all errors returned
/// by the substrate for those sends. The driver owns the reply attempt for
/// [`ApplyResult::StopWithReply`].
pub fn apply_outcome<St, S: NodeSubstrate>(
    substrate: &mut S,
    outcome: Outcome<St>,
) -> ApplyResult<St> {
    match outcome {
        Outcome::Continue(state) => ApplyResult::Continue(state),
        Outcome::ContinueTimeout { state, after_ms } => {
            ApplyResult::ContinueTimeout { state, after_ms }
        }
        Outcome::Hibernate(state) => ApplyResult::Hibernate(state),
        Outcome::Stop { reason, state } => ApplyResult::Stop { reason, state },
        Outcome::StopNoReply { reason, state } => ApplyResult::Stop { reason, state },
        Outcome::Reply {
            envelope,
            reply_term,
            state,
        } => {
            let _ = substrate.reply_gen_call(&envelope, reply_term);
            ApplyResult::Continue(state)
        }
        Outcome::ReplyTimeout {
            envelope,
            reply_term,
            state,
            after_ms,
        } => {
            // Send the reply now (fire-and-forget), then hand the timeout to the
            // drive loop to arm -- OTP arms the `after` only once the reply has
            // been sent and the loop re-entered.
            let _ = substrate.reply_gen_call(&envelope, reply_term);
            ApplyResult::ContinueTimeout { state, after_ms }
        }
        Outcome::ReplyHibernate {
            envelope,
            reply_term,
            state,
        } => {
            let _ = substrate.reply_gen_call(&envelope, reply_term);
            ApplyResult::Hibernate(state)
        }
        Outcome::StopWithReply {
            envelope,
            reply_term,
            reason,
            state,
        } => {
            // Do NOT send the reply here. OTP's gen_server guarantees
            // terminate runs first; the reply fires in the `after` clause
            // (gen_server.erl:2511-2516):
            //
            //   try terminate(Reason, ...) after reply(From, Reply, ...) end
            //
            // Return StopWithReply so the drive loop can call G::terminate
            // first and then send the reply.
            ApplyResult::StopWithReply {
                envelope: Box::new(envelope),
                reply_term,
                reason,
                state,
            }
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
