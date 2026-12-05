use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::blocking::clock::ClockSource;
use crate::blocking::error::DistBlockingError;

/// Keepalive (tick) configuration for a `DistConnection`.
///
/// Default values match OTP's `kernel.app.src` and `dist_util.erl` defaults:
/// 60-second `net_ticktime`, intensity 4 (tick every 15 s).
///
/// Reference: `lib/kernel/src/dist_util.erl` `setup_timer`, `con_loop`.
#[derive(Clone)]
pub struct TickConfig {
    /// How long without inbound data before the peer is declared dead.
    ///
    /// Default: 60 s. Matches OTP's `net_ticktime`.
    ///
    /// Admission enforces a floor on the computed cadence: every validated
    /// route (plaintext connect / bind, TLS connect / bind) rejects a config
    /// whose `net_ticktime / tick_intensity` is below 1 ms, because integer
    /// division rounds toward zero and a zero interval would fire a tick on
    /// every poll slice.
    pub net_ticktime: Duration,
    /// Divisor controlling how often ticks are sent.
    ///
    /// `tick_interval = net_ticktime / tick_intensity`.
    /// Default: 4 (so ticks fire every 15 s by default).
    ///
    /// Must be in `4..=1000`; values outside this range cause
    /// [`connect`](crate::blocking::connect) to return [`crate::blocking::DistBlockingError::InvalidTickConfig`].
    pub tick_intensity: u32,
    /// Slice duration for the driver's bounded blocking waits.
    ///
    /// Default: 1 s. The flush and health-check loops drive
    /// [`poll`](crate::blocking::DistConnection::poll) in slices of at most
    /// this duration (capped by their own remaining deadline), so a caller's
    /// waker or deadline is observed promptly instead of parking one long
    /// wait. It does not cap `poll` itself: the readiness wait inside a
    /// `poll(timeout)` call is bounded by the caller's `timeout` and the
    /// tick / dead-peer deadlines.
    pub poll_interval: Duration,
    /// Watermark, in bytes, above which the write buffer refuses more
    /// messages.
    ///
    /// Default: 16 MiB. A message offered while this many bytes are already
    /// queued is refused with
    /// [`crate::blocking::DistBlockingError::WriteBufferFull`], so the buffer may hold
    /// up to this many bytes plus one message.
    ///
    /// The minimum is one byte: every validated route (plaintext connect /
    /// bind, TLS connect / bind) rejects a zero watermark because the
    /// pre-append refusal predicate (`pending >= watermark`) fires on an
    /// empty buffer and no message could ever be queued.
    pub max_pending_writes_bytes: usize,
    /// Backpressure warning threshold as a percentage of `max_pending_writes_bytes`.
    ///
    /// A [`crate::blocking::DistConnectionEvent::BackpressureWarning`] is emitted when the
    /// pending write buffer exceeds this percentage of the cap. Must be in
    /// `1..=99` and strictly greater than `backpressure_recover_pct`.
    ///
    /// Default: 50.
    pub backpressure_warn_pct: u8,
    /// Backpressure recovery threshold as a percentage of `max_pending_writes_bytes`.
    ///
    /// A [`crate::blocking::DistConnectionEvent::BackpressureRecovered`] is emitted when the
    /// pending write buffer drops below this percentage of the cap after a
    /// warning was already emitted. Must be in `1..=99` and strictly less
    /// than `backpressure_warn_pct`.
    ///
    /// Default: 25.
    pub backpressure_recover_pct: u8,
    /// Optional injectable clock source for tick arithmetic.
    ///
    /// When `None` (default), [`Instant::now`] is used. Tests may inject a
    /// custom [`ClockSource`] to control tick timing deterministically.
    pub clock_source: Option<Arc<dyn ClockSource>>,
}

impl Default for TickConfig {
    fn default() -> Self {
        Self {
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            poll_interval: Duration::from_secs(1),
            max_pending_writes_bytes: 16 * 1024 * 1024,
            backpressure_warn_pct: 50,
            backpressure_recover_pct: 25,
            clock_source: None,
        }
    }
}

impl fmt::Debug for TickConfig {
    // Manual Debug to avoid printing Arc<dyn ClockSource>.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TickConfig")
            .field("net_ticktime", &self.net_ticktime)
            .field("tick_intensity", &self.tick_intensity)
            .field("poll_interval", &self.poll_interval)
            .field("max_pending_writes_bytes", &self.max_pending_writes_bytes)
            .field("backpressure_warn_pct", &self.backpressure_warn_pct)
            .field("backpressure_recover_pct", &self.backpressure_recover_pct)
            .field(
                "clock_source",
                &self.clock_source.as_ref().map(|_| "<ClockSource>"),
            )
            .finish()
    }
}

impl TickConfig {
    /// Validate the fields whose invariants the types do not enforce:
    /// the computed tick cadence, the backpressure watermarks, and the
    /// write-buffer cap.
    ///
    /// Shared by the plaintext blocking admission routes
    /// (`ConnectOptions::validate` and `AcceptOptions::validate`). The TLS
    /// blocking adapter validates independently (its `validate_tick` checks
    /// the same invariants and returns the TLS error type), and the tokio
    /// adapters validate their own option types.
    pub(crate) fn validate(&self) -> Result<(), DistBlockingError> {
        if !(4..=1000).contains(&self.tick_intensity) {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
            });
        }
        // Integer division rounds toward zero, so a tiny `net_ticktime`
        // computes a zero interval, which would fire a tick on every poll
        // slice. Same 1ms floor as `BlockingDistState::set_net_ticktime`.
        if self.tick_interval() < Duration::from_millis(1) {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; \
                         increase net_ticktime or decrease tick_intensity",
            });
        }
        let warn = self.backpressure_warn_pct;
        let recover = self.backpressure_recover_pct;
        if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
            });
        }
        if self.max_pending_writes_bytes == 0 {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "max_pending_writes_bytes must be at least 1; a zero watermark refuses every outbound message",
            });
        }
        Ok(())
    }

    /// Compute `tick_interval = net_ticktime / tick_intensity`.
    ///
    /// This mirrors `dist_util.erl`'s formula. A `tick_intensity` of `0`
    /// (invalid per the connect / bind validation, but constructible directly
    /// on this public struct) degenerates to one tick per `net_ticktime`
    /// rather than a divide-by-zero panic; the validated admission routes
    /// reject it before a connection is ever built.
    pub fn tick_interval(&self) -> Duration {
        self.net_ticktime / self.tick_intensity.max(1)
    }

    /// Return the current instant per the configured clock source.
    pub(crate) fn clock_now(&self) -> Instant {
        self.clock_source
            .as_ref()
            .map(|c| c.now())
            .unwrap_or_else(Instant::now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tick_interval` divides by a `tick_intensity` of `0` without panicking:
    /// the invalid divisor (rejected by the connect / bind validation, but
    /// constructible directly on this public struct) degenerates to one tick
    /// per `net_ticktime`.
    #[test]
    fn tick_interval_with_zero_intensity_degenerates_to_net_ticktime() {
        let tick = TickConfig {
            tick_intensity: 0,
            ..Default::default()
        };
        assert_eq!(tick.tick_interval(), tick.net_ticktime);
    }
}
