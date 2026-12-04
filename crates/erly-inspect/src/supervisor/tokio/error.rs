//! Error type for the async `supervisor` wrapper.
//!
//! Mirrors `erly_inspect::supervisor::blocking::SupervisorClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and `BlockingError` with the
//! `From<DriveError<A::Error>>` bound required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::supervisor::SupervisorError;
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// SupervisorClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`SupervisorClient`](crate::supervisor::tokio::SupervisorClient).
#[derive(Debug, thiserror::Error)]
pub enum SupervisorClientError {
    /// Connect / dist-handshake failure during
    /// [`SupervisorClient::connect`](crate::supervisor::tokio::SupervisorClient::connect).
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
    /// shape (`rpc.erl::execute_call/3` lines 306-323). Propagated from
    /// `erly_inspect::supervisor::SupervisorError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (e.g. a non-list from
    /// `which_children`, or a non-proplist from `count_children`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A child entry in the `which_children` reply was malformed.
    #[error("malformed child entry in {call}: got {got:?}")]
    DecodeChild {
        /// The remote call whose child entry was malformed.
        call: &'static str,
        /// A description of the offending term.
        got: TermDescription,
    },

    /// A required counter key was absent from the `count_children` proplist.
    #[error("missing required counter key `{key}` in {call}")]
    MissingCountKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
    },

    /// A counter value in the `count_children` proplist was present but had
    /// an unexpected shape (not a non-negative integer).
    #[error("malformed count value for key `{key}` in {call}: got {got:?}")]
    MalformedCountValue {
        /// The remote call whose reply contained the malformed value.
        call: &'static str,
        /// The key whose value was malformed.
        key: &'static str,
        /// A description of the offending term.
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

    /// A child-mutating BIF (`restart_child`, `terminate_child`,
    /// `delete_child`) or the `which_child` query returned a documented
    /// `{error, Reason}`; for `which_child` this covers the implemented
    /// `simple_one_for_one` strategy refusal (`supervisor.erl:1182-1185`).
    /// Mirrors `SupervisorError::ChildMutationFailed`.
    #[error("{call} failed: {reason:?}")]
    ChildMutationFailed {
        /// The remote call.
        call: &'static str,
        /// The typed failure reason from OTP.
        reason: crate::supervisor::ChildMutationReason,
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
// From<DriveError<E>> -- required by AsyncClient<A, SupervisorClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for SupervisorClientError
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

impl From<SpawnNotNegotiated> for SupervisorClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        SupervisorClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// From<SupervisorError>
// ---------------------------------------------------------------------------

impl From<SupervisorError> for SupervisorClientError {
    fn from(e: SupervisorError) -> Self {
        match e {
            SupervisorError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            SupervisorError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            SupervisorError::DecodeChild { call, got } => Self::DecodeChild { call, got },
            SupervisorError::MissingCountKey { call, key } => Self::MissingCountKey { call, key },
            SupervisorError::MalformedCountValue { call, key, got } => {
                Self::MalformedCountValue { call, key, got }
            }
            SupervisorError::ChildMutationFailed { call, reason } => {
                Self::ChildMutationFailed { call, reason }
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

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = SupervisorClientError::RpcTimeout {
            call: "supervisor:which_children",
        };
        assert!(err.to_string().contains("supervisor:which_children"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = SupervisorClientError::NodeDown {
            call: "supervisor:count_children",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("supervisor:count_children"));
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

        let err = SupervisorClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_supervisor_error_flattens_bad_rpc() {
        use dreamvm_test_support::otp_harness::mock_async::mock_rpc as async_mock_rpc;
        let _ = async_mock_rpc; // confirm import compiles
        use erly_etf::Term;
        use erly_symbols::Atom;
        let codec_err = SupervisorError::BadRpc {
            call: "supervisor:which_children",
            reason: Box::new(Term::Atom(Atom::from_utf8(b"nodedown").unwrap())),
        };
        let live_err: SupervisorClientError = codec_err.into();
        match live_err {
            SupervisorClientError::BadRpc { call, .. } => {
                assert_eq!(call, "supervisor:which_children");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn from_supervisor_error_flattens_unexpected_reply() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let codec_err = SupervisorError::UnexpectedReply {
            call: "supervisor:which_children",
            term: Box::new(Term::Atom(Atom::from_utf8(b"badrpc").unwrap())),
        };
        let live_err: SupervisorClientError = codec_err.into();
        match live_err {
            SupervisorClientError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "supervisor:which_children");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: SupervisorClientError =
            DriveError::<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>::Timeout {
                label: "test",
                timeout: Duration::from_secs(1),
            }
            .into();
        assert!(
            matches!(err, SupervisorClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        use crate::deps::erly_rpc_tokio::ClosedReason;
        let err: SupervisorClientError =
            DriveError::<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>::NodeDown {
                label: "test",
                reason: ClosedReason::ConnectionClosed,
            }
            .into();
        assert!(
            matches!(err, SupervisorClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: SupervisorClientError = DriveError::<
            dreamvm_test_support::otp_harness::mock_async::MockAsyncError,
        >::SpawnNotNegotiated {
            label: "erpc_call",
        }
        .into();
        assert!(
            matches!(err, SupervisorClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = SupervisorClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, SupervisorClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = SupervisorClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
