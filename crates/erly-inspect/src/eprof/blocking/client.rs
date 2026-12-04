//! `EprofClient` connection type and BIF wrappers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::deps::erly_eprof::{EprofAnalysis, EprofMode, parse};
use crate::deps::erly_erldist::HandshakeIdentity;
use crate::deps::erly_erldist::PeerInfo;
use crate::deps::erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use crate::deps::erly_rpc::{Rpc, take_badrpc_reason};
use crate::deps::erly_rpc_blocking::BlockingClient;
use crate::file::{FileError, PosixError, encode_read_file_call};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::eprof::blocking::error::EprofClientError;
use crate::eprof::blocking::wire::{
    RpcEnvelope, encode_analyze_call, encode_analyze_procs_call, encode_delete_file_call,
    encode_eprof_start_call, encode_eprof_stop_call, encode_erlang_processes_call, encode_log_call,
    encode_sleep_call, encode_start_profiling_call, encode_start_profiling_pids_call,
    encode_stop_profiling_call,
};
use crate::eprof::blocking::{EprofPattern, EprofScope, pattern_prefix_violation};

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
/// use [`EprofClient::stop_profiling_with_timeout`],
/// [`EprofClient::analyze_with_timeout`], or
/// [`EprofClient::analyze_procs_with_timeout`] instead. Those variants
/// accept an explicit `Duration` so the caller can set a deadline that
/// matches the node's module count. Set it generously: these operations
/// are a one-time per-profile bookend; timing out early is worse than
/// waiting slightly longer.
pub const ANALYZE_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Produce a per-instance temp file path for `eprof:log/1` + `file:read_file/1`.
///
/// eprof writes analysis output to this file; the client reads it back
/// after `analyze/2` completes and parses the text locally with
/// `erly_trace::eprof::parse`. The file lives in /tmp, which is writable on all
/// target platforms.
///
/// The path is per-instance and includes the sanitised peer node name
/// (e.g. `/tmp/erly_eprof_blocking_eproflivetest@localhost.log`). This
/// prevents two `EprofClient` sessions connected to different remote
/// nodes that share the same `/tmp` -- multi-node-on-one-host
/// deployments qualify -- from colliding: `eprof:log/1` overwrites the
/// file, so a racing `file:read_file/1` in another session would see
/// the other session's output.
///
/// The peer node name is known at connection construction time, which
/// favours per-peer uniqueness over a fixed name. The sanitiser
/// replaces `/` with `_`; `@` and `.` are left as-is because they are
/// filesystem-safe on all target platforms and keep the path
/// human-readable.
fn eprof_log_path(peer_name: &str, instance: u64) -> String {
    format!(
        "/tmp/erly_eprof_blocking_{}_{}_{}.log",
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

/// A live connection to a remote BEAM node for call-time profiling via
/// `eprof:start_profiling/1`, `eprof:stop_profiling/0`,
/// `eprof:analyze/2`, and `eprof:log/1`.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed eprof query surface. Generic over the control-plane adapter
/// so a single connection can be shared across BIF families or driven over a
/// custom transport (TLS, bespoke). Production code uses the default
/// [`DistConnection`] adapter via [`EprofClient::connect`].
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
/// as [`EprofClientError::AlreadyProfiling`]). The caller is
/// responsible for ensuring the correct sequence.
///
/// [`start`]: EprofClient::start
/// [`start_profiling`]: EprofClient::start_profiling
/// [`stop_profiling`]: EprofClient::stop_profiling
/// [`analyze`]: EprofClient::analyze
/// [`stop`]: EprofClient::stop
pub struct EprofClient<A: Adapter = DistConnection>(
    BlockingClient<A, EprofClientError>,
    /// Per-client report-file identity: two clients attached to the same
    /// peer must not share one `eprof:log/1` path, or a racing session's
    /// `eprof:log/1` (which opens in write mode and truncates) would
    /// replace the other session's report between analyze and collection.
    u64,
);

/// Module-global client sequence backing [`EprofClient`]'s report-file
/// identity.
static NEXT_CLIENT_INSTANCE: AtomicU64 = AtomicU64::new(1);

impl EprofClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for call-time profiling.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::blocking::connect`] and
    /// probes the peer for its `user` group pid so subsequent calls
    /// inherit a responsive group leader.
    ///
    /// The group-leader bootstrap is required for eprof. Each `rpc:call`
    /// worker sets its group leader to the `Gleader` slot of the
    /// request envelope; the synthesised default has no real process
    /// behind it. The eprof gen_server inherits that group leader and
    /// calls `io:format/2` during `analyze`, so without a real io
    /// server behind it those calls block forever waiting for an
    /// `io_reply`. Routing them through the peer's `user` process (the
    /// same io server `erpc:call` lands on) avoids the hang.
    ///
    /// If `erlang:whereis(user)` returns `undefined` (an embedded BEAM
    /// without the standard io stack) the bootstrap is skipped and the
    /// eprof gen_server may hang on `io:format/2` calls.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, EprofClientError> {
        let mut inner = BlockingClient::connect(local, peer, cookie, options)?;
        // BlockingClient defaults to 5s; eprof's default is also 5s so no override
        // is needed. Bootstrap the default group leader before any profiling RPC.
        bootstrap_default_gleader(&mut inner)?;
        Ok(Self(
            inner,
            NEXT_CLIENT_INSTANCE.fetch_add(1, Ordering::Relaxed),
        ))
    }
}

impl<A: Adapter> EprofClient<A> {
    /// Build an `EprofClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses [`EprofClient::connect`] when the caller already
    /// holds an authenticated `(adapter, rpc, peer_info)` triple: chain
    /// several client constructors on a single connection without
    /// re-running EPMD lookup + dist handshake.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(
            BlockingClient::with_adapter(adapter, rpc, peer_info),
            NEXT_CLIENT_INSTANCE.fetch_add(1, Ordering::Relaxed),
        )
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`EprofClientError::RpcTimeout`]).
    /// Defaults to `DEFAULT_RPC_TIMEOUT` (5s).
    ///
    /// Note: `stop_profiling`, `analyze`, and `analyze_procs` always use
    /// [`ANALYZE_RPC_TIMEOUT`] (30s) regardless of this setting. To override
    /// the deadline for those calls, use the `_with_timeout` variants:
    /// [`stop_profiling_with_timeout`], [`analyze_with_timeout`],
    /// [`analyze_procs_with_timeout`].
    ///
    /// [`stop_profiling_with_timeout`]: EprofClient::stop_profiling_with_timeout
    /// [`analyze_with_timeout`]: EprofClient::analyze_with_timeout
    /// [`analyze_procs_with_timeout`]: EprofClient::analyze_procs_with_timeout
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment. Applies to every subsequent query on this client,
    /// except `stop_profiling`, `analyze`, and `analyze_procs` which always
    /// use [`ANALYZE_RPC_TIMEOUT`]. Use the `_with_timeout` variants to
    /// control those calls individually.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.0.peer()
    }

    /// Explicit close. Equivalent to letting `EprofClient` drop;
    /// surfaced for symmetry with `erly_dist::blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    /// Per-instance temp file path for `eprof:log/1` and `file:read_file/1`.
    ///
    /// Derived from the sanitised peer node name plus this process's OS
    /// pid and the client's instance sequence, so two `EprofClient`
    /// sessions attached to the same peer -- in one process or in two
    /// processes sharing a host -- write to distinct files. See
    /// module-level `eprof_log_path`.
    fn log_path(&self) -> String {
        eprof_log_path(self.0.peer().name.as_str(), self.1)
    }

    /// Round-trip a zero-side-effect RPC (`erlang:node/0`) to verify the
    /// peer is reachable and the dist control plane is alive.
    ///
    /// Useful as a no-op liveness check for callers that need to confirm
    /// the peer is up without starting eprof.
    ///
    /// Returns the peer's `node()` atom on success.
    pub fn probe(&mut self) -> Result<Atom, EprofClientError> {
        let env = RpcEnvelope {
            module: Atom::known("erlang"),
            function: Atom::known("node"),
            args: Term::Nil,
            label: "erlang:node/0",
        };
        let mut reply = self.0.run_rpc(env)?;
        if let Some(reason) = take_badrpc_reason(&mut reply) {
            return Err(EprofClientError::BadRpc {
                call: "erlang:node/0",
                reason: Box::new(reason),
            });
        }
        match &reply {
            Term::Atom(a) => Ok(a.clone()),
            _ => Err(EprofClientError::UnexpectedReply {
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
    /// Optional before `start_profiling`; `start_profiling` calls this
    /// implicitly (mirroring OTP's `start_internal()` in
    /// `eprof:start_profiling/3`). Call it explicitly before `log` if
    /// the log path must be set before any profiling call. This call
    /// starts the singleton server when it is absent, so it mutates
    /// peer state; use [`probe`] for a liveness check that starts
    /// nothing. Returns `Ok(())` when the server started or was
    /// already running.
    ///
    /// OTP returns `{ok, Pid}` on fresh start or
    /// `{error, {already_started, Pid}}` when already running. Both
    /// indicate the server is available.
    ///
    /// Reference: `eprof.erl` `start/0` (line 92).
    ///
    /// [`probe`]: EprofClient::probe
    pub fn start(&mut self) -> Result<(), EprofClientError> {
        let reply = self.0.run_rpc(encode_eprof_start_call())?;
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
    /// Reference: `eprof.erl` `log/1` (line 323).
    pub fn log(&mut self) -> Result<(), EprofClientError> {
        let path = self.log_path();
        let reply = self.0.run_rpc(encode_log_call(&path))?;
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
    /// as success, so `start_profiling` is self-healing; callers do not need
    /// a separate `start()` call.
    ///
    /// Returns `Ok(())` when profiling started (`profiling` atom).
    /// Returns [`EprofClientError::AlreadyProfiling`] when the gen_server is
    /// already running a profiling session.
    /// Returns [`EprofClientError::SetProcessTraceFailed`] when
    /// `erlang:trace/3` could not be set on a pid in the rootset.
    ///
    /// Reference: `eprof.erl` `start_profiling/3` (line 375),
    /// `start_internal/0` (line 798).
    pub fn start_profiling(
        &mut self,
        scope: &EprofScope,
        pattern: &EprofPattern,
    ) -> Result<(), EprofClientError> {
        // Refuse a pattern OTP would reject inside the eprof server after
        // it changed tracing state; nothing is sent.
        if let Some(reason) = pattern_prefix_violation(pattern) {
            return Err(EprofClientError::InvalidPattern(reason));
        }
        // OTP's start_profiling/3 calls start_internal() before the gen_server
        // call (eprof.erl:375-377).  start_internal() treats already_started as
        // success (eprof.erl:798-803), making the public API self-healing.
        let start_reply = self.0.run_rpc(encode_eprof_start_call())?;
        extract_start_reply(start_reply)?;
        self.start_profiling_inner(scope, pattern)
    }

    /// Issue the `eprof:start_profiling/2` RPC (and the preceding
    /// `erlang:processes/0` for `AllProcesses`). Does not call
    /// `eprof:start/0` first; callers that require the server to be
    /// running are responsible for that (either via an explicit `start()`
    /// call or through the public `start_profiling()` wrapper above).
    fn start_profiling_inner(
        &mut self,
        scope: &EprofScope,
        pattern: &EprofPattern,
    ) -> Result<(), EprofClientError> {
        // The scope is resolved before encoding: `start_profiling/2`
        // takes a concrete rootset list, so `AllProcesses` expands to a
        // pid list via an `erlang:processes/0` round-trip first.
        let env = match scope {
            EprofScope::AllProcesses => {
                let proc_reply = self.0.run_rpc(encode_erlang_processes_call())?;
                let pids = extract_processes_reply(proc_reply)?;
                encode_start_profiling_pids_call(&pids, pattern)
            }
            EprofScope::Pids(pids) => encode_start_profiling_pids_call(pids, pattern),
            EprofScope::Empty => encode_start_profiling_call(&[], pattern),
            EprofScope::Named(names) => encode_start_profiling_call(names, pattern),
        };
        let reply = self.0.run_rpc(env)?;
        extract_profiling_reply(reply)
    }

    /// Stop call-time tracing via `eprof:stop_profiling/0`.
    ///
    /// Returns `Ok(())` for both `profiling_stopped` and
    /// `profiling_already_stopped`. Both indicate tracing is no longer
    /// active; the already-stopped case is not treated as an error because
    /// `stop_profiling` is always called in `sample`'s cleanup step
    /// regardless of prior state.
    ///
    /// Reference: `eprof.erl` `stop_profiling/0` (line 379).
    pub fn stop_profiling(&mut self) -> Result<(), EprofClientError> {
        // stop_profiling triggers eprof's collect_bpd which queries
        // trace_info for every MFA in every loaded module. Use the longer
        // ANALYZE_RPC_TIMEOUT, not DEFAULT_RPC_TIMEOUT.
        let reply = self
            .0
            .run_rpc_with_timeout(encode_stop_profiling_call(), ANALYZE_RPC_TIMEOUT)?;
        extract_stop_profiling_reply(reply)
    }

    /// Collect call-time data via `eprof:analyze(total, [])`, read the
    /// resulting file, and parse it into an `EprofAnalysis`.
    ///
    /// Must be called after `stop_profiling` and `log`. The analysis is
    /// written to the per-instance temp file (see `log_path`) by eprof and
    /// retrieved via `file:read_file/1`. Returns `NothingToAnalyze` when
    /// eprof reports no data (no traced function was called).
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
    pub fn analyze(&mut self) -> Result<EprofAnalysis, EprofClientError> {
        self.analyze_inner(EprofMode::Total, ANALYZE_RPC_TIMEOUT)
    }

    /// Collect per-process call-time data via `eprof:analyze(procs, [])`,
    /// read the resulting file, and parse it into an `EprofAnalysis`.
    ///
    /// Mirrors [`analyze`] but requests procs mode instead of total.
    /// The returned analysis has `mode() == EprofMode::Procs` and one
    /// `EprofProcess` entry per traced pid (rather than a single
    /// aggregate block from total mode).
    ///
    /// Must be called after `stop_profiling` and `log`. Returns
    /// `NothingToAnalyze` when eprof reports no data. The temp file is
    /// deleted by a best-effort `file:delete/1` RPC sent after the read
    /// attempt (see [`analyze`]).
    ///
    /// [`analyze`]: EprofClient::analyze
    ///
    /// Reference: `eprof.erl` `analyze/2` (line 145).
    pub fn analyze_procs(&mut self) -> Result<EprofAnalysis, EprofClientError> {
        self.analyze_inner(EprofMode::Procs, ANALYZE_RPC_TIMEOUT)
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
    /// [`stop_profiling`]: EprofClient::stop_profiling
    pub fn stop_profiling_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<(), EprofClientError> {
        let reply = self
            .0
            .run_rpc_with_timeout(encode_stop_profiling_call(), timeout)?;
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
    /// [`analyze`]: EprofClient::analyze
    /// [`stop_profiling_with_timeout`]: EprofClient::stop_profiling_with_timeout
    pub fn analyze_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofClientError> {
        self.analyze_inner(EprofMode::Total, timeout)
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
    /// [`analyze_procs`]: EprofClient::analyze_procs
    /// [`analyze_with_timeout`]: EprofClient::analyze_with_timeout
    pub fn analyze_procs_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofClientError> {
        self.analyze_inner(EprofMode::Procs, timeout)
    }

    /// Stop the eprof gen_server via `eprof:stop/0`.
    ///
    /// Returns `Ok(())` when the server acknowledged the stop
    /// (`stopped` atom). After this call the server is no longer
    /// running. [`start_profiling`] restarts the singleton itself (it
    /// issues `eprof:start/0` first, mirroring OTP's `start_internal()`
    /// in `eprof:start_profiling/3`), so an explicit [`start`] is not
    /// required before the next profile; use [`probe`] for a liveness
    /// check that does not start the profiler.
    ///
    /// Reference: `eprof.erl` `stop/0` (line 97).
    ///
    /// [`start`]: EprofClient::start
    /// [`start_profiling`]: EprofClient::start_profiling
    /// [`probe`]: EprofClient::probe
    pub fn stop(&mut self) -> Result<(), EprofClientError> {
        let reply = self.0.run_rpc(encode_eprof_stop_call())?;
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
    /// 3. `eprof:log(log_path())`                 - open the additional report file.  - enable call-time tracing.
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
    /// [`EprofClientError::InvalidWindow`] without sending any RPC.
    ///
    /// `stop_profiling` is attempted if `start_profiling` succeeded, and
    /// its receipt gates the analysis: only `profiling_stopped` confirms
    /// this sample's collection, so a report left by another operator
    /// (whose profile ended first) surfaces as an error instead of being
    /// returned as this sample's result. `eprof:stop/0` is attempted after
    /// any post-step-1 failure so the gen_server does not leak if
    /// `eprof:log`, `start_profiling`, or the sleep step fails, and its
    /// acknowledgement is checked: a failed analysis result outranks the
    /// stop error, while a successful analysis surfaces an unacknowledged
    /// stop. `already_started` is treated as Ok, so subsequent sessions
    /// are idempotent even if a previous one left the gen_server running:
    /// the idle leftover accepts a fresh profile and the teardown then
    /// runs. A singleton that refuses a new profile
    /// ([`EprofClientError::AlreadyProfiling`]) belongs to another
    /// operator's active session, so its server and output handle are left
    /// untouched. The first failure is returned; cleanup errors are
    /// dropped.
    ///
    /// [`stop_profiling_with_timeout`]: EprofClient::stop_profiling_with_timeout
    pub fn sample(
        &mut self,
        scope: &EprofScope,
        pattern: &EprofPattern,
        duration: Duration,
    ) -> Result<EprofAnalysis, EprofClientError> {
        if duration.is_zero() {
            return Err(EprofClientError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }
        // Refuse a pattern OTP would reject inside the eprof server after
        // it changed tracing state; nothing is sent.
        if let Some(reason) = pattern_prefix_violation(pattern) {
            return Err(EprofClientError::InvalidPattern(reason));
        }

        // Step 1: ensure gen_server is running. The disposition decides
        // teardown custody: a server this call created is always this
        // sample's to stop; a pre-existing singleton is only torn down if
        // this sample acquires the profile (step 3 succeeds).
        let custody = self
            .0
            .run_rpc(encode_eprof_start_call())?
            .pipe(extract_start_reply)?;

        // Steps 2-8 run inside a helper so `sample` can issue eprof:stop
        // unconditionally after it returns.
        let (profiling_acquired, analysis_result) =
            self.sample_after_eprof_start(scope, pattern, duration);

        // Step 9: stop gen_server -- only when this sample owns the
        // session. An `already_profiling` refusal means the running
        // singleton is another session's: `eprof:stop/0` would tear that
        // session down and close its output handle (eprof.erl handle_call
        // `stop` -> `{stop, normal, stopped, S}`, terminate closes `fd`).
        //
        // Process tracing was already stopped in step 5 (`stop_profiling`)
        // and the temp report was already collected/deleted; the terminal
        // stop's acknowledgement is checked: a teardown hiccup after a
        // successful analysis surfaces as an unacknowledged stop, since
        // the gen_server may still be running with tracing state on the
        // peer.
        if custody == StartCustody::Created || profiling_acquired {
            let stop_result = self
                .0
                .run_rpc(encode_eprof_stop_call())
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
    /// Returns whether this sample acquired the profile (step 3
    /// `start_profiling` succeeded) alongside the step outcome, so the
    /// caller can decide whether the session is its to tear down.
    ///
    /// Extracted so `sample` can call `eprof:stop` after this helper
    /// returns, regardless of outcome, without a nested closure borrowing
    /// `self` mutably twice.
    // erly-no-badrpc-check: the first match is on Result<Term,_>; is_badrpc is
    // called inside the Ok(reply) arm before any term-level match -- ordering correct.
    fn sample_after_eprof_start(
        &mut self,
        scope: &EprofScope,
        pattern: &EprofPattern,
        duration: Duration,
    ) -> (bool, Result<EprofAnalysis, EprofClientError>) {
        // Step 2: acquire the profile BEFORE touching the singleton's
        // output binding. A refusal here (typically
        // `{error, already_profiling}`) means the running singleton is not
        // ours to proceed against; `eprof:log/1` would have replaced its
        // report sink (open in write mode truncates) without custody.
        let profiling_acquired = match self.start_profiling_inner(scope, pattern) {
            Ok(()) => true,
            // A refusal (typically `{error, already_profiling}`) means the
            // running singleton is not ours to proceed against.
            Err(e) => return (false, Err(e)),
        };

        // Step 3: redirect output to this client's per-instance temp file.
        // eprof formats each analysis to this file in addition to the
        // group leader, so it only has to precede the analysis step.
        let path = self.log_path();
        let log_opened = match self
            .0
            .run_rpc(encode_log_call(&path))
            .and_then(extract_log_reply)
        {
            Ok(()) => true,
            Err(e) => {
                // This sample acquired the profile (step 2), so the process
                // trace flags are its to clean up: best-effort stop_profiling
                // before returning the log error, so a failed output redirect
                // does not leave tracing enabled on the peer.
                let _ = self
                    .0
                    .run_rpc_with_timeout(encode_stop_profiling_call(), ANALYZE_RPC_TIMEOUT);
                return (true, Err(e));
            }
        };

        // Step 4: sleep remotely for the measurement window. The sleep leg
        // needs a deadline that covers the window itself; pass it per-call.
        let duration_ms = duration_to_ms(duration);
        let sleep_result = self.0.run_rpc_with_timeout(
            encode_sleep_call(duration_ms),
            sample_sleep_timeout(duration),
        );

        // Step 5: stop profiling -- always attempted so tracing is removed,
        // and its receipt gates the analysis: only `profiling_stopped`
        // confirms this sample's collection (see
        // `extract_sample_collection_receipt`). ANALYZE_RPC_TIMEOUT matches
        // the fine-grained stop_profiling method.
        let stop_prof_result = self
            .0
            .run_rpc_with_timeout(encode_stop_profiling_call(), ANALYZE_RPC_TIMEOUT)
            .and_then(|reply| extract_sample_collection_receipt(reply, "eprof:stop_profiling/0"));

        // Propagate sleep error (transport or badrpc) after stop_profiling attempt.
        let sleep_ok = match sleep_result {
            Ok(mut sleep_reply) => {
                if let Some(reason) = take_badrpc_reason(&mut sleep_reply) {
                    Err(EprofClientError::BadRpc {
                        call: "timer:sleep/1",
                        reason: Box::new(reason),
                    })
                } else if matches!(&sleep_reply, Term::Atom(a) if a.as_str() == "ok") {
                    Ok(())
                } else {
                    // OTP `timer:sleep/1` returns the atom `ok` when the
                    // window elapses (`timer.erl` `sleep/1`); any other
                    // delivered reply is not a window acknowledgement.
                    Err(EprofClientError::UnexpectedReply {
                        call: "timer:sleep/1",
                        term: Box::new(sleep_reply),
                    })
                }
            }
            Err(e) => Err(e),
        };

        // Step 6+7+8: analyze, read file, parse -- only if the sleep
        // succeeded and this sample holds a collection receipt. On
        // NothingToAnalyze the report file never received content; the
        // error-path delete below removes the empty file.
        let result = match sleep_ok {
            Err(e) => Err(e),
            Ok(()) => match stop_prof_result {
                Ok(()) => self.analyze_inner(EprofMode::Total, ANALYZE_RPC_TIMEOUT),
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
            let _ = self.0.run_rpc(encode_delete_file_call(&path));
        }
        (profiling_acquired, result)
    }

    // -------------------------------------------------------------------------
    // Internal helpers
    // -------------------------------------------------------------------------

    /// Issue the `eprof:analyze/2` RPC for `mode`, check the
    /// acknowledgement, then retrieve and parse the report.
    ///
    /// Shared by the public `analyze*` methods and the `sample` helper;
    /// does not call stop/0.
    ///
    /// `timeout` covers only the analysis round-trip. The analysis
    /// formats the per-MFA `Bpd` table collected by stop_profiling and
    /// writes the report to the log file, so it scales with the peer's
    /// module count; callers on large nodes pass a generous timeout.
    fn analyze_inner(
        &mut self,
        mode: EprofMode,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofClientError> {
        let env = match mode {
            EprofMode::Total => encode_analyze_call(),
            EprofMode::Procs => encode_analyze_procs_call(),
        };
        let reply = self.0.run_rpc_with_timeout(env, timeout)?;
        if !extract_analyze_reply(reply)? {
            return Err(EprofClientError::NothingToAnalyze);
        }
        self.read_and_parse_log(mode)
    }

    /// Retrieve the per-instance temp log file and parse it.
    ///
    /// `file:delete` is sent unconditionally so the temp file does not
    /// leak on the remote even when the read RPC fails.
    fn read_and_parse_log(
        &mut self,
        expected_mode: EprofMode,
    ) -> Result<EprofAnalysis, EprofClientError> {
        let path = self.log_path();
        let read_result = self.0.run_rpc(encode_read_file_call(&path));

        // Best-effort cleanup: delete the temp file regardless of read outcome.
        let _ = self.0.run_rpc(encode_delete_file_call(&path));

        let bytes = crate::file::parse_read_file_reply(read_result?, None)
            .map_err(EprofClientError::FileRead)?;
        let text = String::from_utf8(bytes).map_err(|_| EprofClientError::FileReadUtf8)?;

        let analysis = parse(&text).map_err(|source| EprofClientError::Decode {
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
            return Err(EprofClientError::UnexpectedReply {
                call: "eprof:analyze/2",
                term: Box::new(Term::Atom(Atom::known(got))),
            });
        }
        Ok(analysis)
    }
}

// ---------------------------------------------------------------------------
// Connect-time gleader bootstrap
// ---------------------------------------------------------------------------

/// Run `erlang:whereis(user)` on the just-connected peer and, if it returns
/// a pid, install that pid as the [`BlockingClient`]'s default group leader.
///
/// Called once during `EprofClient::connect`: eprof's gen_server inherits the
/// rex worker's group leader, which is the `Gleader` slot of our `rpc:call`
/// envelope. With the synthesised `self_pid` default there is no real io
/// server behind it; subsequent `io:format` calls in the gen_server block
/// forever. Setting the peer-side `user` pid here avoids that hang.
fn bootstrap_default_gleader<A: Adapter>(
    inner: &mut BlockingClient<A, EprofClientError>,
) -> Result<(), EprofClientError> {
    const WHEREIS_LABEL: &str = "erlang:whereis(user)";
    let mut reply = inner.run_rpc(RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("whereis"),
        args: Term::List {
            elements: vec![Term::Atom(Atom::known("user"))],
            tail: Box::new(Term::Nil),
        },
        label: WHEREIS_LABEL,
    })?;
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofClientError::BadRpc {
            call: WHEREIS_LABEL,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Pid(p) => inner.set_default_gleader(Some(p.clone())),
        // Atom `undefined` is the legitimate "user is not registered" reply on
        // stripped-down BEAMs. Leave the default unset; the self_pid fallback
        // applies and the caller accepts the documented hang risk.
        Term::Atom(a) if a.as_str() == "undefined" => {}
        _ => {
            return Err(EprofClientError::UnexpectedReply {
                call: WHEREIS_LABEL,
                term: Box::new(reply),
            });
        }
    }
    Ok(())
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

/// Decode an `eprof:start/0` reply.
fn extract_start_reply(mut reply: Term) -> Result<StartCustody, EprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofClientError::BadRpc {
            call: "eprof:start/0",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Tuple(fields) if fields.len() == 2 => {
            match &fields[0] {
                // gen_server start acknowledges with the new pid
                // (`gen.erl` start contract).
                Term::Atom(a) if a.as_str() == "ok" => {
                    if matches!(&fields[1], Term::Pid(_)) {
                        return Ok(StartCustody::Created);
                    }
                }
                Term::Atom(a) if a.as_str() == "error" => {
                    // {error, {already_started, Pid}} is a success path;
                    // the inner pair carries the registered pid.
                    if let Term::Tuple(inner) = &fields[1]
                        && inner.len() == 2
                        && matches!(&inner[0], Term::Atom(reason) if reason.as_str() == "already_started")
                        && matches!(&inner[1], Term::Pid(_))
                    {
                        return Ok(StartCustody::AlreadyRunning);
                    }
                    // Any other error tuple is unexpected.
                }
                _ => {}
            }
        }
        _ => {}
    }
    Err(EprofClientError::UnexpectedReply {
        call: "eprof:start/0",
        term: Box::new(reply),
    })
}

/// Decode an `eprof:stop/0` reply.
///
/// OTP returns the atom `stopped`.
fn extract_stopped_reply(mut reply: Term) -> Result<(), EprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofClientError::BadRpc {
            call: "eprof:stop/0",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "stopped" => Ok(()),
        _ => Err(EprofClientError::UnexpectedReply {
            call: "eprof:stop/0",
            term: Box::new(reply),
        }),
    }
}

/// Decode an `eprof:log/1` reply.
///
/// OTP returns `ok` on success.  On failure it relays whatever
/// `file:open/2` returned (eprof.erl:496-506): `{error, Reason}` where
/// `Reason :: posix() | badarg | system_limit`.
///
/// Posix errors are surfaced as `EprofClientError::FileRead` so callers
/// can match on typed variants -- consistent with how `read_and_parse_log`
/// handles `file:read_file/1` failures on the same path.
fn extract_log_reply(mut reply: Term) -> Result<(), EprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofClientError::BadRpc {
            call: "eprof:log/1",
            reason: Box::new(reason),
        });
    }
    match reply {
        Term::Atom(ref a) if a.as_str() == "ok" => Ok(()),
        // {error, Reason} -- eprof.erl:504-505: `{reply, Error, S}`
        // where Error is whatever file:open/2 returned.
        Term::Tuple(ref elems)
            if elems.len() == 2
                && matches!(&elems[0], Term::Atom(a) if a.as_str() == "error")
                && matches!(&elems[1], Term::Atom(_)) =>
        {
            let reason = match &elems[1] {
                Term::Atom(a) => a.as_str(),
                _ => unreachable!(),
            };
            Err(EprofClientError::FileRead(file_open_error_reason(
                "eprof:log/1",
                reason,
            )))
        }
        _ => Err(EprofClientError::UnexpectedReply {
            call: "eprof:log/1",
            term: Box::new(reply),
        }),
    }
}

fn file_open_error_reason(call: &'static str, reason: &str) -> FileError {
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
///
/// OTP returns a proper list of pids. An empty list is valid (unlikely
/// on a live node but not an error).
fn extract_processes_reply(mut reply: Term) -> Result<Vec<Pid>, EprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofClientError::BadRpc {
            call: "erlang:processes/0",
            reason: Box::new(reason),
        });
    }
    match &mut reply {
        Term::Nil => Ok(vec![]),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(EprofClientError::UnexpectedReply {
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
                        return Err(EprofClientError::UnexpectedReply {
                            call: "erlang:processes/0",
                            term: Box::new(el),
                        });
                    }
                }
            }
            Ok(pids)
        }
        _ => Err(EprofClientError::UnexpectedReply {
            call: "erlang:processes/0",
            term: Box::new(reply),
        }),
    }
}

/// Decode an `eprof:start_profiling/2` reply.
///
/// OTP returns the atom `profiling` on success.  On failure it returns one
/// of two distinct error tuples (eprof.erl:424-425, 449-451, 470-474):
///
/// - `{error, already_profiling}` -- a session is already active.
/// - `{error, {set_process_trace_failed, FailedPid}}` -- `erlang:trace/3`
///   failed for a pid in the rootset (the pid exited before the sweep).
///
/// These are surfaced as typed variants so callers can distinguish a
/// retriable condition (`AlreadyProfiling`) from a root-set staleness hint
/// (`SetProcessTraceFailed`).
fn extract_profiling_reply(mut reply: Term) -> Result<(), EprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofClientError::BadRpc {
            call: "eprof:start_profiling/2",
            reason: Box::new(reason),
        });
    }
    match reply {
        Term::Atom(ref a) if a.as_str() == "profiling" => Ok(()),
        // {error, already_profiling} -- eprof.erl:424-425
        Term::Tuple(ref elems)
            if elems.len() == 2
                && matches!(&elems[0], Term::Atom(a) if a.as_str() == "error")
                && matches!(&elems[1], Term::Atom(a) if a.as_str() == "already_profiling") =>
        {
            Err(EprofClientError::AlreadyProfiling)
        }
        // {error, {set_process_trace_failed, Pid}} -- eprof.erl:449-451, 470-474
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
            Err(EprofClientError::SetProcessTraceFailed { failed_pid })
        }
        _ => Err(EprofClientError::UnexpectedReply {
            call: "eprof:start_profiling/2",
            term: Box::new(reply),
        }),
    }
}

/// Decode an `eprof:stop_profiling/0` reply.
///
/// Both `profiling_stopped` and `profiling_already_stopped` are
/// treated as success: tracing is not active in either case.
fn extract_stop_profiling_reply(mut reply: Term) -> Result<(), EprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofClientError::BadRpc {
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
        _ => Err(EprofClientError::UnexpectedReply {
            call: "eprof:stop_profiling/0",
            term: Box::new(reply),
        }),
    }
}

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
) -> Result<(), EprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofClientError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "profiling_stopped" => Ok(()),
        _ => Err(EprofClientError::UnexpectedReply {
            call,
            term: Box::new(reply),
        }),
    }
}

