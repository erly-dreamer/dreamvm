//! Error type for the blocking `net_kernel` wrapper.
//!
//! Wraps `erly_inspect::net_kernel::NetKernelError` (the sans-io codec error)
//! and adds the five blocking-drive-loop failure modes: `Connect`,
//! `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`.
//! `From<NetKernelError>` flattens decoder errors into the matching
//! variants so call sites can `?`-propagate naturally.

use std::error::Error as StdError;

use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::net_kernel::NetKernelError;
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// NetKernelClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`NetKernelClient`](crate::net_kernel::blocking::NetKernelClient).
#[derive(Debug, thiserror::Error)]
pub enum NetKernelClientError {
    /// Connect / dist-handshake failure during
    /// [`NetKernelClient::connect`](crate::net_kernel::blocking::NetKernelClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: erly_dist::blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// Lifted from `erly_inspect::net_kernel::NetKernelError::BadRpc`; see that type
    /// for the full OTP source reference.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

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

impl crate::deps::erly_rpc_blocking::BlockingError for NetKernelClientError {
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

impl From<NetKernelError> for NetKernelClientError {
    fn from(e: NetKernelError) -> Self {
        match e {
            NetKernelError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            NetKernelError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            NetKernelError::MissingStateKey { call, key } => Self::MissingStateKey { call, key },
            NetKernelError::DecodeState { call, field, got } => {
                Self::DecodeState { call, field, got }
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
    use crate::net_kernel::NetKernelError;
    use dreamvm_test_support::otp_harness::mock::atom_term;
    use erly_etf::Term;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = NetKernelClientError::RpcTimeout {
            call: "net_kernel:nodename",
        };
        assert!(err.to_string().contains("net_kernel:nodename"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = NetKernelClientError::NodeDown {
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

        let err = NetKernelClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_net_kernel_error_lifts_bad_rpc() {
        let reason = Box::new(atom_term("nodedown"));
        let codec_err = NetKernelError::BadRpc {
            call: "net_kernel:nodename",
            reason: reason.clone(),
        };
        let live_err: NetKernelClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                NetKernelClientError::BadRpc {
                    call: "net_kernel:nodename",
                    ..
                }
            ),
            "expected BadRpc, got {live_err:?}"
        );
    }

    #[test]
    fn from_net_kernel_error_non_badrpc_goes_to_unexpected_reply() {
        let codec_err = NetKernelError::UnexpectedReply {
            call: "net_kernel:get_state",
            term: Box::new(atom_term("weird")),
        };
        let live_err: NetKernelClientError = codec_err.into();
        assert!(
            matches!(live_err, NetKernelClientError::UnexpectedReply { .. }),
            "expected UnexpectedReply, got {live_err:?}"
        );
    }

    #[test]
    fn from_net_kernel_error_flattens_unexpected_reply() {
        let codec_err = NetKernelError::UnexpectedReply {
            call: "net_kernel:nodename",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: NetKernelClientError = codec_err.into();
        match live_err {
            NetKernelClientError::UnexpectedReply { call, .. } => {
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
        let live_err: NetKernelClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                NetKernelClientError::MissingStateKey { key: "started", .. }
            ),
            "expected MissingStateKey(started), got {live_err:?}"
        );
    }

    #[test]
    fn from_net_kernel_error_flattens_decode_state() {
        let codec_err = NetKernelError::DecodeState {
            call: "net_kernel:get_state",
            field: "started",
            got: erly_etf::describe_term(&Term::SmallInteger(1)),
        };
        let live_err: NetKernelClientError = codec_err.into();
        assert!(matches!(live_err, NetKernelClientError::DecodeState { .. }));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = NetKernelClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
