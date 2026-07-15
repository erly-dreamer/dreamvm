//! The async gen_server drive loop and [`spawn_genserver`] entry point.
//!
//! [`spawn_genserver`] is the async entry point: it allocates a pid via the
//! substrate seam, runs `G::init`, and spawns the drive loop as a tokio
//! task. The drive loop awaits mailbox and node events via `tokio::select!`,
//! converts each into a `SubstrateEvent`, and threads it through the
//! substrate-neutral [`classify`] + [`apply_outcome`] from `erly-genserver-core`
//! with `.await` on each callback. A foreign runtime writes its own loop
//! over the same core functions; only the waiting differs.
//!
//! [`handle_node_event`] is the helper for consumers writing their own drive
//! loops: it maps `NodeEvent::PeerConnected` / `PeerDisconnected` onto
//! `SubstrateEvent::NodeUp` / `NodeDown`, then threads them through
//! [`classify`] + [`apply_outcome`] exactly as mailbox events are. Other
//! `NodeEvent` variants are silently ignored.

use std::future::Future;

use erly_etf::Term;
use erly_genserver_core::{
    ApplyResult, CallReply, CastReply, Dispatch, GenServerError, InfoReply, Outcome, SysReply,
    Timeout, TimeoutTimer, TimerVerdict, apply_outcome, classify, outcome_from_call_reply,
    outcome_from_cast_reply, outcome_from_info_reply, outcome_from_sys_reply,
};
use erly_node_substrate::{GenCallEnvelope, NodeSubstrate, SubstrateEvent, SystemMessage};
use erly_node_tokio::{AsyncMailbox, MailboxEvent, Node, NodeEvent, node_down_reason_term};
use erly_symbols::{Atom, Pid};

fn normal_atom() -> Term {
    Term::Atom(Atom::from_utf8(b"normal").expect("static atom"))
}

// ---------------------------------------------------------------------------
// AsyncGenServer trait
// ---------------------------------------------------------------------------

