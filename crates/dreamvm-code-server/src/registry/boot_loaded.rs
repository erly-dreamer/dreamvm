//! Boot-load plan positions and notification records.

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::Arc;

use erly_symbols::Atom;

/// One successful boot load, preserving its published filesystem name.
#[derive(Clone, Debug)]
pub struct BootLoadedEntry {
    /// Canonical module identity.
    pub module: Atom,
    /// The exact loader-resolved native filesystem path.
    pub filename: PathBuf,
}

/// Why a boot-load notification or fetch could not be prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootLoadedRejection {
    /// Another fetch retains the current cohort until its result publishes.
    Busy,
    /// Metadata or notification capacity could not be reserved.
    Allocation,
    /// The nonwrapping fetch generation was exhausted.
    GenerationExhausted,
    /// The receipt did not belong to this registry or exact current claim.
    Invariant,
}

/// Allocation-complete notification retained until its module publishes.
#[must_use = "a boot-load notice must publish with its module or retire"]
pub struct BootLoadedNotification {
    pub(super) server: u64,
    pub(super) generation: NonZeroU64,
    pub(super) entries: Vec<RecordedBootLoad>,
}

/// An exclusive, nondestructive claim of the current boot-loaded prefix.
#[must_use = "a boot-loaded claim must commit or cancel"]
pub struct BootLoadedClaim {
    pub(super) server: u64,
    pub(super) generation: u64,
    pub(super) entries: Vec<RecordedBootLoad>,
}

impl BootLoadedClaim {
    /// Retained entries in OTP's most-recent-notification-first order.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &BootLoadedEntry> {
        self.entries.iter().map(|record| record.entry.as_ref())
    }
}

/// An issuing boot-script position bound to this registry's immutable plan.
#[derive(Clone)]
pub struct BootLoadPosition {
    pub(super) server: u64,
    pub(super) module: Atom,
    pub(super) group: u64,
    pub(super) ordinal: usize,
}

#[derive(Clone)]
pub(super) struct RecordedBootLoad {
    pub(super) entry: Arc<BootLoadedEntry>,
    pub(super) group: u64,
    pub(super) ordinal: usize,
    pub(super) singleton: bool,
}
