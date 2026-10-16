//! Receipts for table mutations: rename, set options, clear, and delete.

use std::sync::Arc;

use dreamvm_term::{OwnedTerm, Pid};
use erly_symbols::Atom;

use crate::AccessMode;

// @generated-imports
use super::info::ResidentEtsInfoValue;
use super::{ResidentEtsTable, ResidentEtsTableLookup};

/// Exact table and original locator retained until a rename result is resident.
#[must_use = "a rename receipt must remain owned through commit or retirement"]
pub struct ResidentEtsPreparedRename {
    pub(crate) table: Arc<ResidentEtsTable>,
    pub(crate) locator: Option<Atom>,
    pub(crate) name: Atom,
    pub(crate) caller: Pid,
    pub(crate) super_user: bool,
}

/// Refusal of one qualified name publication; no name or index changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsRenameRejection {
    /// The exact table or original named locator is no longer live.
    Missing,
    /// The requested name is already indexed, including the current name.
    NameExists,
    /// The caller no longer has write access to the live table.
    Access,
    /// The names directory could not admit its new entry.
    Allocation,
    /// The directory generation cannot advance without wrapping.
    SystemLimit,
    /// An indexed identity differs from the retained exact table.
    Invariant,
}

impl ResidentEtsPreparedRename {
    /// Freeze the return shape without publishing the new name.
    pub fn result(&self) -> ResidentEtsInfoValue {
        if self.table.options.named_table {
            ResidentEtsInfoValue::Atom(self.name.clone())
        } else {
            ResidentEtsInfoValue::Tid(self.table.tid.clone())
        }
    }
}

/// Fully validated metadata changes, retained before their return is built.
#[doc(hidden)]
#[derive(Default)]
pub struct ResidentEtsSetOptions {
    /// `None` preserves the current protection.
    pub protection: Option<AccessMode>,
    /// `None` preserves the heir; `Some(None)` clears it. A PID without data
    /// retains OTP's shorthand that transfers ownership without a gift event.
    pub heir: Option<Option<(Pid, Option<OwnedTerm>)>>,
}

impl ResidentEtsSetOptions {
    /// Retire detached gift data outside all registry and resident guards.
    ///
    /// # Errors
    /// Returns a contained cleanup panic from its retained gift owner.
    pub fn retire(mut self) -> std::thread::Result<()> {
        let gift = self.heir.take().flatten().and_then(|(_, data)| data);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(gift)))
    }
}

/// Exact source retained through one metadata update and postlease cleanup.
#[doc(hidden)]
#[must_use = "options and table owners must retire after the resident lease"]
pub struct ResidentEtsPreparedSetOptions {
    pub(crate) table: Arc<ResidentEtsTable>,
    pub(crate) locator: Option<Atom>,
    pub(crate) caller: Pid,
    pub(crate) options: ResidentEtsSetOptions,
    pub(crate) committed: bool,
}

impl ResidentEtsPreparedSetOptions {
    /// Borrow the requested heir for the scheduler's current liveness proof.
    #[must_use]
    pub fn heir(&self) -> Option<&Pid> {
        self.options
            .heir
            .as_ref()
            .and_then(Option::as_ref)
            .map(|(pid, _)| pid)
    }

    /// Retire unused gift and exact table owners separately after the lease.
    /// Both results return to the caller's existing first-incident cleanup
    /// carrier, which must contain retirement of any later panic payload.
    pub fn retire(self) -> [std::thread::Result<()>; 2] {
        let Self { table, options, .. } = self;
        [
            options.retire(),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(table))),
        ]
    }
}

/// An options commit refuses before changing any field.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsSetOptionsRejection {
    /// The original table or named locator is no longer live.
    Missing,
    /// Only the current table owner may change these options.
    Access,
    /// The exact indexed identity or once-only commit law was violated.
    Invariant,
}

/// One exact table version prepared for atomic deletion of every object.
#[must_use = "a clear receipt must publish or retire outside the resident lease"]
pub struct ResidentEtsPreparedClear {
    pub(crate) table: Arc<ResidentEtsTable>,
    pub(crate) version: ResidentEtsClearVersion,
}

// The admitted clear receipt carries bounded preparation through retries.
// Boxing its transform would add a separate allocation and refusal boundary.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentEtsClearVersion {
    Hash {
        snapshot: crate::ResidentEtsHashTableSnapshot,
        replacement: Option<dreamvm_term::ResidentEtsHashStoreVersion>,
        transform: Option<dreamvm_term::ResidentEtsHashAnchorTransform>,
        source: Option<dreamvm_term::ResidentEtsHashStoreVersion>,
    },
    Ordered {
        snapshot: crate::ResidentEtsOrderedTableSnapshot,
        replacement: Option<crate::ResidentEtsOrderedStoreVersion>,
    },
}

/// Why an exact clear did not publish. The caller still owns its receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsClearRejection {
    /// The table is no longer indexed by this registry.
    Missing,
    /// Another object mutation changed the qualified version.
    StalePublication,
    /// The publication generation is exhausted.
    SystemLimit,
    /// The receipt names a different table owner or an impossible state.
    Invariant,
}

/// Displaced object storage, retained until after the resident lease ends.
#[must_use = "displaced table objects must retire outside the resident lease"]
pub enum ResidentEtsClearRetirement {
    /// Hash-backed persistent storage.
    Hash(dreamvm_term::ResidentEtsHashStoreVersion),
    /// Ordered persistent storage.
    Ordered(crate::ResidentEtsOrderedStoreVersion),
}

impl ResidentEtsPreparedClear {
    /// Whether bounded clear preparation already retains its replacement.
    #[doc(hidden)]
    #[must_use]
    pub fn is_prepared(&self) -> bool {
        match &self.version {
            ResidentEtsClearVersion::Hash { replacement, .. } => replacement.is_some(),
            ResidentEtsClearVersion::Ordered { replacement, .. } => replacement.is_some(),
        }
    }

    /// Number of objects in the exact version this receipt will replace.
    #[must_use]
    pub fn object_count(&self) -> usize {
        match &self.version {
            ResidentEtsClearVersion::Hash { snapshot, .. } => snapshot.object_count(),
            ResidentEtsClearVersion::Ordered { snapshot, .. } => snapshot.object_count(),
        }
    }
}

/// Exact live-table receipt for allocation-free directory removal.
#[must_use = "a selected ETS deletion receipt must be committed or retired"]
pub struct ResidentEtsDeleteReceipt {
    pub(crate) table: Arc<ResidentEtsTable>,
}

impl ResidentEtsDeleteReceipt {
    /// Exact table retained by this receipt.
    #[must_use]
    pub fn table(&self) -> &Arc<ResidentEtsTable> {
        &self.table
    }
}

/// A deletion refusal which returns the exact live-table receipt.
#[must_use = "the selected ETS deletion receipt must be recovered or retired"]
pub struct ResidentEtsDeleteFailure {
    pub(crate) receipt: ResidentEtsDeleteReceipt,
    pub(crate) reason: ResidentEtsTableLookup,
}

impl ResidentEtsDeleteFailure {
    /// Recover the receipt and typed refusal.
    pub fn into_parts(self) -> (ResidentEtsDeleteReceipt, ResidentEtsTableLookup) {
        (self.receipt, self.reason)
    }
}
