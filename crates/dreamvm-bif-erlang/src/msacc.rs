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

use std::collections::HashMap;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;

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

impl MsaccCounters {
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
}

impl SlotAccumulator {
    /// A fresh zeroed accumulator.
    pub fn new() -> Self {
        Self::default()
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
            map.entry(sched_id).or_default().merge(&self.counters);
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

/// Set the msacc enable flag, returning the prior state as a boolean.
///
/// `Some(true)` enables, `Some(false)` disables, `None` (the `reset` value)
/// leaves the enable flag unchanged. Enabling and resetting both clear the
/// accumulated counters so callers always read deltas from the
/// enable/reset point (matching OTP, where enable allocates fresh per-thread
/// `ErtsMsAcc` records and `reset` zeroes them -- `erl_msacc.c:311-318`).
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
    let prev = vm.msacc_enabled.load(Ordering::Relaxed);
    match new_state {
        Some(enable) => {
            vm.msacc_enabled.store(enable, Ordering::Relaxed);
            // Enabling resets the counters so the first gather after enable
            // reports time accumulated since this point (OTP allocates fresh
            // zeroed counters on enable).
            if enable {
                reset_counters(vm);
            }
        }
        None => {
            // `reset`: zero the counters, leave the enable flag as-is.
            reset_counters(vm);
        }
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

fn reset_counters(vm: &crate::vm_registries::VmRegistries) {
    let mut map = vm.msacc_counters.lock().expect("msacc_counters poisoned");
    map.clear();
}

/// Build the `statistics(microstate_accounting)` result.
///
/// Always returns a list of one `#{type, id, counters}` map per normal
/// scheduler:
///
/// ```erlang
/// [#{type => scheduler, id => Id, counters => #{aux => Ns, emulator => Ns, ...}}]
/// ```
///
/// # Why never `undefined`
///
/// A standard OTP build compiles microstate accounting *in* (`ERTS_ENABLE_MSACC`
/// defined) and `erlang:statistics(microstate_accounting)` then returns a list
/// whether the runtime flag is on or off -- `erl_bif_info.c` calls
/// `erts_msacc_request(ERTS_MSACC_GATHER)`, which never returns non-value for a
/// GATHER (only the ENABLE/DISABLE double-toggle does), so the `am_undefined`
/// arm is unreachable on a compiled-in build. `undefined` is the *not-compiled-
/// in* value (`--disable-msacc`), and on that build the whole statistics arm is
/// `#ifdef`'d out (a bare `badarg`), not an `undefined` return.
///
/// The stock `msacc` library depends on this: `msacc:available/0` probes
/// `[_|_] = erlang:statistics(microstate_accounting)`, and `msacc:print/0` folds
/// over the gathered list. Returning `undefined` made `available/0` report
/// `false` and `msacc:print/0` crash with `{case_clause, undefined}` inside
/// `lists:map/2` -- a user-observable divergence from a standard OTP 29 node,
/// which prints a microstate table. DREAM presents as "msacc compiled in": the
/// counters are zero until a scheduler accumulates under an enabled flag, but
/// the shape is always the OTP list, so the tool runs.
///
/// The counters accumulate only while [`is_enabled`] holds (the scheduler slot
/// loop gates the per-slot flush on the flag -- the zero-cost-when-disabled
/// contract is unchanged); this gather reads whatever the map holds and fills
/// any normal scheduler that never flushed with a zeroed counter map, exactly
/// as `scheduler_wall_time` enumerates `1..=N` with `Active=0` for idle
/// schedulers.
///
/// OTP source: `erl_msacc.c::erts_msacc_request` (GATHER never yields non-value)
/// + `erts_msacc_gather_stats` (builds each `#{type, id, counters}` map).
///
/// # Panics
///
/// Panics if `vm.msacc_counters`'s `Mutex` is poisoned, i.e. a prior holder
/// of the lock panicked while holding it. The internal `"static atom"`
/// `.expect()`s cannot actually fail: every literal passed is a fixed ASCII
/// string.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn statistics_result() -> Term {
    use std::sync::atomic::Ordering;
    let atom = |s: &str| Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"));

    let vm = current_or_fallback();

    // Snapshot the per-scheduler counters under the lock, then build terms
    // outside it.
    let accumulated: HashMap<u32, MsaccCounters> = {
        let map = vm.msacc_counters.lock().expect("msacc_counters poisoned");
        map.clone()
    };

    // Enumerate every normal scheduler `1..=N` (never an empty list: at least
    // the main scheduler), filling the ones that never accumulated with zeroed
    // counters -- the same `1..=N`-with-idle-fill shape `scheduler_wall_time`
    // uses so the result matches OTP's one-record-per-thread contract.
    let n = vm
        .total_schedulers
        .load(Ordering::Relaxed)
        .max(1)
        .min(u32::MAX as usize) as u32;

    // Build the list back-to-front so the head is the lowest scheduler id.
    let mut list = Term::nil();
    for id in (1..=n).rev() {
        let counters = accumulated.get(&id).copied().unwrap_or_default();
        let scheduler_map = build_scheduler_map(&atom, id, &counters);
        list = Term::cons(scheduler_map, list);
    }
    list
}

/// Build one `#{type => scheduler, id => Id, counters => #{...}}` map.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_scheduler_map(atom: &dyn Fn(&str) -> Term, id: u32, counters: &MsaccCounters) -> Term {
    // counters => #{State => Ns, ...} -- the five accounted states in
    // canonical order.
    let counter_pairs: Vec<(Term, Term)> = MsaccState::ALL
        .iter()
        .map(|state| {
            (
                atom(state.atom_name()),
                Term::from(counters.get(*state) as i64),
            )
        })
        .collect();
    let counters_map = Term::map_from_pairs(counter_pairs);

    let pairs = vec![
        (atom("type"), atom("scheduler")),
        (atom("id"), Term::from(id as i64)),
        (atom("counters"), counters_map),
    ];
    Term::map_from_pairs(pairs)
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    /// Look up `key` in a small map term (the msacc maps are `SortedMap`s).
    fn map_get(map: &Term, key: &str) -> Option<Term> {
        let want = Term::atom(Atom::from_utf8(key.as_bytes()).unwrap());
        match map.view() {
            ReprView::Map(sm) => sm.iter().find(|(k, _)| *k == want).map(|(_, v)| v.clone()),
            ReprView::HamtMap(h) => h.get(&want).cloned(),
            other => panic!("expected a map, got {other:?}"),
        }
    }

    /// Collect a proper-list term into a Vec of its elements.
    fn list_elems(list: &Term) -> Vec<Term> {
        let mut out = Vec::new();
        let mut cur = list.clone();
        loop {
            match cur.view() {
                ReprView::Cons(head, tail) => {
                    out.push(head.clone());
                    cur = tail.clone();
                }
                ReprView::Nil => break,
                other => panic!("improper list element: {other:?}"),
            }
        }
        out
    }

    /// Each test installs a fresh `VmRegistries` so the process-wide fallback
    /// is not contaminated across the binary. The fallback is a shared
    /// `OnceLock`, so we serialise msacc tests on a guard and reset state.
    use std::sync::Mutex;
    static MSACC_GUARD: Mutex<()> = Mutex::new(());

    struct ResetOnDrop;
    impl Drop for ResetOnDrop {
        fn drop(&mut self) {
            // Disable + clear so a sibling test starts clean.
            let _ = set_enabled(Some(false));
            let _ = set_enabled(None);
            current_or_fallback()
                .total_schedulers
                .store(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn disabled_still_returns_scheduler_list_not_undefined() {
        use std::sync::atomic::Ordering;
        let _g = MSACC_GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        // Disabled + counters cleared (reset).
        set_enabled(Some(false));
        set_enabled(None);
        // Pin the total-scheduler count so the enumeration is deterministic
        // against the shared fallback VM (sibling tests may have stored a
        // different value).
        current_or_fallback()
            .total_schedulers
            .store(1, Ordering::Relaxed);
        let res = statistics_result();
        // A standard (msacc-compiled-in) OTP build returns a LIST from
        // `statistics(microstate_accounting)` whether the flag is on or off --
        // never `undefined` (which is the not-compiled-in value). msacc's own
        // `available/0` (`[_|_] = statistics(...)`) and `print/0` depend on this;
        // returning `undefined` crashed `msacc:print/0` with `{case_clause,
        // undefined}`. See `statistics_result` for the OTP-source citation.
        let items = list_elems(&res);
        assert_eq!(
            items.len(),
            1,
            "disabled msacc must still return one scheduler map (zeroed), got {res:?}"
        );
        let counters = map_get(&items[0], "counters").expect("counters key");
        for state in ["aux", "emulator", "gc", "other", "sleep"] {
            let v = map_get(&counters, state).unwrap_or_else(|| panic!("missing {state}"));
            assert!(
                matches!(v.view(), ReprView::Int(0)),
                "disabled counter {state} must be zero, got {v:?}"
            );
        }
    }

    #[test]
    fn enable_returns_prior_state_and_flips_flag() {
        let _g = MSACC_GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        set_enabled(Some(false));
        assert!(!is_enabled(), "starts disabled");
        let prior = set_enabled(Some(true));
        assert!(!prior, "enabling returns the prior (disabled) state");
        assert!(is_enabled(), "now enabled");
        let prior2 = set_enabled(Some(false));
        assert!(prior2, "disabling returns the prior (enabled) state");
        assert!(!is_enabled(), "now disabled");
    }

    #[test]
    fn enabled_empty_returns_zeroed_scheduler_list() {
        use std::sync::atomic::Ordering;
        let _g = MSACC_GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        set_enabled(Some(true)); // enable also clears counters
        current_or_fallback()
            .total_schedulers
            .store(1, Ordering::Relaxed);
        let res = statistics_result();
        // No scheduler has flushed yet -> one zeroed scheduler map (OTP gathers
        // one record per thread regardless of accumulation), NOT `undefined` and
        // NOT an empty list.
        let items = list_elems(&res);
        assert_eq!(
            items.len(),
            1,
            "enabled-but-empty msacc must return one zeroed scheduler map, got {res:?}"
        );
    }

    #[test]
    fn accumulate_then_gather_shapes_the_otp_map() {
        use std::sync::atomic::Ordering;
        let _g = MSACC_GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        set_enabled(Some(true));
        // Pin the total-scheduler count so exactly one entry (scheduler 1, the
        // one we flush into) is enumerated, deterministic against the shared
        // fallback VM.
        current_or_fallback()
            .total_schedulers
            .store(1, Ordering::Relaxed);

        // Flush a scheduler accumulator with some emulator + gc time. The
        // statistics reader uses the fallback registry off-slot, so flush into
        // that same registry.
        let vm = current_or_fallback();
        let mut acc = SlotAccumulator::new();
        acc.record(MsaccState::Emulator, 1000);
        acc.record(MsaccState::Gc, 250);
        acc.record(MsaccState::Aux, 50);
        acc.flush_into(&vm, 1);

        let res = statistics_result();
        let items = list_elems(&res);
        assert_eq!(items.len(), 1, "one scheduler entry");

        let entry = &items[0];
        // type => scheduler
        let ty = map_get(entry, "type").expect("type key");
        assert!(matches!(ty.view(), ReprView::Atom(a) if a.atom().as_str() == "scheduler"));
        // id => 1
        let id = map_get(entry, "id").expect("id key");
        assert!(matches!(id.view(), ReprView::Int(1)));
        // counters => #{emulator => 1000, gc => 250, aux => 50, other => 0, sleep => 0}
        let counters = map_get(entry, "counters").expect("counters key");
        let get_ns = |name: &str| -> i64 {
            let v = map_get(&counters, name).unwrap_or_else(|| panic!("missing counter {name}"));
            match v.view() {
                ReprView::Int(n) => n,
                other => panic!("counter {name} not int: {other:?}"),
            }
        };
        assert_eq!(get_ns("emulator"), 1000);
        assert_eq!(get_ns("gc"), 250);
        assert_eq!(get_ns("aux"), 50);
        assert_eq!(get_ns("other"), 0);
        assert_eq!(get_ns("sleep"), 0);
        // Omitted states are absent (not fabricated).
        assert!(
            map_get(&counters, "check_io").is_none(),
            "check_io must be omitted, not fabricated"
        );
        assert!(
            map_get(&counters, "port").is_none(),
            "port must be omitted, not fabricated"
        );
    }

    #[test]
    fn reset_zeroes_counters_but_keeps_enabled() {
        use std::sync::atomic::Ordering;
        let _g = MSACC_GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        set_enabled(Some(true));
        let vm = current_or_fallback();
        vm.total_schedulers.store(1, Ordering::Relaxed);
        let mut acc = SlotAccumulator::new();
        acc.record(MsaccState::Emulator, 5000);
        acc.flush_into(&vm, 1);

        // reset: counters cleared, still enabled.
        let prior = set_enabled(None);
        assert!(prior, "reset returns the current (enabled) state");
        assert!(is_enabled(), "reset leaves msacc enabled");
        // After reset the per-scheduler list is still returned (OTP shape), but
        // every counter reads back zero.
        let res = statistics_result();
        let items = list_elems(&res);
        assert_eq!(
            items.len(),
            1,
            "one zeroed scheduler map after reset, got {res:?}"
        );
        let counters = map_get(&items[0], "counters").expect("counters key");
        let emu = map_get(&counters, "emulator").expect("emulator key");
        assert!(
            matches!(emu.view(), ReprView::Int(0)),
            "after reset emulator must be zero, got {emu:?}"
        );
    }
}
