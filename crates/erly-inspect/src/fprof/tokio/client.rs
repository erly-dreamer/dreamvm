//! `FprofTokioClient` connection type and async BIF wrappers.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::oneshot;

use crate::deps::erly_erldist::{AsyncAdapter, DistEvent, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, PendingId, Rpc, RpcEnvelope, Status, take_badrpc_reason};
use crate::deps::erly_rpc_tokio::{AsyncClient, ClosedReason, ShutdownResult};
use crate::fprof::blocking::_internals::{
    duration_to_ms, encode_profile0_call, encode_profile1_call, encode_sleep_call,
    encode_start_call, encode_stop_call, encode_trace_start_call, encode_trace_stop_call,
    sample_sleep_timeout,
};
use crate::fprof::blocking::{FprofProcs, FprofServerIdentity, FprofStartOutcome};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName};

use crate::fprof::tokio::error::FprofTokioClientError;

/// Default trace filename used by fprof when no `{file, Name}` option
/// is given. Matches `?TRACE_FILE` in `fprof.erl`.
pub const DEFAULT_TRACE_FILE: &str = "fprof.trace";

/// Default envelope timeout for fprof BIF calls.
///
/// 30 seconds covers the profile step, which reads potentially large
/// trace files on the remote node. The sub-second trace start/stop calls
/// are well within this budget; the profile step is the one that can
/// take meaningful time on large traces.
///
/// Wider than the canonical [`erly_dist::tokio::rpc::DEFAULT_RPC_TIMEOUT`]
/// (5s); named distinctly so the canonical symbol is not shadowed.
///
/// For `sample(filename, procs, duration)` the sleep leg uses
/// `FPROF_RPC_TIMEOUT + duration`.
pub const FPROF_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// An async connection to a remote BEAM node for function-call profiling
/// via `fprof:trace/1` (start/stop) and `fprof:profile/0,1`.
///
/// A thin handle over a shared [`AsyncClient`] driver (which owns the
/// adapter task, the RPC correlation state machine, and the reply
/// channel); this type adds the typed fprof query surface. The driver
/// lives behind an `Arc` so that a `sample` future dropped mid-window can
/// leave its exclusive stop owner running on a runtime-owned task (see
/// [`FprofTokioClient::sample`]); [`close`](FprofTokioClient::close)
/// awaits any in-flight attempt before shutting the driver down. Generic
/// over the control-plane adapter so tests can substitute a recording
/// mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`FprofTokioClient::connect`].
///
/// ## Lifecycle
///
/// fprof has a two-stage lifecycle:
///
/// 1. **Trace stage**: `trace_start(filename, procs)` -> workload runs ->
///    `trace_stop()`. The remote node writes trace data to `filename`
///    on its local filesystem.
///
/// 2. **Profile stage**: `profile(filename)` reads the trace file and
///    loads raw profile data into the fprof server's ETS tables on the
///    remote node.
///
/// The trace file remains on the remote node's filesystem. The `sample` sugar
/// combines both stages in one call.
pub struct FprofTokioClient<A: AsyncAdapter + Send + 'static> {
    /// Shared driver handle: the RPC client, the captured runtime, and
    /// the tracker for stop-owner tasks.
    driver: Arc<SharedDriver<A>>,
    peer_info: PeerInfo,
    /// The per-call timeout, stored losslessly. Also governs the
    /// exclusive `trace_stop` attempt behind a `sample` window, which
    /// captures it by value when the owner is created.
    rpc_timeout: Duration,
}

/// State shared between the client handle and the stop-owner tasks an
/// abandoned `sample` window can leave behind.
struct SharedDriver<A: AsyncAdapter + Send + 'static> {
    rpc: AsyncClient<A, FprofTokioClientError>,
    /// The runtime handle captured at client construction, next to the
    /// `AsyncClient::spawn` that requires the same runtime context.
    /// Stop-owner tasks spawn here regardless of which thread drops the
    /// `sample` future, so a drop on a plain OS thread still cleans up.
    runtime: tokio::runtime::Handle,
    /// JoinHandles of stop-owner tasks (the exclusive `trace_stop` of an
    /// acknowledged window, whether claimed by the sample's stop leg or
    /// handed over by a dropped future). Finished handles are reaped on
    /// every new registration so repeated cancellations do not
    /// accumulate them; [`close`] awaits whatever remains before
    /// shutting the driver down so an attempt never races a shutdown.
    stop_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl<A: AsyncAdapter + Send + 'static> SharedDriver<A> {
    /// Run one RPC with an explicit per-call timeout.
    ///
    /// The timeout bounds the local reply wait after the driver admits
    /// the request; it says nothing about whether the peer-side fprof
    /// stopped acting on the request.
    async fn run_rpc(
        &self,
        envelope: RpcEnvelope,
        timeout: Duration,
    ) -> Result<Term, FprofTokioClientError> {
        self.rpc.run_rpc_with_timeout(envelope, timeout).await
    }

    /// Spawn the exclusive `trace_stop` attempt for an acknowledged
    /// sample window.
    ///
    /// The request is issued on the captured runtime, bounded at the
    /// `timeout` the window captured from the client. The task handle is
    /// tracked (finished handles reaped) so `close` awaits it; the reply
    /// reaches the awaiting sample, if any, through `result_tx` whose
    /// receiver is dropped without consequence when the sample future is
    /// gone.
    fn spawn_stop_attempt(
        self: &Arc<Self>,
        timeout: Duration,
        result_tx: oneshot::Sender<Result<Term, FprofTokioClientError>>,
    ) {
        let driver = Arc::clone(self);
        let task = self.runtime.spawn(async move {
            let result = driver.run_rpc(encode_trace_stop_call(), timeout).await;
            let _ = result_tx.send(result);
        });
        self.track_stop(task);
    }

    /// Record a stop-owner task so [`close`] can await it, reaping
    /// already-finished handles so repeated cancellations do not
    /// accumulate them until shutdown.
    fn track_stop(&self, handle: tokio::task::JoinHandle<()>) {
        let mut tasks = self.stop_tasks.lock().unwrap_or_else(|p| p.into_inner());
        tasks.retain(|handle| !handle.is_finished());
        tasks.push(handle);
    }

    /// Await every remaining stop-owner task and clear the tracker.
    ///
    /// Called from `close` before the driver shuts down; each attempt
    /// bounds itself at the configured timeout, so awaiting cannot hang.
    async fn await_stops(&self) {
        let handles = {
            let mut tasks = self.stop_tasks.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut *tasks)
        };
        for handle in handles {
            let _ = handle.await;
        }
    }
}