/// Callback trait for an async gen_server-style process.
///
/// Implement this trait and call [`spawn_genserver`] to host the process as a
/// tokio task. The drive loop calls these callbacks for each inbound event.
///
/// # Event routing
///
/// Inbound events are routed through `erly-genserver-core`'s [`classify`]
/// function onto the appropriate callback:
///
/// - `MailboxEvent::GenCall { envelope }` and `SubstrateEvent::GenCall` ->
///   [`handle_call`](Self::handle_call)
/// - `{'$gen_cast', Msg}` decoded from `MailboxEvent::Message` ->
///   [`handle_cast`](Self::handle_cast)
/// - All other messages (raw term, synthesised `{'EXIT',_,_}`,
///   `{'DOWN',_,_,_,_}`, `{nodeup,_}`, `{nodedown,_}`) ->
///   [`handle_info`](Self::handle_info)
/// - `SubstrateEvent::SysCall` -> [`handle_sys`](Self::handle_sys)
///
/// # Killed mailbox
///
/// `MailboxEvent::Killed` is intercepted before the `SubstrateEvent::from`
/// conversion (which would map it to `Exit`). When the mailbox is killed,
/// `terminate` is called with the real exit reason and the drive loop exits
/// immediately. This mirrors OTP's `gen_server`, which forwards the parent
/// EXIT signal's reason verbatim to `terminate` rather than routing it
/// through `handle_info`.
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
    /// the loop or `Err(reason)` to abort (the pid is terminated via
    /// `terminate_local` and the task exits).
    fn init(args: Term) -> impl Future<Output = Result<Self::State, Term>> + Send
    where
        Self: Sized;

    /// The receive-timeout to arm immediately after a successful [`init`](Self::init),
    /// OTP's `init` return `{ok, State, Timeout}`.
    ///
    /// Default: [`Timeout::Infinity`] (no init-time timer). This is a pure
    /// decision from the initialised state, so it is **not** async.
    fn init_timeout(_state: &Self::State) -> Timeout
    where
        Self: Sized,
    {
        Timeout::Infinity
    }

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
    /// `{'EXIT', From, Reason}` tuples when `trap_exit` is active, and
    /// synthesised `{'DOWN',_,_,_,_}`, `{nodeup,_}`, `{nodedown,_}` tuples).
    fn handle_info(
        state: Self::State,
        msg: Term,
    ) -> impl Future<Output = InfoReply<Self::State>> + Send
    where
        Self: Sized;

    /// Handle an inbound `sys`-protocol message.
    ///
    /// Default: ignore all sys messages (the peer's `sys:` call times out).
    /// Override to answer `sys:get_state`, `sys:get_status`, etc.
    fn handle_sys(
        state: Self::State,
        _message: SystemMessage,
    ) -> impl Future<Output = SysReply<Self::State>> + Send
    where
        Self: Sized,
    {
        async { SysReply::Ignore { state } }
    }

    /// Called when the server is stopping. `reason` is the stop reason
    /// (e.g., `atom("normal")` for a clean exit, `atom("shutdown")` for a
    /// supervisor-initiated stop, or any term from a `Stop` reply variant).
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
/// 1. Acquires a substrate guard and allocates a fresh local pid, registered
///    under `name` atomically via `NodeSubstrate::spawn_local_named`.
/// 2. Calls `G::init(init_args)`. On failure, tears the process down via
///    `substrate.terminate_local(&pid)` (which unregisters the name AND frees
///    the mailbox slot, matching OTP's `gen_server:init_it/6`) and returns
///    `Err(GenServerError::InitFailed)`. A bare `unregister` would leak the
///    mailbox slot per failed init under a supervisor restart loop.
/// 3. Spawns the drive loop as a tokio task. The task runs until a `Stop`
///    callback variant fires or the mailbox channel is killed or closed.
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
) -> Result<Pid, GenServerError<erly_node_tokio::NodeError>> {
    use erly_node_substrate::{NodeSubstrate, SpawnOptions};

    let options = SpawnOptions { trap_exit: false };
    let (pid, mailbox) = {
        let mut sub = node.substrate().await;
        sub.spawn_local_named(name, options)
            .map_err(GenServerError::Substrate)?
    };

    let state = match G::init(init_args).await {
        Ok(s) => s,
        Err(reason) => {
            // OTP's gen_server:init_it/6 exits the process on init failure
            // (gen_server.erl:2249-2272), freeing the mailbox.
            // `terminate_local` does both unregister + mailbox free; a bare
            // `unregister` would leak one process slot per failed init.
            let mut sub = node.substrate().await;
            sub.terminate_local(&pid);
            return Err(GenServerError::InitFailed { reason });
        }
    };

    let init_timeout = G::init_timeout(&state);
    let node_clone = node.clone();
    let loop_pid = pid.clone();
    tokio::spawn(async move {
        run_drive_loop::<G>(node_clone, loop_pid, mailbox, state, init_timeout).await;
    });

    Ok(pid)
}

// ---------------------------------------------------------------------------
// Drive loop internals
// ---------------------------------------------------------------------------

/// Async dispatch: route one [`SubstrateEvent`] through the [`AsyncGenServer`]
/// callbacks into an [`Outcome`].
///
/// The routing decision comes from core's [`classify`], so this function
/// holds no routing logic of its own: it awaits each callback and packages
/// the result via the appropriate `outcome_from_*` helper.
///
/// Internal to the crate: the convenience driver calls this from inside
/// [`spawn_genserver`]'s task. A custom drive loop over the same core
/// primitives would call [`classify`] and the `outcome_from_*` helpers
/// directly.
pub(crate) async fn dispatch_async<G: AsyncGenServer>(
    event: SubstrateEvent,
    state: G::State,
) -> Outcome<G::State> {
    match classify(event) {
        Dispatch::Call(envelope) => {
            let reply_envelope = envelope.clone();
            outcome_from_call_reply(G::handle_call(state, envelope).await, reply_envelope)
        }
        Dispatch::Cast(msg) => outcome_from_cast_reply(G::handle_cast(state, msg).await),
        Dispatch::Info(msg) => outcome_from_info_reply(G::handle_info(state, msg).await),
        Dispatch::Sys {
            from_pid,
            tag,
            message,
        } => outcome_from_sys_reply(G::handle_sys(state, message).await, from_pid, tag),
        Dispatch::Ignore => Outcome::Continue(state),
    }
}

