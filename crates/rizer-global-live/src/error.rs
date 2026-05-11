//! Error type for the live `global` wrapper.
//!
//! Wraps `rizer_global::GlobalError` (the sans-io codec error) and adds the
//! four live-drive-loop failure modes: `Connect`, `Adapter`, `RpcTimeout`,
//! `NodeDown`. Per ADR 0017's API-stability commitment the variant set
//! mirrors the pre-split shape; `From<GlobalError>` flattens decoder errors
//! into the matching variants so call sites can `?`-propagate naturally.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_global::GlobalError;
use rizer_rpc::RpcEncodeError;

// ---------------------------------------------------------------------------
// GlobalLiveError
// ---------------------------------------------------------------------------

/// Errors returned by [`GlobalLive`](crate::GlobalLive).
#[derive(Debug, thiserror::Error)]
pub enum GlobalLiveError {
    /// Connect / dist-handshake failure during
    /// [`GlobalLive::connect`](crate::GlobalLive::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: rizer_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// RPC reply was an unexpected shape (e.g. a non-list from
    /// `registered_names`, or a non-pid/non-undefined from `whereis_name`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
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

impl From<RpcEncodeError> for GlobalLiveError {
    fn from(e: RpcEncodeError) -> Self {
        GlobalLiveError::RpcEncode(e)
    }
}

impl From<GlobalError> for GlobalLiveError {
    fn from(e: GlobalError) -> Self {
        match e {
            GlobalError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            GlobalError::RpcEncode(e) => Self::RpcEncode(e),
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
        let err = GlobalLiveError::RpcTimeout {
            call: "global:registered_names",
        };
        assert!(err.to_string().contains("global:registered_names"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = GlobalLiveError::NodeDown {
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

        let err = GlobalLiveError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_global_error_flattens_unexpected_reply() {
        use rizer_otp_harness::mock::atom_term;
        let codec_err = GlobalError::UnexpectedReply {
            call: "global:registered_names",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: GlobalLiveError = codec_err.into();
        match live_err {
            GlobalLiveError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "global:registered_names");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = GlobalLiveError::from(inner);
        assert!(matches!(err, GlobalLiveError::RpcEncode(_)));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = GlobalLiveError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
