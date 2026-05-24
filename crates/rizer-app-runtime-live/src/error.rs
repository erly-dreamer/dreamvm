//! Error type for the live application-runtime wrapper.
//!
//! Wraps `rizer_app_runtime::AppRuntimeError` (the sans-io codec
//! error) and adds the four live-drive-loop failure modes:
//! `Connect`, `Adapter`, `RpcTimeout`, `NodeDown`. Per ADR 0017's
//! API-stability commitment the variant set is the same as the
//! pre-split `AppRuntimeLiveError`; `From<AppRuntimeError>` flattens
//! decoder errors into the matching variants so call sites can
//! `?`-propagate without explicit conversion.

use std::error::Error as StdError;

use rizer_app_runtime::{AppRuntimeError, ErrorKey, TermDescription};
use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_rpc::SpawnNotNegotiated;

// ---------------------------------------------------------------------------
// AppRuntimeLiveError
// ---------------------------------------------------------------------------

/// Errors returned by [`AppRuntimeLive`](crate::AppRuntimeLive).
#[derive(Debug, thiserror::Error)]
pub enum AppRuntimeLiveError {
    /// Connect / dist-handshake failure during
    /// [`AppRuntimeLive::connect`](crate::AppRuntimeLive::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: rizer_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323). Propagated from
    /// `rizer_app_runtime::AppRuntimeError::BadRpc`.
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

    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted. The wire layer never triggers this for standard
    /// RPC calls (ADR 0012).
    #[error("rpc encode failed: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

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

impl rizer_rpc_live::LiveError for AppRuntimeLiveError {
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

impl From<SpawnNotNegotiated> for AppRuntimeLiveError {
    fn from(e: SpawnNotNegotiated) -> Self {
        AppRuntimeLiveError::SpawnNotNegotiated(e)
    }
}

impl From<AppRuntimeError> for AppRuntimeLiveError {
    fn from(e: AppRuntimeError) -> Self {
        match e {
            AppRuntimeError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            AppRuntimeError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            AppRuntimeError::DecodeKey { call, key, got } => Self::DecodeKey { call, key, got },
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_app_runtime::ApplicationKey;
    use rizer_otp_harness::mock::atom_term;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = AppRuntimeLiveError::RpcTimeout {
            call: "application:get_key",
        };
        assert!(err.to_string().contains("application:get_key"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = AppRuntimeLiveError::NodeDown {
            call: "application:get_all_env",
        };
        assert!(err.to_string().contains("application:get_all_env"));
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

        let err = AppRuntimeLiveError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_app_runtime_error_flattens_bad_rpc() {
        let codec_err = AppRuntimeError::BadRpc {
            call: "application:which_applications",
            reason: Box::new(atom_term("nodedown")),
        };
        let live_err: AppRuntimeLiveError = codec_err.into();
        match live_err {
            AppRuntimeLiveError::BadRpc { call, .. } => {
                assert_eq!(call, "application:which_applications");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn from_app_runtime_error_flattens_decode_key() {
        let codec_err = AppRuntimeError::DecodeKey {
            call: "application:get_all_key",
            key: ErrorKey::GetAllKey(ApplicationKey::Vsn),
            got: TermDescription::Integer(42),
        };
        let live_err: AppRuntimeLiveError = codec_err.into();
        match live_err {
            AppRuntimeLiveError::DecodeKey { call, .. } => {
                assert_eq!(call, "application:get_all_key");
            }
            other => panic!("expected DecodeKey, got {other:?}"),
        }
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = AppRuntimeLiveError::from(SpawnNotNegotiated);
        assert!(matches!(err, AppRuntimeLiveError::SpawnNotNegotiated(_)));
    }
}
