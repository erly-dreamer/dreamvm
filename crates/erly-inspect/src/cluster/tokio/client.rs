//! `ClusterTokioClient`, the connection-owning async client over the cluster
//! codec.
//!
//! The client holds the dist adapter and [`Rpc`] correlation state behind a
//! `tokio::sync::Mutex` and drives each round-trip inline. The cluster codec
//! hands each verb back as a `(PendingId, DistMessage, ReplyParser<T>)`
//! triple, with the reply parser bound to the specific verb; driving the
//! round-trip inline keeps that per-verb parser in scope.

use std::time::{Duration, Instant};

use crate::cluster::{ClusterError, ReplyParser, SessionError, app, code, ets, process, system};
use crate::deps::erly_erldist::{
    AsyncAdapter, DistEvent, DistMessage, HandshakeIdentity, NodeDownReason, PeerInfo,
};
use crate::deps::erly_rpc::{LocalCaller, PendingId, Rpc, RpcEnvelope, Status, take_badrpc_reason};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};
use tokio::sync::Mutex;

use crate::cluster::tokio::error::{ClusterTokioClientError, map_session_error};

/// Default per-call timeout: 5s (matches the blocking sibling).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// `Instant::now() + timeout` with saturation on overflow.
///
/// The naive `Instant + Duration` panics when the sum is unrepresentable,
/// and the caller-supplied timeout has no upper bound (same shape as
/// `erly_dist::blocking::internal::deadline_after`).
fn deadline_after(timeout: Duration) -> Instant {
    Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(60 * 60 * 24 * 365 * 10))
}

struct Inner<A> {
    adapter: A,
    rpc: Rpc,
}

/// Cancels an allocated RPC entry when an async drive future is dropped.
///
/// Async cancellation drops this guard before releasing the surrounding
/// `Inner` mutex guard, so the pending entry is removed while the `Rpc` state
/// machine is still exclusively borrowed. Calling `cancel` after a completed
/// or disconnected request is harmless: those paths have already removed the
/// entry.
struct PendingCall<'a> {
    rpc: &'a mut Rpc,
    id: PendingId,
}

impl<'a> PendingCall<'a> {
    fn new(rpc: &'a mut Rpc, id: PendingId) -> Self {
        Self { rpc, id }
    }
}

impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.rpc.cancel(self.id);
    }
}

/// A connection-owning async client for BEAM-cluster introspection.
///
/// Wraps the cluster codec (`erly_inspect::cluster`) and drives it with an async
/// adapter. Each method allocates a `(PendingId, DistMessage, ReplyParser<T>)`
/// triple from the codec, sends the message, then polls the adapter until the
/// reply arrives.
///
/// Methods take `&self` -- the adapter and rpc are wrapped in a
/// `tokio::sync::Mutex`, so concurrent callers serialize on this client's
/// local lock: a second call waits for the in-flight one to release the
/// mutex before it can start driving.
///
/// Dropping a method future cancels its local [`Rpc`] entry before releasing
/// the mutex. This does not retract work already sent to the peer, but any
/// eventual reply is ignored instead of accumulating retained correlation
/// state.
///
/// Generic over the dist-adapter `A` so tests can substitute a mock.
/// Production code uses [`erly_dist::tokio::DistConnection`] via
/// [`ClusterTokioClient::connect`].
pub struct ClusterTokioClient<
    A: AsyncAdapter + Send + 'static = crate::deps::erly_erldist_tokio::DistConnection,
> {
    inner: Mutex<Inner<A>>,
    peer_info: PeerInfo,
    timeout: Duration,
}

