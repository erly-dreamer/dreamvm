//! Error type for the async `pg` wrapper.
//!
//! Mirrors `erly_inspect::pg::blocking::PgClientError`, replacing `DistBlockingError`
//! with `DistTokioError` and `BlockingError` with the
//! `From<DriveError<A::Error>>` bound required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::pg::PgError;
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// PgClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`PgClient`](crate::pg::tokio::PgClient).
#[derive(Debug, thiserror::Error)]
pub enum PgClientError {
    /// Connect / dist-handshake failure during
    /// [`PgClient::connect`](crate::pg::tokio::PgClient::connect).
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
    /// `rpcify_exception/1` lines 540-563).
    ///
    /// For `which_groups`, the `{badrpc, {'EXIT', {badarg, _}}}` shape also
    /// surfaces here (unknown scope: `pg.erl` lines 411-413 has no
    /// `try`/`catch` around its `ets:match` call).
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

    /// An element of the member list was not a `Pid`.
    #[error("decode failed for member in {call}: {got}")]
    DecodeMember {
        /// The remote call whose reply contained the bad element.
        call: &'static str,
        /// Description of the unexpected element shape.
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
// From<DriveError<E>> -- required by AsyncClient<A, PgClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for PgClientError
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

impl From<SpawnNotNegotiated> for PgClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        PgClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// From<PgError>
// ---------------------------------------------------------------------------

impl From<PgError> for PgClientError {
    fn from(e: PgError) -> Self {
        match e {
            PgError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            PgError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            PgError::DecodeMember { call, got } => Self::DecodeMember { call, got },
        }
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
        let err = PgClientError::RpcTimeout {
            call: "pg:which_groups",
        };
        assert!(err.to_string().contains("pg:which_groups"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = PgClientError::NodeDown {
            call: "pg:get_members",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("pg:get_members"));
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

        let err = PgClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_pg_error_lifts_bad_rpc() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let reason = Box::new(Term::Atom(Atom::from_utf8(b"nodedown").unwrap()));
        let codec_err = PgError::BadRpc {
            call: "pg:which_groups",
            reason: reason.clone(),
        };
        let live_err: PgClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                PgClientError::BadRpc {
                    call: "pg:which_groups",
                    ..
                }
            ),
            "expected BadRpc, got {live_err:?}"
        );
    }

    #[test]
    fn from_pg_error_non_badrpc_goes_to_unexpected_reply() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let codec_err = PgError::UnexpectedReply {
            call: "pg:get_members",
            term: Box::new(Term::Atom(Atom::from_utf8(b"weird").unwrap())),
        };
        let live_err: PgClientError = codec_err.into();
        assert!(
            matches!(live_err, PgClientError::UnexpectedReply { .. }),
            "expected UnexpectedReply, got {live_err:?}"
        );
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: PgClientError =
            DriveError::<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>::Timeout {
                label: "test",
                timeout: Duration::from_secs(1),
            }
            .into();
        assert!(
            matches!(err, PgClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        use crate::deps::erly_rpc_tokio::ClosedReason;
        let err: PgClientError =
            DriveError::<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>::NodeDown {
                label: "test",
                reason: ClosedReason::ConnectionClosed,
            }
            .into();
        assert!(
            matches!(err, PgClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: PgClientError = DriveError::<
            dreamvm_test_support::otp_harness::mock_async::MockAsyncError,
        >::SpawnNotNegotiated {
            label: "erpc_call",
        }
        .into();
        assert!(
            matches!(err, PgClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = PgClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, PgClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = PgClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
