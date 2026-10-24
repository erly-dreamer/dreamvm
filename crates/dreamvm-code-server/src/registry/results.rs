//! Result and error types returned by registry operations.

use std::sync::Arc;

use dreamvm_ir::DreamModule;
use dreamvm_loader::LoadedModuleInfo;
use erly_symbols::Atom;
use thiserror::Error;

use super::*;

// ---------------------------------------------------------------------------
// LoadResult
// ---------------------------------------------------------------------------

/// Outcome of loading a module into the code server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadResult {
    /// Module loaded as `curr`; no previous generation existed.
    Loaded,
    /// Module upgraded: previous `curr` promoted to `old`.
    ///
    /// The caller should consider running `soft_purge` on the old version
    /// when the old generation is no longer needed.
    Upgraded,
    /// Publication rejected because both callable generations or a pending
    /// candidate already occupy the available slots.
    NotPurged,
}

/// Why activation reservation or staging rejected a candidate.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum StageModuleError {
    /// VM shutdown closed this CodeServer to new activation claims.
    #[error("code server is closed")]
    CodeServerClosed,
    /// Reservation-side control storage could not be allocated.
    #[error("module activation reservation storage allocation failed")]
    ActivationStorage,
    /// The portable module image could not be activated for execution.
    #[error("module {module} contains an invalid executable image")]
    ActivationImage {
        /// Module whose portable image was rejected.
        module: Atom,
    },
    /// The portable module and durable metadata name different modules.
    #[error("module payload names {actual} but metadata names {expected}")]
    ModuleNameMismatch {
        /// Name supplied by durable loader metadata.
        expected: Atom,
        /// Name retained by the portable module.
        actual: Atom,
    },
    /// One atomic claim batch names the same module more than once.
    #[error("module activation batch contains duplicate module {module}")]
    DuplicateModule {
        /// Repeated module name.
        module: Atom,
    },
    /// Another out-of-lock activation claim owns this module's mutation lane.
    #[error("module {module} already has an activation reservation")]
    ActivationReserved {
        /// Reserved module name.
        module: Atom,
    },
    /// Native initialization is running for a generation whose state the
    /// claim validated.
    #[error("module {module} has an in-flight NIF load")]
    NifLoadInFlight {
        /// Module whose NIF state is changing outside the registry lock.
        module: Atom,
    },
    /// A committed generation has not finished its publication transaction.
    #[error("module {module} has a generation publication in flight")]
    PublicationInFlight {
        /// Module whose current publication must settle before reservation.
        module: Atom,
    },
    /// The module is loaded and carries OTP's sticky flag.
    #[error("module {module} resides in a sticky directory")]
    StickyDirectory {
        /// Loaded module whose sticky flag rejects replacement.
        module: Atom,
    },
    /// The old generation is still resident and must be purged first.
    #[error("old generation for module {module} has not been purged")]
    NotPurged {
        /// Module whose current and old callable slots are both occupied.
        module: Atom,
    },
    /// Another candidate is already awaiting an `on_load` decision.
    #[error("module {module} already has a pending candidate")]
    PendingCandidate {
        /// Module whose pending slot is occupied.
        module: Atom,
    },
    /// This code server has issued every candidate generation.
    #[error("staged-candidate generation space is exhausted for module {module}")]
    GenerationExhausted {
        /// Module that could otherwise have staged a candidate.
        module: Atom,
    },
}

/// Complete typed reason an atomic activation batch reserved no module.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ModuleActivationBatchReservationFailure {
    /// VM shutdown closed activation admission for the complete batch.
    #[error("code server is closed")]
    CodeServerClosed,
    /// Planning storage could not be allocated before reservation.
    #[error("module activation batch planning storage allocation failed")]
    ActivationStorage,
    /// Stable input-order failures found by the complete validation scan.
    #[error("module activation batch validation rejected one or more requested modules")]
    Rejected(Vec<StageModuleError>),
}

/// Batch reservation rejection retaining every requested portable owner.
#[doc(hidden)]
#[must_use = "retain this rejection until requested portable owners may be destroyed"]
pub struct ModuleActivationBatchReservationRejection {
    pub(super) failure: ModuleActivationBatchReservationFailure,
    pub(super) requested: Vec<(Arc<DreamModule>, LoadedModuleInfo, Option<LoadedFilename>)>,
}

