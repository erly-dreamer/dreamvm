//! Error type for the live `pg` wrapper.
//!
//! Wraps `rizer_pg::PgError` (the sans-io codec error) and adds the four
//! live-drive-loop failure modes: `Connect`, `Adapter`, `RpcTimeout`,
//! `NodeDown`. Per ADR 0017's API-stability commitment the variant set
//! mirrors the pre-split shape; `From<PgError>` flattens decoder errors
//! into the matching variants so call sites can `?`-propagate naturally.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_pg::{PgError, TermDescription};
use rizer_rpc::RpcEncodeError;

// ---------------------------------------------------------------------------
// PgLiveError
// ---------------------------------------------------------------------------

/// Errors returned by [`PgLive`](crate::PgLive).
#[derive(Debug, thiserror::Error)]
pub enum PgLiveError {
    /// Connect / dist-handshake failure during
    /// [`PgLive::connect`](crate::PgLive::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: rizer_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// RPC reply was an unexpected shape (e.g. `{badrpc, {EXIT, _}}` from
    /// an unknown scope on older OTP, or a malformed envelope).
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

impl From<RpcEncodeError> for PgLiveError {
    fn from(e: RpcEncodeError) -> Self {
        PgLiveError::RpcEncode(e)
    }
}

impl From<PgError> for PgLiveError {
    fn from(e: PgError) -> Self {
        match e {
            PgError::UnexpectedReply { call, term } => Self::UnexpectedReply { call, term },
            PgError::DecodeMember { call, got } => Self::DecodeMember { call, got },
            PgError::RpcEncode(e) => Self::RpcEncode(e),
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
        let err = PgLiveError::RpcTimeout {
            call: "pg:which_groups",
        };
        assert!(err.to_string().contains("pg:which_groups"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = PgLiveError::NodeDown {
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

        let err = PgLiveError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn from_pg_error_flattens_unexpected_reply() {
        use rizer_otp_harness::mock::atom_term;
        let codec_err = PgError::UnexpectedReply {
            call: "pg:which_groups",
            term: Box::new(atom_term("badrpc")),
        };
        let live_err: PgLiveError = codec_err.into();
        match live_err {
            PgLiveError::UnexpectedReply { call, .. } => {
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
        let live_err: PgLiveError = codec_err.into();
        match live_err {
            PgLiveError::DecodeMember { call, .. } => {
                assert_eq!(call, "pg:get_members");
            }
            other => panic!("expected DecodeMember, got {other:?}"),
        }
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = PgLiveError::from(inner);
        assert!(matches!(err, PgLiveError::RpcEncode(_)));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = PgLiveError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
