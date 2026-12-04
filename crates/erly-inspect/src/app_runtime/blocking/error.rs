//! Error type for the blocking application-runtime wrapper.
//!
//! Wraps `erly_inspect::app_runtime::AppRuntimeError` (the sans-io codec
//! error) and adds the five live-drive-loop failure modes:
//! `Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`.
//! `From<AppRuntimeError>` flattens the codec errors into the matching
//! variants (`BadRpc`, `UnexpectedReply`, `DecodeKey`, `MutationFailed`,
//! `EnsureAllStartedFailed`) so call sites can `?`-propagate without
//! explicit conversion.

use std::error::Error as StdError;

use crate::app_runtime::{AppRuntimeError, ErrorKey};
use crate::deps::erly_erldist_blocking::DistBlockingError;
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// AppRuntimeClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`AppRuntimeClient`](crate::app_runtime::blocking::AppRuntimeClient).
#[derive(Debug, thiserror::Error)]
pub enum AppRuntimeClientError {
    /// Connect / dist-handshake failure during
    /// [`AppRuntimeClient::connect`](crate::app_runtime::blocking::AppRuntimeClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: erly_dist::blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's public `rpc:call/4` delegates to `erpc:call/5`
    /// (`rpc.erl::call/5`, lines 492-493) and maps the failure through
    /// `rpcify_exception/2`: an unreachable peer becomes the `nodedown`
    /// atom (lines 554-555), remote exits become `{'EXIT', ...}` terms.
    /// The classic `rex` server path wraps a crash of the executed call
    /// the same way (`rpc.erl::execute_call/3`, lines 306-323); that is
    /// the path the `{call, ...}` requests sent by these clients take.
    /// A transport-level channel failure inside DREAM surfaces as
    /// [`AppRuntimeClientError::NodeDown`] instead, not here. Propagated
    /// from `erly_inspect::app_runtime::AppRuntimeError::BadRpc`.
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

    /// An `application` mutation function returned `{error, Reason}`.
    /// Propagated from
    /// `erly_inspect::app_runtime::AppRuntimeError::MutationFailed`.
    #[error("{call} failed: {{error, {reason:?}}}")]
    MutationFailed {
        /// The remote call that returned the error tuple.
        call: &'static str,
        /// The `Reason` term from `{error, Reason}`.
        reason: Box<Term>,
    },

    /// `ensure_all_started` failed partway through with
    /// `{error, {AppName, Reason}}`. Propagated from
    /// `erly_inspect::app_runtime::AppRuntimeError::EnsureAllStartedFailed`.
    #[error("{call} failed starting {app}: {reason:?}")]
    EnsureAllStartedFailed {
        /// The remote call that returned the error tuple.
        call: &'static str,
        /// The application that failed to start.
        app: erly_symbols::Atom,
        /// The failure reason for that application.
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
    ZeroCreation(#[source] crate::deps::erly_rpc::ZeroCreation),
}

impl crate::deps::erly_rpc_blocking::BlockingError for AppRuntimeClientError {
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

impl From<AppRuntimeError> for AppRuntimeClientError {
    fn from(e: AppRuntimeError) -> Self {
        match e {
            AppRuntimeError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            AppRuntimeError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            AppRuntimeError::DecodeKey { call, key, got } => Self::DecodeKey { call, key, got },
            AppRuntimeError::MutationFailed { call, reason } => {
                Self::MutationFailed { call, reason }
            }
            AppRuntimeError::EnsureAllStartedFailed { call, app, reason } => {
                Self::EnsureAllStartedFailed { call, app, reason }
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
    use crate::app_runtime::ApplicationKey;
    use dreamvm_test_support::otp_harness::mock::atom_term;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = AppRuntimeClientError::RpcTimeout {
            call: "application:get_key",
        };
        assert!(err.to_string().contains("application:get_key"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = AppRuntimeClientError::NodeDown {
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

        let err = AppRuntimeClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
        let source = err
            .source()
            .expect("Adapter must expose the boxed error as its source");
        assert!(
            source.downcast_ref::<MockErr>().is_some(),
            "the source must be the preserved typed cause, got {source:?}"
        );
    }

    #[test]
    fn zero_creation_exposes_source() {
        let source = crate::deps::erly_rpc::ZeroCreation;
        let err = AppRuntimeClientError::ZeroCreation(source);
        assert!(
            err.source().is_some(),
            "ZeroCreation must expose the underlying ZeroCreation as its source"
        );
    }

    #[test]
    fn from_app_runtime_error_flattens_bad_rpc() {
        let codec_err = AppRuntimeError::BadRpc {
            call: "application:which_applications",
            reason: Box::new(atom_term("nodedown")),
        };
        let live_err: AppRuntimeClientError = codec_err.into();
        match live_err {
            AppRuntimeClientError::BadRpc { call, reason } => {
                assert_eq!(call, "application:which_applications");
                assert_eq!(*reason, atom_term("nodedown"));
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
        let live_err: AppRuntimeClientError = codec_err.into();
        match live_err {
            AppRuntimeClientError::DecodeKey { call, key, got } => {
                assert_eq!(call, "application:get_all_key");
                assert_eq!(key, ErrorKey::GetAllKey(ApplicationKey::Vsn));
                assert_eq!(got, TermDescription::Integer(42));
            }
            other => panic!("expected DecodeKey, got {other:?}"),
        }
    }

    #[test]
    fn from_app_runtime_error_flattens_mutation_failed() {
        let codec_err = AppRuntimeError::MutationFailed {
            call: "application:start",
            reason: Box::new(atom_term("not_started")),
        };
        let live_err: AppRuntimeClientError = codec_err.into();
        match live_err {
            AppRuntimeClientError::MutationFailed { call, reason } => {
                assert_eq!(call, "application:start");
                assert_eq!(*reason, atom_term("not_started"));
            }
            other => panic!("expected MutationFailed, got {other:?}"),
        }
    }

    #[test]
    fn from_app_runtime_error_flattens_ensure_all_started_failed() {
        use erly_symbols::Atom;
        let codec_err = AppRuntimeError::EnsureAllStartedFailed {
            call: "application:ensure_all_started",
            app: Atom::known("crypto"),
            reason: Box::new(atom_term("bad_application")),
        };
        let live_err: AppRuntimeClientError = codec_err.into();
        match &live_err {
            AppRuntimeClientError::EnsureAllStartedFailed { call, app, reason } => {
                assert_eq!(*call, "application:ensure_all_started");
                assert_eq!(app.as_str(), "crypto");
                assert_eq!(**reason, atom_term("bad_application"));
            }
            other => panic!("expected EnsureAllStartedFailed, got {other:?}"),
        }
        let msg = live_err.to_string();
        assert!(
            msg.contains("application:ensure_all_started"),
            "Display must include the stored call label, got {msg}"
        );
    }
}
