//! `MsaccClient` connection type and BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::HandshakeIdentity;
use crate::deps::erly_erldist::PeerInfo;
use crate::deps::erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use crate::deps::erly_msacc::{MsaccData, MsaccError, MsaccKind, parse_term};
use crate::deps::erly_rpc::{Rpc, take_badrpc_reason};
use crate::deps::erly_rpc_blocking::{BlockingClient, DEFAULT_RPC_TIMEOUT};
use erly_etf::Term;
use erly_symbols::NodeName;

use crate::msacc::blocking::error::MsaccClientError;
use crate::msacc::blocking::wire::{encode_available_call, encode_start_call, encode_stats_call};

/// A live connection to a remote BEAM node that snapshots microstate
/// accounting via `msacc:available/0`, `msacc:start/1`, and
/// `msacc:stats/0`.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed msacc query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses
/// the default [`DistConnection`] adapter via [`MsaccClient::connect`].
pub struct MsaccClient<A: Adapter = DistConnection>(BlockingClient<A, MsaccClientError>);

impl MsaccClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for snapshots.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_dist::blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, MsaccClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> MsaccClient<A> {
    /// Build a `MsaccClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses [`MsaccClient::connect`] when the caller already holds
    /// an authenticated `(adapter, rpc, peer_info)` triple: chain
    /// several client constructors on a single connection without
    /// re-running EPMD lookup + dist handshake. Also the entry point
    /// tests use to drive the lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`MsaccClientError::RpcTimeout`]).
    /// Defaults to 5s. The `msacc:start/1` leg of
    /// [`sample`](Self::sample) uses the fixed `DEFAULT_RPC_TIMEOUT +
    /// duration` budget instead, independent of this setting.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    /// The `msacc:start/1` leg of [`sample`](Self::sample) uses the fixed
    /// `DEFAULT_RPC_TIMEOUT + duration` budget instead, independent of
    /// this setting.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.0.peer()
    }

    /// Explicit close. Equivalent to letting `MsaccClient` drop;
    /// surfaced for symmetry with `erly_dist::blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    /// Probe `msacc:available/0`.
    ///
    /// Returns `true` if microstate accounting is available on the remote
    /// node, `false` otherwise. Useful before `sample` / `stats` to avoid
    /// a stats call against a node where microstate accounting was disabled
    /// at boot.
    pub fn available(&mut self) -> Result<bool, MsaccClientError> {
        let call = "msacc:available";
        let mut reply = self.0.run_rpc(encode_available_call())?;
        if let Some(reason) = take_badrpc_reason(&mut reply) {
            return Err(MsaccClientError::BadRpc {
                call,
                reason: Box::new(reason),
            });
        }
        match &reply {
            Term::Atom(a) if a.as_str() == "true" => Ok(true),
            Term::Atom(a) if a.as_str() == "false" => Ok(false),
            _ => Err(MsaccClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            }),
        }
    }

    /// Run a controlled measurement window via `msacc:start(Tmo)` and
    /// return the resulting `msacc:stats/0` snapshot.
    ///
    /// The remote BEAM blocks for `duration`; the per-call RPC timeout
    /// for the start leg is the fixed `DEFAULT_RPC_TIMEOUT + duration`
    /// budget, independent of the configured per-call timeout.
    /// Returns [`MsaccData`] of kind [`MsaccKind::Data`](crate::msacc::blocking::MsaccKind::Data).
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected with
    /// [`MsaccClientError::InvalidWindow`] without sending any RPC.
    pub fn sample(&mut self, duration: Duration) -> Result<MsaccData, MsaccClientError> {
        if duration.is_zero() {
            return Err(MsaccClientError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }

        let duration_ms = duration_to_ms(duration);

        // The start/1 leg blocks on the remote for `duration`; extend the
        // deadline accordingly (per-call) so any non-trivial window does not
        // trip RpcTimeout before the remote has finished.
        let mut start_reply = self.0.run_rpc_with_timeout(
            encode_start_call(duration_ms),
            sample_start_timeout(duration),
        )?;

        let start_call = "msacc:start";
        if let Some(reason) = take_badrpc_reason(&mut start_reply) {
            return Err(MsaccClientError::BadRpc {
                call: start_call,
                reason: Box::new(reason),
            });
        }
        match &start_reply {
            Term::Atom(a) if a.as_str() == "true" => {}
            _ => {
                return Err(MsaccClientError::UnexpectedReply {
                    call: start_call,
                    term: Box::new(start_reply),
                });
            }
        }

        // Follow with a stats() call to collect the results.
        let stats_reply = self.0.run_rpc(encode_stats_call())?;
        decode_stats_reply(stats_reply)
    }

    /// Read the current accounting data without starting a window
    /// (pure `msacc:stats/0`).
    ///
    /// Useful when accounting was already running on the remote and the
    /// caller just wants a snapshot. Returns [`MsaccData`] of kind
    /// [`MsaccKind::Data`](crate::msacc::blocking::MsaccKind::Data).
    pub fn stats(&mut self) -> Result<MsaccData, MsaccClientError> {
        let reply = self.0.run_rpc(encode_stats_call())?;
        decode_stats_reply(reply)
    }
}