impl ModuleActivationBatchReservationRejection {
    /// Complete typed batch validation result.
    #[must_use]
    pub fn failure(&self) -> &ModuleActivationBatchReservationFailure {
        &self.failure
    }

    /// Requested module names in stable input order.
    pub fn requested_modules(&self) -> impl ExactSizeIterator<Item = &Atom> {
        self.requested.iter().map(|(_, info, _)| &info.name)
    }

    /// Recover every requested preactivation owner in stable input order.
    pub fn into_requested(
        self,
    ) -> Vec<(Arc<DreamModule>, LoadedModuleInfo, Option<LoadedFilename>)> {
        self.requested
    }

    pub(super) fn into_single_error(self) -> StageModuleError {
        match self.failure {
            ModuleActivationBatchReservationFailure::CodeServerClosed => {
                StageModuleError::CodeServerClosed
            }
            ModuleActivationBatchReservationFailure::ActivationStorage => {
                StageModuleError::ActivationStorage
            }
            ModuleActivationBatchReservationFailure::Rejected(errors) => errors
                .into_iter()
                .next()
                .unwrap_or(StageModuleError::ActivationStorage),
        }
    }
}

impl std::fmt::Debug for ModuleActivationBatchReservationRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModuleActivationBatchReservationRejection")
            .field("failure", &self.failure)
            .field("requested_count", &self.requested.len())
            .finish_non_exhaustive()
    }
}

/// A prepared candidate no longer matches its private reservation record.
///
/// Ordinary code cannot construct this error. It reports a framework bug,
/// foreign CodeServer pairing, or internal lifecycle corruption.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum StageModuleInvariantError {
    /// Candidate belongs to another CodeServer.
    #[error("prepared activation candidate belongs to another code server")]
    ForeignCodeServer,
    /// Candidate's exact reservation no longer exists.
    #[error("prepared activation candidate has no matching reservation")]
    StaleReservation,
    /// Candidate's one-shot control already reached a terminal state.
    #[error("prepared activation candidate reservation is already terminal")]
    TerminalReservation,
    /// One prepared batch contains the same module more than once.
    #[error("prepared activation batch repeats module {module}")]
    DuplicateModule {
        /// Repeated module name.
        module: Atom,
    },
    /// The runtime could not reserve retirement capacity before publication.
    #[error("literal release queue storage could not be reserved")]
    LiteralReleaseStorage,
}

/// Rejected single-module stage retaining every prepared owner for
/// destruction after the CodeServer lock is released.
#[doc(hidden)]
#[must_use = "retain this rejection until after releasing the code-server lock"]
pub struct StageActivatedRejection {
    pub(super) error: StageModuleInvariantError,
    pub(super) _candidate: PreparedActivatedModuleCandidate,
}

impl StageActivatedRejection {
    /// Framework invariant that rejected the prepared owner.
    #[must_use]
    pub fn error(&self) -> &StageModuleInvariantError {
        &self.error
    }
}

impl std::fmt::Debug for StageActivatedRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StageActivatedRejection")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// Rejected hidden direct completion retaining the prepared owner for
/// destruction after the CodeServer lock is released.
///
/// This terminal exists only for VM-internal executable records that must not
/// enter pending, current, old, callable, native, NIF, or source state.
#[doc(hidden)]
#[must_use = "retain this rejection until after releasing the code-server lock"]
pub struct CompleteActivatedDirectRejection {
    pub(super) error: StageModuleInvariantError,
    pub(super) _candidate: PreparedActivatedModuleCandidate,
}

impl CompleteActivatedDirectRejection {
    /// Framework invariant that rejected the prepared owner.
    #[must_use]
    pub fn error(&self) -> &StageModuleInvariantError {
        &self.error
    }
}

impl std::fmt::Debug for CompleteActivatedDirectRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompleteActivatedDirectRejection")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// Rejected batch stage retaining every prepared owner for destruction after
/// the CodeServer lock is released.
#[doc(hidden)]
#[must_use = "retain this rejection until after releasing the code-server lock"]
pub struct StageActivatedBatchRejection {
    pub(super) error: StageModuleInvariantError,
    pub(super) _batch: PreparedActivatedModuleBatchCandidate,
}

