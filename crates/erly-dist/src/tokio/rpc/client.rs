//! The standalone async RPC client.
//!
//! [`AsyncClient`] spawns its own driver task via
//! [`drive_loop`](crate::tokio::rpc::drive_loop) and exposes
//! a single typed call round-trip via [`AsyncClient::run_rpc`] (legacy rex
//! path) or the erpc family ([`AsyncClient::erpc_call`] /
//! [`AsyncClient::erpc_cast`], modern `spawn_request` path). Callers who
//! already have a pool / node task should use
//! [`drive_loop`](crate::tokio::rpc::drive_loop) directly with
//! their existing task instead.

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use crate::AsyncAdapter;
use crate::rpc::{ErpcOptions, PendingId, QueryCall, Rpc, RpcCall, RpcCast, RpcEnvelope, Status};
use ::tokio::sync::{Notify, mpsc, oneshot};
use ::tokio::task::JoinHandle;
use erly_etf::Term;
use erly_symbols::Atom;

use crate::tokio::rpc::driver::{
    AsyncRpcDriver, CallOutcome, CastFailure, DriverCmd, drive_loop_with_cancel_overflow,
};
use crate::tokio::rpc::error::{ClosedReason, DriveError, TryRpcCastError};

/// The default per-call RPC round-trip deadline a freshly-built [`AsyncClient`]
/// uses until [`AsyncClient::set_rpc_timeout`] overrides it.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Result of [`AsyncClient::shutdown`].
#[derive(Debug)]
pub struct ShutdownResult {
    /// Whether the driver task exited cleanly (true) or panicked (false).
    pub clean: bool,
}

enum PendingCancelState {
    AwaitingCallId(oneshot::Receiver<PendingId>),
    AwaitingErpcId(oneshot::Receiver<Option<PendingId>>),
    Armed(PendingId),
    Disarmed,
}

/// RAII guard that notifies the driver task to cancel an in-flight call if the
/// caller drops the awaiting future before it settles.
///
/// Owns `id_rx` before `IssueCall` / `IssueErpcCall` is sent so that dropping
/// the future after the driver delivered a [`PendingId`] into `id_rx`, even
/// without repolling `id_rx.await`, still cancels that id. If the bounded
/// command queue is full, wakes the driver directly via `cancel_overflow` so
/// it sweeps closed wakers from `wakers` and `deferred_outbound` even when no
/// subsequent commands arrive.
struct PendingCancelGuard<'a> {
    cmd_tx: &'a mpsc::Sender<DriverCmd>,
    cancel_overflow: &'a Notify,
    state: PendingCancelState,
}

impl<'a> PendingCancelGuard<'a> {
    fn awaiting_call_id(
        cmd_tx: &'a mpsc::Sender<DriverCmd>,
        cancel_overflow: &'a Notify,
        id_rx: oneshot::Receiver<PendingId>,
    ) -> Self {
        Self {
            cmd_tx,
            cancel_overflow,
            state: PendingCancelState::AwaitingCallId(id_rx),
        }
    }

    fn awaiting_erpc_id(
        cmd_tx: &'a mpsc::Sender<DriverCmd>,
        cancel_overflow: &'a Notify,
        id_rx: oneshot::Receiver<Option<PendingId>>,
    ) -> Self {
        Self {
            cmd_tx,
            cancel_overflow,
            state: PendingCancelState::AwaitingErpcId(id_rx),
        }
    }

    async fn await_call_id(&mut self) -> Result<PendingId, oneshot::error::RecvError> {
        let rx = match &mut self.state {
            PendingCancelState::AwaitingCallId(rx) => rx,
            _ => unreachable!("await_call_id called outside AwaitingCallId"),
        };
        let id = rx.await?;
        self.state = PendingCancelState::Armed(id);
        Ok(id)
    }

    async fn await_erpc_id(&mut self) -> Result<Option<PendingId>, oneshot::error::RecvError> {
        let rx = match &mut self.state {
            PendingCancelState::AwaitingErpcId(rx) => rx,
            _ => unreachable!("await_erpc_id called outside AwaitingErpcId"),
        };
        let maybe_id = rx.await?;
        self.state = match maybe_id {
            Some(id) => PendingCancelState::Armed(id),
            None => PendingCancelState::Disarmed,
        };
        Ok(maybe_id)
    }

    fn disarm(&mut self) {
        self.state = PendingCancelState::Disarmed;
    }
}

impl Drop for PendingCancelGuard<'_> {
    fn drop(&mut self) {
        let pending_id = match std::mem::replace(&mut self.state, PendingCancelState::Disarmed) {
            PendingCancelState::AwaitingCallId(mut rx) => {
                // Close before `try_recv` so any racing `id_tx.send` either
                // already landed (and is read here) or fails with `Err` in the
                // driver, which cancels immediately.
                rx.close();
                rx.try_recv().ok()
            }
            PendingCancelState::AwaitingErpcId(mut rx) => {
                rx.close();
                rx.try_recv().ok().flatten()
            }
            PendingCancelState::Armed(id) => Some(id),
            PendingCancelState::Disarmed => None,
        };
        if let Some(pending_id) = pending_id
            && let Err(mpsc::error::TrySendError::Full(_)) =
                self.cmd_tx.try_send(DriverCmd::Cancel { pending_id })
        {
            // Wake `drive_loop` directly so it sweeps closed wakers even if
            // all channel permits are held by pending senders that later drop
            // without delivering a command.
            self.cancel_overflow.notify_one();
        }
    }
}

