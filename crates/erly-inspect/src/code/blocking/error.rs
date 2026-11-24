//! Error type for the blocking `code` wrapper.
//!
//! Wraps `erly_inspect::code::CodeError` (the sans-io codec error) and adds the
//! blocking-drive-loop failure modes: `Connect`, `Adapter`, `RpcTimeout`,
//! `NodeDown`. `From<CodeError>` flattens decoder errors into the matching
//! variants so call sites can `?`-propagate naturally; `CodeError::BadRpc`
//! is lifted to a top-level `BadRpc` variant.

use std::error::Error as StdError;

use crate::code::CodeError;
use crate::deps::erly_erldist_blocking::DistBlockingError;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// CodeClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`CodeClient`](crate::code::blocking::CodeClient).
#[derive(Debug, thiserror::Error)]
pub enum CodeClientError {
    /// Connect / dist-handshake failure during
    /// [`CodeClient::connect`](crate::code::blocking::CodeClient::connect).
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
    /// `erly_inspect::code::CodeError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// Codec error from the sans-io decoder (unexpected reply shape,
    /// unrecognised status atom, wrong value type, etc.).
    #[error(transparent)]
    Codec(CodeError),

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

impl crate::deps::erly_rpc_blocking::BlockingError for CodeClientError {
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

impl From<CodeError> for CodeClientError {
    fn from(e: CodeError) -> Self {
        match e {
            CodeError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            other => Self::Codec(other),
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
    use erly_etf::TermDescription;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = CodeClientError::RpcTimeout {
            call: "code:all_loaded",
        };
        assert!(err.to_string().contains("code:all_loaded"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = CodeClientError::NodeDown {
            call: "code:module_status",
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

        let err = CodeClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = CodeClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn codec_error_is_transparent() {
        let codec_err = CodeError::UnexpectedReply {
            call: "code:all_loaded",
            got: TermDescription::Atom("badrpc".to_owned()),
        };
        let live_err: CodeClientError = codec_err.into();
        let msg = live_err.to_string();
        assert!(msg.contains("code:all_loaded"), "{msg}");
    }

    #[test]
    fn from_code_error_lifts_bad_rpc() {
        let codec_err = CodeError::BadRpc {
            call: "code:which",
            reason: Box::new(atom_term("nodedown")),
        };
        let live_err: CodeClientError = codec_err.into();
        match live_err {
            CodeClientError::BadRpc { call, .. } => {
                assert_eq!(call, "code:which");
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
        let live_err: CodeClientError = codec_err.into();
        assert!(
            matches!(live_err, CodeClientError::Codec(_)),
            "expected Codec variant for non-BadRpc error, got {live_err:?}"
        );
    }
}
