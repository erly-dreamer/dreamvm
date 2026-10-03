//! Microstate accounting (msacc): per-scheduler thread-state timing.
//!
//! OTP's microstate accounting tracks, per VM thread, how long the thread
//! spends in each of a small set of *states* (`emulator`, `gc`, `sleep`, ...).
//! It is disabled by default (zero cost), enabled with
//! `erlang:system_flag(microstate_accounting, true)`, reset with `reset`, and
//! read back with `erlang:statistics(microstate_accounting)`, which returns a
//! list of one map per thread:
//!
//! ```erlang
//! [#{type => scheduler, id => 1, counters => #{emulator => Ns, gc => Ns, ...}}, ...]
//! ```
//!
//! # The subset DREAM accounts
//!
//! DREAM emits one record for every total normal scheduler, including an
//! offline scheduler under `+S N:M`. OTP additionally reports its dirty,
//! async, auxiliary, and poll threads. DREAM has no equivalent scheduler
//! classes to measure, so it does not fabricate records for them. A pinned
//! OTP probe with `+S 4:2 +SDcpu 2 +SDio 3` reports four `scheduler` records
//! among twelve VM-thread records, confirming that the normal span follows the
//! fixed total rather than the online count.
//!
//! OTP's default (non-extended) build defines 7 states:
//! `aux`, `check_io`, `emulator`, `gc`, `other`, `port`, `sleep`. DREAM's
//! scheduler run-loop maps cleanly onto a subset of these; the rest have no
//! DREAM analogue and are omitted rather than fabricated as bogus zero
//! counters (a fake `check_io => 0` would misrepresent a poll thread DREAM
//! does not run). The stock `msacc` library consumes the `counters` map
//! dynamically (`maps:fold` and `maps:map` over whatever keys are present),
//! so omitting states is consumed correctly: percentages are computed over
//! the present keys.
//!
//! DREAM accounts these five, measured at the scheduler slot boundary:
//!
//! - [`MsaccState::Emulator`] - time running BEAM code in the dispatch slot
//!   (the `Dispatcher::run` span, already wall-clocked as `slot_elapsed`).
//! - [`MsaccState::Gc`] - time in a GC sweep (`gc_minor`/`gc_major`, the
//!   `gc_elapsed` span).
//! - [`MsaccState::Aux`] - time in the per-slot scheduler drains (timers,
//!   signal wakeups, async-io delivery, dist inbox, host ops, cross-scheduler
//!   inbox): the scheduler's auxiliary bookkeeping around the dispatch.
//! - [`MsaccState::Sleep`] - time parked idle (`park_until_next_timer` /
//!   `park_for_io`): the scheduler waiting for work.
//! - [`MsaccState::Other`] - catch-all for the remaining `run_one` overhead
//!   not attributed to the four states above.
//!
//! Omitted (no faithful DREAM source):
//!
//! - `check_io` -- OTP times its dedicated pollset/`check_io` thread; DREAM has
//!   no separate poll thread (I/O readiness is folded into the `aux` drains and
//!   the `sleep` park). Reporting a counter would lie about a thread DREAM does
//!   not run.
//! - `port` -- OTP times its dedicated port/async threads; DREAM's port surface
//!   runs inline in the dispatch slot (no port-scheduler thread), so port work
//!   already lands in `emulator`/`aux`. A separate `port` counter would
//!   double-count or fabricate.
//!
//! When DREAM grows a dedicated pollset thread or a port-scheduler thread,
//! those states become faithfully measurable and join the set; until then they
//! are principled omissions, not deferrals.
//!
//! # Unit
//!
//! Counters are **nanoseconds**. DREAM advertises
//! `erts_internal:perf_counter_unit() == 1_000_000_000` (nanoseconds per
//! second -- `erts_internal.rs`), so the stock `msacc:stats/2` normalization
//! (`Val / perf_counter_unit` -> seconds) reads DREAM's nanosecond counters
//! correctly. This keeps the value self-consistent with the perf-counter unit
//! DREAM already reports rather than fabricating an OTP-internal tick scale.

use crate::vm_registries::current_or_fallback;

/// The msacc states DREAM faithfully accounts. The discriminant order matches
/// OTP's alphabetical state-atom ordering for the subset DREAM ships
/// (`aux` < `emulator` < `gc` < `other` < `sleep`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsaccState {
    /// Per-slot scheduler drains (timers, wakeups, async-io, dist/host/cross-
    /// scheduler inbox): the scheduler's auxiliary bookkeeping.
    Aux,
    /// Running BEAM code in the dispatch slot.
    Emulator,
    /// In a GC sweep.
    Gc,
    /// Run-loop overhead not attributed to a named state.
    Other,
    /// Parked idle, waiting for work.
    Sleep,
}

