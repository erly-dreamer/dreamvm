//! Error type for the async `code` tokio wrapper.
//!
//! Mirrors `crate::code::blocking::CodeClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError` impl
//! with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::code::CodeError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use erly_etf::Term;

// ---------------------------------------------------------------------------
// CodeTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`CodeTokioClient`](crate::code::tokio::CodeTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum CodeTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`CodeTokioClient::connect`](crate::code::tokio::CodeTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The RPC reply arrived as a `{badrpc, Reason}` envelope.
    ///
    /// OTP's RPC machinery produces this shape for two distinct causes:
    /// a remote crash (`rpc.erl::execute_call/3` wraps the raised exception
    /// as `{badrpc, {'EXIT', ...}}`) and a caller-side connection failure
    /// (`rpcify_exception/1` maps `{erpc, noconnection}` and `rpc_check/1`
    /// maps a nodedown exit to `{badrpc, nodedown}`). Propagated from
    /// `erly_inspect::code::CodeError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The call whose reply arrived as a badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// Codec error from the sans-io decoder (unexpected reply shape,
    /// unrecognised status atom, wrong value type, etc.).
    #[error(transparent)]
    Codec(CodeError),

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
    ZeroCreation(#[source] crate::deps::erly_rpc::ZeroCreation),

    /// The async driver task ended unexpectedly before this call could
    /// complete. The request may not even have been admitted to the driver,
    /// so no peer-side effect can be inferred from this error.
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone {
        /// The remote call we were waiting for.
        call: &'static str,
    },
}

// ---------------------------------------------------------------------------
// From<DriveError<E>> -- required by AsyncClient<A, CodeTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for CodeTokioClientError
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
// From<CodeError>
// ---------------------------------------------------------------------------

impl From<CodeError> for CodeTokioClientError {
    fn from(e: CodeError) -> Self {
        match e {
            CodeError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            other => Self::Codec(other),
        }
    }
}

impl From<SpawnNotNegotiated> for CodeTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        CodeTokioClientError::SpawnNotNegotiated(e)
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
    use erly_etf::TermDescription;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = CodeTokioClientError::RpcTimeout {
            call: "code:all_loaded",
        };
        assert!(err.to_string().contains("code:all_loaded"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = CodeTokioClientError::NodeDown {
            call: "code:module_status",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("code:module_status"));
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

        let err = CodeTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
        let source = err
            .source()
            .expect("Adapter must expose its nested error as source");
        assert!(
            source.downcast_ref::<MockErr>().is_some(),
            "source chain must retain the concrete nested error, got {source:?}"
        );
    }

    #[test]
    fn from_code_error_lifts_bad_rpc() {
        use erly_symbols::Atom;
        let reason = Box::new(Term::Atom(Atom::from_utf8(b"nodedown").unwrap()));
        let codec_err = CodeError::BadRpc {
            call: "code:which",
            reason: reason.clone(),
        };
        let live_err: CodeTokioClientError = codec_err.into();
        match live_err {
            CodeTokioClientError::BadRpc { call, reason: got } => {
                assert_eq!(call, "code:which");
                assert_eq!(*got, *reason, "BadRpc must retain the reason term");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn from_code_error_non_badrpc_goes_to_codec() {
        let codec_err = CodeError::UnexpectedReply {
            call: "code:all_loaded",
            got: TermDescription::Integer(42),
        };
        let live_err: CodeTokioClientError = codec_err.into();
        assert!(
            matches!(live_err, CodeTokioClientError::Codec(_)),
            "expected Codec variant for non-BadRpc error, got {live_err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = CodeTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, CodeTokioClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: CodeTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, CodeTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: CodeTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, CodeTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: CodeTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, CodeTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = CodeTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
        assert!(
            msg.contains("connection is already closed"),
            "wrapper display must include the source message: {msg}"
        );
        assert!(
            err.source().is_some(),
            "Connect must expose its DistTokioError source"
        );
    }

    #[test]
    fn zero_creation_exposes_nested_source() {
        let err = CodeTokioClientError::ZeroCreation(crate::deps::erly_rpc::ZeroCreation);
        let source = err
            .source()
            .expect("ZeroCreation must expose its typed source");
        assert!(
            source
                .downcast_ref::<crate::deps::erly_rpc::ZeroCreation>()
                .is_some(),
            "source chain must retain the ZeroCreation error, got {source:?}"
        );
    }
}
