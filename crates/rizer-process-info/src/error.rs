//! Error type for the sans-io process-info codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure
//! modes (decoder shape mismatches, encode-side RPC failures). The
//! live drive loop's failure modes (Connect, Adapter, RpcTimeout,
//! NodeDown) live in
//! `rizer_process_info_live::ProcessInfoLiveError`, which wraps this
//! type via `From<ProcessInfoError>`.

use rizer_etf::Term;
use rizer_rpc::RpcEncodeError;

use crate::Item;

pub use rizer_etf::TermDescription;

// ---------------------------------------------------------------------------
// ProcessInfoError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for `erlang:process_info/2`
/// and `erlang:processes/0`.
///
/// Covers the three codec-side failure modes: decoder-shape mismatches
/// (`UnexpectedReply`, `DecodeItem`) and the encode-side `RpcEncode`
/// from the local `Rpc` state machine. The live-drive-loop failures
/// (Connect, Adapter, RpcTimeout, NodeDown) live in
/// `rizer_process_info_live::ProcessInfoLiveError`, which wraps this
/// type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProcessInfoError {
    /// RPC reply was an unexpected shape (e.g. `{badrpc, {EXIT, _}}` from a
    /// `badarg` on an unknown item, or a top-level shape that is neither
    /// `undefined` nor a list).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Per-item decoder rejected the value -- the proplist arrived but a
    /// specific item's value did not match its declared shape.
    #[error("decode failed for item {item:?} in {call}: {got}")]
    DecodeItem {
        /// The remote call whose reply contained the bad item.
        call: &'static str,
        /// The item whose value was malformed.
        item: Item,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// Local `Rpc` state machine refused the encoding (only fires for
    /// `creation == 0`, which the wire layer never produces).
    #[error("rpc encode failed: {0}")]
    RpcEncode(#[source] RpcEncodeError),
}

impl From<RpcEncodeError> for ProcessInfoError {
    fn from(e: RpcEncodeError) -> Self {
        ProcessInfoError::RpcEncode(e)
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
        let err = ProcessInfoError::UnexpectedReply {
            call: "erlang:process_info",
            term: Box::new(Term::Atom(known_atom("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:process_info"), "{msg}");
    }

    #[test]
    fn decode_item_displays_item_and_call() {
        let err = ProcessInfoError::DecodeItem {
            call: "erlang:process_info",
            item: Item::Status,
            got: TermDescription::Atom("garbage".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:process_info"), "{msg}");
        assert!(msg.contains("Status"), "{msg}");
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = ProcessInfoError::from(inner);
        assert!(matches!(err, ProcessInfoError::RpcEncode(_)));
    }

    #[test]
    fn process_info_error_clone_and_eq() {
        let a = ProcessInfoError::RpcEncode(RpcEncodeError::SpawnNotNegotiated);
        let b = a.clone();
        assert_eq!(a, b);

        let c = ProcessInfoError::DecodeItem {
            call: "erlang:process_info",
            item: Item::Status,
            got: TermDescription::Integer(0),
        };
        let d = c.clone();
        assert_eq!(c, d);

        assert_ne!(a, c);
    }
}
