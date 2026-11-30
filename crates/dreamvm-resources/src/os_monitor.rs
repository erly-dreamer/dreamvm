//! Typed per-VM state shared by OS-monitor BIFs.
//!
//! This module owns the CPU-sampler generation, the direct-dispatch fallback
//! baseline, and monitor configuration. Reading host files and interpreting
//! counter deltas remain the responsibility of `dreamvm-bif-io`'s `os_mon` BIFs, keeping
//! this foundation crate sans-I/O and free of OTP policy. Normal interpreter
//! calls keep their per-caller baseline on the interpreter process instead.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use num_bigint::BigInt;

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

/// The mutable `memsup` and `disksup` settings owned by one VM.
///
/// Interval values use arbitrary-size integers because OTP accepts and returns
/// them without narrowing. The public setters perform validation and unit
/// conversion before values reach this foundation-layer state.
#[derive(Debug, Clone)]
pub struct OsMonitorConfig {
    /// Whether the `cpu_sup` worker should start with `os_mon`.
    pub start_cpu_sup: bool,
    /// Whether the `memsup` worker should start with `os_mon`.
    pub start_memsup: bool,
    /// Whether the `disksup` worker should start with `os_mon`.
    pub start_disksup: bool,
    /// `memsup:get_check_interval/0`, in milliseconds.
    pub memsup_check_interval_ms: BigInt,
    /// `memsup:get_sysmem_high_watermark/0`'s underlying ratio.
    pub sysmem_high_watermark: f64,
    /// `memsup:get_procmem_high_watermark/0`'s underlying ratio.
    pub procmem_high_watermark: f64,
    /// `memsup:get_helper_timeout/0`, in seconds.
    pub memsup_helper_timeout_seconds: BigInt,
    /// Whether `memsup:get_memory_data/0` omits the worst-process scan.
    pub memsup_system_only: bool,
    /// `disksup:get_check_interval/0`, in milliseconds.
    pub disksup_check_interval_ms: BigInt,
    /// `disksup:get_almost_full_threshold/0`, as an integer percent.
    pub disksup_almost_full_percent: i64,
}

impl Default for OsMonitorConfig {
    fn default() -> Self {
        Self {
            start_cpu_sup: true,
            start_memsup: true,
            start_disksup: true,
            memsup_check_interval_ms: BigInt::from(60_000_i64),
            sysmem_high_watermark: 0.80,
            procmem_high_watermark: 0.05,
            memsup_helper_timeout_seconds: BigInt::from(30_i64),
            memsup_system_only: false,
            disksup_check_interval_ms: BigInt::from(30 * 60_000_i64),
            disksup_almost_full_percent: 80,
        }
    }
}

#[derive(Default)]
struct ConfigState {
    values: OsMonitorConfig,
    running: bool,
}

/// Mutable OS-monitor state belonging to one VM.
#[derive(Default)]
pub struct OsMonitorState {
    previous_cpu_snapshot: Mutex<Arc<[CpuCounters]>>,
    cpu_sample_generation: AtomicU64,
    config: Mutex<ConfigState>,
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

    /// Install application-environment settings and mark `os_mon` running.
    pub fn start_config(&self, config: OsMonitorConfig) {
        let mut state = self.config_state();
        let starting = !state.running;
        state.values = config;
        if starting {
            // The sampler epoch resets before the running publication, so a
            // reader that observes the running state never computes a delta
            // across the restart boundary.
            self.reset_cpu_samples();
        }
        state.running = true;
    }

    /// Mark the service stopped. A later getter refreshes values from the
    /// application environment before returning them.
    pub fn stop_config(&self) {
        let mut state = self.config_state();
        self.reset_cpu_samples();
        state.running = false;
    }

    /// Generation of the active `cpu_sup` sampling service.
    ///
    /// Process-owned samplers reset their previous snapshot when this changes,
    /// matching OTP's fresh measurement server after an `os_mon` restart.
    #[must_use]
    pub fn cpu_sample_generation(&self) -> u64 {
        self.cpu_sample_generation.load(Ordering::Acquire)
    }

    /// Whether the native configuration service has been initialized.
    #[must_use]
    pub fn config_is_running(&self) -> bool {
        self.config_state().running
    }

    /// Which workers this application start enables, read from one
    /// configuration version: `(disksup, memsup, cpu_sup)`.
    #[must_use]
    pub fn start_workers(&self) -> (bool, bool, bool) {
        let state = self.config_state();
        let values = &state.values;
        (
            values.start_disksup,
            values.start_memsup,
            values.start_cpu_sup,
        )
    }

    /// Current memsup check interval, in milliseconds.
    #[must_use]
    pub fn memsup_check_interval_ms(&self) -> BigInt {
        self.config_state().values.memsup_check_interval_ms.clone()
    }

    /// Update memsup's check interval if the application is running.
    pub fn set_memsup_check_interval_ms(&self, value: BigInt) {
        let mut state = self.config_state();
        if state.running {
            state.values.memsup_check_interval_ms = value;
        }
    }

