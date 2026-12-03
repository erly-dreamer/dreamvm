//! Error type for the `sys` blocking client.
//!
//! Adds the connection-level failure modes (`Connect`, `Adapter`,
//! `RpcTimeout`, `NodeDown`, `ZeroCreation`) on top of the sans-io codec's
//! failure modes. `From<SysError>` moves each codec variant's fields into
//! the matching live variant (no wrapping) so call sites can
//! `?`-propagate naturally.

use std::error::Error as StdError;

use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::sys::SysError;
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// SysClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`SysClient`](crate::sys::blocking::SysClient).
#[derive(Debug, thiserror::Error)]
pub enum SysClientError {
    /// Connect / dist-handshake failure during
    /// [`SysClient::connect`](crate::sys::blocking::SysClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: erly_dist::blocking::Adapter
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

    /// Round-trip exceeded the per-call timeout.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote call we were waiting for.
        call: &'static str,
    },

    /// Dist channel closed before the reply arrived.
    #[error("dist channel went down before {call} completed")]
    NodeDown {
        /// The remote call we were waiting for.
        call: &'static str,
    },
    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),
}

impl crate::deps::erly_rpc_blocking::BlockingError for SysClientError {
    fn from_connect(err: DistBlockingError) -> Self {
        Self::Connect(err)
    }

    fn from_adapter(err: Box<dyn StdError + Send + Sync>) -> Self {
        Self::Adapter(err)
    }

    fn from_rpc_timeout(call: &'static str) -> Self {
        Self::RpcTimeout { call }
    }

    fn from_node_down(call: &'static str) -> Self {
        Self::NodeDown { call }
    }
    fn from_zero_creation(source: crate::deps::erly_rpc::ZeroCreation) -> Self {
        Self::ZeroCreation(source)
    }
}

impl From<SysError> for SysClientError {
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
    use dreamvm_test_support::otp_harness::mock::atom_term;
    use erly_etf::Term;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = SysClientError::RpcTimeout {
            call: "sys:get_status",
        };
        assert!(err.to_string().contains("sys:get_status"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = SysClientError::NodeDown {
            call: "sys:get_state",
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

        let err = SysClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_sys_error_flattens_unexpected_reply() {
        let codec_err = SysError::UnexpectedReply {
            call: "sys:get_status",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: SysClientError = codec_err.into();
        match live_err {
            SysClientError::UnexpectedReply { call, term } => {
                assert_eq!(call, "sys:get_status");
                assert_eq!(term, Box::new(atom_term("badrpc")));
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
        let live_err: SysClientError = codec_err.into();
        match live_err {
            SysClientError::BadRpc { call, reason } => {
                assert_eq!(call, "sys:get_state");
                assert_eq!(reason, Box::new(atom_term("nodedown")));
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
        let live_err: SysClientError = codec_err.into();
        assert!(matches!(live_err, SysClientError::DecodeStatus { .. }));
    }

    #[test]
    fn from_sys_error_flattens_decode_statistics() {
        let codec_err = SysError::DecodeStatistics {
            call: "sys:statistics",
            got: erly_etf::describe_term(&Term::SmallInteger(0)),
        };
        let live_err: SysClientError = codec_err.into();
        assert!(matches!(live_err, SysClientError::DecodeStatistics { .. }));
    }

    #[test]
    fn from_sys_error_flattens_missing_statistics_key() {
        let codec_err = SysError::MissingStatisticsKey {
            call: "sys:statistics",
            key: "reductions",
        };
        let live_err: SysClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                SysClientError::MissingStatisticsKey {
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
        let live_err: SysClientError = codec_err.into();
        match live_err {
            SysClientError::ChangeCodeFailed { call, .. } => {
                assert_eq!(call, "sys:change_code");
            }
            other => panic!("expected ChangeCodeFailed, got {other:?}"),
        }
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = SysClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
        assert!(msg.contains("connection is already closed"), "{msg}");
    }
}
