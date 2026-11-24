//! Error type for the async msacc tokio wrapper.
//!
//! Mirrors `erly-msacc-blocking::MsaccClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError` impl
//! with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_msacc::MsaccError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use erly_etf::Term;

// ---------------------------------------------------------------------------
// MsaccTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`MsaccTokioClient`](crate::msacc::tokio::MsaccTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum MsaccTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`MsaccTokioClient::connect`](crate::msacc::tokio::MsaccTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 540-563). The `reason` field preserves the
    /// full reason term so callers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    #[error("remote call returned {{badrpc, _}}: {call}: {reason:?}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Reply could not be decoded by `erly-msacc`.
    #[error("decode failed for {call}: {source}")]
    Decode {
        /// The remote function whose reply could not be decoded.
        call: &'static str,
        /// The upstream decode error.
        #[source]
        source: MsaccError,
    },

    /// Caller passed a `duration` of zero to `sample`; the BIF would
    /// accept it but produce a zero-window snapshot, which is almost
    /// certainly not what the caller intended.
    #[error("invalid window for sample: {0}")]
    InvalidWindow(&'static str),

    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Round-trip exceeded the per-call timeout (window-aware for `sample`).
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
    },

    /// Dist channel closed before the reply arrived.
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
// From<DriveError<E>> -- required by AsyncClient<A, MsaccTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for MsaccTokioClientError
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

impl From<SpawnNotNegotiated> for MsaccTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        MsaccTokioClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::erly_rpc_tokio::ClosedReason;
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = MsaccTokioClientError::UnexpectedReply {
            call: "msacc:available",
            term: Box::new(Term::Atom(erly_symbols::Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("msacc:available"), "{msg}");
    }

    #[test]
    fn decode_wraps_upstream_source() {
        let source = MsaccError::InvalidShape {
            detail: "test".to_string(),
        };
        let err = MsaccTokioClientError::Decode {
            call: "msacc:stats",
            source,
        };
        let msg = err.to_string();
        assert!(msg.contains("msacc:stats"), "{msg}");
    }

    #[test]
    fn invalid_window_displays_message() {
        let err = MsaccTokioClientError::InvalidWindow("sample requires a non-zero window");
        let msg = err.to_string();
        assert!(msg.contains("non-zero"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = MsaccTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, MsaccTokioClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = MsaccTokioClientError::RpcTimeout {
            call: "msacc:available",
        };
        assert!(err.to_string().contains("msacc:available"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = MsaccTokioClientError::NodeDown {
            call: "msacc:stats",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("msacc:stats"));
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

        let err = MsaccTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: MsaccTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, MsaccTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: MsaccTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, MsaccTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: MsaccTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, MsaccTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = MsaccTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