/// Exclusive stop custody for an acknowledged `fprof` sample window.
///
/// Exactly one `trace_stop` is issued per window. While armed, dropping
/// the owner (the caller dropped the `sample` future) hands the stop to
/// a runtime-owned task spawned on the client's captured runtime handle,
/// so the cleanup survives a drop on any thread, including a plain OS
/// thread outside tokio. The sample's own stop leg claims custody with
/// [`into_stop_attempt`](SampleStopOwner::into_stop_attempt), which
/// consumes the owner and spawns the same single task; a drop during or
/// after that leg can therefore never re-issue the stop.
struct SampleStopOwner<A: AsyncAdapter + Send + 'static> {
    driver: Arc<SharedDriver<A>>,
    /// The per-call timeout captured by value from the client when the
    /// owner was created; it bounds the stop attempt whatever happens to
    /// later `set_rpc_timeout` calls.
    timeout: Duration,
    armed: bool,
}

impl<A: AsyncAdapter + Send + 'static> SampleStopOwner<A> {
    /// Claim custody for the sample's own stop leg: consumes the owner
    /// and spawns the single stop attempt, returning the receiver for
    /// the attempt's reply. Called synchronously (no await between the
    /// claim and the spawn), so no drop can fall between handing over
    /// and issuing the request.
    fn into_stop_attempt(mut self) -> oneshot::Receiver<Result<Term, FprofTokioClientError>> {
        self.armed = false;
        let (result_tx, result_rx) = oneshot::channel();
        self.driver.spawn_stop_attempt(self.timeout, result_tx);
        result_rx
    }
}

impl<A: AsyncAdapter + Send + 'static> Drop for SampleStopOwner<A> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // The window is abandoned before the stop leg claimed custody:
        // hand the stop to a runtime-owned task. The reply receiver is
        // dropped; nobody is waiting for it.
        let (result_tx, _result_rx) = oneshot::channel();
        self.driver.spawn_stop_attempt(self.timeout, result_tx);
    }
}

