//! Heap-independent timestamp and system-monitor snapshots shared by
//! selected trace producers and destinations. Message construction belongs
//! to the destination process under its complete root inventory.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_term::Pid as ErlPid;

use crate::flags;

static STRICT_MONO_UNIQUE: AtomicU64 = AtomicU64::new(1);

/// Current monotonic time in native units (nanoseconds), backed by a process-
/// wide `Instant` epoch captured on first use.
///
/// DREAM's native time unit is nanosecond (1e9 Hz, matching OTP on a 64-bit
/// host); `monotonic_timestamp` therefore reports nanoseconds, exactly as
/// `erlang:monotonic_time/0` does. Backed by `Instant` so it is strictly non-
/// decreasing across calls (the time-warp guarantee).
fn trace_monotonic_ns() -> i64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as i64
}

/// Current wall-clock as the `{MegaSecs, Secs, MicroSecs}` triple `timestamp`
/// (the `erlang:now/0` shape).
///
/// OTP analog: the NOW case of `write_timestamp` builds `TUPLE3(ms, s, us)`
/// from the CPU time source.
fn trace_now_values() -> (i64, i64, i64) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0);
    let mega = us / 1_000_000_000_000;
    let rest = us % 1_000_000_000_000;
    let secs = rest / 1_000_000;
    let micros = rest % 1_000_000;
    (mega, secs, micros)
}

/// Heap-independent timestamp sampled for one selected trace event.
///
/// The selected process-exit path snapshots this value while the tracee PCB is
/// still live, then lets the tracer destination build the final message in its
/// own heap. No process-local term crosses that ownership boundary.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TraceTimestampSnapshot {
    /// No timestamp flag was active.
    None,
    /// Wall-clock `{MegaSecs, Secs, MicroSecs}` timestamp.
    Now {
        /// Complete millions-of-seconds groups.
        mega_seconds: i64,
        /// Seconds within the current group.
        seconds: i64,
        /// Microseconds within the current second.
        microseconds: i64,
    },
    /// Native monotonic time.
    Monotonic(i64),
    /// Native monotonic time paired with the process-wide unique sequence.
    StrictMonotonic { time: i64, unique: i64 },
}

/// Snapshot one timestamp form without constructing a VM term.
#[doc(hidden)]
pub fn snapshot_timestamp(ts_type: u32) -> TraceTimestampSnapshot {
    match ts_type {
        flags::TRACE_TS_NOW => {
            let (mega_seconds, seconds, microseconds) = trace_now_values();
            TraceTimestampSnapshot::Now {
                mega_seconds,
                seconds,
                microseconds,
            }
        }
        flags::TRACE_TS_MONOTONIC => TraceTimestampSnapshot::Monotonic(trace_monotonic_ns()),
        flags::TRACE_TS_STRICT_MONOTONIC => TraceTimestampSnapshot::StrictMonotonic {
            time: trace_monotonic_ns(),
            unique: STRICT_MONO_UNIQUE.fetch_add(1, Ordering::Relaxed) as i64,
        },
        _ => TraceTimestampSnapshot::None,
    }
}

#[cfg(test)]
mod selected_timestamp_tests {
    use super::{TraceTimestampSnapshot, snapshot_timestamp};
    use crate::flags;

    #[test]
    fn selected_snapshot_preserves_each_timestamp_shape() {
        assert_eq!(snapshot_timestamp(0), TraceTimestampSnapshot::None);
        assert!(matches!(
            snapshot_timestamp(flags::TRACE_TS_NOW),
            TraceTimestampSnapshot::Now {
                seconds: 0..=999_999,
                microseconds: 0..=999_999,
                ..
            }
        ));
        assert!(matches!(
            snapshot_timestamp(flags::TRACE_TS_MONOTONIC),
            TraceTimestampSnapshot::Monotonic(_)
        ));
        let first = snapshot_timestamp(flags::TRACE_TS_STRICT_MONOTONIC);
        let second = snapshot_timestamp(flags::TRACE_TS_STRICT_MONOTONIC);
        let (
            TraceTimestampSnapshot::StrictMonotonic { unique: first, .. },
            TraceTimestampSnapshot::StrictMonotonic { unique: second, .. },
        ) = (first, second)
        else {
            panic!("strict monotonic snapshots retain the two-part shape")
        };
        assert_eq!(second, first + 1);
    }
}

/// Rootless monitor settings for one OTP trace session.
///
/// Read by `dreamvm-sched` at GC trigger time (for `long_gc` / `large_heap`)
/// and after each dispatch slot (for `long_schedule`). The thresholds are
/// stored in each session's `TraceRegistry`. Scheduler event hooks copy the
/// applicable session snapshots before publishing messages to their receivers.
///
/// OTP: `erts_system_monitor_long_gc`, `erts_system_monitor_large_heap`,
/// `erts_system_monitor_long_schedule` are the global scalars read by the
/// GC and scheduler paths.
#[derive(Debug, Clone, Default)]
pub struct SystemMonitorSnapshot {
    /// Monitor destination PID. `None` when no system monitor is configured.
    pub pid: Option<ErlPid>,
    /// Version of this session's message-queue edge configuration. A process
    /// retains the version with each armed low edge, so clearing and later
    /// re-enabling the same thresholds cannot inherit the old edge.
    pub long_msgq_epoch: u64,
    /// `{large_heap, N}` threshold in words. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_large_heap`.
    pub large_heap: usize,
    /// `{long_gc, N}` threshold in milliseconds. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_long_gc`.
    pub long_gc_ms: u64,
    /// `{long_schedule, N}` threshold in milliseconds. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_long_schedule`.
    pub long_schedule_ms: u64,

    /// `{long_message_queue, {Off, On}}` high (enable) watermark in messages.
    ///
    /// `0` means `long_message_queue` is not configured. When configured this is
    /// the `On` element of the `{Off, On}` tuple: a process whose mailbox length
    /// reaches or exceeds this value (while armed-HIGH) fires
    /// `{monitor, Pid, long_message_queue, true}`.
    ///
    /// OTP: `erts_system_monitor_long_msgq_on`.
    pub long_msgq_on: usize,

    /// `{long_message_queue, {Off, On}}` low (disable) watermark in messages.
    ///
    /// Only meaningful when `long_msgq_on > 0`. This is the `Off` element of the
    /// `{Off, On}` tuple: a process whose mailbox length falls to or below this
    /// value (while armed-LOW) fires `{monitor, Pid, long_message_queue, false}`.
    ///
    /// OTP: `erts_system_monitor_long_msgq_off`.
    pub long_msgq_off: usize,

    /// `busy_port` boolean flag.
    ///
    /// When set, a process suspended while sending to or commanding a local port
    /// whose output queue has crossed its high watermark fires
    /// `{monitor, SusPid, busy_port, Port}` (constructed via
    /// `dreamvm_port::prepare_selected_busy_port_plan` and drained by
    /// `dreamvm-sched`).
    ///
    /// OTP: `system_monitor.flags.busy_port`.
    pub busy_port: bool,

    /// `busy_dist_port` boolean flag.
    ///
    /// When set, a process suspended on a distribution channel whose outbound
    /// queue has crossed `+zdbbl` fires
    /// `{monitor, SusPid, busy_dist_port, DistPort}` (constructed via
    /// `dreamvm_port::prepare_selected_busy_dist_port_plan` and drained by
    /// `dreamvm-sched`).
    ///
    /// OTP: `system_monitor.flags.busy_dist_port`.
    pub busy_dist_port: bool,
}