/// Decode an `eprof:analyze/2` reply.
///
/// Returns `true` when the reply was `ok` (data written to file),
/// `false` when `nothing_to_analyze`.
fn extract_analyze_reply(mut reply: Term) -> Result<bool, EprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(EprofClientError::BadRpc {
            call: "eprof:analyze/2",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(true),
        Term::Atom(a) if a.as_str() == "nothing_to_analyze" => Ok(false),
        _ => Err(EprofClientError::UnexpectedReply {
            call: "eprof:analyze/2",
            term: Box::new(reply),
        }),
    }
}

// ---------------------------------------------------------------------------
// Timing helpers (pub for _internals)
// ---------------------------------------------------------------------------

/// Compute the per-call timeout for the `timer:sleep/1` leg of `sample`.
///
/// The remote blocks for `duration`; the deadline must include it on top
/// of the base envelope budget, otherwise any window above 5s would always
/// trip `RpcTimeout`. Saturates at `Duration::MAX` rather than panicking
/// on overflow: a pathological caller passing a near-`Duration::MAX`
/// window still gets a sensible deadline back instead of a panic.
use crate::eprof::blocking::_internals::{duration_to_ms, sample_sleep_timeout};

/// Trait extension for chaining a closure over a value inline.
///
/// Used to keep the `sample` method readable while still chaining
/// reply extraction into a `?` expression. This is a crate-local
/// helper; no external visibility.
trait Pipe: Sized {
    fn pipe<F, T>(self, f: F) -> T
    where
        F: FnOnce(Self) -> T;
}

