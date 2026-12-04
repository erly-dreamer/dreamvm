//! `EprofTokioClient` connection type and async BIF wrappers.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::deps::erly_eprof::{EprofAnalysis, EprofMode, parse};
use crate::deps::erly_erldist::{AsyncAdapter, DistEvent, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, PendingId, Rpc, Status, take_badrpc_reason};
use crate::deps::erly_rpc_tokio::{AsyncClient, ClosedReason, DEFAULT_RPC_TIMEOUT, ShutdownResult};
use crate::eprof::blocking::_internals::{
    duration_to_ms, encode_analyze_call, encode_analyze_procs_call, encode_delete_file_call,
    encode_eprof_start_call, encode_eprof_stop_call, encode_erlang_processes_call, encode_log_call,
    encode_sleep_call, encode_start_profiling_call, encode_start_profiling_pids_call,
    encode_stop_profiling_call, sample_sleep_timeout,
};
use crate::eprof::blocking::{EprofPattern, EprofScope, pattern_prefix_violation};
use crate::file::encode_read_file_call;
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::eprof::tokio::error::EprofTokioClientError;

/// Safe-default per-call timeout for `eprof:stop_profiling/0` and
/// `eprof:analyze/2`.
///
/// `eprof:stop_profiling/0` triggers `eprof`'s `collect_bpd` pass, which
/// calls `erlang:trace_info` per MFA across every module returned by
/// `code:all_loaded()`. `eprof:analyze/2` then walks the same per-MFA
/// table to write the report. Wall time scales with the number of loaded
/// modules on the peer.
///
/// This constant is sized for **small-to-medium nodes** (up to ~hundreds
/// of loaded modules). It is a per-call bound: it covers exactly one
/// `stop_profiling` or `analyze` RPC, not the whole sample lifecycle.
///
/// For **wildcard profiling on nodes with thousands of loaded modules**,
/// use [`EprofTokioClient::stop_profiling_with_timeout`],
/// [`EprofTokioClient::analyze_with_timeout`], or
/// [`EprofTokioClient::analyze_procs_with_timeout`] instead. Those variants
/// accept an explicit `Duration` so the caller can set a deadline that
/// matches the node's module count. Set it generously: these operations
/// are a one-time per-profile bookend; timing out early is worse than
/// waiting slightly longer.
pub const ANALYZE_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Produce a per-instance temp file path for `eprof:log/1` + `file:read_file/1`.
///
/// Mirrors `erly-eprof-blocking::eprof_log_path` but uses a different infix
/// (`_tokio_`) so two concurrent sessions on the same host (one blocking,
/// one tokio) connected to the same peer do not race on the same file. The
/// OS pid and per-client instance suffixes keep concurrent same-peer
/// sessions apart -- within one process and across two processes sharing
/// a host: `eprof:log/1` opens in write mode and truncates, so a shared
/// name would let one session replace another's report between analyze
/// and collection.
fn eprof_log_path(peer_name: &str, instance: u64) -> String {
    format!(
        "/tmp/erly_eprof_tokio_{}_{}_{}.log",
        sanitize_for_path(peer_name),
        std::process::id(),
        instance
    )
}

/// Replace characters that could escape path semantics.
///
/// `/` is the only character that has path meaning; others (`:`, whitespace,
/// control chars) are rare in valid OTP node names but are sanitised for
/// safety. `@` and `.` are filesystem-safe on all target platforms and common
/// in node names; they are left as-is.
fn sanitize_for_path(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '/' | ':' | ' ' | '\t' | '\n' | '\r' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect()
}

/// An async connection to a remote BEAM node for call-time profiling via
/// `eprof:start_profiling/2`, `eprof:stop_profiling/0`, `eprof:analyze/2`,
/// and `eprof:log/1`.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed eprof query surface. Generic over the control-plane adapter so
/// tests can substitute a recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`EprofTokioClient::connect`].
///
/// ## Lifecycle
///
/// The typical profiling session is either the `sample` sugar (start
/// the gen_server, log to file, start_profiling, sleep remotely,
/// stop_profiling, analyze, read_file, stop the gen_server, parse)
/// or the fine-grained sequence: [`start`], [`start_profiling`], do
/// some work on the remote, [`stop_profiling`], [`analyze`], [`stop`].
///
/// eprof is a singleton gen_server: calling `start_profiling` while
/// already profiling returns `{error, already_profiling}` (surfaced
/// as [`EprofTokioClientError::AlreadyProfiling`]). The caller is
/// responsible for ensuring the correct sequence.
///
/// ## Gleader bootstrap
///
/// At connect time, `EprofTokioClient::connect` bootstraps the default
/// group leader via `erlang:whereis(user)`. This is mandatory: eprof's
/// gen_server inherits the rex worker's group leader, which defaults to the
/// synthesised `self_pid`. When `io:format/2` fires inside the gen_server
/// (notably `eprof.erl:791`), it blocks forever waiting for a reply from
/// our dead synthesised pid. Setting the peer-side `user` pid as the
/// default group leader prevents that hang.
///
/// [`start`]: EprofTokioClient::start
/// [`start_profiling`]: EprofTokioClient::start_profiling
/// [`stop_profiling`]: EprofTokioClient::stop_profiling
/// [`analyze`]: EprofTokioClient::analyze
/// [`stop`]: EprofTokioClient::stop
pub struct EprofTokioClient<A: AsyncAdapter + Send + 'static>(
    /// Arc'd driver (fprof's `SharedDriver` pattern) so a dropped sample
    /// window's runtime-owned cleanup task can share it.
    Arc<SampleDriver<A>>,
    PeerInfo,
    /// Per-client report-file identity (see `eprof_log_path`).
    u64,
    /// Per-call RPC timeout, kept on the client (fprof's shape) so a
    /// cleanup owner captures it by value when the window is armed.
    Duration,
);

/// Module-global client sequence backing [`EprofTokioClient`]'s
/// report-file identity.
static NEXT_CLIENT_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Arc'd per-client driver, mirroring fprof's `SharedDriver`: the sample
/// future and a dropped window's runtime-owned cleanup task share one
/// `AsyncClient`, and finished cleanup tasks are reaped as new ones
/// register so repeated cancellations do not accumulate handles.
struct SampleDriver<A: AsyncAdapter + Send + 'static> {
    rpc: AsyncClient<A, EprofTokioClientError>,
    /// Runtime handle captured at construction: the cleanup a dropped
    /// `sample` window still owes the peer spawns here, whatever thread
    /// drops the future.
    runtime: tokio::runtime::Handle,
    /// JoinHandles of cleanup tasks (the still-owed legs of a dropped
    /// window). Finished handles are reaped on every new registration;
    /// [`EprofTokioClient::close`] awaits whatever remains before
    /// shutting the driver down so an attempt never races a shutdown.
    cleanup_tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl<A: AsyncAdapter + Send + 'static> SampleDriver<A> {
    /// Run one RPC with an explicit per-call timeout.
    async fn run_rpc(
        &self,
        envelope: crate::deps::erly_rpc::RpcEnvelope,
        timeout: Duration,
    ) -> Result<Term, EprofTokioClientError> {
        self.rpc.run_rpc_with_timeout(envelope, timeout).await
    }

    /// Record a cleanup task so [`EprofTokioClient::close`] can await it,
    /// reaping already-finished handles so repeated cancellations do not
    /// accumulate them until shutdown.
    fn track_cleanup(&self, handle: tokio::task::JoinHandle<()>) {
        let mut tasks = self
            .cleanup_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tasks.retain(|handle| !handle.is_finished());
        tasks.push(handle);
    }

    /// Await every remaining cleanup task and clear the tracker.
    ///
    /// Called from [`EprofTokioClient::close`] before the driver shuts
    /// down; each task bounds itself at the captured timeouts, so
    /// awaiting cannot hang.
    async fn await_cleanups(&self) {
        let handles = {
            let mut tasks = self
                .cleanup_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *tasks)
        };
        for handle in handles {
            let _ = handle.await;
        }
    }
}

