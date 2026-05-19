//! `CprofLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_cprof::{CprofAnalysis, parse_term};
use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::NodeName;

use crate::error::CprofLiveError;
use crate::scope::CprofScope;
use crate::wire::{
    RpcEnvelope, encode_analyse0_call, encode_analyse1_call, encode_analyse2_call,
    encode_restart_call, encode_sleep_call, encode_start_call, encode_stop_call,
};
use rizer_erldist_blocking::Adapter;
use rizer_symbols::Atom;

/// Default envelope timeout for cprof BIF calls.
///
/// For `sample(scope, duration)` the per-call sleep deadline is
/// `DEFAULT_RPC_TIMEOUT + duration`.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for call-count profiling via
/// `cprof:start/*`, `cprof:analyse/*`, `cprof:stop/0`, and
/// `cprof:restart/0`.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`CprofLive::connect`].
///
/// ## Lifecycle
///
/// The typical profiling session is either the `sample` sugar (start,
/// sleep remotely, analyse, stop in one call) or the fine-grained
/// sequence: [`start`], do some work on the remote, [`analyse`],
/// [`stop`]. Call [`restart`] between passes to zero counters without
/// removing breakpoints.
///
/// [`start`]: CprofLive::start
/// [`analyse`]: CprofLive::analyse
/// [`stop`]: CprofLive::stop
/// [`restart`]: CprofLive::restart
pub struct CprofLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
}

impl CprofLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for call-count profiling.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, CprofLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(CprofLiveError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local)
            .expect("caller-supplied HandshakeIdentity must carry non-zero creation for distribution-tier RPC");
        let rpc = Rpc::new(lc, false);
        Ok(Self {
            adapter: conn,
            rpc,
            peer_info,
        })
    }
}

impl<A: Adapter> CprofLive<A> {
    /// Build a `CprofLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`CprofLive::connect`].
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

    /// Explicit close. Equivalent to letting `CprofLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    // -------------------------------------------------------------------------
    // Fine-grained controls
    // -------------------------------------------------------------------------

    /// Enable call-count breakpoints via `cprof:start/*`.
    ///
    /// The scope maps to the appropriate arity:
    /// - `All`              -> `cprof:start/0`: all modules + on_load.
    /// - `Module(m)`        -> `cprof:start/1`: all functions in `m`.
    /// - `Function(m, f)`   -> `cprof:start/2`: all arities of `m:f`.
    /// - `Mfa(m, f, a)`     -> `cprof:start/3`: exact `m:f/a`.
    ///
    /// Returns the number of matching functions that now have call-count
    /// breakpoints (same semantics as OTP's return value).
    ///
    /// Reference: `cprof.erl` `start/0` (line 72), `start/1` (line 84),
    /// `start/2` (line 107), `start/3` (line 122).
    pub fn start(&mut self, scope: &CprofScope) -> Result<u64, CprofLiveError> {
        let env = encode_start_call(scope)?;
        let label = env.label;
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        extract_count(reply, label)
    }

