//! `FprofLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::{Atom, NodeName};

use crate::error::FprofLiveError;
use crate::procs::FprofProcs;
use crate::wire::{
    self, RpcEnvelope, encode_profile0_call, encode_profile1_call, encode_sleep_call,
    encode_trace_start_call, encode_trace_stop_call,
};
use rizer_erldist_blocking::Adapter;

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
/// For `sample(filename, procs, duration)` the per-call sleep deadline is
/// `DEFAULT_RPC_TIMEOUT + duration`.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// A live connection to a remote BEAM node for function-call profiling
/// via `fprof:trace/1` (start/stop) and `fprof:profile/0,1`.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`FprofLive::connect`].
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
/// the operator's concern (NFS, scp, etc.) -- the live wrapper does not
/// transfer file contents. See `docs/crates/rizer-fprof-live.md` for
/// the design rationale.
///
/// The typical session via the `sample` sugar:
///
/// ```text
/// trace_start(filename, procs) -> sleep(duration) -> trace_stop() -> profile(filename)
/// ```
///
/// Fine-grained access is also available for multi-step profiling passes.
///
/// [`trace_start`]: FprofLive::trace_start
/// [`trace_stop`]: FprofLive::trace_stop
/// [`profile`]: FprofLive::profile
pub struct FprofLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
}

impl FprofLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for function-call profiling.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], synthesises the local
    /// caller identity for the [`Rpc`] state machine, and probes the
    /// peer for its `user` group pid so subsequent calls inherit a
    /// responsive group leader. See
    /// [`FprofLive::bootstrap_default_gleader`] for why.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, FprofLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(FprofLiveError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local)
            .expect("caller-supplied HandshakeIdentity must carry non-zero creation for distribution-tier RPC");
        let rpc = Rpc::new(lc, false);
        let mut live = Self {
            adapter: conn,
            rpc,
            peer_info,
        };
        live.bootstrap_default_gleader()?;
        Ok(live)
    }
}

