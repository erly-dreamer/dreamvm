//! Sans-I/O slack-gated continuous profiler coordinator (`msacc`, `cprof`, `eprof`, `fprof`)
//! and observer-effect budget accounting.

use std::collections::{BTreeMap, HashMap, VecDeque};

use erly_symbols::{Atom, Mfa, Pid};

use crate::cprof::{CprofAnalysis, CprofFunction, CprofModule};
use crate::eprof::{EprofAnalysis, EprofMode, EprofProcess, EprofRow, EprofTotalRow};
use crate::events::Timestamp;
use crate::fprof::{FprofAnalysis, FprofEvent};
use crate::msacc::{MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType};

/// Which OTP-compatible profiler domain a continuous sample belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ProfilerKind {
    /// Microstate accounting (`msacc`).
    Msacc,
    /// Call-count profiling (`cprof`).
    Cprof,
    /// Per-function accrued timing (`eprof`).
    Eprof,
    /// Full call-graph trace profiling (`fprof`).
    Fprof,
}

/// Configuration for [`SlackGatedProfiler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SlackGateConfig {
    /// Minimum scheduler idle slack (per-mille, `0..=1000`) required to admit a sample.
    pub min_idle_slack_per_mille: u16,
    /// Maximum profiler CPU cost allowed inside one accounting window (nanoseconds).
    pub max_overhead_ns_per_window: u64,
    /// Accounting window length (nanoseconds).
    pub window_duration_ns: u64,
    /// Maximum retained samples in the bounded ring buffer.
    ///
    /// Retention is always bounded and non-empty: a configured `0`
    /// is clamped to `1` by [`SlackGatedProfiler::new`] so an
    /// admitted sample is always observable via
    /// [`SlackGatedProfiler::samples`].
    pub ring_capacity: usize,
}

impl Default for SlackGateConfig {
    fn default() -> Self {
        Self {
            min_idle_slack_per_mille: 150,
            max_overhead_ns_per_window: 500_000, // 0.5 ms per 100 ms window = 50 bps
            window_duration_ns: 100_000_000,
            ring_capacity: 4096,
        }
    }
}

/// Outcome of submitting a candidate continuous profiler sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionDecision {
    /// Sample passed both idle-slack and window-overhead gates and entered the ring.
    Admitted,
    /// Scheduler idle slack was below `min_idle_slack_per_mille`.
    InsufficientSlack {
        /// Observed scheduler idle slack per-mille.
        idle_slack_per_mille: u16,
    },
    /// Current window's profiler CPU budget was already saturated.
    OverheadBudgetExhausted {
        /// Accumulated profiler CPU cost in the current window.
        window_overhead_ns: u64,
    },
}

/// One profiler sample submitted to [`SlackGatedProfiler`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuousSample {
    /// Profiler category (`msacc` / `cprof` / `eprof` / `fprof`).
    pub kind: ProfilerKind,
    /// Sample timestamp in nanoseconds relative to session start.
    pub timestamp_ns: u64,
    /// Optional function attribution (`cprof` / `eprof` / `fprof`).
    pub mfa: Option<Mfa>,
    /// Execution time observed by the profiled subject (nanoseconds).
    pub duration_ns: u64,
    /// Call count represented by this sample.
    pub calls: u64,
    /// Microstate attributed when `kind == ProfilerKind::Msacc`.
    pub msacc_state: Option<MsaccState>,
    /// CPU time spent inside the profiler hook itself (nanoseconds).
    pub profiler_cost_ns: u64,
}

/// Quantitative observer-effect measurement produced by [`SlackGatedProfiler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObserverEffectReport {
    /// Nanoseconds elapsed since the session started (the first
    /// [`SlackGatedProfiler::record_sample`] or
    /// [`SlackGatedProfiler::advance_window`]). `0` before the
    /// session starts.
    pub active_elapsed_ns: u64,
    /// Total CPU nanoseconds consumed by profiler instrumentation.
    ///
    /// Includes the hook cost of rejected samples: the hook had
    /// already run to produce the sample before the gate decided.
    pub total_profiler_cost_ns: u64,
    /// Total samples admitted into the bounded ring.
    pub admitted_samples: u64,
    /// Number of windows that experienced at least one overload throttle.
    pub throttled_windows: u64,
    /// Number of samples skipped/dropped due to low slack or overhead budget exhaustion.
    pub dropped_samples: u64,
    /// Measured profiler overhead in basis points (`100 bps == 1%`).
    pub measured_overhead_bps: u32,
}

