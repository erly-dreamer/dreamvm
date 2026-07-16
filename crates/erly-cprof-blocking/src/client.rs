//! `CprofClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_cprof::{CprofAnalysis, bigint_to_u64, parse_term};
use erly_erldist::HandshakeIdentity;
use erly_erldist::PeerInfo;
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_etf::Term;
use erly_rpc::{Rpc, is_badrpc};
use erly_rpc_blocking::{BlockingClient, DEFAULT_RPC_TIMEOUT};
use erly_symbols::NodeName;

use crate::error::CprofClientError;
use crate::scope::CprofScope;
use crate::wire::{
    encode_analyse0_call, encode_analyse1_call, encode_analyse2_call, encode_pause_call,
    encode_restart_call, encode_restart_scoped_call, encode_sleep_call, encode_start_call,
    encode_stop_call, encode_stop_scoped_call,
};
use erly_symbols::Atom;

/// A live connection to a remote BEAM node for call-count profiling via
/// `cprof:start/*`, `cprof:pause/*`, `cprof:analyse/*`, `cprof:stop/0`,
/// and `cprof:restart/0`.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed `cprof` query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`DistConnection`] adapter via [`CprofClient::connect`].
///
/// ## Lifecycle
///
/// The typical profiling session is either the `sample` sugar (start,
/// sleep remotely, analyse, stop in one call) or the fine-grained
/// sequence: [`start`], do some work on the remote, [`analyse`],
/// [`stop`]. Call [`restart`] between passes to zero counters without
/// removing breakpoints.
///
/// [`start`]: CprofClient::start
/// [`analyse`]: CprofClient::analyse
/// [`stop`]: CprofClient::stop
/// [`restart`]: CprofClient::restart
pub struct CprofClient<A: Adapter = DistConnection>(BlockingClient<A, CprofClientError>);

