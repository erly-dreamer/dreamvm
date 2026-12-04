//! Error type for the blocking system-info client.
//!
//! Wraps `erly_inspect::system_info::SystemInfoError` (the sans-io codec
//! error) and adds the five blocking-drive-loop failure modes.

use std::error::Error as StdError;

use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::system_info::{ErrorKey, SystemInfoError};
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// SystemInfoClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`SystemInfoClient`](crate::system_info::blocking::SystemInfoClient).
#[derive(Debug, thiserror::Error)]
pub enum SystemInfoClientError {
    /// Connect / dist-handshake failure during
    /// [`SystemInfoClient::connect`](crate::system_info::blocking::SystemInfoClient::connect).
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

impl crate::deps::erly_rpc_blocking::BlockingError for SystemInfoClientError {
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

impl From<SystemInfoError> for SystemInfoClientError {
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
    use dreamvm_test_support::otp_harness::mock::atom_term;

    #[test]
    fn from_system_info_error_flattens_bad_rpc() {
        let codec_err = SystemInfoError::BadRpc {
            call: "erlang:system_info",
            reason: Box::new(atom_term("nodedown")),
        };
        let client_err: SystemInfoClientError = codec_err.into();
        match client_err {
            SystemInfoClientError::BadRpc { call, .. } => {
                assert_eq!(call, "erlang:system_info");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn from_system_info_error_flattens_unexpected_reply() {
        let codec_err = SystemInfoError::UnexpectedReply {
            call: "erlang:memory",
            term: Box::new(atom_term("garbage")),
        };
        let client_err: SystemInfoClientError = codec_err.into();
        assert!(
            matches!(
                client_err,
                SystemInfoClientError::UnexpectedReply {
                    call: "erlang:memory",
                    ..
                }
            ),
            "expected UnexpectedReply, got {client_err:?}"
        );
    }
}
