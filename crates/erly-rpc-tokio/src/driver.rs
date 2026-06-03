//! The async RPC driver and the shared [`drive_loop`] function.
//!
//! The driver owns the [`Rpc`] state machine (not the caller) because `Rpc` is
//! `!Sync`. All pending-id allocation happens inside the driver via
//! [`DriverCmd::IssueCall`]; the allocated id is returned on a side-channel
//! oneshot so callers can issue a `Cancel` if the call times out.

use std::collections::HashMap;
use std::num::NonZeroUsize;

use erly_erldist::{AsyncAdapter, DistEvent};
use erly_etf::Term;
use erly_rpc::{PendingId, Rpc, Status};
use erly_symbols::Atom;
use tokio::sync::{mpsc, oneshot};

use crate::error::ClosedReason;

/// Maximum outbound messages drained per [`AsyncRpcDriver::step`] call when
/// using the default [`DriverConfig`].
pub const DEFAULT_MAX_OUTBOUND_PER_STEP: usize = 64;

/// Result of one [`AsyncRpcDriver::step`] call.
#[derive(Debug)]
pub enum StepResult {
    /// The connection is still live; call `step()` again.
    Continue,
    /// The peer connection closed. All pending wakers have been notified.
    Closed {
        /// The OTP nodedown reason.
        reason: ClosedReason,
    },
    /// The adapter returned an error on `poll()` or `send()`.
    AdapterError(Box<dyn std::error::Error + Send + Sync>),
}

/// Configuration for [`AsyncRpcDriver`].
pub struct DriverConfig {
    /// Maximum outbound messages drained per [`AsyncRpcDriver::step`] call.
    /// Bounds command-intake latency under a large outbound burst.
    /// Default: `DEFAULT_MAX_OUTBOUND_PER_STEP`.
    pub max_outbound_per_step: usize,
    /// How proactively `step()` cleans up pending entries whose
    /// `oneshot::Receiver` has been dropped.
    pub proactive_cancel: ProactiveCancel,
}

impl Default for DriverConfig {
    fn default() -> Self {
        Self {
            max_outbound_per_step: DEFAULT_MAX_OUTBOUND_PER_STEP,
            proactive_cancel: ProactiveCancel::OnDispatch,
        }
    }
}

/// When the driver proactively cleans up pending wakers whose receiver dropped.
pub enum ProactiveCancel {
    /// Check `waker.is_closed()` only when the waker would be fired (on reply
    /// dispatch). O(1) per dispatch; tombstones linger on `Rpc` until cancel
    /// or shutdown for never-replied cancelled calls.
    OnDispatch,
    /// Sweep every Nth `step()` call. O(pending) per sweep.
    EveryNthStep(NonZeroUsize),
    /// Never proactively scan. Tombstones cleared only on explicit cancel or
    /// shutdown.
    Off,
}

/// How a pending RPC call resolved, delivered to the caller's waker oneshot.
///
/// The driver routes one of these to each registered waker. The normal path
/// delivers [`CallOutcome::Reply`]; a connection close before the reply
/// arrives delivers [`CallOutcome::Closed`] carrying the real OTP nodedown
/// reason.
///
/// `Status` alone cannot carry the close reason -- it is the sans-io
/// `erly-rpc` correlation result, with no notion of *why* the channel went
/// down. The driver wraps it so the per-call client
/// ([`AsyncClient::run_rpc`](crate::AsyncClient::run_rpc)) can surface the
/// granular reason (`NetTickTimeout` / `Graceful` / `SendNetTickFailed`)
/// instead of always assuming `ConnectionClosed`.
#[derive(Debug)]
pub enum CallOutcome {
    /// The correlation state machine resolved the call. Normally
    /// [`Status::Ready`]; a reply that raced a connection close is still
    /// delivered here (reply-wins).
    Reply(Status),
    /// The connection closed before a reply arrived, carrying the resolved
    /// nodedown reason.
    Closed(ClosedReason),
}