    /// Collect call-count data via `cprof:analyse/0`.
    ///
    /// Returns a [`CprofAnalysis`] covering all loaded modules that had
    /// at least one call, sorted by descending call count. Equivalent to
    /// `cprof:analyse(1)` on the remote (minimum call count of 1).
    ///
    /// Reference: `cprof.erl` `analyse/0` (line 310).
    pub fn analyse(&mut self) -> Result<CprofAnalysis, CprofLiveError> {
        let env = encode_analyse0_call();
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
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
    /// [`analyse`]: CprofLive::analyse
    pub fn analyse_limit(&mut self, limit: u32) -> Result<CprofAnalysis, CprofLiveError> {
        let env = encode_analyse1_call(limit);
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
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
    ) -> Result<CprofAnalysis, CprofLiveError> {
        let env = encode_analyse2_call(module, limit);
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        decode_analyse_reply(reply, "cprof:analyse/2")
    }

    /// Disable all call-count breakpoints via `cprof:stop/0`.
    ///
    /// Returns the number of functions that had breakpoints removed
    /// (same semantics as OTP's return value).
    ///
    /// Reference: `cprof.erl` `stop/0` (line 133).
    pub fn stop(&mut self) -> Result<u64, CprofLiveError> {
        let env = encode_stop_call();
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        extract_count(reply, "cprof:stop/0")
    }

    /// Zero all running call-count counters via `cprof:restart/0`.
    ///
    /// Resets counters to zero without removing breakpoints. Useful
    /// between profiling passes when the same scope is being re-profiled.
    /// Returns the number of functions whose counters were reset.
    ///
    /// Reference: `cprof.erl` `restart/0` (line 187).
    pub fn restart(&mut self) -> Result<u64, CprofLiveError> {
        let env = encode_restart_call();
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        extract_count(reply, "cprof:restart/0")
    }

    // -------------------------------------------------------------------------
    // Sample sugar
    // -------------------------------------------------------------------------

    /// Run a controlled measurement window and return call-count data.
    ///
    /// This is the ergonomic entry point for the common profiling pattern:
    /// 1. `cprof:start(scope)` -- enable breakpoints.
    /// 2. `timer:sleep(duration_ms)` -- let the remote accumulate counts.
    /// 3. `cprof:analyse/0` -- collect the data.
    /// 4. `cprof:stop/0` -- remove breakpoints.
    ///
    /// The remote BEAM blocks for `duration` during the sleep step; the
    /// per-call RPC timeout for that step is `DEFAULT_RPC_TIMEOUT +
    /// duration` so the deadline is not exhausted by the window itself.
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected with
    /// [`CprofLiveError::InvalidWindow`] without sending any RPC.
    ///
    /// If an error occurs after `start` has been sent (during sleep,
    /// analyse, or stop), stop is still attempted before the error is
    /// returned. If the stop call itself also fails, the first error is
    /// returned.
    pub fn sample(
        &mut self,
        scope: &CprofScope,
        duration: Duration,
    ) -> Result<CprofAnalysis, CprofLiveError> {
        if duration.is_zero() {
            return Err(CprofLiveError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }

        // Step 1: start
        let start_env = encode_start_call(scope)?;
        let start_label = start_env.label;
        let start_reply = self.run_rpc(start_env, DEFAULT_RPC_TIMEOUT)?;
        // start/* returns the count of instrumented functions as a non-neg int.
        // Any non-integer reply is unexpected.
        extract_count(start_reply, start_label)?;

        // Step 2: sleep remotely for the measurement window.
        let duration_ms = duration_to_ms(duration);
        let sleep_env = encode_sleep_call(duration_ms);
        let sleep_result = self.run_rpc(sleep_env, sample_sleep_timeout(duration));

        // Step 3: analyse only if sleep succeeded; stop is still attempted
        // regardless of analyse outcome.
        let analyse_result = match sleep_result {
            Ok(_) => {
                let env = encode_analyse0_call();
                let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT);
                reply.and_then(|r| decode_analyse_reply(r, "cprof:analyse/0"))
            }
            Err(e) => Err(e),
        };

        // Step 4: stop -- always attempted so breakpoints are removed.
        let stop_env = encode_stop_call();
        let _stop_reply = self.run_rpc(stop_env, DEFAULT_RPC_TIMEOUT);
        // Ignore stop errors; the original failure is more informative.

        analyse_result
    }

    // -------------------------------------------------------------------------
    // Internal
    // -------------------------------------------------------------------------

    fn run_rpc(&mut self, env: RpcEnvelope, timeout: Duration) -> Result<Term, CprofLiveError> {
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

/// Decode an integer count reply from `start/*`, `stop/0`, or `restart/0`.
///
/// OTP returns a non-negative integer (number of functions with breakpoints).
/// Small values arrive as `SmallInteger`; larger values as `Integer`. The
/// practical ceiling is the total number of loaded functions, which fits
/// comfortably in `u64`.
fn extract_count(reply: Term, call: &'static str) -> Result<u64, CprofLiveError> {
    use rizer_etf::Sign;
    match reply {
        Term::SmallInteger(n) => Ok(n as u64),
        Term::Integer(n) if n >= 0 => Ok(n as u64),
        Term::BigInt(ref bi) if bi.sign == Sign::Negative => Err(CprofLiveError::UnexpectedReply {
            call,
            term: Box::new(reply),
        }),
        Term::BigInt(ref bi) => {
            // Reject digit lists wider than 8 bytes (overflow u64).
            if bi.digits.len() > 8 {
                return Err(CprofLiveError::UnexpectedReply {
                    call,
                    term: Box::new(reply),
                });
            }
            // Little-endian base-256: shift each byte into position.
            let mut v: u64 = 0;
            for (i, &byte) in bi.digits.iter().enumerate() {
                v |= (byte as u64) << (8 * i);
            }
            Ok(v)
        }
        other => Err(CprofLiveError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

/// Decode the reply from `cprof:analyse/*` via `rizer_cprof::parse_term`.
///
/// `analyse/0` and `analyse/1` return `{AllCallCount, ModList}`.
/// `analyse/2` returns `{Mod, ModCallCount, FuncList}`.
/// Both shapes are handled by `parse_term`. Any other term shape is
/// `UnexpectedReply`; a valid shape that fails parse is `Decode`.
fn decode_analyse_reply(reply: Term, call: &'static str) -> Result<CprofAnalysis, CprofLiveError> {
    match &reply {
        Term::Tuple(_) => {}
        _ => {
            return Err(CprofLiveError::UnexpectedReply {
                call,
                term: Box::new(reply),
            });
        }
    }
    parse_term(reply).map_err(|source| CprofLiveError::Decode { call, source })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Compute the per-call timeout for the `timer:sleep/1` leg of `sample`.
///
/// The remote blocks for `duration`; the deadline must include it on top
/// of the base envelope budget, otherwise any window above 5s would always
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

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), CprofLiveError> {
    adapter
        .send(msg)
        .map_err(|e| CprofLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, CprofLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| CprofLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    total_timeout: Duration,
) -> Result<Term, CprofLiveError> {
    let deadline = Instant::now() + total_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(CprofLiveError::RpcTimeout { call: label });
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
                    return Err(CprofLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(CprofLiveError::NodeDown { call: label }),
        }
    }
}
