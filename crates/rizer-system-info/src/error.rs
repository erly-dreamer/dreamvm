//! Error type for the sans-io system-info codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure
//! modes (decoder shape mismatches, encode-side RPC failures). The
//! live drive loop's failure modes (Connect, Adapter, RpcTimeout,
//! NodeDown) live in
//! `rizer_system_info_live::SystemInfoLiveError`, which wraps this
//! type via `From<SystemInfoError>`.

use rizer_etf::Term;
use rizer_rpc::RpcEncodeError;

use crate::keys::{MemoryType, StatisticsKey, SystemInfoKey};

pub use rizer_etf::TermDescription;

// ---------------------------------------------------------------------------
// ErrorKey
// ---------------------------------------------------------------------------

/// Identifies which key family produced a decode error.
///
/// Cheap to clone; carried inside `SystemInfoError::DecodeKey`
/// (and the live wrapping `SystemInfoLiveError::DecodeKey`
/// downstream in `rizer-system-info-live`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKey {
    /// Error decoding a `system_info` key.
    SystemInfo(SystemInfoKey),
    /// Error decoding a `statistics` key.
    Statistics(StatisticsKey),
    /// Error decoding a `memory` type.
    Memory(MemoryType),
    /// Error decoding a `nodes` reply element.
    Nodes,
    /// Error decoding a `system_flag` reply (flag wire name).
    SystemFlag(&'static str),
}

// ---------------------------------------------------------------------------
// SystemInfoError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the system-info BIF family.
///
/// Covers the three codec-side failure modes. The live drive loop's
/// failure modes (Connect, Adapter, RpcTimeout, NodeDown) live in
/// `rizer_system_info_live::SystemInfoLiveError`, which wraps this type.
#[derive(Debug, thiserror::Error)]
pub enum SystemInfoError {
    /// RPC reply was an unexpected shape (e.g. `{badrpc, {EXIT, _}}` from
    /// a `badarg` for an unknown or unsupported key).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Per-key decoder rejected the value -- the reply arrived but a specific
    /// key's value did not match its declared shape.
    #[error("decode failed for key {key:?} in {call}: {got}")]
    DecodeKey {
        /// The remote call whose reply contained the bad value.
        call: &'static str,
        /// Which key family and key produced the error.
        key: ErrorKey,
        /// Description of the unexpected term shape.
        got: TermDescription,
    },

    /// Local `Rpc` state machine refused the encoding (only fires for
    /// `creation == 0`, which the wire layer never produces).
    #[error("rpc encode failed: {0}")]
    RpcEncode(#[source] RpcEncodeError),

    /// A `SystemFlag` u32 value exceeds `i32::MAX` and cannot be encoded as
    /// `Term::Integer` without truncation.
    ///
    /// OTP's `system_flag/2` BIF accepts small integers for all `u32`-typed
    /// flag variants (backtrace_depth, fullsweep_after, schedulers_online,
    /// dirty_cpu_schedulers_online, outstanding_system_requests_limit). Values
    /// above `i32::MAX` (2 147 483 647) are rejected here rather than silently
    /// wrapped to a negative integer on the wire.
    #[error("system_flag value {value} for flag {flag} exceeds i32::MAX and cannot be encoded")]
    FlagValueOverflow {
        /// The flag atom name (e.g. `"backtrace_depth"`).
        flag: &'static str,
        /// The out-of-range value.
        value: u32,
    },
}

impl From<RpcEncodeError> for SystemInfoError {
    fn from(e: RpcEncodeError) -> Self {
        SystemInfoError::RpcEncode(e)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_symbols::Atom;

    fn known_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = SystemInfoError::UnexpectedReply {
            call: "erlang:system_info",
            term: Box::new(Term::Atom(known_atom("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:system_info"), "{msg}");
    }

    #[test]
    fn decode_key_displays_key_and_call() {
        let err = SystemInfoError::DecodeKey {
            call: "erlang:system_info",
            key: ErrorKey::SystemInfo(SystemInfoKey::OtpRelease),
            got: TermDescription::Atom("garbage".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:system_info"), "{msg}");
        assert!(msg.contains("OtpRelease"), "{msg}");
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = SystemInfoError::from(inner);
        assert!(matches!(err, SystemInfoError::RpcEncode(_)));
    }

    #[test]
    fn decode_key_statistics_displays() {
        let err = SystemInfoError::DecodeKey {
            call: "erlang:statistics",
            key: ErrorKey::Statistics(StatisticsKey::RunQueue),
            got: TermDescription::Atom("bad".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:statistics"), "{msg}");
        assert!(msg.contains("RunQueue"), "{msg}");
    }

    #[test]
    fn decode_key_memory_displays() {
        let err = SystemInfoError::DecodeKey {
            call: "erlang:memory",
            key: ErrorKey::Memory(MemoryType::Total),
            got: TermDescription::OtherShape,
        };
        let msg = err.to_string();
        assert!(msg.contains("erlang:memory"), "{msg}");
        assert!(msg.contains("Total"), "{msg}");
    }
}
