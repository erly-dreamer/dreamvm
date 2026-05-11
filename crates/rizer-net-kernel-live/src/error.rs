//! Error type for the live `net_kernel` wrapper.
//!
//! Wraps `rizer_net_kernel::NetKernelError` (the sans-io codec error)
//! and adds the four live-drive-loop failure modes: `Connect`, `Adapter`,
//! `RpcTimeout`, `NodeDown`. Per ADR 0017's API-stability commitment, the
//! variant set mirrors the pre-split shape; `From<NetKernelError>` flattens
//! decoder errors into the matching variants so call sites can
//! `?`-propagate naturally.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_net_kernel::{NetKernelError, TermDescription};
use rizer_rpc::RpcEncodeError;

// ---------------------------------------------------------------------------
// NetKernelLiveError
// ---------------------------------------------------------------------------

/// Errors returned by [`NetKernelLive`](crate::NetKernelLive).
#[derive(Debug, thiserror::Error)]
pub enum NetKernelLiveError {
    /// Connect / dist-handshake failure during
    /// [`NetKernelLive::connect`](crate::NetKernelLive::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: rizer_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// RPC reply was an unexpected shape.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A required key was absent from the `get_state` map reply.
    #[error("missing required key `{key}` in {call} reply")]
    MissingStateKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
    },

    /// An enum-valued field in the `get_state` map held an unrecognised atom.
    #[error("unrecognised value for field `{field}` in {call}: {got:?}")]
    DecodeState {
        /// The remote call that produced the unrecognised value.
        call: &'static str,
        /// Which field held the unrecognised value.
        field: &'static str,
        /// A description of the offending term.
        got: TermDescription,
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

impl From<RpcEncodeError> for NetKernelLiveError {
    fn from(e: RpcEncodeError) -> Self {
        NetKernelLiveError::RpcEncode(e)
    }
}

impl From<NetKernelError> for NetKernelLiveError {
    fn from(e: NetKernelError) -> Self {
        match e {
            NetKernelError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            NetKernelError::MissingStateKey { call, key } => Self::MissingStateKey { call, key },
            NetKernelError::DecodeState { call, field, got } => {
                Self::DecodeState { call, field, got }
            }
            NetKernelError::RpcEncode(e) => Self::RpcEncode(e),
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_etf::Term;
    use rizer_net_kernel::NetKernelError;
    use rizer_otp_harness::mock::atom_term;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = NetKernelLiveError::RpcTimeout {
            call: "net_kernel:nodename",
        };
        assert!(err.to_string().contains("net_kernel:nodename"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = NetKernelLiveError::NodeDown {
            call: "net_kernel:get_state",
        };
        assert!(err.to_string().contains("net_kernel:get_state"));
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

        let err = NetKernelLiveError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_net_kernel_error_flattens_unexpected_reply() {
        let codec_err = NetKernelError::UnexpectedReply {
            call: "net_kernel:nodename",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: NetKernelLiveError = codec_err.into();
        match live_err {
            NetKernelLiveError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "net_kernel:nodename");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn from_net_kernel_error_flattens_missing_state_key() {
        let codec_err = NetKernelError::MissingStateKey {
            call: "net_kernel:get_state",
            key: "started",
        };
        let live_err: NetKernelLiveError = codec_err.into();
        assert!(
            matches!(
                live_err,
                NetKernelLiveError::MissingStateKey { key: "started", .. }
            ),
            "expected MissingStateKey(started), got {live_err:?}"
        );
    }

    #[test]
    fn from_net_kernel_error_flattens_decode_state() {
        let codec_err = NetKernelError::DecodeState {
            call: "net_kernel:get_state",
            field: "started",
            got: rizer_etf::describe_term(&Term::SmallInteger(1)),
        };
        let live_err: NetKernelLiveError = codec_err.into();
        assert!(matches!(live_err, NetKernelLiveError::DecodeState { .. }));
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = NetKernelLiveError::from(inner);
        assert!(matches!(err, NetKernelLiveError::RpcEncode(_)));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = NetKernelLiveError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