    /// Current system-memory high-watermark percentage.
    #[must_use]
    pub fn sysmem_high_watermark_percent(&self) -> i64 {
        (self.config_state().values.sysmem_high_watermark * 100.0).trunc() as i64
    }

    /// Current system-memory high-watermark ratio.
    #[must_use]
    pub fn sysmem_high_watermark(&self) -> f64 {
        self.config_state().values.sysmem_high_watermark
    }

    /// Update memsup's system-memory high-watermark ratio when running.
    pub fn set_sysmem_high_watermark(&self, value: f64) {
        let mut state = self.config_state();
        if state.running {
            state.values.sysmem_high_watermark = value;
        }
    }

    /// Current per-process memory high-watermark percentage.
    #[must_use]
    pub fn procmem_high_watermark_percent(&self) -> i64 {
        (self.config_state().values.procmem_high_watermark * 100.0).trunc() as i64
    }

    /// Current per-process memory high-watermark ratio.
    #[must_use]
    pub fn procmem_high_watermark(&self) -> f64 {
        self.config_state().values.procmem_high_watermark
    }

    /// Update memsup's per-process high-watermark ratio when running.
    pub fn set_procmem_high_watermark(&self, value: f64) {
        let mut state = self.config_state();
        if state.running {
            state.values.procmem_high_watermark = value;
        }
    }

    /// Current memsup helper timeout, in seconds.
    #[must_use]
    pub fn memsup_helper_timeout_seconds(&self) -> BigInt {
        self.config_state()
            .values
            .memsup_helper_timeout_seconds
            .clone()
    }

    /// Update memsup's helper timeout when running.
    pub fn set_memsup_helper_timeout_seconds(&self, value: BigInt) {
        let mut state = self.config_state();
        if state.running {
            state.values.memsup_helper_timeout_seconds = value;
        }
    }

    /// Whether memory data should omit the worst-process scan.
    #[must_use]
    pub fn memsup_system_only(&self) -> bool {
        self.config_state().values.memsup_system_only
    }

    /// Current disksup check interval, in milliseconds.
    #[must_use]
    pub fn disksup_check_interval_ms(&self) -> BigInt {
        self.config_state().values.disksup_check_interval_ms.clone()
    }

    /// Update disksup's check interval when running.
    pub fn set_disksup_check_interval_ms(&self, value: BigInt) {
        let mut state = self.config_state();
        if state.running {
            state.values.disksup_check_interval_ms = value;
        }
    }

    /// Current disksup almost-full threshold, as an integer percent.
    #[must_use]
    pub fn disksup_almost_full_percent(&self) -> i64 {
        self.config_state().values.disksup_almost_full_percent
    }

    /// Update disksup's almost-full threshold when running.
    pub fn set_disksup_almost_full_percent(&self, value: i64) {
        let mut state = self.config_state();
        if state.running {
            state.values.disksup_almost_full_percent = value;
        }
    }

    fn config_state(&self) -> std::sync::MutexGuard<'_, ConfigState> {
        self.config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn reset_cpu_samples(&self) {
        let mut previous = self
            .previous_cpu_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *previous = Arc::from(Vec::<CpuCounters>::new());
        self.cpu_sample_generation.fetch_add(1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(user: u64) -> Arc<[CpuCounters]> {
        Arc::from(vec![CpuCounters {
            id: 0,
            user,
            ..CpuCounters::default()
        }])
    }

    #[test]
    fn start_workers_reads_one_configuration() {
        let state = OsMonitorState::default();
        let config = OsMonitorConfig {
            start_disksup: false,
            start_memsup: true,
            start_cpu_sup: false,
            ..OsMonitorConfig::default()
        };
        state.start_config(config);
        assert_eq!(state.start_workers(), (false, true, false));
    }

    #[test]
    fn service_restart_resets_cpu_sampling_generation_and_fallback() {
        let state = OsMonitorState::default();
        assert!(state.replace_cpu_snapshot(snapshot(10)).is_empty());

        state.start_config(OsMonitorConfig::default());
        assert_eq!(state.cpu_sample_generation(), 1);
        assert!(state.replace_cpu_snapshot(snapshot(20)).is_empty());

        state.start_config(OsMonitorConfig::default());
        assert_eq!(
            state.cpu_sample_generation(),
            1,
            "reapplying configuration to the running service is not a restart"
        );
        assert_eq!(
            state.replace_cpu_snapshot(snapshot(30)).as_ref(),
            snapshot(20).as_ref(),
            "an idempotent start must preserve the active sampling baseline"
        );

        state.stop_config();
        assert_eq!(state.cpu_sample_generation(), 2);
        assert!(state.replace_cpu_snapshot(snapshot(40)).is_empty());

        state.start_config(OsMonitorConfig::default());
        assert_eq!(state.cpu_sample_generation(), 3);
        assert!(state.replace_cpu_snapshot(snapshot(50)).is_empty());
    }
}
