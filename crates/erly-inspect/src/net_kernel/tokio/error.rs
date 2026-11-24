//! Error type for the async `net_kernel` tokio wrapper.
//!
//! Mirrors `erly-net-kernel-blocking::NetKernelClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError`
//! impl with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::net_kernel::NetKernelError;
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// NetKernelClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`NetKernelClient`](crate::net_kernel::tokio::NetKernelClient).
#[derive(Debug, thiserror::Error)]
pub enum NetKernelClientError {
    /// Connect / dist-handshake failure during
    /// [`NetKernelClient::connect`](crate::net_kernel::tokio::NetKernelClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// Lifted from `erly_inspect::net_kernel::NetKernelError::BadRpc`; see that type
    /// for the full OTP source reference.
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

    /// A required key was absent from the `get_state` map reply.
    #[error("missing required key `{key}` in {call} reply")]
    MissingStateKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
    },

    /// An enum-valued field in the `get_state` map held an unrecognised atom.
    #[error("unrecognised value for field `{field}` in {call}: {got:?}")]
    DecodeState {
        /// The remote call that produced the unrecognised value.
        call: &'static str,
        /// Which field held the unrecognised value.
        field: &'static str,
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
// From<DriveError<E>> -- required by AsyncClient<A, NetKernelClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for NetKernelClientError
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

impl From<SpawnNotNegotiated> for NetKernelClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        NetKernelClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// From<NetKernelError>
// ---------------------------------------------------------------------------

impl From<NetKernelError> for NetKernelClientError {
    fn from(e: NetKernelError) -> Self {
        match e {
            NetKernelError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            NetKernelError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            NetKernelError::MissingStateKey { call, key } => Self::MissingStateKey { call, key },
            NetKernelError::DecodeState { call, field, got } => {
                Self::DecodeState { call, field, got }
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
    use crate::net_kernel::NetKernelError;
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = NetKernelClientError::RpcTimeout {
            call: "net_kernel:nodename",
        };
        assert!(err.to_string().contains("net_kernel:nodename"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = NetKernelClientError::NodeDown {
            call: "net_kernel:get_state",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("net_kernel:get_state"));
    }

    #[test]
    fn driver_gone_displays_call_name() {
        let err = NetKernelClientError::DriverGone {
            call: "net_kernel:allowed",
        };
        assert!(err.to_string().contains("net_kernel:allowed"));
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

        let err = NetKernelClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_net_kernel_error_lifts_bad_rpc() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let reason = Box::new(Term::Atom(Atom::from_utf8(b"nodedown").unwrap()));
        let codec_err = NetKernelError::BadRpc {
            call: "net_kernel:nodename",
            reason: reason.clone(),
        };
        let live_err: NetKernelClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                NetKernelClientError::BadRpc {
                    call: "net_kernel:nodename",
                    ..
                }
            ),
            "expected BadRpc, got {live_err:?}"
        );
    }

    #[test]
    fn from_net_kernel_error_flattens_unexpected_reply() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let codec_err = NetKernelError::UnexpectedReply {
            call: "net_kernel:nodename",
            term: Box::new(Term::Atom(Atom::from_utf8(b"weird").unwrap())),
        };
        let live_err: NetKernelClientError = codec_err.into();
        assert!(
            matches!(live_err, NetKernelClientError::UnexpectedReply { .. }),
            "expected UnexpectedReply, got {live_err:?}"
        );
    }

    #[test]
    fn from_net_kernel_error_flattens_missing_state_key() {
        let codec_err = NetKernelError::MissingStateKey {
            call: "net_kernel:get_state",
            key: "started",
        };
        let live_err: NetKernelClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                NetKernelClientError::MissingStateKey { key: "started", .. }
            ),
            "expected MissingStateKey(started), got {live_err:?}"
        );
    }

    #[test]
    fn from_net_kernel_error_flattens_decode_state() {
        use erly_etf::Term;
        let codec_err = NetKernelError::DecodeState {
            call: "net_kernel:get_state",
            field: "started",
            got: erly_etf::describe_term(&Term::SmallInteger(99)),
        };
        let live_err: NetKernelClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                NetKernelClientError::DecodeState {
                    field: "started",
                    ..
                }
            ),
            "expected DecodeState(started), got {live_err:?}"
        );
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: NetKernelClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, NetKernelClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        use crate::deps::erly_rpc_tokio::ClosedReason;
        let err: NetKernelClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, NetKernelClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_adapter_maps_to_adapter() {
        let err: NetKernelClientError =
            DriveError::<MockAsyncError>::Adapter(MockAsyncError("send failed")).into();
        assert!(
            matches!(err, NetKernelClientError::Adapter(_)),
            "expected Adapter, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_driver_gone_maps_to_driver_gone() {
        let err: NetKernelClientError = DriveError::<MockAsyncError>::DriverGone {
            label: "net_kernel:nodename",
        }
        .into();
        assert!(
            matches!(err, NetKernelClientError::DriverGone { .. }),
            "expected DriverGone, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: NetKernelClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, NetKernelClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = NetKernelClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, NetKernelClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = NetKernelClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
