//! Microstate accounting (msacc): per-scheduler thread-state timing.
//!
//! OTP's microstate accounting tracks, per VM thread, how long the thread
//! spends in each of a small set of *states* (`emulator`, `gc`, `sleep`, ...).
//! It is disabled by default, enabled with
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
/// publishes its current phase here even while disabled. Boundaries and
/// statistics settle the active prefix only while accumulation is enabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MsaccCounters {
    // The current home phase is retained even while accumulation is disabled.
    live_span: Option<LiveSpan>,
    wall_active_ns: u64,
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
    // Disabled accounting needs the actual phase, but no clock sample. Either
    // enable writer establishes a start under the same counter lock.
    start: Option<std::time::Instant>,
}

impl MsaccCounters {
    fn settle_live_span(&mut self, now: std::time::Instant, enabled: bool, wall_enabled: bool) {
        if let Some(span) = self.live_span {
            let ns = span.start.map_or(0, |start| {
                u64::try_from(now.saturating_duration_since(start).as_nanos()).unwrap_or(u64::MAX)
            });
            if wall_enabled && span.state != MsaccState::Sleep {
                self.wall_active_ns = self.wall_active_ns.saturating_add(ns);
            }
            if enabled {
                self.add(span.state, ns);
            }
            self.live_span = Some(LiveSpan {
                start: Some(now),
                ..span
            });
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
}

#[derive(Clone)]
struct HomePhase {
    vm: std::sync::Arc<crate::vm_registries::VmRegistries>,
    id: u32,
    state: MsaccState,
    scope_id: u64,
}

std::thread_local! {
    static NEXT_HOME_SCOPE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static CURRENT_HOME_PHASE: std::cell::RefCell<Option<HomePhase>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn current_home_for(domain: &dreamvm_term::VmIdentityDomain) -> Option<usize> {
    CURRENT_HOME_PHASE.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|home| home.vm.belongs_to_vm(domain))
            .map(|home| home.id as usize)
    })
}

