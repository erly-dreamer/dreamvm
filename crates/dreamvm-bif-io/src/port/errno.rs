//! OTP 29 POSIX errno names for selected port-open result atoms.
//!
//! Delegates to the crate-local target-qualified [`crate::errno::errno_name`]
//! table mirroring `erl_errno_id` in `erts/emulator/beam/erl_errno_str.c`.
//! Unknown codes use OTP's `errno_<N>` fallback at the caller.

/// Map a host POSIX `errno` integer to OTP's lowercase `erl_errno_id` atom
/// spelling (`"enoent"`, `"eacces"`, `"epipe"`, etc.), or `None` when OTP falls
/// back to `errno_<N>`.
#[must_use]
pub fn errno_name(code: i32) -> Option<&'static str> {
    crate::errno::errno_name(code)
}
