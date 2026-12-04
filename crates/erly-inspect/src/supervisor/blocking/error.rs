//! Error type for the live `supervisor` wrapper.
//!
//! Wraps `erly_inspect::supervisor::SupervisorError` (the sans-io codec error)
//! and adds the four live-drive-loop failure modes: `Connect`, `Adapter`,
//! `RpcTimeout`, `NodeDown`. The variant set mirrors the pre-split
//! shape; `From<SupervisorError>` flattens
//! decoder errors into the matching variants so call sites can
//! `?`-propagate naturally.

use std::error::Error as StdError;

use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::supervisor::SupervisorError;
use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// SupervisorClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`SupervisorClient`](crate::supervisor::blocking::SupervisorClient).
#[derive(Debug, thiserror::Error)]
pub enum SupervisorClientError {
    /// Connect / dist-handshake failure during
    /// [`SupervisorClient::connect`](crate::supervisor::blocking::SupervisorClient::connect).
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
    /// `erly_inspect::supervisor::SupervisorError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (e.g. a non-list from
    /// `which_children`, or a non-proplist from `count_children`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A child entry in the `which_children` reply was malformed.
    #[error("malformed child entry in {call}: got {got:?}")]
    DecodeChild {
        /// The remote call whose child entry was malformed.
        call: &'static str,
        /// A description of the offending term.
        got: TermDescription,
    },

    /// A required counter key was absent from the `count_children` proplist.
    #[error("missing required counter key `{key}` in {call}")]
    MissingCountKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
    },

    /// A counter value in the `count_children` proplist was present but had
    /// an unexpected shape (not a non-negative integer).
    ///
    /// Mirrors `SupervisorError::MalformedCountValue`.
    #[error("malformed count value for key `{key}` in {call}: got {got:?}")]
    MalformedCountValue {
        /// The remote call whose reply contained the malformed value.
        call: &'static str,
        /// The key whose value was malformed.
        key: &'static str,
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

    /// A child-mutating BIF (`restart_child`, `terminate_child`,
    /// `delete_child`) or the `which_child` query returned a documented
    /// `{error, Reason}`; for `which_child` this covers the implemented
    /// `simple_one_for_one` strategy refusal (`supervisor.erl:1182-1185`).
    /// Mirrors `SupervisorError::ChildMutationFailed`.
    #[error("{call} failed: {reason:?}")]
    ChildMutationFailed {
        /// The remote call.
        call: &'static str,
        /// The typed failure reason from OTP.
        reason: crate::supervisor::ChildMutationReason,
    },

    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),
}

impl crate::deps::erly_rpc_blocking::BlockingError for SupervisorClientError {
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

impl From<SupervisorError> for SupervisorClientError {
    fn from(e: SupervisorError) -> Self {
        match e {
            SupervisorError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            SupervisorError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            SupervisorError::DecodeChild { call, got } => Self::DecodeChild { call, got },
            SupervisorError::MissingCountKey { call, key } => Self::MissingCountKey { call, key },
            SupervisorError::MalformedCountValue { call, key, got } => {
                Self::MalformedCountValue { call, key, got }
            }
            SupervisorError::ChildMutationFailed { call, reason } => {
                Self::ChildMutationFailed { call, reason }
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
    use dreamvm_test_support::otp_harness::mock::atom_term;
    use erly_etf::Term;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = SupervisorClientError::RpcTimeout {
            call: "supervisor:which_children",
        };
        assert!(err.to_string().contains("supervisor:which_children"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = SupervisorClientError::NodeDown {
            call: "supervisor:count_children",
        };
        assert!(err.to_string().contains("supervisor:count_children"));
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

        let err = SupervisorClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_supervisor_error_flattens_bad_rpc() {
        let codec_err = SupervisorError::BadRpc {
            call: "supervisor:which_children",
            reason: Box::new(atom_term("nodedown")),
        };
        let live_err: SupervisorClientError = codec_err.into();
        match live_err {
            SupervisorClientError::BadRpc { call, .. } => {
                assert_eq!(call, "supervisor:which_children");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn from_supervisor_error_flattens_unexpected_reply() {
        let codec_err = SupervisorError::UnexpectedReply {
            call: "supervisor:which_children",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: SupervisorClientError = codec_err.into();
        match live_err {
            SupervisorClientError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "supervisor:which_children");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn from_supervisor_error_flattens_missing_count_key() {
        let codec_err = SupervisorError::MissingCountKey {
            call: "supervisor:count_children",
            key: "specs",
        };
        let live_err: SupervisorClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                SupervisorClientError::MissingCountKey { key: "specs", .. }
            ),
            "expected MissingCountKey(specs), got {live_err:?}"
        );
    }

    #[test]
    fn from_supervisor_error_flattens_decode_child() {
        let codec_err = SupervisorError::DecodeChild {
            call: "supervisor:which_children",
            got: erly_etf::describe_term(&Term::SmallInteger(1)),
        };
        let live_err: SupervisorClientError = codec_err.into();
        assert!(matches!(
            live_err,
            SupervisorClientError::DecodeChild { .. }
        ));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = SupervisorClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
