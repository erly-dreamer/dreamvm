//! Error type for the blocking `persistent_term` wrapper.
//!
//! Wraps `erly_inspect::persistent_term::PersistentTermError` (the sans-io codec
//! error) and adds the four blocking-drive-loop failure modes:
//! `Connect`, `Adapter`, `RpcTimeout`, `NodeDown`. The variant set
//! mirrors the pre-split shape; `From<PersistentTermError>` flattens
//! decoder errors into the matching variants so call sites can
//! `?`-propagate naturally.

use std::error::Error as StdError;

use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::persistent_term::PersistentTermError;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// PersistentTermClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`PersistentTermClient`](crate::persistent_term::blocking::PersistentTermClient).
#[derive(Debug, thiserror::Error)]
pub enum PersistentTermClientError {
    /// Connect / dist-handshake failure during
    /// [`PersistentTermClient::connect`](crate::persistent_term::blocking::PersistentTermClient::connect).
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
    /// from `erly_inspect::persistent_term::PersistentTermError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (e.g. a non-list from `get/0`, or a
    /// non-map from `info/0`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A required key was absent from the `info/0` map reply.
    #[error("missing required info key `{key}` in {call}")]
    MissingInfoKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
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

impl crate::deps::erly_rpc_blocking::BlockingError for PersistentTermClientError {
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

impl From<PersistentTermError> for PersistentTermClientError {
    fn from(e: PersistentTermError) -> Self {
        match e {
            PersistentTermError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            PersistentTermError::UnexpectedReply { call, term } => {
                Self::UnexpectedReply { call, term }
            }
            PersistentTermError::MissingInfoKey { call, key } => Self::MissingInfoKey { call, key },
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
    fn rpc_timeout_displays_call_name() {
        let err = PersistentTermClientError::RpcTimeout {
            call: "persistent_term:get/0",
        };
        assert!(err.to_string().contains("persistent_term:get/0"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = PersistentTermClientError::NodeDown {
            call: "persistent_term:info",
        };
        assert!(err.to_string().contains("persistent_term:info"));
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

        let err = PersistentTermClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_persistent_term_error_flattens_unexpected_reply() {
        let codec_err = PersistentTermError::UnexpectedReply {
            call: "persistent_term:get/0",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: PersistentTermClientError = codec_err.into();
        match live_err {
            PersistentTermClientError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "persistent_term:get/0");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn from_persistent_term_error_flattens_missing_info_key() {
        let codec_err = PersistentTermError::MissingInfoKey {
            call: "persistent_term:info",
            key: "count",
        };
        let live_err: PersistentTermClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                PersistentTermClientError::MissingInfoKey { key: "count", .. }
            ),
            "expected MissingInfoKey(count), got {live_err:?}"
        );
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = PersistentTermClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
