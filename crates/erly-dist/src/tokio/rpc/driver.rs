//! The async RPC driver and the shared [`drive_loop`] function.
//!
//! The driver owns the [`Rpc`] state machine (not the caller) so that all
//! pending-id allocation happens inside the driver via
//! [`DriverCmd::IssueCall`]; the allocated id is returned on a side-channel
//! oneshot so callers can issue a `Cancel` if the call times out.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::Arc;

use crate::rpc::{ErpcOptions, PendingId, Rpc, SpawnNotNegotiated, Status};
use crate::{AsyncAdapter, DistEvent, DistMessage, EnqueueError};
use ::tokio::sync::{Notify, mpsc, oneshot};
use erly_etf::Term;
use erly_symbols::Atom;

use crate::tokio::rpc::error::ClosedReason;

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
    /// Bounds command-intake latency under a large outbound burst. The
    /// budget covers deferred re-offers and auto-replies together, and each
    /// stop is terminal for the step: a refusal or an exhausted budget ends
    /// the drain, so `0` disables outbound draining entirely -- deferred
    /// requests and auto-replies are never offered to the adapter. Use a
    /// positive value wherever outbound progress is expected.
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

/// Bounded poll wait while deferred outbound requests are waiting for adapter
/// buffer space, so retry progress does not stall behind a quiet peer's full
/// `net_ticktime` poll window.
const DEFERRED_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);

/// When the driver proactively cleans up pending wakers whose receiver dropped.
pub enum ProactiveCancel {
    /// Check `waker.is_closed()` when an outcome is dispatched (or when a
    /// deferred request is retried). O(1) per dispatch; for direct
    /// [`AsyncRpcDriver`] callers that drop raw oneshot receivers without
    /// calling [`AsyncRpcDriver::cancel`], never-replied entries linger until
    /// disconnect or shutdown.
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
/// `Status` alone cannot carry the close reason: it is the sans-io
/// correlation result with no notion of *why* the channel went down. The
/// driver wraps it so the per-call client
/// ([`AsyncClient::run_rpc`](crate::tokio::rpc::AsyncClient::run_rpc)) can surface the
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
    /// An erpc entry point was invoked against an [`Rpc`] constructed with
    /// `spawn_negotiated = false`. The driver fires this outcome on the
    /// per-call waker immediately, without putting any message on the wire;
    /// the caller maps it to
    /// [`DriveError::SpawnNotNegotiated`](crate::tokio::rpc::DriveError::SpawnNotNegotiated).
    SpawnNotNegotiated,
}

/// Command sent to the [`AsyncRpcDriver`] via the command channel.
///
/// The driver task owns the [`Rpc`] state machine and allocates pending ids
/// internally. All pending-id allocation happens via [`DriverCmd::IssueCall`]
/// or [`DriverCmd::IssueErpcCall`]; the allocated id is returned on `id_tx`
/// so callers can issue a `Cancel` if the operation times out.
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
    /// Encode and issue a legacy `rpc:cast` through the remote `rex`
    /// server.
    ///
    /// No [`PendingId`] is allocated and no reply is expected.
    IssueCast {
        /// Remote module atom.
        module: Atom,
        /// Remote function atom.
        function: Atom,
        /// Argument list term.
        args: Term,
    },
    /// Encode and issue an `erpc:call` via the modern `spawn_request` path.
    ///
    /// The driver allocates a [`PendingId`] internally, registers `reply_tx`,
    /// and resolves the request's custody before returning. If the
    /// underlying [`Rpc`] was constructed with `spawn_negotiated = false`,
    /// no message is sent: the driver fires `reply_tx` with
    /// [`CallOutcome::SpawnNotNegotiated`] and `id_tx` with `None`.
    IssueErpcCall {
        /// Remote module atom.
        module: Atom,
        /// Remote function atom.
        function: Atom,
        /// Argument list as a `Vec<Term>` (erpc's arg-list shape); the
        /// driver wraps it as a proper Erlang list term inside the
        /// `SpawnRequest` arg-list.
        args: Vec<Term>,
        /// Per-call erpc options (link, group_leader, priority, max_heap_size).
        options: ErpcOptions,
        /// Where to deliver the call outcome when the call resolves.
        reply_tx: oneshot::Sender<CallOutcome>,
        /// Where to deliver the allocated pending id for cancellation.
        /// Receives `Some(id)` when the call was issued, `None` when the
        /// underlying `Rpc` rejected the call with `SpawnNotNegotiated`.
        id_tx: oneshot::Sender<Option<PendingId>>,
    },
    /// Encode and issue an `erpc:cast` (fire-and-forget).
    ///
    /// No [`PendingId`] is allocated and no reply is expected. The driver
    /// fires `outcome_tx` with the issue outcome: `NotSent` on an adapter
    /// failure, `SpawnNotNegotiated` when the state machine rejected the
    /// verb, and success once the message is held (adapter queue or
    /// deferred queue).
    IssueErpcCast {
        /// Remote module atom.
        module: Atom,
        /// Remote function atom.
        function: Atom,
        /// Argument list as a `Vec<Term>` (erpc's arg-list shape).
        args: Vec<Term>,
        /// Where to deliver the send outcome.
        outcome_tx: oneshot::Sender<Result<(), CastFailure>>,
    },
    /// Cancel a pending call: drop the waker and call `Rpc::cancel(id)`.
    Cancel {
        /// The pending id to cancel.
        pending_id: PendingId,
    },
    /// Request clean shutdown.
    Shutdown,
}