impl MsaccState {
    /// The OTP state-atom name (`erl_msacc.h::erts_msacc_states`).
    pub fn atom_name(self) -> &'static str {
        match self {
            MsaccState::Aux => "aux",
            MsaccState::Emulator => "emulator",
            MsaccState::Gc => "gc",
            MsaccState::Other => "other",
            MsaccState::Sleep => "sleep",
        }
    }

    /// All accounted states, in the canonical (alphabetical) atom order OTP
    /// uses when building the counters map.
    pub const ALL: [MsaccState; 5] = [
        MsaccState::Aux,
        MsaccState::Emulator,
        MsaccState::Gc,
        MsaccState::Other,
        MsaccState::Sleep,
    ];
}

/// Per-scheduler microstate counters: accumulated nanoseconds per state.
///
/// One of these lives per scheduler-id in the shared
/// [`crate::vm_registries::VmRegistries::msacc_counters`] map. A scheduler
/// flushes its slot-state accumulator into its entry at slot end (only while
/// msacc is enabled); `statistics(microstate_accounting)` reads them to build
/// the result list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MsaccCounters {
    // The current home phase is retained even while accumulation is disabled.
    live_span: Option<LiveSpan>,
    /// Nanoseconds in the `aux` state (per-slot drains).
    pub aux_ns: u64,
    /// Nanoseconds in the `emulator` state (BEAM dispatch).
    pub emulator_ns: u64,
    /// Nanoseconds in the `gc` state (GC sweeps).
    pub gc_ns: u64,
    /// Nanoseconds in the `other` state (unattributed run-loop overhead).
    pub other_ns: u64,
    /// Nanoseconds in the `sleep` state (idle park).
    pub sleep_ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveSpan {
    state: MsaccState,
    start: std::time::Instant,
}

impl MsaccCounters {
    fn settle_live_span(&mut self, now: std::time::Instant, enabled: bool) {
        if let Some(span) = self.live_span {
            if enabled {
                self.add(
                    span.state,
                    u64::try_from(now.saturating_duration_since(span.start).as_nanos())
                        .unwrap_or(u64::MAX),
                );
            }
            self.live_span = Some(LiveSpan { start: now, ..span });
        }
    }

    /// Add `ns` to the counter for `state`.
    #[inline]
    fn add(&mut self, state: MsaccState, ns: u64) {
        let slot = match state {
            MsaccState::Aux => &mut self.aux_ns,
            MsaccState::Emulator => &mut self.emulator_ns,
            MsaccState::Gc => &mut self.gc_ns,
            MsaccState::Other => &mut self.other_ns,
            MsaccState::Sleep => &mut self.sleep_ns,
        };
        *slot = slot.saturating_add(ns);
    }

    /// The accumulated nanoseconds for `state`.
    fn get(&self, state: MsaccState) -> u64 {
        match state {
            MsaccState::Aux => self.aux_ns,
            MsaccState::Emulator => self.emulator_ns,
            MsaccState::Gc => self.gc_ns,
            MsaccState::Other => self.other_ns,
            MsaccState::Sleep => self.sleep_ns,
        }
    }

    /// Fold another accumulator's counters into this one (used to merge a
    /// scheduler's per-slot accumulator into its registry entry).
    pub fn merge(&mut self, other: &MsaccCounters) {
        for state in MsaccState::ALL {
            self.add(state, other.get(state));
        }
    }
}

/// A scheduler-thread-local accumulator that buckets per-slot state spans
/// before they are flushed into the shared registry.
///
/// The scheduler holds one of these per thread. It records nanoseconds into
/// the bucket for each state as the slot phases run, then [`flush`] folds the
/// whole accumulator into the scheduler's registry entry at slot end -- one
/// lock acquisition per slot, and only when msacc is enabled. Keeping the
/// per-phase adds thread-local (no atomics, no lock) keeps the enabled path
/// cheap and the disabled path free (the scheduler never calls into here when
/// the enable flag is clear).
///
/// [`flush`]: SlotAccumulator::flush_into
#[derive(Debug, Clone, Copy, Default)]
pub struct SlotAccumulator {
    counters: MsaccCounters,
    epoch: u64,
}

impl SlotAccumulator {
    /// A fresh zeroed accumulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Discard a pending cycle from an earlier enable, disable, or reset.
    /// Returns whether the cycle epoch changed.
    ///
    /// # Panics
    ///
    /// Panics if the VM microstate counter lock is poisoned.
    pub fn synchronize_epoch(&mut self, vm: &crate::vm_registries::VmRegistries) -> bool {
        if self.epoch == vm.msacc_epoch.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let _counters = vm.msacc_counters.lock().expect("msacc_counters poisoned");
        let epoch = vm.msacc_epoch.load(std::sync::atomic::Ordering::Relaxed);
        if self.epoch == epoch {
            return false;
        }
        self.counters = MsaccCounters::default();
        self.epoch = epoch;
        true
    }