/// Standalone async RPC client.
///
/// Spawns its own driver task via [`drive_loop`](crate::tokio::rpc::drive_loop);
/// callers who already have a pool / node task should use
/// [`drive_loop`](crate::tokio::rpc::drive_loop) directly.
///
/// Generic over the adapter `A` (so tests substitute a mock) and the wrapping
/// error type `E` (which must implement `From<DriveError<A::Error>>`).
pub struct AsyncClient<A: AsyncAdapter, E>
where
    E: std::error::Error + Send + Sync + 'static + From<DriveError<A::Error>>,
{
    cmd_tx: mpsc::Sender<DriverCmd>,
    cancel_overflow: Arc<Notify>,
    task: JoinHandle<()>,
    rpc_timeout: Duration,
    _marker: PhantomData<fn() -> (A, E)>,
}

/// Type alias for [`AsyncClient`], defaulting `E` to [`DriveError<A::Error>`].
pub type AsyncRpcClient<A, E = DriveError<<A as AsyncAdapter>::Error>> = AsyncClient<A, E>;

impl<A, E> AsyncClient<A, E>
where
    A: AsyncAdapter + Send + 'static,
    E: std::error::Error + Send + Sync + 'static + From<DriveError<A::Error>>,
{
    /// Spawn a driver task and return a client handle.
    ///
    /// The caller's runtime owns the spawned task; dropping the client sends
    /// a shutdown command and awaits the task via [`AsyncClient::shutdown`], or
    /// the task exits naturally when the command channel closes on drop.
    pub fn spawn(adapter: A, rpc: Rpc) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let cancel_overflow = Arc::new(Notify::new());
        let driver = AsyncRpcDriver::new(adapter, rpc);
        let task = ::tokio::spawn(drive_loop_with_cancel_overflow(
            driver,
            cmd_rx,
            None,
            Some(Arc::clone(&cancel_overflow)),
        ));
        Self {
            cmd_tx,
            cancel_overflow,
            task,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            _marker: PhantomData,
        }
    }

    /// The per-call RPC timeout. Defaults to [`DEFAULT_RPC_TIMEOUT`].
    pub fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }

    /// Set the per-call RPC timeout.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.rpc_timeout = timeout;
    }

    /// Returns the raw reply [`Term`]; the wrapper's query method decodes it.
    pub async fn run_rpc(&self, envelope: RpcEnvelope) -> Result<Term, E> {
        self.run_rpc_with_timeout(envelope, self.rpc_timeout).await
    }

    /// Drive a typed [`RpcCall`] round trip with the client's configured
    /// [`rpc_timeout`](Self::rpc_timeout) and decode its reply.
    pub async fn call<C>(&self, call: C) -> Result<C::Output, E>
    where
        C: RpcCall,
        E: From<C::Error>,
    {
        let env = call.into_envelope();
        let label = env.label;
        let reply = self.run_rpc(env).await?;
        C::decode_reply(reply, label).map_err(E::from)
    }

    /// Drive a typed [`RpcCall`] round trip with an explicit per-call `timeout`
    /// and decode its reply.
    pub async fn call_with_timeout<C>(&self, call: C, timeout: Duration) -> Result<C::Output, E>
    where
        C: RpcCall,
        E: From<C::Error>,
    {
        let env = call.into_envelope();
        let label = env.label;
        let reply = self.run_rpc_with_timeout(env, timeout).await?;
        C::decode_reply(reply, label).map_err(E::from)
    }

    /// Drive a borrowed stateless [`QueryCall`] round trip with the client's
    /// configured [`rpc_timeout`](Self::rpc_timeout) and decode its reply.
    pub async fn call_query<C>(&self, query: &C) -> Result<C::Output, E>
    where
        C: QueryCall,
        E: From<C::Error>,
    {
        self.call_query_with_timeout(query, self.rpc_timeout).await
    }

    /// Drive a borrowed stateless [`QueryCall`] round trip with an explicit
    /// per-call `timeout` and decode its reply.
    pub async fn call_query_with_timeout<C>(
        &self,
        query: &C,
        timeout: Duration,
    ) -> Result<C::Output, E>
    where
        C: QueryCall,
        E: From<C::Error>,
    {
        let env = query.encode().into_wire_envelope(query.label());
        let reply = self.run_rpc_with_timeout(env, timeout).await?;
        C::decode(reply).map_err(E::from)
    }

    /// Alias for [`AsyncClient::call_query`].
    pub async fn call_stateless<C>(&self, query: &C) -> Result<C::Output, E>
    where
        C: QueryCall,
        E: From<C::Error>,
    {
        self.call_query(query).await
    }

    /// Alias for [`AsyncClient::call_query_with_timeout`].
    pub async fn call_stateless_with_timeout<C>(
        &self,
        query: &C,
        timeout: Duration,
    ) -> Result<C::Output, E>
    where
        C: QueryCall,
        E: From<C::Error>,
    {
        self.call_query_with_timeout(query, timeout).await
    }

    /// Run one RPC round trip with an explicit per-call `timeout`.
    ///
    /// The timeout is a **reply-wait** deadline: it starts once the driver has
    /// admitted the command (`IssueCall` accepted by the bounded channel and
    /// the pending id assigned) and guards only the wait for the reply
    /// oneshot. Queueing ahead of that admission is not covered, and
    /// admission itself carries no deadline: the channel send and the
    /// pending-id wait can extend the caller-visible wall-clock duration
    /// beyond `timeout` when the driver's command queue is saturated.
    ///
    /// On timeout the method returns [`DriveError::Timeout`] immediately
    /// with the cancel guard still armed: the guard's Drop try-sends the
    /// [`DriverCmd::Cancel`] command, and when the bounded command queue is
    /// full it wakes the driver through `cancel_overflow` so the pending
    /// entry is still retired without the caller waiting for capacity.
    pub async fn run_rpc_with_timeout(
        &self,
        envelope: RpcEnvelope,
        timeout: Duration,
    ) -> Result<Term, E> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = envelope;

        let (id_tx, id_rx) = oneshot::channel();
        // Declare `cancel_guard` before `reply_rx` so dropping the future drops
        // `reply_rx` first: if `Drop` hits a full command queue and sets
        // `cancel_overflow`, the driver's sweep already observes `reply_tx.is_closed()`.
        let mut cancel_guard =
            PendingCancelGuard::awaiting_call_id(&self.cmd_tx, &self.cancel_overflow, id_rx);
        let (reply_tx, reply_rx) = oneshot::channel::<CallOutcome>();

        // Send the IssueCall command to the driver task.
        self.cmd_tx
            .send(DriverCmd::IssueCall {
                module,
                function,
                args,
                reply_tx,
                id_tx,
            })
            .await
            .map_err(|_| E::from(DriveError::DriverGone { label }))?;

        // Retrieve the allocated pending id: the guard keeps it armed so the
        // timeout path and future drops cancel through it.
        cancel_guard
            .await_call_id()
            .await
            .map_err(|_| E::from(DriveError::DriverGone { label }))?;

        // Await the outcome with a timeout guard.
        let result = ::tokio::time::timeout(timeout, reply_rx).await;

        match result {
            // Reply-wins: a reply that resolved (even racing a close) is
            // delivered as CallOutcome::Reply(Ready). See driver's
            // drain_wakers_closed.
            Ok(Ok(CallOutcome::Reply(Status::Ready(term)))) => {
                cancel_guard.disarm();
                Ok(term)
            }
            Ok(Ok(CallOutcome::Closed(reason))) => {
                cancel_guard.disarm();
                // The peer went down before the reply arrived; the driver
                // resolved the real OTP nodedown reason and forwarded it here.
                Err(E::from(DriveError::NodeDown { label, reason }))
            }
            Ok(Ok(CallOutcome::Reply(Status::Unknown))) => {
                cancel_guard.disarm();
                // The pending id resolved to Unknown without a Closed having
                // been forwarded (e.g. the entry was cancelled out from under
                // us). Surface as NodeDown with the most common reason.
                Err(E::from(DriveError::NodeDown {
                    label,
                    reason: ClosedReason::ConnectionClosed,
                }))
            }
            Ok(Ok(CallOutcome::Reply(Status::Pending))) => {
                cancel_guard.disarm();
                // Should not happen (the driver fires wakers only on Ready or close).
                // Treat as DriverGone defensively.
                Err(E::from(DriveError::DriverGone { label }))
            }
            Ok(Ok(CallOutcome::SpawnNotNegotiated)) => {
                cancel_guard.disarm();
                // Defensive: SpawnNotNegotiated is only fired by the erpc
                // path; the legacy rex `run_rpc` never produces it. Treat
                // as DriverGone if it ever surfaces here.
                Err(E::from(DriveError::DriverGone { label }))
            }
            Ok(Err(_)) => {
                cancel_guard.disarm();
                // Oneshot sender dropped = driver task died.
                Err(E::from(DriveError::DriverGone { label }))
            }
            Err(_elapsed) => {
                // Timeout: return with the cancel guard still armed. Its
                // Drop try-sends the Cancel command, and a full command
                // queue wakes the driver through `cancel_overflow`, so
                // returning never waits on queue capacity: the reply
                // deadline alone bounds this method.
                Err(E::from(DriveError::Timeout { label, timeout }))
            }
        }
    }

    /// Queue a legacy `rpc:cast` without waiting for driver capacity or a
    /// remote result.
    ///
    /// This synchronous entry point is intended for best-effort cleanup from
    /// `Drop`, where awaiting [`run_rpc`](Self::run_rpc) is impossible. `Ok`
    /// means the bounded driver queue accepted the command; the runtime-owned
    /// driver still performs the asynchronous adapter send. The remote
    /// function result is intentionally discarded, matching OTP
    /// `rpc:cast/4`.
    pub fn try_rpc_cast(&self, envelope: RpcEnvelope) -> Result<(), TryRpcCastError> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = envelope;
        self.cmd_tx
            .try_send(DriverCmd::IssueCast {
                module,
                function,
                args,
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => TryRpcCastError::QueueFull { label },
                mpsc::error::TrySendError::Closed(_) => TryRpcCastError::DriverGone { label },
            })
    }

    /// Queue a typed [`RpcCast`] without awaiting driver capacity.
    pub fn try_cast<C: RpcCast>(&self, cast: C) -> Result<(), TryRpcCastError> {
        self.try_rpc_cast(cast.into_envelope())
    }

    /// Diagnostic label threaded through the erpc-family `DriveError`
    /// variants. The erpc entry points take `module` / `function` as runtime
    /// [`Atom`] values rather than a statically-labelled [`RpcEnvelope`], so
    /// the verbs carry a fixed label naming the erpc call shape. The
    /// caller's wrapping error type can preserve the module / function via
    /// its own call-site context if needed.
    const ERPC_CALL_LABEL: &'static str = "erpc_call";
    const ERPC_CAST_LABEL: &'static str = "erpc_cast";

    /// Run one `erpc:call` round trip with the client's configured
    /// [`rpc_timeout`](AsyncClient::rpc_timeout).
    ///
    /// Encodes the call via the modern `spawn_request` path (delegated to
    /// `Rpc::erpc_call`) and the driver task's [`DriverCmd::IssueErpcCall`]
    /// command, then awaits the reply oneshot with a `tokio::time::timeout`
    /// guard. On timeout, sends a `Cancel` command and returns
    /// [`DriveError::Timeout`].
    ///
    /// Returns the raw worker-exit-reason [`Term`] the state machine stored
    /// in [`Status::Ready`]; decode it via [`ErpcReply::parse`](crate::rpc::ErpcReply::parse) to
    /// distinguish `Return` / `Throw` / `Exit` / `Error` / `Down`.
    pub async fn erpc_call(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
    ) -> Result<Term, E> {
        self.erpc_call_with_timeout(module, function, args, self.rpc_timeout)
            .await
    }

    /// Run one `erpc:call` round trip with an explicit per-call `timeout`.
    pub async fn erpc_call_with_timeout(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
        timeout: Duration,
    ) -> Result<Term, E> {
        self.erpc_call_with_options_and_timeout(
            module,
            function,
            args,
            ErpcOptions::default(),
            timeout,
        )
        .await
    }

    /// Run one `erpc:call` round trip with caller-supplied [`ErpcOptions`]
    /// and the client's configured
    /// [`rpc_timeout`](AsyncClient::rpc_timeout).
    pub async fn erpc_call_with_options(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
        options: ErpcOptions,
    ) -> Result<Term, E> {
        self.erpc_call_with_options_and_timeout(module, function, args, options, self.rpc_timeout)
            .await
    }

    /// Run one `erpc:call` round trip with caller-supplied [`ErpcOptions`]
    /// and an explicit per-call `timeout`.
    ///
    /// Like [`Self::run_rpc_with_timeout`], `timeout` is a reply-wait
    /// deadline: it starts once the driver has admitted the command, and
    /// queueing ahead of that admission is not covered.
    pub async fn erpc_call_with_options_and_timeout(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
        options: ErpcOptions,
        timeout: Duration,
    ) -> Result<Term, E> {
        let label = Self::ERPC_CALL_LABEL;
        let (id_tx, id_rx) = oneshot::channel();
        // Declare `cancel_guard` before `reply_rx` so dropping the future drops
        // `reply_rx` first; see `run_rpc_with_timeout`.
        let mut cancel_guard =
            PendingCancelGuard::awaiting_erpc_id(&self.cmd_tx, &self.cancel_overflow, id_rx);
        let (reply_tx, reply_rx) = oneshot::channel::<CallOutcome>();

        self.cmd_tx
            .send(DriverCmd::IssueErpcCall {
                module,
                function,
                args,
                options,
                reply_tx,
                id_tx,
            })
            .await
            .map_err(|_| E::from(DriveError::DriverGone { label }))?;

        // The driver allocates the pending id internally; the guard keeps
        // whatever id was delivered so a timeout or drop can cancel it. On
        // SpawnNotNegotiated the driver forwards `None` (no pending entry to
        // cancel) and the reply oneshot resolves to SpawnNotNegotiated
        // before this id_rx resolves, so the second branch below attributes
        // the failure correctly.
        match cancel_guard.await_erpc_id().await {
            Ok(Some(_)) => {}
            Ok(None) => {
                // SpawnNotNegotiated: the driver already fired reply_tx with
                // CallOutcome::SpawnNotNegotiated. Await it for symmetry (and
                // to surface DriverGone if the driver died in between, which
                // would be a defect worth catching).
                match reply_rx.await {
                    Ok(CallOutcome::SpawnNotNegotiated) => {
                        return Err(E::from(DriveError::SpawnNotNegotiated { label }));
                    }
                    _ => return Err(E::from(DriveError::DriverGone { label })),
                }
            }
            Err(_) => {
                // id_tx dropped without sending: the driver task died before
                // processing the command.
                return Err(E::from(DriveError::DriverGone { label }));
            }
        };

        let result = ::tokio::time::timeout(timeout, reply_rx).await;
        match result {
            Ok(Ok(CallOutcome::Reply(Status::Ready(term)))) => {
                cancel_guard.disarm();
                Ok(term)
            }
            Ok(Ok(CallOutcome::Closed(reason))) => {
                cancel_guard.disarm();
                Err(E::from(DriveError::NodeDown { label, reason }))
            }
            Ok(Ok(CallOutcome::Reply(Status::Unknown))) => {
                cancel_guard.disarm();
                Err(E::from(DriveError::NodeDown {
                    label,
                    reason: ClosedReason::ConnectionClosed,
                }))
            }
            Ok(Ok(CallOutcome::Reply(Status::Pending))) => {
                cancel_guard.disarm();
                Err(E::from(DriveError::DriverGone { label }))
            }
            Ok(Ok(CallOutcome::SpawnNotNegotiated)) => {
                cancel_guard.disarm();
                Err(E::from(DriveError::SpawnNotNegotiated { label }))
            }
            Ok(Err(_)) => {
                cancel_guard.disarm();
                Err(E::from(DriveError::DriverGone { label }))
            }
            Err(_elapsed) => {
                // Timeout: return with the cancel guard still armed, exactly
                // like the legacy path above; the reply deadline alone
                // bounds this method.
                Err(E::from(DriveError::Timeout { label, timeout }))
            }
        }
    }

    /// Issue an `erpc:cast` (fire-and-forget).
    ///
    /// Returns `Ok(())` once the cast `SpawnRequest` has been put on the
    /// wire. The cast's worker process exit is ignored by the state machine;
    /// no reply is awaited. Fails with [`DriveError::SpawnNotNegotiated`]
    /// when the underlying [`Rpc`] was constructed with
    /// `spawn_negotiated = false`, or with [`DriveError::NodeDown`] carrying
    /// the resolved nodedown reason when the adapter rejected the send (the
    /// driver loop is then torn down).
    pub async fn erpc_cast(&self, module: Atom, function: Atom, args: Vec<Term>) -> Result<(), E> {
        let label = Self::ERPC_CAST_LABEL;
        let (outcome_tx, outcome_rx) = oneshot::channel();

        self.cmd_tx
            .send(DriverCmd::IssueErpcCast {
                module,
                function,
                args,
                outcome_tx,
            })
            .await
            .map_err(|_| E::from(DriveError::DriverGone { label }))?;

        match outcome_rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(CastFailure::SpawnNotNegotiated)) => {
                Err(E::from(DriveError::SpawnNotNegotiated { label }))
            }
            Ok(Err(CastFailure::NotSent(reason))) => {
                Err(E::from(DriveError::NodeDown { label, reason }))
            }
            Err(_) => Err(E::from(DriveError::DriverGone { label })),
        }
    }

    /// Shut down the driver task cleanly.
    ///
    /// Sends a [`DriverCmd::Shutdown`] command and awaits the task to exit.
    pub async fn shutdown(self) -> ShutdownResult {
        let _ = self.cmd_tx.send(DriverCmd::Shutdown).await;
        let clean = self.task.await.is_ok();
        ShutdownResult { clean }
    }
}

