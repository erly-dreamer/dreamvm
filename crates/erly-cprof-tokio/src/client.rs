//! `CprofTokioClient` connection type and async BIF wrappers.

use std::time::Duration;

use erly_cprof::{CprofAnalysis, bigint_to_u64, parse_term};
use erly_cprof_blocking::{
    _internals::{
        duration_to_ms, encode_analyse0_call, encode_analyse1_call, encode_analyse2_call,
        encode_pause_call, encode_restart_call, encode_restart_scoped_call, encode_sleep_call,
        encode_start_call, encode_stop_call, encode_stop_scoped_call, sample_sleep_timeout,
    },
    CprofScope,
};
use erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use erly_etf::Term;
use erly_rpc::{LocalCaller, Rpc, is_badrpc};
use erly_rpc_tokio::{AsyncClient, ShutdownResult};
use erly_symbols::NodeName;

use crate::error::CprofTokioClientError;

/// An async connection to a remote BEAM node for call-count profiling via
/// `cprof:start/*`, `cprof:pause/*`, `cprof:analyse/*`, `cprof:stop/0`,
/// and `cprof:restart/0`.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed `cprof` query surface. Generic over the control-plane adapter so
/// tests can substitute a recording mock; production code uses the default
/// [`erly_erldist_tokio::DistConnection`] adapter via
/// [`CprofTokioClient::connect`].
///
/// ## Lifecycle
///
/// The typical profiling session is either the `sample` sugar (start,
/// sleep remotely, analyse, stop in one call) or the fine-grained
/// sequence: [`start`], do some work on the remote, [`analyse`],
/// [`stop`]. Call [`restart`] between passes to zero counters without
/// removing breakpoints.
///
/// [`start`]: CprofTokioClient::start
/// [`analyse`]: CprofTokioClient::analyse
/// [`stop`]: CprofTokioClient::stop
/// [`restart`]: CprofTokioClient::restart
pub struct CprofTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, CprofTokioClientError>,
    PeerInfo,
);