impl StageActivatedBatchRejection {
    /// Framework invariant that rejected the prepared batch.
    #[must_use]
    pub fn error(&self) -> &StageModuleInvariantError {
        &self.error
    }
}

impl std::fmt::Debug for StageActivatedBatchRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StageActivatedBatchRejection")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// Exact pre-stage state for canonical `code:load_binary/3`.
///
/// This classifier exists so only the ordinary two-callable-slot case enters
/// OTP's destructive auto-purge protocol. A pending candidate and an
/// irreversible retiring generation remain distinct typed failures.
#[doc(hidden)]
#[derive(Debug)]
pub enum LoadBinaryStageState {
    /// The candidate may proceed to sticky validation and staging.
    Ready,
    /// An out-of-lock activation claim must finish before staging can mutate
    /// this module.
    ActivationReserved(ModuleActivationRetry),
    /// Current and ordinary old generations occupy both callable slots.
    OccupiedOld,
    /// Another candidate is awaiting its `on_load` decision.
    PendingCandidate,
    /// Another pre-claim purge attempt currently owns the old generation.
    PurgePending(CallableGenerationRetry),
    /// Another hard purge has irreversibly claimed the old generation.
    PurgeKilling(CallableGenerationRetry),
    /// A claimed purge completed, but admitted leases still retain old code.
    PurgeRetiring,
}

/// A staged-module token could not finalize its candidate.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum PendingModuleError {
    /// VM shutdown closed pending-candidate execution and publication.
    #[error("code server is closed")]
    CodeServerClosed,
    /// The module no longer has any staged candidate.
    #[error("module {module} has no pending candidate")]
    NoCandidate {
        /// Module with no staged candidate.
        module: Atom,
    },
    /// The pending candidate has no `on_load` function.
    #[error("module {module} has no pending on_load function")]
    NoOnLoad {
        /// Module whose pending candidate has no on-load entry.
        module: Atom,
    },
    /// The token belongs to another code server or an earlier candidate.
    #[error("staged-candidate token for module {module} is stale")]
    StaleCandidate {
        /// Module whose current candidate the token does not own.
        module: Atom,
    },
    /// The candidate is still running its NIF initialization callback.
    #[error("module {module} has a NIF load callback in flight")]
    NifLoadInFlight {
        /// Candidate that cannot commit until initialization finalizes.
        module: Atom,
    },
    /// The candidate's resource types could not enter the VM table.
    #[error("candidate for module {module} could not publish resource types: {source}")]
    ResourceType {
        /// Module whose candidate could not publish.
        module: Atom,
        /// Exact VM-local CREATE conflict.
        source: dreamvm_resources::NativeResourceOpenError,
    },
}

// ---------------------------------------------------------------------------
// RollbackResult
// ---------------------------------------------------------------------------

/// Outcome of [`CodeServer::rollback_to_old`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackResult {
    /// An `old` generation existed and was re-promoted to `curr`. The current
    /// (rolled-back) version was discarded.
    RolledBack,
    /// No `old` generation existed to roll back to (fresh first load, or the
    /// old generation was already purged). Nothing was changed; the caller must
    /// treat this as a failed rollback rather than silently proceeding.
    NoPriorGeneration,
    /// A hard purge has claimed the old generation and may have killed holders.
    /// Rollback cannot reopen or promote that generation.
    PurgeInProgress,
    /// An out-of-lock activation claim owns the module mutation lane.
    ActivationReserved,
}

/// Outcome of loading a linked, module-keyed Rustler registration.
///
/// The code server returns typed lifecycle state and leaves construction of
/// OTP-shaped terms to the interpreter boundary.
/// DREAM-native extensions use basename-keyed interception instead of this
/// compatibility result.
#[doc(hidden)]
pub enum ModuleNifLoadResult {
    /// The calling module has no module-keyed interception declaration.
    NotIntercepted,
    /// The exact generation was marked in-flight; run initialization and
    /// finalize the enclosed token.
    Started(ModuleNifLoadAttempt),
    /// The target generation already has the registration attached.
    Reload,
    /// A predecessor generation has a registration, but this Rustler surface
    /// has no upgrade callback.
    Upgrade,
    /// The call came from the old generation.
    OldCode,
    /// The module name is registered, but the executing module object is not
    /// any generation owned by this code server.
    UnknownGeneration,
    /// The declaration has no owned BIF, resource declaration, or callback.
    UnsupportedEmptyRegistration,
    /// An out-of-lock activation claim owns the module mutation lane.
    ActivationReserved(ModuleActivationRetry),
}

