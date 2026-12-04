//! Error type for the sans-io `supervisor` codec.
//!
//! The sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, missing required keys, encode-side RPC
//! failures). The blocking drive loop's failure modes (Connect, Adapter,
//! RpcTimeout, NodeDown) live in
//! `erly_inspect::supervisor::blocking::SupervisorClientError`,
//! which wraps this type via `From<SupervisorError>`.

use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// SupervisorError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `supervisor` BIF family.
///
/// Covers the failure modes that surface without I/O: the `{badrpc, Reason}`
/// remote-crash envelope (`BadRpc`), decoder-shape mismatches
/// (`UnexpectedReply`), malformed child-list entries (`DecodeChild`), and
/// missing required counter keys (`MissingCountKey`). The blocking-drive-loop
/// failures (Connect, Adapter, RpcTimeout, NodeDown) live in
/// `erly_inspect::supervisor::blocking::SupervisorClientError`, which wraps this type.
#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 540-563). The `reason` field preserves the
    /// full reason term so callers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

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

    /// A counter value in the `count_children` proplist was present but had
    /// an unexpected shape (e.g. a string, negative integer, or atom where a
    /// non-negative integer is required).
    ///
    /// Distinct from [`MissingCountKey`]: the key was present but the value
    /// could not be decoded as a non-negative integer.
    ///
    /// [`MissingCountKey`]: Self::MissingCountKey
    #[error("malformed count value for key `{key}` in {call}: got {got:?}")]
    MalformedCountValue {
        /// The remote call whose reply contained the malformed value.
        call: &'static str,
        /// The key whose value was malformed.
        key: &'static str,
        /// A description of the offending term.
        got: TermDescription,
    },

    /// A child-mutating BIF (`restart_child`, `terminate_child`,
    /// `delete_child`) or the `which_child` query returned a documented
    /// `{error, Reason}`. For `which_child` this is the strategy refusal a
    /// simple_one_for_one supervisor implements for a non-pid id
    /// (`{error, simple_one_for_one}`, `supervisor.erl` handle_call arm at
    /// lines 1182-1185; the spec at line 800 lists only `not_found`). The
    /// `reason` carries the typed reason atom (or a forward-compatible
    /// `Other(Term)` if OTP returns a shape this crate has not modelled).
    ///
    /// This variant is for documented OTP failure modes -- it is NOT a
    /// decode failure. Wire-shape mismatches still surface as
    /// `UnexpectedReply`.
    #[error("{call} failed: {reason:?}")]
    ChildMutationFailed {
        /// The remote call (`supervisor:restart_child`, ...).
        call: &'static str,
        /// The typed failure reason from OTP.
        reason: crate::supervisor::types::ChildMutationReason,
    },
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_test_support::otp_harness::mock::atom_term;
    use erly_etf::Term;

    #[test]
    fn bad_rpc_displays_call_name_and_reason() {
        let err = SupervisorError::BadRpc {
            call: "supervisor:which_children",
            reason: Box::new(atom_term("nodedown")),
        };
        let msg = err.to_string();
        assert!(msg.contains("supervisor:which_children"), "{msg}");
        assert!(msg.contains("badrpc"), "{msg}");
    }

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
            got: erly_etf::describe_term(&Term::SmallInteger(99)),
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
