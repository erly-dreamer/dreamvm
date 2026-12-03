//! Error type for the sans-io `sys` codec.
//!
//! The sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, missing required stats keys, encode-side RPC
//! failures). The blocking drive loop's failure modes (Connect, Adapter,
//! RpcTimeout, NodeDown) live in `erly_inspect::sys::blocking::SysClientError`,
//! which wraps this type via `From<SysError>`.

use erly_etf::Term;

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// SysError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `sys` function family.
///
/// Covers the failure modes that surface without I/O: decoder-shape
/// mismatches (`UnexpectedReply`, `BadRpc`), malformed `get_status` items
/// list (`DecodeStatus`), malformed statistics proplist (`DecodeStatistics`),
/// and missing required stats keys (`MissingStatisticsKey`).
///
/// The blocking-drive-loop failures (Connect, Adapter, RpcTimeout, NodeDown)
/// live in `erly_inspect::sys::blocking::SysClientError`, which wraps this type.
#[derive(Debug, thiserror::Error)]
pub enum SysError {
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

    /// RPC reply was an unexpected shape (e.g. not a `{status, ...}` tuple,
    /// or a non-`ok` atom from `log` / `statistics`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// The `get_status` items list had an unexpected shape -- wrong length,
    /// non-pid pid field, or an unrecognised `SysState` atom.
    #[error("malformed get_status reply in {call}: got {got:?}")]
    DecodeStatus {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// A description of the offending term.
        got: TermDescription,
    },

    /// The statistics proplist from `sys:statistics/2 get` had an unexpected
    /// shape (e.g. a non-proplist or a value that is not a non-negative integer).
    #[error("malformed statistics reply in {call}: got {got:?}")]
    DecodeStatistics {
        /// The remote call whose statistics value was malformed.
        call: &'static str,
        /// A description of the offending term.
        got: TermDescription,
    },

    /// A required statistics key was absent from the `statistics` proplist.
    ///
    /// OTP guarantees all five keys (`start_time`, `current_time`,
    /// `reductions`, `messages_in`, `messages_out`) are present (sys.erl
    /// `StatisticsTuple` type, lines 639-650). This variant fires if one is
    /// missing on a future or unexpected OTP build.
    #[error("missing required statistics key `{key}` in {call}")]
    MissingStatisticsKey {
        /// The remote call whose reply was missing a key.
        call: &'static str,
        /// The key name that was absent.
        key: &'static str,
    },

    /// `sys:change_code/4` or `sys:change_code/5` (explicit timeout)
    /// returned a documented `{error, Reason}` per its
    /// type spec (`Reason :: term()`, sys.erl lines 517-524). Unlike
    /// `supervisor`'s child-mutation failures, OTP does not close the
    /// `Reason` union to a fixed atom set here -- `Module:system_code_change/4`
    /// on the peer can return an arbitrary error term -- so the reason is
    /// carried verbatim rather than mapped to a typed enum.
    ///
    /// This variant is for the documented OTP failure mode -- it is NOT a
    /// decode failure. Wire-shape mismatches still surface as
    /// `UnexpectedReply`.
    #[error("{call} failed: {reason:?}")]
    ChangeCodeFailed {
        /// The remote call (`sys:change_code`).
        call: &'static str,
        /// The reason term from `{error, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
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
        let err = SysError::UnexpectedReply {
            call: "sys:get_status",
            term: Box::new(atom_term("badrpc")),
        };
        let msg = err.to_string();
        assert!(msg.contains("sys:get_status"), "{msg}");
    }

    #[test]
    fn decode_status_displays_call_name() {
        let err = SysError::DecodeStatus {
            call: "sys:get_status",
            got: erly_etf::describe_term(&Term::SmallInteger(99)),
        };
        let msg = err.to_string();
        assert!(msg.contains("sys:get_status"), "{msg}");
    }

    #[test]
    fn decode_statistics_displays_call_name() {
        let err = SysError::DecodeStatistics {
            call: "sys:statistics",
            got: erly_etf::describe_term(&Term::SmallInteger(0)),
        };
        let msg = err.to_string();
        assert!(msg.contains("sys:statistics"), "{msg}");
    }

    #[test]
    fn missing_statistics_key_displays_key_and_call() {
        let err = SysError::MissingStatisticsKey {
            call: "sys:statistics",
            key: "reductions",
        };
        let msg = err.to_string();
        assert!(msg.contains("reductions"), "{msg}");
        assert!(msg.contains("sys:statistics"), "{msg}");
    }

    #[test]
    fn change_code_failed_displays_call_and_reason() {
        let err = SysError::ChangeCodeFailed {
            call: "sys:change_code",
            reason: Box::new(atom_term("badarg")),
        };
        let msg = err.to_string();
        assert!(msg.contains("sys:change_code"), "{msg}");
        assert!(msg.contains("badarg"), "{msg}");
    }
}
