//! Typed reply shapes for the `persistent_term` BIF family.
//!
//! - [`PersistentTermInfo`] -- the map returned by `persistent_term:info/0`.
//!
//! Key-value pairs from `get/0` and `get/2` are returned as raw `Term` values
//! because both Key and Value are `term()` per the OTP type aliases
//! (`persistent_term.erl::key/0` line 145, `value/0` line 147; surfaced by
//! the `get/0` spec at lines 173-176). No typed wrapper is safe here.

// ---------------------------------------------------------------------------
// PersistentTermInfo
// ---------------------------------------------------------------------------

/// Statistics returned by `persistent_term:info/0`.
///
/// OTP returns a map `#{count := non_neg_integer(), memory := non_neg_integer()}`
/// (`persistent_term.erl` lines 229-233).
///
/// - `count` -- number of persistent terms currently stored.
/// - `memory` -- total memory (in bytes) used by all persistent terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistentTermInfo {
    /// Number of persistent terms currently stored.
    pub count: u64,
    /// Total memory in bytes used by all persistent terms.
    pub memory: u64,
}
