//! Error type for the async `system-info` tokio wrapper.
//!
//! Mirrors `erly-system-info-blocking::SystemInfoClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError` impl
//! with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::system_info::{ErrorKey, SystemInfoError};
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// SystemInfoTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`SystemInfoTokioClient`](crate::system_info::tokio::SystemInfoTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum SystemInfoTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`SystemInfoTokioClient::connect`](crate::system_info::tokio::SystemInfoTokioClient::connect).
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
    /// `erly_inspect::system_info::SystemInfoError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (not a badrpc envelope and not the
    /// structure this decoder expected).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Per-key decoder rejected the value -- the reply arrived but a specific
    /// key's value did not match its declared shape.
    #[error("decode failed for key {key:?} in {call}: {got}")]
    DecodeKey {
        /// The remote call whose reply contained the bad value.
        call: &'static str,
        /// Which key family and key produced the error.
        key: ErrorKey,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// A `SystemFlag` u32 value exceeds `i32::MAX` and cannot be encoded
    /// without silent truncation.
    #[error("system_flag value {value} for flag {flag} exceeds i32::MAX and cannot be encoded")]
    FlagValueOverflow {
        /// The flag atom name (e.g. `"backtrace_depth"`).
        flag: &'static str,
        /// The out-of-range value.
        value: u32,
    },

    /// A `NodeFilter::Multi` contained a nested `Multi` variant.
    ///
    /// OTP's `nodes/1,2` accepts only flat atom lists. Nesting `Multi` inside
    /// `Multi` has no OTP counterpart and the encoder rejects it with a typed
    /// error.
    #[error(
        "NodeFilter::Multi may not contain nested Multi variants \
         (OTP nodes/1,2 accepts only flat atom lists)"
    )]
    NestedMultiFilter,

    /// A `system_info_many` key with no typed field in the aggregate
    /// [`SystemInfo`] was requested (opaque-term keys such as
    /// `cpu_topology`, and the parameterized `{wordsize, internal |
    /// external}` variants). The wrapper would silently discard the
    /// decoded value; fetch these keys with `system_info(key)` instead.
    ///
    /// [`SystemInfo`]: crate::system_info::SystemInfo
    #[error("system_info_many key {key:?} has no SystemInfo aggregate field; use system_info(key)")]
    NoAggregateProjection {
        /// The requested key that does not project into the aggregate.
        key: crate::system_info::SystemInfoKey,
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
// From<DriveError<E>> -- required by AsyncClient<A, SystemInfoTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for SystemInfoTokioClientError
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

impl From<SpawnNotNegotiated> for SystemInfoTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        SystemInfoTokioClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// From<SystemInfoError>
// ---------------------------------------------------------------------------

impl From<SystemInfoError> for SystemInfoTokioClientError {
    fn from(e: SystemInfoError) -> Self {
        match e {
            SystemInfoError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            SystemInfoError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            SystemInfoError::DecodeKey { call, key, got } => Self::DecodeKey { call, key, got },
            SystemInfoError::FlagValueOverflow { flag, value } => {
                Self::FlagValueOverflow { flag, value }
            }
            SystemInfoError::NestedMultiFilter => Self::NestedMultiFilter,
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
        let err = SystemInfoTokioClientError::RpcTimeout {
            call: "erlang:system_info",
        };
        assert!(err.to_string().contains("erlang:system_info"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = SystemInfoTokioClientError::NodeDown {
            call: "erlang:statistics",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("erlang:statistics"));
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

        let err = SystemInfoTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_system_info_error_flattens_bad_rpc() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let codec_err = SystemInfoError::BadRpc {
            call: "erlang:system_info",
            reason: Box::new(Term::Atom(Atom::from_utf8(b"nodedown").unwrap())),
        };
        let live_err: SystemInfoTokioClientError = codec_err.into();
        match live_err {
            SystemInfoTokioClientError::BadRpc { call, .. } => {
                assert_eq!(call, "erlang:system_info");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn from_system_info_error_flattens_unexpected_reply() {
        use erly_etf::Term;
        use erly_symbols::Atom;
        let codec_err = SystemInfoError::UnexpectedReply {
            call: "erlang:memory",
            term: Box::new(Term::Atom(Atom::from_utf8(b"garbage").unwrap())),
        };
        let live_err: SystemInfoTokioClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                SystemInfoTokioClientError::UnexpectedReply {
                    call: "erlang:memory",
                    ..
                }
            ),
            "expected UnexpectedReply, got {live_err:?}"
        );
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: SystemInfoTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, SystemInfoTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: SystemInfoTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, SystemInfoTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = SystemInfoTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: SystemInfoTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, SystemInfoTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = SystemInfoTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(
            err,
            SystemInfoTokioClientError::SpawnNotNegotiated(_)
        ));
    }

    #[test]
    fn nested_multi_filter_displays() {
        let err = SystemInfoTokioClientError::NestedMultiFilter;
        assert!(err.to_string().contains("nested Multi"));
    }

    #[test]
    fn flag_value_overflow_displays() {
        let err = SystemInfoTokioClientError::FlagValueOverflow {
            flag: "backtrace_depth",
            value: u32::MAX,
        };
        let msg = err.to_string();
        assert!(msg.contains("backtrace_depth"), "{msg}");
    }
}