/// Why an `erpc_cast` command could not be issued.
///
/// Delivered via [`DriverCmd::IssueErpcCast`]'s `outcome_tx`. The
/// `SpawnNotNegotiated` case is recoverable: only this one cast is rejected;
/// the driver loop keeps running. The `NotSent` case signals an adapter
/// send failure: the driver treats the connection as node-down (mirrors
/// `IssueCall`'s send-failure path) and tears the loop down.
#[derive(Debug)]
pub enum CastFailure {
    /// The [`Rpc`] was constructed with `spawn_negotiated = false`. erpc
    /// requires `DFLAG_SPAWN` at the underlying handshake.
    SpawnNotNegotiated,
    /// The adapter rejected the send. Carries the resolved nodedown
    /// reason, so the caller's `NodeDown` error names the real close
    /// cause. The driver loop is being torn down; subsequent commands
    /// will surface as `DriverGone`.
    NotSent(ClosedReason),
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
/// task (pool / node task, or the [`AsyncClient`](crate::tokio::rpc::AsyncClient) standalone
/// wrapper) calls [`step()`](AsyncRpcDriver::step) in a loop interleaved with
/// command intake.
///
/// The driver does NOT spawn its own task by default; the pool / node tier
/// owns task spawning. For the standalone case, use
/// [`AsyncClient::spawn`](crate::tokio::rpc::AsyncClient::spawn).
pub struct AsyncRpcDriver<A: AsyncAdapter> {
    adapter: A,
    rpc: Rpc,
    wakers: HashMap<PendingId, oneshot::Sender<CallOutcome>>,
    config: DriverConfig,
    step_count: usize,
    /// Messages the adapter's outbound buffer had no room for, in the order
    /// they were produced, tagged with the pending id of the call that
    /// produced them (`None` for auto-replies and casts, which have no
    /// correlation).
    ///
    /// `Rpc::take_outbound` and `Rpc::call` hand a message over with no way
    /// to put it back, so a refused message is held here and retried at the
    /// top of the next [`step`](AsyncRpcDriver::step). Once this is non-empty
    /// every subsequent message joins it, because distribution is a single
    /// ordered byte stream and a message that jumped the queue would arrive
    /// out of order.
    ///
    /// The tag binds custody of not-yet-admitted work to its call:
    /// [`cancel`](Self::cancel) drops the cancelled call's still-deferred
    /// request so retired work cannot outlive its caller and surface later
    /// as a reply nobody waits on (or a remote execution nobody asked to
    /// keep). A caller that drops its future without sending `Cancel` is
    /// retired the same way when the next [`step`](AsyncRpcDriver::step)
    /// offers the deferred request and finds the call's waker gone.
    /// Bounded in practice by the adapter's own watermark plus the number
    /// of live callers: each caller holds one in-flight request and parks
    /// on its reply oneshot until its own timeout fires, and a timed out
    /// caller cancels, releasing its deferred entry.
    deferred_outbound: std::collections::VecDeque<(Option<PendingId>, DistMessage)>,
    /// Persistent retry deadline for [`Self::deferred_outbound`] preserved
    /// across `tokio::select!` command turns so rapid commands cannot reset
    /// the retry timer and starve deferred admission on a quiet peer.
    deferred_retry_deadline: Option<::tokio::time::Instant>,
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
            deferred_outbound: std::collections::VecDeque::new(),
            deferred_retry_deadline: None,
        }
    }

    fn sync_deferred_retry_deadline(&mut self) {
        if self.deferred_outbound.is_empty() || self.config.max_outbound_per_step == 0 {
            self.deferred_retry_deadline = None;
        } else if self.deferred_retry_deadline.is_none() {
            self.deferred_retry_deadline =
                Some(::tokio::time::Instant::now() + DEFERRED_RETRY_INTERVAL);
        }
    }

    #[cfg(test)]
    pub(crate) fn waker_count(&self) -> usize {
        self.wakers.len()
    }

    #[cfg(test)]
    pub(crate) fn rpc_pending_count(&self) -> usize {
        self.rpc._test_pending_count()
    }

    /// Cancel a pending call: drop the waker, call `Rpc::cancel(id)`, and
    /// retire any still-deferred request the call owns.
    ///
    /// Idempotent: calling with an unknown id is a no-op.
    ///
    /// The deferred-queue sweep is the custody half of cancellation: a
    /// request the adapter refused for backpressure sits in the driver's
    /// deferred queue unadmitted, and a call
    /// that gave up must not have that request surface on the wire after it
    /// -- it would cost a remote execution and a reply that finds no pending
    /// entry. Removing it from the queue preserves FIFO order for the
    /// remaining work: the entry never went out, so the rest keep their
    /// relative order.
    pub fn cancel(&mut self, pending_id: PendingId) {
        self.wakers.remove(&pending_id);
        self.rpc.cancel(pending_id);
        self.deferred_outbound
            .retain(|(id, _)| *id != Some(pending_id));
        self.sync_deferred_retry_deadline();
    }

    /// Queue one outbound message and push whatever the socket will take.
    ///
    /// The driver's single outbound seam. Never awaits: `enqueue` appends to
    /// the adapter's write buffer and `try_flush` moves what it can, leaving
    /// any residual queued. Awaiting a full flush here would park the whole
    /// driver task -- no inbound replies, no ticks, no `Closed` detection --
    /// for as long as the peer declines to read, which wedges the connection
    /// for every other caller sharing it.
    ///
    /// `pending_id` tags the message's owning call (correlated calls pass
    /// their id; casts and auto-replies pass `None`) so that
    /// [`cancel`](Self::cancel) can retire the message while it is still
    /// deferred. A message the adapter's buffer refuses is held in
    /// [`deferred_outbound`](Self::deferred_outbound) and retried next step,
    /// so backpressure delays a call rather than failing it. That is OTP's
    /// behaviour: crossing the `+zdbbl` distribution-buffer busy limit
    /// (`erts_dist_buf_busy_limit`, `erts/emulator/beam/dist.c`) suspends the
    /// sending process rather than returning an error to it, and the caller's
    /// own `gen:call` deadline is what eventually gives up.
    ///
    /// Only a fatal adapter error is an `Err`.
    fn drain_deferred(&mut self, max: usize) -> Result<usize, A::Error> {
        let mut admitted = 0;
        while admitted < max {
            let Some((id, msg)) = self.deferred_outbound.pop_front() else {
                break;
            };
            if let Some(pending_id) = id
                && self.wakers.get(&pending_id).is_none_or(|tx| tx.is_closed())
            {
                // The caller that owns this request dropped its future while
                // the request sat deferred: retire the correlation and skip
                // the message instead of shipping it.
                self.cancel(pending_id);
                continue;
            }
            match self.adapter.enqueue(msg) {
                Ok(()) => admitted += 1,
                Err(EnqueueError::BufferFull { msg, .. }) => {
                    self.deferred_outbound.push_front((id, *msg));
                    break;
                }
                Err(EnqueueError::Fatal(e)) => return Err(e),
            }
        }
        Ok(admitted)
    }

    fn write_out(
        &mut self,
        pending_id: Option<PendingId>,
        msg: DistMessage,
    ) -> Result<(), A::Error> {
        if !self.deferred_outbound.is_empty() {
            // Ordering: something is already waiting, so this message must
            // not overtake it on a single ordered byte stream.
            self.deferred_outbound.push_back((pending_id, msg));
        } else {
            match self.adapter.enqueue(msg) {
                Ok(()) => {}
                Err(EnqueueError::BufferFull { msg, .. }) => {
                    self.deferred_outbound.push_back((pending_id, *msg));
                }
                Err(EnqueueError::Fatal(e)) => return Err(e),
            }
        }
        let flushed = self.adapter.try_flush()?;
        if flushed > 0
            && !self.deferred_outbound.is_empty()
            && self.config.max_outbound_per_step > 0
        {
            let admitted = self.drain_deferred(self.config.max_outbound_per_step)?;
            if admitted > 0 {
                self.adapter.try_flush()?;
            }
        }
        self.sync_deferred_retry_deadline();
        Ok(())
    }

    /// Outbound backlog in two units: the first element is the byte extent
    /// (or, for an adapter whose outbound seam is a message queue, the queue
    /// depth) the adapter still holds; the second is the count of messages
    /// the driver holds in its deferred queue because the adapter refused
    /// them.
    ///
    /// Numbers that keep climbing mean the local producer outpaces the
    /// outbound seam; the counts alone do not say why. The driver keeps
    /// polling inbound throughout, so the connection stays diagnosable;
    /// individual calls resolve through their own timeouts.
    pub fn pending_outbound(&self) -> (usize, usize) {
        (
            self.adapter.pending_write_bytes(),
            self.deferred_outbound.len(),
        )
    }

    /// Issue an `rpc:call`, register the waker, and resolve the request's
    /// custody **before** returning.
    ///
    /// Returns the allocated [`PendingId`] so the caller can later issue a
    /// [`cancel`](Self::cancel) if the call times out. The request is
    /// resolved here rather than deferred to a later [`step`](Self::step):
    /// the caller's per-call timeout starts the instant this returns, and a
    /// successful issue always leaves the request held, either queued in the
    /// adapter's outbound buffer or retained in the driver's deferred queue
    /// behind earlier work. (An existing backlog goes straight to the
    /// deferred queue; a flushed request may already be on the wire.)
    ///
    /// Queued, not drained, mirrors OTP's deadline start:
    /// `gen:call/4` (`do_call/4` in `lib/stdlib/src/gen.erl`) calls
    /// `erlang:send(Process, Msg, [noconnect])` and only then enters its
    /// `receive ... after Timeout`, and for a remote destination that send
    /// goes through `erts_dsig_send` (`erts/emulator/beam/dist.c`), which
    /// appends to the distribution buffer and returns without waiting for the
    /// bytes to reach the socket.
    ///
    /// The allocated [`PendingId`] is always returned so the loop can hand
    /// it to the caller and let the registered waker carry the outcome. On
    /// a fatal adapter failure the second tuple element is `Err`: the loop
    /// resolves the connection as node-down, which drains this call's waker
    /// with [`CallOutcome::Closed`]. Surfacing a failed send as node-down
    /// avoids leaving an orphaned pending entry that a late reply could
    /// resurrect. Backpressure is not a failure and not a distinct outcome:
    /// a message the adapter's buffer refuses is held in the driver's deferred
    /// outbound queue and retried on the next step, the second tuple element
    /// stays `Ok`, and the caller stays parked on its reply oneshot until the
    /// peer drains or its own per-call timeout fires. That mirrors OTP, where
    /// crossing the `+zdbbl` distribution-buffer busy limit suspends the
    /// sending process rather than returning it an error.
    pub async fn issue_call(
        &mut self,
        module: Atom,
        function: Atom,
        args: Term,
        reply_tx: oneshot::Sender<CallOutcome>,
    ) -> (PendingId, Result<(), A::Error>) {
        let (pending_id, msg) = self.rpc.call(module, function, args);
        self.wakers.insert(pending_id, reply_tx);
        let send_result = self.write_out(Some(pending_id), msg);
        (pending_id, send_result)
    }

    /// Issue a legacy `rpc:cast` by queueing its rex request.
    ///
    /// No [`PendingId`] or reply waker is allocated. This is the
    /// runtime-owned send half of
    /// [`AsyncClient::try_rpc_cast`](crate::tokio::rpc::AsyncClient::try_rpc_cast).
    ///
    pub async fn issue_cast(
        &mut self,
        module: Atom,
        function: Atom,
        args: Term,
    ) -> Result<(), A::Error> {
        let msg = self.rpc.cast(module, function, args);
        self.write_out(None, msg)
    }

    /// Issue an `erpc:call` via the modern `spawn_request` path, register
    /// the waker, and resolve the request's custody **before** returning.
    ///
    /// Mirrors [`issue_call`](Self::issue_call): the request is encoded and
    /// resolved here (not deferred to the next `step()`), so the caller's
    /// per-call timeout starts only after a successful issue leaves the
    /// message held, either queued in the adapter's outbound buffer or
    /// retained in the driver's deferred queue. Like `issue_call`,
    /// `write_out` enqueues and then flushes whatever the socket will take;
    /// a residual the transport refuses drains on a later step.
    ///
    /// If the underlying [`Rpc`] was constructed with `spawn_negotiated =
    /// false`, no message is sent: the method fires `reply_tx` with
    /// [`CallOutcome::SpawnNotNegotiated`] itself and returns
    /// `Err(SpawnNotNegotiated)`. The drive loop forwards `None` on `id_tx`
    /// in that case; the caller never has a pending id to cancel.
    ///
    /// On a successful issue the allocated [`PendingId`] is returned (first
    /// tuple element). The send outcome is the second element: `Ok(())`
    /// once the request is held (adapter queue or deferred queue), `Err(_)`
    /// on a fatal adapter failure (the drive loop then drains wakers and
    /// tears down, exactly like `issue_call`).
    pub async fn issue_erpc_call(
        &mut self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
        options: ErpcOptions,
        reply_tx: oneshot::Sender<CallOutcome>,
    ) -> Result<(PendingId, Result<(), A::Error>), SpawnNotNegotiated> {
        let (pending_id, msg) = match self
            .rpc
            .erpc_call_with_options(module, function, args, &options)
        {
            Ok(encoded) => encoded,
            Err(e) => {
                // Fire the waker immediately so the caller's reply_rx
                // resolves to SpawnNotNegotiated instead of a bare
                // oneshot-disconnect that would be indistinguishable from a
                // driver panic.
                let _ = reply_tx.send(CallOutcome::SpawnNotNegotiated);
                return Err(e);
            }
        };
        self.wakers.insert(pending_id, reply_tx);
        let send_result = self.write_out(Some(pending_id), msg);
        Ok((pending_id, send_result))
    }

    /// Issue an `erpc:cast` (fire-and-forget) by resolving its spawn
    /// request's custody.
    ///
    /// No [`PendingId`] is allocated; the cast's worker process exit is
    /// ignored by the state machine (a late `SpawnReply` finds no
    /// `spawn_index` entry and is silently dropped). A successful issue
    /// leaves the cast message held, either queued in the adapter's outbound
    /// buffer or retained in the driver's deferred queue; like every
    /// outbound send, the transport transfer itself completes on the
    /// driver's later flush steps.
    ///
    /// Returns `Ok(Ok(()))` on a successful send, `Ok(Err(_))` on an adapter
    /// send failure (the drive loop tears the connection down), and
    /// `Err(SpawnNotNegotiated)` when the underlying [`Rpc`] was constructed
    /// with `spawn_negotiated = false`.
    pub async fn issue_erpc_cast(
        &mut self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
    ) -> Result<Result<(), A::Error>, SpawnNotNegotiated> {
        let msg: DistMessage = self.rpc.erpc_cast(module, function, args)?;
        Ok(self.write_out(None, msg))
    }

    /// Run one inbound-event cycle plus bounded outbound sends, then yield.
    ///
    /// The caller (a pool or node task) calls `step()` in a loop interleaved
    /// with command intake via `tokio::select!`. Each call:
    ///
    /// 1. Awaits the adapter's `poll()` for inbound events.
    /// 2. Feeds each event through `Rpc::on_event`; for events that resolve a
    ///    pending id, fires the registered waker.
    /// 3. Drains up to `max_outbound_per_step` outbound messages through the
    ///    adapter's `enqueue()`, sharing one budget between the deferred
    ///    queue's re-offers and the `Rpc` auto-replies (for example a
    ///    `noproc` MONITOR_P_EXIT). The first refusal ends the step, and a
    ///    deferred request whose caller dropped its future is retired
    ///    instead of sent. Caller `rpc:call` requests are not drained here;
    ///    they go straight to the wire in [`issue_call`](Self::issue_call).
    ///
    /// On a `Closed` event (or an adapter `poll` / `send` error) the driver
    /// resolves the `Rpc` state machine via `Rpc::on_disconnect` and notifies
    /// all still-pending wakers with [`CallOutcome::Closed`] carrying the
    /// resolved nodedown reason. A reply that already arrived and raced the
    /// close is still delivered as [`CallOutcome::Reply`] (reply-wins: OTP
    /// `gen:call` matches mailbox messages in arrival order, so a reply that
    /// landed before the `noconnection` DOWN is observed first).
    /// The driver then returns [`StepResult::Closed`] or
    /// [`StepResult::AdapterError`].
    ///
    /// When [`ProactiveCancel::EveryNthStep`] is configured, this method also
    /// sweeps all wakers for closed receivers on the Nth step. The counter is
    /// a step-entry cadence: it advances when `step()` begins, before that
    /// step's poll and outbound drain.
    pub async fn step(&mut self) -> StepResult {
        self.step_count += 1;

        // Proactive sweep (if configured).
        if let ProactiveCancel::EveryNthStep(n) = &self.config.proactive_cancel
            && self.step_count.is_multiple_of(n.get())
        {
            self.sweep_cancelled_wakers();
        }

        // 1. Poll the adapter for inbound events. When deferred outbound work
        // is waiting for buffer space, bound the poll wait with the persistent
        // deadline so retry progress does not stall behind a quiet peer's full
        // `net_ticktime` window or reset across `select!` command turns.
        self.sync_deferred_retry_deadline();
        let events = if let Some(deadline) = self.deferred_retry_deadline {
            match ::tokio::time::timeout_at(deadline, self.adapter.poll()).await {
                Ok(Ok(evs)) => evs,
                Ok(Err(e)) => {
                    self.close_and_drain_wakers();
                    return StepResult::AdapterError(Box::new(e));
                }
                Err(_elapsed) => Vec::new(),
            }
        } else {
            match self.adapter.poll().await {
                Ok(evs) => evs,
                Err(e) => {
                    self.close_and_drain_wakers();
                    return StepResult::AdapterError(Box::new(e));
                }
            }
        };

        // 2. Feed events through Rpc, fire wakers on resolution.
        let mut closed_reason: Option<ClosedReason> = None;
        for ev in events {
            // `on_event` takes the event by value so the reply term moves
            // into the pending entry; read the close reason off the borrow
            // first. `NodeDownReason` is a small enum whose only payload is
            // an `Arc`, so this clone is a refcount bump.
            if let DistEvent::Closed { reason } = &ev {
                closed_reason = Some(ClosedReason::from(reason.clone()));
            }
            if let Some(pending_id) = self.rpc.on_event(ev) {
                self.dispatch_waker(pending_id);
            }
        }

        // Honour a close before draining outbound: once the channel is gone,
        // a queued `send` would only fail with the adapter's own closed error,
        // surfacing as a misleading `AdapterError` instead of `Closed`. The
        // blocking sibling short-circuits the same way (`crate::blocking::rpc`
        // drive loop checks `close_reason()` before sending queued outbound).
        // `on_event(Closed)` already ran `Rpc::on_disconnect`, so the surviving
        // wakers (including any preserved reply) drain with the event's reason.
        if let Some(reason) = closed_reason {
            self.drain_wakers_closed(reason);
            return StepResult::Closed { reason };
        }

        // 3. Drain outbound (bounded). Deferred messages are re-offered
        // first -- the deferred queue is FIFO over a single ordered byte
        // stream, so nothing new may overtake it -- and both drain phases
        // share one `max_outbound_per_step` budget: deferred admissions are
        // real outbound work per step, and letting them bypass the cap would
        // stall command intake for the whole synchronous drain on a large
        // backlog. The only messages taken from `Rpc`'s own queue are
        // auto-replies (a `noproc` MONITOR_P_EXIT answering a peer monitor
        // against our synthesised `self_pid`); caller `rpc:call` requests
        // are NOT queued there -- they go straight to the wire in
        // [`issue_call`](Self::issue_call) so the caller's timeout starts
        // only after the request is sent.
        // Reclaim any newly writable socket buffer space BEFORE re-offering
        // deferred messages so freed capacity is used in this same step.
        if !self.deferred_outbound.is_empty()
            && self.config.max_outbound_per_step > 0
            && let Err(e) = self.adapter.try_flush()
        {
            self.close_and_drain_wakers();
            return StepResult::AdapterError(Box::new(e));
        }

        let mut sent = match self.drain_deferred(self.config.max_outbound_per_step) {
            Ok(admitted) => admitted,
            Err(e) => {
                self.close_and_drain_wakers();
                return StepResult::AdapterError(Box::new(e));
            }
        };
        while sent < self.config.max_outbound_per_step && self.deferred_outbound.is_empty() {
            // Deferred queue empty: take an auto-reply from the `Rpc`.
            // Held, not dropped, on refusal: `take_outbound` hands the
            // message over with no way to put it back, and an auto-reply is
            // a signal the peer is waiting on. Stop draining; the next step
            // retries.
            let Some(msg) = self.rpc.take_outbound() else {
                break;
            };
            match self.adapter.enqueue(msg) {
                Ok(()) => {}
                Err(EnqueueError::BufferFull { msg, .. }) => {
                    self.deferred_outbound.push_back((None, *msg));
                    break;
                }
                Err(EnqueueError::Fatal(e)) => {
                    self.close_and_drain_wakers();
                    return StepResult::AdapterError(Box::new(e));
                }
            }
            sent += 1;
        }

        // Flush every step, not only when something was enqueued above: a
        // residual left by an earlier partial flush has to drain as the peer
        // catches up, and nothing else drives it.
        if let Err(e) = self.adapter.try_flush() {
            self.close_and_drain_wakers();
            return StepResult::AdapterError(Box::new(e));
        }

        // Advance the retry deadline after completing an outbound drain attempt
        // so any remaining deferred requests wait a fresh interval instead of
        // spinning on an already-expired deadline.
        self.deferred_retry_deadline = None;
        self.sync_deferred_retry_deadline();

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
    // This mirrors the blocking drive loop, where a reply that raced
    // the close still wins (OTP `gen:call` selects the reply arm before the
    // `noconnection` DOWN).
    fn drain_wakers_closed(&mut self, reason: ClosedReason) {
        self.deferred_outbound.clear();
        self.deferred_retry_deadline = None;
        for (id, tx) in self.wakers.drain() {
            let outcome = match self.rpc.poll(id) {
                Status::Ready(reply) => CallOutcome::Reply(Status::Ready(reply)),
                _ => CallOutcome::Closed(reason),
            };
            let _ = tx.send(outcome);
        }
    }

    // Sweep all wakers for closed receivers and cancel their Rpc entries.
    //
    // `retain` over the two fields borrowed separately, rather than
    // collecting the ids first: the map is walked once instead of twice and
    // the sweep no longer allocates on the step path it runs from.
    fn sweep_cancelled_wakers(&mut self) {
        let Self {
            wakers,
            rpc,
            deferred_outbound,
            ..
        } = self;
        wakers.retain(|id, tx| {
            if tx.is_closed() {
                rpc.cancel(*id);
                false
            } else {
                true
            }
        });
        deferred_outbound
            .retain(|(id, _)| id.is_none_or(|pending_id| wakers.contains_key(&pending_id)));
        self.sync_deferred_retry_deadline();
    }
}

