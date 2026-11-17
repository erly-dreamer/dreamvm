//! Per-thread counts of dispatched instructions, slow prologue entries and
//! cons or tuple constructions that left the in-place path.
//! No counter storage exists in ordinary builds.

use std::cell::Cell;

/// One reading of the thread's dispatch counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchCounts {
    /// Instructions that reached the dispatch loop body.
    pub instructions: u64,
    /// Instructions executed from compact activated bytecode.
    pub packed_instructions: u64,
    /// Canonical relationship calls invoked through an existing packed heap loan.
    pub scoped_relationship_calls: u64,
    /// Alias sends committed through the existing packed heap loan.
    pub packed_alias_sends: u64,
    /// External sends invoked through the original intercept under a packed heap loan.
    pub scoped_external_sends: u64,
    /// Successful process calls whose canonical postlude retained the packed burst.
    pub packed_process_call_continuations: u64,
    /// Instructions whose prologue ran the per-instruction gate checks.
    pub gate_checks: u64,
    /// Original instruction-step cap stops before their source executes.
    pub step_cap_stops: u64,
    /// `put_list` and `put_tuple` instructions that fell back to a
    /// construction request instead of building in place.
    pub construction_requests: u64,
}

thread_local! {
    static COUNTS: Cell<DispatchCounts> = const {
        Cell::new(DispatchCounts {
            instructions: 0,
            packed_instructions: 0,
            scoped_relationship_calls: 0,
            packed_alias_sends: 0,
            scoped_external_sends: 0,
            packed_process_call_continuations: 0,
            gate_checks: 0,
            step_cap_stops: 0,
            construction_requests: 0,
        })
    };
}

/// Zero this thread's counters.
pub fn reset() {
    COUNTS.with(|counts| counts.set(DispatchCounts::default()));
}

/// Read this thread's counters.
#[must_use]
pub fn snapshot() -> DispatchCounts {
    COUNTS.with(Cell::get)
}

pub(crate) fn note_instruction() {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        value.instructions += 1;
        counts.set(value);
    });
}

pub(crate) fn note_packed_instruction() {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        value.packed_instructions += 1;
        counts.set(value);
    });
}

pub(crate) fn note_scoped_relationship_call() {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        value.scoped_relationship_calls += 1;
        counts.set(value);
    });
}

pub(crate) fn note_packed_alias_send() {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        value.packed_alias_sends += 1;
        counts.set(value);
    });
}

pub(crate) fn note_scoped_external_send() {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        value.scoped_external_sends += 1;
        counts.set(value);
    });
}

pub(crate) fn note_step_cap_stop() {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        value.step_cap_stops += 1;
        counts.set(value);
    });
}

pub(crate) fn note_gate_check() {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        value.gate_checks += 1;
        counts.set(value);
    });
}

pub(crate) fn note_construction_request() {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        value.construction_requests += 1;
        counts.set(value);
    });
}

thread_local! {
    static FORCE_ALL_SLOW: Cell<bool> = const { Cell::new(false) };
}

/// Make every instruction on this thread take the full per-instruction
/// checks, as if every gate were raised. Also on for every thread when the
/// environment sets `DREAM_FORCE_ALL_SLOW_DISPATCH`, so a whole test run can
/// be compared against the ordinary one.
pub fn force_all_slow(on: bool) {
    FORCE_ALL_SLOW.with(|flag| flag.set(on));
}

pub(crate) fn all_slow() -> bool {
    static ENVIRONMENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    FORCE_ALL_SLOW.with(Cell::get)
        || *ENVIRONMENT.get_or_init(|| std::env::var_os("DREAM_FORCE_ALL_SLOW_DISPATCH").is_some())
}

pub(crate) fn note_packed_process_call_continuation() {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        value.packed_process_call_continuations += 1;
        counts.set(value);
    });
}