    /// Record `ns` nanoseconds spent in `state` this slot.
    #[inline]
    pub fn record(&mut self, state: MsaccState, ns: u64) {
        self.counters.add(state, ns);
    }

    /// Whether anything was recorded (skip the flush + lock when a slot
    /// recorded nothing -- e.g. a drained slot that only parked is handled by
    /// recording `sleep` directly, so a genuinely empty accumulator means no
    /// work to publish).
    fn is_empty(&self) -> bool {
        self.counters == MsaccCounters::default()
    }

    /// Fold this accumulator into scheduler `sched_id`'s entry in `vm`, then
    /// reset it for the next slot. No-op (no lock) when nothing was recorded.
    ///
    /// Takes the registry explicitly (rather than via the slot thread-local)
    /// because the scheduler flushes at the run-loop boundary -- *outside* the
    /// per-slot `set_current_vm` window -- so it must reach its own
    /// `Arc<VmRegistries>` directly (the same way the scheduler reads
    /// `wall_time_enabled`). See `Scheduler::run_one`.
    ///
    /// # Panics
    ///
    /// Panics if `vm.msacc_counters`'s `Mutex` is poisoned, i.e. a prior
    /// holder of the lock panicked while holding it.
    pub fn flush_into(&mut self, vm: &crate::vm_registries::VmRegistries, sched_id: u32) {
        if self.is_empty() {
            return;
        }
        {
            let mut map = vm.msacc_counters.lock().expect("msacc_counters poisoned");
            // The same lock serializes reset and publication. A sibling reset
            // cannot be followed by a stale local cycle resurrecting its data.
            if self.epoch == vm.msacc_epoch.load(std::sync::atomic::Ordering::Relaxed)
                && vm.msacc_enabled.load(std::sync::atomic::Ordering::Relaxed)
            {
                map.entry(sched_id).or_default().merge(&self.counters);
            }
        }
        self.counters = MsaccCounters::default();
    }

    /// Attribute `total_ns` (the whole slot-cycle wall span) by charging the
    /// unaccounted remainder to [`MsaccState::Other`], then flush into
    /// scheduler `sched_id`'s registry entry and reset.
    ///
    /// `aux` / `emulator` / `gc` / `sleep` were recorded during the cycle via
    /// [`record`]; `other = total - (aux + emulator + gc + sleep)` captures the
    /// run-loop bookkeeping not attributed to a named state (post-slot exit
    /// cascades, spawn-intent drains, the wedge scan, ...). The remainder is
    /// saturating so clock jitter never produces a negative charge.
    ///
    /// [`record`]: SlotAccumulator::record
    pub fn flush_cycle(
        &mut self,
        vm: &crate::vm_registries::VmRegistries,
        sched_id: u32,
        total_ns: u64,
    ) {
        let named = self
            .counters
            .aux_ns
            .saturating_add(self.counters.emulator_ns)
            .saturating_add(self.counters.gc_ns)
            .saturating_add(self.counters.sleep_ns);
        let other = total_ns.saturating_sub(named);
        if other > 0 {
            self.counters.add(MsaccState::Other, other);
        }
        self.flush_into(vm, sched_id);
    }
}

/// Publish a normal home's current phase under the sole counter lock.
///
/// Call at every actual phase boundary, including while disabled. `None`
/// closes the home span when it leaves scheduler execution. Existing deferred
/// accumulator publication must not be used for a home joined to this API.
///
/// # Panics
///
/// Panics if the VM microstate counter lock is poisoned.
pub fn transition_home_phase(
    vm: &crate::vm_registries::VmRegistries,
    sched_id: u32,
    state: Option<MsaccState>,
) {
    let mut counters = vm.msacc_counters.lock().expect("msacc_counters poisoned");
    let now = std::time::Instant::now();
    let enabled = vm.msacc_enabled.load(std::sync::atomic::Ordering::Relaxed);
    let home = counters.entry(sched_id).or_default();
    home.settle_live_span(now, enabled);
    home.live_span = state.map(|state| LiveSpan { state, start: now });
}

