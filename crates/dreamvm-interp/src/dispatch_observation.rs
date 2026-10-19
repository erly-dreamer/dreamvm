//! Per-thread counts of dispatched instructions, slow prologue entries and
//! cons or tuple constructions that left the in-place path.
//! No counter storage exists in ordinary builds.

use std::cell::Cell;

/// One reading of the thread's dispatch counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchCounts {
    /// Instructions that reached the dispatch loop body.
    pub instructions: u64,
    /// Instructions whose prologue ran the per-instruction gate checks.
    pub gate_checks: u64,
    /// `put_list` and `put_tuple` instructions that fell back to a
    /// construction request instead of building in place.
    pub construction_requests: u64,
}

thread_local! {
    static COUNTS: Cell<DispatchCounts> = const {
        Cell::new(DispatchCounts {
            instructions: 0,
            gate_checks: 0,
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
