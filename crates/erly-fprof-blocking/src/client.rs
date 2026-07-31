//! `FprofClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_erldist::HandshakeIdentity;
use erly_erldist::PeerInfo;
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_etf::Term;
use erly_rpc::{Rpc, take_badrpc_reason};
use erly_rpc_blocking::BlockingClient;
use erly_symbols::{Atom, NodeName, Pid};

use crate::error::{FprofClientError, FprofServerIdentity};
use crate::procs::FprofProcs;
use crate::wire::{
    RpcEnvelope, encode_profile0_call, encode_profile1_call, encode_sleep_call, encode_start_call,
    encode_stop_call, encode_trace_start_call, encode_trace_stop_call,
};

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
/// Wider than the canonical [`erly_rpc_blocking::DEFAULT_RPC_TIMEOUT`]
/// (5s); named distinctly so the canonical symbol is not shadowed.
///
/// For `sample(filename, procs, duration)` the per-call sleep deadline is
/// `FPROF_RPC_TIMEOUT + duration`.
pub const FPROF_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Outcome of [`FprofClient::start`] (and the tokio sibling).
///
/// `fprof:start/0` (`fprof.erl` lines 1457-1484) returns `{ok, Pid}`
/// when it spawns and registers a fresh server, or
/// `{error, {already_started, Pid}}` when a server is already registered
/// under `?FPROF_SERVER`. Both carry the live server pid and both mean
/// the server is available afterwards; this enum records which arm OTP
/// returned so a caller can distinguish a fresh start from an idempotent
/// no-op without treating the latter as an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofStartOutcome {
    /// The server was freshly spawned and registered (`{ok, Pid}`).
    /// Carries the new server pid.
    Started(Box<Pid>),
    /// A server was already registered; `start/0` was a no-op
    /// (`{error, {already_started, Pid}}`). Carries the existing
    /// server pid.
    AlreadyStarted(Box<Pid>),
}

impl FprofStartOutcome {
    /// The live fprof server pid, regardless of which arm fired.
    pub fn pid(&self) -> &Pid {
        match self {
            FprofStartOutcome::Started(pid) | FprofStartOutcome::AlreadyStarted(pid) => pid,
        }
    }

    /// Whether this outcome is the fresh-start arm (`{ok, Pid}`).
    pub fn is_started(&self) -> bool {
        matches!(self, FprofStartOutcome::Started(_))
    }
}

/// A live connection to a remote BEAM node for function-call profiling
/// via `fprof:trace/1` (start/stop) and `fprof:profile/0,1`.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed fprof query surface. Generic over the control-plane adapter
/// so tests can substitute a recording mock; production code uses the default
/// [`DistConnection`] adapter via [`FprofClient::connect`].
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
/// The trace file remains on the remote node's filesystem. Retrieval is
/// the operator's concern (NFS, scp, etc.); this client does not
/// transfer file contents.
///
/// The typical session via the [`sample`](FprofClient::sample) sugar:
///
/// ```text
/// trace_start(filename, procs) -> sleep(duration) -> trace_stop() -> profile(filename)
/// ```
///
/// Fine-grained access is also available for multi-step profiling passes.
///
/// [`trace_start`]: FprofClient::trace_start
/// [`trace_stop`]: FprofClient::trace_stop
/// [`profile`]: FprofClient::profile
pub struct FprofClient<A: Adapter = DistConnection>(BlockingClient<A, FprofClientError>);