impl<A: Adapter> FprofLive<A> {
    /// Build a `FprofLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`FprofLive::connect`].
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
        }
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Explicit close. Equivalent to letting `FprofLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    /// Probe the peer for its `user` group pid and store it as the
    /// default `Gleader` slot for subsequent `Rpc::call` envelopes.
    ///
    /// **Why this is mandatory for fprof.** fprof's `profile/N` and
    /// `analyse/N` capture `group_leader()` from the *calling* process
    /// at request-build time (`fprof.erl:1084`, `1102`, `1259`) and
    /// store it on the `#profile{}` / `#analyse{}` records. The
    /// calling process is the rex worker spawned on the peer; its
    /// group leader is the `Gleader` slot of our `rpc:call` envelope.
    /// With the [`rizer_rpc::Rpc::call`] default of `self_pid` (a
    /// synthesised pid with no real local process behind it), fprof
    /// captures that dead pid as its IO target. Subsequent
    /// `io:format(GroupLeader, "Processing data...~n", [])` at
    /// `fprof.erl:3148` and similar calls block forever waiting for
    /// an `io_reply` from our dead synthesised pid.
    ///
    /// Setting the peer-side `user` group pid as the default
    /// `Gleader` makes fprof capture a real, responsive io server.
    /// This matches the semantics `erpc:call` gets for free.
    ///
    /// If `whereis(user)` returns the atom `undefined` (e.g. an
    /// embedded BEAM without the standard io stack) the default
    /// remains `None` and the legacy `self_pid` behaviour applies;
    /// the documented hang is unavoidable in that environment without
    /// a real local io server.
    ///
    /// References: `rpc.erl:173-200` (rex worker `set_group_leader`),
    /// `fprof.erl:1259`, `fprof.erl:3148`.
    fn bootstrap_default_gleader(&mut self) -> Result<(), FprofLiveError> {
        let env = RpcEnvelope {
            module: wire::atom("erlang"),
            function: wire::atom("whereis"),
            args: Term::List {
                elements: vec![Term::Atom(wire::atom("user"))],
                tail: Box::new(Term::Nil),
            },
            label: "erlang:whereis(user)",
        };
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        match reply {
            Term::Pid(p) => {
                self.rpc.set_default_gleader(Some(p));
                Ok(())
            }
            Term::Atom(a) if a.as_str() == "undefined" => Ok(()),
            other => Err(FprofLiveError::UnexpectedReply {
                call: "erlang:whereis(user)",
                term: Box::new(other),
            }),
        }
    }

    /// Round-trip a zero-side-effect RPC (`erlang:node/0`) to verify the
    /// peer is reachable and the dist control plane is alive.
    ///
    /// Useful as a no-op sentinel for callers that need to check liveness
    /// without starting fprof, and as the sentinel for
    /// `rizer_otp_harness::OtpFixture::connect_live_with_retry` in
    /// realotp tests.
    ///
    /// Returns the peer's `node()` atom on success.
    pub fn probe(&mut self) -> Result<Atom, FprofLiveError> {
        let env = RpcEnvelope {
            module: wire::atom("erlang"),
            function: wire::atom("node"),
            args: Term::Nil,
            label: "erlang:node/0",
        };
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        match reply {
            Term::Atom(a) => Ok(a),
            other => Err(FprofLiveError::UnexpectedReply {
                call: "erlang:node/0",
                term: Box::new(other),
            }),
        }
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
    /// - `FprofProcs::All` -- all processes on the remote node. This is
    ///   the most useful option for cross-process profiling.
    /// - `FprofProcs::Existing` -- processes alive at trace start only.
    /// - `FprofProcs::New` -- only processes spawned after trace starts.
    /// - `FprofProcs::Listed(pids)` -- a specific set of remote pids.
    /// - `FprofProcs::CallerSpawned` -- fprof's default: the remote RPC
    ///   worker process and its spawned descendants. This typically means
    ///   only the rex worker is traced, which is rarely the target of
    ///   interest for application profiling.
    ///
    /// `filename` must not be empty. The default filename fprof uses
    /// when no `{file, F}` option is given is `"fprof.trace"`; callers
    /// should name the file explicitly to avoid collisions.
    ///
    /// Returns `Ok(())` when fprof acknowledges the start. Any error
    /// reply from fprof (e.g. `{error, Reason}`) surfaces as
    /// [`FprofLiveError::UnexpectedReply`].
    ///
    /// Reference: `fprof.erl` `trace/1` (line 896), option `start`,
    /// `pid_spec()` type (line 500), `{procs, _}` handling (lines 931-940).
    pub fn trace_start(
        &mut self,
        filename: &str,
        procs: &FprofProcs,
    ) -> Result<(), FprofLiveError> {
        if filename.is_empty() {
            return Err(FprofLiveError::InvalidFilename(
                "trace filename must not be empty",
            ));
        }
        let env = encode_trace_start_call(filename, procs);
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        expect_ok(reply, "fprof:trace/1 start")
    }

    /// Stop tracing via `fprof:trace(stop)`.
    ///
    /// Stops fprof tracing and clears all trace flags from the node.
    /// Returns `Ok(())` on success.
    ///
    /// Reference: `fprof.erl` `trace/1` (line 882).
    pub fn trace_stop(&mut self) -> Result<(), FprofLiveError> {
        let env = encode_trace_stop_call();
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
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
    /// [`profile_file`]: FprofLive::profile_file
    pub fn profile(&mut self) -> Result<(), FprofLiveError> {
        let env = encode_profile0_call();
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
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
    pub fn profile_file(&mut self, filename: &str) -> Result<(), FprofLiveError> {
        if filename.is_empty() {
            return Err(FprofLiveError::InvalidFilename(
                "trace filename must not be empty",
            ));
        }
        let env = encode_profile1_call(filename);
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        expect_ok(reply, "fprof:profile/1")
    }

    // -------------------------------------------------------------------------
    // Sample sugar
    // -------------------------------------------------------------------------

    /// Run a controlled trace window and profile the result.
    ///
    /// This is the ergonomic entry point for the common profiling pattern:
    /// 1. `fprof:trace([start, {file, filename}, {procs, procs}])` -- start tracing.
    /// 2. `timer:sleep(duration_ms)` -- let the remote accumulate trace.
    /// 3. `fprof:trace(stop)` -- stop tracing.
    /// 4. `fprof:profile([{file, filename}])` -- load trace into fprof.
    ///
    /// `procs` controls which processes are traced. Use `FprofProcs::All`
    /// for node-wide profiling. See [`trace_start`] for full details.
    ///
    /// The trace file is written to `filename` on the **remote node's
    /// filesystem**. This method does not transfer the file; retrieval
    /// is the operator's concern. See `docs/crates/rizer-fprof-live.md`.
    ///
    /// The remote BEAM blocks for `duration` during the sleep step; the
    /// per-call RPC timeout for that step is `DEFAULT_RPC_TIMEOUT +
    /// duration` so the deadline is not exhausted by the window itself.
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected with
    /// [`FprofLiveError::InvalidWindow`] without sending any RPC.
    ///
    /// `filename` must not be empty; an empty string is rejected with
    /// [`FprofLiveError::InvalidFilename`] without sending any RPC.
    ///
    /// If `trace_start` succeeds and an error occurs during the sleep or
    /// stop step, `trace_stop` is attempted before the error is returned.
    /// If both calls fail, the first error is returned.
    ///
    /// [`trace_start`]: FprofLive::trace_start
    pub fn sample(
        &mut self,
        filename: &str,
        procs: &FprofProcs,
        duration: Duration,
    ) -> Result<(), FprofLiveError> {
        if duration.is_zero() {
            return Err(FprofLiveError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }
        if filename.is_empty() {
            return Err(FprofLiveError::InvalidFilename(
                "trace filename must not be empty",
            ));
        }

        // Step 1: trace start.
        let start_env = encode_trace_start_call(filename, procs);
        let start_reply = self.run_rpc(start_env, DEFAULT_RPC_TIMEOUT)?;
        expect_ok(start_reply, "fprof:trace/1 start")?;

        // Step 2: sleep remotely for the measurement window.
        let duration_ms = duration_to_ms(duration);
        let sleep_env = encode_sleep_call(duration_ms);
        let sleep_result = self.run_rpc(sleep_env, sample_sleep_timeout(duration));

        // Step 3: stop -- always attempted so tracing is cleared.
        let stop_env = encode_trace_stop_call();
        let stop_result = self.run_rpc(stop_env, DEFAULT_RPC_TIMEOUT);

        // If sleep failed, stop failure is secondary. Return the first error.
        if let Err(e) = sleep_result {
            let _ = stop_result; // stop was attempted; ignore its outcome
            return Err(e);
        }
        // Sleep succeeded; surface stop errors.
        match stop_result {
            Err(e) => return Err(e),
            Ok(stop_reply) => expect_ok(stop_reply, "fprof:trace/1 stop")?,
        }

        // Step 4: profile the trace file.
        let profile_env = encode_profile1_call(filename);
        let profile_reply = self.run_rpc(profile_env, DEFAULT_RPC_TIMEOUT)?;
        expect_ok(profile_reply, "fprof:profile/1")
    }

    // -------------------------------------------------------------------------
    // Internal
    // -------------------------------------------------------------------------

    fn run_rpc(&mut self, env: RpcEnvelope, timeout: Duration) -> Result<Term, FprofLiveError> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.rpc.call(module, function, args);
        send_msg(&mut self.adapter, msg)?;
        drive_pending(&mut self.adapter, &mut self.rpc, pending_id, label, timeout)
    }
}

// ---------------------------------------------------------------------------
// Reply decoding helpers
// ---------------------------------------------------------------------------

/// Expect an `ok` atom reply from a BIF call.
///
/// fprof's `trace/1` and `profile/0,1` return `ok` on success.
/// Any other term is `UnexpectedReply`.
fn expect_ok(reply: Term, call: &'static str) -> Result<(), FprofLiveError> {
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        _ => Err(FprofLiveError::UnexpectedReply {
            call,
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
/// of the base envelope budget, otherwise any window above 30s would always
/// trip `RpcTimeout`.
pub fn sample_sleep_timeout(duration: Duration) -> Duration {
    DEFAULT_RPC_TIMEOUT + duration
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
// Low-level transport helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), FprofLiveError> {
    adapter
        .send(msg)
        .map_err(|e| FprofLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, FprofLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| FprofLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    total_timeout: Duration,
) -> Result<Term, FprofLiveError> {
    let deadline = Instant::now() + total_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(FprofLiveError::RpcTimeout { call: label });
        }
        let events = poll_events(adapter, remaining.min(Duration::from_millis(200)))?;
        for ev in &events {
            rpc.on_event(ev);
        }
        while let Some(out) = rpc.take_outbound() {
            send_msg(adapter, out)?;
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {
                if Instant::now() >= deadline {
                    return Err(FprofLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(FprofLiveError::NodeDown { call: label }),
        }
    }
}