impl EprofTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for call-time profiling.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`] and
    /// bootstraps the default group leader (see struct-level doc).
    ///
    /// A local identity with a zero creation is rejected with
    /// [`EprofTokioClientError::ZeroCreation`] before any network I/O.
    ///
    /// The bootstrap runs before the async driver task is spawned so the
    /// `Rpc` state machine can be configured with the real peer-side `user`
    /// pid before the first profiling RPC is issued.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, EprofTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(EprofTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(EprofTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let mut rpc = Rpc::new(lc, false);
        // Bootstrap the group leader before handing the adapter to AsyncClient.
        // Bounded by DEFAULT_RPC_TIMEOUT (5s); the driver task does not exist
        // yet so the bound must live here.
        let mut conn = conn;
        bootstrap_gleader_on_rpc(&mut conn, &mut rpc, DEFAULT_RPC_TIMEOUT).await?;
        Ok(Self(
            Arc::new(SampleDriver {
                rpc: AsyncClient::spawn(conn, rpc),
                runtime: tokio::runtime::Handle::current(),
                cleanup_tasks: std::sync::Mutex::new(Vec::new()),
            }),
            peer_info,
            NEXT_CLIENT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            DEFAULT_RPC_TIMEOUT,
        ))
    }
}

impl<A: AsyncAdapter + Send + 'static> EprofTokioClient<A> {
    /// Build an `EprofTokioClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`EprofTokioClient::connect`] when the caller
    /// already holds an authenticated `(adapter, rpc, peer_info)`
    /// triple: chain several client constructors on a single
    /// connection without re-running EPMD lookup + dist handshake.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    ///
    /// The gleader bootstrap performed by [`EprofTokioClient::connect`]
    /// is intentionally skipped here: callers chaining multiple
    /// BIF-family clients on a single adapter handle bootstrap once at
    /// connect time; tests supply a pre-configured [`Rpc`] (typically via
    /// `mock_rpc()` from `erly-otp-harness`).
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(
            Arc::new(SampleDriver {
                // `AsyncClient::spawn` here already required a runtime
                // context, so the capture cannot fail.
                rpc: AsyncClient::spawn(adapter, rpc),
                runtime: tokio::runtime::Handle::current(),
                cleanup_tasks: std::sync::Mutex::new(Vec::new()),
            }),
            peer_info,
            NEXT_CLIENT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            DEFAULT_RPC_TIMEOUT,
        )
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`EprofTokioClientError::RpcTimeout`]).
    /// Defaults to 5s.
    ///
    /// Note: `stop_profiling`, `analyze`, and `analyze_procs` always use
    /// [`ANALYZE_RPC_TIMEOUT`] (30s) regardless of this setting. To override
    /// the deadline for those calls, use the `_with_timeout` variants:
    /// [`stop_profiling_with_timeout`], [`analyze_with_timeout`],
    /// [`analyze_procs_with_timeout`].
    ///
    /// [`stop_profiling_with_timeout`]: EprofTokioClient::stop_profiling_with_timeout
    /// [`analyze_with_timeout`]: EprofTokioClient::analyze_with_timeout
    /// [`analyze_procs_with_timeout`]: EprofTokioClient::analyze_procs_with_timeout
    pub fn rpc_timeout(&self) -> Duration {
        self.3
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment. Applies to every subsequent query on this client,
    /// except `stop_profiling`, `analyze`, and `analyze_procs` which always
    /// use [`ANALYZE_RPC_TIMEOUT`]. Use the `_with_timeout` variants to
    /// control those calls individually.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.3 = timeout;
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.1
    }

    /// Run one RPC with the client's configured per-call timeout (a
    /// reply-wait budget after driver admission).
    async fn run_rpc(
        &self,
        envelope: crate::deps::erly_rpc::RpcEnvelope,
    ) -> Result<Term, EprofTokioClientError> {
        self.0.run_rpc(envelope, self.3).await
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the driver
    /// task exited cleanly (`clean: true`) or panicked (`clean: false`).
    /// Callers who do not care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        // A dropped sample window's cleanup task may still hold the driver
        // while it finishes the owed legs; await it so an attempt never
        // races the driver shutdown (fprof's close contract).
        self.0.await_cleanups().await;
        let driver = Arc::into_inner(self.0).expect("a cleanup task still holds the driver");
        driver.rpc.shutdown().await
    }

    /// Per-instance temp file path for `eprof:log/1` and `file:read_file/1`.
    ///
    /// Derived from the sanitised peer node name plus this process's OS
    /// pid and the client's instance sequence, so two `EprofTokioClient`
    /// sessions attached to the same peer -- in one process or in two
    /// processes sharing a host -- write to distinct files. See
    /// module-level `eprof_log_path`.
    fn log_path(&self) -> String {
        eprof_log_path(self.1.name.as_str(), self.2)
    }

    /// Round-trip a zero-side-effect RPC (`erlang:node/0`) to verify the
    /// peer is reachable and the dist control plane is alive.
    ///
    /// Returns the peer's `node()` atom on success.
    pub async fn probe(&self) -> Result<Atom, EprofTokioClientError> {
        use crate::deps::erly_rpc::RpcEnvelope;
        let env = RpcEnvelope {
            module: Atom::from_utf8(b"erlang").expect("statically-known atom"),
            function: Atom::from_utf8(b"node").expect("statically-known atom"),
            args: Term::Nil,
            label: "erlang:node/0",
        };
        let mut reply = self.run_rpc(env).await?;
        if let Some(reason) = take_badrpc_reason(&mut reply) {
            return Err(EprofTokioClientError::BadRpc {
                call: "erlang:node/0",
                reason: Box::new(reason),
            });
        }
        match &reply {
            Term::Atom(a) => Ok(a.clone()),
            _ => Err(EprofTokioClientError::UnexpectedReply {
                call: "erlang:node/0",
                term: Box::new(reply),
            }),
        }
    }

    // -------------------------------------------------------------------------
    // Fine-grained controls
    // -------------------------------------------------------------------------

    /// Start the eprof gen_server via `eprof:start/0`.
    ///
    /// Optional before `start_profiling`: `start_profiling` calls this
    /// implicitly. This call starts the singleton server when it is
    /// absent, so it mutates peer state; use [`probe`] for a liveness
    /// check that starts nothing. Returns `Ok(())` when the server
    /// started or was already running.
    ///
    /// OTP returns `{ok, Pid}` on fresh start or
    /// `{error, {already_started, Pid}}` when already running. Both
    /// indicate the server is available.
    ///
    /// Reference: `eprof.erl` `start/0` (line 93).
    ///
    /// [`probe`]: EprofTokioClient::probe
    pub async fn start(&self) -> Result<(), EprofTokioClientError> {
        let reply = self.run_rpc(encode_eprof_start_call()).await?;
        extract_start_reply(reply).map(|_| ())
    }

    /// Open an additional report output on this client's temp file via
    /// `eprof:log(Path)`.
    ///
    /// Must be called before `analyze`. eprof formats each analysis to
    /// this file *in addition to* the peer's ordinary output device
    /// (`eprof.erl` formats to both while a file handle is installed);
    /// the typed result here comes from reading that file back, not from
    /// diverting peer stdout. The path is derived from the peer node name
    /// plus this client's instance sequence so concurrent sessions on the
    /// same peer write to distinct files.
    ///
    /// node name so sessions on different peers on the same host write to
    /// distinct files.
    ///
    /// Reference: `eprof.erl` `log/1` (line 323).
    pub async fn log(&self) -> Result<(), EprofTokioClientError> {
        let path = self.log_path();
        let reply = self.run_rpc(encode_log_call(&path)).await?;
        extract_log_reply(reply)
    }

    /// Enable call-time tracing via `eprof:start_profiling(Rootset, Pattern)`.
    ///
    /// The scope maps to the rootset:
    /// - `Empty`          -> `eprof:start_profiling([], Pattern)`: no processes.
    /// - `Named(names)`   -> `eprof:start_profiling([name1, ...], Pattern)`.
    /// - `Pids(pids)`     -> `eprof:start_profiling([pid1, ...], Pattern)`.
    /// - `AllProcesses`   -> pre-calls `erlang:processes/0` then
    ///   `eprof:start_profiling(pids, Pattern)`.
    ///
    /// Mirrors OTP's `eprof:start_profiling/3` (eprof.erl:375-377) which calls
    /// `start_internal()` before the gen_server call.  This method does the
    /// same: `eprof:start/0` is called first and `already_started` is treated
    /// as success, so `start_profiling` is self-healing: callers do not need
    /// a separate `start()` call.
    ///
    /// Returns `Ok(())` when profiling started (`profiling` atom).
    /// Returns [`EprofTokioClientError::AlreadyProfiling`] when the gen_server
    /// is already running a profiling session.
    /// Returns [`EprofTokioClientError::SetProcessTraceFailed`] when
    /// `erlang:trace/3` could not be set on a pid in the rootset.
    ///
    /// Reference: `eprof.erl` `start_profiling/3` (line 375).
    pub async fn start_profiling(
        &self,
        scope: &EprofScope,
        pattern: &EprofPattern,
    ) -> Result<(), EprofTokioClientError> {
        // Refuse a pattern OTP would reject inside the eprof server after
        // it changed tracing state; nothing is sent.
        if let Some(reason) = pattern_prefix_violation(pattern) {
            return Err(EprofTokioClientError::InvalidPattern(reason));
        }
        // OTP's start_profiling/3 calls start_internal() first (eprof.erl:375-377).
        let start_reply = self.run_rpc(encode_eprof_start_call()).await?;
        extract_start_reply(start_reply)?;
        self.start_profiling_inner(scope, pattern).await
    }

    /// Issue the `eprof:start_profiling/2` RPC (and the preceding
    /// `erlang:processes/0` for `AllProcesses`). Does not call
    /// `eprof:start/0` first.
    async fn start_profiling_inner(
        &self,
        scope: &EprofScope,
        pattern: &EprofPattern,
    ) -> Result<(), EprofTokioClientError> {
        // The scope is resolved before encoding: `start_profiling/2`
        // takes a concrete rootset list, so `AllProcesses` expands to a
        // pid list via an `erlang:processes/0` round-trip first.
        let env = match scope {
            EprofScope::AllProcesses => {
                let proc_reply = self.run_rpc(encode_erlang_processes_call()).await?;
                let pids = extract_processes_reply(proc_reply)?;
                encode_start_profiling_pids_call(&pids, pattern)
            }
            EprofScope::Pids(pids) => encode_start_profiling_pids_call(pids, pattern),
            EprofScope::Empty => encode_start_profiling_call(&[], pattern),
            EprofScope::Named(names) => encode_start_profiling_call(names, pattern),
        };
        let reply = self.run_rpc(env).await?;
        extract_profiling_reply(reply)
    }

    /// Stop call-time tracing via `eprof:stop_profiling/0`.
    ///
    /// Returns `Ok(())` for both `profiling_stopped` and
    /// `profiling_already_stopped`. Both indicate tracing is no longer
    /// active.
    ///
    /// Reference: `eprof.erl` `stop_profiling/0` (line 379).
    pub async fn stop_profiling(&self) -> Result<(), EprofTokioClientError> {
        // stop_profiling triggers eprof's collect_bpd which queries
        // trace_info for every MFA in every loaded module. Use the longer
        // ANALYZE_RPC_TIMEOUT, not DEFAULT_RPC_TIMEOUT.
        let reply = self
            .0
            .rpc
            .run_rpc_with_timeout(encode_stop_profiling_call(), ANALYZE_RPC_TIMEOUT)
            .await?;
        extract_stop_profiling_reply(reply)
    }

    /// Collect call-time data via `eprof:analyze(total, [])`, read the
    /// resulting file, and parse it into an `EprofAnalysis`.
    ///
    /// Must be called after `stop_profiling` and `log`. The analysis is
    /// written to the per-instance temp file (see `log_path`) by eprof and
    /// retrieved via `file:read_file/1`. Returns `NothingToAnalyze` when
    /// eprof reports no data.
    ///
    /// Cleanup is a best-effort deletion attempt, not a guarantee: once
    /// the analysis RPC succeeds and reports data, a separate
    /// `file:read_file/1` RPC retrieves the report and a `file:delete/1`
    /// RPC is sent right after it (before any read, UTF-8, or parse
    /// error is raised), with the deletion reply ignored. An analysis
    /// RPC error or a `NothingToAnalyze` reply returns before the
    /// read/delete leg, leaving any existing file in place.
    ///
    /// Reference: `eprof.erl` `analyze/2` (line 145).
    pub async fn analyze(&self) -> Result<EprofAnalysis, EprofTokioClientError> {
        self.analyze_inner(EprofMode::Total, ANALYZE_RPC_TIMEOUT)
            .await
    }

    /// Collect per-process call-time data via `eprof:analyze(procs, [])`,
    /// read the resulting file, and parse it into an `EprofAnalysis`.
    ///
    /// Mirrors [`analyze`] but requests procs mode. The returned analysis has
    /// `mode() == EprofMode::Procs` and one `EprofProcess` entry per traced
    /// pid (rather than a single aggregate block from total mode).
    ///
    /// Must be called after `stop_profiling` and `log`. Returns
    /// `NothingToAnalyze` when eprof reports no data. The temp file is
    /// deleted by a best-effort `file:delete/1` RPC sent after the read
    /// attempt (see [`analyze`]).
    ///
    /// [`analyze`]: EprofTokioClient::analyze
    ///
    /// Reference: `eprof.erl` `analyze/2` (line 145).
    pub async fn analyze_procs(&self) -> Result<EprofAnalysis, EprofTokioClientError> {
        self.analyze_inner(EprofMode::Procs, ANALYZE_RPC_TIMEOUT)
            .await
    }

    /// Stop call-time tracing with an explicit per-call timeout.
    ///
    /// Equivalent to [`stop_profiling`] but uses `timeout` instead of
    /// [`ANALYZE_RPC_TIMEOUT`].
    ///
    /// ## When to use this
    ///
    /// `eprof:stop_profiling/0` triggers `eprof`'s `collect_bpd` pass:
    /// for every module returned by `code:all_loaded()` it calls
    /// `erlang:trace_info` per MFA. Wall time scales with the number of
    /// loaded modules. On nodes with thousands of loaded modules and a
    /// wildcard [`EprofPattern::ANY`] pattern, this can easily exceed 30s.
    ///
    /// Set `timeout` generously. This is a one-time per-profile bookend;
    /// over-budget is preferable to under-budget. A rule of thumb:
    /// `Duration::from_secs(60)` for ~1 000 modules, `from_secs(120)` for
    /// ~5 000+ modules.
    ///
    /// [`stop_profiling`]: EprofTokioClient::stop_profiling
    pub async fn stop_profiling_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<(), EprofTokioClientError> {
        let reply = self
            .0
            .rpc
            .run_rpc_with_timeout(encode_stop_profiling_call(), timeout)
            .await?;
        extract_stop_profiling_reply(reply)
    }

    /// Collect call-time data with an explicit timeout for the
    /// `eprof:analyze/2` RPC.
    ///
    /// Equivalent to [`analyze`] but passes `timeout` to the analysis
    /// round-trip instead of [`ANALYZE_RPC_TIMEOUT`]. Only the analysis
    /// command is timed: the follow-up `file:read_file/1` and
    /// `file:delete/1` calls use their own default budgets, and UTF-8
    /// validation plus parsing run locally outside `timeout`.
    ///
    /// ## When to use this
    ///
    /// `eprof:analyze/2` formats the per-MFA `Bpd` table collected by
    /// `stop_profiling` and writes the full report to the log file. The
    /// same module-count scaling as the stop pass applies: on nodes with
    /// thousands of loaded modules the 30s safe-default can be
    /// insufficient.
    ///
    /// Set `timeout` generously for the same reason as
    /// [`stop_profiling_with_timeout`]: over-budget is preferable to
    /// under-budget for a one-time per-profile step.
    ///
    /// [`analyze`]: EprofTokioClient::analyze
    /// [`stop_profiling_with_timeout`]: EprofTokioClient::stop_profiling_with_timeout
    pub async fn analyze_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofTokioClientError> {
        self.analyze_inner(EprofMode::Total, timeout).await
    }

    /// Collect per-process call-time data with an explicit timeout for
    /// the `eprof:analyze/2` RPC.
    ///
    /// Equivalent to [`analyze_procs`] with `timeout` applied to the
    /// analysis round-trip only; the file read/delete legs and local
    /// parsing keep their default budgets (see [`analyze_with_timeout`]).
    ///
    /// ## When to use this
    ///
    /// Same scaling concern as [`analyze_with_timeout`]: `eprof:analyze/2`
    /// in procs mode formats the same per-MFA table and is equally
    /// affected by module count. Set `timeout` generously.
    ///
    /// [`analyze_procs`]: EprofTokioClient::analyze_procs
    /// [`analyze_with_timeout`]: EprofTokioClient::analyze_with_timeout
    pub async fn analyze_procs_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofTokioClientError> {
        self.analyze_inner(EprofMode::Procs, timeout).await
    }

    /// Stop the eprof gen_server via `eprof:stop/0`.
    ///
    /// Returns `Ok(())` when the server acknowledged the stop (`stopped` atom).
    ///
    /// Reference: `eprof.erl` `stop/0` (line 98).
    pub async fn stop(&self) -> Result<(), EprofTokioClientError> {
        let reply = self.run_rpc(encode_eprof_stop_call()).await?;
        extract_stopped_reply(reply)
    }

    // -------------------------------------------------------------------------
    // Sample sugar
    // -------------------------------------------------------------------------

    /// Run a controlled measurement window and return call-time data.
    ///
    /// This is the ergonomic entry point for the common profiling pattern:
    /// 1. `eprof:start/0`                          - ensure gen_server is running.
    /// 2. `eprof:start_profiling(scope, pattern)` - acquire the profile before
    ///    touching the singleton's output.
    /// 3. `eprof:log(log_path())`                 - open the additional report file. - enable call-time tracing.
    /// 4. `timer:sleep(duration_ms)`               - let the remote accumulate data.
    /// 5. `eprof:stop_profiling/0`                 - disable tracing (always).
    /// 6. `eprof:analyze(total, [])`               - write data to the log file.
    /// 7. `file:read_file(path)`                   - retrieve the text.
    /// 8. Parse locally via `erly_trace::eprof::parse`.
    /// 9. `eprof:stop/0`                           - shut down the gen_server.
    ///
    /// `pattern` restricts which MFAs are instrumented (smaller
    /// instrumented set, smaller report). It does not speed up the stop
    /// sweep: `stop_profiling`'s `collect_bpd` pass walks every loaded
    /// module regardless of pattern, so on large nodes prefer
    /// [`stop_profiling_with_timeout`] for the fine-grained control.
    /// [`EprofPattern::ANY`] matches all MFAs (OTP's default) and makes
    /// the report itself cover every instrumented function.
    ///
    /// The sleep step runs `timer:sleep/1` in a remote `rex` worker
    /// process: only that process suspends for `duration` while the rest
    /// of the node keeps running and accumulating call-time data. The
    /// per-call RPC timeout for that leg is `DEFAULT_RPC_TIMEOUT +
    /// duration` so the deadline is not exhausted by the window itself.
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected with
    /// [`EprofTokioClientError::InvalidWindow`] without sending any RPC.
    ///
    /// `stop_profiling` is attempted if `start_profiling` succeeded, and
    /// its receipt gates the analysis: only `profiling_stopped` confirms
    /// this sample's collection, so a report left by another operator
    /// (whose profile ended first) surfaces as an error instead of being
    /// returned as this sample's result. `eprof:stop/0` is attempted after
    /// any post-step-1 failure so the gen_server does not leak, and its
    /// acknowledgement is checked: a failed analysis result outranks the
    /// stop error, while a successful analysis surfaces an unacknowledged
    /// stop. The first failure is returned; cleanup errors are dropped.
    ///
    /// # Cancel safety
    ///
    /// Not cancellation-safe as a whole: dropping the future loses the
    /// measurement result. The *cleanup* is custody-owned: once the
    /// `eprof:start/0` reply is accepted, the window holds a private
    /// cleanup owner, and every owed `eprof:stop_profiling/0` /
    /// `eprof:stop/0` leg is submitted by a task spawned on the runtime
    /// captured at construction (fprof's custody pattern): the sample's
    /// own legs claim custody and await the task's reply, and dropping
    /// the future hands any still-armed leg to the same task path. A peer
    /// that acknowledged this window's profiling is therefore not left
    /// with tracing enabled and a leaked gen_server, whatever point the
    /// future is dropped at. Each leg is issued exactly once: a claim
    /// consumes the obligation before the task spawns, and a drop
    /// re-issues nothing the sample already claimed.
    ///
    /// [`stop_profiling_with_timeout`]: EprofTokioClient::stop_profiling_with_timeout
    pub async fn sample(
        &self,
        scope: &EprofScope,
        pattern: &EprofPattern,
        duration: Duration,
    ) -> Result<EprofAnalysis, EprofTokioClientError> {
        if duration.is_zero() {
            return Err(EprofTokioClientError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }
        // Refuse a pattern OTP would reject inside the eprof server after
        // it changed tracing state; nothing is sent.
        if let Some(reason) = pattern_prefix_violation(pattern) {
            return Err(EprofTokioClientError::InvalidPattern(reason));
        }

        // Step 1: ensure gen_server is running. The disposition decides
        // teardown custody: a server this call created is always this
        // sample's to stop; a pre-existing singleton is only torn down if
        // this sample acquires the profile (step 3 succeeds).
        let start_reply = self.run_rpc(encode_eprof_start_call()).await?;
        let custody = extract_start_reply(start_reply)?;

        // The start reply is accepted: the window now owns its cleanup
        // obligations, recorded on the owner. A created server is this
        // sample's to stop outright; a pre-existing singleton only becomes
        // so once the profile is acquired (step 2 records that). Dropping
        // the window from here on hands any still-owed leg to a
        // runtime-owned task; the stop timeout is captured by value so a
        // later `set_rpc_timeout` cannot change the armed window's bound.
        let mut cleanup = SampleCleanupOwner {
            driver: Arc::clone(&self.0),
            stop_timeout: self.3,
            stop_profiling_owed: false,
            server_stop_owed: custody == StartCustody::Created,
        };

        // Steps 2-8.
        let analysis_result = self
            .sample_after_eprof_start(scope, pattern, duration, &mut cleanup)
            .await;

        // Step 9: stop gen_server -- only when this sample owns the
        // session (the custody rules above are recorded in
        // `cleanup.server_stop_owed`). An `already_profiling` refusal means
        // the running singleton is another session's: `eprof:stop/0` would
        // tear that session down and close its output handle (eprof.erl
        // handle_call `stop` -> `{stop, normal, stopped, S}`, terminate
        // closes `fd`).
        //
        // Process tracing was already stopped in step 5 (`stop_profiling`)
        // and the temp report was already collected/deleted; the terminal
        // stop is submitted by a tracked runtime task (see the owner), so
        // a teardown hiccup after a successful analysis surfaces as an
        // unacknowledged stop: the gen_server may still be running with
        // tracing state on the peer.
        if cleanup.server_stop_owed {
            let stop_result = cleanup
                .claim_server_stop_attempt()
                .await
                .unwrap_or_else(|_| {
                    // The captured runtime shut down before the attempt's
                    // reply arrived; the same bucket run_rpc uses when the
                    // driver task is gone.
                    Err(EprofTokioClientError::DriverGone {
                        call: "eprof:stop/0",
                    })
                })
                .and_then(extract_stopped_reply);
            match analysis_result {
                // A failed analysis outranks the stop error.
                Err(e) => Err(e),
                Ok(analysis) => stop_result.map(|()| analysis),
            }
        } else {
            analysis_result
        }
    }

    /// Steps 2-8 of `sample`, executed after the eprof gen_server is running.
    ///
    /// Records the sample's accumulating cleanup obligations on `cleanup`
    /// as the peer acknowledges them, so a dropped window hands the
    /// still-owed legs to the runtime-owned task. Extracted so `sample`
    /// can issue `eprof:stop` after this helper returns regardless of
    /// outcome.
    // erly-no-badrpc-check: the first match is on Result<Term,_>; is_badrpc is
    // called inside the Ok arm before any term-level match -- ordering correct.
    async fn sample_after_eprof_start(
        &self,
        scope: &EprofScope,
        pattern: &EprofPattern,
        duration: Duration,
        cleanup: &mut SampleCleanupOwner<A>,
    ) -> Result<EprofAnalysis, EprofTokioClientError> {
        // Step 2: acquire the profile BEFORE touching the singleton's
        // output binding. A refusal here (typically
        // `{error, already_profiling}`) means the running singleton is not
        // ours to proceed against; `eprof:log/1` would have replaced its
        // report sink (open in write mode truncates) without custody.
        self.start_profiling_inner(scope, pattern).await?;
        // The profile is acknowledged: its trace flags are this window's
        // to release, and a pre-existing singleton acquired against is
        // this window's to tear down.
        cleanup.stop_profiling_owed = true;
        cleanup.server_stop_owed = true;

        // Step 3: redirect output to this client's per-instance temp file.
        // eprof formats each analysis to this file in addition to the
        // group leader, so it only has to precede the analysis step.
        let path = self.log_path();
        let log_opened = match self
            .run_rpc(encode_log_call(&path))
            .await
            .and_then(extract_log_reply)
        {
            Ok(()) => true,
            Err(e) => {
                // This sample acquired the profile (step 2), so the process
                // trace flags are its to clean up: best-effort stop_profiling
                // before returning the log error, so a failed output redirect
                // does not leave tracing enabled on the peer. Claim custody
                // so the request is submitted by the tracked task even if
                // this future is dropped first.
                let _ = cleanup.claim_stop_profiling_attempt().await;
                return Err(e);
            }
        };

        // Step 4: sleep remotely for the measurement window.
        let duration_ms = duration_to_ms(duration);
        let sleep_result = self
            .0
            .rpc
            .run_rpc_with_timeout(
                encode_sleep_call(duration_ms),
                sample_sleep_timeout(duration),
            )
            .await;

        // Step 5: stop profiling -- always attempted so tracing is removed,
        // and its receipt gates the analysis: only `profiling_stopped`
        // confirms this sample's collection (see
        // `extract_sample_collection_receipt`). The claim submits the
        // request through the tracked task, so the sample awaiting the
        // reply below cannot lose the leg to cancellation.
        let stop_prof_result = cleanup
            .claim_stop_profiling_attempt()
            .await
            .unwrap_or_else(|_| {
                // The captured runtime shut down before the attempt's
                // reply arrived; the same bucket run_rpc uses when the
                // driver task is gone.
                Err(EprofTokioClientError::DriverGone {
                    call: "eprof:stop_profiling/0",
                })
            })
            .and_then(|reply| extract_sample_collection_receipt(reply, "eprof:stop_profiling/0"));

        // Propagate sleep error after stop_profiling attempt.
        let sleep_ok = match sleep_result {
            Ok(mut sleep_reply) => {
                if let Some(reason) = take_badrpc_reason(&mut sleep_reply) {
                    Err(EprofTokioClientError::BadRpc {
                        call: "timer:sleep/1",
                        reason: Box::new(reason),
                    })
                } else if matches!(&sleep_reply, Term::Atom(a) if a.as_str() == "ok") {
                    Ok(())
                } else {
                    // OTP `timer:sleep/1` returns the atom `ok` when the
                    // window elapses (`timer.erl` `sleep/1`); any other
                    // delivered reply is not a window acknowledgement.
                    Err(EprofTokioClientError::UnexpectedReply {
                        call: "timer:sleep/1",
                        term: Box::new(sleep_reply),
                    })
                }
            }
            Err(e) => Err(e),
        };

        // Steps 6+7+8: analyze, read file, parse -- only if the sleep
        // succeeded and this sample holds a collection receipt. On
        // NothingToAnalyze the report file never received content; the
        // error-path delete below removes the empty file.
        let result = match sleep_ok {
            Err(e) => Err(e),
            Ok(()) => match stop_prof_result {
                Ok(()) => {
                    self.analyze_inner(EprofMode::Total, ANALYZE_RPC_TIMEOUT)
                        .await
                }
                Err(e) => Err(e),
            },
        };
        if log_opened && result.is_err() {
            // This sample opened the report file (step 3) and no
            // collection stage consumed it on the error path; best-effort
            // delete so the peer's temp directory does not accumulate the
            // orphaned report. A duplicate delete after a successful
            // collection is harmless (`file:delete` on a missing name is
            // an ignored `{error, enoent}`).
            let _ = self.run_rpc(encode_delete_file_call(&path)).await;
        }
        result
    }

    // -------------------------------------------------------------------------
    // Internal helpers
    // -------------------------------------------------------------------------

    /// Issue the `eprof:analyze/2` RPC for `mode`, check the
    /// acknowledgement, then retrieve and parse the report.
    ///
    /// Shared by the public `analyze*` methods and the `sample` helper;
    /// does not call stop/0. `timeout` covers only the analysis
    /// round-trip (see the public `_with_timeout` docs for when to raise
    /// it).
    async fn analyze_inner(
        &self,
        mode: EprofMode,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofTokioClientError> {
        let env = match mode {
            EprofMode::Total => encode_analyze_call(),
            EprofMode::Procs => encode_analyze_procs_call(),
        };
        let reply = self.0.rpc.run_rpc_with_timeout(env, timeout).await?;
        if !extract_analyze_reply(reply)? {
            return Err(EprofTokioClientError::NothingToAnalyze);
        }
        self.read_and_parse_log(mode).await
    }

    /// Retrieve the per-instance temp log file and parse it.
    async fn read_and_parse_log(
        &self,
        expected_mode: EprofMode,
    ) -> Result<EprofAnalysis, EprofTokioClientError> {
        let path = self.log_path();
        let read_result = self.run_rpc(encode_read_file_call(&path)).await;

        // Best-effort cleanup: delete the temp file regardless of read outcome.
        let _ = self.run_rpc(encode_delete_file_call(&path)).await;

        let bytes = crate::file::parse_read_file_reply(read_result?, None)
            .map_err(EprofTokioClientError::FileRead)?;
        let text = String::from_utf8(bytes).map_err(|_| EprofTokioClientError::FileReadUtf8)?;

        let analysis = parse(&text).map_err(|source| EprofTokioClientError::Decode {
            call: "eprof:analyze/2",
            source,
        })?;
        if analysis.mode() != expected_mode {
            // The report on the file was written in the other mode: with a
            // name-derived path this is a stale report from another
            // session, not the report this analysis request produced.
            let got = match analysis.mode() {
                EprofMode::Total => "total",
                EprofMode::Procs => "procs",
            };
            return Err(EprofTokioClientError::UnexpectedReply {
                call: "eprof:analyze/2",
                term: Box::new(Term::Atom(Atom::known(got))),
            });
        }
        Ok(analysis)
    }
}

// ---------------------------------------------------------------------------
// Connect-time gleader bootstrap (async)
// ---------------------------------------------------------------------------

/// Run `erlang:whereis(user)` synchronously against a raw async adapter
/// before handing it to `AsyncClient`, then install the returned pid as
/// the `Rpc`'s default group leader.
///
/// Called once during `EprofTokioClient::connect`. The adapter is consumed
/// by `AsyncClient::spawn` after this returns; no concurrent access.
///
/// Mirroring `erly-eprof-blocking::bootstrap_default_gleader` but driving
/// the adapter asynchronously via its `send` + `poll` methods rather than
/// through `BlockingClient`.
///
/// Bounded by `timeout`: the `AsyncClient` driver task does not exist yet.
/// On elapse an [`EprofTokioClientError::RpcTimeout`] is returned.
pub(crate) async fn bootstrap_gleader_on_rpc<A: AsyncAdapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    timeout: Duration,
) -> Result<(), EprofTokioClientError> {
    const WHEREIS_LABEL: &str = "erlang:whereis(user) (gleader bootstrap)";

    let user_atom = Atom::from_utf8(b"user").expect("statically-known atom");
    let erlang_atom = Atom::from_utf8(b"erlang").expect("statically-known atom");
    let whereis_atom = Atom::from_utf8(b"whereis").expect("statically-known atom");
    let args = Term::List {
        elements: vec![Term::Atom(user_atom)],
        tail: Box::new(Term::Nil),
    };

    let (pending_id, msg) = rpc.call(erlang_atom, whereis_atom, args);
    // The whole bootstrap is bounded: the initial `send` is covered by the
    // same budget as the reply wait, matching the documented contract.
    let mut reply = match tokio::time::timeout(timeout, async {
        adapter
            .send(msg)
            .await
            .map_err(|e| EprofTokioClientError::Adapter(Box::new(e)))?;
        drive_one_rpc(adapter, rpc, pending_id, WHEREIS_LABEL).await
    })
    .await
    {
        Ok(result) => result?,
        Err(_elapsed) => {
            return Err(EprofTokioClientError::RpcTimeout {
                call: WHEREIS_LABEL,
            });
        }
    };

    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofTokioClientError::BadRpc {
            call: WHEREIS_LABEL,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Pid(p) => rpc.set_default_gleader(Some(p.clone())),
        // Atom `undefined` is the legitimate "user is not registered" reply on
        // stripped-down BEAMs. Leave the default unset; the self_pid fallback
        // applies and the caller accepts the documented hang risk.
        Term::Atom(a) if a.as_str() == "undefined" => {}
        _ => {
            return Err(EprofTokioClientError::UnexpectedReply {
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
/// `AsyncClient` driver task is spawned, so there is no concurrent
/// access to the adapter or the `Rpc` state machine.
async fn drive_one_rpc<A: AsyncAdapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
) -> Result<Term, EprofTokioClientError> {
    loop {
        let events = adapter
            .poll()
            .await
            .map_err(|e| EprofTokioClientError::Adapter(Box::new(e)))?;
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
                return Err(EprofTokioClientError::NodeDown {
                    call: label,
                    reason,
                });
            }
        }
        match rpc.poll(pending_id) {
            Status::Ready(term) => return Ok(term),
            Status::Unknown => {
                return Err(EprofTokioClientError::NodeDown {
                    call: label,
                    reason: ClosedReason::ConnectionClosed,
                });
            }
            Status::Pending => continue,
        }
    }
}

// ---------------------------------------------------------------------------
// Reply decoding helpers
// ---------------------------------------------------------------------------

/// Whether `eprof:start/0` created a fresh server or found one running.
///
/// OTP returns `{ok, Pid}` (fresh start) or
/// `{error, {already_started, Pid}}` (already running). Both leave the
/// server available; the difference decides teardown custody in
/// `sample` -- a created server is always this sample's to stop, while a
/// pre-existing singleton may belong to another operator's active session
/// and is only torn down once this sample acquires the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartCustody {
    /// This call created the server.
    Created,
    /// The singleton was already registered.
    AlreadyRunning,
}

/// Exclusive custody for the cleanup RPCs an acknowledged `sample` window
/// owes the peer.
///
/// Mirrors fprof's `SampleStopOwner` custody: while the window runs, the
/// owner records which cleanup legs the peer's acknowledgements have made
/// this window's to issue. Claiming a leg consumes its flag and spawns
/// the single attempt as a tracked runtime-owned task; the sample awaits
/// the attempt's reply through the returned receiver. Because the task
/// owns the submission, cancelling the sample at any point after the
/// claim (even between the command being queued and the driver dequeuing
/// it, where the driver skips commands whose caller vanished) cannot
/// lose the leg. If the sample future is dropped with flags still armed,
/// `Drop` spawns the still-owed attempts the same way (stop_profiling
/// first, then the server stop, mirroring the live path's order). Each
/// leg is therefore issued exactly once whichever side wins the race,
/// and a peer that acknowledged this window's profiling is never left
/// with tracing enabled and a leaked gen_server.
struct SampleCleanupOwner<A: AsyncAdapter + Send + 'static> {
    driver: Arc<SampleDriver<A>>,
    /// The per-call timeout captured by value when the owner was created;
    /// it bounds the server-stop leg whatever happens to later
    /// `set_rpc_timeout` calls (the stop_profiling leg uses the fixed
    /// [`ANALYZE_RPC_TIMEOUT`], matching the live path).
    stop_timeout: Duration,
    /// `eprof:stop_profiling/0` is owed: the profile was acquired and its
    /// trace flags are this window's to release.
    stop_profiling_owed: bool,
    /// `eprof:stop/0` is owed: this window created the server, or acquired
    /// the profile against a pre-existing singleton.
    server_stop_owed: bool,
}

