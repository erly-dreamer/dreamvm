//! Error type for the sans-io `supervisor` codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, missing required keys, encode-side RPC
//! failures). The live drive loop's failure modes (Connect, Adapter,
//! RpcTimeout, NodeDown) live in `rizer_supervisor_live::SupervisorLiveError`,
//! which wraps this type via `From<SupervisorError>`.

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
    /// A pid.
    #[error("pid")]
    Pid,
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
            Term::Pid(_) => TermDescription::Pid,
            _ => TermDescription::OtherShape,
        }
    }
}

// ---------------------------------------------------------------------------
// SupervisorError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `supervisor` BIF family.
///
/// Covers the failure modes that surface without I/O: decoder-shape
/// mismatches (`UnexpectedReply`), malformed child-list entries
/// (`DecodeChild`), missing required counter keys (`MissingCountKey`),
/// and the encode-side `RpcEncode` from the local `Rpc` state machine.
/// The live-drive-loop failures (Connect, Adapter, RpcTimeout, NodeDown)
/// live in `rizer_supervisor_live::SupervisorLiveError`, which wraps this
/// type.
#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    /// RPC reply was an unexpected shape (e.g. a non-list from
    /// `which_children`, or a non-proplist from `count_children`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A child entry in the `which_children` reply list had an unexpected
    /// shape -- either not a 4-tuple or with an unrecognised discriminant
    /// in one of its fields.
    #[error("malformed child entry in {call}: got {got:?}")]
    DecodeChild {
        /// The remote call whose child entry was malformed.
        call: &'static str,
        /// A description of the offending term.
        got: TermDescription,
    },

    /// A required counter key was absent from the `count_children` proplist.
    ///
    /// OTP guarantees all four keys (`specs`, `active`, `supervisors`,
    /// `workers`) are present (`supervisor.erl` lines 1213-1235). This
    /// variant fires if one is missing on a future or unexpected OTP build.
    #[error("missing required counter key `{key}` in {call}")]
    MissingCountKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
    },

    /// Local `Rpc` state machine refused the encoding (only fires for
    /// `creation == 0`, which the wire layer never produces; ADR 0012).
    #[error("rpc encode failed: {0}")]
    RpcEncode(#[source] RpcEncodeError),
}

impl From<RpcEncodeError> for SupervisorError {
    fn from(e: RpcEncodeError) -> Self {
        SupervisorError::RpcEncode(e)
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
        let err = SupervisorError::UnexpectedReply {
            call: "supervisor:which_children",
            term: Box::new(atom_term("badrpc")),
        };
        let msg = err.to_string();
        assert!(msg.contains("supervisor:which_children"), "{msg}");
    }

    #[test]
    fn decode_child_displays_call_name() {
        let err = SupervisorError::DecodeChild {
            call: "supervisor:which_children",
            got: Term::SmallInteger(99).into(),
        };
        let msg = err.to_string();
        assert!(msg.contains("supervisor:which_children"), "{msg}");
    }

    #[test]
    fn missing_count_key_displays_key_and_call() {
        let err = SupervisorError::MissingCountKey {
            call: "supervisor:count_children",
            key: "specs",
        };
        let msg = err.to_string();
        assert!(msg.contains("specs"), "{msg}");
        assert!(msg.contains("supervisor:count_children"), "{msg}");
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = SupervisorError::from(inner);
        assert!(matches!(err, SupervisorError::RpcEncode(_)));
    }
}
