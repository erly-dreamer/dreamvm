//! The standalone async RPC client.
//!
//! [`AsyncClient`] spawns its own driver task via [`drive_loop`] and exposes
//! a single typed call round-trip via [`AsyncClient::run_rpc`] (legacy rex
//! path) or the erpc family ([`AsyncClient::erpc_call`] /
//! [`AsyncClient::erpc_cast`], modern `spawn_request` path). Callers who
//! already have a pool / node task should use [`drive_loop`] directly with
//! their existing task instead.

use std::marker::PhantomData;
use std::time::Duration;

use crate::AsyncAdapter;
use crate::rpc::{ErpcOptions, PendingId, QueryCall, Rpc, RpcCall, RpcCast, RpcEnvelope, Status};
use ::tokio::sync::{mpsc, oneshot};
use ::tokio::task::JoinHandle;
use erly_etf::Term;
use erly_symbols::Atom;

use crate::tokio::rpc::driver::{AsyncRpcDriver, CallOutcome, CastFailure, DriverCmd, drive_loop};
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

/// Standalone async RPC client.
///
/// Spawns its own driver task via [`drive_loop`]; callers who already have a
/// pool / node task should use [`drive_loop`] directly.
///
/// Generic over the adapter `A` (so tests substitute a mock) and the wrapping
/// error type `E` (which must implement `From<DriveError<A::Error>>`).
pub struct AsyncClient<A: AsyncAdapter, E>
where
    E: std::error::Error + Send + Sync + 'static + From<DriveError<A::Error>>,
{
    cmd_tx: mpsc::Sender<DriverCmd>,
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
        let driver = AsyncRpcDriver::new(adapter, rpc);
        let task = ::tokio::spawn(drive_loop(driver, cmd_rx, None));
        Self {
            cmd_tx,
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

    /// Run one RPC round trip with the client's configured
    /// [`rpc_timeout`](AsyncClient::rpc_timeout).
    ///
    /// Encodes the call via the driver task's [`DriverCmd::IssueCall`]
    /// command, then awaits the reply oneshot with a `tokio::time::timeout`
    /// guard. On timeout, sends a `Cancel` command and returns
    /// [`DriveError::Timeout`].
    ///
    /// Tell the driver to drop a pending call that this client has given up
    /// on, awaiting queue capacity rather than dropping the command.
    ///
    /// `try_send` is not enough here. The command channel is bounded, and a
    /// `Cancel` that does not land leaves the driver holding the pending
    /// entry and its waker for the rest of the connection: no reply is coming
    /// (the caller has stopped waiting), and the default
    /// `ProactiveCancel::OnDispatch` only inspects a waker when its reply
    /// arrives. A burst of concurrent timeouts is exactly when the channel is
    /// full, so the drop would be systematic rather than incidental.
    ///
    /// Awaiting is bounded: the driver drains `cmd_rx` every loop iteration
    /// and its outbound path cannot park, so capacity frees up promptly. If
    /// the driver task is gone the send fails at once and there is nothing
    /// left to cancel.
    async fn cancel_pending(&self, pending_id: PendingId) {
        let _ = self.cmd_tx.send(DriverCmd::Cancel { pending_id }).await;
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

        let (reply_tx, reply_rx) = oneshot::channel::<CallOutcome>();
        let (id_tx, id_rx) = oneshot::channel();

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

        // Retrieve the allocated pending id (for cancellation on timeout).
        let pending_id = id_rx
            .await
            .map_err(|_| E::from(DriveError::DriverGone { label }))?;

        // Await the outcome with a timeout guard.
        let result = ::tokio::time::timeout(timeout, reply_rx).await;

        match result {
            // Reply-wins: a reply that resolved (even racing a close) is
            // delivered as CallOutcome::Reply(Ready). See driver's
            // drain_wakers_closed.
            Ok(Ok(CallOutcome::Reply(Status::Ready(term)))) => Ok(term),
            Ok(Ok(CallOutcome::Closed(reason))) => {
                // The peer went down before the reply arrived; the driver
                // resolved the real OTP nodedown reason and forwarded it here.
                Err(E::from(DriveError::NodeDown { label, reason }))
            }
            Ok(Ok(CallOutcome::Reply(Status::Unknown))) => {
                // The pending id resolved to Unknown without a Closed having
                // been forwarded (e.g. the entry was cancelled out from under
                // us). Surface as NodeDown with the most common reason.
                Err(E::from(DriveError::NodeDown {
                    label,
                    reason: ClosedReason::ConnectionClosed,
                }))
            }
            Ok(Ok(CallOutcome::Reply(Status::Pending))) => {
                // Should not happen (the driver fires wakers only on Ready or close).
                // Treat as DriverGone defensively.
                Err(E::from(DriveError::DriverGone { label }))
            }
            Ok(Ok(CallOutcome::SpawnNotNegotiated)) => {
                // Defensive: SpawnNotNegotiated is only fired by the erpc
                // path; the legacy rex `run_rpc` never produces it. Treat
                // as DriverGone if it ever surfaces here.
                Err(E::from(DriveError::DriverGone { label }))
            }
            Ok(Err(_)) => {
                // Oneshot sender dropped = driver task died.
                Err(E::from(DriveError::DriverGone { label }))
            }
            Err(_elapsed) => {
                // Timeout: cancel the pending call and return Timeout.
                self.cancel_pending(pending_id).await;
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
    pub async fn erpc_call_with_options_and_timeout(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
        options: ErpcOptions,
        timeout: Duration,
    ) -> Result<Term, E> {
        let label = Self::ERPC_CALL_LABEL;
        let (reply_tx, reply_rx) = oneshot::channel::<CallOutcome>();
        let (id_tx, id_rx) = oneshot::channel();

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

        // The driver allocates the pending id internally. On
        // SpawnNotNegotiated it forwards `None` (no pending entry to cancel)
        // and the reply oneshot resolves to SpawnNotNegotiated before this
        // id_rx resolves, so the second branch below attributes the failure
        // correctly.
        let pending_id = match id_rx.await {
            Ok(Some(pending_id)) => pending_id,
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
            Ok(Ok(CallOutcome::Reply(Status::Ready(term)))) => Ok(term),
            Ok(Ok(CallOutcome::Closed(reason))) => {
                Err(E::from(DriveError::NodeDown { label, reason }))
            }
            Ok(Ok(CallOutcome::Reply(Status::Unknown))) => Err(E::from(DriveError::NodeDown {
                label,
                reason: ClosedReason::ConnectionClosed,
            })),
            Ok(Ok(CallOutcome::Reply(Status::Pending))) => {
                Err(E::from(DriveError::DriverGone { label }))
            }
            Ok(Ok(CallOutcome::SpawnNotNegotiated)) => {
                Err(E::from(DriveError::SpawnNotNegotiated { label }))
            }
            Ok(Err(_)) => Err(E::from(DriveError::DriverGone { label })),
            Err(_elapsed) => {
                self.cancel_pending(pending_id).await;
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
}
