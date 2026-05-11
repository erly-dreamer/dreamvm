//! Error type for the sans-io `persistent_term` codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, missing required keys, encode-side RPC
//! failures). The live drive loop's failure modes (Connect, Adapter,
//! RpcTimeout, NodeDown) live in
//! `rizer_persistent_term_live::PersistentTermLiveError`, which wraps this
//! type via `From<PersistentTermError>`.

use rizer_etf::Term;
use rizer_rpc::RpcEncodeError;

pub use rizer_etf::TermDescription;

// ---------------------------------------------------------------------------
// PersistentTermError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `persistent_term` BIF family.
///
/// Covers the failure modes that surface without I/O: decoder-shape
/// mismatches (`UnexpectedReply`), missing required info keys
/// (`MissingInfoKey`), and the encode-side `RpcEncode` from the local `Rpc`
/// state machine. The live-drive-loop failures (Connect, Adapter, RpcTimeout,
/// NodeDown) live in
/// `rizer_persistent_term_live::PersistentTermLiveError`, which wraps this
/// type.
#[derive(Debug, thiserror::Error)]
pub enum PersistentTermError {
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

    /// Local `Rpc` state machine refused the encoding (only fires for
    /// `creation == 0`, which the wire layer never produces; ADR 0012).
    #[error("rpc encode failed: {0}")]
    RpcEncode(#[source] RpcEncodeError),
}

impl From<RpcEncodeError> for PersistentTermError {
    fn from(e: RpcEncodeError) -> Self {
        PersistentTermError::RpcEncode(e)
    }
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

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = PersistentTermError::from(inner);
        assert!(matches!(err, PersistentTermError::RpcEncode(_)));
    }
}
