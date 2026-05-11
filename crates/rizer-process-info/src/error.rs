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

// ---------------------------------------------------------------------------
// TermDescription
// ---------------------------------------------------------------------------

/// A thin, cloneable description of an unexpected `Term` shape.
///
/// Avoids boxing the full `Term` graph in `DecodeItem` errors (the payload
/// is included in `UnexpectedReply` already). The description carries enough
/// information for a useful error message without cloning potentially-large
/// sub-trees.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TermDescription {
    /// An atom with the given string value.
    #[error("atom `{0}`")]
    Atom(String),
    /// A small integer or integer with the given value.
    #[error("integer {0}")]
    Integer(i64),
    /// A tuple of the given arity.
    #[error("tuple/{0}")]
    Tuple(usize),
    /// A list with the given head length.
    #[error("list({length})")]
    List {
        /// Number of elements in the list head.
        length: usize,
    },
    /// A pid.
    #[error("pid")]
    Pid,
    /// A port.
    #[error("port")]
    Port,
    /// An Erlang map with the given entry count.
    #[error("map({entries})")]
    Map {
        /// Number of key-value pairs in the map.
        entries: usize,
    },
    /// A binary with the given byte count.
    #[error("binary({bytes})")]
    Binary {
        /// Number of bytes in the binary.
        bytes: usize,
    },
    /// Any other shape not categorised above.
    #[error("other term shape")]
    OtherShape,
}

/// Produce a `TermDescription` from any `Term`.
pub(crate) fn describe_term(t: &Term) -> TermDescription {
    match t {
        Term::Atom(a) => TermDescription::Atom(a.as_str().to_owned()),
        Term::SmallInteger(n) => TermDescription::Integer(*n as i64),
        Term::Integer(n) => TermDescription::Integer(*n as i64),
        Term::BigInt(_) => TermDescription::Integer(0),
        Term::Tuple(elems) => TermDescription::Tuple(elems.len()),
        Term::List { elements, .. } => TermDescription::List {
            length: elements.len(),
        },
        Term::Nil => TermDescription::List { length: 0 },
        Term::Pid(_) => TermDescription::Pid,
        Term::Port(_) => TermDescription::Port,
        Term::Map(pairs) => TermDescription::Map {
            entries: pairs.len(),
        },
        Term::Binary(bytes) => TermDescription::Binary { bytes: bytes.len() },
        Term::BitBinary(bb) => TermDescription::Binary {
            bytes: bb.bytes().len(),
        },
        _ => TermDescription::OtherShape,
    }
}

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
#[derive(Debug, thiserror::Error)]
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
    fn describe_term_atom() {
        let t = Term::Atom(known_atom("hello"));
        assert_eq!(describe_term(&t), TermDescription::Atom("hello".to_owned()));
    }

    #[test]
    fn describe_term_small_integer() {
        let t = Term::SmallInteger(42);
        assert_eq!(describe_term(&t), TermDescription::Integer(42));
    }

    #[test]
    fn describe_term_tuple() {
        let t = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        assert_eq!(describe_term(&t), TermDescription::Tuple(2));
    }

    #[test]
    fn describe_term_list() {
        let t = Term::List {
            elements: vec![],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(describe_term(&t), TermDescription::List { length: 0 });
    }

    #[test]
    fn describe_term_nil() {
        assert_eq!(
            describe_term(&Term::Nil),
            TermDescription::List { length: 0 }
        );
    }

    #[test]
    fn describe_term_pid() {
        use rizer_symbols::Pid;
        let a = known_atom("nonode@nohost");
        let p = Pid::new(a, 1, 0, 1);
        assert_eq!(describe_term(&Term::Pid(p)), TermDescription::Pid);
    }
}