impl std::fmt::Debug for ModuleNifLoadResult {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Started(attempt) => formatter.debug_tuple("Started").field(attempt).finish(),
            Self::NotIntercepted => formatter.write_str("NotIntercepted"),
            Self::Reload => formatter.write_str("Reload"),
            Self::Upgrade => formatter.write_str("Upgrade"),
            Self::OldCode => formatter.write_str("OldCode"),
            Self::ActivationReserved(retry) => formatter
                .debug_tuple("ActivationReserved")
                .field(retry)
                .finish(),
            Self::UnknownGeneration => formatter.write_str("UnknownGeneration"),
            Self::UnsupportedEmptyRegistration => {
                formatter.write_str("UnsupportedEmptyRegistration")
            }
        }
    }
}

impl PartialEq for ModuleNifLoadResult {
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Started(_), Self::Started(_))
                | (Self::NotIntercepted, Self::NotIntercepted)
                | (Self::Reload, Self::Reload)
                | (Self::Upgrade, Self::Upgrade)
                | (Self::OldCode, Self::OldCode)
                | (Self::ActivationReserved(_), Self::ActivationReserved(_))
                | (Self::UnknownGeneration, Self::UnknownGeneration)
                | (
                    Self::UnsupportedEmptyRegistration,
                    Self::UnsupportedEmptyRegistration
                )
        )
    }
}

impl Eq for ModuleNifLoadResult {}

/// A module NIF load could not publish its exact generation state.
///
/// Rustler compatibility seam for module-keyed `init!` load emulation.
/// DREAM-native extensions use basename-keyed interception.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ModuleNifFinalizeError {
    /// The retained mutation permission no longer admits publication.
    #[error(transparent)]
    Permission(#[from] crate::CodePermissionRejection),
    /// The attempt no longer owns the generation slot it began against.
    #[error("module NIF load attempt for {module} is stale")]
    Stale {
        /// Module whose exact generation or attempt has changed.
        module: Atom,
    },
    /// CREATE found a resource type still searchable in this VM.
    #[error("module NIF load for {module} could not open its resource types: {source}")]
    ResourceType {
        /// Module whose resource registration failed.
        module: Atom,
        /// Exact VM-local resource-table conflict.
        source: dreamvm_resources::NativeResourceOpenError,
    },
}

/// Outcome of moving a module's current generation to old.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteResult {
    /// No current generation is loaded.
    NotLoaded,
    /// An old generation already occupies the slot and must be purged first.
    OldOccupied,
    /// The current generation has a NIF load callback in flight.
    NifLoadInFlight,
    /// An out-of-lock activation claim owns the module mutation lane.
    ActivationReserved,
    /// The complete current generation moved to old.
    Deleted,
}

// ---------------------------------------------------------------------------
// ModuleSnapshot -- plain-data crashdump snapshot of one module
// ---------------------------------------------------------------------------

/// A plain-data snapshot of a single loaded module for crashdump capture.
///
/// Produced by [`CodeServer::module_snapshot`] and converted to
/// `dreamvm_logging::crashdump::ModuleInfo` at the capture site. Kept in this
/// crate (rather than `dreamvm-logging`) so it can read `CodeServer` state
/// directly without a cross-dependency.
///
/// Mirrors the `=mod:<name>` section in an OTP `erl_crash.dump`, which carries
/// "Current size" and "Old size" in bytes.
#[derive(Debug, Clone)]
pub struct ModuleSnapshot {
    /// Module name atom string.
    pub name: String,
    /// Approximate current-generation code size in bytes, if loaded.
    ///
    /// Estimated as `instruction_count * size_of::<usize>()` (each IR
    /// instruction is one machine word on the 64-bit host).  An exact
    /// byte count would require retaining the raw `.beam` chunk length
    /// through the loader; this approximation gives operators a meaningful
    /// relative-size signal.
    pub current_size_bytes: Option<u64>,
    /// Approximate old-generation code size in bytes, if an old generation
    /// is present (awaiting purge).
    pub old_size_bytes: Option<u64>,
}
