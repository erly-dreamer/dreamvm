//! Per-thread counts of dispatched instructions and slow prologue entries.
//! No counter storage exists in ordinary builds.

use std::cell::Cell;

/// One reading of the thread's dispatch counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchCounts {
    /// Instructions that reached the dispatch loop body.
    pub instructions: u64,
    /// Instructions whose prologue ran the per-instruction gate checks.
    pub gate_checks: u64,
}

thread_local! {
    static COUNTS: Cell<DispatchCounts> = const {
        Cell::new(DispatchCounts { instructions: 0, gate_checks: 0 })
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
