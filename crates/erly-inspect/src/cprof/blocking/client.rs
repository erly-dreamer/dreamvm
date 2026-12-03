//! `CprofClient` connection type and BIF wrappers.

use std::time::Duration;

use crate::deps::erly_cprof::{CprofAnalysis, parse_term};
use crate::deps::erly_erldist::HandshakeIdentity;
use crate::deps::erly_erldist::PeerInfo;
use crate::deps::erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use crate::deps::erly_rpc::{Rpc, take_badrpc_reason};
use crate::deps::erly_rpc_blocking::BlockingClient;
use erly_etf::{Term, term_to_u64};
use erly_symbols::NodeName;

use crate::cprof::blocking::error::CprofClientError;
use crate::cprof::blocking::scope::CprofScope;
use crate::cprof::blocking::wire::{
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
    /// Validates the local caller identity first (rejecting
    /// `creation == 0` before any network I/O), performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::blocking::connect`],
    /// then feeds the validated identity and the negotiated flags to
    /// the RPC state machine.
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
    /// Takes ownership of an existing adapter to wire a non-default
    /// transport (TLS, bespoke), or to chain several client
    /// constructors over one already-authenticated
    /// `(adapter, rpc, peer_info)` triple without re-running EPMD
    /// lookup + dist handshake. `peer_info` is the handshake-validated
    /// remote identity; it is stored as-is and served by
    /// [`CprofClient::peer`]. Also the entry point tests use to drive
    /// the lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock::MockAdapter`.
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
    /// surfaced for symmetry with `erly_dist::blocking::DistConnection`.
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
    /// `cprof:analyse(1)` on the remote (minimum call count of 1). The
    /// reply must be the aggregate report; a single-module report
    /// surfaces as [`CprofClientError::UnexpectedReply`].
    ///
    /// Reference: `cprof.erl` `analyse/0` (line 310).
    pub fn analyse(&mut self) -> Result<CprofAnalysis, CprofClientError> {
        let reply = self.0.run_rpc(encode_analyse0_call())?;
        decode_analyse_reply(reply, "cprof:analyse/0", None)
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
        decode_analyse_reply(reply, "cprof:analyse/1", None)
    }

    /// Collect call-count data for a single module via `cprof:analyse(Mod, Limit)`.
    ///
    /// Returns a single-module [`CprofAnalysis`]. Functions with fewer than
    /// `limit` calls are excluded from the function list but included in
    /// `mod_call_count`. The reply must be `analyse/2`'s report for exactly
    /// `module`: an aggregate report, or a report naming a different
    /// module, surfaces as [`CprofClientError::UnexpectedReply`].
    ///
    /// Reference: `cprof.erl` `analyse/2` (line 373).
    pub fn analyse_module(
        &mut self,
        module: &Atom,
        limit: u32,
    ) -> Result<CprofAnalysis, CprofClientError> {
        let reply = self.0.run_rpc(encode_analyse2_call(module, limit))?;
        decode_analyse_reply(reply, "cprof:analyse/2", Some(module))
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
    /// - `All`              -> `cprof:pause/0`: freezes counters for all
    ///   currently-loaded functions and disables tracing of future loads
    ///   (OTP runs `tr(on_load, false)`).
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
    /// The scoped counterpart of [`stop`](CprofClient::stop), which is
    /// `cprof:stop/0` only. Use this to tear down a single module or
    /// function's breakpoints, the teardown symmetry to scoped
    /// [`start`](CprofClient::start).
    ///
    /// Scopes share the node-wide module/MFA counters: cprof breakpoints
    /// are `erlang:trace_pattern` call-count flags, and OTP keeps one per
    /// function with no session state. A `Module(m)` stop runs
    /// `tr({M,'_','_'}, false)` (OTP `cprof.erl` `stop/1`), which clears
    /// every counter in `m`, including an `Mfa` counter previously
    /// started inside `m` by another scope. Scopes overlap by design;
    /// teardown is per-scope, not per-session.
    ///
    /// The scope maps to the appropriate arity, exactly as [`start`]:
    /// - `All`              -> `cprof:stop/0`: clears every module's
    ///   counters and the future-load (`on_load`) selector
    ///   (`tr({'_','_','_'}, false)` + `tr(on_load, false)`).
    /// - `OnLoad`           -> `cprof:stop/1`: only the future-load selector.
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
    /// 4. `cprof:stop(scope)`: remove this sample's breakpoints.
    ///
    /// The remote process running `timer:sleep/1` blocks for `duration`
    /// (the rest of the peer keeps running); the per-call RPC timeout for
    /// that step is `DEFAULT_RPC_TIMEOUT + duration` so the deadline is
    /// not exhausted by the window itself.
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected with
    /// [`CprofClientError::InvalidWindow`] without sending any RPC.
    ///
    /// `CprofScope::OnLoad` is also rejected with
    /// [`CprofClientError::InvalidWindow`] without sending any RPC: the
    /// scoped teardown would be `cprof:stop({on_load})`, which is only
    /// `tr(on_load, false)` (OTP `cprof.erl` `stop/1`). That disables the
    /// future-load hook but removes no breakpoints, so every module loaded
    /// *during* the window stays instrumented. Profile an on-load window
    /// with the fine-grained [`start`](CprofClient::start) /
    /// [`stop`](CprofClient::stop) controls instead.
    ///
    /// If an error occurs after `start` has been sent (during the reply
    /// wait, reply decode, sleep, or analyse), `cprof:stop(scope)` is
    /// still attempted before the error is returned. If the shared RPC
    /// client has already observed `NodeDown`, that cleanup attempt
    /// returns the cached closed-state error without sending another
    /// message. This covers:
    /// - Failures after `start`'s message reached the adapter
    ///   (`NodeDown`, `RpcTimeout`, or `Adapter` from polling / response
    ///   traffic): the remote may have installed breakpoints before the
    ///   failure, so best-effort stop is attempted.
    /// - Reply decode failures: `stop` is attempted as with the above.
    /// - Initial adapter send failures (`Adapter` error): custody is
    ///   still reported as sent (the driver commits the encoded request
    ///   before the flush that failed), so the cleanup is attempted and
    ///   its own failure stays silent.
    ///
    /// The teardown uses the scoped `cprof:stop(scope)`, the counterpart
    /// of the `start(scope)` this sample issued. The `Module`,
    /// `Function`, and `Mfa` scopes touch only their matching counters,
    /// but scopes share the node-wide module/MFA counters (see
    /// [`stop_scoped`](CprofClient::stop_scoped)), so a `Module(m)`
    /// sample's teardown also clears any `Mfa` counter running inside
    /// `m`, and an `All` sample maps to `cprof:stop/0`, which clears
    /// every module's counters and the peer's future-load (`on_load`)
    /// selector (`cprof.erl` `stop/0` = `tr({'_','_','_'}, false) +
    /// `tr(on_load, false)`).
    ///
    /// A failed stop after a successful analysis surfaces as the returned
    /// error: the teardown could not be confirmed, so the scope's state
    /// is unknown to the caller (OTP may have already removed the
    /// counters before the reply was lost, or they may still be
    /// installed; resolving that requires a fresh look at the peer).
    /// When the measurement itself failed, the measurement error
    /// outranks the stop outcome.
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
        // `cprof:stop({on_load})` is only `tr(on_load, false)`: it turns the
        // future-load hook off and removes no breakpoints, so modules loaded
        // during the window would stay instrumented after the sample.
        // Rejected before any RPC so the peer never enters that state.
        if matches!(scope, CprofScope::OnLoad) {
            return Err(CprofClientError::InvalidWindow(
                "sample cannot use CprofScope::OnLoad: the scoped teardown \
                 cprof:stop({on_load}) leaves modules loaded during the \
                 window instrumented",
            ));
        }

        // Step 1: start. The RPC round-trip completes before extract_count
        // inspects the reply, so breakpoints may be installed even when
        // extract_count rejects a malformed reply. Any post-step-1 failure
        // must attempt cprof:stop to avoid leaving breakpoints installed.
        let start_env = encode_start_call(scope)?;
        let start_label = start_env.label;
        // The teardown envelope is the scoped counterpart of the start
        // above; an unscoped stop/0 would also remove other sessions'
        // breakpoints and the peer's on_load selector.
        let stop_env = encode_stop_scoped_call(scope)?;
        let stop_label = stop_env.label;
        let start_reply = match self.0.run_rpc_observing_send(start_env) {
            Ok(reply) => reply,
            Err(e) => {
                // If the start request reached the adapter, the remote may
                // have installed breakpoints before the failure. Attempt a
                // best-effort stop to avoid leaving breakpoints installed.
                //
                // OTP: `cprof:start/*` installs breakpoints as soon as the
                // BIF executes on the remote; they persist until
                // `cprof:stop/*` or BEAM restart.
                let request_sent = e.request_sent();
                let e = e.into_error();
                if request_sent {
                    let _ = self.0.run_rpc(stop_env.clone());
                }
                return Err(e);
            }
        };
        // start/* returns the count of instrumented functions as a non-neg int.
        // Any non-integer reply is unexpected.
        if let Err(e) = extract_count(start_reply, start_label) {
            // Best-effort cleanup; preserve the original error.
            let _ = self.0.run_rpc(stop_env.clone());
            return Err(e);
        }

        // Steps 2-3: run inside a helper so the borrow on `self` does not
        // conflict with the cleanup call below.
        let analyse_result = self.sample_after_start(duration);

        // Step 4: stop(scope), always attempted so this sample's
        // breakpoints are removed. The measurement error outranks the
        // cleanup outcome; a failed stop after a successful analysis
        // surfaces, because an unacknowledged teardown leaves the scope's
        // state unconfirmed (the reply may have been lost after OTP
        // already removed the counters).
        let stop_result = self.0.run_rpc(stop_env);
        match analyse_result {
            Err(e) => Err(e),
            Ok(analysis) => {
                stop_result.and_then(|reply| extract_count(reply, stop_label))?;
                Ok(analysis)
            }
        }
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
            Ok(mut sleep_reply) => {
                if let Some(reason) = take_badrpc_reason(&mut sleep_reply) {
                    Err(CprofClientError::BadRpc {
                        call: "timer:sleep/1",
                        reason: Box::new(reason),
                    })
                } else if matches!(&sleep_reply, Term::Atom(a) if a.as_str() == "ok") {
                    let reply = self.0.run_rpc(encode_analyse0_call());
                    reply.and_then(|r| decode_analyse_reply(r, "cprof:analyse/0", None))
                } else {
                    // OTP `timer:sleep/1` returns the atom `ok` when the
                    // window elapses (`timer.erl` `sleep/1`); any other
                    // delivered reply is not a window acknowledgement.
                    Err(CprofClientError::UnexpectedReply {
                        call: "timer:sleep/1",
                        term: Box::new(sleep_reply),
                    })
                }
            }
            Err(e) => Err(e),
        }
    }
}

