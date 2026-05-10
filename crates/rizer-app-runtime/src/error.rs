//! Error type for the live application-runtime wrapper.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_rpc::RpcEncodeError;

use crate::keys::ApplicationKey;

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
/// Cheap to clone; carried inside `AppRuntimeLiveError::DecodeKey`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKey {
    /// Error decoding a `which_applications` reply entry.
    WhichApplications,
    /// Error decoding a `get_all_env` reply entry.
    GetAllEnv,
    /// Error decoding the value for a specific `get_all_key` spec-key.
    GetAllKey(ApplicationKey),
    /// Error decoding the outer `{ok, [...]} | undefined` shape of
    /// `get_all_key`.
    GetAllKeyShape,
    /// Error decoding a `get_application` reply.
    GetApplication,
    /// Error decoding the value for a specific `get_key` call.
    GetKey(ApplicationKey),
}

// ---------------------------------------------------------------------------
// AppRuntimeLiveError
// ---------------------------------------------------------------------------

/// Errors returned by [`AppRuntimeLive`](crate::AppRuntimeLive).
#[derive(Debug, thiserror::Error)]
pub enum AppRuntimeLiveError {
    /// Connect / dist-handshake failure during
    /// [`AppRuntimeLive::connect`](crate::AppRuntimeLive::connect).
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

impl From<RpcEncodeError> for AppRuntimeLiveError {
    fn from(e: RpcEncodeError) -> Self {
        AppRuntimeLiveError::RpcEncode(e)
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
        let err = AppRuntimeLiveError::UnexpectedReply {
            call: "application:which_applications",
            term: Box::new(Term::Atom(known_atom("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("application:which_applications"), "{msg}");
    }

    #[test]
    fn decode_key_which_applications_displays() {
        let err = AppRuntimeLiveError::DecodeKey {
            call: "application:which_applications",
            key: ErrorKey::WhichApplications,
            got: TermDescription::Atom("garbage".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("application:which_applications"), "{msg}");
        assert!(msg.contains("WhichApplications"), "{msg}");
    }

    #[test]
    fn decode_key_get_all_key_displays_variant() {
        let err = AppRuntimeLiveError::DecodeKey {
            call: "application:get_all_key",
            key: ErrorKey::GetAllKey(ApplicationKey::Vsn),
            got: TermDescription::Integer(42),
        };
        let msg = err.to_string();
        assert!(msg.contains("application:get_all_key"), "{msg}");
        assert!(msg.contains("Vsn"), "{msg}");
    }

    #[test]
    fn decode_key_get_all_key_shape_displays() {
        let err = AppRuntimeLiveError::DecodeKey {
            call: "application:get_all_key",
            key: ErrorKey::GetAllKeyShape,
            got: TermDescription::List,
        };
        let msg = err.to_string();
        assert!(msg.contains("GetAllKeyShape"), "{msg}");
    }

    #[test]
    fn decode_key_get_application_displays() {
        let err = AppRuntimeLiveError::DecodeKey {
            call: "application:get_application",
            key: ErrorKey::GetApplication,
            got: TermDescription::Tuple(3),
        };
        let msg = err.to_string();
        assert!(msg.contains("GetApplication"), "{msg}");
    }

    #[test]
    fn decode_key_get_key_displays_variant() {
        let err = AppRuntimeLiveError::DecodeKey {
            call: "application:get_key",
            key: ErrorKey::GetKey(ApplicationKey::MaxP),
            got: TermDescription::OtherShape,
        };
        let msg = err.to_string();
        assert!(msg.contains("MaxP"), "{msg}");
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = AppRuntimeLiveError::from(inner);
        assert!(matches!(err, AppRuntimeLiveError::RpcEncode(_)));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = AppRuntimeLiveError::RpcTimeout {
            call: "application:get_key",
        };
        assert!(err.to_string().contains("application:get_key"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = AppRuntimeLiveError::NodeDown {
            call: "application:get_all_env",
        };
        assert!(err.to_string().contains("application:get_all_env"));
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

        let err = AppRuntimeLiveError::Adapter(Box::new(MockErr));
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
    fn describe_term_list() {
        let t = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(describe_term(&t), TermDescription::List);
    }

    #[test]
    fn describe_term_binary() {
        let t = Term::Binary(vec![0, 1, 2]);
        assert_eq!(describe_term(&t), TermDescription::Binary);
    }
}
