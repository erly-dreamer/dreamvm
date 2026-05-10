//! Error type for the live process-info wrapper.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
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
    /// A list.
    #[error("list")]
    List,
    /// A pid.
    #[error("pid")]
    Pid,
    /// A port.
    #[error("port")]
    Port,
    /// An Erlang map.
    #[error("map")]
    Map,
    /// A binary.
    #[error("binary")]
    Binary,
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
        Term::List { .. } => TermDescription::List,
        Term::Nil => TermDescription::List,
        Term::Pid(_) => TermDescription::Pid,
        Term::Port(_) => TermDescription::Port,
        Term::Map(_) => TermDescription::Map,
        Term::Binary(_) | Term::BitBinary { .. } => TermDescription::Binary,
        _ => TermDescription::OtherShape,
    }
}

// ---------------------------------------------------------------------------
// ProcessInfoLiveError
// ---------------------------------------------------------------------------

/// Errors returned by [`ProcessInfoLive`](crate::ProcessInfoLive).
#[derive(Debug, thiserror::Error)]
pub enum ProcessInfoLiveError {
    /// Connect / dist-handshake failure during
    /// [`ProcessInfoLive::connect`](crate::ProcessInfoLive::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    /// For the default [`DistConnection`] adapter this wraps a
    /// [`DistBlockingError`]; tests may surface their mock's own error
    /// type through the same variant.
    ///
    /// [`Adapter`]: crate::Adapter
    /// [`DistConnection`]: rizer_erldist_blocking::DistConnection
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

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

impl From<RpcEncodeError> for ProcessInfoLiveError {
    fn from(e: RpcEncodeError) -> Self {
        ProcessInfoLiveError::RpcEncode(e)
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
        let err = ProcessInfoLiveError::UnexpectedReply {
            call: "erlang:process_info",
            term: Box::new(Term::Atom(known_atom("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:process_info"), "{msg}");
    }

    #[test]
    fn decode_item_displays_item_and_call() {
        let err = ProcessInfoLiveError::DecodeItem {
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
        let err = ProcessInfoLiveError::from(inner);
        assert!(matches!(err, ProcessInfoLiveError::RpcEncode(_)));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = ProcessInfoLiveError::RpcTimeout {
            call: "erlang:process_info",
        };
        assert!(err.to_string().contains("erlang:process_info"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = ProcessInfoLiveError::NodeDown {
            call: "erlang:processes",
        };
        assert!(err.to_string().contains("erlang:processes"));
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

        let err = ProcessInfoLiveError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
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
        assert_eq!(describe_term(&t), TermDescription::List);
    }

    #[test]
    fn describe_term_nil() {
        assert_eq!(describe_term(&Term::Nil), TermDescription::List);
    }

    #[test]
    fn describe_term_pid() {
        use rizer_symbols::Pid;
        let a = known_atom("nonode@nohost");
        let p = Pid::new(a, 1, 0, 1);
        assert_eq!(describe_term(&Term::Pid(p)), TermDescription::Pid);
    }
}
