//! Error type for the sans-io `net_kernel` codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, missing required map keys). The live drive
//! loop's failure modes (Connect, Adapter, RpcTimeout, NodeDown) live in
//! `rizer_net_kernel_live::NetKernelLiveError`, which wraps this type via
//! `From<NetKernelError>`.

use rizer_etf::Term;
use rizer_rpc::RpcEncodeError;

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
    /// A map with the given number of pairs.
    #[error("map({pairs} pairs)")]
    Map {
        /// Number of key-value pairs in the map.
        pairs: usize,
    },
    /// Any other shape not categorised above.
    #[error("other term shape")]
    OtherShape,
}

impl From<Term> for TermDescription {
    fn from(t: Term) -> Self {
        match &t {
            Term::Atom(a) => TermDescription::Atom(a.as_str().to_owned()),
            Term::SmallInteger(n) => TermDescription::Integer(*n as i64),
            Term::Integer(n) => TermDescription::Integer(*n as i64),
            Term::Tuple(elems) => TermDescription::Tuple(elems.len()),
            Term::List { elements, .. } => TermDescription::List {
                length: elements.len(),
            },
            Term::Nil => TermDescription::List { length: 0 },
            Term::Map(pairs) => TermDescription::Map { pairs: pairs.len() },
            _ => TermDescription::OtherShape,
        }
    }
}

// ---------------------------------------------------------------------------
// NetKernelError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `net_kernel` BIF family.
///
/// Covers the failure modes that surface without I/O: decoder-shape
/// mismatches (`UnexpectedReply`), missing required map keys
/// (`MissingStateKey`), unknown enum discriminants (`DecodeState`), and
/// the encode-side `RpcEncode` from the local `Rpc` state machine.
/// The live-drive-loop failures (Connect, Adapter, RpcTimeout, NodeDown)
/// live in `rizer_net_kernel_live::NetKernelLiveError`, which wraps this
/// type.
#[derive(Debug, thiserror::Error)]
pub enum NetKernelError {
    /// RPC reply was an unexpected shape.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A required key was absent from the `get_state` map reply.
    ///
    /// OTP guarantees the `started` key is always present; `name`,
    /// `name_type`, and `name_domain` are present when `started != no`
    /// (`net_kernel.erl` lines 1339-1342). This variant fires if a key
    /// that must be present is missing.
    #[error("missing required key `{key}` in {call} reply")]
    MissingStateKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
    },

    /// An enum-valued field in the `get_state` map held an unrecognised atom.
    ///
    /// Surfaces when a future OTP version adds a new variant to `started`,
    /// `name_type`, or `name_domain` that this codec does not yet know.
    #[error("unrecognised value for field `{field}` in {call}: {got:?}")]
    DecodeState {
        /// The remote call that produced the unrecognised value.
        call: &'static str,
        /// Which field held the unrecognised value.
        field: &'static str,
        /// A description of the offending term.
        got: TermDescription,
    },

    /// Local `Rpc` state machine refused the encoding (only fires for
    /// `creation == 0`, which the wire layer never produces; ADR 0012).
    #[error("rpc encode failed: {0}")]
    RpcEncode(#[source] RpcEncodeError),
}

impl From<RpcEncodeError> for NetKernelError {
    fn from(e: RpcEncodeError) -> Self {
        NetKernelError::RpcEncode(e)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_etf::Term;
    use rizer_otp_harness::mock::atom_term;

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = NetKernelError::UnexpectedReply {
            call: "net_kernel:nodename",
            term: Box::new(atom_term("badrpc")),
        };
        let msg = err.to_string();
        assert!(msg.contains("net_kernel:nodename"), "{msg}");
    }

    #[test]
    fn missing_state_key_displays_key_and_call() {
        let err = NetKernelError::MissingStateKey {
            call: "net_kernel:get_state",
            key: "started",
        };
        let msg = err.to_string();
        assert!(msg.contains("started"), "{msg}");
        assert!(msg.contains("net_kernel:get_state"), "{msg}");
    }

    #[test]
    fn decode_state_displays_field_and_call() {
        let err = NetKernelError::DecodeState {
            call: "net_kernel:get_state",
            field: "started",
            got: Term::SmallInteger(99).into(),
        };
        let msg = err.to_string();
        assert!(msg.contains("started"), "{msg}");
        assert!(msg.contains("net_kernel:get_state"), "{msg}");
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = NetKernelError::from(inner);
        assert!(matches!(err, NetKernelError::RpcEncode(_)));
    }

    #[test]
    fn term_description_from_map() {
        let t = Term::Map(vec![]);
        let desc: TermDescription = t.into();
        assert!(matches!(desc, TermDescription::Map { pairs: 0 }));
    }
}