impl ObserverEffectReport {
    /// Returns `true` when [`Self::measured_overhead_bps`] stays at or below `max_bps`.
    #[must_use]
    pub const fn within_budget(&self, max_bps: u32) -> bool {
        self.measured_overhead_bps <= max_bps
    }
}

/// Sans-I/O coordinator gating continuous profiler samples on scheduler idle slack
/// and strict per-window CPU overhead caps.
#[derive(Debug, Clone)]
pub struct SlackGatedProfiler {
    config: SlackGateConfig,
    start_ns: Option<u64>,
    window_start_ns: u64,
    window_overhead_ns: u64,
    throttled_in_window: bool,
    throttled_windows: u64,
    admitted_samples: u64,
    dropped_samples: u64,
    total_profiler_cost_ns: u64,
    ring: VecDeque<ContinuousSample>,
}

impl SlackGatedProfiler {
    /// Construct a new coordinator from `config`.
    #[must_use]
    pub fn new(config: SlackGateConfig) -> Self {
        Self {
            config: SlackGateConfig {
                window_duration_ns: config.window_duration_ns.max(1),
                ring_capacity: config.ring_capacity.max(1),
                ..config
            },
            start_ns: None,
            window_start_ns: 0,
            window_overhead_ns: 0,
            throttled_in_window: false,
            throttled_windows: 0,
            admitted_samples: 0,
            dropped_samples: 0,
            total_profiler_cost_ns: 0,
            ring: VecDeque::with_capacity(config.ring_capacity.min(4096)),
        }
    }

    /// Configured slack and overhead bounds.
    #[must_use]
    pub const fn config(&self) -> SlackGateConfig {
        self.config
    }

    /// Retained samples currently in the bounded ring buffer.
    #[must_use]
    pub fn samples(&self) -> &VecDeque<ContinuousSample> {
        &self.ring
    }

    /// Total throttled windows observed so far.
    #[must_use]
    pub const fn throttled_windows(&self) -> u64 {
        self.throttled_windows
    }

    /// Total samples dropped due to low slack or overhead saturation.
    #[must_use]
    pub const fn dropped_samples(&self) -> u64 {
        self.dropped_samples
    }

    /// Advance the accounting window if `now_ns` crossed `window_duration_ns`.
    pub fn advance_window(&mut self, now_ns: u64) {
        if self.start_ns.is_none() {
            self.start_ns = Some(now_ns);
            self.window_start_ns = now_ns;
            return;
        }
        if now_ns.saturating_sub(self.window_start_ns) >= self.config.window_duration_ns {
            let steps =
                now_ns.saturating_sub(self.window_start_ns) / self.config.window_duration_ns;
            self.window_start_ns = self
                .window_start_ns
                .saturating_add(steps.saturating_mul(self.config.window_duration_ns));
            self.window_overhead_ns = 0;
            self.throttled_in_window = false;
        }
    }

    /// Evaluate slack and window overhead budget, admitting or throttling `sample`.
    pub fn record_sample(
        &mut self,
        now_ns: u64,
        idle_slack_per_mille: u16,
        sample: ContinuousSample,
    ) -> AdmissionDecision {
        self.advance_window(now_ns);

        // The profiler hook already ran to produce `sample`, so its CPU
        // cost is spent whether or not the gate admits it: charge every
        // path to the session total. Only admitted samples count
        // against the window's forward-looking admission budget.
        self.total_profiler_cost_ns = self
            .total_profiler_cost_ns
            .saturating_add(sample.profiler_cost_ns);

        if idle_slack_per_mille < self.config.min_idle_slack_per_mille {
            self.record_throttle();
            return AdmissionDecision::InsufficientSlack {
                idle_slack_per_mille,
            };
        }

        let projected = self
            .window_overhead_ns
            .saturating_add(sample.profiler_cost_ns);
        if projected > self.config.max_overhead_ns_per_window {
            self.record_throttle();
            return AdmissionDecision::OverheadBudgetExhausted {
                window_overhead_ns: self.window_overhead_ns,
            };
        }

        self.window_overhead_ns = projected;
        self.admitted_samples = self.admitted_samples.saturating_add(1);

        if self.config.ring_capacity > 0 {
            if self.ring.len() >= self.config.ring_capacity {
                self.ring.pop_front();
            }
            self.ring.push_back(sample);
        }

        AdmissionDecision::Admitted
    }

