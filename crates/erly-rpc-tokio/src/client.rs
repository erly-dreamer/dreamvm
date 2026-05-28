//! The standalone async RPC client.
//!
//! [`AsyncClient`] spawns its own driver task via [`drive_loop`] and exposes
//! a single typed call round-trip via [`AsyncClient::run_rpc`]. Consumers who
//! already have a pool / node task should use [`drive_loop`] directly with
//! their existing task instead.

use std::marker::PhantomData;
use std::time::Duration;

use erly_erldist::AsyncAdapter;
use erly_etf::Term;
use erly_rpc::{Rpc, RpcEnvelope, Status};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::driver::{AsyncRpcDriver, CallOutcome, DriverCmd, drive_loop};
use crate::error::{ClosedReason, DriveError};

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
/// Spawns its own driver task via [`drive_loop`]; consumers who already have a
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
        let task = tokio::spawn(drive_loop(driver, cmd_rx, None));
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
    /// Returns the raw reply [`Term`]; the wrapper's query method decodes it.
    pub async fn run_rpc(&self, envelope: RpcEnvelope) -> Result<Term, E> {
        self.run_rpc_with_timeout(envelope, self.rpc_timeout).await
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
        let result = tokio::time::timeout(timeout, reply_rx).await;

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
            Ok(Err(_)) => {
                // Oneshot sender dropped = driver task died.
                Err(E::from(DriveError::DriverGone { label }))
            }
            Err(_elapsed) => {
                // Timeout: cancel the pending call and return Timeout.
                let _ = self.cmd_tx.try_send(DriverCmd::Cancel { pending_id });
                Err(E::from(DriveError::Timeout { label, timeout }))
            }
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