/// Feed one [`NodeEvent`] (from [`Node::pending_events_notified`] + drain)
/// through the gen_server callbacks, routing peer lifecycle onto
/// `SubstrateEvent::NodeUp` / `NodeDown`.
///
/// - [`NodeEvent::PeerConnected`] -> [`SubstrateEvent::NodeUp`]
/// - [`NodeEvent::PeerDisconnected`] -> [`SubstrateEvent::NodeDown`] with
///   the typed [`erly_node_tokio::NodeDownCause`] lowered to its OTP `nodedown_reason` atom
///   term.
/// - All other variants (SpawnRequest, InboundHandshakeFailed) are silently
///   ignored (`ApplyResult::Continue`).
///
/// Use this from a BYO async drive loop alongside the mailbox drain:
///
/// ```ignore
/// loop {
///     let notified = node.pending_events_notified(); // arm BEFORE drain
///     for ev in node.take_pending_events().await {
///         match handle_node_event::<MyServer>(&node, state, ev).await {
///             ApplyResult::Continue(next) => state = next,
///             ApplyResult::Stop { reason, state } => { MyServer::terminate(reason, state).await; return; }
///         }
///     }
///     tokio::select! {
///         _ = notified => {}
///         ev = mailbox.recv() => { /* dispatch mailbox event */ }
///     }
/// }
/// ```
///
/// The `node` reference is needed by [`apply_outcome`] to send gen_call / sys
/// replies triggered by the gen_server callback.
pub async fn handle_node_event<G: AsyncGenServer>(
    node: &Node,
    state: G::State,
    event: NodeEvent,
) -> ApplyResult<G::State> {
    let substrate_event = match event {
        NodeEvent::PeerConnected { node: peer, .. } => SubstrateEvent::NodeUp(peer),
        NodeEvent::PeerDisconnected { node: peer, reason } => SubstrateEvent::NodeDown {
            node: peer,
            reason: node_down_reason_term(&reason),
        },
        _ => return ApplyResult::Continue(state),
    };
    let outcome = dispatch_async::<G>(substrate_event, state).await;
    let mut sub = node.substrate().await;
    apply_outcome(&mut sub, outcome)
}

