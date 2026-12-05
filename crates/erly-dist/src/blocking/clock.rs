use std::time::Instant;

/// Injectable clock for tick arithmetic in [`crate::blocking::DistConnection`].
///
/// The trait itself has no default implementation: the [`Instant::now`]
/// fallback lives in [`TickConfig`](crate::blocking::TickConfig), which uses
/// it when no clock is configured. Tests can inject a custom clock there to
/// control tick timing without real sleeps.
pub trait ClockSource: Send + Sync {
    /// Return the current instant per this clock.
    fn now(&self) -> Instant;
}
