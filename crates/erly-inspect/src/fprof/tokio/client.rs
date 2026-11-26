//! `FprofTokioClient` connection type and async BIF wrappers.

use std::time::Duration;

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
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed fprof query surface. Generic over the control-plane adapter so tests
/// can substitute a recording mock; production code uses the default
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
pub struct FprofTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, FprofTokioClientError>,
    PeerInfo,
);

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
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, FprofTokioClientError> {
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(FprofTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local).map_err(FprofTokioClientError::ZeroCreation)?;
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
        // Override the default timeout to fprof's 30s budget before spawning.
        let inner = AsyncClient::spawn(conn, rpc);
        let mut client = Self(inner, peer_info);
        client.0.set_rpc_timeout(FPROF_RPC_TIMEOUT);
        Ok(client)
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
        let mut client = Self(inner, peer_info);
        client.0.set_rpc_timeout(FPROF_RPC_TIMEOUT);
        client
    }

    /// The per-call RPC timeout.
    /// Defaults to [`FPROF_RPC_TIMEOUT`] (30s).
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.1
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the driver
    /// task exited cleanly (`clean: true`) or panicked (`clean: false`).
    /// Callers who do not care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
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
        let mut reply = self.0.run_rpc(env).await?;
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
        let reply = self.0.run_rpc(encode_start_call()).await?;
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
        let reply = self.0.run_rpc(encode_stop_call()).await?;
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
            .0
            .run_rpc(encode_trace_start_call(filename, procs, cpu_time))
            .await?;
        expect_ok(reply, "fprof:trace/1 start")
    }

    /// Stop tracing via `fprof:trace(stop)`.
    pub async fn trace_stop(&self) -> Result<(), FprofTokioClientError> {
        let reply = self.0.run_rpc(encode_trace_stop_call()).await?;
        expect_ok(reply, "fprof:trace/1 stop")
    }

    /// Profile the default trace file via `fprof:profile()`.
    ///
    /// Reads `fprof.trace` on the remote node's filesystem.
    pub async fn profile(&self) -> Result<(), FprofTokioClientError> {
        let reply = self.0.run_rpc(encode_profile0_call()).await?;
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
        let reply = self.0.run_rpc(encode_profile1_call(filename)).await?;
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
    /// - A transport error from `run_rpc` (driver gone, RPC timeout, adapter
    ///   failure, node down) means the RPC did not complete, so no cleanup is
    ///   attempted and the error propagates immediately.
    /// - A typed `{error, _}` refusal (`OperationFailed`, typically
    ///   `{error, already_tracing}`) is a definite no-start: the
    ///   running trace is another caller's, so no cleanup is attempted and
    ///   the error propagates immediately.
    /// - Any other reply-shape error means the remote may have started
    ///   tracing despite the malformed reply. `trace_stop` is attempted
    ///   defensively before the step-1 error is returned. If cleanup also
    ///   fails, the original step-1 error is what the caller sees.
    ///
    /// After a successful `trace_start` there is exactly one more
    /// `trace_stop`, attempted after the sleep result. A sleep failure
    /// (transport or `{badrpc, _}`) is returned with the stop attempt's
    /// outcome ignored. A failed stop surfaces directly: it is itself a
    /// leg, not a cleanup. The profile step runs only after the stop
    /// acknowledgement decodes, so a profile error follows a completed
    /// stop; no further stop attempt is made at that point.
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

        // Step 1: trace start. See blocking sibling for the cleanup rationale.
        // `sample` always traces in wallclock time (cpu_time = false); the
        // fine-grained `trace_start(_, _, true)` path is for CPU-time runs.
        let start_reply = self
            .0
            .run_rpc(encode_trace_start_call(filename, procs, false))
            .await?;
        match expect_ok(start_reply, "fprof:trace/1 start") {
            Ok(()) => {}
            // A typed `{error, Reason}` refusal is a definite no-start: the
            // running trace (if any) is another caller's, and a stop here
            // would tear it down. Leave the server untouched.
            Err(e @ FprofTokioClientError::OperationFailed { .. }) => return Err(e),
            // Reply shape unknown -- tracing may have started; attempt
            // trace_stop defensively before returning the original error.
            Err(e) => {
                let _ = self.0.run_rpc(encode_trace_stop_call()).await;
                return Err(e);
            }
        }

        // Step 2: remote sleep for the measurement window.
        let duration_ms = duration_to_ms(duration);
        let sleep_result = self
            .0
            .run_rpc_with_timeout(
                encode_sleep_call(duration_ms),
                sample_sleep_timeout(duration),
            )
            .await;

        // Step 3: stop -- always attempted.
        let stop_result = self.0.run_rpc(encode_trace_stop_call()).await;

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
        match stop_result {
            Err(e) => return Err(e),
            Ok(stop_reply) => expect_ok(stop_reply, "fprof:trace/1 stop")?,
        }

        // Step 4: profile the trace file.
        let profile_reply = self.0.run_rpc(encode_profile1_call(filename)).await?;
        expect_ok(profile_reply, "fprof:profile/1")
    }
}

// ---------------------------------------------------------------------------
// Connect-time gleader bootstrap (async)
// ---------------------------------------------------------------------------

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
/// Bounded by `timeout`: the `AsyncClient` driver task (which owns the
/// per-call deadline) does not exist yet, so the bound is applied here.
/// On elapse a [`FprofTokioClientError::RpcTimeout`] is returned. Dropping
/// the inner future on timeout is safe -- it owns `adapter`/`rpc` locally
/// via `&mut` borrows, so cancellation leaves no half-built client state.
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

    let (pending_id, msg) = rpc.call(erlang_atom, whereis_atom, args);
    adapter
        .send(msg)
        .await
        .map_err(|e| FprofTokioClientError::Adapter(Box::new(e)))?;

    let mut reply = match tokio::time::timeout(
        timeout,
        drive_one_rpc(adapter, rpc, pending_id, WHEREIS_LABEL),
    )
    .await
    {
        Ok(result) => result?,
        Err(_elapsed) => {
            return Err(FprofTokioClientError::RpcTimeout {
                call: WHEREIS_LABEL,
            });
        }
    };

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
            Status::Pending => continue,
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
            [Term::Atom(tag), Term::Atom(server_atom), reason]
                if tag.as_str() == "EXIT" && server_atom.as_str() == "fprof_server" =>
            {
                Err(FprofTokioClientError::ServerDown {
                    server: FprofServerIdentity::NotRegistered,
                    reason: Box::new(reason.clone()),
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
