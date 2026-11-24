//! Error type for the sans-io `global` codec.
//!
//! The sans-io error captures the codec-side failure modes (decoder shape
//! mismatches, encode-side RPC failures). The blocking drive loop's
//! failure modes (Connect, Adapter, RpcTimeout, NodeDown) live in
//! `erly_inspect::global::blocking::GlobalClientError`, which wraps this type via
//! `From<GlobalError>`.

use erly_etf::Term;

// ---------------------------------------------------------------------------
// GlobalError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `global` BIF family.
///
/// Covers the failure modes that surface without I/O: the `{badrpc, Reason}`
/// remote-crash envelope (`BadRpc`), `global:sync/0,1` failures
/// (`SyncFailed`), and decoder-shape mismatches (`UnexpectedReply`). The
/// blocking-drive-loop failures (Connect, Adapter, RpcTimeout, NodeDown) live
/// in `erly_inspect::global::blocking::GlobalClientError`, which wraps this type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GlobalError {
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

    /// `global:sync/0,1` returned `{error, Reason}`.
    #[error("global synchronization failed in {call}: {reason:?}")]
    SyncFailed {
        /// The sync call and arity.
        call: &'static str,
        /// The full reason term returned by OTP.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape (e.g. a non-list from
    /// `registered_names`, or a non-pid/non-undefined from `whereis_name`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = GlobalError::UnexpectedReply {
            call: "global:registered_names",
            term: Box::new(Term::Atom(Atom::known("badrpc"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("global:registered_names"), "{msg}");
    }

    #[test]
    fn sync_failed_displays_call_and_reason() {
        let err = GlobalError::SyncFailed {
            call: "global:sync/0",
            reason: Box::new(Term::Atom(Atom::known("bad_config"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("global:sync/0"), "{msg}");
        assert!(msg.contains("bad_config"), "{msg}");
    }

    #[test]
    fn global_error_clone_and_eq() {
        let a = GlobalError::UnexpectedReply {
            call: "global:registered_names",
            term: Box::new(Term::Atom(Atom::known("badrpc"))),
        };
        let b = a.clone();
        assert_eq!(a, b);

        let c = GlobalError::UnexpectedReply {
            call: "global:registered_names",
            term: Box::new(Term::Nil),
        };
        assert_ne!(a, c);
    }
}