/// Command sent to the [`AsyncRpcDriver`] via the command channel.
///
/// The driver task owns the [`Rpc`] state machine and allocates pending ids
/// internally. All pending-id allocation happens via [`DriverCmd::IssueCall`];
/// the allocated id is returned on `id_tx` so callers can issue a `Cancel`
/// if the operation times out.
pub enum DriverCmd {
    /// Encode and issue an `rpc:call`. The driver allocates a [`PendingId`]
    /// internally, registers `reply_tx`, and enqueues the outbound message.
    IssueCall {
        /// Remote module atom.
        module: Atom,
        /// Remote function atom.
        function: Atom,
        /// Argument list term.
        args: Term,
        /// Where to deliver the call outcome when the call resolves.
        reply_tx: oneshot::Sender<CallOutcome>,
        /// Where to deliver the allocated pending id for cancellation.
        id_tx: oneshot::Sender<PendingId>,
    },
    /// Cancel a pending call: drop the waker and call `Rpc::cancel(id)`.
    Cancel {
        /// The pending id to cancel.
        pending_id: PendingId,
    },
    /// Request clean shutdown.
    Shutdown,
}

/// Events emitted by the driver task to its host.
pub enum DriverEvent {
    /// The peer connection closed.
    Closed {
        /// The OTP nodedown reason.
        reason: ClosedReason,
    },
}

/// Per-peer async RPC driver.
///
/// Holds an [`AsyncAdapter`], the [`Rpc`] correlation state machine, a waker
/// map from [`PendingId`] to reply oneshots, and an outbound queue. The host
/// task (pool / node task, or the [`AsyncClient`](crate::AsyncClient) standalone
/// wrapper) calls [`step()`](AsyncRpcDriver::step) in a loop interleaved with
/// command intake.
///
/// The driver does NOT spawn its own task by default; the pool / node tier
/// owns task spawning. For the standalone case, use
/// [`AsyncClient::spawn`](crate::AsyncClient::spawn).
pub struct AsyncRpcDriver<A: AsyncAdapter> {
    adapter: A,
    rpc: Rpc,
    wakers: HashMap<PendingId, oneshot::Sender<CallOutcome>>,
    config: DriverConfig,
    step_count: usize,
}

impl<A: AsyncAdapter> AsyncRpcDriver<A> {
    /// Build a driver from an adapter and an [`Rpc`] state machine using the
    /// default [`DriverConfig`].
    pub fn new(adapter: A, rpc: Rpc) -> Self {
        Self::with_config(adapter, rpc, DriverConfig::default())
    }

    /// Build a driver with explicit configuration.
    pub fn with_config(adapter: A, rpc: Rpc, config: DriverConfig) -> Self {
        Self {
            adapter,
            rpc,
            wakers: HashMap::new(),
            config,
            step_count: 0,
        }
    }

    /// Cancel a pending call: drop the waker and call `Rpc::cancel(id)`.
    ///
    /// Idempotent: calling with an unknown id is a no-op.
    pub fn cancel(&mut self, pending_id: PendingId) {
        self.wakers.remove(&pending_id);
        self.rpc.cancel(pending_id);
    }

