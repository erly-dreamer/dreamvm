//! Error type for the sans-io process-info codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure
//! modes (decoder shape mismatches, encode-side RPC failures). The
//! blocking drive loop's failure modes (Connect, Adapter, RpcTimeout,
//! NodeDown) live in
//! `rizer_process_info_blocking::ProcessInfoClientError`, which wraps this
//! type via `From<ProcessInfoError>`.

use rizer_etf::Term;

use crate::Item;

pub use rizer_etf::TermDescription;

// ---------------------------------------------------------------------------
// ProcessInfoError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for `erlang:process_info/2`
/// and `erlang:processes/0`.
///
/// Covers the codec-side failure modes: the `{badrpc, Reason}` remote-crash
/// envelope (`BadRpc`), decoder-shape mismatches (`UnexpectedReply`,
/// `DecodeItem`). The blocking-drive-loop failures (Connect, Adapter, RpcTimeout,
/// NodeDown) live in `rizer_process_info_blocking::ProcessInfoClientError`, which
/// wraps this type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProcessInfoError {
    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 550-563). The `reason` field preserves the
    /// full reason term so consumers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (a top-level shape that is neither
    /// `undefined` nor a list, or a non-pid in the `processes/0` reply).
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
    fn process_info_error_clone_and_eq() {
        let a = ProcessInfoError::DecodeItem {
            call: "erlang:process_info",
            item: Item::Status,
            got: TermDescription::Atom("garbage".to_owned()),
        };
        let b = a.clone();
        assert_eq!(a, b);

        let c = ProcessInfoError::UnexpectedReply {
            call: "erlang:process_info",
            term: Box::new(Term::Atom(known_atom("nope"))),
        };
        assert_ne!(a, c);
    }
}