impl CprofClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for call-count profiling.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, CprofClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> CprofClient<A> {
    /// Build a `CprofClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses [`CprofClient::connect`] when the caller already
    /// holds an authenticated `(adapter, rpc, peer_info)` triple:
    /// chain several client constructors on a single connection
    /// without re-running EPMD lookup + dist handshake. Also the entry
    /// point tests use to drive the lifecycle through a recording
    /// `erly_otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.0.peer()
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`CprofClientError::RpcTimeout`]).
    /// Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the default per-call RPC timeout. Tool builders tune this to
    /// their deployment: a short timeout for interactive use, a longer
    /// one for slow operations. Applies to fine-grained cprof calls and
    /// the start/analyse/stop legs of [`CprofClient::sample`]. The
    /// sample `timer:sleep/1` leg uses its own window-aware timeout.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// Explicit close. Equivalent to letting `CprofClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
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
    pub fn start(&mut self, scope: &CprofScope) -> Result<u64, CprofClientError> {
        let env = encode_start_call(scope)?;
        let label = env.label;
        let reply = self.0.run_rpc(env)?;
        extract_count(reply, label)
    }

    /// Collect call-count data via `cprof:analyse/0`.
    ///
    /// Returns a [`CprofAnalysis`] covering all loaded modules that had
    /// at least one call, sorted by descending call count. Equivalent to
    /// `cprof:analyse(1)` on the remote (minimum call count of 1).
    ///
    /// Reference: `cprof.erl` `analyse/0` (line 310).
    pub fn analyse(&mut self) -> Result<CprofAnalysis, CprofClientError> {
        let reply = self.0.run_rpc(encode_analyse0_call())?;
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
    /// [`analyse`]: CprofClient::analyse
    pub fn analyse_limit(&mut self, limit: u32) -> Result<CprofAnalysis, CprofClientError> {
        let reply = self.0.run_rpc(encode_analyse1_call(limit))?;
        decode_analyse_reply(reply, "cprof:analyse/1")
    }

    /// Collect call-count data for a single module via `cprof:analyse(Mod, Limit)`.
    ///
    /// Returns a single-module [`CprofAnalysis`]. Functions with fewer than
    /// `limit` calls are excluded from the function list but included in
    /// `mod_call_count`.
    ///
    /// Reference: `cprof.erl` `analyse/2` (line 373).
    pub fn analyse_module(
        &mut self,
        module: &Atom,
        limit: u32,
    ) -> Result<CprofAnalysis, CprofClientError> {
        let reply = self.0.run_rpc(encode_analyse2_call(module, limit))?;
        decode_analyse_reply(reply, "cprof:analyse/2")
    }

    /// Disable all call-count breakpoints via `cprof:stop/0`.
    ///
    /// Returns the number of functions that had breakpoints removed
    /// (same semantics as OTP's return value).
    ///
    /// Reference: `cprof.erl` `stop/0` (line 133).
    pub fn stop(&mut self) -> Result<u64, CprofClientError> {
        let reply = self.0.run_rpc(encode_stop_call())?;
        extract_count(reply, "cprof:stop/0")
    }

    /// Zero all running call-count counters via `cprof:restart/0`.
    ///
    /// Resets counters to zero without removing breakpoints. Useful
    /// between profiling passes when the same scope is being re-profiled.
    /// Returns the number of functions whose counters were reset.
    ///
    /// Reference: `cprof.erl` `restart/0` (line 187).
    pub fn restart(&mut self) -> Result<u64, CprofClientError> {
        let reply = self.0.run_rpc(encode_restart_call())?;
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
    /// [`start`]: CprofClient::start
    /// [`stop`]: CprofClient::stop
    /// [`restart`]: CprofClient::restart
    pub fn pause(&mut self, scope: &CprofScope) -> Result<u64, CprofClientError> {
        let env = encode_pause_call(scope)?;
        let label = env.label;
        let reply = self.0.run_rpc(env)?;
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
    /// [`start`]: CprofClient::start
    /// [`stop`]: CprofClient::stop
    pub fn stop_scoped(&mut self, scope: &CprofScope) -> Result<u64, CprofClientError> {
        let env = encode_stop_scoped_call(scope)?;
        let label = env.label;
        let reply = self.0.run_rpc(env)?;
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
    /// [`start`]: CprofClient::start
    /// [`pause`]: CprofClient::pause
    /// [`restart`]: CprofClient::restart
    pub fn restart_scoped(&mut self, scope: &CprofScope) -> Result<u64, CprofClientError> {
        let env = encode_restart_scoped_call(scope)?;
        let label = env.label;
        let reply = self.0.run_rpc(env)?;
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
    /// [`CprofClientError::InvalidWindow`] without sending any RPC.
    ///
    /// If an error occurs after `start` has been sent (during the reply
    /// wait, reply decode, sleep, or analyse), `cprof:stop` is still
    /// attempted before the error is returned. If the shared RPC client
    /// has already observed `NodeDown`, that cleanup attempt returns the
    /// cached closed-state error without sending another message. This
    /// covers:
    /// - Failures after `start`'s message reached the adapter
    ///   (`NodeDown`, `RpcTimeout`, or `Adapter` from polling / response
    ///   traffic): the remote may have installed breakpoints before the
    ///   failure, so best-effort stop is attempted.
    /// - Reply decode failures: `stop` is attempted as with the above.
    /// - Initial adapter send failures (`Adapter` error): the `start` message
    ///   never reached the remote, so no cleanup is needed.
    ///
    /// If the stop call itself also fails, the first error is returned.
    // erly-no-badrpc-check: the first `match` is on Result<Term, _> (transport
    // outcome), not on the Term shape. is_badrpc runs inside extract_count and
    // sample_after_start before any term-shape match.
    pub fn sample(
        &mut self,
        scope: &CprofScope,
        duration: Duration,
    ) -> Result<CprofAnalysis, CprofClientError> {
        if duration.is_zero() {
            return Err(CprofClientError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }

        // Step 1: start. The RPC round-trip completes before extract_count
        // inspects the reply, so breakpoints may be installed even when
        // extract_count rejects a malformed reply. Any post-step-1 failure
        // must attempt cprof:stop to avoid leaving breakpoints installed.
        let start_env = encode_start_call(scope)?;
        let start_label = start_env.label;
        let start_reply = match self.0.run_rpc_observing_send(start_env) {
            Ok(reply) => reply,
            Err(e) => {
                // If the start request reached the adapter, the remote may
                // have installed breakpoints before the failure. Attempt a
                // best-effort stop to avoid leaving breakpoints installed.
                // Local send failures do not need cleanup because no remote
                // state could have changed.
                //
                // OTP: `cprof:start/*` installs breakpoints as soon as the
                // BIF executes on the remote; they persist until
                // `cprof:stop/0` or BEAM restart.
                let request_sent = e.request_sent();
                let e = e.into_error();
                if request_sent {
                    let _ = self.0.run_rpc(encode_stop_call());
                }
                return Err(e);
            }
        };
        // start/* returns the count of instrumented functions as a non-neg int.
        // Any non-integer reply is unexpected.
        if let Err(e) = extract_count(start_reply, start_label) {
            // Best-effort cleanup; preserve the original error.
            let _ = self.0.run_rpc(encode_stop_call());
            return Err(e);
        }

        // Steps 2-3: run inside a helper so the borrow on `self` does not
        // conflict with the cleanup call below.
        let analyse_result = self.sample_after_start(duration);

        // Step 4: stop -- always attempted so breakpoints are removed.
        let _stop_reply = self.0.run_rpc(encode_stop_call());
        // Ignore stop errors; the original failure is more informative.

        analyse_result
    }

    /// Steps 2-3 of `sample`, executed after `cprof:start` has confirmed
    /// breakpoints are installed.
    ///
    /// Extracted so `sample` can call `cprof:stop` unconditionally after
    /// this helper returns, regardless of outcome, without a nested closure
    /// borrowing `self` mutably twice.
    // erly-no-badrpc-check: matches on Result<Term,_> first; is_badrpc is called
    // inside the Ok(reply) arm before any term-level match -- ordering is correct.
    fn sample_after_start(
        &mut self,
        duration: Duration,
    ) -> Result<CprofAnalysis, CprofClientError> {
        // Step 2: sleep remotely for the measurement window.
        // The sleep step needs a larger timeout (base + window) so the deadline
        // is not exhausted by the window itself; pass it per-call.
        let duration_ms = duration_to_ms(duration);
        let sleep_env = encode_sleep_call(duration_ms);
        let sleep_result = self
            .0
            .run_rpc_with_timeout(sleep_env, sample_sleep_timeout(duration));

        // Step 3: analyse only if sleep succeeded.
        match sleep_result {
            Ok(sleep_reply) => {
                if let Some(reason) = is_badrpc(&sleep_reply) {
                    Err(CprofClientError::BadRpc {
                        call: "timer:sleep/1",
                        reason: Box::new(reason.clone()),
                    })
                } else {
                    let reply = self.0.run_rpc(encode_analyse0_call());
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
///
/// OTP returns a non-negative integer (number of functions with breakpoints).
/// Small values arrive as `SmallInteger`; larger values as `Integer`. The
/// practical ceiling is the total number of loaded functions, which fits
/// comfortably in `u64`.
fn extract_count(reply: Term, call: &'static str) -> Result<u64, CprofClientError> {
    if let Some(reason) = is_badrpc(&reply) {
        return Err(CprofClientError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    use erly_etf::Sign;
    match reply {
        Term::SmallInteger(n) => Ok(n as u64),
        Term::Integer(n) if n >= 0 => Ok(n as u64),
        Term::BigInt(ref bi) if bi.sign == Sign::Negative => {
            Err(CprofClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            })
        }
        Term::BigInt(ref bi) => {
            // Delegate reconstruction to the canonical helper in erly-cprof.
            // bigint_to_u64 rejects digit lists wider than 8 bytes (overflow).
            bigint_to_u64(bi, call).map_err(|_| CprofClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            })
        }
        other => Err(CprofClientError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

/// Decode the reply from `cprof:analyse/*` via `erly_cprof::parse_term`.
///
/// `analyse/0` and `analyse/1` return `{AllCallCount, ModList}`.
/// `analyse/2` returns `{Mod, ModCallCount, FuncList}`.
/// Both shapes are handled by `parse_term`. Any other term shape is
/// `UnexpectedReply`; a valid shape that fails parse is `Decode`.
fn decode_analyse_reply(
    reply: Term,
    call: &'static str,
) -> Result<CprofAnalysis, CprofClientError> {
    if let Some(reason) = is_badrpc(&reply) {
        return Err(CprofClientError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match &reply {
        Term::Tuple(_) => {}
        _ => {
            return Err(CprofClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            });
        }
    }
    parse_term(reply).map_err(|source| CprofClientError::Decode { call, source })
}

// ---------------------------------------------------------------------------
// Internal helpers (also exported via _internals for tests)
// ---------------------------------------------------------------------------

/// Compute the per-call timeout for the `timer:sleep/1` leg of `sample`.
///
/// The remote blocks for `duration`; the deadline must include it on top
/// of the base envelope budget, otherwise any window above 5s would always
/// trip `RpcTimeout`. This intentionally uses the crate default base rather
/// than the client's configured default RPC timeout.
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
