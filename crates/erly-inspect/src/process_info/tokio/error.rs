//! Error type for the async `process-info` tokio wrapper.
//!
//! Mirrors `erly-process-info-blocking::ProcessInfoClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError` impl
//! with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::DriveError;
use crate::process_info::{Item, ProcessInfoError};
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// ProcessInfoTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`ProcessInfoTokioClient`](crate::process_info::tokio::ProcessInfoTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum ProcessInfoTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`ProcessInfoTokioClient::connect`](crate::process_info::tokio::ProcessInfoTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// Lifted from `erly_inspect::process_info::ProcessInfoError::BadRpc`; see that
    /// type for the full OTP source reference.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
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
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Per-item decoder rejected the value.
    #[error("decode failed for item {item:?} in {call}: {got}")]
    DecodeItem {
        /// The remote call whose reply contained the bad item.
        call: &'static str,
        /// The item whose value was malformed.
        item: Item,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// An erpc entry point was invoked against an `Rpc` built with
    /// `spawn_negotiated = false`. erpc requires `DFLAG_SPAWN` to have
    /// been negotiated at the dist handshake; construct the `Rpc` via
    /// `Rpc::new(local, true)` only when the adapter's
    /// `negotiated_flags()` contains `DFlag::Spawn`.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Round-trip exceeded the per-call timeout.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote call we were waiting for.
        call: &'static str,
    },

    /// Dist channel closed before the reply arrived.
    #[error("dist channel went down before {call} completed: {reason:?}")]
    NodeDown {
        /// The remote call we were waiting for.
        call: &'static str,
        /// The resolved OTP nodedown reason.
        reason: crate::deps::erly_rpc_tokio::ClosedReason,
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
// From<DriveError<E>>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for ProcessInfoTokioClientError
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
            DriveError::SpawnNotNegotiated { .. } => Self::SpawnNotNegotiated(SpawnNotNegotiated),
        }
    }
}

impl From<SpawnNotNegotiated> for ProcessInfoTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        ProcessInfoTokioClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// From<ProcessInfoError>
// ---------------------------------------------------------------------------

impl From<ProcessInfoError> for ProcessInfoTokioClientError {
    fn from(e: ProcessInfoError) -> Self {
        match e {
            ProcessInfoError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            ProcessInfoError::UnexpectedReply { call, term } => {
                Self::UnexpectedReply { call, term }
            }
            ProcessInfoError::DecodeItem { call, item, got } => {
                Self::DecodeItem { call, item, got }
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
    use crate::deps::erly_rpc_tokio::ClosedReason;
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = ProcessInfoTokioClientError::RpcTimeout {
            call: "erlang:process_info",
        };
        assert!(err.to_string().contains("erlang:process_info"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = ProcessInfoTokioClientError::NodeDown {
            call: "erlang:processes",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("erlang:processes"));
    }

    #[test]
    fn adapter_error_wraps_box() {
        #[derive(Debug)]
        struct MockErr;
        impl std::fmt::Display for MockErr {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "mock adapter failure")
            }
        }
        impl std::error::Error for MockErr {}

        let err = ProcessInfoTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_process_info_error_lifts_bad_rpc() {
        use erly_symbols::Atom;
        let codec_err = ProcessInfoError::BadRpc {
            call: "erlang:process_info",
            reason: Box::new(Term::Atom(Atom::from_utf8(b"nodedown").unwrap())),
        };
        let live_err: ProcessInfoTokioClientError = codec_err.into();
        match live_err {
            ProcessInfoTokioClientError::BadRpc { call, .. } => {
                assert_eq!(call, "erlang:process_info");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: ProcessInfoTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, ProcessInfoTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: ProcessInfoTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, ProcessInfoTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: ProcessInfoTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, ProcessInfoTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = ProcessInfoTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(
            err,
            ProcessInfoTokioClientError::SpawnNotNegotiated(_)
        ));
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = ProcessInfoTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