impl<A: AsyncAdapter + Send + 'static> SampleCleanupOwner<A> {
    /// Claim the `eprof:stop_profiling/0` leg for the sample's own step 5
    /// (or the log-failure cleanup): spawns the single attempt and returns
    /// the reply receiver.
    ///
    /// Called synchronously (no await between the claim and the spawn), so
    /// no drop can fall between handing over and issuing the request.
    fn claim_stop_profiling_attempt(
        &mut self,
    ) -> tokio::sync::oneshot::Receiver<Result<Term, EprofTokioClientError>> {
        self.stop_profiling_owed = false;
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        let driver = Arc::clone(&self.driver);
        let runtime = driver.runtime.clone();
        let task = runtime.spawn(async move {
            let result = driver
                .rpc
                .run_rpc_with_timeout(encode_stop_profiling_call(), ANALYZE_RPC_TIMEOUT)
                .await;
            let _ = result_tx.send(result);
        });
        self.driver.track_cleanup(task);
        result_rx
    }

    /// Claim the `eprof:stop/0` leg for the sample's own step 9; same
    /// custody, bounded at the timeout captured when the window was armed.
    fn claim_server_stop_attempt(
        &mut self,
    ) -> tokio::sync::oneshot::Receiver<Result<Term, EprofTokioClientError>> {
        self.server_stop_owed = false;
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        let driver = Arc::clone(&self.driver);
        let timeout = self.stop_timeout;
        let runtime = driver.runtime.clone();
        let task = runtime.spawn(async move {
            let result = driver.run_rpc(encode_eprof_stop_call(), timeout).await;
            let _ = result_tx.send(result);
        });
        self.driver.track_cleanup(task);
        result_rx
    }
}

