//! Per-thread counts of the storage qualification work a scheduler slot does.
//! No counter storage exists in ordinary builds.
//!
//! The counts let a law on real fixtures bound how many times a slot opens a
//! process's B5 storage, upgrades a term-domain edge, reads the VM wire
//! identity while it reads and builds terms.

use std::cell::Cell;

/// One reading of the thread's counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageAccessCounts {
    /// B5 source openings: header, descriptor and layout qualification.
    pub source_openings: u64,
    /// Term-domain `Weak` upgrades taken to qualify a read.
    pub domain_upgrades: u64,
    /// Reads of the VM wire identity.
    pub wire_identity_reads: u64,
    /// Full-lifecycle `Pid::local_parts` calls, including refused domains.
    /// The owner-held `Pid::local_parts_in_runtime` projection is excluded.
    pub pid_local_parts_calls: u64,
    /// Entries to the synchronous exact graph kernel.
    pub exact_comparisons: u64,
    /// Operand pairs actually dispatched by that kernel.
    pub exact_pairs: u64,
    /// Entries to the synchronous borrowed ordering kernel.
    pub order_comparisons: u64,
    /// Operand pairs actually dispatched by that ordering kernel.
    pub order_pairs: u64,
    /// Resident child roots actually installed for the legacy semantic engine.
    pub semantic_child_root_admissions: u64,
    /// Successful binary payload chunk reads by the qualified ETF reader.
    pub etf_binary_chunk_reads: u64,
    /// Successful magnitude limb reads by the qualified ETF reader.
    pub etf_bigint_limb_reads: u64,
    /// New pair-visit rows actually inserted by legacy semantic engines.
    pub semantic_seen_insertions: u64,
}

thread_local! {
    static REFUSE_DETACH_CHILD_WORK: Cell<u8> = const { Cell::new(0) };
    static COUNTS: Cell<StorageAccessCounts> = const {
        Cell::new(StorageAccessCounts {
            source_openings: 0,
            domain_upgrades: 0,
            wire_identity_reads: 0,
            pid_local_parts_calls: 0,
            exact_comparisons: 0,
            exact_pairs: 0,
            order_comparisons: 0,
            order_pairs: 0,
            semantic_child_root_admissions: 0,
            semantic_seen_insertions: 0,
            etf_binary_chunk_reads: 0,
            etf_bigint_limb_reads: 0,
        })
    };
}

/// Refuse the next actual detach child-work allocation after parent admission.
#[doc(hidden)]
pub fn refuse_next_detach_child_work_allocation() {
    REFUSE_DETACH_CHILD_WORK.set(1);
}

/// Whether the armed child-work refusal was reached.
#[doc(hidden)]
pub fn take_detach_child_work_refusal() -> bool {
    REFUSE_DETACH_CHILD_WORK.replace(0) == 2
}

pub(crate) fn refuse_detach_child_work_allocation() -> bool {
    REFUSE_DETACH_CHILD_WORK.with(|state| {
        if state.get() == 1 {
            state.set(2);
            true
        } else {
            false
        }
    })
}

/// Zero this thread's counters.
pub fn reset() {
    COUNTS.with(|counts| counts.set(StorageAccessCounts::default()));
}

/// Read this thread's counters.
#[must_use]
pub fn snapshot() -> StorageAccessCounts {
    COUNTS.with(Cell::get)
}

fn bump(update: impl FnOnce(&mut StorageAccessCounts)) {
    COUNTS.with(|counts| {
        let mut value = counts.get();
        update(&mut value);
        counts.set(value);
    });
}

pub(crate) fn note_source_opening() {
    bump(|counts| counts.source_openings += 1);
}

pub(crate) fn note_domain_upgrade() {
    bump(|counts| counts.domain_upgrades += 1);
}

pub(crate) fn note_wire_identity_read() {
    bump(|counts| counts.wire_identity_reads += 1);
}

pub(crate) fn note_pid_local_parts_call() {
    bump(|counts| counts.pid_local_parts_calls += 1);
}

pub(crate) fn note_exact_comparison() {
    bump(|counts| counts.exact_comparisons += 1);
}

pub(crate) fn note_exact_pair() {
    bump(|counts| counts.exact_pairs += 1);
}

pub(crate) fn note_semantic_child_root_admission() {
    bump(|counts| counts.semantic_child_root_admissions += 1);
}

pub(crate) fn note_semantic_seen_insertion() {
    bump(|counts| counts.semantic_seen_insertions += 1);
}

pub(crate) fn note_order_comparison() {
    bump(|counts| counts.order_comparisons += 1);
}

pub(crate) fn note_order_pair() {
    bump(|counts| counts.order_pairs += 1);
}

pub(crate) fn note_etf_binary_chunk_read() {
    bump(|counts| counts.etf_binary_chunk_reads += 1);
}

pub(crate) fn note_etf_bigint_limb_read() {
    bump(|counts| counts.etf_bigint_limb_reads += 1);
}
