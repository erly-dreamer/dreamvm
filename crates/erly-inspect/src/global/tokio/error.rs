//! Error type for the async `global` wrapper.
//!
//! Mirrors `erly-global-blocking::GlobalClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and `BlockingError` with the
//! `From<DriveError<A::Error>>` bound required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::global::GlobalError;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// GlobalClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`GlobalClient`](crate::global::tokio::GlobalClient).
#[derive(Debug, thiserror::Error)]
pub enum GlobalClientError {
    /// Connect / dist-handshake failure during
    /// [`GlobalClient::connect`](crate::global::tokio::GlobalClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// Lifted from `erly_inspect::global::GlobalError::BadRpc`; see that type for
    /// the full OTP source reference.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// `global:sync/0,1` returned `{error, Reason}`.
    #[error("global synchronization failed in {call}: {reason:?}")]
    SyncFailed {
        /// The sync call and arity.
        call: &'static str,
        /// The reason preserved from OTP.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (e.g. a non-list from
    /// `registered_names`, or a non-pid/non-undefined from `whereis_name`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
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
// From<DriveError<E>> -- required by AsyncClient<A, GlobalClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for GlobalClientError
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

// ---------------------------------------------------------------------------
// From<GlobalError>
// ---------------------------------------------------------------------------

impl From<GlobalError> for GlobalClientError {
    fn from(e: GlobalError) -> Self {
        match e {
            GlobalError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            GlobalError::SyncFailed { call, reason } => Self::SyncFailed { call, reason },
            GlobalError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
        }
    }
}

impl From<SpawnNotNegotiated> for GlobalClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        GlobalClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = GlobalClientError::RpcTimeout {
            call: "global:registered_names",
        };
        assert!(err.to_string().contains("global:registered_names"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = GlobalClientError::NodeDown {
            call: "global:whereis_name",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("global:whereis_name"));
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

        let err = GlobalClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_global_error_lifts_bad_rpc() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let reason = Box::new(Term::Atom(Atom::from_utf8(b"nodedown").unwrap()));
        let codec_err = GlobalError::BadRpc {
            call: "global:registered_names",
            reason: reason.clone(),
        };
        let live_err: GlobalClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                GlobalClientError::BadRpc {
                    call: "global:registered_names",
                    ..
                }
            ),
            "expected BadRpc, got {live_err:?}"
        );
    }

    #[test]
    fn from_global_error_lifts_sync_failed() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let codec_err = GlobalError::SyncFailed {
            call: "global:sync/1",
            reason: Box::new(Term::Atom(Atom::known("bad_config"))),
        };
        let live_err: GlobalClientError = codec_err.into();
        assert!(matches!(
            live_err,
            GlobalClientError::SyncFailed {
                call: "global:sync/1",
                ..
            }
        ));
    }

    #[test]
    fn from_global_error_flattens_unexpected_reply() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let codec_err = GlobalError::UnexpectedReply {
            call: "global:registered_names",
            term: Box::new(Term::Atom(Atom::from_utf8(b"badrpc").unwrap())),
        };
        let live_err: GlobalClientError = codec_err.into();
        match live_err {
            GlobalClientError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "global:registered_names");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = GlobalClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, GlobalClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: GlobalClientError = DriveError::<
            dreamvm_test_support::otp_harness::mock_async::MockAsyncError,
        >::SpawnNotNegotiated {
            label: "erpc_call",
        }
        .into();
        assert!(
            matches!(err, GlobalClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: GlobalClientError =
            DriveError::<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>::Timeout {
                label: "test",
                timeout: Duration::from_secs(1),
            }
            .into();
        assert!(
            matches!(err, GlobalClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        use crate::deps::erly_rpc_tokio::ClosedReason;
        let err: GlobalClientError =
            DriveError::<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>::NodeDown {
                label: "test",
                reason: ClosedReason::ConnectionClosed,
            }
            .into();
        assert!(
            matches!(err, GlobalClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = GlobalClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