impl<A: AsyncAdapter + Send + 'static> Drop for SampleCleanupOwner<A> {
    fn drop(&mut self) {
        if !self.stop_profiling_owed && !self.server_stop_owed {
            return;
        }
        let task_driver = Arc::clone(&self.driver);
        let stop_timeout = self.stop_timeout;
        let stop_profiling_owed = self.stop_profiling_owed;
        let server_stop_owed = self.server_stop_owed;
        let runtime = task_driver.runtime.clone();
        let task = runtime.spawn(async move {
            if stop_profiling_owed {
                let _ = task_driver
                    .rpc
                    .run_rpc_with_timeout(encode_stop_profiling_call(), ANALYZE_RPC_TIMEOUT)
                    .await;
            }
            if server_stop_owed {
                let _ = task_driver
                    .run_rpc(encode_eprof_stop_call(), stop_timeout)
                    .await;
            }
        });
        self.driver.track_cleanup(task);
    }
}

/// Decode an `eprof:start/0` reply.
fn extract_start_reply(mut reply: Term) -> Result<StartCustody, EprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofTokioClientError::BadRpc {
            call: "eprof:start/0",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Tuple(fields) if fields.len() == 2 => match &fields[0] {
            // gen_server start acknowledges with the new pid.
            Term::Atom(a) if a.as_str() == "ok" => {
                if matches!(&fields[1], Term::Pid(_)) {
                    return Ok(StartCustody::Created);
                }
            }
            Term::Atom(a) if a.as_str() == "error" => {
                // {error, {already_started, Pid}} is a success path; the
                // inner pair carries the registered pid.
                if let Term::Tuple(inner) = &fields[1]
                    && inner.len() == 2
                    && matches!(&inner[0], Term::Atom(reason) if reason.as_str() == "already_started")
                    && matches!(&inner[1], Term::Pid(_))
                {
                    return Ok(StartCustody::AlreadyRunning);
                }
            }
            _ => {}
        },
        _ => {}
    }
    Err(EprofTokioClientError::UnexpectedReply {
        call: "eprof:start/0",
        term: Box::new(reply),
    })
}

