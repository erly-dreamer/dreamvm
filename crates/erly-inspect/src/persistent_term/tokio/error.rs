//! Error type for the async `persistent_term` tokio wrapper.
//!
//! Mirrors `erly-persistent-term-blocking::PersistentTermClientError`,
//! replacing `DistBlockingError` with `DistTokioError` and the `BlockingError`
//! impl with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::persistent_term::PersistentTermError;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// PersistentTermTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by
/// [`PersistentTermTokioClient`](crate::persistent_term::tokio::PersistentTermTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum PersistentTermTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`PersistentTermTokioClient::connect`](crate::persistent_term::tokio::PersistentTermTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// Lifted from `erly_inspect::persistent_term::PersistentTermError::BadRpc`; see
    /// that type for the full OTP source reference.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (e.g. a non-list from `get/0`, or a
    /// non-map from `info/0`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A required key was absent from the `info/0` map reply.
    #[error("missing required info key `{key}` in {call}")]
    MissingInfoKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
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
    #[error("dist channel went down before {call} completed ({reason:?})")]
    NodeDown {
        /// The remote call we were waiting for.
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
// From<DriveError<E>> -- required by AsyncClient<A, PersistentTermTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for PersistentTermTokioClientError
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

impl From<SpawnNotNegotiated> for PersistentTermTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        PersistentTermTokioClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// From<PersistentTermError>
// ---------------------------------------------------------------------------

impl From<PersistentTermError> for PersistentTermTokioClientError {
    fn from(e: PersistentTermError) -> Self {
        match e {
            PersistentTermError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            PersistentTermError::UnexpectedReply { call, term } => {
                Self::UnexpectedReply { call, term }
            }
            PersistentTermError::MissingInfoKey { call, key } => Self::MissingInfoKey { call, key },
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
        let err = PersistentTermTokioClientError::RpcTimeout {
            call: "persistent_term:get/0",
        };
        assert!(err.to_string().contains("persistent_term:get/0"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = PersistentTermTokioClientError::NodeDown {
            call: "persistent_term:info",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("persistent_term:info"));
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

        let err = PersistentTermTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_persistent_term_error_flattens_unexpected_reply() {
        use erly_symbols::Atom;
        let codec_err = PersistentTermError::UnexpectedReply {
            call: "persistent_term:get/0",
            term: Box::new(Term::Atom(Atom::from_utf8(b"badrpc").unwrap())),
        };
        let live_err: PersistentTermTokioClientError = codec_err.into();
        match live_err {
            PersistentTermTokioClientError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "persistent_term:get/0");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn from_persistent_term_error_flattens_missing_info_key() {
        let codec_err = PersistentTermError::MissingInfoKey {
            call: "persistent_term:info",
            key: "count",
        };
        let live_err: PersistentTermTokioClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                PersistentTermTokioClientError::MissingInfoKey { key: "count", .. }
            ),
            "expected MissingInfoKey(count), got {live_err:?}"
        );
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: PersistentTermTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, PersistentTermTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: PersistentTermTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, PersistentTermTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: PersistentTermTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, PersistentTermTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = PersistentTermTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(
            err,
            PersistentTermTokioClientError::SpawnNotNegotiated(_)
        ));
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = PersistentTermTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