impl Pipe for Term {
    fn pipe<F, T>(self, f: F) -> T
    where
        F: FnOnce(Self) -> T,
    {
        f(self)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use crate::deps::erly_erldist::PeerInfo;
    use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
    use erly_symbols::NodeName;

    use super::*;

    /// Two instances with different peer names produce distinct log paths.
    #[test]
    fn log_path_differs_across_peer_names() {
        let make_live = |peer_name: &str| {
            let peer_info = PeerInfo {
                name: NodeName::parse(peer_name).expect("valid node name"),
                creation: 1,
            };
            let (adapter, _sent) = MockAdapter::new(vec![]);
            EprofClient::with_adapter(adapter, mock_rpc(), peer_info)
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

    /// `sanitize_for_path` maps the common node-name characters.
    #[test]
    fn sanitize_for_path_handles_node_name_characters() {
        // `@` and `.` are left as-is; they are filesystem-safe.
        assert_eq!(
            sanitize_for_path("mynode@myhost.example.com"),
            "mynode@myhost.example.com"
        );
        // `/` is replaced with `_`.
        assert_eq!(sanitize_for_path("a/b"), "a_b");
        // `:` is replaced with `_`.
        assert_eq!(sanitize_for_path("a:b"), "a_b");
        // Whitespace is replaced with `_`.
        assert_eq!(sanitize_for_path("a b\tc"), "a_b_c");
    }

    /// `sample_sleep_timeout` saturates instead of panicking on overflow.
    ///
    /// `DEFAULT_RPC_TIMEOUT + Duration::MAX` would overflow with the
    /// previous `+` form; `saturating_add` clamps the result to
    /// `Duration::MAX` so a pathological caller still gets a deadline
    /// back.
    #[test]
    fn sample_sleep_timeout_saturates_on_overflow() {
        use std::time::Duration;
        let result = sample_sleep_timeout(Duration::MAX);
        assert_eq!(result, Duration::MAX);
    }

    /// The log path for the canonical mock peer is stable and human-readable.
    #[test]
    fn log_path_for_mock_peer_is_stable() {
        let (adapter, _sent) = MockAdapter::new(vec![]);
        let live = EprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        // mock_peer_info() is "target@127.0.0.1"; the per-client instance
        // sequence suffix keeps concurrent same-peer sessions apart.
        let path = live.log_path();
        assert!(
            path.starts_with("/tmp/erly_eprof_blocking_target@127.0.0.1_")
                && path.ends_with(".log"),
            "unexpected log path format: {path}"
        );
        // The path is stable across calls on one client (log writes it and
        // the collector reads the same name back).
        assert_eq!(live.log_path(), path);
    }

    /// Two clients attached to the same peer get distinct report files: a
    /// racing session's `eprof:log/1` opens in write mode and would
    /// truncate the other session's report between analyze and collection.
    #[test]
    fn log_paths_differ_across_instances_on_the_same_peer() {
        let make_live = || {
            let (adapter, _sent) = MockAdapter::new(vec![]);
            EprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
        };
        let live_a = make_live();
        let live_b = make_live();
        assert_ne!(live_a.log_path(), live_b.log_path());
    }
}
