//! The async RPC driver and the shared [`drive_loop`] function.
//!
//! The driver owns the [`Rpc`] state machine (not the caller) because `Rpc` is
//! `!Sync`. All pending-id allocation happens inside the driver via
//! [`DriverCmd::IssueCall`]; the allocated id is returned on a side-channel
//! oneshot so callers can issue a `Cancel` if the call times out.

use std::collections::{HashMap, VecDeque};
use std::num::NonZeroUsize;

use rizer_erldist::{AsyncAdapter, DistEvent, DistMessage};
use rizer_etf::Term;
use rizer_rpc::{PendingId, Rpc, Status};
use rizer_symbols::Atom;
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
    /// Default: [`DEFAULT_MAX_OUTBOUND_PER_STEP`].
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
        /// Where to deliver the reply status when the call resolves.
        reply_tx: oneshot::Sender<Status>,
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
    wakers: HashMap<PendingId, oneshot::Sender<Status>>,
    /// Outbound messages produced by `issue_call` and waiting to be sent.
    pending_sends: VecDeque<DistMessage>,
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
            pending_sends: VecDeque::new(),
            config,
            step_count: 0,
        }
    }

    /// Register a pending-call waker.
    ///
    /// The driver routes the matching reply to `reply_tx` when
    /// `Rpc::on_event` resolves the [`PendingId`].
    pub fn register(&mut self, pending_id: PendingId, reply_tx: oneshot::Sender<Status>) {
        self.wakers.insert(pending_id, reply_tx);
    }

    /// Cancel a pending call: drop the waker and call `Rpc::cancel(id)`.
    ///
    /// Idempotent: calling with an unknown id is a no-op.
    pub fn cancel(&mut self, pending_id: PendingId) {
        self.wakers.remove(&pending_id);
        self.rpc.cancel(pending_id);
    }

    /// Issue an `rpc:call`, register the waker, and enqueue the outbound
    /// message.
    ///
    /// Returns the allocated [`PendingId`] so the caller can later issue a
    /// `cancel` if needed. The outbound message is drained by the next
    /// `step()` call within the bounded-outbound budget.
    pub fn issue_call(
        &mut self,
        module: Atom,
        function: Atom,
        args: Term,
        reply_tx: oneshot::Sender<Status>,
    ) -> PendingId {
        let (pending_id, msg) = self.rpc.call(module, function, args);
        self.wakers.insert(pending_id, reply_tx);
        self.pending_sends.push_back(msg);
        pending_id
    }

    /// Run one inbound-event cycle plus bounded outbound sends, then yield.
    ///
    /// The caller (pool / node task) calls `step()` in a loop interleaved
    /// with command intake via `tokio::select!`. Each call:
    ///
    /// 1. Awaits the adapter's `poll()` for inbound events.
    /// 2. Feeds each event through `Rpc::on_event`; for events that resolve a
    ///    pending id, fires the registered waker.
    /// 3. Drains up to `max_outbound_per_step` auto-reply messages from the
    ///    `Rpc` outbound queue via the adapter's `send()`.
    /// 4. Drains up to `max_outbound_per_step` caller-enqueued outbound
    ///    messages via the adapter's `send()` (shared budget with step 3).
    ///
    /// On a `Closed` event all pending wakers are notified with
    /// [`Status::Unknown`] and the driver returns [`StepResult::Closed`]. On
    /// an adapter error the driver returns [`StepResult::AdapterError`].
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
                self.drain_wakers_closed();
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
                closed_reason = Some(ClosedReason::from(*reason));
            }
        }

        // 3 + 4. Drain outbound queues (bounded, shared budget).
        let mut sent = 0;

        // Rpc auto-replies (noproc MONITOR_P_EXIT, etc.).
        while sent < self.config.max_outbound_per_step {
            let Some(msg) = self.rpc.take_outbound() else {
                break;
            };
            if let Err(e) = self.adapter.send(msg).await {
                self.drain_wakers_closed();
                return StepResult::AdapterError(Box::new(e));
            }
            sent += 1;
        }

        // Caller-enqueued outbound messages (from issue_call).
        while sent < self.config.max_outbound_per_step {
            let Some(msg) = self.pending_sends.pop_front() else {
                break;
            };
            if let Err(e) = self.adapter.send(msg).await {
                self.drain_wakers_closed();
                return StepResult::AdapterError(Box::new(e));
            }
            sent += 1;
        }

        if let Some(reason) = closed_reason {
            self.drain_wakers_closed();
            return StepResult::Closed { reason };
        }

        StepResult::Continue
    }

    /// Cleanly shut down the driver, notifying all pending wakers with
    /// [`Status::Unknown`].
    pub async fn shutdown(mut self) {
        self.drain_wakers_closed();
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
        let _ = tx.send(status);
    }

    // Drain all pending wakers with Status::Unknown (NodeDown semantics).
    fn drain_wakers_closed(&mut self) {
        for (_id, tx) in self.wakers.drain() {
            let _ = tx.send(Status::Unknown);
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
/// Both [`AsyncClient`](crate::AsyncClient) and `rizer-dist-pool-tokio`'s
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
        tokio::select! {
            biased;

            cmd = cmd_rx.recv() => {
                match cmd {
                    None | Some(DriverCmd::Shutdown) => {
                        driver.drain_wakers_closed();
                        emit_closed(&events_tx, ClosedReason::Graceful);
                        return;
                    }
                    Some(DriverCmd::IssueCall { module, function, args, reply_tx, id_tx }) => {
                        let pending_id = driver.issue_call(module, function, args, reply_tx);
                        let _ = id_tx.send(pending_id);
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
                            .map(|r| ClosedReason::from(*r))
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
