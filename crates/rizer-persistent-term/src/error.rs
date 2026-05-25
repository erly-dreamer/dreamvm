//! Error type for the sans-io `persistent_term` codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, missing required keys, encode-side RPC
//! failures). The blocking-client failure modes (Connect, Adapter,
//! RpcTimeout, NodeDown) live in
//! `rizer_persistent_term_blocking::PersistentTermClientError`, which wraps
//! this type via `From<PersistentTermError>`.

use rizer_etf::Term;

pub use rizer_etf::TermDescription;

// ---------------------------------------------------------------------------
// PersistentTermError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `persistent_term` BIF family.
///
/// Covers the failure modes that surface without I/O: the `{badrpc, Reason}`
/// remote-crash envelope (`BadRpc`), decoder-shape mismatches
/// (`UnexpectedReply`), and missing required info keys (`MissingInfoKey`). The
/// blocking-client failures (Connect, Adapter, RpcTimeout, NodeDown) live in
/// `rizer_persistent_term_blocking::PersistentTermClientError`, which wraps
/// this type.
#[derive(Debug, thiserror::Error)]
pub enum PersistentTermError {
    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 550-563). The `reason` field preserves the
    /// full reason term so consumers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    ///
    /// Note: `parse_get_reply` maps `{badrpc, {'EXIT', {badarg, _}}}` to
    /// `Ok(None)` (key absent) before this variant can fire. Other `{badrpc,
    /// _}` shapes (nodedown, undef, ...) surface here.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape.
    ///
    /// Examples: a non-list from `get/0`, a non-map from `info/0`, or
    /// any shape that does not match the expected wire form for the call.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A required key was absent from the `info/0` map reply.
    ///
    /// OTP guarantees both `count` and `memory` are present
    /// (`persistent_term.erl` lines 229-233). This variant fires if one is
    /// missing on a future or unexpected OTP build.
    #[error("missing required info key `{key}` in {call}")]
    MissingInfoKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
    },
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_otp_harness::mock::atom_term;

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = PersistentTermError::UnexpectedReply {
            call: "persistent_term:get/0",
            term: Box::new(atom_term("badrpc")),
        };
        let msg = err.to_string();
        assert!(msg.contains("persistent_term:get/0"), "{msg}");
    }

    #[test]
    fn missing_info_key_displays_key_and_call() {
        let err = PersistentTermError::MissingInfoKey {
            call: "persistent_term:info",
            key: "count",
        };
        let msg = err.to_string();
        assert!(msg.contains("count"), "{msg}");
        assert!(msg.contains("persistent_term:info"), "{msg}");
    }
}
