//! `MsaccLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_msacc::{MsaccData, parse_term};
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::NodeName;

use crate::error::MsaccLiveError;
use crate::wire::{RpcEnvelope, encode_available_call, encode_start_call, encode_stats_call};
use rizer_erldist_blocking::Adapter;

/// Default envelope timeout for `available` and `stats` calls.
///
/// For `sample(duration)` the per-call deadline is
/// `DEFAULT_RPC_TIMEOUT + duration`.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node that snapshots microstate
/// accounting via `msacc:available/0`, `msacc:start/1`, and
/// `msacc:stats/0`.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default
/// [`DistConnection`] adapter via [`MsaccLive::connect`].
pub struct MsaccLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
}

impl MsaccLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for snapshots.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, MsaccLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(MsaccLiveError::Connect)?;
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

impl<A: Adapter> MsaccLive<A> {
    /// Build a `MsaccLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`MsaccLive::connect`].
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

    /// Explicit close. Equivalent to letting `MsaccLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    /// Probe `msacc:available/0`.
    ///
    /// Returns `true` if microstate accounting is available on the remote
    /// node, `false` otherwise. Useful before `sample` / `stats` to avoid
    /// a stats call against a node where microstate accounting was disabled
    /// at boot.
    pub fn available(&mut self) -> Result<bool, MsaccLiveError> {
        let env = encode_available_call();
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        match &reply {
            Term::Atom(a) if a.as_str() == "true" => Ok(true),
            Term::Atom(a) if a.as_str() == "false" => Ok(false),
            _ => Err(MsaccLiveError::UnexpectedReply {
                call: "msacc:available",
                term: Box::new(reply),
            }),
        }
    }

    /// Run a controlled measurement window via `msacc:start(Tmo)` and
    /// return the resulting `msacc:stats/0` snapshot.
    ///
    /// The remote BEAM blocks for `duration`; the per-call RPC timeout
    /// is the underlying envelope timeout (5s default) plus `duration`.
    /// Returns [`MsaccData`] of kind [`MsaccKind::Data`].
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected with
    /// [`MsaccLiveError::InvalidWindow`] without sending any RPC.
    pub fn sample(&mut self, duration: Duration) -> Result<MsaccData, MsaccLiveError> {
        if duration.is_zero() {
            return Err(MsaccLiveError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }

        let duration_ms = duration_to_ms(duration);
        let start_env = encode_start_call(duration_ms);

        let start_reply = self.run_rpc(start_env, sample_start_timeout(duration))?;
        match &start_reply {
            Term::Atom(a) if a.as_str() == "true" => {}
            _ => {
                return Err(MsaccLiveError::UnexpectedReply {
                    call: "msacc:start",
                    term: Box::new(start_reply),
                });
            }
        }

        // Follow with a stats() call to collect the results.
        let stats_env = encode_stats_call();
        let stats_reply = self.run_rpc(stats_env, DEFAULT_RPC_TIMEOUT)?;
        decode_stats_reply(stats_reply)
    }

    /// Read the current accounting data without starting a window
    /// (pure `msacc:stats/0`).
    ///
    /// Useful when accounting was already running on the remote and the
    /// consumer just wants a snapshot. Returns [`MsaccData`] of kind
    /// [`MsaccKind::Data`].
    pub fn stats(&mut self) -> Result<MsaccData, MsaccLiveError> {
        let env = encode_stats_call();
        let reply = self.run_rpc(env, DEFAULT_RPC_TIMEOUT)?;
        decode_stats_reply(reply)
    }

    /// Drive one RPC round-trip through the adapter with a caller-supplied
    /// deadline extension.
    fn run_rpc(&mut self, env: RpcEnvelope, timeout: Duration) -> Result<Term, MsaccLiveError> {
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
// Reply decoding
// ---------------------------------------------------------------------------

/// Decode the reply from `msacc:stats/0`.
///
/// Per Behavioural Guarantee 6: `stats/0` returns the list of msacc maps
/// directly -- no `{ok, _}` envelope. Anything that is not a proper list
/// (or `Nil` for an empty result) is `UnexpectedReply`. A list that fails
/// `rizer_msacc::parse_term` maps to `Decode`.
fn decode_stats_reply(reply: Term) -> Result<MsaccData, MsaccLiveError> {
    match &reply {
        Term::Nil => {}
        Term::List { tail, .. } if matches!(tail.as_ref(), Term::Nil) => {}
        _ => {
            return Err(MsaccLiveError::UnexpectedReply {
                call: "msacc:stats",
                term: Box::new(reply),
            });
        }
    }
    parse_term(reply).map_err(|source| MsaccLiveError::Decode {
        call: "msacc:stats",
        source,
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Compute the per-call `run_rpc` timeout for the `msacc:start/1` leg
/// of a `sample(duration)` call. The remote BIF blocks for `duration`,
/// so the deadline must include it on top of the base envelope budget;
/// otherwise any window above `DEFAULT_RPC_TIMEOUT` would always trip
/// `RpcTimeout`.
///
/// Used both by `sample()` (production) and by the window-arithmetic
/// tests via `_internals`.
pub fn sample_start_timeout(duration: Duration) -> Duration {
    DEFAULT_RPC_TIMEOUT + duration
}

/// Convert a `Duration` to milliseconds, rounding up so any non-zero
/// duration produces a non-zero ms value.
///
/// `as_millis` truncates, which would silently turn a sub-millisecond
/// window into a 0 ms `msacc:start(0)` call -- a useless measurement
/// that bypasses the [`MsaccLiveError::InvalidWindow`] guard. Ceiling
/// rounding keeps `sample(any_nonzero_duration)` consistent with the
/// guard's intent.
pub fn duration_to_ms(d: Duration) -> u64 {
    let nanos = d.as_nanos();
    let ms_u128 = nanos.div_ceil(1_000_000);
    if ms_u128 > u64::MAX as u128 {
        u64::MAX
    } else {
        ms_u128 as u64
    }
}

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), MsaccLiveError> {
    adapter
        .send(msg)
        .map_err(|e| MsaccLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, MsaccLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| MsaccLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    total_timeout: Duration,
) -> Result<Term, MsaccLiveError> {
    let deadline = Instant::now() + total_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(MsaccLiveError::RpcTimeout { call: label });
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
                    return Err(MsaccLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(MsaccLiveError::NodeDown { call: label }),
        }
    }
}