impl FprofClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for function-call profiling.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], then probes the peer for its
    /// `user` group-leader pid and installs it as the default group
    /// leader for subsequent RPCs. fprof's `profile/0,1` writes progress
    /// output to the calling process's `group_leader()`; the synthesised
    /// caller pid the RPC state machine uses by default has no real
    /// process behind it, so that output would block forever waiting for
    /// an `io_reply`. Routing the group leader to the peer-side `user`
    /// server gives fprof a responsive io target, matching what
    /// `erpc:call` gets for free.
    ///
    /// If `whereis(user)` returns the atom `undefined` (an embedded BEAM
    /// without the standard io stack) the default is left unset and the
    /// behaviour above applies; provide a real io server in that
    /// environment.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, FprofClientError> {
        let mut inner = BlockingClient::connect(local, peer, cookie, options)?;
        // BlockingClient defaults to 5s; override to fprof's 30s budget before the
        // gleader bootstrap (which issues an RPC under this deadline).
        inner.set_rpc_timeout(FPROF_RPC_TIMEOUT);
        // Bootstrap the default group leader: fprof's profile/analyse produce
        // IO that must reach the peer-side `user` server; without this they
        // block on a dead synthesised pid.
        bootstrap_default_gleader(&mut inner)?;
        Ok(Self(inner))
    }
}