    fn record_throttle(&mut self) {
        self.dropped_samples = self.dropped_samples.saturating_add(1);
        if !self.throttled_in_window {
            self.throttled_in_window = true;
            self.throttled_windows = self.throttled_windows.saturating_add(1);
        }
    }

    /// Compute the [`ObserverEffectReport`] at `now_ns`.
    #[must_use]
    pub fn observer_effect_report(&self, now_ns: u64) -> ObserverEffectReport {
        // Publish the actual elapsed interval, not a window-floored
        // substitute: flooring inflated the ratio denominator and
        // understated the measured overhead on short sessions.
        let elapsed = self.start_ns.map_or(0, |s| now_ns.saturating_sub(s));
        // An empty interval has no denominator: 0 bps when no cost was
        // measured inside it, saturated when cost exists without any
        // elapsed time to spread it over.
        let measured_overhead_bps = if elapsed == 0 {
            if self.total_profiler_cost_ns == 0 {
                0
            } else {
                u32::MAX
            }
        } else {
            let bps_u128 = (u128::from(self.total_profiler_cost_ns) * 10_000) / u128::from(elapsed);
            u32::try_from(bps_u128).unwrap_or(u32::MAX)
        };
        ObserverEffectReport {
            active_elapsed_ns: elapsed,
            total_profiler_cost_ns: self.total_profiler_cost_ns,
            admitted_samples: self.admitted_samples,
            throttled_windows: self.throttled_windows,
            dropped_samples: self.dropped_samples,
            measured_overhead_bps,
        }
    }

    /// Aggregate retained `Msacc` samples into [`MsaccData`].
    ///
    /// Durations are summed in nanoseconds and converted to
    /// microseconds once at the output boundary, so sub-microsecond
    /// remainders survive per-sample rounding. Samples carry no
    /// per-thread identity, so the aggregate is published as one
    /// synthetic scheduler thread (type [`MsaccThreadType::Scheduler`],
    /// id 1); it is a total across all sources, not an observed
    /// per-scheduler breakdown.
    #[must_use]
    pub fn build_msacc_data(&self) -> MsaccData {
        // u128 accumulation keeps the sum exact for any retained set;
        // the single division and clamp happen at the output boundary.
        let mut ns_by_state: HashMap<MsaccState, u128> = HashMap::new();
        for s in &self.ring {
            if s.kind == ProfilerKind::Msacc
                && let Some(state) = &s.msacc_state
            {
                let total = ns_by_state.entry(state.clone()).or_insert(0);
                *total = total.saturating_add(u128::from(s.duration_ns));
            }
        }
        // Preserve the historical output order: lexicographic by the
        // states' Debug spelling.
        let mut totals: Vec<(MsaccState, u128)> = ns_by_state.into_iter().collect();
        totals.sort_by_cached_key(|(state, _)| format!("{state:?}"));
        let counters = totals
            .into_iter()
            .map(|(state, ns)| {
                (
                    state,
                    MsaccCounter::Microseconds(u64::try_from(ns / 1_000).unwrap_or(u64::MAX)),
                )
            })
            .collect();
        let thread = MsaccThread {
            thread_type: MsaccThreadType::Scheduler,
            id: Some(1),
            system_percent: None,
            counters,
        };
        MsaccData::new(MsaccKind::Data, vec![thread])
    }

    /// Aggregate retained `Cprof` samples into [`CprofAnalysis`].
    #[must_use]
    pub fn build_cprof_analysis(&self) -> CprofAnalysis {
        let mut total_calls = 0u64;
        let mut by_mod: BTreeMap<Atom, BTreeMap<Mfa, u64>> = BTreeMap::new();
        for s in &self.ring {
            if s.kind == ProfilerKind::Cprof
                && let Some(mfa) = &s.mfa
            {
                total_calls = total_calls.saturating_add(s.calls);
                let fn_map = by_mod.entry(mfa.module.clone()).or_default();
                let count = fn_map.entry(mfa.clone()).or_insert(0);
                *count = count.saturating_add(s.calls);
            }
        }

        let mut modules = Vec::with_capacity(by_mod.len());
        for (module, fns) in by_mod {
            let mut mod_calls = 0u64;
            let mut functions = Vec::with_capacity(fns.len());
            for (mfa, call_count) in fns {
                mod_calls = mod_calls.saturating_add(call_count);
                functions.push(CprofFunction { mfa, call_count });
            }
            functions.sort_by_key(|a| std::cmp::Reverse(a.call_count));
            modules.push(CprofModule {
                module,
                mod_call_count: mod_calls,
                functions,
            });
        }
        modules.sort_by_key(|a| std::cmp::Reverse(a.mod_call_count));
        CprofAnalysis::new(total_calls, modules)
    }

