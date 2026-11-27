//! Prerequisite handling for acceptance tests.
//!
//! Ordinary workspace runs may omit external programs and report a skipped
//! scenario. The release acceptance recipe sets [`STRICT_ENV`], turning the
//! same missing prerequisite into an immediate failure.

use std::fmt::Display;

/// Environment variable used by the release acceptance recipe.
pub const STRICT_ENV: &str = "DREAMVM_ACCEPTANCE_STRICT";

/// Whether acceptance prerequisites are required for this run.
pub fn strict() -> bool {
    std::env::var_os(STRICT_ENV)
        .as_deref()
        .is_some_and(strict_value)
}

/// Report that an acceptance prerequisite is unavailable.
///
/// In a strict run this panics so the test fails immediately. Otherwise it
/// prints the conventional skip marker and lets the caller return normally.
///
/// # Panics
///
/// Panics when [`strict()`] is true (the release acceptance recipe sets
/// [`STRICT_ENV`]); otherwise it prints `SKIP: <reason>` and returns.
pub fn unavailable(reason: impl Display) {
    handle_unavailable(strict(), reason);
}

fn handle_unavailable(is_strict: bool, reason: impl Display) {
    if is_strict {
        panic!("required acceptance prerequisite is unavailable: {reason}");
    }
    eprintln!("SKIP: {reason}");
}

/// Return an optional prerequisite, reporting its absence through the current
/// strictness policy.
pub fn require<T>(value: Option<T>, reason: impl Display) -> Option<T> {
    if value.is_none() {
        unavailable(reason);
    }
    value
}

fn strict_value(value: &std::ffi::OsStr) -> bool {
    let value = value.to_string_lossy();
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::{handle_unavailable, strict_value};

    #[test]
    fn strict_values_are_explicit() {
        for value in ["1", "true", "TRUE", " yes "] {
            assert!(strict_value(OsStr::new(value)), "{value:?}");
        }
        for value in ["", "0", "false", "strict"] {
            assert!(!strict_value(OsStr::new(value)), "{value:?}");
        }
    }

    #[test]
    #[should_panic(expected = "required acceptance prerequisite is unavailable: missing epmd")]
    fn strict_run_fails_on_a_missing_prerequisite() {
        handle_unavailable(true, "missing epmd");
    }

    #[test]
    fn ordinary_run_may_report_a_missing_prerequisite() {
        handle_unavailable(false, "missing epmd");
    }
}
