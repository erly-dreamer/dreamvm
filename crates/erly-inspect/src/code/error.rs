//! Error type for the sans-io `code` codec.
//!
//! The sans-io error captures codec-side failure modes (decoder shape
//! mismatches, unrecognised atoms, malformed list elements). The blocking
//! drive loop's failure modes (Connect, Adapter, RpcTimeout, NodeDown) live
//! in `erly_inspect::code::blocking::CodeClientError`, which wraps this type via
//! `From<CodeError>`.

use erly_etf::Term;

pub use erly_etf::TermDescription;
pub(crate) use erly_etf::describe_term;

// ---------------------------------------------------------------------------
// CodeError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `code` module's RPC API.
///
/// Covers the failure modes that surface without I/O: the `{badrpc, Reason}`
/// RPC failure envelope (`BadRpc`), decoder-shape mismatches
/// (`UnexpectedReply`), malformed list elements (`WrongElementType`),
/// per-field type mismatches (`WrongValueType`), and unrecognised atoms
/// where a known set was expected (`UnknownAtomValue`,
/// `UnknownCodeMode`). The blocking drive loop's failures (Connect,
/// Adapter, RpcTimeout, NodeDown) live in
/// `erly_inspect::code::blocking::CodeClientError`, which wraps this type.
#[derive(Debug, thiserror::Error)]
pub enum CodeError {
    /// The RPC reply arrived as a `{badrpc, Reason}` envelope.
    ///
    /// OTP's RPC machinery produces this shape both for remote crashes and
    /// for caller-side connection failures: `rpc:call/4` wraps remote
    /// exceptions (`rpc.erl::execute_call/3` lines 306-323), and the
    /// caller-side helpers construct `{badrpc, nodedown}` locally when the
    /// connection to the peer is down (`rpcify_exception/1` lines 540-563
    /// and `rpc_check/1` lines 583-593). The `reason` field preserves the
    /// full reason term so callers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The call whose reply arrived as a badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (not the structure this decoder
    /// expected for the named call).
    #[error("unexpected reply to {call}: {got}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// A list element had the wrong type for its position.
    ///
    /// For example, an element of the `all_loaded/0` list that was not a
    /// two-element tuple.
    #[error("wrong element type in {call} reply: {got}")]
    WrongElementType {
        /// The remote call in context.
        call: &'static str,
        /// Description of the unexpected element shape.
        got: TermDescription,
    },

    /// A value had the wrong type for its key or position.
    #[error("wrong value type for `{key}` in {call} reply: {got}")]
    WrongValueType {
        /// The field or position whose value had an unexpected type.
        key: &'static str,
        /// The remote call in context.
        call: &'static str,
        /// Description of the actual value shape.
        got: TermDescription,
    },

    /// An unrecognised atom was returned where a known status atom was
    /// expected.
    ///
    /// OTP currently emits `not_loaded`, `loaded`, `modified`, `removed`;
    /// a future OTP version might add new values.
    #[error("unknown {what} value `{value}` in {call} reply")]
    UnknownAtomValue {
        /// What the atom was supposed to be (e.g. "module_status").
        what: &'static str,
        /// The unrecognised atom string.
        value: String,
        /// The remote call in context.
        call: &'static str,
    },

    /// An unrecognised atom was returned where `interactive` or `embedded`
    /// was expected from `code:get_mode/0`.
    ///
    /// OTP specifies exactly two values; a future OTP version might add
    /// others.
    #[error("unknown code mode atom `{value}` in {call} reply")]
    UnknownCodeMode {
        /// The unrecognised atom value.
        value: erly_symbols::Atom,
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
        let err = CodeError::UnexpectedReply {
            call: "code:all_loaded",
            got: TermDescription::Atom("badrpc".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("code:all_loaded"), "{msg}");
        assert!(msg.contains("atom `badrpc`"), "{msg}");
    }

    #[test]
    fn wrong_element_type_displays_call_and_shape() {
        let err = CodeError::WrongElementType {
            call: "code:all_loaded",
            got: TermDescription::Integer(42),
        };
        let msg = err.to_string();
        assert!(msg.contains("code:all_loaded"), "{msg}");
        assert!(msg.contains("integer 42"), "{msg}");
    }

    #[test]
    fn wrong_value_type_displays_key_and_shape() {
        let err = CodeError::WrongValueType {
            key: "module",
            call: "code:all_loaded",
            got: TermDescription::Integer(0),
        };
        let msg = err.to_string();
        assert!(msg.contains("`module`"), "{msg}");
        assert!(msg.contains("code:all_loaded"), "{msg}");
    }

    #[test]
    fn unknown_atom_value_displays_value_and_call() {
        let err = CodeError::UnknownAtomValue {
            what: "module_status",
            value: "weird_status".to_owned(),
            call: "code:module_status",
        };
        let msg = err.to_string();
        assert!(msg.contains("weird_status"), "{msg}");
        assert!(msg.contains("code:module_status"), "{msg}");
    }

    #[test]
    fn unknown_code_mode_displays_value_and_call() {
        let value = erly_symbols::Atom::from_utf8(b"future_mode").expect("valid atom");
        let err = CodeError::UnknownCodeMode {
            value,
            call: "code:get_mode",
        };
        let msg = err.to_string();
        assert!(msg.contains("future_mode"), "{msg}");
        assert!(msg.contains("code:get_mode"), "{msg}");
    }
}
