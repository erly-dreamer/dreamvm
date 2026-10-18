//! Per-thread counts of the storage qualification work a scheduler slot does.
//! No counter storage exists in ordinary builds.
//!
//! The counts let a law on real fixtures bound how many times a slot opens a
//! process's B5 storage, upgrades a term-domain edge, reads the VM wire
//! identity or admits a holder word as a root while it builds a cons.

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
    /// Holder words admitted as roots by a nonmoving cons build.
    pub build_root_admissions: u64,
}

thread_local! {
    static COUNTS: Cell<StorageAccessCounts> = const {
        Cell::new(StorageAccessCounts {
            source_openings: 0,
            domain_upgrades: 0,
            wire_identity_reads: 0,
            build_root_admissions: 0,
        })
    };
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

pub(crate) fn note_build_root_admission() {
    bump(|counts| counts.build_root_admissions += 1);
}
