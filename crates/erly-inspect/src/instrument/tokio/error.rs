//! Error type for the async instrument tokio wrapper.
//!
//! Mirrors `erly-instrument-blocking::InstrumentClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError` impl
//! with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_instrument::InstrumentError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use erly_etf::Term;

// ---------------------------------------------------------------------------
// InstrumentTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`InstrumentTokioClient`](crate::instrument::tokio::InstrumentTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum InstrumentTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`InstrumentTokioClient::connect`](crate::instrument::tokio::InstrumentTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// RPC reply was an unexpected shape (not `{ok, _}` or
    /// `{error, not_enabled}`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed
        /// (e.g. `instrument:allocations`).
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Remote BIF returned `{error, not_enabled}`: the BEAM was not
    /// started with allocator instrumentation enabled.
    #[error("instrument BIF not enabled for {call}")]
    NotEnabled {
        /// The remote function that returned not_enabled.
        call: &'static str,
    },

    /// `{ok, Term}` reply could not be decoded by `erly-instrument`.
    #[error("decode failed for {call}: {source}")]
    Decode {
        /// The remote function whose reply could not be decoded.
        call: &'static str,
        /// The upstream decode error.
        #[source]
        source: InstrumentError,
    },

    /// The remote `rpc:call/4` returned a `{badrpc, Reason}` envelope
    /// indicating remote-side failure (system_limit, nodedown, BIF crash,
    /// etc.) per `rpc.erl::rpcify_exception/1` lines 540-563.
    #[error("remote call returned {{badrpc, _}}: {call}: {reason:?}")]
    BadRpc {
        /// The remote function whose call returned `{badrpc, Reason}`.
        call: &'static str,
        /// The `Reason` extracted from the `{badrpc, Reason}` tuple.
        /// Boxed so error variants stay small.
        reason: Box<Term>,
    },

    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Round-trip exceeded the per-call timeout.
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

    /// The async driver task ended while the call was in flight.
    ///
    /// This can come from a task panic, explicit shutdown, or the command
    /// channel closing before the pending call received a reply.
    #[error("async driver task ended during {call}")]
    DriverGone {
        /// The remote call we were waiting for.
        call: &'static str,
    },
}

// ---------------------------------------------------------------------------
// From<DriveError<E>> -- required by AsyncClient<A, InstrumentTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for InstrumentTokioClientError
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

impl From<SpawnNotNegotiated> for InstrumentTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        InstrumentTokioClientError::SpawnNotNegotiated(e)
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
        let err = InstrumentTokioClientError::UnexpectedReply {
            call: "instrument:allocations",
            term: Box::new(Term::Atom(erly_symbols::Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("instrument:allocations"), "{msg}");
    }

    #[test]
    fn not_enabled_displays_call_name() {
        let err = InstrumentTokioClientError::NotEnabled {
            call: "instrument:allocations",
        };
        let msg = err.to_string();
        assert!(msg.contains("instrument:allocations"), "{msg}");
    }

    #[test]
    fn decode_wraps_upstream_source() {
        let source = InstrumentError::NotEnabled;
        let err = InstrumentTokioClientError::Decode {
            call: "instrument:carriers",
            source,
        };
        let msg = err.to_string();
        assert!(msg.contains("instrument:carriers"), "{msg}");
    }

    #[test]
    fn badrpc_displays_call_name() {
        let err = InstrumentTokioClientError::BadRpc {
            call: "instrument:allocations",
            reason: Box::new(Term::Atom(erly_symbols::Atom::known("nodedown"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("instrument:allocations"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = InstrumentTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(
            err,
            InstrumentTokioClientError::SpawnNotNegotiated(_)
        ));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = InstrumentTokioClientError::RpcTimeout {
            call: "instrument:allocations",
        };
        assert!(err.to_string().contains("instrument:allocations"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = InstrumentTokioClientError::NodeDown {
            call: "instrument:carriers",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("instrument:carriers"));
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

        let err = InstrumentTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: InstrumentTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, InstrumentTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: InstrumentTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, InstrumentTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_adapter_maps_to_adapter() {
        let err: InstrumentTokioClientError =
            DriveError::Adapter(MockAsyncError("adapter fail")).into();
        assert!(
            matches!(err, InstrumentTokioClientError::Adapter(_)),
            "expected Adapter, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_driver_gone_maps_to_driver_gone() {
        let err: InstrumentTokioClientError = DriveError::<MockAsyncError>::DriverGone {
            label: "instrument:allocations",
        }
        .into();
        assert!(
            matches!(
                err,
                InstrumentTokioClientError::DriverGone {
                    call: "instrument:allocations"
                }
            ),
            "expected DriverGone, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: InstrumentTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, InstrumentTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = InstrumentTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
