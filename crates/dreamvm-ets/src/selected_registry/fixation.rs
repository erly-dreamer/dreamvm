//! Table fixation: time and observation types, and the prepared fixation with its exit scan.

use std::sync::Arc;

use dreamvm_term::Pid;

use crate::TableId;

// @generated-imports
use super::ResidentEtsTable;

/// First-fixer clock values supplied by the scheduler's canonical clock.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentEtsFixationTime {
    /// Native monotonic time exposed by `safe_fixed_monotonic_time`.
    pub monotonic: i64,
    /// Wall-clock timestamp captured at the same first-fix transition.
    pub timestamp: [u64; 3],
}

#[derive(Default)]
pub(crate) struct ResidentEtsFixation {
    pub(crate) revision: u64,
    pub(crate) processes: Vec<(Pid, u64)>,
    pub(crate) total: u64,
    pub(crate) time: Option<ResidentEtsFixationTime>,
}

/// A detached observation of the canonical table fixation metadata.
#[doc(hidden)]
pub struct ResidentEtsFixationSnapshot {
    /// Exact per-process nested fixation counts.
    pub processes: Vec<(Pid, u64)>,
    /// Total outstanding fixation count.
    pub total: u64,
    /// Clock values retained from the first outstanding fixation.
    pub time: Option<ResidentEtsFixationTime>,
}

/// Work-bounded detached observation under the table's sole fixation revision.
#[doc(hidden)]
#[must_use = "observation sources must retire after the resident lease"]
pub struct ResidentEtsFixationObservation {
    pub(crate) table: Arc<ResidentEtsTable>,
    pub(crate) revision: u64,
    pub(crate) length: usize,
    pub(crate) next: usize,
    pub(crate) snapshot: ResidentEtsFixationSnapshot,
}