    /// Aggregate retained `Eprof` samples into [`EprofAnalysis`].
    #[must_use]
    pub fn build_eprof_analysis(&self) -> EprofAnalysis {
        let mut by_mfa: BTreeMap<Mfa, (u64, u128)> = BTreeMap::new();
        let mut total_calls = 0u64;
        let mut total_ns = 0u128;
        for s in &self.ring {
            if s.kind == ProfilerKind::Eprof
                && let Some(mfa) = &s.mfa
            {
                total_calls = total_calls.saturating_add(s.calls);
                total_ns = total_ns.saturating_add(u128::from(s.duration_ns));
                let entry = by_mfa.entry(mfa.clone()).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(s.calls);
                entry.1 = entry.1.saturating_add(u128::from(s.duration_ns));
            }
        }

        let rows: Vec<EprofRow> = by_mfa
            .into_iter()
            .map(|(mfa, (calls, time_ns))| {
                let time_us = u64::try_from(time_ns / 1_000).unwrap_or(u64::MAX);
                let pct = if total_ns == 0 {
                    0.0
                } else {
                    (time_ns as f64 * 100.0) / total_ns as f64
                };
                let us_per_call = if calls == 0 {
                    0.0
                } else {
                    time_us as f64 / calls as f64
                };
                EprofRow {
                    mfa,
                    calls,
                    pct,
                    time_us,
                    us_per_call,
                }
            })
            .collect();

        let total_us = u64::try_from(total_ns / 1_000).unwrap_or(u64::MAX);
        let total = EprofTotalRow {
            calls: total_calls,
            time_us: total_us,
            us_per_call: if total_calls == 0 {
                0.0
            } else {
                total_us as f64 / total_calls as f64
            },
        };
        EprofAnalysis::new(
            EprofMode::Total,
            vec![EprofProcess::new(None, None, rows, total)],
        )
    }

    /// Aggregate retained `Fprof` samples into [`FprofAnalysis`].
    ///
    /// Each retained sample becomes one `Call`/`ReturnTo` event pair
    /// spanning the sample's timestamp and duration, so the analysis
    /// reflects retained samples, not the underlying call
    /// multiplicity: [`ContinuousSample::calls`] is a `cprof`/`eprof`
    /// quantity and is deliberately not expanded here. Emitting one
    /// event pair per represented call would fabricate intermediate
    /// timestamps and scale the event vector with the represented
    /// counts.
    #[must_use]
    pub fn build_fprof_analysis(&self) -> FprofAnalysis {
        let pid = Pid::new(Atom::known("nonode@nohost"), 0, 1, 0);
        let mut events = Vec::new();
        for s in &self.ring {
            if s.kind == ProfilerKind::Fprof
                && let Some(mfa) = &s.mfa
            {
                let start_us = s.timestamp_ns / 1_000;
                let end_us = start_us.saturating_add(s.duration_ns / 1_000);
                events.push(FprofEvent::Call {
                    pid: pid.clone(),
                    callee: mfa.clone(),
                    caller: None,
                    timestamp: Timestamp::NowStyle {
                        mega_seconds: (start_us / 1_000_000_000_000) as u32,
                        seconds: ((start_us / 1_000_000) % 1_000_000) as u32,
                        micro_seconds: (start_us % 1_000_000) as u32,
                    },
                });
                events.push(FprofEvent::ReturnTo {
                    pid: pid.clone(),
                    target: None,
                    timestamp: Timestamp::NowStyle {
                        mega_seconds: (end_us / 1_000_000_000_000) as u32,
                        seconds: ((end_us / 1_000_000) % 1_000_000) as u32,
                        micro_seconds: (end_us % 1_000_000) as u32,
                    },
                });
            }
        }
        FprofAnalysis::compute(&events)
            .unwrap_or_else(|_| FprofAnalysis::compute(&[]).expect("empty fprof trace is valid"))
    }
}
