//! Table creation: options, requests, failures, and the prepared create and its commit.

use std::sync::Arc;

use dreamvm_term::{OwnedTerm, Pid, VmIdentityError};
use erly_symbols::Atom;

use crate::{AccessMode, TableId, TableType, WriteConcurrency};

// @generated-imports
use super::ResidentEtsTable;
use super::handles::ResidentEtsPublicHandle;

/// Classification of a selected resident reference at the ETS boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsTidClass {
    /// The payload and identity name this live table.
    Live(TableId),
    /// The payload is an ETS tid, but the table no longer exists.
    Stale(TableId),
    /// The reference has no selected ETS marker payload.
    OrdinaryReference,
    /// The identity belongs to another VM.
    ForeignReference,
    /// The payload and reference directory disagree.
    Invariant,
}

/// Scalar and separately-owned options for selected table creation.
#[must_use = "selected ETS creation options may own heir data"]
pub struct ResidentEtsCreateOptions {
    /// Logical table kind.
    pub table_type: TableType,
    /// Read/write access policy.
    pub access: AccessMode,
    /// Whether the canonical name is a public table handle.
    pub named_table: bool,
    /// One-based tuple key field.
    pub keypos: usize,
    /// Parsed read-concurrency hint.
    pub read_concurrency: bool,
    /// Parsed write-concurrency hint.
    pub write_concurrency: WriteConcurrency,
    /// Parsed compressed-storage hint.
    pub compressed: bool,
    /// Parsed decentralized-counter hint.
    pub decentralized_counters: bool,
    /// Optional VM-local heir and independently owned transfer data.
    pub heir: Option<(Pid, Option<OwnedTerm>)>,
}

impl Default for ResidentEtsCreateOptions {
    fn default() -> Self {
        Self {
            table_type: TableType::Set,
            access: AccessMode::Protected,
            named_table: false,
            keypos: 1,
            read_concurrency: false,
            write_concurrency: WriteConcurrency::Off,
            compressed: false,
            decentralized_counters: false,
            heir: None,
        }
    }
}

/// Move-only input to one selected `ets:new/2` transaction.
#[must_use = "selected ETS creation input owns optional heir data"]
pub struct ResidentEtsCreateRequest {
    pub(crate) name: Atom,
    pub(crate) owner: Pid,
    pub(crate) options: ResidentEtsCreateOptions,
}

impl ResidentEtsCreateRequest {
    /// Retain the exact creation name, process owner, and parsed options.
    pub fn new(name: Atom, owner: Pid, options: ResidentEtsCreateOptions) -> Self {
        Self {
            name,
            owner,
            options,
        }
    }

    /// Recover every owned part after a prepublication refusal.
    pub fn into_parts(self) -> (Atom, Pid, ResidentEtsCreateOptions) {
        (self.name, self.owner, self.options)
    }
}

/// Why selected table creation failed before directory publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsCreateFailure {
    /// A retained host allocation failed.
    Allocation,
    /// The configured table or identity bound was reached.
    SystemLimit,
    /// A named table already owns the requested name.
    NameExists,
    /// Owner or heir belongs to another VM identity domain.
    ForeignVm,
    /// The parsed scalar option combination is invalid.
    InvalidOptions,
    /// A private directory invariant failed.
    Invariant,
}

impl From<VmIdentityError> for ResidentEtsCreateFailure {
    fn from(error: VmIdentityError) -> Self {
        match error {
            VmIdentityError::Terminal => Self::Invariant,
            _ => Self::SystemLimit,
        }
    }
}

/// A preparation refusal which returns the exact unconsumed creation input.
#[must_use = "the creation request must be restored or retired"]
pub struct ResidentEtsCreatePreparationFailure {
    pub(crate) request: ResidentEtsCreateRequest,
    pub(crate) reason: ResidentEtsCreateFailure,
}

impl ResidentEtsCreatePreparationFailure {
    /// Recover the request and typed refusal.
    pub fn into_parts(self) -> (ResidentEtsCreateRequest, ResidentEtsCreateFailure) {
        (self.request, self.reason)
    }
}

/// One unpublished table draft whose exact public handle can be built before
/// directory publication.
#[must_use = "an unpublished ETS table must be committed, restored, or retired"]
pub struct ResidentEtsPreparedCreate {
    pub(crate) table: Arc<ResidentEtsTable>,
}

impl ResidentEtsPreparedCreate {
    /// Clone the exact handle shell which will identify this draft after
    /// publication.
    #[must_use]
    pub fn public_handle(&self) -> ResidentEtsPublicHandle {
        self.table.public_handle()
    }

    /// Inspect the unpublished table for transaction-local result building.
    #[must_use]
    pub fn table(&self) -> &Arc<ResidentEtsTable> {
        &self.table
    }
}

/// A directory refusal which returns the exact unpublished draft.
#[must_use = "the unpublished ETS table must be restored or retired"]
pub struct ResidentEtsCreateCommitFailure {
    pub(crate) prepared: ResidentEtsPreparedCreate,
    pub(crate) reason: ResidentEtsCreateFailure,
}

impl ResidentEtsCreateCommitFailure {
    /// Recover the draft and typed refusal.
    pub fn into_parts(self) -> (ResidentEtsPreparedCreate, ResidentEtsCreateFailure) {
        (self.prepared, self.reason)
    }
}
