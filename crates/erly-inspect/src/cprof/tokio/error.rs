//! Error type for the async cprof tokio wrapper.
//!
//! Mirrors `erly_inspect::cprof::blocking::CprofClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError` impl
//! with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_cprof::CprofError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use erly_etf::Term;

// ---------------------------------------------------------------------------
// CprofTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`CprofTokioClient`](crate::cprof::tokio::CprofTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum CprofTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`CprofTokioClient::connect`](crate::cprof::tokio::CprofTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes, nodedown, and timeout
    /// failures in this shape (`rpc.erl:306-323`, `rpc.erl:540-563`).
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape.
    ///
    /// Fired when a call that is expected to return a count integer
    /// (`start`, `stop`, `restart`) or the typed `analyse` shape
    /// returns something else.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A `cprof:analyse/*` reply of the requested report family (the
    /// `{AllCallCount, ModList}` aggregate or the
    /// `{Mod, ModCallCount, FuncList}` single-module shape) whose inner
    /// module/function entries could not be parsed by `erly-trace`. A
    /// reply of the wrong top-level or report-family shape surfaces as
    /// [`UnexpectedReply`](CprofTokioClientError::UnexpectedReply)
    /// instead.
    #[error("decode failed for {call}: {source}")]
    Decode {
        /// The remote function whose reply could not be decoded.
        call: &'static str,
        /// The upstream decode error from `erly-trace`.
        #[source]
        source: CprofError,
    },

    /// `sample` rejected the request client-side without sending any RPC:
    /// a zero-length window (`timer:sleep/1` would accept it but counts
    /// accrue between the separate `start` and `stop` RPCs, not only
    /// during the sleep), or `CprofScope::OnLoad`, whose scoped teardown
    /// cannot remove the breakpoints the window installs (see
    /// `CprofTokioClient::sample`).
    #[error("invalid window for sample: {0}")]
    InvalidWindow(&'static str),

    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Wire-layer encoding failure. Surfaced when an argument cannot
    /// be expressed in the control's typed wire shape (e.g. an MFA
    /// arity above 255).
    #[error("wire encode failed: {0}")]
    WireEncode(#[source] crate::cprof::blocking::WireEncodeError),

    /// Round-trip exceeded the per-call timeout (window-aware for `sample`).
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
    },

    /// Dist channel closed before the reply arrived.
    ///
    /// Note: in the async tier, an adapter send error closes the driver and
    /// resolves outstanding calls with `CallOutcome::Closed` (the reason
    /// falls back to `ConnectionClosed` when no close event was observed),
    /// so transport-level failures surface as `NodeDown` rather than
    /// `Adapter` (unlike the blocking sibling, which surfaces them as
    /// `Adapter`).
    #[error("dist channel went down before {call} completed ({reason:?})")]
    NodeDown {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
        /// The dist-layer close reason captured by the drive loop.
        reason: ClosedReason,
    },

    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),

    /// The async driver task exited unexpectedly while the call was in flight.
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone {
        /// The remote call we were waiting for.
        call: &'static str,
    },
}

// ---------------------------------------------------------------------------
// From<DriveError<E>> -- required by AsyncClient<A, CprofTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for CprofTokioClientError
where
    E: StdError + Send + Sync + 'static,
{
    fn from(e: DriveError<E>) -> Self {
        match e {
            DriveError::Timeout { label, .. } => Self::RpcTimeout { call: label },
            DriveError::NodeDown { label, reason } => Self::NodeDown {
                call: label,
                reason,
            },
            DriveError::Adapter(e) => Self::Adapter(Box::new(e)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
            DriveError::SpawnNotNegotiated { label: _ } => {
                Self::SpawnNotNegotiated(SpawnNotNegotiated)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::Term;
    use erly_symbols::Atom;

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = CprofTokioClientError::UnexpectedReply {
            call: "cprof:start/0",
            term: Box::new(Term::Atom(Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("cprof:start/0"), "{msg}");
    }

    #[test]
    fn decode_wraps_upstream_source() {
        let source = CprofError::InvalidShape {
            detail: "test".to_string(),
        };
        let err = CprofTokioClientError::Decode {
            call: "cprof:analyse/0",
            source,
        };
        let msg = err.to_string();
        assert!(msg.contains("cprof:analyse/0"), "{msg}");
        let chained = StdError::source(&err).expect("Decode must expose its source");
        assert!(
            matches!(chained.downcast_ref::<CprofError>(), Some(CprofError::InvalidShape { detail }) if detail == "test"),
            "unexpected source: {chained}"
        );
    }

    #[test]
    fn invalid_window_displays_message() {
        let err = CprofTokioClientError::InvalidWindow("sample requires a non-zero window");
        let msg = err.to_string();
        assert!(msg.contains("non-zero"), "{msg}");
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = CprofTokioClientError::RpcTimeout {
            call: "cprof:analyse/0",
        };
        assert!(err.to_string().contains("cprof:analyse/0"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = CprofTokioClientError::NodeDown {
            call: "cprof:stop/0",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("cprof:stop/0"));
    }

    #[test]
    fn adapter_error_wraps_box() {
        #[derive(Debug)]
        struct MockErr;
        impl std::fmt::Display for MockErr {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "mock adapter err")
            }
        }
        impl std::error::Error for MockErr {}

        let err = CprofTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = CprofTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: CprofTokioClientError =
            DriveError::<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>::Timeout {
                label: "test",
                timeout: Duration::from_secs(1),
            }
            .into();
        assert!(
            matches!(err, CprofTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        use crate::deps::erly_rpc_tokio::ClosedReason;
        let err: CprofTokioClientError =
            DriveError::<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>::NodeDown {
                label: "test",
                reason: ClosedReason::ConnectionClosed,
            }
            .into();
        assert!(
            matches!(err, CprofTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_adapter_maps_to_adapter() {
        let err: CprofTokioClientError = DriveError::Adapter(
            dreamvm_test_support::otp_harness::mock_async::MockAsyncError("adapter fail"),
        )
        .into();
        assert!(
            matches!(err, CprofTokioClientError::Adapter(_)),
            "expected Adapter, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_driver_gone_maps_to_driver_gone() {
        let err: CprofTokioClientError = DriveError::<
            dreamvm_test_support::otp_harness::mock_async::MockAsyncError,
        >::DriverGone {
            label: "cprof:start/0",
        }
        .into();
        assert!(
            matches!(err, CprofTokioClientError::DriverGone { .. }),
            "expected DriverGone, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: CprofTokioClientError = DriveError::<
            dreamvm_test_support::otp_harness::mock_async::MockAsyncError,
        >::SpawnNotNegotiated {
            label: "erpc_call",
        }
        .into();
        assert!(
            matches!(err, CprofTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_displays_message() {
        let err =
            CprofTokioClientError::SpawnNotNegotiated(crate::deps::erly_rpc::SpawnNotNegotiated);
        let msg = err.to_string();
        assert!(
            msg.contains("spawn flag not negotiated"),
            "expected 'spawn flag not negotiated' in display, got {msg}"
        );
    }

    #[test]
    fn wire_encode_error_displays_message() {
        let err = CprofTokioClientError::WireEncode(
            crate::cprof::blocking::WireEncodeError::ArityOutOfRange { arity: 256 },
        );
        let msg = err.to_string();
        assert!(
            msg.contains("wire encode failed"),
            "expected 'wire encode failed' in display, got {msg}"
        );
    }
}