/// Decode an `eprof:stop/0` reply.
fn extract_stopped_reply(mut reply: Term) -> Result<(), EprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofTokioClientError::BadRpc {
            call: "eprof:stop/0",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "stopped" => Ok(()),
        _ => Err(EprofTokioClientError::UnexpectedReply {
            call: "eprof:stop/0",
            term: Box::new(reply),
        }),
    }
}

/// Decode an `eprof:log/1` reply.
fn extract_log_reply(mut reply: Term) -> Result<(), EprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofTokioClientError::BadRpc {
            call: "eprof:log/1",
            reason: Box::new(reason),
        });
    }
    match reply {
        Term::Atom(ref a) if a.as_str() == "ok" => Ok(()),
        Term::Tuple(ref elems)
            if elems.len() == 2
                && matches!(&elems[0], Term::Atom(a) if a.as_str() == "error")
                && matches!(&elems[1], Term::Atom(_)) =>
        {
            let reason = match &elems[1] {
                Term::Atom(a) => a.as_str(),
                _ => unreachable!(),
            };
            Err(EprofTokioClientError::FileRead(file_open_error_reason(
                "eprof:log/1",
                reason,
            )))
        }
        _ => Err(EprofTokioClientError::UnexpectedReply {
            call: "eprof:log/1",
            term: Box::new(reply),
        }),
    }
}