async fn run_drive_loop<G: AsyncGenServer>(
    node: Node,
    pid: Pid,
    mut mailbox: AsyncMailbox,
    mut state: G::State,
    init_timeout: Timeout,
) {
    // The receive-timeout tracker. `erly-node-tokio`'s `Node` hosts no timer
    // engine, so any timeout return (init or callback) panics loud at the arm --
    // the leg is usable only on a timer-hosting substrate (DREAM's wheel), which
    // drives its own loop over the same core primitives. See
    // `erly-genserver-blocking::run_drive_loop`.
    let mut timer = TimeoutTimer::new();
    if let Timeout::After { after_ms } = init_timeout {
        let mut sub = node.substrate().await;
        timer.arm(&mut sub, &pid, after_ms);
    }
    loop {
        // Arm the node-event notifier BEFORE draining so a push that arrives
        // between the drain and the select! still wakes us. See
        // `Node::pending_events_notified` for the canonical wakeup-window
        // pattern.
        let notified = node.pending_events_notified();

        // Drain accumulated node events (peer connect/disconnect) first so
        // peer lifecycle reaches the gen_server before the mailbox slice
        // begins -- mirrors the blocking sibling's `node.poll(POLL_SLICE)`
        // step in `erly-genserver-blocking::run_drive_loop`.
        for ev in node.take_pending_events().await {
            match handle_node_event::<G>(&node, state, ev).await {
                ApplyResult::Continue(next) => state = next,
                ApplyResult::ContinueTimeout {
                    state: next,
                    after_ms,
                } => {
                    // A node-event callback returned a timeout. On `Node` (no
                    // wheel) this arm panics loud, same as the mailbox path.
                    let mut sub = node.substrate().await;
                    timer.arm(&mut sub, &pid, after_ms);
                    drop(sub);
                    state = next;
                }
                ApplyResult::Hibernate(next) => {
                    // The task already parks on mailbox.recv and this bridge
                    // has no compactable BEAM heap. Foreign runtimes can use
                    // the distinct result to perform their own compaction.
                    state = next;
                }
                ApplyResult::Stop {
                    reason,
                    state: stopped,
                } => {
                    G::terminate(reason, stopped).await;
                    return;
                }
                ApplyResult::StopWithReply {
                    envelope,
                    reply_term,
                    reason,
                    state: stopped,
                } => {
                    // NodeUp / NodeDown events never yield StopWithReply
                    // (they route to handle_info, which returns InfoReply --
                    // neither cast nor info replies carry a gen_call envelope).
                    // If that ever changes, preserve the same lifecycle
                    // ordering as the mailbox path.
                    G::terminate(reason, stopped).await;
                    let mut sub = node.substrate().await;
                    let _ = sub.reply_gen_call(&envelope, reply_term);
                    return;
                }
            }
        }

        // Wait for either a mailbox event or a new node event -- no polling,
        // no tick-based latency floor.
        tokio::select! {
            result = mailbox.recv() => {
                // Intercept Killed BEFORE the From<MailboxEvent> conversion.
                // A killed mailbox is DEAD -- terminate with the real exit reason and
                // exit the loop. Routing it through SubstrateEvent::from would map
                // Killed -> Exit and send it to handle_info on a dead mailbox.
                // OTP gen_server.erl:2377-2379:
                //   `{'EXIT',Parent,Reason} -> terminate(..., Reason, ...)`
                let substrate_event = match result {
                    Ok(MailboxEvent::Killed { reason, .. }) => {
                        G::terminate(reason, state).await;
                        return;
                    }
                    Ok(ev) => SubstrateEvent::from(ev),
                    Err(_closed) => {
                        G::terminate(normal_atom(), state).await;
                        return;
                    }
                };

                // Arbitrate the event against the pending receive-timeout before
                // dispatch (sync; the guard is dropped before the next await): a
                // stale timer fire is dropped, this server's live fire becomes
                // the synthesised `timeout` info message, and any other message
                // cancels a pending timeout (OTP decode_msg, gen_server.erl:2373-2388).
                let verdict = {
                    let mut sub = node.substrate().await;
                    timer.intercept(&mut sub, &pid, substrate_event)
                };
                let substrate_event = match verdict {
                    TimerVerdict::Stale => continue,
                    TimerVerdict::Deliver(ev) => *ev,
                };

                let outcome = dispatch_async::<G>(substrate_event, state).await;

                // Apply via a transient substrate guard; apply_outcome is sync.
                // Acquire and drop the guard inside a block -- never hold it across
                // an await.
                let applied = {
                    let mut sub = node.substrate().await;
                    apply_outcome(&mut sub, outcome)
                };

                match applied {
                    ApplyResult::Continue(next) => state = next,
                    ApplyResult::ContinueTimeout {
                        state: next,
                        after_ms,
                    } => {
                        let mut sub = node.substrate().await;
                        timer.arm(&mut sub, &pid, after_ms);
                        drop(sub);
                        state = next;
                    }
                    ApplyResult::Hibernate(next) => {
                        state = next;
                    }
                    ApplyResult::Stop {
                        reason,
                        state: stopped,
                    } => {
                        G::terminate(reason, stopped).await;
                        return;
                    }
                    // OTP gen_server.erl:2511-2516:
                    //   try terminate(Reason, ...) after reply(From, Reply, ...) end
                    // Terminate runs first; the reply fires in the `after`
                    // clause whether or not terminate raises.
                    ApplyResult::StopWithReply {
                        envelope,
                        reply_term,
                        reason,
                        state: stopped,
                    } => {
                        G::terminate(reason, stopped).await;
                        let mut sub = node.substrate().await;
                        let _ = sub.reply_gen_call(&envelope, reply_term);
                        return;
                    }
                }
            }
            _ = notified => {
                // A NodeEvent was pushed; loop back to drain + dispatch.
            }
        }
    }
}