impl ClusterTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for cluster queries.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`] and sets
    /// the default per-call timeout to [`DEFAULT_TIMEOUT`] (5s).
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, ClusterTokioClientError> {
        // Validate the local identity before starting the fallible network
        // setup, mirroring the blocking constructor: an invalid `local` must
        // surface as `ZeroCreation` even when the handshake would also fail.
        let lc = LocalCaller::try_from(local).map_err(ClusterTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(ClusterTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        Ok(Self::with_adapter(conn, rpc, peer_info))
    }

    /// Flush the TCP write buffer, perform a half-close, then drop the
    /// connection.
    ///
    /// Drains any outbound messages queued in the `Rpc` state machine
    /// before calling [`erly_dist::tokio::DistConnection::close`], which
    /// flushes the socket write buffer and issues a TCP half-close. Errors
    /// from `DistConnection::close` are ignored; the connection is going away
    /// regardless.
    ///
    /// Use this instead of [`close`] when you want pending dist-protocol
    /// writes (including auto-replies from the drive loop) drained onto
    /// the wire before the OS-level close. The drain is best-effort:
    /// outbound send and close errors are ignored, so completion does not
    /// prove every write was delivered.
    ///
    /// [`close`]: ClusterTokioClient::close
    pub async fn close_graceful(self) {
        let mut inner = self.inner.into_inner();
        while let Some(msg) = inner.rpc.take_outbound() {
            let _ = inner.adapter.send(msg).await;
        }
        let _ = inner.adapter.close().await;
    }
}

impl<A: AsyncAdapter + Send + 'static> ClusterTokioClient<A>
where
    A::Error: std::error::Error + Send + Sync + 'static,
{
    /// Build a `ClusterTokioClient` from caller-supplied parts.
    ///
    /// Composition point for non-default adapters: tests substitute a
    /// `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`; Node-bound
    /// constructors on `erly-node-tokio` build the adapter and `Rpc`
    /// themselves, then call this.
    ///
    /// The default per-call timeout is [`DEFAULT_TIMEOUT`] (5s).
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            inner: Mutex::new(Inner { adapter, rpc }),
            peer_info,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// The identity of the remote peer this client was constructed with.
    ///
    /// [`connect`](ClusterTokioClient::connect) records the identity the
    /// completed dist handshake produced; [`Self::with_adapter`] stores
    /// the caller-supplied [`PeerInfo`] verbatim.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Drain pending outbound messages and shut down the adapter.
    ///
    /// Extracts the adapter from the mutex and drops it. Any outbound messages
    /// queued in the `Rpc` state machine (e.g. `MONITOR_P_EXIT` auto-replies
    /// that the drive loop enqueued but did not yet send) are drained and
    /// sent best-effort before the adapter is dropped; send errors on close
    /// are silently ignored since the connection is going away regardless.
    ///
    /// For the concrete [`erly_dist::tokio::DistConnection`] adapter, the
    /// adapter's own `Drop` impl performs a synchronous OS-level close. A
    /// `close_graceful()` that flushes the TCP write buffer and performs a
    /// half-close is available on `ClusterTokioClient<DistConnection>`.
    pub async fn close(self) {
        let mut inner = self.inner.into_inner();
        while let Some(msg) = inner.rpc.take_outbound() {
            let _ = inner.adapter.send(msg).await;
        }
        // Drop `inner` here -- adapter.drop() closes the underlying transport.
    }

    /// Override the default per-call timeout.
    ///
    /// Applies to every subsequent call on this client. Initial default: 5s.
    /// The duration is stored verbatim, so any `Duration` round-trips.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// The configured per-call timeout.
    ///
    /// This is the value `set_timeout` stored, not necessarily the
    /// effective budget: `deadline_after` saturates a deadline that
    /// `Instant` cannot represent, so an extreme configured value is
    /// capped at that horizon.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Attempt to acquire the inner mutex without blocking.
    ///
    /// Returns `true` if the lock was acquired (and immediately released),
    /// `false` if the mutex is currently held. Used only in integration
    /// tests to verify the lock is released after a future is dropped.
    #[doc(hidden)]
    pub fn try_lock_inner_for_test(&self) -> bool {
        self.inner.try_lock().is_ok()
    }

    /// Acquire the inner mutex within the call's remaining budget.
    ///
    /// Concurrent callers serialize over the inner mutex, which the active
    /// call holds through its drive; waiting on that holder is part of the
    /// caller's budget, so acquisition shares the same absolute deadline as
    /// the drive itself. `tokio::sync::Mutex::lock` is cancellation-safe:
    /// a timed-out (dropped) acquire future only releases this caller's
    /// queue ticket.
    async fn lock_within(
        &self,
        deadline: Instant,
        call: &'static str,
    ) -> Result<tokio::sync::MutexGuard<'_, Inner<A>>, ClusterTokioClientError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ClusterTokioClientError::RpcTimeout { call });
        }
        tokio::time::timeout(remaining, self.inner.lock())
            .await
            .map_err(|_| ClusterTokioClientError::RpcTimeout { call })
    }

    // ------------------------------------------------------------------
    // Internal async drive loops
    // ------------------------------------------------------------------

    /// Drive one async RPC round trip using the cluster codec's triple API.
    ///
    /// Called after the triple has been allocated under the lock. Sends `msg`,
    /// polls the adapter until the reply for `pending_id` arrives, applies
    /// `parser`, and maps errors with `call` as the label.
    ///
    /// Takes a lock-guard for `inner` so we continue holding the lock from the
    /// allocation step through the full drive -- the Rpc state machine and
    /// adapter are always accessed together.
    async fn drive_inner<T>(
        inner: &mut Inner<A>,
        pending_id: PendingId,
        msg: DistMessage,
        parser: ReplyParser<T>,
        call: &'static str,
        deadline: Instant,
    ) -> Result<T, ClusterTokioClientError>
    where
        T: Send + 'static,
    {
        let Inner { adapter, rpc } = inner;
        let pending = PendingCall::new(rpc, pending_id);

        // Short-circuit on a once-closed connection.
        if let Some(reason) = pending.rpc.close_reason().cloned() {
            return Err(ClusterTokioClientError::NodeDown {
                call,
                reason: Some(reason),
            });
        }

        // Refuse admission on an already-expired budget before the wire
        // send: a shared deadline (e.g. `ets_first_keys`' probe + call)
        // must not submit a leg the caller's budget can no longer cover.
        if Instant::now() >= deadline {
            return Err(ClusterTokioClientError::RpcTimeout { call });
        }

        adapter
            .send(msg)
            .await
            .map_err(|e| map_session_error(SessionError::Adapter(e), call))?;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ClusterTokioClientError::RpcTimeout { call });
            }

            let events = tokio::time::timeout(remaining, adapter.poll())
                .await
                .map_err(|_| ClusterTokioClientError::RpcTimeout { call })?
                .map_err(|e| map_session_error(SessionError::Adapter(e), call))?;

            // Capture the close reason before on_event purges the pending
            // entry (which is what turns the next poll into Status::Unknown).
            let close_reason = observe_close_reason(&events);
            for event in events {
                pending.rpc.on_event(event);
            }
            while let Some(out) = pending.rpc.take_outbound() {
                adapter
                    .send(out)
                    .await
                    .map_err(|e| map_session_error(SessionError::Adapter(e), call))?;
            }

            match pending.rpc.poll(pending_id) {
                Status::Ready(mut reply) => {
                    if let Some(reason) = take_badrpc_reason(&mut reply) {
                        return Err(map_session_error(
                            SessionError::<A::Error>::BadRpc(reason),
                            call,
                        ));
                    }
                    return parser.parse(reply).map_err(|reason| {
                        map_session_error(SessionError::<A::Error>::BadReply { reason }, call)
                    });
                }
                Status::Pending => {
                    if Instant::now() >= deadline {
                        return Err(ClusterTokioClientError::RpcTimeout { call });
                    }
                }
                Status::Unknown => {
                    return Err(ClusterTokioClientError::NodeDown {
                        call,
                        reason: close_reason,
                    });
                }
            }
        }
    }

    /// Drive a codec-delegated RPC call (for net_kernel / global delegates).
    ///
    /// Takes an `RpcEnvelope` from a codec sibling's encoder. The `parse`
    /// closure receives the raw reply term and the call label.
    async fn drive_codec<T, F>(
        &self,
        env: RpcEnvelope,
        parse: F,
        call: &'static str,
    ) -> Result<T, ClusterTokioClientError>
    where
        T: Send + 'static,
        F: FnOnce(Term, &'static str) -> Result<T, crate::cluster::ReplyParseError>
            + Send
            + 'static,
    {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        // The call's clock origin is method entry: the deadline is captured
        // before waiting on the mutex and before registration + submission,
        // so none of those phases restart the caller's budget.
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, call).await?;

        let (pending_id, msg) = inner.rpc.call(module, function, args);
        let Inner { adapter, rpc } = &mut *inner;
        let pending = PendingCall::new(rpc, pending_id);

        if let Some(reason) = pending.rpc.close_reason().cloned() {
            return Err(ClusterTokioClientError::NodeDown {
                call,
                reason: Some(reason),
            });
        }

        // Refuse admission on an already-expired budget before the wire
        // send (same gate as `drive_inner`).
        if Instant::now() >= deadline {
            return Err(ClusterTokioClientError::RpcTimeout { call });
        }

        adapter
            .send(msg)
            .await
            .map_err(|e| map_session_error(SessionError::Adapter(e), call))?;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ClusterTokioClientError::RpcTimeout { call });
            }

            let events = tokio::time::timeout(remaining, adapter.poll())
                .await
                .map_err(|_| ClusterTokioClientError::RpcTimeout { call })?
                .map_err(|e| map_session_error(SessionError::Adapter(e), call))?;

            // Capture the close reason before on_event purges the pending
            // entry (which is what turns the next poll into Status::Unknown).
            let close_reason = observe_close_reason(&events);
            for event in events {
                pending.rpc.on_event(event);
            }
            while let Some(out) = pending.rpc.take_outbound() {
                adapter
                    .send(out)
                    .await
                    .map_err(|e| map_session_error(SessionError::Adapter(e), call))?;
            }

            match pending.rpc.poll(pending_id) {
                Status::Ready(mut reply) => {
                    if let Some(reason) = take_badrpc_reason(&mut reply) {
                        return Err(map_session_error(
                            SessionError::<A::Error>::BadRpc(reason),
                            call,
                        ));
                    }
                    return parse(reply, label).map_err(|reason| {
                        map_session_error(SessionError::<A::Error>::BadReply { reason }, call)
                    });
                }
                Status::Pending => {
                    if Instant::now() >= deadline {
                        return Err(ClusterTokioClientError::RpcTimeout { call });
                    }
                }
                Status::Unknown => {
                    return Err(ClusterTokioClientError::NodeDown {
                        call,
                        reason: close_reason,
                    });
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Liveness probe
    // ------------------------------------------------------------------

    /// Zero-side-effect liveness probe via `erlang:node/0`.
    ///
    /// Returns the peer's own node name atom.
    pub async fn probe(&self) -> Result<Atom, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "probe").await?;
        let (pending_id, msg, parser) = system::node(&mut inner.rpc)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "probe"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "probe", deadline).await
    }

    // ------------------------------------------------------------------
    // process verbs
    // ------------------------------------------------------------------

    /// Call `erlang:processes/0` and return the list of all pids.
    pub async fn process_list(&self) -> Result<Vec<Pid>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "process_list").await?;
        let (pending_id, msg, parser) = process::list(&mut inner.rpc)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "process_list"))?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "process_list",
            deadline,
        )
        .await
    }

    /// Call `erlang:process_info/2` for `pid` with `keys`.
    ///
    /// Returns `Ok(None)` if the process has exited (OTP returns `undefined`);
    /// `Ok(Some(info))` otherwise.
    pub async fn process_info(
        &self,
        pid: Pid,
        keys: process::ProcessInfoKeys,
    ) -> Result<Option<process::ProcessInfo>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "process_info").await?;
        let (pending_id, msg, parser) = process::info(&mut inner.rpc, pid, keys)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "process_info"))?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "process_info",
            deadline,
        )
        .await
    }

    /// Call `erlang:registered/0` and return the registered names.
    pub async fn registered(
        &self,
    ) -> Result<Vec<process::RegisteredEntry>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "registered").await?;
        let (pending_id, msg, parser) = process::registered(&mut inner.rpc)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "registered"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "registered", deadline).await
    }

    /// Call `erlang:whereis/1` for `name`.
    pub async fn whereis(
        &self,
        name: Atom,
    ) -> Result<Option<process::WhereisTarget>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "whereis").await?;
        let (pending_id, msg, parser) = process::whereis(&mut inner.rpc, name)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "whereis"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "whereis", deadline).await
    }

    /// Call `erlang:is_process_alive/1` for `pid`.
    ///
    /// The call runs on the connected peer, so `pid` must identify a process
    /// on that peer: a pid from another node fails as a remote error (the
    /// `{badrpc, {'EXIT', {badarg, _}}}` envelope), and a pid from a
    /// previous incarnation of the peer reports `false`.
    pub async fn is_alive(&self, pid: Pid) -> Result<bool, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "is_alive").await?;
        let (pending_id, msg, parser) = process::is_alive(&mut inner.rpc, pid)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "is_alive"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "is_alive", deadline).await
    }

    // ------------------------------------------------------------------
    // app verbs
    // ------------------------------------------------------------------

    /// Call `application:which_applications/0`.
    pub async fn which_applications(
        &self,
    ) -> Result<Vec<app::ApplicationEntry>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "which_applications").await?;
        let (pending_id, msg, parser) = app::which_applications(&mut inner.rpc).map_err(|e| {
            map_session_error(SessionError::<A::Error>::Cluster(e), "which_applications")
        })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "which_applications",
            deadline,
        )
        .await
    }

    /// Call `application:loaded_applications/0`.
    pub async fn loaded_applications(
        &self,
    ) -> Result<Vec<app::ApplicationEntry>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "loaded_applications").await?;
        let (pending_id, msg, parser) = app::loaded_applications(&mut inner.rpc).map_err(|e| {
            map_session_error(SessionError::<A::Error>::Cluster(e), "loaded_applications")
        })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "loaded_applications",
            deadline,
        )
        .await
    }

    /// Call `supervisor:which_children/1` for `root` (one level only).
    pub async fn supervision_tree(
        &self,
        root: app::SupervisorRef,
    ) -> Result<app::SupervisionTree, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "supervision_tree").await?;
        let (pending_id, msg, parser) =
            app::supervision_tree(&mut inner.rpc, root).map_err(|e| {
                map_session_error(SessionError::<A::Error>::Cluster(e), "supervision_tree")
            })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "supervision_tree",
            deadline,
        )
        .await
    }

    /// Call `application_controller:get_master/1` for `app`.
    pub async fn application_master(
        &self,
        app_name: Atom,
    ) -> Result<Option<Pid>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "application_master").await?;
        let (pending_id, msg, parser) =
            app::application_master(&mut inner.rpc, app_name).map_err(|e| {
                map_session_error(SessionError::<A::Error>::Cluster(e), "application_master")
            })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "application_master",
            deadline,
        )
        .await
    }

    /// Call `application_master:get_child/1` for an application master.
    pub async fn application_master_child(
        &self,
        master: Pid,
    ) -> Result<Option<Pid>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self
            .lock_within(deadline, "application_master_child")
            .await?;
        let (pending_id, msg, parser) = app::application_master_child(&mut inner.rpc, master)
            .map_err(|e| {
                map_session_error(
                    SessionError::<A::Error>::Cluster(e),
                    "application_master_child",
                )
            })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "application_master_child",
            deadline,
        )
        .await
    }

    /// Call `supervisor:count_children/1` for `root`.
    pub async fn count_children(
        &self,
        root: app::SupervisorRef,
    ) -> Result<app::ChildCounts, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "count_children").await?;
        let (pending_id, msg, parser) = app::count_children(&mut inner.rpc, root).map_err(|e| {
            map_session_error(SessionError::<A::Error>::Cluster(e), "count_children")
        })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "count_children",
            deadline,
        )
        .await
    }

    // ------------------------------------------------------------------
    // code verbs
    // ------------------------------------------------------------------

    /// Call `code:all_loaded/0`.
    pub async fn code_all_loaded(&self) -> Result<Vec<code::ModuleEntry>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "code_all_loaded").await?;
        let (pending_id, msg, parser) = code::all_loaded(&mut inner.rpc).map_err(|e| {
            map_session_error(SessionError::<A::Error>::Cluster(e), "code_all_loaded")
        })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "code_all_loaded",
            deadline,
        )
        .await
    }

    /// Call `code:module_status/0`.
    pub async fn code_module_status_all(
        &self,
    ) -> Result<Vec<(Atom, code::ModuleStatus)>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "code_module_status_all").await?;
        let (pending_id, msg, parser) = code::module_status_all(&mut inner.rpc).map_err(|e| {
            map_session_error(
                SessionError::<A::Error>::Cluster(e),
                "code_module_status_all",
            )
        })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "code_module_status_all",
            deadline,
        )
        .await
    }

    /// Call `code:which(module)`.
    ///
    /// Returns the module's source location (`Some(ModuleSource)` for a file
    /// path, `Preloaded`, or `CoverCompiled`), or `None` when the peer's code
    /// server replies `non_existing`.
    pub async fn code_which(
        &self,
        module: Atom,
    ) -> Result<Option<code::ModuleSource>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "code_which").await?;
        let (pending_id, msg, parser) = code::which(&mut inner.rpc, module)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "code_which"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "code_which", deadline).await
    }

    // ------------------------------------------------------------------
    // ets verbs
    // ------------------------------------------------------------------

    /// Call `ets:all/0`.
    pub async fn ets_all(&self) -> Result<Vec<ets::EtsTableId>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "ets_all").await?;
        let (pending_id, msg, parser) = ets::all(&mut inner.rpc)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "ets_all"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "ets_all", deadline).await
    }

    /// Call `ets:info/1` for `table`, filtered to `keys`.
    ///
    /// Returns `Ok(None)` if the table does not exist.
    pub async fn ets_info(
        &self,
        table: ets::EtsTableId,
        keys: ets::EtsInfoKeys,
    ) -> Result<Option<ets::EtsInfo>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "ets_info").await?;
        let (pending_id, msg, parser) = ets::info(&mut inner.rpc, table, keys)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "ets_info"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "ets_info", deadline).await
    }

    /// Call `ets:info(Table, fixed)` -- whether the table is currently fixed.
    ///
    /// Returns `Ok(None)` if the table does not exist.
    pub async fn ets_fixed(
        &self,
        table: ets::EtsTableId,
    ) -> Result<Option<bool>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "ets_fixed").await?;
        let (pending_id, msg, parser) = ets::fixed(&mut inner.rpc, table)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "ets_fixed"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "ets_fixed", deadline).await
    }

    /// Call `ets:info(Table, safe_fixed_monotonic_time)`.
    ///
    /// Returns `Ok(None)` if the table does not exist.
    pub async fn ets_fixation(
        &self,
        table: ets::EtsTableId,
    ) -> Result<Option<ets::EtsFixation>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "ets_fixation").await?;
        let (pending_id, msg, parser) = ets::fixation(&mut inner.rpc, table)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "ets_fixation"))?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "ets_fixation",
            deadline,
        )
        .await
    }

    /// Call `erly_companion:ets_first_keys/2` to retrieve up to `max` keys
    /// from `table` in traversal order.
    ///
    /// Requires the `erly_companion` module to be resolvable on the peer
    /// (e.g. loaded via `erly_inspect::anchor`). Probes with
    /// `code:which(erly_companion)` first: a peer resolves a module that is
    /// loaded *or* merely present on its code path, so a passing probe
    /// establishes discoverability, not the loaded module's version or
    /// exported surface. Surfaces `Cluster { source:
    /// SessionError::Cluster(CompanionRequired), .. }` when the peer's
    /// code server replies `non_existing`. See
    /// [`Session::ets_first_keys`](crate::cluster::Session::ets_first_keys)
    /// for the full contract.
    ///
    /// The probe and the companion call share a single deadline so the total
    /// wall-clock budget honours the caller's timeout, matching the blocking
    /// sibling's `Session::ets_first_keys` and OTP's `rpc:block_call/4` (which
    /// applies one timeout to the whole operation). Computing a fresh deadline
    /// per inner call would let the budget approach 2x the caller's intent.
    ///
    /// Keys are returned as raw `Term` values because ETS keys are arbitrary
    /// Erlang terms. The traversal never accumulates OTP's `$end_of_table`
    /// sentinel, so that atom cannot appear in the returned list.
    pub async fn ets_first_keys(
        &self,
        table: ets::EtsTableId,
        max: usize,
    ) -> Result<Vec<Term>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "ets_first_keys").await?;

        // Probe companion presence with `code:which(erly_companion)`. A `None`
        // reply (OTP `non_existing`) means the module is absent; surface
        // `CompanionRequired` rather than issuing the companion call, which
        // would otherwise come back as `{badrpc, {'EXIT', {undef, ...}}}`.
        // Reusing the `code::which` codec gives the same present/absent
        // semantics the blocking `probe_companion` derives from the same
        // `code:which/1` round trip.
        let companion = Atom::known("erly_companion");
        let (pending_id, msg, parser) =
            code::which(&mut inner.rpc, companion.clone()).map_err(|e| {
                map_session_error(SessionError::<A::Error>::Cluster(e), "ets_first_keys")
            })?;
        let present = Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "ets_first_keys",
            deadline,
        )
        .await?;
        if present.is_none() {
            return Err(map_session_error(
                SessionError::<A::Error>::Cluster(ClusterError::CompanionRequired {
                    module: companion,
                }),
                "ets_first_keys",
            ));
        }

        let (pending_id, msg, parser) =
            ets::first_keys(&mut inner.rpc, table, max).map_err(|e| {
                map_session_error(SessionError::<A::Error>::Cluster(e), "ets_first_keys")
            })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "ets_first_keys",
            deadline,
        )
        .await
    }

    // ------------------------------------------------------------------
    // system verbs
    // ------------------------------------------------------------------

    /// Call `erlang:system_info/1` for a single key.
    pub async fn system_info_one(
        &self,
        key: system::SystemInfoKey,
    ) -> Result<system::SystemInfoValue, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "system_info_one").await?;
        let (pending_id, msg, parser) = system::system_info(&mut inner.rpc, key).map_err(|e| {
            map_session_error(SessionError::<A::Error>::Cluster(e), "system_info_one")
        })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "system_info_one",
            deadline,
        )
        .await
    }

    /// Call `erlang:memory/0`.
    pub async fn memory(&self) -> Result<system::MemorySnapshot, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "memory").await?;
        let (pending_id, msg, parser) = system::memory(&mut inner.rpc)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "memory"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "memory", deadline).await
    }

    /// Call `erlang:statistics/1` for `key`.
    pub async fn statistics(
        &self,
        key: system::StatisticsKey,
    ) -> Result<system::StatisticsValue, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "statistics").await?;
        let (pending_id, msg, parser) = system::statistics(&mut inner.rpc, key)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "statistics"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "statistics", deadline).await
    }

    /// Call `erlang:system_info(schedulers_online)`.
    pub async fn schedulers_online(&self) -> Result<u32, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "schedulers_online").await?;
        let (pending_id, msg, parser) = system::schedulers_online(&mut inner.rpc).map_err(|e| {
            map_session_error(SessionError::<A::Error>::Cluster(e), "schedulers_online")
        })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "schedulers_online",
            deadline,
        )
        .await
    }

    /// Call `erlang:nodes/0`.
    pub async fn nodes(&self) -> Result<Vec<erly_symbols::NodeName>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "nodes").await?;
        let (pending_id, msg, parser) = system::nodes(&mut inner.rpc)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "nodes"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "nodes", deadline).await
    }

    /// Call `erlang:nodes(Filter)`.
    pub async fn nodes_filtered(
        &self,
        filter: system::NodeFilter,
    ) -> Result<Vec<erly_symbols::NodeName>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "nodes_filtered").await?;
        let (pending_id, msg, parser) =
            system::nodes_filtered(&mut inner.rpc, filter).map_err(|e| {
                map_session_error(SessionError::<A::Error>::Cluster(e), "nodes_filtered")
            })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "nodes_filtered",
            deadline,
        )
        .await
    }

    /// Call `erlang:nodes(connected)` -- visible AND hidden peers.
    ///
    /// `nodes/0` returns only visible (published) peers. Hidden initiator-side
    /// clients (no `DFLAG_PUBLISHED`) are invisible to `nodes/0`. Use this
    /// method for partition detection and topology surveys that must account
    /// for hidden peers.
    pub async fn nodes_connected(
        &self,
    ) -> Result<Vec<erly_symbols::NodeName>, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "nodes_connected").await?;
        let (pending_id, msg, parser) = system::nodes_connected(&mut inner.rpc).map_err(|e| {
            map_session_error(SessionError::<A::Error>::Cluster(e), "nodes_connected")
        })?;
        Self::drive_inner(
            &mut inner,
            pending_id,
            msg,
            parser,
            "nodes_connected",
            deadline,
        )
        .await
    }

    /// Call `erlang:system_flag(Flag, Value)`.
    ///
    /// Flags owned by the calling process are scoped to the call: the
    /// operation runs in the peer's transient rpc worker. See
    /// [`system::SystemFlag::MultiScheduling`] and
    /// [`system::SystemFlag::SchedulerWallTime`].
    pub async fn system_flag(
        &self,
        flag: system::SystemFlag,
    ) -> Result<system::SystemFlagPrevious, ClusterTokioClientError> {
        let deadline = deadline_after(self.timeout());
        let mut inner = self.lock_within(deadline, "system_flag").await?;
        let (pending_id, msg, parser) = system::system_flag(&mut inner.rpc, flag)
            .map_err(|e| map_session_error(SessionError::<A::Error>::Cluster(e), "system_flag"))?;
        Self::drive_inner(&mut inner, pending_id, msg, parser, "system_flag", deadline).await
    }

    // ------------------------------------------------------------------
    // net_kernel codec verbs
    // ------------------------------------------------------------------

    /// Call `net_kernel:get_state/0` and decode the distribution state map.
    ///
    /// Requires OTP 25.0 or later.
    pub async fn net_kernel_state(
        &self,
    ) -> Result<crate::net_kernel::DistState, ClusterTokioClientError> {
        self.drive_codec(
            crate::net_kernel::encode_get_state_call(),
            |t, label| crate::net_kernel::parse_get_state_reply(t, label).map_err(Into::into),
            "net_kernel_state",
        )
        .await
    }

    /// Call `net_kernel:nodename/0` and return the peer's node name.
    pub async fn peer_node_name(
        &self,
    ) -> Result<crate::net_kernel::NodenameOutcome, ClusterTokioClientError> {
        self.drive_codec(
            crate::net_kernel::encode_nodename_call(),
            |t, label| crate::net_kernel::parse_nodename_reply(t, label).map_err(Into::into),
            "peer_node_name",
        )
        .await
    }

    /// Call `net_kernel:get_net_ticktime/0` and return the tick-time setting.
    pub async fn net_ticktime(
        &self,
    ) -> Result<crate::net_kernel::NetTicktime, ClusterTokioClientError> {
        self.drive_codec(
            crate::net_kernel::encode_get_net_ticktime_call(),
            |t, label| {
                crate::net_kernel::parse_get_net_ticktime_reply(t, label).map_err(Into::into)
            },
            "net_ticktime",
        )
        .await
    }

    // ------------------------------------------------------------------
    // global codec verbs
    // ------------------------------------------------------------------

    /// Call `global:registered_names/0` and return the list of globally
    /// registered names as raw terms.
    pub async fn globally_registered_names(&self) -> Result<Vec<Term>, ClusterTokioClientError> {
        self.drive_codec(
            crate::global::encode_registered_names_call(),
            |t, label| crate::global::parse_registered_names_reply(t, label).map_err(Into::into),
            "globally_registered_names",
        )
        .await
    }

    /// Call `global:whereis_name(name)` and return the registered pid if found.
    pub async fn whereis_globally(
        &self,
        name: Term,
    ) -> Result<Option<Pid>, ClusterTokioClientError> {
        self.drive_codec(
            crate::global::encode_whereis_name_call(name),
            |t, label| crate::global::parse_whereis_name_reply(t, label).map_err(Into::into),
            "whereis_globally",
        )
        .await
    }
}