    /// Issue an `rpc:call`, register the waker, and put the request on the
    /// wire **before** returning.
    ///
    /// Returns the allocated [`PendingId`] so the caller can later issue a
    /// `cancel` if needed. The request message is sent through the adapter
    /// synchronously here rather than enqueued for a later `step()`: a
    /// caller's per-call timeout starts the instant this returns, so OTP
    /// faithfulness requires the message to already be on the wire (OTP starts
    /// the `gen:call` deadline only after the request is sent). Deferring the
    /// send behind the bounded-outbound budget could let the timer expire
    /// while the request is still queued locally -- a false timeout.
    ///
    /// The allocated [`PendingId`] is always returned (so the loop can hand it
    /// to the caller and let the registered waker carry the outcome). On a
    /// send failure the second tuple element is `Err`: the loop resolves the
    /// connection as node-down, which drains this call's waker with
    /// [`CallOutcome::Closed`] -- mirroring `erly-rpc-blocking`'s issue path,
    /// where a failed send surfaces as node-down rather than leaving an
    /// orphaned pending entry a late reply could resurrect.
    pub async fn issue_call(
        &mut self,
        module: Atom,
        function: Atom,
        args: Term,
        reply_tx: oneshot::Sender<CallOutcome>,
    ) -> (PendingId, Result<(), A::Error>) {
        let (pending_id, msg) = self.rpc.call(module, function, args);
        self.wakers.insert(pending_id, reply_tx);
        let send_result = self.adapter.send(msg).await;
        (pending_id, send_result)
    }

    /// Run one inbound-event cycle plus bounded outbound sends, then yield.
    ///
    /// The caller (pool / node task) calls `step()` in a loop interleaved
    /// with command intake via `tokio::select!`. Each call:
    ///
    /// 1. Awaits the adapter's `poll()` for inbound events.
    /// 2. Feeds each event through `Rpc::on_event`; for events that resolve a
    ///    pending id, fires the registered waker.
    /// 3. Drains up to `max_outbound_per_step` `Rpc` auto-reply messages
    ///    (e.g. `noproc` MONITOR_P_EXIT) via the adapter's `send()`. Caller
    ///    `rpc:call` requests are not drained here -- they go straight to the
    ///    wire in [`issue_call`](Self::issue_call).
    ///
    /// On a `Closed` event (or an adapter `poll` / `send` error) the driver
    /// resolves the `Rpc` state machine via `Rpc::on_disconnect` and notifies
    /// all still-pending wakers with [`CallOutcome::Closed`] carrying the
    /// resolved nodedown reason. A reply that already arrived and raced the
    /// close is still delivered as [`CallOutcome::Reply`] (reply-wins,
    /// mirroring OTP `gen:call`'s reply-arm-before-`noconnection`-DOWN and
    /// `erly-rpc-blocking`'s drive loop). The driver then returns
    /// [`StepResult::Closed`] or [`StepResult::AdapterError`].
    ///
    /// Cancellation propagation: when [`ProactiveCancel::EveryNthStep`] is
    /// configured, this method sweeps all wakers for closed receivers on the
    /// Nth step.
    pub async fn step(&mut self) -> StepResult {
        self.step_count += 1;

        // Proactive sweep (if configured).
        if let ProactiveCancel::EveryNthStep(n) = &self.config.proactive_cancel
            && self.step_count.is_multiple_of(n.get())
        {
            self.sweep_cancelled_wakers();
        }

        // 1. Poll the adapter for inbound events.
        let events = match self.adapter.poll().await {
            Ok(evs) => evs,
            Err(e) => {
                self.close_and_drain_wakers();
                return StepResult::AdapterError(Box::new(e));
            }
        };

        // 2. Feed events through Rpc, fire wakers on resolution.
        let mut closed_reason: Option<ClosedReason> = None;
        for ev in &events {
            if let Some(pending_id) = self.rpc.on_event(ev) {
                self.dispatch_waker(pending_id);
            }
            if let DistEvent::Closed { reason } = ev {
                closed_reason = Some(ClosedReason::from(reason.clone()));
            }
        }

        // Honour a close before draining outbound: once the channel is gone,
        // a queued `send` would only fail with the adapter's own closed error,
        // surfacing as a misleading `AdapterError` instead of `Closed`. The
        // blocking sibling short-circuits the same way (`erly-rpc-blocking`
        // drive loop checks `close_reason()` before sending queued outbound).
        // `on_event(Closed)` already ran `Rpc::on_disconnect`, so the surviving
        // wakers (including any preserved reply) drain with the event's reason.
        if let Some(reason) = closed_reason {
            self.drain_wakers_closed(reason);
            return StepResult::Closed { reason };
        }

        // 3. Drain the `Rpc` outbound queue (bounded).
        //
        // The only outbound shape here is `Rpc` auto-replies (a `noproc`
        // MONITOR_P_EXIT answering a peer monitor against our synthesised
        // `self_pid`). Caller `rpc:call` requests are NOT queued here -- they
        // go straight to the wire in `issue_call` so the caller's timeout
        // starts only after the request is sent (see `issue_call`).
        let mut sent = 0;
        while sent < self.config.max_outbound_per_step {
            let Some(msg) = self.rpc.take_outbound() else {
                break;
            };
            if let Err(e) = self.adapter.send(msg).await {
                self.close_and_drain_wakers();
                return StepResult::AdapterError(Box::new(e));
            }
            sent += 1;
        }

        StepResult::Continue
    }

