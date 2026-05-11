//! Error type for the sans-io `sys` codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, missing required stats keys, encode-side RPC
//! failures). The live drive loop's failure modes (Connect, Adapter,
//! RpcTimeout, NodeDown) live in `rizer_sys_live::SysLiveError`,
//! which wraps this type via `From<SysError>`.

use rizer_etf::Term;
use rizer_rpc::RpcEncodeError;

pub use rizer_etf::TermDescription;

// ---------------------------------------------------------------------------
// SysError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `sys` BIF family.
///
/// Covers the failure modes that surface without I/O: decoder-shape
/// mismatches (`UnexpectedReply`), malformed `get_status` items list
/// (`DecodeStatus`), malformed statistics proplist (`DecodeStatistics`),
/// missing required stats keys (`MissingStatisticsKey`), and the encode-side
/// `RpcEncode` from the local `Rpc` state machine.
///
/// The live-drive-loop failures (Connect, Adapter, RpcTimeout, NodeDown)
/// live in `rizer_sys_live::SysLiveError`, which wraps this type.
#[derive(Debug, thiserror::Error)]
pub enum SysError {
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

    /// Local `Rpc` state machine refused the encoding (only fires for
    /// `creation == 0`, which the wire layer never produces; ADR 0012).
    #[error("rpc encode failed: {0}")]
    RpcEncode(#[source] RpcEncodeError),
}

impl From<RpcEncodeError> for SysError {
    fn from(e: RpcEncodeError) -> Self {
        SysError::RpcEncode(e)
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
            got: rizer_etf::describe_term(&Term::SmallInteger(99)),
        };
        let msg = err.to_string();
        assert!(msg.contains("sys:get_status"), "{msg}");
    }

    #[test]
    fn decode_statistics_displays_call_name() {
        let err = SysError::DecodeStatistics {
            call: "sys:statistics",
            got: rizer_etf::describe_term(&Term::SmallInteger(0)),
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
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = SysError::from(inner);
        assert!(matches!(err, SysError::RpcEncode(_)));
    }
}
