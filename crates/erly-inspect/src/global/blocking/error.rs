//! Error type for the live `global` wrapper.
//!
//! Wraps `erly_inspect::global::GlobalError` (the sans-io codec error) and adds the
//! four live-drive-loop failure modes: `Connect`, `Adapter`, `RpcTimeout`,
//! `NodeDown`. The variant set mirrors the pre-split shape;
//! `From<GlobalError>` flattens decoder errors into the matching variants
//! so call sites can `?`-propagate naturally.

use std::error::Error as StdError;

use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::global::GlobalError;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// GlobalClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`GlobalClient`](crate::global::blocking::GlobalClient).
#[derive(Debug, thiserror::Error)]
pub enum GlobalClientError {
    /// Connect / dist-handshake failure during
    /// [`GlobalClient::connect`](crate::global::blocking::GlobalClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: erly_dist::blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in
    /// this shape (`rpc.erl::execute_call/3` lines 306-323). Propagated
    /// from `erly_inspect::global::GlobalError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// `global:sync/0,1` returned `{error, Reason}`.
    #[error("global synchronization failed in {call}: {reason:?}")]
    SyncFailed {
        /// The sync call and arity.
        call: &'static str,
        /// The reason preserved from OTP.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (e.g. a non-list from
    /// `registered_names`, or a non-pid/non-undefined from `whereis_name`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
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

impl crate::deps::erly_rpc_blocking::BlockingError for GlobalClientError {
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

impl From<GlobalError> for GlobalClientError {
    fn from(e: GlobalError) -> Self {
        match e {
            GlobalError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            GlobalError::SyncFailed { call, reason } => Self::SyncFailed { call, reason },
            GlobalError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = GlobalClientError::RpcTimeout {
            call: "global:registered_names",
        };
        assert!(err.to_string().contains("global:registered_names"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = GlobalClientError::NodeDown {
            call: "global:whereis_name",
        };
        assert!(err.to_string().contains("global:whereis_name"));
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

        let err = GlobalClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_global_error_flattens_unexpected_reply() {
        use dreamvm_test_support::otp_harness::mock::atom_term;
        let codec_err = GlobalError::UnexpectedReply {
            call: "global:registered_names",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: GlobalClientError = codec_err.into();
        match live_err {
            GlobalClientError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "global:registered_names");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn from_global_error_lifts_bad_rpc() {
        use dreamvm_test_support::otp_harness::mock::atom_term;
        let reason = Box::new(atom_term("nodedown"));
        let codec_err = GlobalError::BadRpc {
            call: "global:registered_names",
            reason: reason.clone(),
        };
        let live_err: GlobalClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                GlobalClientError::BadRpc {
                    call: "global:registered_names",
                    ..
                }
            ),
            "expected BadRpc, got {live_err:?}"
        );
    }

    #[test]
    fn from_global_error_lifts_sync_failed() {
        use dreamvm_test_support::otp_harness::mock::atom_term;
        let codec_err = GlobalError::SyncFailed {
            call: "global:sync/1",
            reason: Box::new(atom_term("bad_config")),
        };
        let live_err: GlobalClientError = codec_err.into();
        assert!(matches!(
            live_err,
            GlobalClientError::SyncFailed {
                call: "global:sync/1",
                ..
            }
        ));
    }

    #[test]
    fn from_global_error_non_badrpc_goes_to_unexpected_reply() {
        use dreamvm_test_support::otp_harness::mock::atom_term;
        let codec_err = GlobalError::UnexpectedReply {
            call: "global:whereis_name",
            term: Box::new(atom_term("weird")),
        };
        let live_err: GlobalClientError = codec_err.into();
        assert!(
            matches!(live_err, GlobalClientError::UnexpectedReply { .. }),
            "expected UnexpectedReply, got {live_err:?}"
        );
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = GlobalClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
