//! Error type for the sans-io system-info codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure
//! modes (decoder shape mismatches, encode-side RPC failures). The
//! live drive loop's failure modes (Connect, Adapter, RpcTimeout,
//! NodeDown) live in
//! `erly_system_info_blocking::SystemInfoClientError`, which wraps this
//! type via `From<SystemInfoError>`.

use erly_etf::Term;

use crate::keys::{MemoryType, StatisticsKey, SystemInfoKey};

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// ErrorKey
// ---------------------------------------------------------------------------

/// Identifies which key family produced a decode error.
///
/// Cheap to clone; carried inside `SystemInfoError::DecodeKey`
/// (and the blocking-client wrapping `SystemInfoClientError::DecodeKey`
/// downstream in `erly-system-info-blocking`).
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
/// Covers the codec-side failure modes. The live drive loop's
/// failure modes (Connect, Adapter, RpcTimeout, NodeDown) live in
/// `erly_system_info_blocking::SystemInfoClientError`, which wraps this type.
#[derive(Debug, thiserror::Error)]
pub enum SystemInfoError {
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

    /// RPC reply was an unexpected shape (not a badrpc envelope and not the
    /// structure this decoder expected).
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

    /// A `SystemFlag` u32 value exceeds `i32::MAX` for a flag whose OTP
    /// contract caps the accepted range at or below `i32::MAX`.
    ///
    /// Applies to `schedulers_online`, `dirty_cpu_schedulers_online`, and
    /// `outstanding_system_requests_limit`. Values above `i32::MAX`
    /// (2 147 483 647) are rejected rather than silently wrapped to a
    /// negative integer on the wire.
    ///
    /// Note: `backtrace_depth` and `fullsweep_after` are declared
    /// `non_neg_integer()` and accept values above `i32::MAX`; they
    /// encode as `Term::BigInt` and never surface this error.
    #[error("system_flag value {value} for flag {flag} exceeds i32::MAX and cannot be encoded")]
    FlagValueOverflow {
        /// The flag atom name (e.g. `"backtrace_depth"`).
        flag: &'static str,
        /// The out-of-range value.
        value: u32,
    },

    /// A `NodeFilter::Multi` contained a nested `Multi` variant.
    ///
    /// OTP's `nodes/1,2` accepts a single filter atom or a flat list of atoms.
    /// Nested lists are not a valid OTP argument shape. `NodeFilter::Multi` is
    /// user-constructible, so this must surface as a typed error rather than a
    /// panic. Per `docs/stewardship/resilience.md`: "`unwrap` on user-supplied
    /// input is never."
    #[error(
        "NodeFilter::Multi may not contain nested Multi variants \
         (OTP nodes/1,2 accepts only flat atom lists)"
    )]
    NestedMultiFilter,
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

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
