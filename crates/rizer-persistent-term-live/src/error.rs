//! Error type for the live `persistent_term` wrapper.
//!
//! Wraps `rizer_persistent_term::PersistentTermError` (the sans-io codec error)
//! and adds the four live-drive-loop failure modes: `Connect`, `Adapter`,
//! `RpcTimeout`, `NodeDown`. Per ADR 0017's API-stability commitment, the
//! variant set mirrors the pre-split shape; `From<PersistentTermError>`
//! flattens decoder errors into the matching variants so call sites can
//! `?`-propagate naturally.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_persistent_term::PersistentTermError;
use rizer_rpc::RpcEncodeError;

// ---------------------------------------------------------------------------
// PersistentTermLiveError
// ---------------------------------------------------------------------------

/// Errors returned by [`PersistentTermLive`](crate::PersistentTermLive).
#[derive(Debug, thiserror::Error)]
pub enum PersistentTermLiveError {
    /// Connect / dist-handshake failure during
    /// [`PersistentTermLive::connect`](crate::PersistentTermLive::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: rizer_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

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

    /// Local `Rpc` state machine refused the encoding (only fires for
    /// `creation == 0`, which the wire layer never produces; ADR 0012).
    #[error("rpc encode failed: {0}")]
    RpcEncode(#[source] RpcEncodeError),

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
}

impl From<RpcEncodeError> for PersistentTermLiveError {
    fn from(e: RpcEncodeError) -> Self {
        PersistentTermLiveError::RpcEncode(e)
    }
}

impl From<PersistentTermError> for PersistentTermLiveError {
    fn from(e: PersistentTermError) -> Self {
        match e {
            PersistentTermError::UnexpectedReply { call, term } => {
                Self::UnexpectedReply { call, term }
            }
            PersistentTermError::MissingInfoKey { call, key } => Self::MissingInfoKey { call, key },
            PersistentTermError::RpcEncode(e) => Self::RpcEncode(e),
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_otp_harness::mock::atom_term;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = PersistentTermLiveError::RpcTimeout {
            call: "persistent_term:get/0",
        };
        assert!(err.to_string().contains("persistent_term:get/0"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = PersistentTermLiveError::NodeDown {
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

        let err = PersistentTermLiveError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_persistent_term_error_flattens_unexpected_reply() {
        let codec_err = PersistentTermError::UnexpectedReply {
            call: "persistent_term:get/0",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: PersistentTermLiveError = codec_err.into();
        match live_err {
            PersistentTermLiveError::UnexpectedReply { call, .. } => {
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
        let live_err: PersistentTermLiveError = codec_err.into();
        assert!(
            matches!(
                live_err,
                PersistentTermLiveError::MissingInfoKey { key: "count", .. }
            ),
            "expected MissingInfoKey(count), got {live_err:?}"
        );
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = PersistentTermLiveError::from(inner);
        assert!(matches!(err, PersistentTermLiveError::RpcEncode(_)));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = PersistentTermLiveError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