/// A thread-bound normal-home phase, restored across nested VM entry and unwind.
///
/// Every phase is published while disabled as well, so a sibling enable starts
/// at the actual transition instead of losing the remainder of an open span.
/// The thread's slot owns the home; the scope names it by scope identity.
pub struct HomePhaseScope {
    scope_id: u64,
    previous: Option<HomePhase>,
    reentrant_previous: Option<(u64, MsaccState)>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl HomePhaseScope {
    /// Open the actual normal-home phase and pause an enclosing VM invocation.
    ///
    /// # Panics
    ///
    /// Panics if a microstate owner lock is poisoned.
    pub fn enter(
        vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
        id: u32,
        state: MsaccState,
    ) -> Self {
        let scope_id = NEXT_HOME_SCOPE.with(|next| {
            let id = next
                .get()
                .checked_add(1)
                .expect("normal-home scope identity exhausted");
            next.set(id);
            id
        });
        let reentrant_previous = CURRENT_HOME_PHASE.with(|slot| {
            let mut slot = slot.borrow_mut();
            let current = slot.as_mut()?;
            if std::sync::Arc::ptr_eq(&current.vm, vm) && current.id == id {
                let outer_scope_id = current.scope_id;
                let outer_state = current.state;
                current.scope_id = scope_id;
                if outer_state != state {
                    transition_home_phase(&current.vm, id, Some(state));
                    current.state = state;
                }
                Some((outer_scope_id, outer_state))
            } else {
                None
            }
        });
        if reentrant_previous.is_some() {
            return Self {
                scope_id,
                previous: None,
                reentrant_previous,
                _thread: std::marker::PhantomData,
            };
        }
        let previous = CURRENT_HOME_PHASE.with(|slot| slot.borrow_mut().take());
        if let Some(previous) = &previous {
            transition_home_phase(&previous.vm, previous.id, None);
        }
        transition_home_phase(vm, id, Some(state));
        CURRENT_HOME_PHASE.with(|slot| {
            *slot.borrow_mut() = Some(HomePhase {
                vm: std::sync::Arc::clone(vm),
                id,
                state,
                scope_id,
            });
        });
        Self {
            scope_id,
            previous,
            reentrant_previous: None,
            _thread: std::marker::PhantomData,
        }
    }

    /// Move the active normal home in thread-local storage to its next phase.
    ///
    /// A move to the phase already held changes nothing, so it publishes
    /// nothing.
    ///
    /// # Panics
    ///
    /// Panics on a poisoned owner lock or when no active home phase is installed.
    #[inline]
    pub fn set_current_phase(state: MsaccState) {
        CURRENT_HOME_PHASE.with(|slot| {
            let mut slot = slot.borrow_mut();
            let current = slot.as_mut().expect("an active home phase");
            if current.state == state {
                return;
            }
            transition_home_phase(&current.vm, current.id, Some(state));
            current.state = state;
        });
    }

    /// Move this executing home to its next actual phase.
    ///
    /// A move to the phase already held changes nothing, so it publishes
    /// nothing.
    ///
    /// # Panics
    ///
    /// Panics on a poisoned owner lock or a non-current scope.
    #[inline]
    pub fn set_phase(&self, state: MsaccState) {
        CURRENT_HOME_PHASE.with(|slot| {
            let mut slot = slot.borrow_mut();
            let current = slot.as_mut().expect("an active home phase");
            assert!(
                current.scope_id == self.scope_id,
                "only the current normal home changes phase"
            );
            if current.state == state {
                return;
            }
            transition_home_phase(&current.vm, current.id, Some(state));
            current.state = state;
        });
    }
}

impl Drop for HomePhaseScope {
    fn drop(&mut self) {
        if let Some((outer_scope_id, outer_state)) = self.reentrant_previous {
            CURRENT_HOME_PHASE.with(|slot| {
                let mut slot = slot.borrow_mut();
                let current = slot.as_mut().expect("an active home phase");
                assert_eq!(
                    current.scope_id, self.scope_id,
                    "normal-home scopes retire in invocation order"
                );
                if current.state != outer_state {
                    transition_home_phase(&current.vm, current.id, Some(outer_state));
                    current.state = outer_state;
                }
                current.scope_id = outer_scope_id;
            });
            return;
        }
        let home = CURRENT_HOME_PHASE.with(|slot| slot.borrow_mut().take());
        let home = home.expect("an active home phase");
        assert_eq!(
            home.scope_id, self.scope_id,
            "normal-home scopes retire in invocation order"
        );
        transition_home_phase(&home.vm, home.id, None);
        if let Some(previous) = &self.previous {
            transition_home_phase(&previous.vm, previous.id, Some(previous.state));
        }
        CURRENT_HOME_PHASE.with(|slot| *slot.borrow_mut() = self.previous.take());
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
#[inline]
pub fn transition_home_phase(
    vm: &crate::vm_registries::VmRegistries,
    sched_id: u32,
    state: Option<MsaccState>,
) {
    use std::sync::atomic::Ordering;
    // The cell is published first, then the active flag is read (both
    // sequentially consistent). An enabler stores the flag and then reads the
    // cells under the counter lock, so either it sees this phase or this
    // transition sees the flag and takes the locked path below.
    if let Some(cell) = vm.msacc_phases.get(sched_id as usize) {
        cell.0.store(encode_phase(state), Ordering::SeqCst);
        if !vm.msacc_active.load(Ordering::SeqCst) {
            return;
        }
    }
    transition_home_phase_accounted(vm, sched_id, state);
}

/// Cache-line-isolated lock-free phase cell for one normal scheduler home.
///
/// Aligning each cell to 128 bytes (two x86-64 / Zen 5 cache lines, avoiding
/// adjacent-line hardware prefetcher false sharing) ensures `SeqCst` phase
/// transitions across sibling schedulers never contend on a shared cache line.
#[repr(align(128))]
#[derive(Debug, Default)]
pub struct CacheAlignedPhaseCell(pub std::sync::atomic::AtomicU8);

impl CacheAlignedPhaseCell {
    /// Construct a cleared phase cell.
    #[must_use]
    pub const fn new(initial: u8) -> Self {
        Self(std::sync::atomic::AtomicU8::new(initial))
    }
}

#[inline(never)]
fn transition_home_phase_accounted(
    vm: &crate::vm_registries::VmRegistries,
    sched_id: u32,
    state: Option<MsaccState>,
) {
    use std::sync::atomic::Ordering;
    let mut counters = vm.msacc_counters.lock().expect("msacc_counters poisoned");
    let enabled = vm.msacc_enabled.load(Ordering::Relaxed);
    let wall_enabled = vm.wall_time_enabled.load(Ordering::Relaxed);
    let home = counters.entry(sched_id).or_default();
    let start = if enabled || wall_enabled {
        let now = std::time::Instant::now();
        home.settle_live_span(now, enabled, wall_enabled);
        Some(now)
    } else {
        // Retain the sole published phase authority for sibling enables and
        // nested-home restoration without sampling an unused clock.
        None
    };
    home.live_span = state.map(|state| LiveSpan { state, start });
}

/// Normal homes whose phase has a lock-free cell. A higher identity is always
/// published under the counter lock.
pub const MAX_PHASE_HOMES: usize = 1024;

#[inline]
const fn encode_phase(state: Option<MsaccState>) -> u8 {
    match state {
        None => 0,
        Some(MsaccState::Aux) => 1,
        Some(MsaccState::Emulator) => 2,
        Some(MsaccState::Gc) => 3,
        Some(MsaccState::Other) => 4,
        Some(MsaccState::Sleep) => 5,
    }
}

const _: () = {
    let mut i = 0;
    while i < MsaccState::ALL.len() {
        assert!(encode_phase(Some(MsaccState::ALL[i])) as usize == i + 1);
        i += 1;
    }
};

fn decode_phase(code: u8) -> Option<MsaccState> {
    usize::from(code)
        .checked_sub(1)
        .map(|index| MsaccState::ALL[index])
}

/// Start every cell-published phase as a live span at `now`.
///
/// Called under the counter lock by the writer that turns accounting from off
/// to on, after it has stored the active flag. Spans left by an earlier
/// accounting period are replaced: while it was off the cells were the only
/// phase authority.
fn seed_live_spans(
    vm: &crate::vm_registries::VmRegistries,
    counters: &mut std::collections::HashMap<u32, MsaccCounters>,
    now: std::time::Instant,
) {
    use std::sync::atomic::Ordering;
    for (id, cell) in vm.msacc_phases.iter().enumerate() {
        let state = decode_phase(cell.0.load(Ordering::SeqCst));
        let id = u32::try_from(id).expect("phase home identity fits u32");
        match (state, counters.get_mut(&id)) {
            (Some(state), _) => {
                counters.entry(id).or_default().live_span = Some(LiveSpan {
                    state,
                    start: Some(now),
                });
            }
            (None, Some(home)) => home.live_span = None,
            (None, None) => {}
        }
    }
}

/// Settle all live normal-home prefixes before gathering under the same lock.
///
/// The selected reader must call this before copying counter records. It does
/// not enable, disable, or reset accounting. The returned guard keeps the
/// snapshot and transitions serialized until the reader has copied its rows.
///
/// # Panics
///
/// Panics if the VM microstate counter lock is poisoned.
pub fn settle_live_home_prefixes(
    vm: &crate::vm_registries::VmRegistries,
) -> std::sync::MutexGuard<'_, std::collections::HashMap<u32, MsaccCounters>> {
    let mut counters = vm.msacc_counters.lock().expect("msacc_counters poisoned");
    let now = std::time::Instant::now();
    let enabled = vm.msacc_enabled.load(std::sync::atomic::Ordering::Relaxed);
    let wall_enabled = vm
        .wall_time_enabled
        .load(std::sync::atomic::Ordering::Relaxed);
    for home in counters.values_mut() {
        home.settle_live_span(now, enabled, wall_enabled);
    }
    counters
}

/// Change normal-home wall accounting at the exact shared phase boundary.
///
/// The selected caller must publish its prior result before calling this
/// writer. Enabling resets only wall counters; microstate counters and actual
/// phases remain intact. Disabling settles and freezes the active prefixes.
///
/// # Panics
///
/// Panics if an accounting owner lock is poisoned.
pub fn set_wall_time_enabled(vm: &crate::vm_registries::VmRegistries, enable: bool) -> bool {
    use std::sync::atomic::Ordering;
    let mut homes = vm.msacc_counters.lock().expect("msacc_counters poisoned");
    let previous = vm.wall_time_enabled.load(Ordering::Relaxed);
    if previous == enable {
        return previous;
    }
    vm.runtime_metrics.set_dirty_wall_time(enable, |now| {
        let msacc_enabled = vm.msacc_enabled.load(Ordering::Relaxed);
        let was_active = msacc_enabled || previous;
        if was_active {
            for home in homes.values_mut() {
                home.settle_live_span(now, msacc_enabled, previous);
            }
        }
        if enable {
            for home in homes.values_mut() {
                home.wall_active_ns = 0;
            }
            *vm.sched_wall_enabled_at
                .lock()
                .expect("wall epoch poisoned") = Some(now);
        }
        vm.wall_time_enabled.store(enable, Ordering::Relaxed);
        let active = msacc_enabled || enable;
        vm.msacc_active.store(active, Ordering::SeqCst);
        if active && !was_active {
            seed_live_spans(vm, &mut homes, now);
        }
    });
    previous
}

// Stable scheduler identity, active microseconds, and total microseconds.
type SchedulerWallTimeRows = Vec<(u32, u64, u64)>;

/// Settle and copy the actual normal-home wall clocks, including offline homes.
///
/// This is a component snapshot, not the complete BEAM result: dirty scheduler
/// records must come from their own actual execution seats before publication.
///
/// # Errors
///
/// Returns allocation failure before constructing snapshot rows.
///
/// # Panics
///
/// Panics if an accounting owner lock is poisoned or a scheduler ID exceeds u32.
pub fn normal_wall_time_snapshot(
    vm: &crate::vm_registries::VmRegistries,
) -> Result<Option<SchedulerWallTimeRows>, std::collections::TryReserveError> {
    wall_time_snapshot_inner(vm, None)
}

/// Gather the actual configured normal and dirty execution-seat clocks.
///
/// # Errors
///
/// Returns allocation failure without publishing partial rows.
///
/// # Panics
///
/// Panics if the configured fixed seat composition changes after admission.
pub fn wall_time_snapshot(
    vm: &crate::vm_registries::VmRegistries,
    include_io: bool,
) -> Result<Option<SchedulerWallTimeRows>, std::collections::TryReserveError> {
    let _setter = vm.system_flags.lock_selected_setter();
    if !vm
        .wall_time_enabled
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Ok(None);
    }
    vm.runtime_metrics.prepare_dirty_seats(
        vm.dirty_cpu_schedulers
            .load(std::sync::atomic::Ordering::Relaxed),
        vm.dirty_cpu_schedulers_online
            .load(std::sync::atomic::Ordering::Relaxed),
        vm.dirty_io_schedulers
            .load(std::sync::atomic::Ordering::Relaxed),
    )?;
    wall_time_snapshot_inner(vm, Some(include_io))
}

fn wall_time_snapshot_inner(
    vm: &crate::vm_registries::VmRegistries,
    include_io: Option<bool>,
) -> Result<Option<SchedulerWallTimeRows>, std::collections::TryReserveError> {
    use std::sync::atomic::Ordering;
    let mut homes = vm.msacc_counters.lock().expect("msacc_counters poisoned");
    if !vm.wall_time_enabled.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let mut normal_rows = |now: std::time::Instant| {
        let epoch = vm
            .sched_wall_enabled_at
            .lock()
            .expect("wall epoch poisoned");
        let elapsed =
            now.saturating_duration_since(epoch.expect("enabled wall accounting has its epoch"));
        let total = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let msacc_enabled = vm.msacc_enabled.load(Ordering::Relaxed);
        for home in homes.values_mut() {
            home.settle_live_span(now, msacc_enabled, true);
        }
        let count = vm.total_schedulers.load(Ordering::Relaxed);
        let mut rows = Vec::new();
        rows.try_reserve_exact(count)?;
        for id in 1..=count {
            let id = u32::try_from(id).expect("configured scheduler identity fits u32");
            let active = homes.get(&id).map_or(0, |home| home.wall_active_ns / 1_000);
            rows.push((id, active, total));
        }
        Ok(rows)
    };
    let rows = match include_io {
        Some(include_io) => vm
            .runtime_metrics
            .dirty_wall_time_snapshot(include_io, normal_rows)?,
        None => normal_rows(std::time::Instant::now())?,
    };
    Ok(Some(rows))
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
///
/// # Panics
///
/// Panics if the accounting owner lock is poisoned.
pub fn set_enabled_on(vm: &crate::vm_registries::VmRegistries, new_state: Option<bool>) -> bool {
    use std::sync::atomic::Ordering;
    let mut counters = vm.msacc_counters.lock().expect("msacc_counters poisoned");
    let prev = vm.msacc_enabled.load(Ordering::Relaxed);
    let changes = new_state.is_none() || new_state.is_some_and(|enable| enable != prev);
    let wall = vm.wall_time_enabled.load(Ordering::Relaxed);
    let was_active = prev || wall;
    let now = std::time::Instant::now();
    if changes && was_active {
        for home in counters.values_mut() {
            home.settle_live_span(now, prev, wall);
        }
    }
    match new_state {
        Some(enable) if enable != prev => {
            vm.msacc_enabled.store(enable, Ordering::Relaxed);
            let active = enable || wall;
            vm.msacc_active.store(active, Ordering::SeqCst);
            if active && !was_active {
                seed_live_spans(vm, &mut counters, now);
            }
        }
        None => {
            counters.retain(|_, home| {
                let live_span = home.live_span;
                let wall_active_ns = home.wall_active_ns;
                *home = MsaccCounters {
                    live_span,
                    wall_active_ns,
                    ..MsaccCounters::default()
                };
                live_span.is_some() || wall_active_ns != 0
            });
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
/// `Relaxed` load. Phase publication remains active while accumulation is off.
pub fn is_enabled_on(vm: &crate::vm_registries::VmRegistries) -> bool {
    use std::sync::atomic::Ordering;
    vm.msacc_enabled.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The actual phase of a home, from whichever authority holds it.
    fn phase_of(vm: &crate::vm_registries::VmRegistries, id: u32) -> Option<MsaccState> {
        if vm.msacc_active.load(std::sync::atomic::Ordering::SeqCst) {
            vm.msacc_counters
                .lock()
                .unwrap()
                .get(&id)
                .and_then(|home| home.live_span.map(|span| span.state))
        } else {
            decode_phase(
                vm.msacc_phases[id as usize]
                    .0
                    .load(std::sync::atomic::Ordering::SeqCst),
            )
        }
    }

    #[test]
    fn enabling_mid_run_starts_every_published_phase_at_the_enable() {
        let vm = crate::vm_registries::VmRegistries::new().expect("qualified test VM clock");
        transition_home_phase(&vm, 1, Some(MsaccState::Emulator));
        transition_home_phase(&vm, 2, Some(MsaccState::Sleep));
        transition_home_phase(&vm, 3, Some(MsaccState::Gc));
        transition_home_phase(&vm, 3, None);
        // Nothing accrued while off, and the cells know every home.
        assert!(vm.msacc_counters.lock().unwrap().is_empty());
        assert!(!set_enabled_on(&vm, Some(true)));
        {
            let counters = vm.msacc_counters.lock().unwrap();
            assert_eq!(counters[&1].live_span.unwrap().state, MsaccState::Emulator);
            assert_eq!(counters[&2].live_span.unwrap().state, MsaccState::Sleep);
            assert!(counters.get(&3).is_none_or(|home| home.live_span.is_none()));
            assert_eq!(counters[&1].emulator_ns, 0);
            assert!(counters[&1].live_span.unwrap().start.is_some());
        }
        // A transition while on settles the span it closes into its state.
        std::thread::sleep(std::time::Duration::from_millis(2));
        transition_home_phase(&vm, 1, Some(MsaccState::Gc));
        assert!(vm.msacc_counters.lock().unwrap()[&1].emulator_ns > 0);
        // Disabling and transitioning again keeps the cell exact for the next
        // enable, even though the counter map now holds a stale span.
        assert!(set_enabled_on(&vm, Some(false)));
        transition_home_phase(&vm, 1, Some(MsaccState::Aux));
        assert_eq!(phase_of(&vm, 1), Some(MsaccState::Aux));
        assert!(!set_enabled_on(&vm, Some(true)));
        assert_eq!(
            vm.msacc_counters.lock().unwrap()[&1]
                .live_span
                .unwrap()
                .state,
            MsaccState::Aux
        );
    }

    #[test]
    fn concurrent_transitions_and_enable_never_lose_the_final_phase() {
        for _ in 0..200 {
            let vm = std::sync::Arc::new(
                crate::vm_registries::VmRegistries::new().expect("qualified test VM clock"),
            );
            let worker = {
                let vm = std::sync::Arc::clone(&vm);
                std::thread::spawn(move || {
                    for index in 0..64 {
                        let state = MsaccState::ALL[index % MsaccState::ALL.len()];
                        transition_home_phase(&vm, 1, Some(state));
                    }
                    transition_home_phase(&vm, 1, Some(MsaccState::Gc));
                })
            };
            set_enabled_on(&vm, Some(true));
            worker.join().unwrap();
            assert_eq!(phase_of(&vm, 1), Some(MsaccState::Gc));
            set_enabled_on(&vm, Some(false));
            assert_eq!(phase_of(&vm, 1), Some(MsaccState::Gc));
        }
    }

    #[test]
    fn disabled_phases_start_clocks_at_each_accounting_enable() {
        let vm = crate::vm_registries::VmRegistries::new().expect("qualified test VM clock");
        transition_home_phase(&vm, 1, Some(MsaccState::Emulator));
        transition_home_phase(&vm, 1, Some(MsaccState::Gc));
        assert_eq!(phase_of(&vm, 1), Some(MsaccState::Gc));
        assert!(
            vm.msacc_counters.lock().unwrap().is_empty(),
            "a disabled transition publishes only its lock-free cell"
        );

        assert!(!set_enabled_on(&vm, Some(true)));
        let mut enabled = vm.msacc_counters.lock().unwrap()[&1];
        assert_eq!(enabled.gc_ns, 0);
        let start = enabled.live_span.unwrap().start.unwrap();
        enabled.settle_live_span(start + std::time::Duration::from_nanos(37), true, false);
        assert_eq!(enabled.gc_ns, 37);

        assert!(set_enabled_on(&vm, Some(false)));
        let retained = vm.msacc_counters.lock().unwrap()[&1].gc_ns;
        transition_home_phase(&vm, 1, Some(MsaccState::Sleep));
        transition_home_phase(&vm, 1, Some(MsaccState::Aux));
        assert!(!set_wall_time_enabled(&vm, true));
        let mut wall_enabled = vm.msacc_counters.lock().unwrap()[&1];
        assert_eq!(wall_enabled.gc_ns, retained);
        assert_eq!(wall_enabled.wall_active_ns, 0);
        let start = wall_enabled.live_span.unwrap().start.unwrap();
        wall_enabled.settle_live_span(start + std::time::Duration::from_nanos(53), false, true);
        assert_eq!(wall_enabled.wall_active_ns, 53);
        assert_eq!(wall_enabled.aux_ns, 0);

        assert!(set_wall_time_enabled(&vm, false));
        transition_home_phase(&vm, 1, None);
        assert_eq!(phase_of(&vm, 1), None);
    }

    #[test]
    fn live_phases_preserve_reset_noop_and_nested_restoration() {
        let vm = std::sync::Arc::new(
            crate::vm_registries::VmRegistries::new().expect("qualified test VM clock"),
        );
        let home = HomePhaseScope::enter(&vm, 1, MsaccState::Emulator);
        assert!(!set_enabled_on(&vm, Some(true)));
        drop(settle_live_home_prefixes(&vm));
        let before_noop = vm.msacc_counters.lock().unwrap()[&1];
        assert!(set_enabled_on(&vm, Some(true)));
        assert_eq!(vm.msacc_counters.lock().unwrap()[&1], before_noop);
        assert!(vm.msacc_counters.lock().unwrap()[&1].live_span.is_some());
        assert!(set_enabled_on(&vm, None));
        assert!(vm.msacc_counters.lock().unwrap()[&1].live_span.is_some());
        assert!(set_enabled_on(&vm, Some(false)));
        let retained = vm.msacc_counters.lock().unwrap()[&1].emulator_ns;
        drop(settle_live_home_prefixes(&vm));
        assert_eq!(vm.msacc_counters.lock().unwrap()[&1].emulator_ns, retained);
        assert!(!set_enabled_on(&vm, Some(true)));

        assert!(!set_wall_time_enabled(&vm, true));
        let rows = normal_wall_time_snapshot(&vm).unwrap().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 1);
        assert!(rows[0].1 <= rows[0].2);
        let before_reset = vm.msacc_counters.lock().unwrap()[&1].wall_active_ns;
        assert!(set_enabled_on(&vm, None));
        assert!(vm.msacc_counters.lock().unwrap()[&1].wall_active_ns >= before_reset);
        let before_wall_noop = vm.msacc_counters.lock().unwrap()[&1];
        assert!(set_wall_time_enabled(&vm, true));
        assert_eq!(vm.msacc_counters.lock().unwrap()[&1], before_wall_noop);

        let inner_vm = std::sync::Arc::new(
            crate::vm_registries::VmRegistries::new().expect("qualified test VM clock"),
        );
        {
            let inner = HomePhaseScope::enter(&inner_vm, 2, MsaccState::Aux);
            assert!(vm.msacc_counters.lock().unwrap()[&1].live_span.is_none());
            let paused_wall = vm.msacc_counters.lock().unwrap()[&1].wall_active_ns;
            let rows = normal_wall_time_snapshot(&vm).unwrap().unwrap();
            assert!(rows[0].1 <= rows[0].2);
            assert_eq!(
                vm.msacc_counters.lock().unwrap()[&1].wall_active_ns,
                paused_wall
            );
            inner.set_phase(MsaccState::Gc);
            assert_eq!(phase_of(&inner_vm, 2), Some(MsaccState::Gc));
        }
        assert_eq!(phase_of(&inner_vm, 2), None);
        assert_eq!(
            vm.msacc_counters.lock().unwrap()[&1]
                .live_span
                .unwrap()
                .state,
            MsaccState::Emulator
        );

        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _inner = HomePhaseScope::enter(&inner_vm, 2, MsaccState::Sleep);
            panic!("exercise nested normal-home unwind");
        }));
        assert!(unwind.is_err());
        assert_eq!(phase_of(&inner_vm, 2), None);
        assert_eq!(
            vm.msacc_counters.lock().unwrap()[&1]
                .live_span
                .unwrap()
                .state,
            MsaccState::Emulator
        );
        // Same-home reentry must restore its outer phase, not leave a closed
        // row or confuse the two lexical scopes with one scheduler identity.
        {
            let inner = HomePhaseScope::enter(&vm, 1, MsaccState::Aux);
            inner.set_phase(MsaccState::Other);
        }
        assert_eq!(
            vm.msacc_counters.lock().unwrap()[&1]
                .live_span
                .unwrap()
                .state,
            MsaccState::Emulator
        );
        home.set_phase(MsaccState::Emulator);
        assert_eq!(
            vm.msacc_counters.lock().unwrap()[&1]
                .live_span
                .unwrap()
                .state,
            MsaccState::Emulator
        );
        assert!(set_wall_time_enabled(&vm, false));
        let frozen_wall = vm.msacc_counters.lock().unwrap()[&1].wall_active_ns;
        assert!(normal_wall_time_snapshot(&vm).unwrap().is_none());
        drop(settle_live_home_prefixes(&vm));
        assert_eq!(
            vm.msacc_counters.lock().unwrap()[&1].wall_active_ns,
            frozen_wall
        );
        // A fresh enable resets only wall counters, leaving the phase and
        // independently accumulating microstate values intact.
        let msacc_before = vm.msacc_counters.lock().unwrap()[&1];
        assert!(!set_wall_time_enabled(&vm, true));
        let reenabled = vm.msacc_counters.lock().unwrap()[&1];
        assert_eq!(reenabled.wall_active_ns, 0);
        assert!(reenabled.emulator_ns >= msacc_before.emulator_ns);
        assert_eq!(reenabled.live_span.unwrap().state, MsaccState::Emulator);
        drop(home);
        assert!(vm.msacc_counters.lock().unwrap()[&1].live_span.is_none());
    }
}