fn file_open_error_reason(call: &'static str, reason: &str) -> crate::file::FileError {
    use crate::file::{FileError, PosixError};

    match reason {
        "badarg" => FileError::BadArg { call },
        "terminated" => FileError::Terminated { call },
        "system_limit" => FileError::SystemLimit { call },
        other => FileError::Posix {
            call,
            reason: PosixError::from_atom_str(other),
        },
    }
}

/// Decode an `erlang:processes/0` reply into a `Vec<Pid>`.
fn extract_processes_reply(mut reply: Term) -> Result<Vec<Pid>, EprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofTokioClientError::BadRpc {
            call: "erlang:processes/0",
            reason: Box::new(reason),
        });
    }
    match &mut reply {
        Term::Nil => Ok(vec![]),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(EprofTokioClientError::UnexpectedReply {
                    call: "erlang:processes/0",
                    term: Box::new(reply),
                });
            }
            let elements = std::mem::take(elements);
            let mut pids = Vec::with_capacity(elements.len());
            for el in elements {
                match &el {
                    Term::Pid(p) => pids.push(p.clone()),
                    _ => {
                        return Err(EprofTokioClientError::UnexpectedReply {
                            call: "erlang:processes/0",
                            term: Box::new(el),
                        });
                    }
                }
            }
            Ok(pids)
        }
        _ => Err(EprofTokioClientError::UnexpectedReply {
            call: "erlang:processes/0",
            term: Box::new(reply),
        }),
    }
}

/// Decode an `eprof:start_profiling/2` reply.
fn extract_profiling_reply(mut reply: Term) -> Result<(), EprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofTokioClientError::BadRpc {
            call: "eprof:start_profiling/2",
            reason: Box::new(reason),
        });
    }
    match reply {
        Term::Atom(ref a) if a.as_str() == "profiling" => Ok(()),
        Term::Tuple(ref elems)
            if elems.len() == 2
                && matches!(&elems[0], Term::Atom(a) if a.as_str() == "error")
                && matches!(&elems[1], Term::Atom(a) if a.as_str() == "already_profiling") =>
        {
            Err(EprofTokioClientError::AlreadyProfiling)
        }
        Term::Tuple(ref elems)
            if elems.len() == 2
                && matches!(&elems[0], Term::Atom(a) if a.as_str() == "error")
                && matches!(&elems[1], Term::Tuple(inner)
                    if inner.len() == 2
                        && matches!(&inner[0], Term::Atom(a) if a.as_str() == "set_process_trace_failed")
                        && matches!(&inner[1], Term::Pid(_))) =>
        {
            // Safe: we matched the exact shape above.
            let failed_pid = match &elems[1] {
                Term::Tuple(inner) => match &inner[1] {
                    Term::Pid(p) => p.clone(),
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            };
            Err(EprofTokioClientError::SetProcessTraceFailed { failed_pid })
        }
        _ => Err(EprofTokioClientError::UnexpectedReply {
            call: "eprof:start_profiling/2",
            term: Box::new(reply),
        }),
    }
}

/// Decode an `eprof:stop_profiling/0` reply.
/// Decode the `stop_profiling` receipt a `sample` requires.
///
/// Only `profiling_stopped` confirms that this sample's collected data is
/// what the stored analysis state holds. `profiling_already_stopped`
/// (accepted by the fine-grained [`extract_stop_profiling_reply`], where
/// the caller owns the profile) means another operator ended the profile,
/// so the stored data is not this sample's and is rejected here as an
/// unexpected reply; `{badrpc, _}` envelopes and any other shape surface
/// the same way.
fn extract_sample_collection_receipt(
    mut reply: Term,
    call: &'static str,
) -> Result<(), EprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofTokioClientError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "profiling_stopped" => Ok(()),
        _ => Err(EprofTokioClientError::UnexpectedReply {
            call,
            term: Box::new(reply),
        }),
    }
}

fn extract_stop_profiling_reply(mut reply: Term) -> Result<(), EprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofTokioClientError::BadRpc {
            call: "eprof:stop_profiling/0",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a)
            if a.as_str() == "profiling_stopped" || a.as_str() == "profiling_already_stopped" =>
        {
            Ok(())
        }
        _ => Err(EprofTokioClientError::UnexpectedReply {
            call: "eprof:stop_profiling/0",
            term: Box::new(reply),
        }),
    }
}