impl CprofTokioClient<erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for call-count profiling.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_tokio::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, CprofTokioClientError> {
        let conn = erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(CprofTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local).map_err(CprofTokioClientError::ZeroCreation)?;
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> CprofTokioClient<A> {
    /// Build a `CprofTokioClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses [`CprofTokioClient::connect`] when the caller already
    /// holds an authenticated `(adapter, rpc, peer_info)` triple, letting
    /// several client constructors share a single connection without
    /// re-running EPMD lookup and dist handshake. Also the entry point
    /// tests use to drive the lifecycle through a recording
    /// `erly_otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`CprofTokioClientError::RpcTimeout`]).
    /// Defaults to 5s. Applies to fine-grained cprof calls and the
    /// start/analyse/stop legs of [`CprofTokioClient::sample`]. The
    /// sample `timer:sleep/1` leg uses its own window-aware timeout.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to fine-grained cprof calls and the
    /// start/analyse/stop legs of [`CprofTokioClient::sample`]. The
    /// sample `timer:sleep/1` leg uses its own window-aware timeout.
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

    // -------------------------------------------------------------------------
    // Fine-grained controls
    // -------------------------------------------------------------------------

    /// Enable call-count breakpoints via `cprof:start/*`.
    ///
    /// The scope maps to the appropriate arity:
    /// - `All`              -> `cprof:start/0`: all modules + on_load.
    /// - `OnLoad`           -> `cprof:start/1`: only modules loaded after this call.
    /// - `Module(m)`        -> `cprof:start/1`: all functions in `m`.
    /// - `Function(m, f)`   -> `cprof:start/2`: all arities of `m:f`.
    /// - `Mfa(m, f, a)`     -> `cprof:start/3`: exact `m:f/a`.
    ///
    /// Returns the number of matching functions that now have call-count
    /// breakpoints (same semantics as OTP's return value).
    ///
    /// Reference: `cprof.erl` `start/0` (line 72), `start/1` (line 90),
    /// `start/2` (line 102), `start/3` (line 119).
    pub async fn start(&self, scope: &CprofScope) -> Result<u64, CprofTokioClientError> {
        let env = encode_start_call(scope).map_err(CprofTokioClientError::WireEncode)?;
        let label = env.label;
        let reply = self.0.run_rpc(env).await?;
        extract_count(reply, label)
    }

    /// Collect call-count data via `cprof:analyse/0`.
    ///
    /// Returns a [`CprofAnalysis`] covering all loaded modules that had
    /// at least one call, sorted by descending call count. Equivalent to
    /// `cprof:analyse(1)` on the remote (minimum call count of 1).
    ///
    /// Reference: `cprof.erl` `analyse/0` (line 310).
    pub async fn analyse(&self) -> Result<CprofAnalysis, CprofTokioClientError> {
        let reply = self.0.run_rpc(encode_analyse0_call()).await?;
        decode_analyse_reply(reply, "cprof:analyse/0")
    }

    /// Collect call-count data via `cprof:analyse(Limit)`.
    ///
    /// Like [`analyse`] but excludes individual functions with fewer than
    /// `limit` calls from the per-module function list (their counts are
    /// still included in `mod_call_count`).
    ///
    /// Reference: `cprof.erl` `analyse/1` (line 333).
    ///
    /// [`analyse`]: CprofTokioClient::analyse
    pub async fn analyse_limit(&self, limit: u32) -> Result<CprofAnalysis, CprofTokioClientError> {
        let reply = self.0.run_rpc(encode_analyse1_call(limit)).await?;
        decode_analyse_reply(reply, "cprof:analyse/1")
    }

    /// Collect call-count data for a single module via `cprof:analyse(Mod, Limit)`.
    ///
    /// Returns a single-module [`CprofAnalysis`]. Functions with fewer than
    /// `limit` calls are excluded from the function list but included in
    /// `mod_call_count`.
    ///
    /// Reference: `cprof.erl` `analyse/2` (line 373).
    pub async fn analyse_module(
        &self,
        module: &erly_symbols::Atom,
        limit: u32,
    ) -> Result<CprofAnalysis, CprofTokioClientError> {
        let reply = self.0.run_rpc(encode_analyse2_call(module, limit)).await?;
        decode_analyse_reply(reply, "cprof:analyse/2")
    }

    /// Disable all call-count breakpoints via `cprof:stop/0`.
    ///
    /// Returns the number of functions that had breakpoints removed
    /// (same semantics as OTP's return value).
    ///
    /// Reference: `cprof.erl` `stop/0` (line 133).
    pub async fn stop(&self) -> Result<u64, CprofTokioClientError> {
        let reply = self.0.run_rpc(encode_stop_call()).await?;
        extract_count(reply, "cprof:stop/0")
    }

    /// Zero all running call-count counters via `cprof:restart/0`.
    ///
    /// Resets counters to zero without removing breakpoints. Useful
    /// between profiling passes when the same scope is being re-profiled.
    /// Returns the number of functions whose counters were reset.
    ///
    /// Reference: `cprof.erl` `restart/0` (line 187).
    pub async fn restart(&self) -> Result<u64, CprofTokioClientError> {
        let reply = self.0.run_rpc(encode_restart_call()).await?;
        extract_count(reply, "cprof:restart/0")
    }

    /// Pause call-count counters via `cprof:pause/*`.
    ///
    /// Freezes the counters for matching functions at their current value
    /// without removing the breakpoints, so `analyse` can read a stable
    /// snapshot while the rest of the BEAM keeps running. This is distinct
    /// from [`stop`] (which removes breakpoints entirely) and [`restart`]
    /// (which zeroes running counters). Resume from a pause with
    /// [`restart`] (zero and run) or a fresh [`start`] on the same scope.
    ///
    /// The scope maps to the appropriate arity, exactly as [`start`]:
    /// - `All`              -> `cprof:pause/0`: all modules + on_load.
    /// - `OnLoad`           -> `cprof:pause/1`: only modules loaded after this call.
    /// - `Module(m)`        -> `cprof:pause/1`: all functions in `m`.
    /// - `Function(m, f)`   -> `cprof:pause/2`: all arities of `m:f`.
    /// - `Mfa(m, f, a)`     -> `cprof:pause/3`: exact `m:f/a`.
    ///
    /// Returns the number of matching functions that can have call-count
    /// breakpoints (same semantics as OTP's return value, identical to the
    /// count `start/*` returns for the same scope).
    ///
    /// Reference: `cprof.erl` `pause/0` (line 249), `pause/1` (line 266),
    /// `pause/2` (line 278), `pause/3` (line 296).
    ///
    /// [`start`]: CprofTokioClient::start
    /// [`stop`]: CprofTokioClient::stop
    /// [`restart`]: CprofTokioClient::restart
    pub async fn pause(&self, scope: &CprofScope) -> Result<u64, CprofTokioClientError> {
        let env = encode_pause_call(scope).map_err(CprofTokioClientError::WireEncode)?;
        let label = env.label;
        let reply = self.0.run_rpc(env).await?;
        extract_count(reply, label)
    }

    /// Remove call-count breakpoints for a specific scope via
    /// `cprof:stop/1,2,3` (or `cprof:stop/0` for [`CprofScope::All`]).
    ///
    /// The scoped counterpart of [`stop`], which is `cprof:stop/0` only.
    /// Use this to tear down a single module or function's breakpoints
    /// while leaving other instrumented scopes running -- the teardown
    /// symmetry to scoped [`start`].
    ///
    /// The scope maps to the appropriate arity, exactly as [`start`]:
    /// - `All`              -> `cprof:stop/0`: all modules + on_load.
    /// - `OnLoad`           -> `cprof:stop/1`: only modules loaded after this call.
    /// - `Module(m)`        -> `cprof:stop/1`: all functions in `m`.
    /// - `Function(m, f)`   -> `cprof:stop/2`: all arities of `m:f`.
    /// - `Mfa(m, f, a)`     -> `cprof:stop/3`: exact `m:f/a`.
    ///
    /// Returns the number of matching functions that can have call-count
    /// breakpoints (same semantics as OTP's return value, identical to the
    /// count `start/*` returns for the same scope).
    ///
    /// Reference: `cprof.erl` `stop/0` (line 133), `stop/1` (line 150),
    /// `stop/2` (line 162), `stop/3` (line 180).
    ///
    /// [`start`]: CprofTokioClient::start
    /// [`stop`]: CprofTokioClient::stop
    pub async fn stop_scoped(&self, scope: &CprofScope) -> Result<u64, CprofTokioClientError> {
        let env = encode_stop_scoped_call(scope).map_err(CprofTokioClientError::WireEncode)?;
        let label = env.label;
        let reply = self.0.run_rpc(env).await?;
        extract_count(reply, label)
    }

    /// Zero the running counters for a specific scope via
    /// `cprof:restart/1,2,3` (or `cprof:restart/0` for [`CprofScope::All`]).
    ///
    /// The scoped counterpart of [`restart`], which is `cprof:restart/0`
    /// only. Zeroes and keeps running the counters for the matching
    /// functions without removing their breakpoints -- the scoped
    /// re-baseline to pair with scoped [`start`] / [`pause`].
    ///
    /// The scope maps to the appropriate arity, exactly as [`start`]:
    /// - `All`              -> `cprof:restart/0`: all loaded modules.
    /// - `OnLoad`           -> `cprof:restart/1`: only modules loaded after this call.
    /// - `Module(m)`        -> `cprof:restart/1`: all functions in `m`.
    /// - `Function(m, f)`   -> `cprof:restart/2`: all arities of `m:f`.
    /// - `Mfa(m, f, a)`     -> `cprof:restart/3`: exact `m:f/a`.
    ///
    /// Returns the number of matching functions that can have call-count
    /// breakpoints (same semantics as OTP's return value, identical to the
    /// count `start/*` returns for the same scope).
    ///
    /// Reference: `cprof.erl` `restart/0` (line 187), `restart/1` (line 205),
    /// `restart/2` (line 217), `restart/3` (line 236).
    ///
    /// [`start`]: CprofTokioClient::start
    /// [`pause`]: CprofTokioClient::pause
    /// [`restart`]: CprofTokioClient::restart
    pub async fn restart_scoped(&self, scope: &CprofScope) -> Result<u64, CprofTokioClientError> {
        let env = encode_restart_scoped_call(scope).map_err(CprofTokioClientError::WireEncode)?;
        let label = env.label;
        let reply = self.0.run_rpc(env).await?;
        extract_count(reply, label)
    }

    // -------------------------------------------------------------------------
    // Sample sugar
    // -------------------------------------------------------------------------

    /// Run a controlled measurement window and return call-count data.
    ///
    /// This is the ergonomic entry point for the common profiling pattern:
    /// 1. `cprof:start(scope)`: enable breakpoints.
    /// 2. `timer:sleep(duration_ms)`: let the remote accumulate counts.
    /// 3. `cprof:analyse/0`: collect the data.
    /// 4. `cprof:stop/0`: remove breakpoints.
    ///
    /// The remote BEAM blocks for `duration` during the sleep step; the
    /// per-call RPC timeout for that step is `DEFAULT_RPC_TIMEOUT +
    /// duration` so the deadline is not exhausted by the window itself.
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected with
    /// [`CprofTokioClientError::InvalidWindow`] without sending any RPC.
    ///
    /// If an error occurs after `start` has been sent (during the
    /// reply decode, sleep, or analyse), `cprof:stop` is still attempted
    /// before the error is returned. If the stop call itself also fails,
    /// the first error is returned.
    // erly-no-badrpc-check: the leading match dispatches on Result<Term, _>
    // (transport error vs raw reply Term). The badrpc check on the success
    // path lives in `extract_count` (called immediately after) and in
    // `sample_after_start`; no term-level match on `start_reply` happens
    // here.
    pub async fn sample(
        &self,
        scope: &CprofScope,
        duration: Duration,
    ) -> Result<CprofAnalysis, CprofTokioClientError> {
        if duration.is_zero() {
            return Err(CprofTokioClientError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }

        // Step 1: start. The RPC round-trip completes before extract_count
        // inspects the reply, so breakpoints may be installed even when
        // extract_count rejects a malformed reply. Any post-step-1 failure
        // must attempt cprof:stop to avoid leaving breakpoints installed.
        let start_env = encode_start_call(scope).map_err(CprofTokioClientError::WireEncode)?;
        let start_label = start_env.label;
        let start_reply = match self.0.run_rpc(start_env).await {
            Ok(reply) => reply,
            Err(e) => {
                // `NodeDown` and `RpcTimeout` mean the start request reached
                // the async driver and the remote may have installed
                // breakpoints before the failure. Attempt a best-effort stop;
                // if the driver already closed, that cleanup request cannot
                // cross the closed command channel.
                //
                // `Adapter` and `DriverGone` mean the async driver is not in
                // a state where this handle can send cleanup. Preserve the
                // original failure instead of masking it with another call.
                //
                // OTP: `cprof:start/*` installs breakpoints as soon as the
                // BIF executes on the remote; they persist until
                // `cprof:stop/0` or BEAM restart.
                if matches!(
                    e,
                    CprofTokioClientError::NodeDown { .. }
                        | CprofTokioClientError::RpcTimeout { .. }
                ) {
                    let _ = self.0.run_rpc(encode_stop_call()).await;
                }
                return Err(e);
            }
        };
        if let Err(e) = extract_count(start_reply, start_label) {
            // Best-effort cleanup; preserve the original error.
            let _ = self.0.run_rpc(encode_stop_call()).await;
            return Err(e);
        }

        // Steps 2-3: sleep and analyse.
        let analyse_result = self.sample_after_start(duration).await;

        // Step 4: stop -- always attempted so breakpoints are removed.
        let _ = self.0.run_rpc(encode_stop_call()).await;

        analyse_result
    }

    /// Steps 2-3 of `sample`, executed after `cprof:start` has confirmed
    /// breakpoints are installed.
    // erly-no-badrpc-check: matches on Result<Term,_> first; is_badrpc is called
    // inside the Ok(reply) arm before any term-level match -- ordering is correct.
    async fn sample_after_start(
        &self,
        duration: Duration,
    ) -> Result<CprofAnalysis, CprofTokioClientError> {
        // Step 2: sleep remotely for the measurement window.
        let duration_ms = duration_to_ms(duration);
        let sleep_env = encode_sleep_call(duration_ms);
        let sleep_result = self
            .0
            .run_rpc_with_timeout(sleep_env, sample_sleep_timeout(duration))
            .await;

        // Step 3: analyse only if sleep succeeded.
        match sleep_result {
            Ok(sleep_reply) => {
                if let Some(reason) = is_badrpc(&sleep_reply) {
                    Err(CprofTokioClientError::BadRpc {
                        call: "timer:sleep/1",
                        reason: Box::new(reason.clone()),
                    })
                } else {
                    let reply = self.0.run_rpc(encode_analyse0_call()).await;
                    reply.and_then(|r| decode_analyse_reply(r, "cprof:analyse/0"))
                }
            }
            Err(e) => Err(e),
        }
    }
}

// ---------------------------------------------------------------------------
// Reply decoding helpers
// ---------------------------------------------------------------------------

/// Decode an integer count reply from `start/*`, `stop/0`, or `restart/0`.
fn extract_count(reply: Term, call: &'static str) -> Result<u64, CprofTokioClientError> {
    if let Some(reason) = is_badrpc(&reply) {
        return Err(CprofTokioClientError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    use erly_etf::Sign;
    match reply {
        Term::SmallInteger(n) => Ok(n as u64),
        Term::Integer(n) if n >= 0 => Ok(n as u64),
        Term::BigInt(ref bi) if bi.sign == Sign::Negative => {
            Err(CprofTokioClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            })
        }
        Term::BigInt(ref bi) => {
            // Delegate reconstruction to the canonical helper in erly-cprof.
            // bigint_to_u64 rejects digit lists wider than 8 bytes (overflow).
            bigint_to_u64(bi, call).map_err(|_| CprofTokioClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            })
        }
        other => Err(CprofTokioClientError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

/// Decode the reply from `cprof:analyse/*` via `erly_cprof::parse_term`.
fn decode_analyse_reply(
    reply: Term,
    call: &'static str,
) -> Result<CprofAnalysis, CprofTokioClientError> {
    if let Some(reason) = is_badrpc(&reply) {
        return Err(CprofTokioClientError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match &reply {
        Term::Tuple(_) => {}
        _ => {
            return Err(CprofTokioClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            });
        }
    }
    parse_term(reply).map_err(|source| CprofTokioClientError::Decode { call, source })
}