impl<A: Adapter> FprofClient<A> {
    /// Build a `FprofClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses [`FprofClient::connect`] when the caller already holds
    /// an authenticated `(adapter, rpc, peer_info)` triple: chain
    /// several client constructors on a single connection without
    /// re-running EPMD lookup + dist handshake. Also the entry point
    /// tests use to drive the lifecycle through a recording
    /// `erly_otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        let mut inner = BlockingClient::with_adapter(adapter, rpc, peer_info);
        inner.set_rpc_timeout(FPROF_RPC_TIMEOUT);
        Self(inner)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`FprofClientError::RpcTimeout`]).
    /// Defaults to [`FPROF_RPC_TIMEOUT`] (30s).
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.0.peer()
    }

    /// Explicit close. Equivalent to letting `FprofClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    /// Round-trip a zero-side-effect RPC (`erlang:node/0`) to verify the
    /// peer is reachable and the dist control plane is alive.
    ///
    /// Useful as a no-op liveness check before starting fprof, or to
    /// confirm a connection is still up between profiling passes.
    ///
    /// Returns the peer's `node()` atom on success.
    pub fn probe(&mut self) -> Result<Atom, FprofClientError> {
        let env = RpcEnvelope {
            module: Atom::known("erlang"),
            function: Atom::known("node"),
            args: Term::Nil,
            label: "erlang:node/0",
        };
        let mut reply = self.0.run_rpc(env)?;
        if let Some(reason) = take_badrpc_reason(&mut reply) {
            return Err(FprofClientError::BadRpc {
                call: "erlang:node/0",
                reason: Box::new(reason),
            });
        }
        match &reply {
            Term::Atom(a) => Ok(a.clone()),
            _ => Err(FprofClientError::UnexpectedReply {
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
    /// Spawns and registers the fprof server process. Returns
    /// [`FprofStartOutcome::Started`] with the new server pid on a fresh
    /// start, or [`FprofStartOutcome::AlreadyStarted`] with the existing
    /// pid when a server is already running. Both indicate the server is
    /// available; the already-started arm is not an error.
    ///
    /// `trace_start` and `profile*` auto-start the server, so this call
    /// is optional. It is surfaced for symmetry with `erly-eprof-blocking`'s
    /// `eprof:start/0` wrapper, as an explicit priming step, and as a
    /// liveness check that returns the server pid.
    ///
    /// Reference: `fprof.erl` `start/0` (lines 1457-1484).
    pub fn start(&mut self) -> Result<FprofStartOutcome, FprofClientError> {
        let reply = self.0.run_rpc(encode_start_call())?;
        decode_start_reply(reply)
    }

    /// Stop the fprof server via `fprof:stop()`.
    ///
    /// Shuts the fprof server down and discards its raw profile data, so
    /// this is the way to clear fprof's ETS state between profiling
    /// sessions (distinct from [`trace_stop`], which stops tracing but
    /// leaves the server running). `fprof:stop/0` is `stop(normal)` and
    /// returns the atom `ok` unconditionally, even when no server is
    /// running.
    ///
    /// Reference: `fprof.erl` `stop/0` (lines 1488-1491).
    ///
    /// [`trace_stop`]: FprofClient::trace_stop
    pub fn stop(&mut self) -> Result<(), FprofClientError> {
        let reply = self.0.run_rpc(encode_stop_call())?;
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
    /// - `FprofProcs::All`: all processes on the remote node. This is
    ///   the most useful option for cross-process profiling.
    /// - `FprofProcs::Existing`: processes alive at trace start only.
    /// - `FprofProcs::New`: only processes spawned after trace starts.
    /// - `FprofProcs::Listed(pids)`: a specific set of remote pids.
    /// - `FprofProcs::CallerSpawned`: fprof's default. The remote RPC
    ///   worker process and its spawned descendants. This typically means
    ///   only the rex worker is traced, which is rarely the target of
    ///   interest for application profiling.
    ///
    /// `filename` must not be empty. The default filename fprof uses
    /// when no `{file, F}` option is given is `"fprof.trace"`; callers
    /// should name the file explicitly to avoid collisions.
    ///
    /// When `cpu_time` is `true` the trace timestamps are taken in CPU
    /// time (`{cpu_time, true}`) rather than the default wallclock time.
    /// CPU-time measurements are only reliable when the remote node runs
    /// a single scheduler bound to one CPU (`erl +S 1 +sbt db`); on the
    /// usual multi-scheduler node the wallclock default (`cpu_time =
    /// false`) is what you want. See `fprof.erl`'s `cpu_time` option note.
    ///
    /// Returns `Ok(())` when fprof acknowledges the start. Any error
    /// reply from fprof (e.g. `{error, Reason}`) surfaces as
    /// [`FprofClientError::UnexpectedReply`].
    ///
    /// Reference: `fprof.erl` `trace/1` (line 896), option `start`,
    /// `pid_spec()` type (line 500), `trace_option()` (lines 501-506).
    pub fn trace_start(
        &mut self,
        filename: &str,
        procs: &FprofProcs,
        cpu_time: bool,
    ) -> Result<(), FprofClientError> {
        if filename.is_empty() {
            return Err(FprofClientError::InvalidFilename(
                "trace filename must not be empty",
            ));
        }
        let reply = self
            .0
            .run_rpc(encode_trace_start_call(filename, procs, cpu_time))?;
        expect_ok(reply, "fprof:trace/1 start")
    }

    /// Stop tracing via `fprof:trace(stop)`.
    ///
    /// Stops fprof tracing and clears all trace flags from the node.
    /// Returns `Ok(())` on success.
    ///
    /// Reference: `fprof.erl` `trace/1` (line 882).
    pub fn trace_stop(&mut self) -> Result<(), FprofClientError> {
        let reply = self.0.run_rpc(encode_trace_stop_call())?;
        expect_ok(reply, "fprof:trace/1 stop")
    }

    /// Profile the default trace file via `fprof:profile()`.
    ///
    /// Reads `fprof.trace` on the remote node's filesystem and loads
    /// raw profile data into the fprof server's ETS tables. Returns
    /// `Ok(())` when profiling is complete.
    ///
    /// Use [`profile_file`] when the trace was written to a custom
    /// filename.
    ///
    /// Reference: `fprof.erl` `profile/0` (line 958).
    ///
    /// [`profile_file`]: FprofClient::profile_file
    pub fn profile(&mut self) -> Result<(), FprofClientError> {
        let reply = self.0.run_rpc(encode_profile0_call())?;
        expect_ok(reply, "fprof:profile/0")
    }

    /// Profile a named trace file via `fprof:profile([{file, Filename}])`.
    ///
    /// Reads the trace file at `filename` on the remote node's filesystem
    /// and loads raw profile data into the fprof server's ETS tables.
    /// Returns `Ok(())` when profiling is complete.
    ///
    /// `filename` must not be empty.
    ///
    /// Reference: `fprof.erl` `profile/1` (line 1056), option `{file, F}`.
    pub fn profile_file(&mut self, filename: &str) -> Result<(), FprofClientError> {
        if filename.is_empty() {
            return Err(FprofClientError::InvalidFilename(
                "trace filename must not be empty",
            ));
        }
        let reply = self.0.run_rpc(encode_profile1_call(filename))?;
        expect_ok(reply, "fprof:profile/1")
    }

    // -------------------------------------------------------------------------
    // Sample sugar
    // -------------------------------------------------------------------------

    /// Run a controlled trace window and profile the result.
    ///
    /// This is the ergonomic entry point for the common profiling pattern:
    /// 1. `fprof:trace([start, {file, filename}, {procs, procs}])`: start tracing.
    /// 2. `timer:sleep(duration_ms)`: let the remote accumulate trace.
    /// 3. `fprof:trace(stop)`: stop tracing.
    /// 4. `fprof:profile([{file, filename}])`: load trace into fprof.
    ///
    /// `procs` controls which processes are traced. Use `FprofProcs::All`
    /// for node-wide profiling. See [`trace_start`] for full details.
    ///
    /// The trace file is written to `filename` on the **remote node's
    /// filesystem**. This method does not transfer the file; retrieval
    /// is the operator's concern (NFS, scp, etc.).
    ///
    /// The remote BEAM blocks for `duration` during the sleep step; the
    /// per-call RPC timeout for that step is `FPROF_RPC_TIMEOUT +
    /// duration` so the deadline is not exhausted by the window itself.
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected with
    /// [`FprofClientError::InvalidWindow`] without sending any RPC.
    ///
    /// `filename` must not be empty; an empty string is rejected with
    /// [`FprofClientError::InvalidFilename`] without sending any RPC.
    ///
    /// **Error handling.** Failures in step 1 (`trace_start`) split by
    /// kind:
    ///
    /// - A *transport* error: [`run_rpc`] returned `Err` (channel closed,
    ///   RPC timeout, adapter failure). The RPC never reached the remote
    ///   node, so no tracer was started. The error propagates
    ///   immediately; no cleanup is attempted.
    /// - A *reply-shape* error: the RPC round-trip completed but the
    ///   reply term was unexpected. The remote may have started tracing
    ///   despite the malformed reply. `trace_stop` is attempted
    ///   defensively before the step-1 error is returned. If the cleanup
    ///   `trace_stop` itself fails, that error is dropped and the
    ///   original step-1 error is what the caller sees.
    ///
    /// If `trace_start` succeeds and an error occurs in the sleep, stop,
    /// or profile step, `trace_stop` is attempted before the error is
    /// returned. If both the leg error and the cleanup `trace_stop`
    /// fail, the leg error is returned.
    ///
    /// [`run_rpc`]: erly_rpc_blocking::BlockingClient::run_rpc
    ///
    /// [`trace_start`]: FprofClient::trace_start
    // erly-no-badrpc-check: multi-leg lifecycle, not a single reply decoder.
    // Each RPC leg checks badrpc -- start/stop/profile via expect_ok, the sleep
    // leg via is_badrpc inside the Ok(sleep_reply) arm before any term-match.
    // The gate's first `match` is on Result<Term, _> (sleep_result), not Term.
    pub fn sample(
        &mut self,
        filename: &str,
        procs: &FprofProcs,
        duration: Duration,
    ) -> Result<(), FprofClientError> {
        if duration.is_zero() {
            return Err(FprofClientError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }
        if filename.is_empty() {
            return Err(FprofClientError::InvalidFilename(
                "trace filename must not be empty",
            ));
        }

        // Step 1: trace start. The RPC round-trip completes before expect_ok
        // inspects the reply, so the tracer may be running even when
        // expect_ok rejects a malformed reply. A transport error (run_rpc
        // returning Err) means the RPC never reached the remote node, so no
        // tracer was started; propagate immediately. A reply that expect_ok
        // rejects means the remote did respond but the shape was unexpected;
        // attempt trace_stop defensively before returning.
        //
        // `sample` always traces in wallclock time (cpu_time = false):
        // CPU-time measurement is only reliable on a single-scheduler
        // node, which is not the ergonomic-sugar case. Callers who need
        // CPU-time timestamps use the fine-grained `trace_start(_, _, true)`.
        let start_reply = self
            .0
            .run_rpc(encode_trace_start_call(filename, procs, false))?;
        if let Err(e) = expect_ok(start_reply, "fprof:trace/1 start") {
            // Best-effort cleanup; preserve the original error.
            let _ = self.0.run_rpc(encode_trace_stop_call());
            return Err(e);
        }

        // Step 2: sleep remotely for the measurement window. The sleep leg
        // needs a deadline that covers the window itself; pass it per-call.
        let duration_ms = duration_to_ms(duration);
        let sleep_result = self.0.run_rpc_with_timeout(
            encode_sleep_call(duration_ms),
            sample_sleep_timeout(duration),
        );

        // Step 3: stop -- always attempted so tracing is cleared.
        let stop_result = self.0.run_rpc(encode_trace_stop_call());

        // If sleep failed at the transport, stop failure is secondary.
        // Return the first error.
        let mut sleep_reply = match sleep_result {
            Err(e) => {
                let _ = stop_result; // stop was attempted; ignore its outcome
                return Err(e);
            }
            Ok(reply) => reply,
        };
        // A successful round-trip can still carry a `{badrpc, Reason}`
        // envelope: rpc:call/4 wraps a remote crash (node going down
        // mid-window, system_limit) this way. Without this check an
        // `Ok({badrpc, _})` sleep failure would be treated as a valid
        // measurement window. stop has already been attempted above, so
        // tracing is cleared; surface the badrpc rather than proceeding.
        if let Some(reason) = take_badrpc_reason(&mut sleep_reply) {
            let _ = stop_result; // stop was attempted; ignore its outcome
            return Err(FprofClientError::BadRpc {
                call: "timer:sleep/1",
                reason: Box::new(reason),
            });
        }
        // Sleep succeeded; surface stop errors.
        match stop_result {
            Err(e) => return Err(e),
            Ok(stop_reply) => expect_ok(stop_reply, "fprof:trace/1 stop")?,
        }

        // Step 4: profile the trace file.
        let profile_reply = self.0.run_rpc(encode_profile1_call(filename))?;
        expect_ok(profile_reply, "fprof:profile/1")
    }
}

// ---------------------------------------------------------------------------
// Reply decoding helpers
// ---------------------------------------------------------------------------

/// Expect an `ok` atom reply from a BIF call.
///
/// fprof's `trace/1` and `profile/0,1` are specified as
/// `ok | {error, Reason} | {'EXIT', Pid, Reason}` (`fprof.erl`).
/// `{badrpc, Reason}` is surfaced as `BadRpc` before any other pattern
/// match so remote crashes are not conflated with legitimate reply shapes.
/// The documented `{error, Reason}` contract leg becomes `OperationFailed`.
/// The `{'EXIT', _, Reason}` leg becomes `ServerDown`; it is a plain
/// return value from `fprof:just_call/2` (`fprof.erl` lines 1547-1574),
/// not an Erlang exception, so `rpc:call/4` passes it through unwrapped.
/// Slot 1 of the EXIT tuple is either a concrete pid (server died mid-call)
/// or the atom literal `fprof_server` (server never registered, lines
/// 1547-1548 use the `?FPROF_SERVER` macro which expands to that atom);
/// both arms surface as `ServerDown` with the identity captured in
/// [`FprofServerIdentity`].
/// Only genuinely unexpected terms are `UnexpectedReply`.
fn expect_ok(mut reply: Term, call: &'static str) -> Result<(), FprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(FprofClientError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        Term::Tuple(elements) => match elements.as_slice() {
            [Term::Atom(tag), reason] if tag.as_str() == "error" => {
                Err(FprofClientError::OperationFailed {
                    call,
                    reason: Box::new(reason.clone()),
                })
            }
            [Term::Atom(tag), Term::Pid(pid), reason] if tag.as_str() == "EXIT" => {
                Err(FprofClientError::ServerDown {
                    server: FprofServerIdentity::pid(pid.clone()),
                    reason: Box::new(reason.clone()),
                })
            }
            [Term::Atom(tag), Term::Atom(server_atom), reason]
                if tag.as_str() == "EXIT" && server_atom.as_str() == "fprof_server" =>
            {
                Err(FprofClientError::ServerDown {
                    server: FprofServerIdentity::NotRegistered,
                    reason: Box::new(reason.clone()),
                })
            }
            _ => Err(FprofClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            }),
        },
        _ => Err(FprofClientError::UnexpectedReply {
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
/// reply. Any other shape is `UnexpectedReply`.
fn decode_start_reply(mut reply: Term) -> Result<FprofStartOutcome, FprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(FprofClientError::BadRpc {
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
    Err(FprofClientError::UnexpectedReply {
        call: "fprof:start/0",
        term: Box::new(reply),
    })
}

// ---------------------------------------------------------------------------
// Connect-time gleader bootstrap
// ---------------------------------------------------------------------------

/// Run `erlang:whereis(user)` on the just-connected peer and, if it returns
/// a pid, install that pid as the [`BlockingClient`]'s default group leader.
///
/// Called once during `FprofClient::connect`: fprof's profile/analyse produce
/// IO that must reach the peer-side `user` server, so the default group leader
/// is bootstrapped here before any profiling RPC is issued.
///
/// Exposed as `pub` so that integration tests in `_internals` can exercise the
/// `{badrpc, Reason}` path without going through the full `connect` handshake.
pub fn bootstrap_default_gleader<A: Adapter>(
    inner: &mut BlockingClient<A, FprofClientError>,
) -> Result<(), FprofClientError> {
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
        return Err(FprofClientError::BadRpc {
            call: WHEREIS_LABEL,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Pid(p) => inner.set_default_gleader(Some(p.clone())),
        Term::Atom(a) if a.as_str() == "undefined" => {}
        _ => {
            return Err(FprofClientError::UnexpectedReply {
                call: WHEREIS_LABEL,
                term: Box::new(reply),
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Timing helpers (pub for _internals)
// ---------------------------------------------------------------------------

/// Compute the per-call timeout for the `timer:sleep/1` leg of `sample`.
///
/// The remote blocks for `duration`; the deadline must include it on top
/// of the base envelope budget, otherwise any window above 30s would always
/// trip `RpcTimeout`.
pub fn sample_sleep_timeout(duration: Duration) -> Duration {
    FPROF_RPC_TIMEOUT + duration
}

/// Convert a `Duration` to milliseconds, rounding up so any non-zero
/// duration produces a non-zero ms value.
///
/// `as_millis` truncates; ceiling rounding keeps sub-millisecond durations
/// producing at least a 1ms sleep.
pub fn duration_to_ms(d: Duration) -> u64 {
    let nanos = d.as_nanos();
    let ms_u128 = nanos.div_ceil(1_000_000);
    if ms_u128 > u64::MAX as u128 {
        u64::MAX
    } else {
        ms_u128 as u64
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    use super::*;

    fn test_pid() -> Pid {
        Pid::new(Atom::known("testnode@localhost"), 42, 0, 1)
    }

    /// `{'EXIT', Pid, Reason}` -- live pid in slot 1 (`fprof.erl`
    /// lines 1572-1574, server died mid-call) -- surfaces as
    /// `ServerDown` with [`FprofServerIdentity::Pid`].
    #[test]
    fn exit_tuple_with_pid_surfaces_as_server_down_pid_identity() {
        let pid = test_pid();
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Pid(pid.clone()),
            Term::Atom(Atom::known("normal")),
        ]);
        let err =
            expect_ok(reply, "fprof:trace/1 start").expect_err("expected Err from EXIT tuple");
        match err {
            FprofClientError::ServerDown { server, reason } => {
                match server {
                    FprofServerIdentity::Pid(boxed) => {
                        assert_eq!(*boxed, pid, "pid should match slot 1 of the tuple");
                    }
                    FprofServerIdentity::NotRegistered => {
                        panic!("expected Pid identity, got NotRegistered")
                    }
                }
                assert!(
                    matches!(*reason, Term::Atom(ref a) if a.as_str() == "normal"),
                    "reason should be normal, got {reason:?}"
                );
            }
            other => panic!("expected ServerDown, got {other:?}"),
        }
    }

    /// `{'EXIT', fprof_server, noproc}` -- the atom literal `?FPROF_SERVER`
    /// in slot 1 (`fprof.erl` lines 1547-1548, server never registered) --
    /// must surface as `ServerDown` with [`FprofServerIdentity::NotRegistered`],
    /// not `UnexpectedReply`. The crate previously matched only the pid
    /// arm, silently sending the atom case to `UnexpectedReply` and
    /// erasing the documented "not registered" semantics.
    #[test]
    fn exit_tuple_with_fprof_server_atom_surfaces_as_server_down_not_registered() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Atom(Atom::known("fprof_server")),
            Term::Atom(Atom::known("noproc")),
        ]);
        let err =
            expect_ok(reply, "fprof:trace/1 start").expect_err("expected Err from EXIT atom tuple");
        match err {
            FprofClientError::ServerDown { server, reason } => {
                assert!(
                    matches!(server, FprofServerIdentity::NotRegistered),
                    "expected NotRegistered identity, got {server:?}"
                );
                assert!(
                    matches!(*reason, Term::Atom(ref a) if a.as_str() == "noproc"),
                    "reason should be noproc, got {reason:?}"
                );
            }
            other => panic!("expected ServerDown, got {other:?}"),
        }
    }

    /// `{'EXIT', Pid, killed}` -- server died during the call
    /// (`fprof.erl` lines 1572-1574) -- surfaces as `ServerDown`.
    #[test]
    fn exit_tuple_killed_surfaces_as_server_down() {
        let pid = test_pid();
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Pid(pid.clone()),
            Term::Atom(Atom::known("killed")),
        ]);
        let err =
            expect_ok(reply, "fprof:profile/1").expect_err("expected Err from EXIT killed tuple");
        assert!(
            matches!(err, FprofClientError::ServerDown { .. }),
            "expected ServerDown, got {err:?}"
        );
    }

    /// `{'EXIT', some_other_atom, _}` -- an unrecognised atom in slot 1
    /// (not `fprof_server`) does NOT match the NotRegistered arm and
    /// surfaces as `UnexpectedReply`. Guards against the atom arm
    /// catching arbitrary `{'EXIT', atom, _}` tuples that did not come
    /// from `fprof:just_call/2`.
    #[test]
    fn exit_tuple_with_unrelated_atom_surfaces_as_unexpected_reply() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Atom(Atom::known("some_other_server")),
            Term::Atom(Atom::known("noproc")),
        ]);
        let err = expect_ok(reply, "fprof:trace/1 start")
            .expect_err("expected Err from unrelated atom EXIT tuple");
        assert!(
            matches!(err, FprofClientError::UnexpectedReply { .. }),
            "expected UnexpectedReply for non-fprof_server atom, got {err:?}"
        );
    }

    /// `ok` atom still succeeds.
    #[test]
    fn ok_atom_succeeds() {
        let reply = Term::Atom(Atom::known("ok"));
        assert!(expect_ok(reply, "fprof:trace/1 stop").is_ok());
    }

    /// `{error, already_tracing}` still surfaces as `OperationFailed`.
    #[test]
    fn error_tuple_surfaces_as_operation_failed() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("already_tracing")),
        ]);
        let err =
            expect_ok(reply, "fprof:trace/1 start").expect_err("expected Err from error tuple");
        assert!(
            matches!(err, FprofClientError::OperationFailed { .. }),
            "expected OperationFailed, got {err:?}"
        );
    }
}
