#![forbid(unsafe_code)]
//! Crash-path-only backtrace capture.
//!
//! The daemon panic hook wants a backtrace in the crash dump for a *genuine* VM
//! crash. It does NOT want one for a panic that is about to be caught + isolated
//! (a `#[bif]` / native-process dispatch catch_unwind): capturing a backtrace
//! walks the stack and resolves symbols, a real cost paid on a hot recovery
//! path, and a trace left in a run that recovered cleanly is misleading noise.
//!
//! This helper keeps the *policy* (whether to capture) in the caller and the
//! *mechanism* here. The daemon hook passes
//! `!dreamvm_resources::in_caught_dispatch()`: `false` on the isolated
//! path, `true` on the real crash path.

use std::backtrace::Backtrace;

/// Capture a backtrace for a crash dump, but only when `on_crash_path` is
/// `true`.
///
/// On the genuine crash path the backtrace is *force*-captured regardless of
/// the `RUST_BACKTRACE` environment variable; a crash dump is the one place the
/// operator always wants it. On the isolated-dispatch path (`on_crash_path ==
/// false`) this is a no-op returning `None`, so a caught + recovered panic pays
/// nothing and leaves no misleading trace.
pub fn capture_crash_backtrace(on_crash_path: bool) -> Option<Backtrace> {
    on_crash_path.then(Backtrace::force_capture)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::backtrace::BacktraceStatus;

    /// The isolated-dispatch path captures nothing (no cost, no misleading
    /// trace).
    #[test]
    fn no_backtrace_off_the_crash_path() {
        assert!(
            capture_crash_backtrace(false).is_none(),
            "a caught + isolated panic must not capture a backtrace"
        );
    }

    /// The genuine crash path force-captures a backtrace even if RUST_BACKTRACE
    /// is unset (a crash dump always wants one).
    #[test]
    fn backtrace_on_the_crash_path_is_captured() {
        let bt = capture_crash_backtrace(true).expect("crash path must capture a backtrace");
        assert_eq!(
            bt.status(),
            BacktraceStatus::Captured,
            "force_capture yields a Captured backtrace regardless of RUST_BACKTRACE"
        );
    }
}