impl FprofTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for function-call profiling.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_dist::tokio::connect`], then probes the peer for its
    /// `user` group-leader pid and installs it as the default group
    /// leader for subsequent RPCs. fprof's `profile/0,1` writes progress
    /// output to the calling process's `group_leader()`; the synthesised
    /// caller pid the RPC state machine uses by default has no real
    /// process behind it, so that output would block forever waiting for
    /// an `io_reply`. Routing the group leader to the peer-side `user`
    /// server gives fprof a responsive io target, matching what
    /// `erpc:call` gets for free.
    ///
    /// The group-leader probe runs directly against the raw adapter
    /// before the driver task is spawned, so it is bounded by the
    /// 30s fprof budget rather than the per-call deadline installed
    /// after spawn. A peer that never answers `whereis(user)` fails
    /// `connect` with [`FprofTokioClientError::RpcTimeout`] instead of
    /// hanging.
    ///
    /// If `whereis(user)` returns the atom `undefined` (an embedded BEAM
    /// without the standard io stack) the default is left unset and the
    /// behaviour above applies; provide a real io server in that
    /// environment.
    ///
    /// A local identity with a zero creation is rejected with
    /// [`FprofTokioClientError::ZeroCreation`] before any network I/O.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, FprofTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(FprofTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(FprofTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let mut rpc = Rpc::new(lc, false);
        // Bootstrap: run one synchronous whereis(user) RPC against the raw
        // adapter before handing it to AsyncClient. This must happen before
        // the driver task owns the adapter.
        //
        // The bootstrap is bounded by fprof's 30s budget. The driver task --
        // and with it the per-call timeout installed by `set_rpc_timeout`
        // below -- does not exist yet, so the bound has to live here; without
        // it a slow or overloaded peer that never answers `whereis(user)`
        // would hang `connect` forever. The blocking sibling sets its
        // round-trip deadline before the bootstrap for the same reason
        // (`erly-fprof-blocking::FprofClient::connect`).
        let mut conn = conn;
        bootstrap_gleader_on_rpc(&mut conn, &mut rpc, FPROF_RPC_TIMEOUT).await?;
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self {
            driver: Arc::new(SharedDriver {
                rpc: inner,
                // `AsyncClient::spawn` above already required a runtime
                // context, so the capture cannot fail here.
                runtime: tokio::runtime::Handle::current(),
                stop_tasks: Mutex::new(Vec::new()),
            }),
            peer_info,
            rpc_timeout: FPROF_RPC_TIMEOUT,
        })
    }
}

impl<A: AsyncAdapter + Send + 'static> FprofTokioClient<A> {
    /// Build a `FprofTokioClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`FprofTokioClient::connect`] when the caller
    /// already holds an authenticated `(adapter, rpc, peer_info)`
    /// triple: chain several client constructors on a single
    /// connection without re-running EPMD lookup + dist handshake.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    ///
    /// The group-leader bootstrap performed by [`FprofTokioClient::connect`]
    /// is intentionally skipped: callers chaining multiple BIF-family
    /// clients on a single adapter handle bootstrap once at connect time,
    /// and tests supply a pre-configured [`Rpc`].
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        let inner = AsyncClient::spawn(adapter, rpc);
        Self {
            driver: Arc::new(SharedDriver {
                rpc: inner,
                // `AsyncClient::spawn` above already required a runtime
                // context, so the capture cannot fail here.
                runtime: tokio::runtime::Handle::current(),
                stop_tasks: Mutex::new(Vec::new()),
            }),
            peer_info,
            rpc_timeout: FPROF_RPC_TIMEOUT,
        }
    }

    /// The per-call RPC timeout.
    /// Defaults to [`FPROF_RPC_TIMEOUT`] (30s).
    pub fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }

    /// Set the per-call RPC timeout: a reply-wait budget applied after
    /// driver admission. The full `Duration` is preserved losslessly
    /// and also governs the exclusive `trace_stop` attempt behind a
    /// `sample` window, whose acknowledged cleanup makes one best-effort
    /// stop attempt on the captured runtime (a window already in flight
    /// keeps the value it captured when the owner was created).
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.rpc_timeout = timeout;
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Any in-flight cancellation-time `trace_stop` attempt (spawned when
    /// a `sample` future was dropped mid-window) is awaited first, so an
    /// attempt never races the driver shutdown. Returns [`ShutdownResult`]
    /// so callers can observe whether the driver task exited cleanly
    /// (`clean: true`) or panicked (`clean: false`). Callers who do not
    /// care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.driver.await_stops().await;
        // Every clone of the shared driver is owned by a tracked stop task,
        // all awaited above, so the handle is unique here.
        let shared = Arc::into_inner(self.driver)
            .expect("cancellation-time stop task still holds the driver");
        shared.rpc.shutdown().await
    }

    /// Run one RPC with the configured per-call timeout (a reply-wait
    /// budget after driver admission).
    async fn run_rpc(&self, envelope: RpcEnvelope) -> Result<Term, FprofTokioClientError> {
        self.driver.run_rpc(envelope, self.rpc_timeout).await
    }

    /// Round-trip a zero-side-effect RPC (`erlang:node/0`) to verify the
    /// peer is reachable and the dist control plane is alive.
    ///
    /// Useful as a no-op liveness check before starting fprof, or to
    /// confirm a connection is still up between profiling passes.
    ///
    /// Returns the peer's `node()` atom on success.
    pub async fn probe(&self) -> Result<Atom, FprofTokioClientError> {
        let env = RpcEnvelope {
            module: Atom::known("erlang"),
            function: Atom::known("node"),
            args: Term::Nil,
            label: "erlang:node/0",
        };
        let mut reply = self.run_rpc(env).await?;
        if let Some(reason) = take_badrpc_reason(&mut reply) {
            return Err(FprofTokioClientError::BadRpc {
                call: "erlang:node/0",
                reason: Box::new(reason),
            });
        }
        match &reply {
            Term::Atom(a) => Ok(a.clone()),
            _ => Err(FprofTokioClientError::UnexpectedReply {
                call: "erlang:node/0",
                term: Box::new(reply),
            }),
        }
    }

    // -------------------------------------------------------------------------
    // Server lifecycle
    // -------------------------------------------------------------------------

    /// Start the fprof server via `fprof:start()`.
    ///
    /// Returns [`FprofStartOutcome::Started`] with the new server pid on
    /// a fresh start, or [`FprofStartOutcome::AlreadyStarted`] with the
    /// existing pid when a server is already running. Both indicate the
    /// server is available; the already-started arm is not an error.
    ///
    /// `trace_start` and `profile*` auto-start the server, so this call
    /// is optional; it mirrors `erly-eprof-tokio`'s `eprof:start/0`
    /// wrapper and doubles as a liveness check returning the server pid.
    ///
    /// Reference: `fprof.erl` `start/0` (lines 1457-1484).
    pub async fn start(&self) -> Result<FprofStartOutcome, FprofTokioClientError> {
        let reply = self.run_rpc(encode_start_call()).await?;
        decode_start_reply(reply)
    }

    /// Stop the fprof server via `fprof:stop()`.
    ///
    /// Shuts the fprof server down and discards its raw profile data
    /// (distinct from [`trace_stop`], which stops tracing but leaves the
    /// server running). `fprof:stop/0` is `stop(normal)` and returns the
    /// atom `ok` unconditionally, even when no server is running.
    ///
    /// Reference: `fprof.erl` `stop/0` (lines 1488-1491).
    ///
    /// [`trace_stop`]: FprofTokioClient::trace_stop
    pub async fn stop(&self) -> Result<(), FprofTokioClientError> {
        let reply = self.run_rpc(encode_stop_call()).await?;
        expect_ok(reply, "fprof:stop/0")
    }

    // -------------------------------------------------------------------------
    // Fine-grained controls
    // -------------------------------------------------------------------------

    /// Start tracing to a named file via
    /// `fprof:trace([start, {file, Filename}, {procs, PidSpec}])`.
    ///
    /// The trace data is written to `filename` on the remote node's
    /// filesystem. `procs` controls which processes are traced:
    ///
    /// - `FprofProcs::All`: all processes on the remote node.
    /// - `FprofProcs::Existing`: processes alive at trace start only.
    /// - `FprofProcs::New`: only processes spawned after trace starts.
    /// - `FprofProcs::Listed(pids)`: a specific set of remote pids.
    /// - `FprofProcs::CallerSpawned`: fprof's default: the remote RPC
    ///   worker process and its spawned descendants.
    ///
    /// `filename` must not be empty.
    ///
    /// When `cpu_time` is `true` the trace timestamps are taken in CPU
    /// time (`{cpu_time, true}`) rather than the default wallclock time.
    /// CPU-time measurements are only reliable when the remote node runs
    /// a single scheduler bound to one CPU (`erl +S 1 +sbt db`); on a
    /// usual multi-scheduler node pass `false` for the wallclock default.
    pub async fn trace_start(
        &self,
        filename: &str,
        procs: &FprofProcs,
        cpu_time: bool,
    ) -> Result<(), FprofTokioClientError> {
        if filename.is_empty() {
            return Err(FprofTokioClientError::InvalidFilename(
                "trace filename must not be empty",
            ));
        }
        let reply = self
            .run_rpc(encode_trace_start_call(filename, procs, cpu_time))
            .await?;
        expect_ok(reply, "fprof:trace/1 start")
    }

    /// Stop tracing via `fprof:trace(stop)`.
    pub async fn trace_stop(&self) -> Result<(), FprofTokioClientError> {
        let reply = self.run_rpc(encode_trace_stop_call()).await?;
        expect_ok(reply, "fprof:trace/1 stop")
    }

    /// Profile the default trace file via `fprof:profile()`.
    ///
    /// Reads `fprof.trace` on the remote node's filesystem.
    pub async fn profile(&self) -> Result<(), FprofTokioClientError> {
        let reply = self.run_rpc(encode_profile0_call()).await?;
        expect_ok(reply, "fprof:profile/0")
    }

    /// Profile a named trace file via `fprof:profile([{file, Filename}])`.
    ///
    /// `filename` must not be empty.
    pub async fn profile_file(&self, filename: &str) -> Result<(), FprofTokioClientError> {
        if filename.is_empty() {
            return Err(FprofTokioClientError::InvalidFilename(
                "trace filename must not be empty",
            ));
        }
        let reply = self.run_rpc(encode_profile1_call(filename)).await?;
        expect_ok(reply, "fprof:profile/1")
    }

    // -------------------------------------------------------------------------
    // Sample sugar
    // -------------------------------------------------------------------------

    /// Run a controlled trace window and profile the result.
    ///
    /// Steps:
    /// 1. `fprof:trace([start, {file, filename}, {procs, procs}])`: start tracing.
    /// 2. `timer:sleep(duration_ms)`: let the remote accumulate trace.
    /// 3. `fprof:trace(stop)`: stop tracing.
    /// 4. `fprof:profile([{file, filename}])`: load trace into fprof.
    ///
    /// The trace file is written to `filename` on the **remote node's
    /// filesystem**. Retrieval is the operator's concern.
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected client-side.
    /// `filename` must not be empty.
    ///
    /// **Error handling.** Failures in step 1 (`trace_start`) split by kind:
    ///
    /// - A *transport* error (`NodeDown`, `RpcTimeout`, `Adapter`,
    ///   `DriverGone`) or a *reply-shape* error leaves the acquisition
    ///   **unresolved**: the start request may or may not have reached the
    ///   peer and taken effect, and `sample` cannot know which. It
    ///   therefore sends no follow-up stop and propagates the original
    ///   error. There
    ///   is deliberately no fallback `fprof:trace(stop)` here: fprof has
    ///   one node-wide tracer, and `fprof:trace(stop)` switches the
    ///   running trace off unconditionally (`fprof.erl`
    ///   `handle_req(#trace_stop{})`): on an unconfirmed start that
    ///   running trace is at least as likely to be another caller's as
    ///   ours, so the cleanup could tear down a foreign session. A caller
    ///   that cannot tolerate the ambiguity resolves it out of band (for
    ///   example via [`trace_stop`] after confirming on the peer that the
    ///   running trace is its own).
    /// - A typed `{error, _}` refusal (`OperationFailed`, typically
    ///   `{error, already_tracing}`) is a definite no-start: the
    ///   running trace is another caller's, so no cleanup is attempted and
    ///   the error propagates immediately.
    ///
    /// After a successful `trace_start` there is exactly one more
    /// `trace_stop`. It has a single exclusive owner: the stop leg
    /// claims the stop and issues it through a runtime-owned task, so the
    /// request is in flight even if the future is dropped while the
    /// reply is awaited, and no drop can re-issue it (a duplicate stop
    /// would tear down a trace another caller started afterwards). A
    /// sleep failure (transport, `{badrpc, _}`, or a reply that is not
    /// OTP's `ok` acknowledgement) is returned with the stop attempt's
    /// outcome ignored. A failed stop surfaces directly: it is itself a
    /// leg, not a cleanup. The profile step runs only after the stop
    /// acknowledgement decodes, so a profile error follows a completed
    /// stop; no further stop attempt is made at that point.
    ///
    /// # Cancel safety
    ///
    /// Not cancellation-safe as a whole. Dropping the future before the
    /// start request is acknowledged issues no fallback
    /// `fprof:trace(stop)`: the start may already have reached the
    /// driver or the peer, and the acquisition stays unresolved rather
    /// than blindly stopping a node-wide tracer that could belong to
    /// another caller. Each *acknowledged* sample gets exactly one
    /// best-effort `fprof:trace(stop)` attempt: dropped before the stop
    /// leg, the window's owner spawns the runtime-owned cleanup task
    /// (on the runtime captured at construction, bounded at the
    /// configured per-call timeout, from any thread including a plain
    /// OS thread); dropped during or after the stop leg, the
    /// already-started attempt finishes and no duplicate stop is sent.
    /// Finished stop tasks are reaped as new ones register, and
    /// [`close`](FprofTokioClient::close) awaits any still-running stop
    /// task before shutting the driver down. The measurement result
    /// itself is still lost with the dropped future.
    ///
    /// [`trace_stop`]: FprofTokioClient::trace_stop
    /// [`stop`]: FprofTokioClient::stop
    // erly-no-badrpc-check: multi-leg lifecycle, not a single reply decoder.
    // Each RPC leg checks badrpc -- start/stop/profile via expect_ok, the sleep
    // leg via is_badrpc inside the Ok(sleep_reply) arm before any term-match.
    // The gate's first `match` is on Result<Term, _> (sleep_result), not Term.
    pub async fn sample(
        &self,
        filename: &str,
        procs: &FprofProcs,
        duration: Duration,
    ) -> Result<(), FprofTokioClientError> {
        if duration.is_zero() {
            return Err(FprofTokioClientError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }
        if filename.is_empty() {
            return Err(FprofTokioClientError::InvalidFilename(
                "trace filename must not be empty",
            ));
        }

        // Step 1: trace start. See the doc above for the cleanup rationale.
        // `sample` always traces in wallclock time (cpu_time = false); the
        // fine-grained `trace_start(_, _, true)` path is for CPU-time runs.
        let start_reply = match self
            .run_rpc(encode_trace_start_call(filename, procs, false))
            .await
        {
            Ok(reply) => reply,
            // Transport error: acquisition unresolved; no blind stop.
            Err(e) => return Err(e),
        };
        match expect_ok(start_reply, "fprof:trace/1 start") {
            Ok(()) => {}
            // A typed `{error, Reason}` refusal is a definite no-start: the
            // running trace (if any) is another caller's, and a stop here
            // would tear it down. Leave the server untouched.
            Err(e @ FprofTokioClientError::OperationFailed { .. }) => return Err(e),
            // Reply shape unknown: acquisition unresolved; no blind stop.
            Err(e) => return Err(e),
        }

        // The start is acknowledged: the window now holds its exclusive
        // stop owner, capturing the configured timeout by value. A drop
        // before the stop leg claims custody hands the stop to a
        // runtime-owned task; the claim itself consumes the owner, so
        // the stop is issued exactly once.
        let stop_owner = SampleStopOwner {
            driver: Arc::clone(&self.driver),
            timeout: self.rpc_timeout,
            armed: true,
        };

        // Step 2: remote sleep for the measurement window. The sleep leg
        // needs a deadline that covers the window itself; pass it per-call.
        let duration_ms = duration_to_ms(duration);
        let sleep_result = self
            .driver
            .rpc
            .run_rpc_with_timeout(
                encode_sleep_call(duration_ms),
                sample_sleep_timeout(duration),
            )
            .await;

        // Step 3: stop. Claiming custody consumes the owner and spawns
        // the single stop attempt on the captured runtime; awaiting its
        // reply here means the request stays in flight even if the
        // caller drops the future, and no drop can re-issue the stop.
        let reply_rx = stop_owner.into_stop_attempt();
        let stop_result = reply_rx.await.unwrap_or_else(|_| {
            // The stop task's sender dropped without delivering: the
            // captured runtime shut down while the reply was awaited.
            // The same bucket run_rpc uses when the driver task is gone.
            Err(FprofTokioClientError::DriverGone {
                call: "fprof:trace/1 stop",
            })
        });

        let mut sleep_reply = match sleep_result {
            Err(e) => {
                let _ = stop_result;
                return Err(e);
            }
            Ok(reply) => reply,
        };
        // A successful round-trip can still carry a `{badrpc, Reason}`
        // envelope: rpc:call/4 wraps a remote crash (node going down
        // mid-window, system_limit) this way. Without this check an
        // `Ok({badrpc, _})` sleep failure would be treated as a valid
        // measurement window. stop has already been attempted above and
        // its outcome is not observed here; surface the badrpc rather
        // than proceeding.
        if let Some(reason) = take_badrpc_reason(&mut sleep_reply) {
            let _ = stop_result;
            return Err(FprofTokioClientError::BadRpc {
                call: "timer:sleep/1",
                reason: Box::new(reason),
            });
        }
        // OTP `timer:sleep/1` returns the atom `ok` when the window
        // elapses (`timer.erl` `sleep/1`); any other delivered reply is
        // not a window acknowledgement.
        if !matches!(&sleep_reply, Term::Atom(a) if a.as_str() == "ok") {
            let _ = stop_result;
            return Err(FprofTokioClientError::UnexpectedReply {
                call: "timer:sleep/1",
                term: Box::new(sleep_reply),
            });
        }
        match stop_result {
            Err(e) => return Err(e),
            Ok(stop_reply) => expect_ok(stop_reply, "fprof:trace/1 stop")?,
        }

        // Step 4: profile the trace file.
        let profile_reply = self.run_rpc(encode_profile1_call(filename)).await?;
        expect_ok(profile_reply, "fprof:profile/1")
    }
}

