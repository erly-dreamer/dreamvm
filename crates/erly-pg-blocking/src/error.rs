//! Error type for the blocking `pg` wrapper.
//!
//! Wraps `erly_pg::PgError` (the sans-io codec error) and adds the blocking
//! live-drive-loop and caller-identity failure modes. `From<PgError>` flattens
//! decoder errors into the matching variants so call sites can `?`-propagate
//! naturally.

use std::error::Error as StdError;

use erly_erldist_blocking::DistBlockingError;
use erly_etf::Term;
use erly_pg::PgError;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// PgClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`PgClient`](crate::PgClient).
#[derive(Debug, thiserror::Error)]
pub enum PgClientError {
    /// Connect / dist-handshake failure during
    /// [`PgClient::connect`](crate::PgClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: erly_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 540-563). The `reason` field preserves the
    /// full reason term so consumers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    ///
    /// For `which_groups`, the `{badrpc, {'EXIT', {badarg, _}}}` shape also
    /// surfaces here (unknown scope: `pg.erl` lines 411-413 has no
    /// `try`/`catch` around its `ets:match` call). `get_members` and
    /// `get_local_members` catch `error:badarg` internally and return `[]` for
    /// unknown scopes, so they produce this variant only for genuine crashes.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape. Two real-world triggers:
    ///
    /// 1. **`which_groups` against an unknown scope.** `pg:which_groups/1`
    ///    (`pg.erl` lines 411-413) has **no `try`/`catch`** around its
    ///    `ets:match` call, so an unknown scope lets the ETS `badarg`
    ///    propagate; the rex worker exits and the reply arrives as
    ///    `{badrpc, {'EXIT', {badarg, _}}}`. This now surfaces as `BadRpc`.
    /// 2. **Malformed envelope.** A reply term that is not a list at
    ///    all -- e.g. a bare atom or tuple where the wire shape demands
    ///    `[Term]` or `[pid()]`.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// An element of the member list was not a `Pid`.
    #[error("decode failed for member in {call}: {got}")]
    DecodeMember {
        /// The remote call whose reply contained the bad element.
        call: &'static str,
        /// Description of the unexpected element shape.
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
    /// which is not a valid distribution-tier caller identity (ADR 0012).
    ///
    /// [`HandshakeIdentity`]: erly_erldist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(erly_rpc::ZeroCreation),
}

impl erly_rpc_blocking::BlockingError for PgClientError {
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
    fn from_zero_creation(source: erly_rpc::ZeroCreation) -> Self {
        Self::ZeroCreation(source)
    }
}

impl From<PgError> for PgClientError {
    fn from(e: PgError) -> Self {
        match e {
            PgError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            PgError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            PgError::DecodeMember { call, got } => Self::DecodeMember { call, got },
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
        let err = PgClientError::RpcTimeout {
            call: "pg:which_groups",
        };
        assert!(err.to_string().contains("pg:which_groups"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = PgClientError::NodeDown {
            call: "pg:get_members",
        };
        assert!(err.to_string().contains("pg:get_members"));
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

        let err = PgClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_pg_error_lifts_bad_rpc() {
        use erly_otp_harness::mock::atom_term;
        let reason = Box::new(atom_term("nodedown"));
        let codec_err = PgError::BadRpc {
            call: "pg:which_groups",
            reason: reason.clone(),
        };
        let live_err: PgClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                PgClientError::BadRpc {
                    call: "pg:which_groups",
                    ..
                }
            ),
            "expected BadRpc, got {live_err:?}"
        );
    }

    #[test]
    fn from_pg_error_non_badrpc_goes_to_unexpected_reply() {
        use erly_otp_harness::mock::atom_term;
        let codec_err = PgError::UnexpectedReply {
            call: "pg:get_members",
            term: Box::new(atom_term("weird")),
        };
        let live_err: PgClientError = codec_err.into();
        assert!(
            matches!(live_err, PgClientError::UnexpectedReply { .. }),
            "expected UnexpectedReply, got {live_err:?}"
        );
    }

    #[test]
    fn from_pg_error_flattens_unexpected_reply() {
        use erly_otp_harness::mock::atom_term;
        let codec_err = PgError::UnexpectedReply {
            call: "pg:which_groups",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: PgClientError = codec_err.into();
        match live_err {
            PgClientError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "pg:which_groups");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    #[test]
    fn from_pg_error_flattens_decode_member() {
        let codec_err = PgError::DecodeMember {
            call: "pg:get_members",
            got: TermDescription::Atom("not_a_pid".to_owned()),
        };
        let live_err: PgClientError = codec_err.into();
        match live_err {
            PgClientError::DecodeMember { call, .. } => {
                assert_eq!(call, "pg:get_members");
            }
            other => panic!("expected DecodeMember, got {other:?}"),
        }
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = PgClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn zero_creation_from_blocking_error_displays_source_message() {
        let err = <PgClientError as erly_rpc_blocking::BlockingError>::from_zero_creation(
            erly_rpc::ZeroCreation,
        );
        assert!(matches!(err, PgClientError::ZeroCreation(_)));
        let msg = err.to_string();
        assert!(
            msg.contains("handshake identity has zero creation"),
            "{msg}"
        );
    }
}
