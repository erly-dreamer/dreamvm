//! Error type for the sans-io system-info codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure
//! modes (decoder shape mismatches, encode-side RPC failures). The
//! live drive loop's failure modes (Connect, Adapter, RpcTimeout,
//! NodeDown) live in
//! `rizer_system_info_live::SystemInfoLiveError`, which wraps this
//! type via `From<SystemInfoError>`.

use rizer_etf::Term;
use rizer_rpc::RpcEncodeError;

use crate::keys::{MemoryType, StatisticsKey, SystemInfoKey};

// ---------------------------------------------------------------------------
// TermDescription
// ---------------------------------------------------------------------------

/// A thin, cloneable description of an unexpected `Term` shape.
///
/// Carries enough information for a useful error message without cloning
/// potentially-large sub-trees.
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
// ErrorKey
// ---------------------------------------------------------------------------

/// Identifies which key family produced a decode error.
///
/// Cheap to clone; carried inside `SystemInfoError::DecodeKey`
/// (and the live wrapping `SystemInfoLiveError::DecodeKey`
/// downstream in `rizer-system-info-live`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKey {
    /// Error decoding a `system_info` key.
    SystemInfo(SystemInfoKey),
    /// Error decoding a `statistics` key.
    Statistics(StatisticsKey),
    /// Error decoding a `memory` type.
    Memory(MemoryType),
    /// Error decoding a `nodes` reply element.
    Nodes,
    /// Error decoding a `system_flag` reply (flag wire name).
    SystemFlag(&'static str),
}

// ---------------------------------------------------------------------------
// SystemInfoError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the system-info BIF family.
///
/// Covers the three codec-side failure modes. The live drive loop's
/// failure modes (Connect, Adapter, RpcTimeout, NodeDown) live in
/// `rizer_system_info_live::SystemInfoLiveError`, which wraps this type.
#[derive(Debug, thiserror::Error)]
pub enum SystemInfoError {
    /// RPC reply was an unexpected shape (e.g. `{badrpc, {EXIT, _}}` from
    /// a `badarg` for an unknown or unsupported key).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Per-key decoder rejected the value -- the reply arrived but a specific
    /// key's value did not match its declared shape.
    #[error("decode failed for key {key:?} in {call}: {got}")]
    DecodeKey {
        /// The remote call whose reply contained the bad value.
        call: &'static str,
        /// Which key family and key produced the error.
        key: ErrorKey,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// Local `Rpc` state machine refused the encoding (only fires for
    /// `creation == 0`, which the wire layer never produces).
    #[error("rpc encode failed: {0}")]
    RpcEncode(#[source] RpcEncodeError),
}

impl From<RpcEncodeError> for SystemInfoError {
    fn from(e: RpcEncodeError) -> Self {
        SystemInfoError::RpcEncode(e)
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
        let err = SystemInfoError::UnexpectedReply {
            call: "erlang:system_info",
            term: Box::new(Term::Atom(known_atom("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:system_info"), "{msg}");
    }

    #[test]
    fn decode_key_displays_key_and_call() {
        let err = SystemInfoError::DecodeKey {
            call: "erlang:system_info",
            key: ErrorKey::SystemInfo(SystemInfoKey::OtpRelease),
            got: TermDescription::Atom("garbage".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:system_info"), "{msg}");
        assert!(msg.contains("OtpRelease"), "{msg}");
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = SystemInfoError::from(inner);
        assert!(matches!(err, SystemInfoError::RpcEncode(_)));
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
    fn describe_term_nil() {
        assert_eq!(
            describe_term(&Term::Nil),
            TermDescription::List { length: 0 }
        );
    }

    #[test]
    fn decode_key_statistics_displays() {
        let err = SystemInfoError::DecodeKey {
            call: "erlang:statistics",
            key: ErrorKey::Statistics(StatisticsKey::RunQueue),
            got: TermDescription::Atom("bad".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:statistics"), "{msg}");
        assert!(msg.contains("RunQueue"), "{msg}");
    }

    #[test]
    fn decode_key_memory_displays() {
        let err = SystemInfoError::DecodeKey {
            call: "erlang:memory",
            key: ErrorKey::Memory(MemoryType::Total),
            got: TermDescription::OtherShape,
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:memory"), "{msg}");
        assert!(msg.contains("Total"), "{msg}");
    }
}
