//! Error type for the sans-io `global` codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, encode-side RPC failures). The live drive
//! loop's failure modes (Connect, Adapter, RpcTimeout, NodeDown) live in
//! `rizer_global_live::GlobalLiveError`, which wraps this type via
//! `From<GlobalError>`.

use rizer_etf::Term;
use rizer_rpc::RpcEncodeError;

// ---------------------------------------------------------------------------
// GlobalError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `global` BIF family.
///
/// Covers the two failure modes that surface without I/O: decoder-shape
/// mismatches (`UnexpectedReply`) and the encode-side `RpcEncode` from
/// the local `Rpc` state machine. The live-drive-loop failures
/// (Connect, Adapter, RpcTimeout, NodeDown) live in
/// `rizer_global_live::GlobalLiveError`, which wraps this type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GlobalError {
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
}

impl From<RpcEncodeError> for GlobalError {
    fn from(e: RpcEncodeError) -> Self {
        GlobalError::RpcEncode(e)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_symbols::Atom;

    fn known_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = GlobalError::UnexpectedReply {
            call: "global:registered_names",
            term: Box::new(Term::Atom(known_atom("badrpc"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("global:registered_names"), "{msg}");
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = GlobalError::from(inner);
        assert!(matches!(err, GlobalError::RpcEncode(_)));
    }

    #[test]
    fn global_error_clone_and_eq() {
        let a = GlobalError::RpcEncode(RpcEncodeError::SpawnNotNegotiated);
        let b = a.clone();
        assert_eq!(a, b);

        let c = GlobalError::UnexpectedReply {
            call: "global:registered_names",
            term: Box::new(Term::Nil),
        };
        let d = c.clone();
        assert_eq!(c, d);

        assert_ne!(a, c);
    }
}
