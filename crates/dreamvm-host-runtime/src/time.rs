#![forbid(unsafe_code)]

//! The VM clocks, and deadline scaling for debug builds and busy hosts.

use std::time::Duration;

/// Default deadline multiplier for debug builds (`8.0x`).
pub const DEFAULT_DEBUG_TIMEOUT_SCALE: f64 = 8.0;

/// Erlang monotonic time in nanoseconds, as `erlang:monotonic_time(nanosecond)` returns.
/// It can be negative.
///
/// Like the other clocks here, this reads the clock of the VM whose process runs on the
/// calling thread, which a simulation or a sandbox replaces. In a deterministic simulation,
/// reading it can advance it. Any other thread reads the host clock, so pass a time into
/// Rust threads you start yourself.
#[must_use]
pub fn monotonic_ns() -> i64 {
    dreamvm_core_heap::clock::monotonic_time_ns()
}

/// Nanoseconds since the monotonic clock started, never negative. See [`monotonic_ns`] for
/// which clock this reads.
#[must_use]
pub fn elapsed_monotonic_ns() -> u128 {
    dreamvm_core_heap::clock::elapsed_monotonic_ns()
}

/// Nanoseconds since the Unix epoch, as `erlang:system_time(nanosecond)` returns. See
/// [`monotonic_ns`] for which clock this reads.
#[must_use]
pub fn system_time_ns() -> i64 {
    dreamvm_core_heap::clock::system_time_ns()
}

/// Scale a release-profile deadline for debug builds and optional host-load overrides.
///
/// - Release builds (`!cfg!(debug_assertions)`): `1.0x` by default.
/// - Debug builds (`cfg!(debug_assertions)`): `8.0x` by default (covers unoptimized
///   interpreter overhead during in-VM compilation even on busy hosts).
/// - Override with `DREAMVM_TIMEOUT_SCALE=<float>` (any finite positive number).
#[must_use]
pub fn scaled_deadline(release_budget: Duration) -> Duration {
    scaled_deadline_with(release_budget, |k| std::env::var(k).ok())
}

fn scaled_deadline_with<F>(release_budget: Duration, get: F) -> Duration
where
    F: Fn(&str) -> Option<String>,
{
    let default_scale = if cfg!(debug_assertions) {
        DEFAULT_DEBUG_TIMEOUT_SCALE
    } else {
        1.0
    };
    let scale = get("DREAMVM_TIMEOUT_SCALE")
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(default_scale);
    let secs = release_budget.as_secs_f64() * scale;
    Duration::try_from_secs_f64(secs).unwrap_or(Duration::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_deadline_uses_build_default_when_env_unset_or_invalid() {
        let base = Duration::from_secs(2);
        let expected = if cfg!(debug_assertions) {
            Duration::from_secs(16)
        } else {
            Duration::from_secs(2)
        };
        assert_eq!(scaled_deadline_with(base, |_| None), expected);
        assert_eq!(
            scaled_deadline_with(base, |_| Some("not-a-float".to_owned())),
            expected
        );
        assert_eq!(
            scaled_deadline_with(base, |_| Some("0".to_owned())),
            expected
        );
        assert_eq!(
            scaled_deadline_with(base, |_| Some("-3.5".to_owned())),
            expected
        );
        assert_eq!(
            scaled_deadline_with(base, |_| Some("NaN".to_owned())),
            expected
        );
        assert_eq!(
            scaled_deadline_with(base, |_| Some("inf".to_owned())),
            expected
        );
    }

    #[test]
    fn scaled_deadline_honors_positive_dreamvm_timeout_scale() {
        let base = Duration::from_millis(500);
        assert_eq!(
            scaled_deadline_with(base, |k| {
                (k == "DREAMVM_TIMEOUT_SCALE").then(|| "3.0".to_owned())
            }),
            Duration::from_millis(1_500)
        );
        assert_eq!(
            scaled_deadline_with(base, |k| {
                (k == "DREAMVM_TIMEOUT_SCALE").then(|| " 0.5 ".to_owned())
            }),
            Duration::from_millis(250)
        );
    }
}