#[cfg(test)]
mod tests {
    use crate::rpc::{LocalCaller, RpcEnvelope};
    use crate::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError};
    use erly_symbols::NodeName;

    use super::*;

    #[derive(Debug)]
    struct DummyError;
    impl std::fmt::Display for DummyError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("dummy")
        }
    }
    impl std::error::Error for DummyError {}

    struct IdleAdapter;
    impl AsyncAdapter for IdleAdapter {
        type Error = DummyError;
        async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            Ok(())
        }
        fn enqueue(&mut self, _msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            Ok(())
        }
        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            Ok(0)
        }
        fn pending_write_bytes(&self) -> usize {
            0
        }
        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            std::future::pending().await
        }
        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    fn test_rpc() -> Rpc {
        let local =
            LocalCaller::try_from_raw(NodeName::parse("erly@127.0.0.1").unwrap(), 1).unwrap();
        Rpc::new(local, false)
    }

    #[derive(Debug, thiserror::Error)]
    #[error("{0:?}")]
    struct TestError(DriveError<DummyError>);

    impl From<DriveError<DummyError>> for TestError {
        fn from(error: DriveError<DummyError>) -> Self {
            Self(error)
        }
    }

    fn envelope() -> RpcEnvelope {
        RpcEnvelope {
            module: Atom::known("dbg"),
            function: Atom::known("stop"),
            args: Term::Nil,
            label: "dbg:stop",
        }
    }

    #[test]
    fn try_rpc_cast_reports_a_full_command_queue() {
        let runtime = ::tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let _guard = runtime.enter();
        let client: AsyncClient<IdleAdapter, TestError> =
            AsyncClient::spawn(IdleAdapter, test_rpc());
        for _ in 0..64 {
            client
                .cmd_tx
                .try_send(DriverCmd::Shutdown)
                .expect("fill command queue");
        }

        assert_eq!(
            client.try_rpc_cast(envelope()),
            Err(TryRpcCastError::QueueFull { label: "dbg:stop" })
        );
    }

    #[::tokio::test]
    async fn try_rpc_cast_reports_a_stopped_driver() {
        let mut client: AsyncClient<IdleAdapter, TestError> =
            AsyncClient::spawn(IdleAdapter, test_rpc());
        client.task.abort();
        let _ = (&mut client.task).await;

        assert_eq!(
            client.try_rpc_cast(envelope()),
            Err(TryRpcCastError::DriverGone { label: "dbg:stop" })
        );
    }

    #[::tokio::test]
    async fn dropping_run_rpc_future_enqueues_cancel_command() {
        let (cmd_tx, mut cmd_rx) = mpsc::channel(16);
        let task = ::tokio::spawn(async {});
        let client: AsyncClient<IdleAdapter, TestError> = AsyncClient {
            cmd_tx,
            cancel_overflow: Arc::new(Notify::new()),
            task,
            rpc_timeout: Duration::from_secs(5),
            _marker: PhantomData,
        };

        let mut rpc = test_rpc();
        let (expected_id, _) = rpc.call(Atom::known("m"), Atom::known("f"), Term::Nil);

        let _keep_reply_tx = {
            let call_fut = client.run_rpc_with_timeout(envelope(), Duration::from_secs(5));
            ::tokio::pin!(call_fut);

            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(call_fut.as_mut().poll(&mut cx).is_pending());

            let (id_tx, reply_tx) = match cmd_rx.try_recv().expect("IssueCall queued") {
                DriverCmd::IssueCall {
                    id_tx, reply_tx, ..
                } => (id_tx, reply_tx),
                _ => panic!("expected IssueCall"),
            };
            id_tx.send(expected_id).expect("deliver pending id");

            // Poll again so `run_rpc_with_timeout` receives `pending_id` and
            // transitions the guard to `Armed` before awaiting `reply_rx`.
            assert!(call_fut.as_mut().poll(&mut cx).is_pending());

            // Exiting this scope drops the pinned future while `reply_tx` stays
            // alive, triggering `PendingCancelGuard::drop`.
            reply_tx
        };

        match cmd_rx
            .try_recv()
            .expect("dropping in-flight run_rpc future must enqueue Cancel")
        {
            DriverCmd::Cancel { pending_id } => assert_eq!(pending_id, expected_id),
            _ => panic!("expected DriverCmd::Cancel"),
        }
    }

    #[::tokio::test]
    async fn dropping_call_before_repolling_id_rx_enqueues_cancel_command() {
        let (cmd_tx, mut cmd_rx) = mpsc::channel(16);
        let task = ::tokio::spawn(async {});
        let client: AsyncClient<IdleAdapter, TestError> = AsyncClient {
            cmd_tx,
            cancel_overflow: Arc::new(Notify::new()),
            task,
            rpc_timeout: Duration::from_secs(5),
            _marker: PhantomData,
        };

        let mut rpc = test_rpc();
        let (expected_call_id, _) = rpc.call(Atom::known("m"), Atom::known("f"), Term::Nil);

        // Legacy `run_rpc_with_timeout`: driver sends `id_tx.send(id)` (`Ok(())`),
        // then caller drops the future WITHOUT repolling `id_rx.await`.
        let _keep_reply_tx = {
            let call_fut = client.run_rpc_with_timeout(envelope(), Duration::from_secs(5));
            ::tokio::pin!(call_fut);

            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(call_fut.as_mut().poll(&mut cx).is_pending());

            let (id_tx, reply_tx) = match cmd_rx.try_recv().expect("IssueCall queued") {
                DriverCmd::IssueCall {
                    id_tx, reply_tx, ..
                } => (id_tx, reply_tx),
                _ => panic!("expected IssueCall"),
            };
            id_tx.send(expected_call_id).expect("deliver pending id");
            // Drop immediately without polling `call_fut` again.
            reply_tx
        };

        match cmd_rx
            .try_recv()
            .expect("dropping run_rpc before repolling id_rx must enqueue Cancel")
        {
            DriverCmd::Cancel { pending_id } => assert_eq!(pending_id, expected_call_id),
            _ => panic!("expected DriverCmd::Cancel"),
        }

        // Modern `erpc_call_with_options_and_timeout`: same race without repoll.
        let (expected_erpc_id, _) = rpc.call(Atom::known("m"), Atom::known("f"), Term::Nil);
        let _keep_erpc_reply_tx = {
            let erpc_fut = client.erpc_call_with_options_and_timeout(
                Atom::known("m"),
                Atom::known("f"),
                Vec::new(),
                ErpcOptions::default(),
                Duration::from_secs(5),
            );
            ::tokio::pin!(erpc_fut);

            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(erpc_fut.as_mut().poll(&mut cx).is_pending());

            let (id_tx, reply_tx) = match cmd_rx.try_recv().expect("IssueErpcCall queued") {
                DriverCmd::IssueErpcCall {
                    id_tx, reply_tx, ..
                } => (id_tx, reply_tx),
                _ => panic!("expected IssueErpcCall"),
            };
            id_tx
                .send(Some(expected_erpc_id))
                .expect("deliver pending erpc id");
            // Drop immediately without polling `erpc_fut` again.
            reply_tx
        };

        match cmd_rx
            .try_recv()
            .expect("dropping erpc_call before repolling id_rx must enqueue Cancel")
        {
            DriverCmd::Cancel { pending_id } => assert_eq!(pending_id, expected_erpc_id),
            _ => panic!("expected DriverCmd::Cancel"),
        }
    }

    #[::tokio::test]
    async fn reply_timeout_returns_while_the_cancel_queue_is_full() {
        use crate::tokio::rpc::driver::drive_loop_mut;

        let (cmd_tx, cmd_rx) = mpsc::channel(1);
        let cancel_overflow = Arc::new(Notify::new());
        let mut driver = AsyncRpcDriver::new(IdleAdapter, test_rpc());
        let client: AsyncClient<IdleAdapter, TestError> = AsyncClient {
            cmd_tx: cmd_tx.clone(),
            cancel_overflow: Arc::clone(&cancel_overflow),
            task: ::tokio::spawn(async {}),
            rpc_timeout: Duration::from_millis(20),
            _marker: PhantomData,
        };

        {
            let driver_fut = drive_loop_mut(
                &mut driver,
                cmd_rx,
                None,
                Some(Arc::clone(&cancel_overflow)),
            );
            ::tokio::pin!(driver_fut);

            let scenario = async {
                let mut call_fut = Some(Box::pin(
                    client.run_rpc_with_timeout(envelope(), Duration::from_millis(20)),
                ));
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                // Drive the call until IssueCall is admitted and the cancel
                // guard is armed.
                for _ in 0..8 {
                    assert!(
                        call_fut
                            .as_mut()
                            .unwrap()
                            .as_mut()
                            .poll(&mut cx)
                            .is_pending()
                    );
                    ::tokio::task::yield_now().await;
                }

                // Hold the sole command permit so the timeout path's Cancel
                // cannot enqueue. A timeout path that awaited this send would
                // hang past the reply deadline instead of returning.
                let permit = cmd_tx.reserve().await.expect("reserve sole permit");

                let started = std::time::Instant::now();
                let result =
                    ::tokio::time::timeout(Duration::from_secs(2), call_fut.take().unwrap())
                        .await
                        .expect(
                            "run_rpc_with_timeout must return at its reply deadline \
                         even with a full command queue",
                        );
                let err = result.expect_err("no reply is coming");
                assert!(
                    matches!(err, TestError(DriveError::Timeout { .. })),
                    "expected Timeout, got {err:?}"
                );
                assert!(
                    started.elapsed() < Duration::from_secs(1),
                    "the timeout path must not wait on command-queue capacity"
                );

                // The armed guard try-sent its Cancel (full queue woke the
                // driver through cancel_overflow). Free the permit and give
                // the loop a moment to sweep.
                drop(permit);
                ::tokio::time::sleep(Duration::from_millis(50)).await;
            };

            ::tokio::select! {
                _ = &mut driver_fut => panic!("drive_loop_mut exited unexpectedly"),
                _ = scenario => {}
            }
        }

        assert_eq!(
            driver.rpc_pending_count(),
            0,
            "the timed-out call must be retired"
        );
        assert_eq!(driver.waker_count(), 0, "the waker must be swept");
    }

    #[::tokio::test]
    async fn cancel_overflow_notify_wakes_parked_driver_for_already_admitted_call() {
        use crate::tokio::rpc::driver::{DriverConfig, ProactiveCancel, drive_loop_mut};

        struct AdmittingAdapter {
            admitted: usize,
        }

        impl AsyncAdapter for AdmittingAdapter {
            type Error = DummyError;

            async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
                Ok(())
            }

            fn enqueue(&mut self, _msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
                self.admitted += 1;
                Ok(())
            }

            fn try_flush(&mut self) -> Result<usize, Self::Error> {
                Ok(0)
            }

            fn pending_write_bytes(&self) -> usize {
                self.admitted
            }

            async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
                std::future::pending().await
            }

            fn negotiated_flags(&self) -> DFlags {
                DFlags::default()
            }
        }

        let (cmd_tx, cmd_rx) = mpsc::channel(1);
        let cancel_overflow = Arc::new(Notify::new());
        let mut driver = AsyncRpcDriver::with_config(
            AdmittingAdapter { admitted: 0 },
            test_rpc(),
            DriverConfig {
                proactive_cancel: ProactiveCancel::Off,
                ..DriverConfig::default()
            },
        );
        let client: AsyncClient<AdmittingAdapter, TestError> = AsyncClient {
            cmd_tx: cmd_tx.clone(),
            cancel_overflow: Arc::clone(&cancel_overflow),
            task: ::tokio::spawn(async {}),
            rpc_timeout: Duration::from_secs(5),
            _marker: PhantomData,
        };

        {
            let driver_fut = drive_loop_mut(
                &mut driver,
                cmd_rx,
                None,
                Some(Arc::clone(&cancel_overflow)),
            );
            ::tokio::pin!(driver_fut);

            let scenario = async {
                let mut call_fut = Some(Box::pin(
                    client.run_rpc_with_timeout(envelope(), Duration::from_secs(5)),
                ));
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                // Drive the call until it has sent IssueCall and received its
                // PendingId (so PendingCancelGuard is Armed while awaiting reply_rx).
                for _ in 0..8 {
                    assert!(
                        call_fut
                            .as_mut()
                            .unwrap()
                            .as_mut()
                            .poll(&mut cx)
                            .is_pending()
                    );
                    ::tokio::task::yield_now().await;
                }

                // Reserve the sole command-channel permit while the receive queue
                // is empty, so `drive_loop_mut` is parked in `select!`.
                let permit = cmd_tx.reserve().await.expect("reserve sole permit");

                // Drop the already-admitted call future: `try_send(Cancel)` hits
                // `Full` and notifies `cancel_overflow`.
                drop(call_fut.take());

                // Release the reserved permit without sending any command: nothing
                // arrives on `cmd_rx` and `poll()` stays pending, so only the
                // direct `Notify` wake can drive the sweep.
                drop(permit);

                ::tokio::time::sleep(Duration::from_millis(25)).await;
            };

            ::tokio::select! {
                _ = &mut driver_fut => panic!("drive_loop_mut exited unexpectedly"),
                _ = scenario => {}
            }
        }

        // The call was already admitted (not deferred), and the direct Notify
        // wake must have swept both `wakers` and `Rpc` pending correlation.
        assert_eq!(driver.pending_outbound(), (1, 0));
        assert_eq!(
            driver.waker_count(),
            0,
            "direct Notify wake must sweep already-admitted call from wakers"
        );
        assert_eq!(
            driver.rpc_pending_count(),
            0,
            "direct Notify wake must cancel already-admitted call in Rpc"
        );
    }

    #[::tokio::test]
    async fn full_command_queue_notifies_driver_and_sweeps_cancelled_deferred_calls() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct RecordingBackpressuredAdapter {
            queued: Vec<DistMessage>,
            flushed: Arc<Mutex<Vec<DistMessage>>>,
            writable: Arc<AtomicBool>,
        }

        impl AsyncAdapter for RecordingBackpressuredAdapter {
            type Error = DummyError;

            async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
                Ok(())
            }

            fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
                if !self.queued.is_empty() {
                    return Err(EnqueueError::BufferFull {
                        msg: Box::new(msg),
                        pending_bytes: self.queued.len(),
                    });
                }
                self.queued.push(msg);
                Ok(())
            }

            fn try_flush(&mut self) -> Result<usize, Self::Error> {
                if self.writable.load(Ordering::Acquire) && !self.queued.is_empty() {
                    let n = self.queued.len();
                    self.flushed.lock().unwrap().append(&mut self.queued);
                    return Ok(n);
                }
                Ok(0)
            }

            fn pending_write_bytes(&self) -> usize {
                self.queued.len()
            }

            async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
                std::future::pending().await
            }

            fn negotiated_flags(&self) -> DFlags {
                DFlags::default()
            }
        }

        let flushed = Arc::new(Mutex::new(Vec::new()));
        let writable = Arc::new(AtomicBool::new(false));
        let adapter = RecordingBackpressuredAdapter {
            queued: Vec::new(),
            flushed: Arc::clone(&flushed),
            writable: Arc::clone(&writable),
        };
        let (cmd_tx, cmd_rx) = mpsc::channel(2);
        let cancel_overflow = Arc::new(Notify::new());
        let driver = AsyncRpcDriver::new(adapter, test_rpc());
        let task = ::tokio::spawn(drive_loop_with_cancel_overflow(
            driver,
            cmd_rx,
            None,
            Some(Arc::clone(&cancel_overflow)),
        ));
        let client: AsyncClient<RecordingBackpressuredAdapter, TestError> = AsyncClient {
            cmd_tx,
            cancel_overflow: Arc::clone(&cancel_overflow),
            task,
            rpc_timeout: Duration::from_secs(5),
            _marker: PhantomData,
        };

        let make_env = |name: &'static str| RpcEnvelope {
            module: Atom::known(name),
            function: Atom::known("f"),
            args: Term::Nil,
            label: name,
        };

        // Issue three calls: call1 occupies the adapter's single slot; call2
        // and call3 sit in `deferred_outbound`.
        {
            let fut1 = client.run_rpc_with_timeout(make_env("first"), Duration::from_secs(5));
            let mut fut2 = Some(Box::pin(
                client.run_rpc_with_timeout(make_env("dropped"), Duration::from_secs(5)),
            ));
            let fut3 = client.run_rpc_with_timeout(make_env("kept"), Duration::from_secs(5));
            ::tokio::pin!(fut1);
            ::tokio::pin!(fut3);

            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            for _ in 0..8 {
                assert!(fut1.as_mut().poll(&mut cx).is_pending());
                assert!(fut2.as_mut().unwrap().as_mut().poll(&mut cx).is_pending());
                assert!(fut3.as_mut().poll(&mut cx).is_pending());
                ::tokio::task::yield_now().await;
            }

            // Reserve all command permits so dropping `fut2` hits `Full` and
            // wakes the driver via `cancel_overflow`, then drop the permits
            // without sending any command.
            let p1 = client.cmd_tx.reserve().await.expect("reserve permit 1");
            let p2 = client.cmd_tx.reserve().await.expect("reserve permit 2");
            drop(fut2.take());
            drop((p1, p2));

            ::tokio::time::sleep(Duration::from_millis(20)).await;

            // Now allow the adapter to flush: call1 and call3 must ship, while
            // the cancelled call2 must have been purged from `deferred_outbound`.
            writable.store(true, Ordering::Release);
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            while flushed.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline {
                ::tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // Give one extra retry window to be sure no third message is emitted.
            ::tokio::time::sleep(Duration::from_millis(30)).await;

            let sent = flushed.lock().unwrap();
            assert_eq!(
                sent.len(),
                2,
                "only live calls (first and kept) should flush after overflow sweep"
            );
            let debug_dump = format!("{sent:?}");
            assert!(
                debug_dump.contains("first"),
                "missing first call: {debug_dump}"
            );
            assert!(
                debug_dump.contains("kept"),
                "missing kept call: {debug_dump}"
            );
            assert!(
                !debug_dump.contains("dropped"),
                "cancelled call must not ship after cancel_overflow sweep: {debug_dump}"
            );
        }
        let shutdown = client.shutdown().await;
        assert!(shutdown.clean);
    }
}