// ---------------------------------------------------------------------------
// Shared drive loop
// ---------------------------------------------------------------------------

async fn wait_cancel_overflow(notify: Option<&Notify>) {
    match notify {
        Some(notify) => notify.notified().await,
        None => std::future::pending().await,
    }
}

/// The canonical driver loop.
///
/// [`AsyncClient`](crate::tokio::rpc::AsyncClient) runs this loop on its own
/// task; defining it once prevents duplicated select logic. (The tokio pool's
/// per-peer actor drives its adapter and `Rpc` directly instead, because its
/// closures need `&mut` access to both; see `crate::pool::tokio::actor`.)
///
/// The loop interleaves command intake (from `cmd_rx`) with one `step()` call
/// per iteration. On shutdown (via [`DriverCmd::Shutdown`] or adapter close)
/// the loop optionally emits [`DriverEvent::Closed`] on `events_tx` before
/// returning.
///
/// `events_tx` is optional: pass `None` when the host does not need lifecycle
/// events (e.g. a standalone [`AsyncClient`](crate::tokio::rpc::AsyncClient) that only
/// cares about per-call oneshot results).
pub async fn drive_loop<A: AsyncAdapter>(
    driver: AsyncRpcDriver<A>,
    cmd_rx: mpsc::Receiver<DriverCmd>,
    events_tx: Option<mpsc::Sender<DriverEvent>>,
) {
    drive_loop_with_cancel_overflow(driver, cmd_rx, events_tx, None).await;
}