/// Settle all live normal-home prefixes before gathering under the same lock.
///
/// The selected reader must call this before copying counter records. It does
/// not enable, disable, or reset accounting.
///
/// # Panics
///
/// Panics if the VM microstate counter lock is poisoned.
pub fn settle_live_home_prefixes(vm: &crate::vm_registries::VmRegistries) {
    let mut counters = vm.msacc_counters.lock().expect("msacc_counters poisoned");
    let now = std::time::Instant::now();
    let enabled = vm.msacc_enabled.load(std::sync::atomic::Ordering::Relaxed);
    for home in counters.values_mut() {
        home.settle_live_span(now, enabled);
    }
}

/// Set the msacc enable flag, returning the prior state as a boolean.
///
/// `Some(true)` enables, `Some(false)` disables, `None` (the `reset` value)
/// leaves the enable flag unchanged. Reset clears accumulated counters.
/// Enabling retains prior counters, and repeated enable or disable is a no-op
/// (OTP `erl_msacc.c`: managed-thread transitions and reset requests).
///
/// Returns the prior enabled state (OTP's `system_flag` returns the previous
/// boolean for both enable and disable; `reset` returns the current state).
///
/// OTP source: `bif.c::system_flag_2` `am_microstate_accounting` ->
/// `erts_msacc_set_status` / `reset_msacc`.
pub fn set_enabled(new_state: Option<bool>) -> bool {
    set_enabled_on(&current_or_fallback(), new_state)
}

/// Change microstate accounting for the explicitly owning VM.
pub fn set_enabled_on(vm: &crate::vm_registries::VmRegistries, new_state: Option<bool>) -> bool {
    use std::sync::atomic::Ordering;
    let mut counters = vm.msacc_counters.lock().expect("msacc_counters poisoned");
    let prev = vm.msacc_enabled.load(Ordering::Relaxed);
    let changes = new_state.is_none() || new_state.is_some_and(|enable| enable != prev);
    if changes {
        let now = std::time::Instant::now();
        for home in counters.values_mut() {
            home.settle_live_span(now, prev);
        }
    }
    match new_state {
        Some(enable) if enable != prev => {
            vm.msacc_enabled.store(enable, Ordering::Relaxed);
            vm.msacc_epoch.fetch_add(1, Ordering::Relaxed);
        }
        None => {
            counters.retain(|_, home| {
                let live_span = home.live_span;
                *home = MsaccCounters {
                    live_span,
                    ..MsaccCounters::default()
                };
                live_span.is_some()
            });
            vm.msacc_epoch.fetch_add(1, Ordering::Relaxed);
        }
        Some(_) => {}
    }
    prev
}

/// Whether msacc is enabled, read via the slot thread-local (the BIF-side
/// callers run inside a `set_current_vm` window). A single `Relaxed` load.
pub fn is_enabled() -> bool {
    use std::sync::atomic::Ordering;
    current_or_fallback().msacc_enabled.load(Ordering::Relaxed)
}

/// Whether msacc is enabled on `vm` (the scheduler slot loop's hot-path gate).
///
/// The scheduler reads its own `Arc<VmRegistries>` directly because the
/// run-loop boundary is outside the per-slot `set_current_vm` window. A single
/// `Relaxed` load -- the disabled default's only msacc cost.
pub fn is_enabled_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    use std::sync::atomic::Ordering;
    vm.msacc_enabled.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_rejects_pending_sibling_cycles_and_reenable_retains_counters() {
        let vm = crate::vm_registries::VmRegistries::new();
        assert!(!set_enabled_on(&vm, Some(true)));
        let mut caller = SlotAccumulator::new();
        let mut sibling = SlotAccumulator::new();
        assert!(caller.synchronize_epoch(&vm));
        assert!(sibling.synchronize_epoch(&vm));
        caller.record(MsaccState::Emulator, 17);
        caller.flush_into(&vm, 1);
        sibling.record(MsaccState::Gc, 23);
        assert!(set_enabled_on(&vm, Some(true)));
        assert!(!caller.synchronize_epoch(&vm), "double enable is a no-op");
        assert!(set_enabled_on(&vm, None));
        sibling.flush_into(&vm, 2);
        assert!(vm.msacc_counters.lock().unwrap().is_empty());
        assert!(caller.synchronize_epoch(&vm));
        caller.record(MsaccState::Emulator, 31);
        caller.flush_into(&vm, 1);
        assert!(set_enabled_on(&vm, Some(false)));
        assert!(!set_enabled_on(&vm, Some(true)));
        assert_eq!(vm.msacc_counters.lock().unwrap()[&1].emulator_ns, 31);
        assert!(caller.synchronize_epoch(&vm));
        caller.record(MsaccState::Emulator, 7);
        caller.flush_into(&vm, 1);
        assert_eq!(vm.msacc_counters.lock().unwrap()[&1].emulator_ns, 38);
    }
}
