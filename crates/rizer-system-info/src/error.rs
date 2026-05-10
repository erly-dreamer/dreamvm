//! Error type for the live system-info wrapper.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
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
// ErrorKey
// ---------------------------------------------------------------------------

/// Identifies which key family produced a decode error.
///
/// Cheap to clone; carried inside `SystemInfoLiveError::DecodeKey`.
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
// SystemInfoLiveError
// ---------------------------------------------------------------------------

/// Errors returned by [`SystemInfoLive`](crate::SystemInfoLive).
#[derive(Debug, thiserror::Error)]
pub enum SystemInfoLiveError {
    /// Connect / dist-handshake failure during
    /// [`SystemInfoLive::connect`](crate::SystemInfoLive::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: crate::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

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

impl From<RpcEncodeError> for SystemInfoLiveError {
    fn from(e: RpcEncodeError) -> Self {
        SystemInfoLiveError::RpcEncode(e)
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
        let err = SystemInfoLiveError::UnexpectedReply {
            call: "erlang:system_info",
            term: Box::new(Term::Atom(known_atom("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:system_info"), "{msg}");
    }

    #[test]
    fn decode_key_displays_key_and_call() {
        let err = SystemInfoLiveError::DecodeKey {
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
        let err = SystemInfoLiveError::from(inner);
        assert!(matches!(err, SystemInfoLiveError::RpcEncode(_)));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = SystemInfoLiveError::RpcTimeout {
            call: "erlang:statistics",
        };
        assert!(err.to_string().contains("erlang:statistics"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = SystemInfoLiveError::NodeDown {
            call: "erlang:memory",
        };
        assert!(err.to_string().contains("erlang:memory"));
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

        let err = SystemInfoLiveError::Adapter(Box::new(MockErr));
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
    fn describe_term_nil() {
        assert_eq!(describe_term(&Term::Nil), TermDescription::List);
    }

    #[test]
    fn decode_key_statistics_displays() {
        let err = SystemInfoLiveError::DecodeKey {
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
        let err = SystemInfoLiveError::DecodeKey {
            call: "erlang:memory",
            key: ErrorKey::Memory(MemoryType::Total),
            got: TermDescription::OtherShape,
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:memory"), "{msg}");
        assert!(msg.contains("Total"), "{msg}");
    }
}
