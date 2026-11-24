//! Errors for the async port-info capability client.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::port_info::PortInfoError;
use erly_etf::Term;
use erly_symbols::Port;

/// Errors returned by [`PortInfoTokioClient`](crate::port_info::tokio::PortInfoTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum PortInfoTokioClientError {
    /// Distribution connection or handshake failed.
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),
    /// The asynchronous adapter failed while driving a call.
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),
    /// The peer returned `{badrpc, Reason}`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// RPC call label.
        call: &'static str,
        /// Reason preserved from the peer reply.
        reason: Box<Term>,
    },
    /// The sans-io codec rejected the reply.
    #[error(transparent)]
    Codec(PortInfoError),
    /// An erpc entry point was invoked against an `Rpc` built with
    /// `spawn_negotiated = false`. erpc requires `DFLAG_SPAWN` to have
    /// been negotiated at the dist handshake; construct the `Rpc` via
    /// `Rpc::new(local, true)` only when the adapter's
    /// `negotiated_flags()` contains `DFlag::Spawn`.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),
    /// The RPC deadline elapsed.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// RPC call label.
        call: &'static str,
    },
    /// The distribution channel closed before the reply arrived.
    #[error("dist channel went down before {call} completed ({reason:?})")]
    NodeDown {
        /// RPC call label.
        call: &'static str,
        /// Driver close reason.
        reason: ClosedReason,
    },
    /// `erlang:port_info/1` reported that the port is closed.
    #[error("port {port} is dead (port_info returned undefined)")]
    PortDead {
        /// Port passed to `info`.
        port: Port,
    },
    /// The local handshake identity used creation zero.
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),
    /// The background driver ended unexpectedly.
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone {
        /// RPC call label.
        call: &'static str,
    },
}

impl<E> From<DriveError<E>> for PortInfoTokioClientError
where
    E: StdError + Send + Sync + 'static,
{
    fn from(error: DriveError<E>) -> Self {
        match error {
            DriveError::Timeout { label, .. } => Self::RpcTimeout { call: label },
            DriveError::NodeDown { label, reason } => Self::NodeDown {
                call: label,
                reason,
            },
            DriveError::Adapter(source) => Self::Adapter(Box::new(source)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
            DriveError::SpawnNotNegotiated { .. } => Self::SpawnNotNegotiated(SpawnNotNegotiated),
        }
    }
}

impl From<PortInfoError> for PortInfoTokioClientError {
    fn from(error: PortInfoError) -> Self {
        match error {
            PortInfoError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            other => Self::Codec(other),
        }
    }
}

impl From<SpawnNotNegotiated> for PortInfoTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        PortInfoTokioClientError::SpawnNotNegotiated(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_test_support::otp_harness::mock::atom_term;
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_etf::TermDescription;
    use erly_symbols::Atom;

    fn port() -> Port {
        Port::new(Atom::known("peer@localhost"), 1, 1)
    }

    #[test]
    fn display_names_calls_ports_and_sources() {
        let timeout = PortInfoTokioClientError::RpcTimeout {
            call: "erlang:ports",
        };
        assert!(timeout.to_string().contains("erlang:ports"));

        let node_down = PortInfoTokioClientError::NodeDown {
            call: "erlang:port_info/2",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(node_down.to_string().contains("erlang:port_info/2"));

        let dead = PortInfoTokioClientError::PortDead { port: port() };
        assert!(dead.to_string().contains("peer@localhost"));

        let connect = PortInfoTokioClientError::Connect(
            crate::deps::erly_erldist_tokio::DistTokioError::Closed,
        );
        assert!(connect.to_string().contains("dist connect failed"));
    }

    #[test]
    fn drive_errors_map_to_typed_variants() {
        let timeout: PortInfoTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "erlang:ports",
            timeout: std::time::Duration::from_millis(1),
        }
        .into();
        assert!(matches!(
            timeout,
            PortInfoTokioClientError::RpcTimeout { .. }
        ));

        let node_down: PortInfoTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "erlang:ports",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(matches!(
            node_down,
            PortInfoTokioClientError::NodeDown { .. }
        ));

        let gone: PortInfoTokioClientError = DriveError::<MockAsyncError>::DriverGone {
            label: "erlang:ports",
        }
        .into();
        assert!(matches!(gone, PortInfoTokioClientError::DriverGone { .. }));
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: PortInfoTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, PortInfoTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = PortInfoTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(
            err,
            PortInfoTokioClientError::SpawnNotNegotiated(_)
        ));
    }

    #[test]
    fn codec_bad_rpc_is_lifted_and_other_errors_are_wrapped() {
        let bad_rpc = PortInfoError::BadRpc {
            call: "erlang:ports",
            reason: Box::new(atom_term("nodedown")),
        };
        assert!(matches!(
            PortInfoTokioClientError::from(bad_rpc),
            PortInfoTokioClientError::BadRpc {
                call: "erlang:ports",
                ..
            }
        ));

        let malformed = PortInfoError::UnexpectedReply {
            call: "erlang:ports",
            got: TermDescription::Atom("garbage".to_owned()),
        };
        assert!(matches!(
            PortInfoTokioClientError::from(malformed),
            PortInfoTokioClientError::Codec(_)
        ));
    }
}
