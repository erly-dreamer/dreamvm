//! Error type for the live `code` wrapper.
//!
//! Wraps `rizer_code::CodeError` (the sans-io codec error) and adds the
//! live-drive-loop failure modes: `Connect`, `Adapter`, `RpcTimeout`,
//! `NodeDown`.
//!
//! Note: `BlockedByProcess` from `soft_purge` is NOT an error variant here.
//! It is a typed success state surfaced as `SoftPurgeResult::BlockedByProcess`
//! and returned as `Ok(SoftPurgeResult::BlockedByProcess)` from the method.

use std::error::Error as StdError;

use rizer_code::CodeError;
use rizer_erldist_blocking::DistBlockingError;

// ---------------------------------------------------------------------------
// CodeLiveError
// ---------------------------------------------------------------------------

/// Errors returned by [`CodeLive`](crate::CodeLive).
#[derive(Debug, thiserror::Error)]
pub enum CodeLiveError {
    /// Connect / dist-handshake failure during
    /// [`CodeLive::connect`](crate::CodeLive::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: rizer_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// Codec error from the sans-io decoder (unexpected reply shape,
    /// unrecognised status atom, wrong value type, etc.).
    #[error(transparent)]
    Codec(#[from] CodeError),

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
    /// which is not a valid distribution-tier caller identity (ADR 0012).
    ///
    /// [`HandshakeIdentity`]: rizer_erldist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(rizer_rpc::ZeroCreation),
}

impl rizer_rpc_live::LiveError for CodeLiveError {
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
    fn from_zero_creation(source: rizer_rpc::ZeroCreation) -> Self {
        Self::ZeroCreation(source)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_etf::TermDescription;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = CodeLiveError::RpcTimeout {
            call: "code:all_loaded",
        };
        assert!(err.to_string().contains("code:all_loaded"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = CodeLiveError::NodeDown {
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

        let err = CodeLiveError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = CodeLiveError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn codec_error_is_transparent() {
        let codec_err = CodeError::UnexpectedReply {
            call: "code:all_loaded",
            got: TermDescription::Atom("badrpc".to_owned()),
        };
        let live_err: CodeLiveError = codec_err.into();
        let msg = live_err.to_string();
        assert!(msg.contains("code:all_loaded"), "{msg}");
    }
}
