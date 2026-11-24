//! Error type for the sans-io `net_kernel` codec.
//!
//! The sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, missing required map keys). The blocking
//! drive loop's failure modes (Connect, Adapter, RpcTimeout, NodeDown)
//! live in `erly_inspect::net_kernel::blocking::NetKernelClientError`, which wraps
//! this type via `From<NetKernelError>`.

use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// NetKernelError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `net_kernel` BIF family.
///
/// Covers the failure modes that surface without I/O: the `{badrpc, Reason}`
/// remote-crash envelope (`BadRpc`), decoder-shape mismatches
/// (`UnexpectedReply`), missing required map keys (`MissingStateKey`), and
/// unknown enum discriminants (`DecodeState`). The blocking-drive-loop failures
/// (Connect, Adapter, RpcTimeout, NodeDown) live in
/// `erly_inspect::net_kernel::blocking::NetKernelClientError`, which wraps this type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetKernelError {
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
            got: erly_etf::describe_term(&Term::SmallInteger(99)),
        };
        let msg = err.to_string();
        assert!(msg.contains("started"), "{msg}");
        assert!(msg.contains("net_kernel:get_state"), "{msg}");
    }

    #[test]
    fn term_description_from_map() {
        let t = Term::Map(vec![]);
        let desc = erly_etf::describe_term(&t);
        assert!(matches!(desc, TermDescription::Map { entries: 0 }));
    }

    #[test]
    fn net_kernel_error_clone_and_eq() {
        let a = NetKernelError::MissingStateKey {
            call: "net_kernel:get_state",
            key: "started",
        };
        let b = a.clone();
        assert_eq!(a, b);

        let c = NetKernelError::DecodeState {
            call: "net_kernel:get_state",
            field: "started",
            got: erly_etf::describe_term(&Term::SmallInteger(1)),
        };
        assert_ne!(a, c);
    }
}
