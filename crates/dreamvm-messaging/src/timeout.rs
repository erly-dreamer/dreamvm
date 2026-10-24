//! Shared timeout input for native process request operations.

use std::time::Duration;

/// A finite timeout or an unbounded wait.
///
/// Pass a [`Duration`] for a finite deadline. Use [`Timeout::infinity`] to
/// wait without a deadline. Nonzero fractional milliseconds round up when a
/// scheduler converts the timeout, so the wait does not end early. A finite
/// duration outside the monotonic clock range returns
/// [`crate::ProcessCallError::DeadlineOutOfRange`] from request operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeout(Option<Duration>);

impl Timeout {
    /// Wait without a deadline.
    pub const fn infinity() -> Self {
        Self(None)
    }

    /// Return the finite duration, or `None` for an unbounded wait.
    #[must_use]
    pub const fn duration(self) -> Option<Duration> {
        self.0
    }

    /// Lower the timeout to the relative millisecond value used by the
    /// scheduler. Nonzero fractions round up and values saturate.
    #[doc(hidden)]
    #[must_use]
    pub fn as_relative_ms(self) -> Option<u64> {
        self.0.map(|duration| {
            if duration.is_zero() {
                return 0;
            }
            let millis = duration.as_nanos().div_ceil(1_000_000);
            u64::try_from(millis).unwrap_or(u64::MAX)
        })
    }

    /// Create the one monotonic deadline used by a same-process request.
    #[doc(hidden)]
    #[must_use]
    pub fn deadline_from_now(self) -> Result<Option<std::time::Instant>, crate::ProcessCallError> {
        match self.0 {
            Some(duration) => std::time::Instant::now()
                .checked_add(duration)
                .map(Some)
                .ok_or(crate::ProcessCallError::DeadlineOutOfRange),
            None => Ok(None),
        }
    }
}

impl From<Duration> for Timeout {
    fn from(duration: Duration) -> Self {
        Self(Some(duration))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finite_deadline_overflow_is_distinct_from_infinity() {
        assert!(matches!(
            Timeout::from(Duration::MAX).deadline_from_now(),
            Err(crate::ProcessCallError::DeadlineOutOfRange)
        ));
        assert!(matches!(Timeout::infinity().deadline_from_now(), Ok(None)));
    }
}