impl ResidentEtsFixationObservation {
    /// Copy at most `budget` per-process entries from the qualified metadata.
    /// A stale observation retains its already copied sources for retirement.
    ///
    /// # Errors
    /// Returns `Stale` if fixation changed before copying completes, or
    /// `Invariant` if its admitted source length or capacity is inconsistent.
    pub fn advance(&mut self, budget: usize) -> Result<bool, ResidentEtsFixationRejection> {
        if self.next == self.length {
            return Ok(true);
        }
        let metadata = self
            .table
            .metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if metadata.fixation.revision != self.revision {
            return Err(ResidentEtsFixationRejection::Stale);
        }
        for _ in 0..budget {
            let Some(entry) = metadata.fixation.processes.get(self.next) else {
                return Err(ResidentEtsFixationRejection::Invariant);
            };
            if self.snapshot.processes.len() == self.snapshot.processes.capacity() {
                return Err(ResidentEtsFixationRejection::Invariant);
            }
            self.snapshot.processes.push(entry.clone());
            self.next += 1;
            if self.next == self.length {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Borrow immutable scalar and process roles only after bounded completion.
    #[must_use]
    pub fn snapshot(&self) -> Option<&ResidentEtsFixationSnapshot> {
        (self.next == self.length).then_some(&self.snapshot)
    }

    /// Prepare the same exact table after staleness without discarding this owner.
    ///
    /// # Errors
    /// Returns scratch refusal while this original observation remains owned.
    pub fn retry(&self) -> Result<Self, ResidentEtsFixationRejection> {
        self.table.prepare_fixation_observation()
    }

    /// Retire observation and table sources after the resident lease ends.
    ///
    /// # Errors
    /// Returns a contained final backing-owner panic.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// Exact fixation request retained until metadata and hash mode publish together.
#[doc(hidden)]
#[must_use = "a fixation receipt must publish or retire after the resident lease"]
pub struct ResidentEtsPreparedFixation {
    pub(crate) table: Arc<ResidentEtsTable>,
    pub(crate) caller: Pid,
    pub(crate) super_user: bool,
    pub(crate) fix: bool,
    pub(crate) release_all: bool,
    pub(crate) time: ResidentEtsFixationTime,
    pub(crate) prepared: Option<ResidentEtsFixationPreparation>,
    pub(crate) retired_processes: Vec<(Pid, u64)>,
}

/// Admitted current live identities for one process's preclose fixation release.
/// No object rows or table owners are frozen in this directory cohort.
#[doc(hidden)]
#[must_use = "exit fixation identities must be consumed or retired"]
pub struct ResidentEtsFixationExitScan {
    pub(crate) caller: Pid,
    pub(crate) snapshot: Box<[TableId]>,
    pub(crate) next: usize,
}

impl ResidentEtsFixationExitScan {
    /// Maximum table-release receipts in this admitted live identity cohort.
    #[must_use]
    pub fn len(&self) -> usize {
        self.snapshot.len()
    }

    /// Whether the admitted live identity cohort contains no tables.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snapshot.is_empty()
    }

    /// Retire the admitted identity cohort after the resident lease ends.
    ///
    /// # Errors
    /// Returns a contained backing-owner cleanup incident.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// One bounded live-directory exit scan outcome.
#[doc(hidden)]
#[must_use = "a release request retains the exact table source"]
// Return the existing request without another allocation after directory scan.
// The terminal consumer retains it in its admitted cleanup cohort.
#[allow(clippy::large_enum_variant)]
pub enum ResidentEtsFixationExitStep {
    /// The supplied key budget was consumed without a live table request.
    Pending,
    /// Release this caller's entire nesting on the exact retained live table.
    Request(ResidentEtsPreparedFixation),
    /// Every originally live identity has been examined.
    Complete,
}

pub(crate) struct ResidentEtsFixationPreparation {
    pub(crate) revision: u64,
    pub(crate) length: usize,
    pub(crate) next: usize,
    pub(crate) processes: Vec<(Pid, u64)>,
    pub(crate) total: u64,
    pub(crate) caller_seen: bool,
    pub(crate) changed: bool,
    pub(crate) ready: bool,
    pub(crate) transition: Option<crate::selected_store::ResidentEtsHashVersionTransition>,
    #[cfg(feature = "fixation-exit-presence")]
    pub(crate) phase: ResidentEtsFixationPreparationPhase,
}

#[cfg(feature = "fixation-exit-presence")]
#[derive(Clone, Copy)]
pub(crate) enum ResidentEtsFixationPreparationPhase {
    Probe,
    AdmitCopy,
    Copy,
}

pub(crate) fn fixation_store_rejection(
    reason: dreamvm_term::ResidentEtsSetStoreRejection,
) -> ResidentEtsFixationRejection {
    match reason {
        dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
            ResidentEtsFixationRejection::Allocation
        }
        dreamvm_term::ResidentEtsSetStoreRejection::SystemLimit => {
            ResidentEtsFixationRejection::SystemLimit
        }
        dreamvm_term::ResidentEtsSetStoreRejection::ForeignVm
        | dreamvm_term::ResidentEtsSetStoreRejection::Invariant => {
            ResidentEtsFixationRejection::Invariant
        }
    }
}

/// Refusal before canonical fixation metadata or storage publication changes.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsFixationRejection {
    /// Scratch storage was refused; the request remains retained.
    Allocation,
    /// Metadata or object publication changed; prepare a fresh receipt.
    Stale,
    /// The exact table is missing or read access has changed.
    Badarg,
    /// Checked nesting or revision bounds were exhausted.
    SystemLimit,
    /// Private table storage is inconsistent.
    Invariant,
}

impl ResidentEtsPreparedFixation {
    /// Exact table whose indexed identity must be revalidated at commit.
    pub fn table(&self) -> &Arc<ResidentEtsTable> {
        &self.table
    }
    /// Process whose nested fixation count changes.
    pub fn caller(&self) -> &Pid {
        &self.caller
    }
    /// Whether this request increments rather than releases a fixation.
    pub fn fixes(&self) -> bool {
        self.fix
    }
    /// Candidate first-fixer timestamp, unused for an already fixed table.
    pub fn time(&self) -> ResidentEtsFixationTime {
        self.time
    }
    /// Retain the same request for fresh preparation after a stale revision.
    /// The previous receipt still owns its prepared sources and must retire
    /// after the resident lease; this method never discards them.
    pub fn retry_request(&self) -> Self {
        Self {
            table: Arc::clone(&self.table),
            caller: self.caller.clone(),
            super_user: self.super_user,
            fix: self.fix,
            release_all: self.release_all,
            time: self.time,
            prepared: None,
            retired_processes: Vec::new(),
        }
    }

    /// Retire the exact table outside directory, metadata and resident guards.
    ///
    /// # Errors
    /// Returns a contained panic from final table retirement.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}