    /// Cleanly shut down the driver, notifying all pending wakers that the
    /// connection is gone ([`CallOutcome::Closed`] with
    /// [`ClosedReason::Graceful`]).
    pub async fn shutdown(mut self) {
        self.drain_wakers_closed(ClosedReason::Graceful);
    }

    // Dispatch a waker for a resolved pending id.
    fn dispatch_waker(&mut self, pending_id: PendingId) {
        let Some(tx) = self.wakers.remove(&pending_id) else {
            return;
        };
        if let ProactiveCancel::OnDispatch = self.config.proactive_cancel
            && tx.is_closed()
        {
            // Receiver dropped; cancel the Rpc entry.
            self.rpc.cancel(pending_id);
            return;
        }
        let status = self.rpc.poll(pending_id);
        let _ = tx.send(CallOutcome::Reply(status));
    }

    // Resolve the `Rpc` state machine on a transport failure, then drain
    // surviving wakers. Used on the adapter `poll` / `send` error paths
    // where -- unlike a `DistEvent::Closed` -- the state machine has not yet
    // observed a close. The reason is read from `Rpc::close_reason()` if a
    // prior `Closed` event set it; absent that (a bare send / poll failure),
    // it falls back to `ConnectionClosed` (a failed transport op is a lost
    // connection). `Rpc::on_disconnect` then flushes the in-flight pendings
    // (preserving any already-`Ready` reply); the adapter error itself
    // remains the typed `StepResult::AdapterError` source.
    fn close_and_drain_wakers(&mut self) {
        let reason = self
            .rpc
            .close_reason()
            .map(|r| ClosedReason::from(r.clone()))
            .unwrap_or(ClosedReason::ConnectionClosed);
        let _ = self.rpc.on_disconnect();
        self.drain_wakers_closed(reason);
    }

    // Drain all pending wakers on a connection close.
    //
    // Reply-wins: a reply that already resolved to `Status::Ready` (preserved
    // across `Rpc::on_disconnect`) is delivered as [`CallOutcome::Reply`];
    // every other waker receives [`CallOutcome::Closed`] carrying `reason`.
    // This mirrors `erly-rpc-blocking`'s drive loop, where a reply that raced
    // the close still wins (OTP `gen:call` selects the reply arm before the
    // `noconnection` DOWN).
    fn drain_wakers_closed(&mut self, reason: ClosedReason) {
        for (id, tx) in self.wakers.drain() {
            let outcome = match self.rpc.poll(id) {
                Status::Ready(reply) => CallOutcome::Reply(Status::Ready(reply)),
                _ => CallOutcome::Closed(reason),
            };
            let _ = tx.send(outcome);
        }
    }

    // Sweep all wakers for closed receivers and cancel their Rpc entries.
    fn sweep_cancelled_wakers(&mut self) {
        let cancelled: Vec<PendingId> = self
            .wakers
            .iter()
            .filter(|(_, tx)| tx.is_closed())
            .map(|(id, _)| *id)
            .collect();
        for id in cancelled {
            self.wakers.remove(&id);
            self.rpc.cancel(id);
        }
    }
}