/// Decode an `eprof:analyze/2` reply.
///
/// Returns `true` when the reply was `ok` (data written to file),
/// `false` when `nothing_to_analyze`.
fn extract_analyze_reply(mut reply: Term) -> Result<bool, EprofTokioClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofTokioClientError::BadRpc {
            call: "eprof:analyze/2",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(true),
        Term::Atom(a) if a.as_str() == "nothing_to_analyze" => Ok(false),
        _ => Err(EprofTokioClientError::UnexpectedReply {
            call: "eprof:analyze/2",
            term: Box::new(reply),
        }),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use crate::deps::erly_erldist::PeerInfo;
    use dreamvm_test_support::otp_harness::mock_async::{
        MockAsyncAdapter, mock_peer_info, mock_rpc,
    };
    use erly_symbols::NodeName;

    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use dreamvm_test_support::otp_harness::mock::extract_alias;

    use crate::deps::erly_erldist::{DFlags, DistEvent, DistMessage};

    use super::*;

    /// Serves the first `unconditional` scripted replies unconditionally,
    /// then parks further replies until `released` is set, after which the
    /// remaining replies flow to whichever future polls next (the dropped
    /// window's cleanup task).
    ///
    /// One reply may be served per recorded send (the mock-adapter arming
    /// discipline): a reply consumed before its call is issued would find
    /// no correlation and be lost.
    struct ParkSleepThenServe {
        /// Number of replies served without waiting for `released`.
        unconditional: usize,
        sent: Arc<Mutex<Vec<DistMessage>>>,
        replies: Mutex<VecDeque<Term>>,
        served: AtomicUsize,
        released: Arc<AtomicBool>,
        /// One reply may be served per recorded send (the mock-adapter
        /// arming discipline): a reply consumed before its call is
        /// issued would find no correlation and be lost.
        armed: AtomicBool,
    }

    #[derive(Debug)]
    struct PollError;
    impl std::fmt::Display for PollError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("poll error")
        }
    }
    impl std::error::Error for PollError {}

    impl ParkSleepThenServe {
        /// Build one AliasSend reply event for the most recent send.
        fn alias_reply(&self, reply: Term) -> Option<DistEvent> {
            let sent = self.sent.lock().unwrap();
            let msg = sent.last()?;
            let (alias, from) = extract_alias(msg)?;
            let tag = Term::List {
                elements: vec![Term::Atom(Atom::known("alias"))],
                tail: Box::new(Term::Reference(alias.clone())),
            };
            let message = Term::Tuple(vec![tag, reply]);
            Some(DistEvent::Message(Box::new(DistMessage::AliasSend {
                from,
                alias,
                message,
                trace_token: None,
            })))
        }
    }

    impl crate::deps::erly_erldist::AsyncAdapter for ParkSleepThenServe {
        type Error = PollError;

        async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
            self.sent.lock().unwrap().push(msg);
            self.armed.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn enqueue(
            &mut self,
            msg: DistMessage,
        ) -> Result<(), crate::deps::erly_erldist::EnqueueError<Self::Error>> {
            self.sent.lock().unwrap().push(msg);
            self.armed.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            0
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            tokio::task::yield_now().await;
            if !self.armed.swap(false, Ordering::SeqCst) {
                return Ok(vec![]);
            }
            let gate_open = self.served.load(Ordering::SeqCst) < self.unconditional
                || self.released.load(Ordering::SeqCst);
            if !gate_open {
                // The sleep leg's send stays armed until the test
                // releases the cleanup replies.
                self.armed.store(true, Ordering::SeqCst);
                return Ok(vec![]);
            }
            let mut replies = self.replies.lock().unwrap();
            match replies.pop_front() {
                Some(reply) => {
                    self.served.fetch_add(1, Ordering::SeqCst);
                    Ok(self.alias_reply(reply).into_iter().collect())
                }
                None => {
                    self.armed.store(true, Ordering::SeqCst);
                    Ok(vec![])
                }
            }
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    /// A local identity with creation 0 is rejected with `ZeroCreation`
    /// before any transport setup: no EPMD lookup or handshake runs, so
    /// an unreachable peer cannot preempt the local-identity error.
    #[tokio::test]
    async fn connect_rejects_zero_creation_before_transport_setup() {
        use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
        let local = HandshakeIdentity::new(
            NodeName::parse("erly@127.0.0.1").expect("valid node name"),
            0,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        let peer = NodeName::parse("nosuchpeer@127.0.0.1").expect("valid node name");
        let result = EprofTokioClient::connect(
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
            matches!(err, EprofTokioClientError::ZeroCreation(_)),
            "expected ZeroCreation before transport setup, got {err:?}"
        );
    }

    /// Two instances with different peer names produce distinct log paths.
    #[tokio::test]
    async fn log_path_differs_across_peer_names() {
        let make_live = |peer_name: &str| {
            let peer_info = PeerInfo {
                name: NodeName::parse(peer_name).expect("valid node name"),
                creation: 1,
            };
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            EprofTokioClient::with_adapter(adapter, mock_rpc(), peer_info)
        };

        let live_a = make_live("eproflivetest@localhost");
        let live_b = make_live("eproflivetest2@localhost");

        let path_a = live_a.log_path();
        let path_b = live_b.log_path();

        assert_ne!(path_a, path_b, "log paths must differ for different peers");
        assert!(
            path_a.contains("eproflivetest@localhost"),
            "path should contain peer name: {path_a}"
        );
        assert!(
            path_b.contains("eproflivetest2@localhost"),
            "path should contain peer name: {path_b}"
        );
    }

    /// `sanitize_for_path` maps the common node-name characters as expected.
    #[test]
    fn sanitize_for_path_handles_node_name_characters() {
        assert_eq!(
            sanitize_for_path("mynode@myhost.example.com"),
            "mynode@myhost.example.com"
        );
        assert_eq!(sanitize_for_path("a/b"), "a_b");
        assert_eq!(sanitize_for_path("a:b"), "a_b");
        assert_eq!(sanitize_for_path("a b\tc"), "a_b_c");
    }

    /// The log path for the canonical mock peer is stable and human-readable.
    #[tokio::test]
    async fn log_path_for_mock_peer_is_stable() {
        let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
        let live = EprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        // mock_peer_info() is "target@127.0.0.1"; the per-client instance
        // sequence suffix keeps concurrent same-peer sessions apart.
        let path = live.log_path();
        assert!(
            path.starts_with("/tmp/erly_eprof_tokio_target@127.0.0.1_") && path.ends_with(".log"),
            "unexpected log path format: {path}"
        );
        // The path is stable across calls on one client (log writes it and
        // the collector reads the same name back).
        assert_eq!(live.log_path(), path);
    }

    /// Two clients attached to the same peer get distinct report files: a
    /// racing session's `eprof:log/1` opens in write mode and would
    /// truncate the other session's report between analyze and collection.
    #[tokio::test]
    async fn log_paths_differ_across_instances_on_the_same_peer() {
        let make_live = || {
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            EprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
        };
        let live_a = make_live();
        let live_b = make_live();
        assert_ne!(live_a.log_path(), live_b.log_path());
    }

    /// A reply delivered in the same poll batch as the `Closed` event is
    /// retained by `Rpc` across the disconnect; the bootstrap must honor
    /// it instead of reporting `NodeDown` (reply-wins, matching the
    /// shared async driver's contract).
    #[tokio::test]
    async fn bootstrap_honors_reply_delivered_before_close() {
        use dreamvm_test_support::otp_harness::mock::extract_alias;

        use crate::deps::erly_erldist::{
            AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError, NodeDownReason,
        };

        /// Delivers the scripted reply and a `Closed` event in one poll
        /// batch: a peer reply that races the disconnect on the wire.
        struct ReplyThenClose {
            sent: std::sync::Arc<std::sync::Mutex<Vec<DistMessage>>>,
            reply: Term,
            batch_emitted: bool,
        }

        #[derive(Debug)]
        struct PollError;
        impl std::fmt::Display for PollError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("poll error")
            }
        }
        impl std::error::Error for PollError {}

        impl AsyncAdapter for ReplyThenClose {
            type Error = PollError;

            async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }

            fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }

            fn try_flush(&mut self) -> Result<usize, Self::Error> {
                Ok(0)
            }

            fn pending_write_bytes(&self) -> usize {
                0
            }

            async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
                if self.batch_emitted {
                    return Ok(vec![]);
                }
                self.batch_emitted = true;
                let sent = self.sent.lock().unwrap();
                let Some(msg) = sent.first() else {
                    return Ok(vec![]);
                };
                let Some((alias, from)) = extract_alias(msg) else {
                    return Ok(vec![]);
                };
                let tag = Term::List {
                    elements: vec![Term::Atom(Atom::known("alias"))],
                    tail: Box::new(Term::Reference(alias.clone())),
                };
                let message = Term::Tuple(vec![tag, self.reply.clone()]);
                drop(sent);
                Ok(vec![
                    DistEvent::Message(Box::new(DistMessage::AliasSend {
                        from,
                        alias,
                        message,
                        trace_token: None,
                    })),
                    DistEvent::Closed {
                        reason: NodeDownReason::ConnectionClosed,
                    },
                ])
            }

            fn negotiated_flags(&self) -> DFlags {
                DFlags::default()
            }
        }

        let reply_pid = Term::Pid(Pid::new(Atom::known("nonode@nohost"), 9, 0, 1));
        let mut adapter = ReplyThenClose {
            sent: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            reply: reply_pid.clone(),
            batch_emitted: false,
        };
        let mut rpc = mock_rpc();

        bootstrap_gleader_on_rpc(&mut adapter, &mut rpc, Duration::from_secs(5))
            .await
            .expect("a reply delivered before the close must be honored, not NodeDown");
    }

    /// The bootstrap budget covers the initial send too: an adapter that
    /// stalls inside `send` must surface `RpcTimeout` at the configured
    /// budget instead of hanging past it (mirrors the fprof sibling in
    /// `tests/suite/fprof_tokio/bootstrap_timeout.rs`).
    #[tokio::test]
    async fn bootstrap_bounds_the_initial_send_too() {
        use crate::deps::erly_erldist::{
            AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError,
        };

        struct SendStallsForever {
            sent: std::sync::Arc<std::sync::Mutex<Vec<DistMessage>>>,
        }

        #[derive(Debug)]
        struct StalledSendError;
        impl std::fmt::Display for StalledSendError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("send stalled")
            }
        }
        impl std::error::Error for StalledSendError {}

        impl AsyncAdapter for SendStallsForever {
            type Error = StalledSendError;

            async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
                self.sent.lock().unwrap().push(msg);
                std::future::pending::<()>().await;
                Ok(())
            }

            fn enqueue(&mut self, _msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
                Err(EnqueueError::Fatal(StalledSendError))
            }

            fn try_flush(&mut self) -> Result<usize, Self::Error> {
                Ok(0)
            }

            fn pending_write_bytes(&self) -> usize {
                0
            }

            async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
                tokio::task::yield_now().await;
                Ok(vec![])
            }

            fn negotiated_flags(&self) -> DFlags {
                DFlags::default()
            }
        }

        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut adapter = SendStallsForever { sent: sent.clone() };
        let mut rpc = mock_rpc();

        let budget = Duration::from_millis(50);
        let start = std::time::Instant::now();

        // Outer guard far larger than the inner bound so a regression
        // (lost bound -> hang) fails the test instead of hanging the suite.
        let outer = tokio::time::timeout(
            Duration::from_secs(5),
            bootstrap_gleader_on_rpc(&mut adapter, &mut rpc, budget),
        )
        .await
        .expect("bootstrap must observe its own bound even when the send stalls");

        let elapsed = start.elapsed();
        match outer {
            Err(EprofTokioClientError::RpcTimeout { call }) => {
                assert!(
                    call.contains("whereis"),
                    "timeout should name the bootstrap call, got {call:?}"
                );
            }
            other => panic!("expected RpcTimeout from a stalled send, got {other:?}"),
        }
        assert!(
            elapsed >= Duration::from_millis(40) && elapsed < Duration::from_secs(4),
            "expected configured 50ms budget to govern the send phase (got {elapsed:?})"
        );
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    /// RegSend `{call, M, F, Args, Gleader}` -> (M, F), mirroring the
    /// suite-side `extract_call_target`.
    fn extract_call_target(msg: &DistMessage) -> (String, String) {
        let DistMessage::RegSend {
            to_name, message, ..
        } = msg
        else {
            panic!("expected RegSend, got {msg:?}");
        };
        assert_eq!(to_name.as_str(), "rex");
        let Term::Tuple(envelope) = message else {
            panic!("expected tuple envelope");
        };
        let Term::Tuple(request) = &envelope[2] else {
            panic!("request element should be a tuple");
        };
        let Term::Atom(m) = &request[1] else {
            panic!("M should be an atom");
        };
        let Term::Atom(f) = &request[2] else {
            panic!("F should be an atom");
        };
        (m.as_str().to_owned(), f.as_str().to_owned())
    }

    /// Dropping the `sample` future while it awaits the sleep leg must
    /// hand the acknowledged cleanup (stop_profiling, then the server
    /// stop) to a runtime-owned task: the peer acknowledged this window's
    /// profiling, so tracing and the gen_server may not leak (fprof's
    /// custody pattern).
    #[tokio::test]
    async fn sample_drop_during_sleep_issues_owed_cleanup() {
        let atom_term = |s: &str| Term::Atom(Atom::known(s));
        // `{ok, Pid}` reply for `eprof:start/0` (fresh gen_server start).
        let ok_pid_reply = || {
            Term::Tuple(vec![
                atom_term("ok"),
                Term::Pid(Pid::new(Atom::known("nonode@nohost"), 1, 0, 1)),
            ])
        };
        let released = Arc::new(AtomicBool::new(false));
        let adapter = ParkSleepThenServe {
            unconditional: 3,
            sent: Arc::new(Mutex::new(Vec::new())),
            replies: Mutex::new(VecDeque::from(vec![
                ok_pid_reply(),                 // step 1: eprof:start
                atom_term("profiling"),         // step 2: start_profiling
                atom_term("ok"),                // step 3: eprof:log
                atom_term("profiling_stopped"), // cleanup leg: stop_profiling
                atom_term("stopped"),           // cleanup leg: eprof:stop
            ])),
            served: AtomicUsize::new(0),
            released: Arc::clone(&released),
            armed: AtomicBool::new(false),
        };
        let sent_handle = Arc::clone(&adapter.sent);
        let live = EprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

        let task = tokio::spawn(async move {
            live.sample(
                &EprofScope::Empty,
                &EprofPattern::ANY,
                Duration::from_millis(50),
            )
            .await
        });

        // Wait until the window is parked awaiting the sleep leg: the
        // sleep send must be on the wire before the abort, otherwise the
        // sample is cancelled too early and the exact-sequence assertion
        // below would fail despite correct cleanup.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let targets: Vec<(String, String)> = sent_handle
                .lock()
                .unwrap()
                .iter()
                .map(extract_call_target)
                .collect();
            if targets.contains(&("timer".to_owned(), "sleep".to_owned())) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "sample never reached the sleep leg; sent {targets:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        task.abort();

        // Release the cleanup replies; the runtime-owned task must issue
        // stop_profiling then eprof:stop, exactly once each, in order.
        released.store(true, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let targets: Vec<(String, String)> = sent_handle
                .lock()
                .unwrap()
                .iter()
                .map(extract_call_target)
                .collect();
            let has_both = targets.contains(&("eprof".to_owned(), "stop_profiling".to_owned()))
                && targets.contains(&("eprof".to_owned(), "stop".to_owned()));
            if has_both {
                assert_eq!(
                    targets,
                    vec![
                        ("eprof".to_owned(), "start".to_owned()),
                        ("eprof".to_owned(), "start_profiling".to_owned()),
                        ("eprof".to_owned(), "log".to_owned()),
                        ("timer".to_owned(), "sleep".to_owned()),
                        ("eprof".to_owned(), "stop_profiling".to_owned()),
                        ("eprof".to_owned(), "stop".to_owned()),
                    ],
                    "the dropped window's cleanup must issue exactly the owed legs"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cleanup task never issued the owed legs; sent {targets:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// Cancelling the window while it awaits the stop_profiling reply
    /// must not lose either cleanup leg: the claim already submitted
    /// the stop through the tracked task, and the still-armed server
    /// stop goes out through the drop handler. This pins the
    /// claim-submits-via-task shape that closes the driver's
    /// caller-vanished command discard.
    #[tokio::test]
    async fn sample_drop_during_stop_reply_issues_both_legs() {
        let atom_term = |s: &str| Term::Atom(Atom::known(s));
        let ok_pid_reply = || {
            Term::Tuple(vec![
                atom_term("ok"),
                Term::Pid(Pid::new(Atom::known("nonode@nohost"), 1, 0, 1)),
            ])
        };

        let released = Arc::new(AtomicBool::new(false));
        let adapter = ParkSleepThenServe {
            unconditional: 4,
            sent: Arc::new(Mutex::new(Vec::new())),
            replies: Mutex::new(VecDeque::from(vec![
                ok_pid_reply(),                 // step 1: eprof:start
                atom_term("profiling"),         // step 2: start_profiling
                atom_term("ok"),                // step 3: eprof:log
                atom_term("ok"),                // step 4: timer:sleep
                atom_term("profiling_stopped"), // cleanup leg: stop_profiling
                atom_term("stopped"),           // cleanup leg: eprof:stop
            ])),
            served: AtomicUsize::new(0),
            released: Arc::clone(&released),
            armed: AtomicBool::new(false),
        };
        let sent_handle = Arc::clone(&adapter.sent);
        let live = EprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

        let task = tokio::spawn(async move {
            live.sample(
                &EprofScope::Empty,
                &EprofPattern::ANY,
                Duration::from_millis(50),
            )
            .await
        });

        // Wait until the window is parked awaiting the stop_profiling
        // reply: the send must be recorded before the abort so the
        // subsequent legs are attributable to cancellation custody.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let targets: Vec<(String, String)> = sent_handle
                .lock()
                .unwrap()
                .iter()
                .map(extract_call_target)
                .collect();
            if targets.contains(&("eprof".to_owned(), "stop_profiling".to_owned())) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "sample never reached the stop_profiling leg; sent {targets:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        task.abort();

        // Release the parked replies; the tracked stop task and the
        // drop handler must issue eprof:stop exactly once.
        released.store(true, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let targets: Vec<(String, String)> = sent_handle
                .lock()
                .unwrap()
                .iter()
                .map(extract_call_target)
                .collect();
            let stops = targets
                .iter()
                .filter(|t| *t == &("eprof".to_owned(), "stop".to_owned()))
                .count();
            if stops == 1 {
                assert_eq!(
                    targets,
                    vec![
                        ("eprof".to_owned(), "start".to_owned()),
                        ("eprof".to_owned(), "start_profiling".to_owned()),
                        ("eprof".to_owned(), "log".to_owned()),
                        ("timer".to_owned(), "sleep".to_owned()),
                        ("eprof".to_owned(), "stop_profiling".to_owned()),
                        ("eprof".to_owned(), "stop".to_owned()),
                    ],
                    "cancellation during the stop reply must still issue the owed legs"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cancellation cleanup never issued eprof:stop; sent {targets:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}
