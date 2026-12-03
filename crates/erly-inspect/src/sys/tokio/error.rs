//! Error type for the async `sys` tokio wrapper.
//!
//! Mirrors `crate::sys::blocking::SysClientError`, replacing `DistBlockingError`
//! with `DistTokioError` and the `BlockingError` impl with the
//! `From<DriveError<A::Error>>` bound required by `AsyncClient`. Adds the
//! tokio-only `DriverGone` variant and carries a `ClosedReason` on `NodeDown`.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::sys::SysError;
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// SysTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`SysTokioClient`](crate::sys::tokio::SysTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum SysTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`SysTokioClient::connect`](crate::sys::tokio::SysTokioClient::connect).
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
    /// `erly_inspect::sys::SysError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (e.g. not a `{status, ...}` tuple,
    /// or a non-`ok` atom from `log` / `statistics`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// The `get_status` items list had an unexpected shape.
    #[error("malformed get_status reply in {call}: got {got:?}")]
    DecodeStatus {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// A description of the offending term.
        got: TermDescription,
    },

    /// The statistics proplist had an unexpected shape.
    #[error("malformed statistics reply in {call}: got {got:?}")]
    DecodeStatistics {
        /// The remote call whose statistics value was malformed.
        call: &'static str,
        /// A description of the offending term.
        got: TermDescription,
    },

    /// A required statistics key was absent from the `statistics` proplist.
    #[error("missing required statistics key `{key}` in {call}")]
    MissingStatisticsKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
    },

    /// `sys:change_code/4` or `sys:change_code/5` (explicit timeout)
    /// returned a documented `{error, Reason}` per its type spec.
    /// Propagated from `erly_inspect::sys::SysError::ChangeCodeFailed`.
    #[error("{call} failed: {reason:?}")]
    ChangeCodeFailed {
        /// The remote call (`sys:change_code`).
        call: &'static str,
        /// The reason term from `{error, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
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
// From<DriveError<E>> -- required by AsyncClient<A, SysTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for SysTokioClientError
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

impl From<SpawnNotNegotiated> for SysTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        SysTokioClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// From<SysError>
// ---------------------------------------------------------------------------

impl From<SysError> for SysTokioClientError {
    fn from(e: SysError) -> Self {
        match e {
            SysError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            SysError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            SysError::DecodeStatus { call, got } => Self::DecodeStatus { call, got },
            SysError::DecodeStatistics { call, got } => Self::DecodeStatistics { call, got },
            SysError::MissingStatisticsKey { call, key } => {
                Self::MissingStatisticsKey { call, key }
            }
            SysError::ChangeCodeFailed { call, reason } => Self::ChangeCodeFailed { call, reason },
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
    use erly_etf::Term;
    use erly_symbols::Atom;

    fn atom_term(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = SysTokioClientError::RpcTimeout {
            call: "sys:get_status",
        };
        assert!(err.to_string().contains("sys:get_status"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = SysTokioClientError::NodeDown {
            call: "sys:get_state",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("sys:get_state"));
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

        let err = SysTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_sys_error_flattens_unexpected_reply() {
        let codec_err = SysError::UnexpectedReply {
            call: "sys:get_status",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: SysTokioClientError = codec_err.into();
        match live_err {
            SysTokioClientError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "sys:get_status");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn from_sys_error_flattens_bad_rpc() {
        let codec_err = SysError::BadRpc {
            call: "sys:get_state",
            reason: Box::new(atom_term("nodedown")),
        };
        let live_err: SysTokioClientError = codec_err.into();
        match live_err {
            SysTokioClientError::BadRpc { call, .. } => {
                assert_eq!(call, "sys:get_state");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn from_sys_error_flattens_decode_status() {
        let codec_err = SysError::DecodeStatus {
            call: "sys:get_status",
            got: erly_etf::describe_term(&Term::SmallInteger(1)),
        };
        let live_err: SysTokioClientError = codec_err.into();
        assert!(matches!(live_err, SysTokioClientError::DecodeStatus { .. }));
    }

    #[test]
    fn from_sys_error_flattens_decode_statistics() {
        let codec_err = SysError::DecodeStatistics {
            call: "sys:statistics",
            got: erly_etf::describe_term(&Term::SmallInteger(0)),
        };
        let live_err: SysTokioClientError = codec_err.into();
        assert!(matches!(
            live_err,
            SysTokioClientError::DecodeStatistics { .. }
        ));
    }

    #[test]
    fn from_sys_error_flattens_missing_statistics_key() {
        let codec_err = SysError::MissingStatisticsKey {
            call: "sys:statistics",
            key: "reductions",
        };
        let live_err: SysTokioClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                SysTokioClientError::MissingStatisticsKey {
                    key: "reductions",
                    ..
                }
            ),
            "expected MissingStatisticsKey(reductions), got {live_err:?}"
        );
    }

    #[test]
    fn from_sys_error_flattens_change_code_failed() {
        let codec_err = SysError::ChangeCodeFailed {
            call: "sys:change_code",
            reason: Box::new(atom_term("badarg")),
        };
        let live_err: SysTokioClientError = codec_err.into();
        match live_err {
            SysTokioClientError::ChangeCodeFailed { call, .. } => {
                assert_eq!(call, "sys:change_code");
            }
            other => panic!("expected ChangeCodeFailed, got {other:?}"),
        }
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: SysTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, SysTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: SysTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, SysTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: SysTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, SysTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = SysTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, SysTokioClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = SysTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
