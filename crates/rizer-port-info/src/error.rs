//! Error type for the sans-io `port_info` codec.
//!
//! Per ADR 0017, the sans-io error captures codec-side failure modes only.
//! Blocking-drive-loop failures (`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`,
//! `PortDead`) live in `rizer_port_info_blocking::PortInfoClientError`.

use rizer_etf::Term;

pub use rizer_etf::TermDescription;
pub(crate) use rizer_etf::describe_term;

// ---------------------------------------------------------------------------
// PortInfoError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `port_info` BIF family.
///
/// Covers the failure modes that surface without I/O: the `{badrpc, Reason}`
/// remote-crash envelope (`BadRpc`), decoder shape mismatches, and malformed
/// property lists. Blocking-drive-loop failures live in
/// `rizer_port_info_blocking::PortInfoClientError`.
#[derive(Debug, thiserror::Error)]
pub enum PortInfoError {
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

    /// RPC reply was an unexpected shape (not a list, not `undefined`, or
    /// an unexpected top-level structure).
    #[error("unexpected reply to {call}: {got}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// A property-list entry was not a two-element tuple with an atom key.
    #[error("malformed property-list entry in {call} reply: {got}")]
    MalformedPropertyList {
        /// The remote call whose reply contained the malformed entry.
        call: &'static str,
        /// Description of the unexpected element shape.
        got: TermDescription,
    },

    /// A property-list value had an unexpected type for its key.
    #[error("wrong value type for key `{key}` in {call} reply: {got}")]
    WrongValueType {
        /// The key whose value had an unexpected type.
        key: &'static str,
        /// The remote call in context.
        call: &'static str,
        /// Description of the actual value shape.
        got: TermDescription,
    },

    /// A pid element in a list value was not actually a pid.
    #[error("non-pid element in `{key}` list in {call} reply: {got}")]
    NonPidInList {
        /// The key whose list contained a non-pid.
        key: &'static str,
        /// The remote call in context.
        call: &'static str,
        /// Description of the unexpected element.
        got: TermDescription,
    },

    /// An unexpected locking atom value.
    ///
    /// OTP currently emits `port_level` or `driver_level`; a future OTP
    /// version might introduce new values.
    #[error("unknown locking value `{value}` in {call} reply")]
    UnknownLockingValue {
        /// The unrecognised locking atom.
        value: String,
        /// The remote call in context.
        call: &'static str,
    },
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unexpected_reply_displays_call_and_shape() {
        let err = PortInfoError::UnexpectedReply {
            call: "erlang:ports",
            got: TermDescription::Atom("badrpc".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:ports"), "{msg}");
        assert!(msg.contains("atom `badrpc`"), "{msg}");
    }

    #[test]
    fn malformed_proplist_displays_call_and_shape() {
        let err = PortInfoError::MalformedPropertyList {
            call: "erlang:port_info",
            got: TermDescription::Integer(42),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:port_info"), "{msg}");
        assert!(msg.contains("integer 42"), "{msg}");
    }

    #[test]
    fn wrong_value_type_displays_key_and_shape() {
        let err = PortInfoError::WrongValueType {
            key: "id",
            call: "erlang:port_info",
            got: TermDescription::Atom("bad".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("`id`"), "{msg}");
        assert!(msg.contains("atom `bad`"), "{msg}");
    }

    #[test]
    fn non_pid_in_list_displays_key_and_shape() {
        let err = PortInfoError::NonPidInList {
            key: "links",
            call: "erlang:port_info",
            got: TermDescription::Integer(0),
        };
        let msg = err.to_string();
        assert!(msg.contains("`links`"), "{msg}");
        assert!(msg.contains("integer 0"), "{msg}");
    }

    #[test]
    fn unknown_locking_value_displays_atom() {
        let err = PortInfoError::UnknownLockingValue {
            value: "weird_locking".to_owned(),
            call: "erlang:port_info",
        };
        let msg = err.to_string();
        assert!(msg.contains("weird_locking"), "{msg}");
    }
}
