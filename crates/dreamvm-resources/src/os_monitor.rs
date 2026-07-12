//! Typed per-VM state shared by OS-monitor BIFs.
//!
//! This module owns counters and baseline storage only. Reading host files and
//! interpreting counter deltas remain the responsibility of
//! `dreamvm-bif-os-mon`, keeping this foundation crate sans-I/O and free of
//! OTP policy.

use std::sync::{Arc, Mutex};

/// One CPU's monotonically increasing host counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuCounters {
    /// CPU index.
    pub id: u64,
    /// User-mode ticks.
    pub user: u64,
    /// Niceness-adjusted user-mode ticks.
    pub nice_user: u64,
    /// Kernel-mode ticks.
    pub kernel: u64,
    /// Idle ticks.
    pub idle: u64,
    /// I/O-wait ticks.
    pub io_wait: u64,
    /// Hardware-interrupt ticks.
    pub hard_irq: u64,
    /// Software-interrupt ticks.
    pub soft_irq: u64,
    /// Hypervisor-stolen ticks.
    pub steal: u64,
}

/// Mutable CPU-sampling baseline belonging to one VM.
#[derive(Default)]
pub struct OsMonitorState {
    previous_cpu_snapshot: Mutex<Arc<[CpuCounters]>>,
}

impl OsMonitorState {
    /// Replace the baseline and return the preceding snapshot.
    pub fn replace_cpu_snapshot(&self, snapshot: Arc<[CpuCounters]>) -> Arc<[CpuCounters]> {
        let mut previous = self
            .previous_cpu_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::replace(&mut *previous, snapshot)
    }
}