// ---------------------------------------------------------------------------
// Reply decoding helpers
// ---------------------------------------------------------------------------

/// Decode an integer count reply from any `start`, `stop`, `restart`, or
/// `pause` control call, unscoped or scoped.
///
/// OTP returns a non-negative integer (number of functions with breakpoints).
/// The practical ceiling is the total number of loaded functions, which fits
/// comfortably in `u64`; the exact admitted term shapes are listed on the
/// `term_to_u64` call below.
fn extract_count(mut reply: Term, call: &'static str) -> Result<u64, CprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CprofClientError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    // `term_to_u64` is the canonical integer extractor: it accepts
    // `SmallInteger`, non-negative `Integer`, and non-negative `BigInt`
    // that fits in 8 little-endian digits, and returns `None` for every
    // other shape (negative sign, over-wide magnitude, non-integer).
    term_to_u64(&reply).ok_or_else(|| CprofClientError::UnexpectedReply {
        call,
        term: Box::new(reply),
    })
}

/// Decode the reply from a `cprof:analyse/*` call via
/// `erly_trace::cprof::parse_term`, bound to the report family the call
/// requested.
///
/// `expected_module` selects the family: `None` requires the aggregate
/// `{AllCallCount, ModList}` 2-tuple (`analyse/0`, `analyse/1`);
/// `Some(module)` requires the single-module `{Mod, ModCallCount,
/// FuncList}` 3-tuple for exactly `module` (`analyse/2`). The offline
/// parser in `erly-trace` keeps accepting both shapes for recorded
/// input, but a live wrapper must not return a report the call did not
/// ask for: any other tuple shape is `UnexpectedReply`, and a shape of
/// the right family that fails to parse is `Decode`.
fn decode_analyse_reply(
    mut reply: Term,
    call: &'static str,
    expected_module: Option<&Atom>,
) -> Result<CprofAnalysis, CprofClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CprofClientError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let family_matches = match (&reply, expected_module) {
        (Term::Tuple(fields), None) => fields.len() == 2,
        (Term::Tuple(fields), Some(want)) => {
            fields.len() == 3 && matches!(&fields[0], Term::Atom(m) if m == want)
        }
        _ => false,
    };
    if !family_matches {
        return Err(CprofClientError::UnexpectedReply {
            call,
            term: Box::new(reply),
        });
    }
    parse_term(reply).map_err(|source| CprofClientError::Decode { call, source })
}

// ---------------------------------------------------------------------------
// Internal helpers (also exported via _internals for tests)
// ---------------------------------------------------------------------------

/// Compute the per-call timeout for the `timer:sleep/1` leg of `sample`.
///
/// The remote sleep worker blocks for `duration`; the deadline must include
/// it on top of the base envelope budget, otherwise any window above 5s
/// would always trip `RpcTimeout`. This intentionally uses the crate default
/// base rather than the client's configured default RPC timeout.
use crate::cprof::blocking::_internals::{duration_to_ms, sample_sleep_timeout};