/// Scan a poll's event batch for a `DistEvent::Closed` and return its
/// `NodeDownReason`.
///
/// Called immediately before `rpc.on_event` so the reason can be captured
/// before `on_disconnect` purges the pending entry (which is what turns the
/// next `rpc.poll` into [`Status::Unknown`]).
///
/// Mirrors the sans-io helper in `erly_inspect::cluster`: a poll typically yields at
/// most one `Closed` per batch; if several were ever observed, the last one
/// wins.
fn observe_close_reason(events: &[DistEvent]) -> Option<NodeDownReason> {
    events.iter().rev().find_map(|e| match e {
        DistEvent::Closed { reason } => Some(reason.clone()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use dreamvm_test_support::otp_harness::mock_async::{
        MockAsyncAdapter, mock_peer_info, mock_rpc,
    };

    use super::*;

    #[test]
    fn dropping_pending_call_cancels_rpc_entry() {
        let mut rpc = mock_rpc();
        let (pending_id, _) = rpc.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
        assert_eq!(rpc.debug_pending_variant(pending_id), Some("Awaiting"));

        {
            let _pending = PendingCall::new(&mut rpc, pending_id);
        }

        assert_eq!(rpc.debug_pending_variant(pending_id), None);
    }

    /// An unrepresentable absolute deadline (`Instant + Duration` overflow)
    /// saturates at a far-future horizon instead of panicking inside the
    /// call. Driven here through `set_timeout(Duration::MAX)`, whose stored
    /// value overflows `Instant`'s horizon on this platform.
    #[tokio::test]
    async fn unrepresentable_timeout_saturates_instead_of_panicking() {
        let (adapter, _sent) = MockAsyncAdapter::new(vec![Term::Atom(Atom::known("peer@host"))]);
        let mut live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        live.set_timeout(Duration::MAX);

        let peer = live.probe().await.expect("saturated deadline still serves");
        assert_eq!(peer.as_str(), "peer@host");
    }

    /// An already-expired budget (zero duration) refuses admission before
    /// the wire send on the async drive path.
    #[tokio::test]
    async fn expired_budget_refuses_submission_before_send() {
        let (adapter, sent) = MockAsyncAdapter::new(vec![]);
        let mut live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        live.set_timeout(Duration::ZERO);

        let err = live
            .probe()
            .await
            .expect_err("zero budget must not be admitted");
        assert!(
            matches!(&err, ClusterTokioClientError::RpcTimeout { call } if *call == "probe"),
            "got {err:?}"
        );
        assert!(
            sent.lock().expect("sent lock").is_empty(),
            "expired budget must not send"
        );
    }

    /// Waiting on the inner mutex (held by a concurrent call) is part of
    /// the caller's budget: acquisition bounded by the same deadline gives
    /// up after it instead of queueing behind the holder.
    #[tokio::test]
    async fn lock_wait_shares_call_budget() {
        let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
        let mut live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        live.set_timeout(Duration::ZERO);
        let live = std::sync::Arc::new(live);

        // Hold the inner mutex from another task so the probe must queue.
        let holder = {
            let live = live.clone();
            tokio::spawn(async move {
                let _guard = live.inner.lock().await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;

        let started = Instant::now();
        let err = tokio::time::timeout(Duration::from_secs(1), live.probe())
            .await
            .expect("probe must not wait on the mutex past its own budget")
            .expect_err("expired budget must not be admitted");
        assert!(
            matches!(&err, ClusterTokioClientError::RpcTimeout { call } if *call == "probe"),
            "got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "probe waited {:?} behind the mutex holder",
            started.elapsed()
        );

        holder.abort();
    }
}
