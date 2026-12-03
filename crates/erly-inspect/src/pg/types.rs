//! Typed reply shapes for the `pg` mutation functions.
//!
//! - [`LeaveOutcome`] -- the `ok | not_joined` result of `pg:leave/2,3`.
//!
//! `join/2,3` returns the bare atom `ok` and needs no typed shape (the
//! decoder maps it to `()`), so it has no entry here.

// ---------------------------------------------------------------------------
// LeaveOutcome
// ---------------------------------------------------------------------------

/// Outcome of `pg:leave(Scope, Group, PidOrPids)`.
///
/// OTP returns `ok` when at least one of the given pids was a member of the
/// group and has been removed, or `not_joined` when none of them were members
/// (`pg.erl::leave/3` lines 258-267; for a list argument OTP returns
/// `not_joined` only when *every* pid was already absent). Both are
/// successful outcomes -- `not_joined` is the "nothing to remove" case, not a
/// codec error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaveOutcome {
    /// At least one pid was a member of the group and has been removed (`ok`).
    Left,
    /// None of the given pids were members of the group (`not_joined`).
    NotJoined,
}
