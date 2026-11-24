use std::time::Instant;

/// Injectable clock for tick arithmetic in [`crate::blocking::DistConnection`].
///
/// The default implementation delegates to [`Instant::now`]. Tests can
/// inject a custom clock to control tick timing without real sleeps.
pub trait ClockSource: Send + Sync {
    /// Return the current instant per this clock.
    fn now(&self) -> Instant;
}
