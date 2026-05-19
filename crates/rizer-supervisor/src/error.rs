//! Error type for the sans-io `supervisor` codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, missing required keys, encode-side RPC
//! failures). The live drive loop's failure modes (Connect, Adapter,
//! RpcTimeout, NodeDown) live in `rizer_supervisor_live::SupervisorLiveError`,
//! which wraps this type via `From<SupervisorError>`.

use rizer_etf::Term;

pub use rizer_etf::TermDescription;

// ---------------------------------------------------------------------------
// SupervisorError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `supervisor` BIF family.
///
/// Covers the failure modes that surface without I/O: decoder-shape
/// mismatches (`UnexpectedReply`), malformed child-list entries
/// (`DecodeChild`), and missing required counter keys (`MissingCountKey`).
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

    /// A child-mutating BIF (`restart_child`, `terminate_child`,
    /// `delete_child`) returned a documented `{error, Reason}` per its
    /// type spec. The `reason` carries the typed reason atom (or a
    /// forward-compatible `Other(Term)` if OTP returns a shape this
    /// crate has not modelled).
    ///
    /// This variant is for documented OTP failure modes -- it is NOT a
    /// decode failure. Wire-shape mismatches still surface as
    /// `UnexpectedReply`.
    #[error("{call} failed: {reason:?}")]
    ChildMutationFailed {
        /// The remote call (`supervisor:restart_child`, ...).
        call: &'static str,
        /// The typed failure reason from OTP.
        reason: crate::types::ChildMutationReason,
    },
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
            got: rizer_etf::describe_term(&Term::SmallInteger(99)),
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
}
