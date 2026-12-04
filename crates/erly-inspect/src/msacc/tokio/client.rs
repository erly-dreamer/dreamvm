//! `MsaccTokioClient` connection type and async BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_msacc::{MsaccData, MsaccError, MsaccKind, parse_term};
use crate::deps::erly_rpc::{LocalCaller, Rpc, take_badrpc_reason};
use crate::deps::erly_rpc_tokio::{AsyncClient, DEFAULT_RPC_TIMEOUT, ShutdownResult};
use erly_etf::Term;
use erly_symbols::NodeName;

use crate::msacc::tokio::error::MsaccTokioClientError;
use crate::msacc::tokio::wire::{encode_available_call, encode_start_call, encode_stats_call};

/// An async connection to a remote BEAM node that snapshots microstate
/// accounting via `msacc:available/0`, `msacc:start/1`, and
/// `msacc:stats/0`.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed msacc query surface. Generic over the control-plane adapter so tests
/// can substitute a recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`MsaccTokioClient::connect`].
pub struct MsaccTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, MsaccTokioClientError>,
    PeerInfo,
);

impl MsaccTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for snapshots.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`].
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, MsaccTokioClientError> {
        // Validate the local caller identity before any network I/O so a
        // zero-creation identity fails typed and local, matching the other
        // tokio clients in this crate.
        let lc = LocalCaller::try_from(local).map_err(MsaccTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(MsaccTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> MsaccTokioClient<A> {
    /// Build a `MsaccTokioClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses [`MsaccTokioClient::connect`] when the caller already
    /// holds an authenticated `(adapter, rpc, peer_info)` triple: chain
    /// several client constructors on a single connection without
    /// re-running EPMD lookup + dist handshake. Also the entry point
    /// tests use to drive the lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`MsaccTokioClientError::RpcTimeout`]).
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

    /// Probe `msacc:available/0`.
    ///
    /// Returns `true` if microstate accounting is available on the remote
    /// node, `false` otherwise. Useful before `sample` / `stats` to avoid
    /// a stats call against a node where microstate accounting was disabled
    /// at boot.
    pub async fn available(&self) -> Result<bool, MsaccTokioClientError> {
        let call = "msacc:available";
        let mut reply = self.0.run_rpc(encode_available_call()).await?;
        if let Some(reason) = take_badrpc_reason(&mut reply) {
            return Err(MsaccTokioClientError::BadRpc {
                call,
                reason: Box::new(reason),
            });
        }
        match &reply {
            Term::Atom(a) if a.as_str() == "true" => Ok(true),
            Term::Atom(a) if a.as_str() == "false" => Ok(false),
            _ => Err(MsaccTokioClientError::UnexpectedReply {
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
    /// Returns [`MsaccData`] of kind [`MsaccKind::Data`](crate::msacc::tokio::MsaccKind::Data).
    ///
    /// `duration` must be non-zero; `Duration::ZERO` is rejected with
    /// [`MsaccTokioClientError::InvalidWindow`] without sending any RPC.
    pub async fn sample(&self, duration: Duration) -> Result<MsaccData, MsaccTokioClientError> {
        if duration.is_zero() {
            return Err(MsaccTokioClientError::InvalidWindow(
                "sample requires a non-zero window",
            ));
        }

        let duration_ms = duration_to_ms(duration);

        // The start/1 leg blocks on the remote for `duration`; extend the
        // deadline accordingly so any non-trivial window does not trip
        // RpcTimeout before the remote has finished.
        let mut start_reply = self
            .0
            .run_rpc_with_timeout(
                encode_start_call(duration_ms),
                sample_start_timeout(duration),
            )
            .await?;

        let start_call = "msacc:start";
        if let Some(reason) = take_badrpc_reason(&mut start_reply) {
            return Err(MsaccTokioClientError::BadRpc {
                call: start_call,
                reason: Box::new(reason),
            });
        }
        match &start_reply {
            Term::Atom(a) if a.as_str() == "true" => {}
            _ => {
                return Err(MsaccTokioClientError::UnexpectedReply {
                    call: start_call,
                    term: Box::new(start_reply),
                });
            }
        }

        // Follow with a stats() call to collect the results.
        let stats_reply = self.0.run_rpc(encode_stats_call()).await?;
        decode_stats_reply(stats_reply)
    }

    /// Read the current accounting data without starting a window
    /// (pure `msacc:stats/0`).
    ///
    /// Useful when accounting was already running on the remote and the
    /// caller just wants a snapshot. Returns [`MsaccData`] of kind
    /// [`MsaccKind::Data`](crate::msacc::tokio::MsaccKind::Data).
    pub async fn stats(&self) -> Result<MsaccData, MsaccTokioClientError> {
        let reply = self.0.run_rpc(encode_stats_call()).await?;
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
fn decode_stats_reply(mut reply: Term) -> Result<MsaccData, MsaccTokioClientError> {
    let call = "msacc:stats";
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(MsaccTokioClientError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Nil => {}
        Term::List { tail, .. } if matches!(tail.as_ref(), Term::Nil) => {}
        _ => {
            return Err(MsaccTokioClientError::UnexpectedReply {
                call,
                term: Box::new(reply),
            });
        }
    }
    let data =
        parse_term(reply).map_err(|source| MsaccTokioClientError::Decode { call, source })?;
    if data.kind() != MsaccKind::Data {
        return Err(MsaccTokioClientError::Decode {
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
        return Err(MsaccTokioClientError::Decode {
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

/// Compute the per-call `run_rpc_with_timeout` deadline for the
/// `msacc:start/1` leg of a `sample(duration)` call. The remote BIF
/// blocks for `duration`, so the deadline must include it on top of the
/// fixed base budget; otherwise any window above the default
/// `rpc_timeout` would always trip `RpcTimeout`. The addition saturates
/// at `Duration::MAX`: an unrepresentable budget means "wait as long as
/// representable", matching [`duration_to_ms`]'s clamp.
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
/// that bypasses the [`MsaccTokioClientError::InvalidWindow`] guard.
/// Ceiling rounding keeps `sample(any_nonzero_duration)` consistent
/// with the guard's intent.
pub fn duration_to_ms(d: Duration) -> u64 {
    let nanos = d.as_nanos();
    let ms_u128 = nanos.div_ceil(1_000_000);
    if ms_u128 > u64::MAX as u128 {
        u64::MAX
    } else {
        ms_u128 as u64
    }
}