pub(crate) async fn drive_loop_with_cancel_overflow<A: AsyncAdapter>(
    mut driver: AsyncRpcDriver<A>,
    cmd_rx: mpsc::Receiver<DriverCmd>,
    events_tx: Option<mpsc::Sender<DriverEvent>>,
    cancel_overflow: Option<Arc<Notify>>,
) {
    drive_loop_mut(&mut driver, cmd_rx, events_tx, cancel_overflow).await;
}

pub(crate) async fn drive_loop_mut<A: AsyncAdapter>(
    driver: &mut AsyncRpcDriver<A>,
    mut cmd_rx: mpsc::Receiver<DriverCmd>,
    events_tx: Option<mpsc::Sender<DriverEvent>>,
    cancel_overflow: Option<Arc<Notify>>,
) {
    // `try_send`, not an await: a host that has stopped draining `events_tx`
    // would otherwise hold the driver task open indefinitely at the one point
    // where it is trying to shut down. Dropping the event is safe because it
    // is not the only close signal -- `drive_loop` returns immediately after,
    // dropping `events_tx`, so a host awaiting `events_rx.recv()` observes
    // `None`. `Closed` carries the reason; the channel closing is the fact.
    let emit_closed = |events_tx: &Option<mpsc::Sender<DriverEvent>>, reason: ClosedReason| {
        if let Some(tx) = events_tx {
            let _ = tx.try_send(DriverEvent::Closed { reason });
        }
    };

    loop {
        // No `biased;`: command intake, overflow cancel sweeps, and `step()`
        // are polled in random order each iteration. A biased select drained
        // `cmd_rx` first, so a sustained command stream could starve `step()`
        // and delay inbound processing -- notably the `MONITOR_P_EXIT/noproc`
        // auto-replies a peer waits on (a monitor against our synthesised
        // `self_pid`), which would hang that peer. Fairness has no
        // command-priority invariant to violate: `Shutdown` still drains wakers
        // and returns, and `step()` parks rather than busy-looping when the
        // adapter has no events.
        ::tokio::select! {
            _ = wait_cancel_overflow(cancel_overflow.as_deref()) => {
                driver.sweep_cancelled_wakers();
            }

            cmd = cmd_rx.recv() => {
                match cmd {
                    None | Some(DriverCmd::Shutdown) => {
                        driver.drain_wakers_closed(ClosedReason::Graceful);
                        emit_closed(&events_tx, ClosedReason::Graceful);
                        return;
                    }
                    Some(DriverCmd::IssueCall { module, function, args, reply_tx, id_tx }) => {
                        if id_tx.is_closed() {
                            // The caller dropped its future before the id
                            // handoff: nothing will ever await this call's
                            // reply or cancel it. Skip the command entirely
                            // so no request is encoded or offered to the
                            // adapter on behalf of nobody. The
                            // post-acknowledgement cancel below stays for
                            // the race where the caller drops after issue
                            // but before the ack is tried.
                            continue;
                        }
                        // Resolve the request's custody before returning the
                        // id: the caller starts its timeout the instant it has
                        // the id, so a successful issue must already have
                        // queued the request with the adapter or retained it
                        // in the deferred queue (OTP starts the `gen:call`
                        // deadline only after the request is in the
                        // distribution buffer). Hand the id back regardless of
                        // send
                        // outcome so the caller proceeds to await its reply
                        // oneshot; on a send failure the node-down drain below
                        // delivers `CallOutcome::Closed` on that same oneshot.
                        let (pending_id, send_result) =
                            driver.issue_call(module, function, args, reply_tx).await;
                        if id_tx.send(pending_id).is_err() {
                            // The caller dropped its future after the request
                            // was issued but before the acknowledgement was
                            // tried: retire the still-local state -- the
                            // waker, the pending entry, and any request still
                            // held in the deferred queue -- so the call
                            // cannot outlive its future. A request the
                            // adapter already admitted stays gone from our
                            // tables and ships like an ordinary send; its
                            // late reply finds no pending entry and is
                            // dropped, the same as an OTP caller that exited
                            // mid-call.
                            driver.cancel(pending_id);
                        }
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
                    Some(DriverCmd::IssueCast { module, function, args }) => {
                        if driver.issue_cast(module, function, args).await.is_err() {
                            driver.close_and_drain_wakers();
                            let reason = driver.rpc.close_reason()
                                .map(|r| ClosedReason::from(r.clone()))
                                .unwrap_or(ClosedReason::ConnectionClosed);
                            emit_closed(&events_tx, reason);
                            return;
                        }
                    }
                    Some(DriverCmd::IssueErpcCall { module, function, args, options, reply_tx, id_tx }) => {
                        if id_tx.is_closed() {
                            // Skip a caller that dropped before the id
                            // handoff; see the legacy IssueCall branch.
                            continue;
                        }
                        // Same wire-before-return contract as IssueCall. On
                        // SpawnNotNegotiated, `issue_erpc_call` fires the
                        // waker itself (so the caller's reply_rx resolves to
                        // SpawnNotNegotiated rather than a bare disconnect);
                        // we then forward `None` on id_tx so the caller knows
                        // no pending id was allocated.
                        match driver
                            .issue_erpc_call(module, function, args, options, reply_tx)
                            .await
                        {
                            Ok((pending_id, send_result)) => {
                                if id_tx.send(Some(pending_id)).is_err() {
                                    // Caller dropped after issue but before
                                    // the acknowledgement was tried: retire
                                    // the still-local state, exactly like the
                                    // legacy IssueCall branch.
                                    driver.cancel(pending_id);
                                }
                                if send_result.is_err() {
                                    driver.close_and_drain_wakers();
                                    let reason = driver.rpc.close_reason()
                                        .map(|r| ClosedReason::from(r.clone()))
                                        .unwrap_or(ClosedReason::ConnectionClosed);
                                    emit_closed(&events_tx, reason);
                                    return;
                                }
                            }
                            Err(_not_negotiated) => {
                                let _ = id_tx.send(None);
                            }
                        }
                    }
                    Some(DriverCmd::IssueErpcCast { module, function, args, outcome_tx }) => {
                        match driver.issue_erpc_cast(module, function, args).await {
                            Ok(Ok(())) => {
                                let _ = outcome_tx.send(Ok(()));
                            }
                            Ok(Err(_send_failed)) => {
                                driver.close_and_drain_wakers();
                                let reason = driver.rpc.close_reason()
                                    .map(|r| ClosedReason::from(r.clone()))
                                    .unwrap_or(ClosedReason::ConnectionClosed);
                                let _ = outcome_tx.send(Err(CastFailure::NotSent(reason)));
                                emit_closed(&events_tx, reason);
                                return;
                            }
                            Err(_not_negotiated) => {
                                let _ = outcome_tx.send(Err(CastFailure::SpawnNotNegotiated));
                            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DFlags;
    use crate::rpc::LocalCaller;
    use erly_symbols::NodeName;

    #[derive(Debug)]
    struct DummyErr;
    impl std::fmt::Display for DummyErr {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("dummy")
        }
    }
    impl std::error::Error for DummyErr {}

    struct FullAfterOneAdapter {
        accepted: usize,
    }

    /// A quiet peer: every poll returns an empty batch, so `step` completes
    /// and the test can drive steps deterministically.
    struct QuietAdapter;

    impl AsyncAdapter for QuietAdapter {
        type Error = DummyErr;

        async fn send(&mut self, _msg: DistMessage) -> Result<(), DummyErr> {
            Ok(())
        }

        fn enqueue(&mut self, _msg: DistMessage) -> Result<(), EnqueueError<DummyErr>> {
            Ok(())
        }

        fn try_flush(&mut self) -> Result<usize, DummyErr> {
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            0
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, DummyErr> {
            Ok(Vec::new())
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    /// A peer that answers the first issued call with a reply and a `Closed`
    /// in the same poll batch, in that order.
    struct ReplyThenCloseAdapter {
        alias: Option<(erly_symbols::Ref, erly_symbols::Pid)>,
        batch_emitted: bool,
    }

    impl ReplyThenCloseAdapter {
        fn capture_alias(&mut self, msg: &DistMessage) {
            let DistMessage::RegSend { from, message, .. } = msg else {
                return;
            };
            let Term::Tuple(elems) = message else {
                return;
            };
            let Some(Term::Tuple(from_with_alias)) = elems.get(1) else {
                return;
            };
            let Some(Term::List { tail, .. }) = from_with_alias.get(1) else {
                return;
            };
            let Term::Reference(alias_ref) = &**tail else {
                return;
            };
            self.alias = Some((alias_ref.clone(), from.clone()));
        }
    }

    impl AsyncAdapter for ReplyThenCloseAdapter {
        type Error = DummyErr;

        async fn send(&mut self, msg: DistMessage) -> Result<(), DummyErr> {
            self.capture_alias(&msg);
            Ok(())
        }

        fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<DummyErr>> {
            self.capture_alias(&msg);
            Ok(())
        }

        fn try_flush(&mut self) -> Result<usize, DummyErr> {
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            0
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, DummyErr> {
            if self.batch_emitted {
                return Ok(Vec::new());
            }
            self.batch_emitted = true;
            let Some((alias, from)) = self.alias.take() else {
                return Ok(Vec::new());
            };
            let tag = Term::List {
                elements: vec![Term::Atom(Atom::known("alias"))],
                tail: Box::new(Term::Reference(alias.clone())),
            };
            let reply = Term::Tuple(vec![tag, Term::Atom(Atom::known("won"))]);
            let reply_event = DistEvent::Message(Box::new(DistMessage::AliasSend {
                from,
                alias,
                message: reply,
                trace_token: None,
            }));
            let close_event = DistEvent::Closed {
                reason: crate::NodeDownReason::ConnectionClosed,
            };
            // Reply first, close second: one poll batch in reply-wins order.
            Ok(vec![reply_event, close_event])
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    impl AsyncAdapter for FullAfterOneAdapter {
        type Error = DummyErr;

        async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            Ok(())
        }

        fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            if self.accepted > 0 {
                return Err(EnqueueError::BufferFull {
                    msg: Box::new(msg),
                    pending_bytes: self.accepted,
                });
            }
            self.accepted += 1;
            Ok(())
        }

        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            self.accepted
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            std::future::pending().await
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    #[::tokio::test]
    async fn sweep_cancelled_wakers_retains_only_live_and_uncorrelated_deferred_outbound() {
        let local =
            LocalCaller::try_from_raw(NodeName::parse("erly@127.0.0.1").unwrap(), 1).unwrap();
        let mut driver =
            AsyncRpcDriver::new(FullAfterOneAdapter { accepted: 0 }, Rpc::new(local, false));

        let (tx1, _rx1) = oneshot::channel();
        let (tx2, rx2) = oneshot::channel();
        let (tx3, _rx3) = oneshot::channel();
        let _ = driver
            .issue_call(Atom::known("m1"), Atom::known("f"), Term::Nil, tx1)
            .await;
        let _ = driver
            .issue_call(Atom::known("m2"), Atom::known("f"), Term::Nil, tx2)
            .await;
        let _ = driver
            .issue_call(Atom::known("m3"), Atom::known("f"), Term::Nil, tx3)
            .await;
        let _ = driver
            .issue_cast(Atom::known("cast"), Atom::known("f"), Term::Nil)
            .await;

        assert_eq!(driver.pending_outbound(), (1, 3));

        // Drop only call 2's receiver and run the sweep directly.
        drop(rx2);
        driver.sweep_cancelled_wakers();

        // Call 2 is purged immediately; live call 3 and the uncorrelated cast stay.
        assert_eq!(driver.pending_outbound(), (1, 2));
        assert_eq!(driver.wakers.len(), 2);
    }

    #[::tokio::test]
    async fn every_nth_step_sweep_retires_dropped_receivers() {
        let local =
            LocalCaller::try_from_raw(NodeName::parse("erly@127.0.0.1").unwrap(), 1).unwrap();
        let config = DriverConfig {
            proactive_cancel: ProactiveCancel::EveryNthStep(NonZeroUsize::new(2).unwrap()),
            ..DriverConfig::default()
        };
        let mut driver = AsyncRpcDriver::with_config(QuietAdapter, Rpc::new(local, false), config);

        let (tx, rx) = oneshot::channel();
        let (_, send) = driver
            .issue_call(Atom::known("m"), Atom::known("f"), Term::Nil, tx)
            .await;
        send.expect("issue ok");
        assert_eq!(driver.waker_count(), 1);

        drop(rx);
        let r1 = driver.step().await;
        assert!(
            matches!(r1, StepResult::Continue),
            "step 1 must not sweep: {r1:?}"
        );
        assert_eq!(
            driver.waker_count(),
            1,
            "step 1 must leave the closed waker in place"
        );
        assert_eq!(
            driver.rpc_pending_count(),
            1,
            "step 1 must leave the pending call in place"
        );

        let r2 = driver.step().await;
        assert!(
            matches!(r2, StepResult::Continue),
            "step 2 must sweep and continue: {r2:?}"
        );
        assert_eq!(
            driver.waker_count(),
            0,
            "the second step's sweep must drop the closed waker"
        );
        assert_eq!(
            driver.rpc_pending_count(),
            0,
            "the second step's sweep must retire the pending call"
        );
    }

    #[::tokio::test]
    async fn reply_wins_when_close_shares_its_poll_batch() {
        let local =
            LocalCaller::try_from_raw(NodeName::parse("erly@127.0.0.1").unwrap(), 1).unwrap();
        let mut driver = AsyncRpcDriver::new(
            ReplyThenCloseAdapter {
                alias: None,
                batch_emitted: false,
            },
            Rpc::new(local, false),
        );

        let (tx, rx) = oneshot::channel();
        let (_, send) = driver
            .issue_call(Atom::known("m"), Atom::known("f"), Term::Nil, tx)
            .await;
        send.expect("issue ok");

        // One poll batch carries [Message(reply), Closed]: the reply
        // resolves the waker, then the close drains the rest.
        let r1 = driver.step().await;
        assert!(
            matches!(
                r1,
                StepResult::Closed {
                    reason: ClosedReason::ConnectionClosed
                }
            ),
            "the shared-batch close must surface on the same step: {r1:?}"
        );
        let outcome = rx.await.expect("waker notified");
        assert!(
            matches!(&outcome, CallOutcome::Reply(Status::Ready(t)) if t == &Term::Atom(Atom::known("won"))),
            "the reply must win over the close in its own batch: {outcome:?}"
        );
    }
}