// ---------------------------------------------------------------------------
// Shared drive loop
// ---------------------------------------------------------------------------

/// The canonical driver loop.
///
/// Both [`AsyncClient`](crate::AsyncClient) and `erly-dist-pool-tokio`'s
/// per-peer tasks call this; defining it once prevents duplicated select logic.
///
/// The loop interleaves command intake (from `cmd_rx`) with one `step()` call
/// per iteration. On shutdown (via [`DriverCmd::Shutdown`] or adapter close)
/// the loop optionally emits [`DriverEvent::Closed`] on `events_tx` before
/// returning.
///
/// `events_tx` is optional: pass `None` when the host does not need lifecycle
/// events (e.g. a standalone [`AsyncClient`](crate::AsyncClient) that only
/// cares about per-call oneshot results).
pub async fn drive_loop<A: AsyncAdapter>(
    mut driver: AsyncRpcDriver<A>,
    mut cmd_rx: mpsc::Receiver<DriverCmd>,
    events_tx: Option<mpsc::Sender<DriverEvent>>,
) {
    let emit_closed = |events_tx: &Option<mpsc::Sender<DriverEvent>>, reason: ClosedReason| {
        if let Some(tx) = events_tx {
            let _ = tx.try_send(DriverEvent::Closed { reason });
        }
    };

    loop {
        // No `biased;`: command intake and `step()` are polled in random
        // order each iteration. A biased select drained `cmd_rx` first, so a
        // sustained command stream could starve `step()` and delay inbound
        // processing -- notably the `MONITOR_P_EXIT/noproc` auto-replies a
        // peer waits on (a monitor against our synthesised `self_pid`), which
        // would hang that peer. Fairness has no command-priority invariant to
        // violate: `Shutdown` still drains wakers and returns, and `step()`
        // parks rather than busy-looping when the adapter has no events.
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    None | Some(DriverCmd::Shutdown) => {
                        driver.drain_wakers_closed(ClosedReason::Graceful);
                        emit_closed(&events_tx, ClosedReason::Graceful);
                        return;
                    }
                    Some(DriverCmd::IssueCall { module, function, args, reply_tx, id_tx }) => {
                        // Put the request on the wire before returning the id:
                        // the caller starts its timeout the instant it has the
                        // id, so the message must already be sent (OTP starts
                        // the `gen:call` deadline only after the request is on
                        // the wire). Hand the id back regardless of send
                        // outcome so the caller proceeds to await its reply
                        // oneshot; on a send failure the node-down drain below
                        // delivers `CallOutcome::Closed` on that same oneshot.
                        let (pending_id, send_result) =
                            driver.issue_call(module, function, args, reply_tx).await;
                        let _ = id_tx.send(pending_id);
                        if send_result.is_err() {
                            // Resolve the connection as node-down (preserving
                            // any already-Ready entry) and drain the waker, so
                            // the caller sees `NodeDown` rather than a stuck
                            // call, then tear the loop down with the reason.
                            driver.close_and_drain_wakers();
                            let reason = driver.rpc.close_reason()
                                .map(|r| ClosedReason::from(r.clone()))
                                .unwrap_or(ClosedReason::ConnectionClosed);
                            emit_closed(&events_tx, reason);
                            return;
                        }
                    }
                    Some(DriverCmd::Cancel { pending_id }) => {
                        driver.cancel(pending_id);
                    }
                }
            }

            result = driver.step() => {
                match result {
                    StepResult::Continue => {}
                    StepResult::Closed { reason } => {
                        emit_closed(&events_tx, reason);
                        return;
                    }
                    StepResult::AdapterError(_) => {
                        let reason = driver.rpc.close_reason()
                            .map(|r| ClosedReason::from(r.clone()))
                            .unwrap_or(ClosedReason::ConnectionClosed);
                        emit_closed(&events_tx, reason);
                        return;
                    }
                }
            }
        }
    }
}

// ClosedReason conversions are defined in error.rs.