// ---------------------------------------------------------------------------
// Reply decoding
// ---------------------------------------------------------------------------

/// Decode the reply from `msacc:stats/0`.
///
/// `stats/0` returns the list of msacc maps directly, with no `{ok, _}`
/// envelope. Anything that is not a proper list (or `Nil` for an empty
/// result) is `UnexpectedReply`. A list that fails
/// `erly_trace::msacc::parse_term` maps to `Decode`, as does a list the
/// shared offline parser accepts but whose rows are outside the live
/// `stats/0` contract (the parser also admits the wider offline result
/// domain, e.g. `msacc_stats` percentage rows).
fn decode_stats_reply(mut reply: Term) -> Result<MsaccData, MsaccClientError> {
    let call = "msacc:stats";
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(MsaccClientError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Nil => {}
        Term::List { tail, .. } if matches!(tail.as_ref(), Term::Nil) => {}
        _ => {
            return Err(MsaccClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            });
        }
    }
    let data = parse_term(reply).map_err(|source| MsaccClientError::Decode { call, source })?;
    if data.kind() != MsaccKind::Data {
        return Err(MsaccClientError::Decode {
            call,
            source: MsaccError::InvalidShape {
                detail: format!(
                    "live msacc:stats/0 reply carries {:?} rows; expected msacc_data",
                    data.kind()
                ),
            },
        });
    }
    // OTP's msacc:stats/0 emits one row per thread, each carrying its
    // `id` (msacc.erl strips ids only for type-merged stats/2 output).
    // The shared offline parser intentionally admits id-less rows, so the
    // live boundary rejects them here rather than publishing a row whose
    // thread identity is unknown.
    if data.threads().iter().any(|thread| thread.id.is_none()) {
        return Err(MsaccClientError::Decode {
            call,
            source: MsaccError::InvalidShape {
                detail: "live msacc:stats/0 reply carries rows without thread ids; \
                         expected one per-thread row"
                    .to_owned(),
            },
        });
    }
    // OTP's msacc:stats/0 emits one row per thread, each carrying its
    // `id` (msacc.erl strips ids only for type-merged stats/2 output).
    // The shared offline parser intentionally admits id-less rows, so the
    // live boundary rejects them here rather than publishing a row whose
    // thread identity is unknown.
    if data.threads().iter().any(|thread| thread.id.is_none()) {
        return Err(MsaccClientError::Decode {
            call,
            source: MsaccError::InvalidShape {
                detail: "live msacc:stats/0 reply carries rows without thread ids; \
                         expected one per-thread row"
                    .to_owned(),
            },
        });
    }
    Ok(data)
}

// ---------------------------------------------------------------------------
// Timeout helpers (public for _internals)
// ---------------------------------------------------------------------------

/// Compute the per-call `run_rpc` timeout for the `msacc:start/1` leg
/// of a `sample(duration)` call. The remote BIF blocks for `duration`,
/// so the deadline must include it on top of the fixed base budget;
/// otherwise any window above the default `rpc_timeout` would always trip
/// `RpcTimeout`. The addition saturates at `Duration::MAX`: an
/// unrepresentable budget means "wait as long as representable", matching
/// [`duration_to_ms`]'s clamp.
///
/// Used both by `sample()` (production) and by the window-arithmetic
/// tests via `_internals`.
pub fn sample_start_timeout(duration: Duration) -> Duration {
    DEFAULT_RPC_TIMEOUT.saturating_add(duration)
}

/// Convert a `Duration` to milliseconds, rounding up so any non-zero
/// duration produces a non-zero ms value.
///
/// `as_millis` truncates, which would silently turn a sub-millisecond
/// window into a 0 ms `msacc:start(0)` call, a useless measurement
/// that bypasses the [`MsaccClientError::InvalidWindow`] guard. Ceiling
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