// ---------------------------------------------------------------------------
// Connect-time gleader bootstrap (async)
// ---------------------------------------------------------------------------

/// Retire the bootstrap's pending correlation when its drive is
/// abandoned on the borrowed `Rpc`.
///
/// The borrowed `Rpc` outlives the bootstrap and owns no poller that
/// could retire the entry later, so every drop path (the outer bound
/// elapsing, a caller cancelling the future, an error return) must cancel
/// the pending id before the borrowed router is handed back. Cancel
/// removes the pending entry and its alias index, so a late reply finds
/// nothing to match and is dropped instead of lingering in the caller's
/// correlation state; paths that already drained the entry (a processed
/// `Closed` event, `Status::Unknown`) cancel harmlessly. The successful
/// path disarms the guard because the reply consumed the entry.
struct BootstrapCancel<'a> {
    rpc: &'a mut Rpc,
    pending_id: PendingId,
    retired: bool,
}

impl Drop for BootstrapCancel<'_> {
    fn drop(&mut self) {
        if !self.retired {
            self.rpc.cancel(self.pending_id);
        }
    }
}

/// Run `erlang:whereis(user)` synchronously against a raw async adapter
/// before handing it to `AsyncClient`, then install the returned pid as
/// the `Rpc`'s default group leader.
///
/// Called once during `FprofTokioClient::connect`. The adapter is consumed
/// by `AsyncClient::spawn` after this returns; no concurrent access.
///
/// Mirroring `erly-fprof-blocking::bootstrap_default_gleader` but driving
/// the adapter asynchronously via its `send` + `poll` methods rather than
/// through `BlockingClient`.
///
/// Bounded by `timeout` across the whole operation: the bound covers the
/// initial adapter submission and the reply drive together, so a peer (or
/// adapter) that stalls the send cannot outwait the bootstrap any more
/// than one that never replies. The `AsyncClient` driver task (which owns
/// the per-call deadline) does not exist yet, so the bound is applied
/// here. On elapse a [`FprofTokioClientError::RpcTimeout`] is returned.
/// Dropping the inner future on error is safe: it owns
/// `adapter`/`rpc` locally via `&mut` borrows, so cancellation
/// leaves no half-built client state.
///
/// The pending call is retired by a local RAII guard on the borrowed
/// `Rpc`, so every abandonment path (the outer bound elapsing, a caller
/// cancelling `connect`, an error return) retires the correlation before
/// the borrowed router is handed back: the bootstrap owns no poller that
/// could retire the entry later, and a late reply must find nothing to
/// match. Paths that already drained the entry (a processed `Closed`
/// event, `Status::Unknown`) cancel harmlessly; the successful path
/// disarms the guard because the reply consumed the entry.
///
/// If `whereis(user)` returns the atom `undefined` (for example an embedded
/// BEAM without the standard IO stack), the default gleader remains unset and
/// the legacy `self_pid` behavior applies. In that environment the documented
/// fprof IO hang remains unavoidable without a real local IO server.
#[doc(hidden)]
pub async fn bootstrap_gleader_on_rpc<A: AsyncAdapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    timeout: Duration,
) -> Result<(), FprofTokioClientError> {
    const WHEREIS_LABEL: &str = "erlang:whereis(user) (gleader bootstrap)";

    let user_atom = Atom::from_utf8(b"user").expect("statically-known atom");
    let erlang_atom = Atom::from_utf8(b"erlang").expect("statically-known atom");
    let whereis_atom = Atom::from_utf8(b"whereis").expect("statically-known atom");
    let args = Term::List {
        elements: vec![Term::Atom(user_atom)],
        tail: Box::new(Term::Nil),
    };

    let reply = {
        let (pending_id, msg) = rpc.call(erlang_atom, whereis_atom, args);
        let mut cancel = BootstrapCancel {
            rpc,
            pending_id,
            retired: false,
        };
        let reply = match tokio::time::timeout(timeout, async {
            adapter
                .send(msg)
                .await
                .map_err(|e| FprofTokioClientError::Adapter(Box::new(e)))?;
            drive_one_rpc(adapter, cancel.rpc, pending_id, WHEREIS_LABEL).await
        })
        .await
        {
            Ok(Ok(reply)) => {
                cancel.retired = true;
                Ok(reply)
            }
            Ok(Err(e)) => Err(e),
            Err(_elapsed) => Err(FprofTokioClientError::RpcTimeout {
                call: WHEREIS_LABEL,
            }),
        };
        // Dropping the guard here retires the pending entry on every
        // abandonment path before the borrowed router is handed back.
        reply
    };
    let mut reply = reply?;

    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(FprofTokioClientError::BadRpc {
            call: WHEREIS_LABEL,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Pid(p) => rpc.set_default_gleader(Some(p.clone())),
        Term::Atom(a) if a.as_str() == "undefined" => {}
        _ => {
            return Err(FprofTokioClientError::UnexpectedReply {
                call: WHEREIS_LABEL,
                term: Box::new(reply),
            });
        }
    }
    Ok(())
}

/// Drive a single in-flight RPC to completion by polling the adapter
/// until the pending id resolves.
///
/// Used only by `bootstrap_gleader_on_rpc` which runs before the
/// `AsyncClient` driver task is spawned -- so there is no concurrent
/// access to the adapter or the `Rpc` state machine.
async fn drive_one_rpc<A: AsyncAdapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
) -> Result<Term, FprofTokioClientError> {
    loop {
        let events = adapter
            .poll()
            .await
            .map_err(|e| FprofTokioClientError::Adapter(Box::new(e)))?;
        for event in events {
            // `on_event` takes the event by value so a reply term moves into
            // the pending entry; read the close reason off the borrow first.
            // `NodeDownReason` carries at most an `Arc`, so the clone is a
            // refcount bump. The event still goes through `on_event` before
            // we bail, so the state machine drains its pending entries.
            let closed = match &event {
                DistEvent::Closed { reason } => Some(ClosedReason::from(reason.clone())),
                _ => None,
            };
            rpc.on_event(event);
            if let Some(reason) = closed {
                // Reply-wins (matching the shared driver): a reply that
                // arrived before the close in this batch is retained by
                // `Rpc::on_disconnect`; honor it instead of reporting the
                // disconnect.
                if let Status::Ready(term) = rpc.poll(pending_id) {
                    return Ok(term);
                }
                return Err(FprofTokioClientError::NodeDown {
                    call: label,
                    reason,
                });
            }
        }
        match rpc.poll(pending_id) {
            Status::Ready(term) => return Ok(term),
            Status::Unknown => {
                return Err(FprofTokioClientError::NodeDown {
                    call: label,
                    reason: ClosedReason::ConnectionClosed,
                });
            }
            Status::Pending => {
                // The adapter handed us ready events that did not resolve
                // the correlation. Yield to the runtime before the next
                // poll: an adapter continuously returning ready events
                // must not monopolize the task and starve Tokio's timer
                // driver past the bootstrap bound.
                tokio::task::yield_now().await;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reply decoding helpers
// ---------------------------------------------------------------------------

/// Expect an `ok` atom reply from a BIF call.
///
/// fprof's `trace/1` and `profile/0,1` are specified as
/// `ok | {error, Reason} | {'EXIT', Pid, Reason}` (`fprof.erl`).
///
/// `{badrpc, Reason}` is surfaced as `BadRpc`. The `{'EXIT', _, Reason}`
/// leg is surfaced as `ServerDown` -- it is a PLAIN return value from
/// `fprof:just_call/2`, not an Erlang exception, so `rpc:call/4` does
/// NOT wrap it in `{badrpc, _}`. Slot 1 of the EXIT tuple is either a
/// concrete pid (server died mid-call, `fprof.erl` lines 1572-1574) or
/// the atom literal `fprof_server` (server never registered, lines
/// 1547-1548 use the `?FPROF_SERVER` macro which expands to that atom);
/// both arms surface as `ServerDown` with the identity captured in
/// [`FprofServerIdentity`]. The `{error, Reason}` leg is surfaced as
/// `OperationFailed`. Any other shape is `UnexpectedReply`.
fn expect_ok(mut reply: Term, call: &'static str) -> Result<(), FprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(FprofTokioClientError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        Term::Tuple(elements) => match elements.as_slice() {
            [Term::Atom(tag), reason] if tag.as_str() == "error" => {
                Err(FprofTokioClientError::OperationFailed {
                    call,
                    reason: Box::new(reason.clone()),
                })
            }
            [Term::Atom(tag), Term::Pid(pid), reason] if tag.as_str() == "EXIT" => {
                Err(FprofTokioClientError::ServerDown {
                    server: FprofServerIdentity::pid(pid.clone()),
                    reason: Box::new(reason.clone()),
                })
            }
            // OTP's only atom-marked EXIT shape is `{'EXIT', fprof_server,
            // noproc}` (the not-started short-circuit in
            // `fprof.erl::just_call/1`); a server exit mid-call carries the
            // real pid instead. Any other reason paired with the atom
            // marker is not a shape OTP produces and stays UnexpectedReply.
            [
                Term::Atom(tag),
                Term::Atom(server_atom),
                Term::Atom(reason_atom),
            ] if tag.as_str() == "EXIT"
                && server_atom.as_str() == "fprof_server"
                && reason_atom.as_str() == "noproc" =>
            {
                Err(FprofTokioClientError::ServerDown {
                    server: FprofServerIdentity::NotRegistered,
                    reason: Box::new(Term::Atom(reason_atom.clone())),
                })
            }
            _ => Err(FprofTokioClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            }),
        },
        _ => Err(FprofTokioClientError::UnexpectedReply {
            call,
            term: Box::new(reply),
        }),
    }
}

/// Decode a `fprof:start/0` reply into a [`FprofStartOutcome`].
///
/// `fprof:start/0` (`fprof.erl` lines 1457-1484) returns `{ok, Pid}` on
/// a fresh start or `{error, {already_started, Pid}}` when a server is
/// already registered. `{badrpc, Reason}` is surfaced as `BadRpc` before
/// any shape match so a remote crash is not conflated with a lifecycle
/// reply. Any other shape is `UnexpectedReply`. Mirrors the blocking
/// sibling's `decode_start_reply`.
fn decode_start_reply(mut reply: Term) -> Result<FprofStartOutcome, FprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(FprofTokioClientError::BadRpc {
            call: "fprof:start/0",
            reason: Box::new(reason),
        });
    }
    if let Term::Tuple(fields) = &reply
        && fields.len() == 2
    {
        match &fields[0] {
            // {ok, Pid}
            Term::Atom(tag) if tag.as_str() == "ok" => {
                if let Term::Pid(pid) = &fields[1] {
                    return Ok(FprofStartOutcome::Started(Box::new(pid.clone())));
                }
            }
            // {error, {already_started, Pid}}
            Term::Atom(tag) if tag.as_str() == "error" => {
                if let Term::Tuple(inner) = &fields[1]
                    && inner.len() == 2
                    && matches!(&inner[0], Term::Atom(a) if a.as_str() == "already_started")
                    && let Term::Pid(pid) = &inner[1]
                {
                    return Ok(FprofStartOutcome::AlreadyStarted(Box::new(pid.clone())));
                }
            }
            _ => {}
        }
    }
    Err(FprofTokioClientError::UnexpectedReply {
        call: "fprof:start/0",
        term: Box::new(reply),
    })
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use erly_symbols::Atom;

    use super::*;

    /// OTP's only atom-marked EXIT shape is `{'EXIT', fprof_server,
    /// noproc}` (`fprof.erl::just_call/1`, the not-started
    /// short-circuit). The atom marker paired with any other reason is a
    /// shape OTP does not produce, so it stays `UnexpectedReply` rather
    /// than adopting the `NotRegistered` identity.
    #[test]
    fn exit_tuple_with_fprof_server_atom_and_other_reason_surfaces_as_unexpected_reply() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Atom(Atom::known("fprof_server")),
            Term::Atom(Atom::known("killed")),
        ]);
        let err = expect_ok(reply, "fprof:profile/1")
            .expect_err("expected Err from EXIT atom tuple with non-noproc reason");
        assert!(
            matches!(err, FprofTokioClientError::UnexpectedReply { .. }),
            "expected UnexpectedReply for non-noproc reason, got {err:?}"
        );
    }

    /// `{'EXIT', fprof_server, noproc}` -- the shape OTP produces when the
    /// server is not registered -- surfaces as `ServerDown` with the
    /// `NotRegistered` identity.
    #[test]
    fn exit_tuple_with_fprof_server_atom_and_noproc_surfaces_as_not_registered() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Atom(Atom::known("fprof_server")),
            Term::Atom(Atom::known("noproc")),
        ]);
        let err = expect_ok(reply, "fprof:profile/1")
            .expect_err("expected Err from EXIT atom noproc tuple");
        match err {
            FprofTokioClientError::ServerDown { server, .. } => {
                assert!(
                    matches!(server, FprofServerIdentity::NotRegistered),
                    "expected NotRegistered identity, got {server:?}"
                );
            }
            other => panic!("expected ServerDown, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod connect_order_tests {
    use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
    use erly_symbols::NodeName;

    use super::*;

    /// A local identity with creation 0 is rejected with `ZeroCreation`
    /// before any transport setup: no EPMD lookup or handshake runs, so
    /// an unreachable peer cannot preempt the local-identity error.
    #[tokio::test]
    async fn connect_rejects_zero_creation_before_transport_setup() {
        let local = HandshakeIdentity::new(
            NodeName::parse("erly@127.0.0.1").expect("valid node name"),
            0,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        let peer = NodeName::parse("nosuchpeer@127.0.0.1").expect("valid node name");
        let result = FprofTokioClient::connect(
            &local,
            &peer,
            "cookie",
            &crate::deps::erly_erldist_tokio::ConnectOptions::default(),
        )
        .await;
        let Err(err) = result else {
            panic!("expected ZeroCreation before transport setup, got Ok");
        };
        assert!(
            matches!(err, FprofTokioClientError::ZeroCreation(_)),
            "expected ZeroCreation before transport setup, got {err:?}"
        );
    }
}
