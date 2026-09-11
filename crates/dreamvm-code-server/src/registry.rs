//! Module registry with current, old, and non-callable pending generations.
//!
//! Each registered module has at most two published generations and one
//! non-callable pending candidate:
//!
//! - `curr` (current): the version used for new MFA and external-fun calls.
//! - `old`: the previous version, retained until the purge protocol retires it.
//! - `pending`: a replacement awaiting its `on_load` result.
//!
//! Staging never changes the callable generations. A successful hook commits
//! the complete candidate, moving `curr` to `old` when necessary. A failed hook
//! drops only the candidate. Staging is rejected if a candidate is pending or
//! both callable slots are occupied; an old generation left by deletion does
//! not block the empty current slot. `CodeServer::load_module` keeps the
//! older immediate stage-and-commit behavior for callers without a hook
//! transaction.
//!
//! # Process-stack scanning
//!
//! Deciding which processes hold live frames in the old instance of a module
//! is the key step in `soft_purge` and `purge`. It cannot be answered from the
//! process table alone: a process's live frames are part of its interpreter
//! state, reachable only when the interpreter runs that process's slot. The
//! purge orchestrator in `dreamvm-interp` therefore asks every process to
//! perform a `check_process_code` frame scan, traps, and collects the results.
//! Before that scan, the code server changes the old callable record from
//! `Old` to `PurgePending`. A local-fun call that resolves to it receives a
//! wakeable retry instead of entering during the scan. Callable holders match
//! the opaque scan identity by code-server and generation identity; explicit
//! Direct holders use module object identity. A false soft scan aborts the
//! exact attempt and reopens old entry. A successful scan completes it. Hard
//! purge first claims the exact attempt as `PurgeKilling`, then signals the
//! holders and completes without reopening entry.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use dreamvm_ir::DreamModule;
use dreamvm_loader::LoadedModuleInfo;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ExitReason, ProcessTable, Signal};
use dreamvm_term::{FunClosure, VmIdentityDomain};
use erly_symbols::Atom;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Pid as ErlPid;
use thiserror::Error;

use crate::ActivatedExecutionModule;
#[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
use crate::activated_module::DefaultActivatedExecutionModuleBuildRejection;

// ---------------------------------------------------------------------------
// ModuleGeneration
// ---------------------------------------------------------------------------

/// Which module generation: current (primary) or old (awaiting purge).
///
/// OTP represents this with two code indices; DREAM uses an explicit enum for
/// clarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleGeneration {
    /// The active (primary) code version used for new calls.
    Current,
    /// The previous version, retained until purged.
    Old,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateGenerationCursor {
    Next(NonZeroU64),
    Exhausted,
}

impl CandidateGenerationCursor {
    const fn new() -> Self {
        Self::Next(NonZeroU64::MIN)
    }

    #[cfg(test)]
    const fn starting_at(next: NonZeroU64) -> Self {
        Self::Next(next)
    }

    fn issue(&mut self) -> Option<NonZeroU64> {
        let Self::Next(current) = *self else {
            return None;
        };
        *self = current
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .map(Self::Next)
            .unwrap_or(Self::Exhausted);
        Some(current)
    }

    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    fn can_issue(self, count: usize) -> bool {
        if count == 0 {
            return true;
        }
        let Self::Next(next) = self else {
            return false;
        };
        let Ok(count) = u64::try_from(count) else {
            return false;
        };
        count <= u64::MAX - next.get() + 1
    }
}

impl Drop for CodeServer {
    fn drop(&mut self) {
        self.close();
    }
}

// ---------------------------------------------------------------------------
// LoadedFilename
// ---------------------------------------------------------------------------

/// The loaded-from filename recorded for a module generation.
///
/// OTP's `loaded_filename()` type is `file:filename() | 'cover_compiled' |
/// 'preloaded'`. The filename is stored verbatim in the module database and
/// surfaced unchanged by `code:which/1` and `code:is_loaded/1`. Crucially, the
/// term type is preserved: a charlist path stays a charlist; an atom filename
/// stays an atom.
///
/// `Option<PathBuf>` alone could not represent this: an atom filename (for
/// example the `cover` tool's `code:load_binary(Mod, cover_compiled, Bin)`)
/// was coerced to a path string, so `code:which(Mod)` returned a charlist
/// where OTP returns the atom `cover_compiled`. That broke `cover`'s
/// `get_compiled_still_loaded`, which filters on
/// `code:which(Module) =:= cover_compiled`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedFilename {
    /// A filesystem path (a charlist in OTP, e.g. from `ensure_loaded` or a
    /// `code:load_binary/3` call whose `Filename` argument was a charlist).
    Path(PathBuf),
    /// An atom filename, preserved verbatim. OTP uses `cover_compiled`
    /// (the `cover` tool) and `preloaded`; user code may pass any atom to
    /// `code:load_binary/3`.
    Atom(String),
}

impl LoadedFilename {
    /// A reference to the static `preloaded` atom filename value.
    ///
    /// Used by `CodeServer::source_path` to return a borrowed `&LoadedFilename`
    /// for ERTS preloaded modules that have no heap-allocated `source_path` entry.
    pub(crate) fn preloaded_ref() -> &'static LoadedFilename {
        static PRELOADED: std::sync::OnceLock<LoadedFilename> = std::sync::OnceLock::new();
        PRELOADED.get_or_init(|| LoadedFilename::Atom("preloaded".to_owned()))
    }
}

// ---------------------------------------------------------------------------
// PendingModule
// ---------------------------------------------------------------------------

/// A module generation staged for `on_load` validation but not yet callable.
///
/// The executable module, durable loader metadata, and loaded filename stay in
/// one value so committing cannot publish a generation with mismatched
/// metadata. A pending module is visible only through
/// [`CodeServer::pending_module`]; current-module lookup and loaded-state
/// reporting deliberately ignore it.
#[derive(Debug)]
pub struct PendingModule {
    module: Arc<ActivatedExecutionModule>,
    /// Exact callable-generation record shared with every pending hook lease
    /// and later moved unchanged into current publication or failed purge.
    callable: Arc<CallableGenerationRecord>,
    info: LoadedModuleInfo,
    source_path: Option<LoadedFilename>,
    /// Module-keyed Rustler registration attached to this exact candidate.
    ///
    /// The declaration inventory is process-wide and immutable; whether it has
    /// been loaded is VM-local generation state and therefore travels with the
    /// candidate through commit or abort.
    nif: Option<ModuleNifBinding>,
    generation: NonZeroU64,
    on_load: Option<PendingOnLoadState>,
}

/// Registry state retained while a staged generation exposes an `on_load`
/// function but is not yet callable.
///
/// OTP keeps the prepared generation in `Module::on_load` after
/// `finish_after_on_load(Mod, false)`. The later
/// `purge_module(Mod, prepare_on_load)` transition moves that exact generation
/// into the purge slot. Recording the false result therefore must not discard
/// the pending candidate or prevent another direct on-load call in the
/// meantime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingOnLoadState {
    /// No `finish_after_on_load/2` call has recorded `Keep = false`.
    AwaitingResult,
    /// `Keep = false` cleared deferred publication state, but the exact
    /// candidate remains available for `prepare_on_load` purge.
    FailedAwaitingPurge,
}

/// One exact invocation owner for a pending `on_load` generation.
///
/// The lease is intentionally non-`Clone`. Each successful
/// `call_on_load_function(Mod)` acquisition creates a distinct lease while the
/// registry retains the single pending candidate. This matches OTP, which
/// permits more than one caller to enter the on-load function before a
/// successful finalization consumes the pending slot.
#[must_use = "a pending on-load execution lease must be retained through the invocation"]
pub struct PendingOnLoadExecutionLease {
    record: Arc<CallableGenerationRecord>,
    entry_ip: usize,
    code_server_id: u64,
    generation: NonZeroU64,
}

impl PendingOnLoadExecutionLease {
    /// Borrow the exact activated generation admitted for this invocation.
    #[must_use]
    pub fn module(&self) -> &ActivatedExecutionModule {
        &self.record.module
    }

    /// Entry instruction of the candidate's validated zero-arity hook.
    #[must_use]
    pub fn entry_ip(&self) -> usize {
        self.entry_ip
    }
}

impl std::fmt::Debug for PendingOnLoadExecutionLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingOnLoadExecutionLease")
            .field("module", &self.record.module.module().module_name())
            .field("code_server", &self.code_server_id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl PendingModule {
    /// Borrow the executable candidate for a read-only query.
    ///
    /// An `on_load` runner obtains its direct execution owner through
    /// [`CodeServer::acquire_pending_for_on_load`] and the exact staged token.
    pub fn module(&self) -> &ActivatedExecutionModule {
        &self.module
    }

    /// The candidate's durable loaded-generation metadata.
    pub fn info(&self) -> &LoadedModuleInfo {
        &self.info
    }

    /// The candidate's loaded-from filename, preserving path-versus-atom type.
    pub fn source_path(&self) -> Option<&LoadedFilename> {
        self.source_path.as_ref()
    }

    /// Current on-load protocol state, when this candidate has a hook.
    #[must_use]
    pub fn on_load_state(&self) -> Option<PendingOnLoadState> {
        self.on_load
    }
}

/// Exclusive authority to finalize one staged candidate.
///
/// Tokens are intentionally non-`Clone`: the load coordinator transfers the
/// one finalization capability to the `on_load` transaction. A token is scoped
/// to its originating code server and candidate generation, so a late result
/// from an aborted candidate cannot commit or abort a newer candidate for the
/// same module.
#[must_use = "a staged candidate remains pending until its token is committed or aborted"]
pub struct StagedModuleToken {
    module: Atom,
    code_server_id: u64,
    generation: NonZeroU64,
}

impl StagedModuleToken {
    /// Module whose candidate this token owns.
    pub fn module(&self) -> &Atom {
        &self.module
    }
}

impl std::fmt::Debug for StagedModuleToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedModuleToken")
            .field("module", &self.module)
            .finish_non_exhaustive()
    }
}

const ACTIVATION_RESERVED: u8 = 0;
const ACTIVATION_ABORTED: u8 = 1;
const ACTIVATION_COMPLETED: u8 = 2;

/// Terminal state of one out-of-lock module activation reservation.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleActivationResolution {
    /// The claim or prepared candidate was abandoned before staging.
    Aborted,
    /// The complete activated generation entered the pending slot.
    Completed,
}

#[derive(Debug)]
struct ModuleActivationControl {
    state: AtomicU8,
    resolved: tokio::sync::watch::Sender<Option<ModuleActivationResolution>>,
}

impl ModuleActivationControl {
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    fn new() -> Self {
        let (resolved, _) = tokio::sync::watch::channel(None);
        Self {
            state: AtomicU8::new(ACTIVATION_RESERVED),
            resolved,
        }
    }

    fn resolution(&self) -> Option<ModuleActivationResolution> {
        match self.state.load(Ordering::Acquire) {
            ACTIVATION_RESERVED => None,
            ACTIVATION_ABORTED => Some(ModuleActivationResolution::Aborted),
            ACTIVATION_COMPLETED => Some(ModuleActivationResolution::Completed),
            _ => unreachable!("module activation control has a closed state set"),
        }
    }

    fn resolve(&self, resolution: ModuleActivationResolution) -> bool {
        let target = match resolution {
            ModuleActivationResolution::Aborted => ACTIVATION_ABORTED,
            ModuleActivationResolution::Completed => ACTIVATION_COMPLETED,
        };
        let changed = self
            .state
            .compare_exchange(
                ACTIVATION_RESERVED,
                target,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        if changed {
            self.resolved.send_replace(Some(resolution));
        }
        changed
    }
}

#[cfg(test)]
std::thread_local! {
    static MODULE_ACTIVATION_RETRY_PROBE_RESOLUTION: std::cell::Cell<Option<ModuleActivationResolution>> =
        const { std::cell::Cell::new(None) };
}

/// Wakeable observation of one exact module activation reservation.
///
/// This value owns no portable or activated module state and grants no stage
/// authority. A rejected same-module mutator may wait and retry after the
/// claim either aborts or installs its complete pending candidate.
#[doc(hidden)]
#[derive(Clone)]
pub struct ModuleActivationRetry {
    control: Arc<ModuleActivationControl>,
    resolution: tokio::sync::watch::Receiver<Option<ModuleActivationResolution>>,
}

impl ModuleActivationRetry {
    /// Wait until the exact reservation reaches one terminal state.
    pub async fn wait(mut self) -> ModuleActivationResolution {
        loop {
            if let Some(resolution) = *self.resolution.borrow_and_update() {
                return resolution;
            }
            if self.resolution.changed().await.is_err() {
                return self
                    .control
                    .resolution()
                    .unwrap_or(ModuleActivationResolution::Aborted);
            }
        }
    }

    /// Observe a terminal already published by the claim or stage operation.
    #[must_use]
    pub fn current_resolution(&self) -> Option<ModuleActivationResolution> {
        self.control.resolution()
    }
}

impl std::fmt::Debug for ModuleActivationRetry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModuleActivationRetry")
            .field("resolution", &self.current_resolution())
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct ModuleActivationReservation {
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    generation: NonZeroU64,
    control: Arc<ModuleActivationControl>,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
struct ModuleActivationClaimPayload {
    module: Arc<DreamModule>,
    info: LoadedModuleInfo,
    source_path: Option<LoadedFilename>,
}

/// Exact VM construction pair retained by CodeServer and every external
/// activation claim.
///
/// The scheduler Environment is the sole production join point for these
/// existing owners. Keeping the pair private prevents an activation caller
/// from substituting another VM's atom table after reservation.
#[derive(Clone)]
struct CodeServerVmDomain {
    identity: VmIdentityDomain,
    atoms: Arc<dreamvm_atom_table::AtomTable>,
}

impl CodeServerVmDomain {
    fn identity(&self) -> &VmIdentityDomain {
        // Retaining the atom table is part of this paired capability even in
        // a build where module activation is not selected.
        let _ = &self.atoms;
        &self.identity
    }
}

/// Exclusive out-of-lock activation authority for one reserved module load.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "dropping a module activation claim aborts its reservation"]
pub struct ModuleActivationClaim {
    module_name: Atom,
    domain: CodeServerVmDomain,
    code_server_id: NonZeroU64,
    generation: NonZeroU64,
    control: Arc<ModuleActivationControl>,
    payload: Option<ModuleActivationClaimPayload>,
    activated: Option<Arc<ActivatedExecutionModule>>,
    owns_reservation: bool,
}

/// Unforgeable witness that the exact claim invoked wrapper preparation.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
pub(crate) struct ModuleActivationBindingAuthority {
    _private: (),
}

/// Why an exact claim could not prepare its activated executable owner.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ModuleActivationFailure {
    /// The reservation was aborted by shutdown or explicit cancellation.
    #[error("the module activation reservation is already {resolution:?}")]
    TerminalReservation {
        /// Terminal state observed before or after preparation.
        resolution: ModuleActivationResolution,
    },
    /// Caller supplied a scheduler term lease from another VM.
    #[error("the scheduler term lease belongs to another VM")]
    ForeignVmLease,
    /// Exact activation scratch or retained storage could not be reserved.
    #[error("module activation storage allocation failed")]
    Allocation,
    /// Destination VM atom admission failed.
    #[error("destination atom admission failed")]
    AtomResolution(#[from] dreamvm_atom_table::AtomTableError),
    /// Destination atom admission did not validate against the exact table.
    #[error("destination atom admission returned an invalid packed identity")]
    AtomIdentity,
    /// The portable term image could not activate in the destination VM.
    #[error("portable module term activation failed: {0}")]
    Literal(dreamvm_term::ModuleLiteralActivationRejection<ModuleActivationAtomImageError>),
}

/// The complete atom image did not contain an identity reached by its term
/// image. Lowering closes this set before activation, so this reports an IR
/// construction invariant rather than destination atom-table failure.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[error("portable module atom image is missing {atom}")]
pub struct ModuleActivationAtomImageError {
    atom: Atom,
}

/// Allocation-complete activated owner for one exact reserved generation.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "dropping a prepared activated candidate aborts its reservation"]
pub struct PreparedActivatedModuleCandidate {
    module_name: Atom,
    code_server_id: NonZeroU64,
    generation: NonZeroU64,
    control: Arc<ModuleActivationControl>,
    activated: Option<Arc<ActivatedExecutionModule>>,
    info: Option<LoadedModuleInfo>,
    source_path: Option<Option<LoadedFilename>>,
    owns_reservation: bool,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl PreparedActivatedModuleCandidate {
    pub(crate) fn take_activated_for_binding(&mut self) -> Arc<ActivatedExecutionModule> {
        self.activated
            .take()
            .expect("a prepared activation candidate retains its exact wrapper")
    }
}

/// Complete all-or-none set of reserved module activation claims.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "dropping an activation batch aborts every reserved member"]
pub struct ModuleActivationBatchClaim {
    claims: Vec<ModuleActivationClaim>,
    prepared: Vec<PreparedActivatedModuleCandidate>,
    tokens: Vec<StagedModuleToken>,
}

/// Complete allocation-ready set for one atomic pending-stage operation.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "dropping a prepared activation batch aborts every member"]
pub struct PreparedActivatedModuleBatchCandidate {
    candidates: Vec<PreparedActivatedModuleCandidate>,
    tokens: Vec<StagedModuleToken>,
}

/// Fully activated batch whose final stage container is already allocated.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "dropping an activated batch aborts every member"]
pub struct ActivatedModuleBatchClaim {
    candidates: Vec<PreparedActivatedModuleCandidate>,
    tokens: Vec<StagedModuleToken>,
}

/// Why complete batch activation did not reach its infallible conversion.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ModuleActivationBatchPreparationFailure {
    /// One member rejected destination activation.
    #[error(transparent)]
    Activation(#[from] ModuleActivationFailure),
    /// Private batch state was incomplete after every activation succeeded.
    #[error("module activation batch retained an incomplete private member")]
    IncompleteClaim,
}

/// Failed batch activation retaining every raw or activated owner.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "retain this rejection to retain or explicitly abort the batch owners"]
pub struct ModuleActivationBatchPreparationRejection {
    failure: ModuleActivationBatchPreparationFailure,
    batch: ModuleActivationBatchClaim,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl ModuleActivationBatchPreparationRejection {
    /// Typed reason the complete batch did not activate.
    #[must_use]
    pub fn failure(&self) -> &ModuleActivationBatchPreparationFailure {
        &self.failure
    }

    /// Recover the complete batch owner for explicit abort or inspection.
    pub fn into_batch(self) -> ModuleActivationBatchClaim {
        self.batch
    }

    /// Recover the typed failure and the complete batch for exact retirement.
    pub fn into_failure_and_batch(
        self,
    ) -> (
        ModuleActivationBatchPreparationFailure,
        ModuleActivationBatchClaim,
    ) {
        (self.failure, self.batch)
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl std::fmt::Debug for ModuleActivationBatchPreparationRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModuleActivationBatchPreparationRejection")
            .field("failure", &self.failure)
            .finish_non_exhaustive()
    }
}

/// A claim cannot become allocation-complete before activation succeeds.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Error, PartialEq, Eq)]
#[error("the module activation claim has no complete activated owner")]
pub struct ModuleActivationNotPrepared;

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl ModuleActivationClaim {
    fn map_build_rejection(
        rejection: crate::activated_module::ActivatedExecutionModuleBuildRejection,
    ) -> ModuleActivationFailure {
        match rejection {
            crate::activated_module::ActivatedExecutionModuleBuildRejection::Allocation => {
                ModuleActivationFailure::Allocation
            }
            crate::activated_module::ActivatedExecutionModuleBuildRejection::SourceVmMismatch => {
                ModuleActivationFailure::ForeignVmLease
            }
            crate::activated_module::ActivatedExecutionModuleBuildRejection::AtomIdentity
            | crate::activated_module::ActivatedExecutionModuleBuildRejection::SourceActivationMismatch
            | crate::activated_module::ActivatedExecutionModuleBuildRejection::AtomImageArity {
                ..
            }
            | crate::activated_module::ActivatedExecutionModuleBuildRejection::LiteralImageArity {
                ..
            } => ModuleActivationFailure::AtomIdentity,
        }
    }

    fn ensure_preparation_open(&self) -> Result<(), ModuleActivationFailure> {
        match self.control.resolution() {
            None => Ok(()),
            Some(resolution) => Err(ModuleActivationFailure::TerminalReservation { resolution }),
        }
    }

    #[allow(clippy::result_large_err)]
    fn try_into_prepared(
        mut self,
    ) -> Result<PreparedActivatedModuleCandidate, ModuleActivationClaim> {
        let Some(activated) = self.activated.take() else {
            return Err(self);
        };
        let Some(payload) = self.payload.take() else {
            self.activated = Some(activated);
            return Err(self);
        };
        self.owns_reservation = false;
        Ok(PreparedActivatedModuleCandidate {
            module_name: self.module_name.clone(),
            code_server_id: self.code_server_id,
            generation: self.generation,
            control: Arc::clone(&self.control),
            activated: Some(activated),
            info: Some(payload.info),
            source_path: Some(payload.source_path),
            owns_reservation: true,
        })
    }

    /// Module name whose load this claim reserves.
    #[must_use]
    pub fn module(&self) -> &Atom {
        &self.module_name
    }

    /// Activate the claim-owned portable image in its exact VM.
    ///
    /// The claim supplies the stored module to both atom and literal
    /// activation. Callers provide only the lexical scheduler term lease; the
    /// claim retains the exact VM atom-admission table selected at CodeServer
    /// construction, so independently prepared same-arity data cannot be
    /// paired with this reservation.
    ///
    /// # Errors
    ///
    /// Returns the exact terminal-reservation, foreign-VM, allocation, atom,
    /// or portable-literal activation failure without publishing a candidate.
    ///
    /// # Panics
    ///
    /// Panics if crate-private claim state was transferred or prepared twice.
    pub fn prepare_activation(
        &mut self,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), ModuleActivationFailure> {
        assert!(
            self.owns_reservation,
            "a transferred module activation claim cannot prepare"
        );
        assert!(
            self.activated.is_none(),
            "a module activation claim prepares at most once"
        );
        self.ensure_preparation_open()?;
        if !lease.belongs_to_vm(self.domain.identity()) {
            return Err(ModuleActivationFailure::ForeignVmLease);
        }
        let payload = self
            .payload
            .as_ref()
            .expect("a live activation claim retains its portable module");

        let mut atom_resolver = HashMap::new();
        atom_resolver
            .try_reserve(payload.module.atom_image.len())
            .map_err(|_| ModuleActivationFailure::Allocation)?;
        let mut activated_atoms = Vec::new();
        activated_atoms
            .try_reserve_exact(payload.module.atom_image.len())
            .map_err(|_| ModuleActivationFailure::Allocation)?;
        for canonical in payload.module.atom_image.iter() {
            let activated = self.domain.atoms.intern(canonical.as_str())?;
            if activated.atom() != canonical
                || self.domain.atoms.by_index(activated.clone()).as_deref()
                    != Some(canonical.as_str())
            {
                return Err(ModuleActivationFailure::AtomIdentity);
            }
            activated_atoms.push(activated.clone());
            atom_resolver.insert(canonical.clone(), activated);
        }
        if activated_atoms.capacity() != payload.module.atom_image.len() {
            return Err(ModuleActivationFailure::Allocation);
        }

        let local_fun_count = payload
            .module
            .literal_image
            .iter()
            .filter(|entry| matches!(entry, dreamvm_ir::PortableModuleTermRef::LocalFun(_)))
            .count();
        let mut local_funs = Vec::new();
        local_funs
            .try_reserve_exact(local_fun_count)
            .map_err(|_| ModuleActivationFailure::Allocation)?;
        for entry in payload.module.literal_image.iter() {
            if let dreamvm_ir::PortableModuleTermRef::LocalFun(fun) = entry {
                local_funs.push(dreamvm_term::ModuleLiteralLocalFun::new(
                    fun.module.clone(),
                    fun.function.clone(),
                    fun.arity,
                    fun.fun_label,
                    fun.index,
                    fun.old_index,
                    fun.old_uniq,
                    fun.new_uniq,
                ));
            }
        }

        let mut inputs = Vec::new();
        inputs
            .try_reserve_exact(payload.module.literal_image.len())
            .map_err(|_| ModuleActivationFailure::Allocation)?;
        let mut next_local_fun = 0usize;
        for entry in payload.module.literal_image.iter() {
            match entry {
                dreamvm_ir::PortableModuleTermRef::Etf(term) => {
                    inputs.push(dreamvm_term::ModuleLiteralInput::etf(term));
                }
                dreamvm_ir::PortableModuleTermRef::LocalFun(_) => {
                    inputs.push(dreamvm_term::ModuleLiteralInput::local_fun(
                        &local_funs[next_local_fun],
                    ));
                    next_local_fun += 1;
                }
            }
        }
        let literals = lease
            .activate_module_literal_image(
                &inputs,
                dreamvm_term::ModuleLiteralActivationIdentity::new(
                    self.code_server_id,
                    self.generation,
                ),
                |atom: Atom| {
                    atom_resolver
                        .get(&atom)
                        .cloned()
                        .ok_or(ModuleActivationAtomImageError { atom })
                },
            )
            .map_err(ModuleActivationFailure::Literal)?;
        let activated = crate::activated_module::ActivatedExecutionModule::prepare_candidate(
            ModuleActivationBindingAuthority { _private: () },
            self.domain.identity(),
            self.code_server_id,
            self.generation,
            Arc::clone(&payload.module),
            activated_atoms,
            literals,
        )
        .map_err(Self::map_build_rejection)?;
        self.ensure_preparation_open()?;
        self.activated = Some(activated);
        Ok(())
    }

    /// Consume a successfully activated claim into its allocation-complete
    /// pending-stage candidate.
    ///
    /// # Errors
    ///
    /// Returns [`ModuleActivationNotPrepared`] when activation did not
    /// complete successfully on this claim.
    pub fn into_prepared(
        self,
    ) -> Result<PreparedActivatedModuleCandidate, ModuleActivationNotPrepared> {
        self.try_into_prepared()
            .map_err(|_claim| ModuleActivationNotPrepared)
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl Drop for ModuleActivationClaim {
    fn drop(&mut self) {
        if self.owns_reservation {
            self.control.resolve(ModuleActivationResolution::Aborted);
        }
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl Drop for PreparedActivatedModuleCandidate {
    fn drop(&mut self) {
        if self.owns_reservation {
            self.control.resolve(ModuleActivationResolution::Aborted);
        }
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl ModuleActivationBatchClaim {
    /// Activate every reserved member outside the CodeServer lock.
    ///
    /// Failure returns every claim in an owner-bearing rejection. Success
    /// fills only containers allocated during reservation and returns a
    /// typestate whose final conversion is infallible.
    ///
    /// # Errors
    ///
    /// Returns an owner-bearing rejection when any member fails activation or
    /// the private batch state is incomplete.
    pub fn prepare_all(
        mut self,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<ActivatedModuleBatchClaim, ModuleActivationBatchPreparationRejection> {
        for claim in &mut self.claims {
            if let Err(error) = claim.prepare_activation(lease) {
                return Err(ModuleActivationBatchPreparationRejection {
                    failure: ModuleActivationBatchPreparationFailure::Activation(error),
                    batch: self,
                });
            }
        }

        while let Some(claim) = self.claims.pop() {
            match claim.try_into_prepared() {
                Ok(candidate) => self.prepared.push(candidate),
                Err(claim) => {
                    self.claims.push(claim);
                    return Err(ModuleActivationBatchPreparationRejection {
                        failure: ModuleActivationBatchPreparationFailure::IncompleteClaim,
                        batch: self,
                    });
                }
            }
        }
        self.prepared.reverse();
        Ok(ActivatedModuleBatchClaim {
            candidates: self.prepared,
            tokens: self.tokens,
        })
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl ActivatedModuleBatchClaim {
    /// Move the allocation-complete activated batch into final stage authority.
    ///
    /// This operation performs no validation, allocation, or fallible work.
    pub fn into_prepared(self) -> PreparedActivatedModuleBatchCandidate {
        PreparedActivatedModuleBatchCandidate {
            candidates: self.candidates,
            tokens: self.tokens,
        }
    }
}

// Native committed-generation authority.

/// Code-server-owned lifecycle of one sealed native-capable generation.
///
/// This value is maintainer diagnostics only. It carries no generation
/// identity and grants no access to the retained module or seal.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommittedGenerationLifecycle {
    /// The generation is the callable current version.
    Current,
    /// The generation is retained as old code.
    Old,
    /// The generation was discarded by rollback or failed post-load work.
    Replaced,
    /// Purge has closed new use and is retiring the generation.
    Purging,
    /// The generation is terminal and cannot authorize native work.
    Retired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenerationRecordState {
    Prepared,
    Abandoned,
    Sealed(CommittedGenerationLifecycle),
}

#[derive(Debug)]
struct GenerationLifecycleState {
    state: GenerationRecordState,
    revision: u64,
    revision_exhausted: bool,
}

struct NativeGenerationAuthority {
    _service: dreamvm_native_code::NativeCodeCodeServerWitness,
}

struct GenerationRecord {
    authority: Arc<NativeGenerationAuthority>,
    _generation: NonZeroU64,
    module: Arc<ActivatedExecutionModule>,
    lifecycle: Mutex<GenerationLifecycleState>,
}

impl std::fmt::Debug for GenerationRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GenerationRecord")
            .field("lifecycle", &self.snapshot())
            .finish_non_exhaustive()
    }
}

impl GenerationRecord {
    fn prepared(
        authority: Arc<NativeGenerationAuthority>,
        generation: NonZeroU64,
        module: Arc<ActivatedExecutionModule>,
    ) -> Self {
        Self {
            authority,
            _generation: generation,
            module,
            lifecycle: Mutex::new(GenerationLifecycleState {
                state: GenerationRecordState::Prepared,
                revision: 0,
                revision_exhausted: false,
            }),
        }
    }

    fn seal_current(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            lifecycle.state,
            GenerationRecordState::Prepared,
            "only one prepared generation record can be sealed"
        );
        lifecycle.revision = 1;
        lifecycle.state = GenerationRecordState::Sealed(CommittedGenerationLifecycle::Current);
    }

    fn abandon_prepared(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if lifecycle.state == GenerationRecordState::Prepared {
            lifecycle.state = GenerationRecordState::Abandoned;
        }
    }

    fn is_prepared(&self) -> bool {
        self.lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state
            == GenerationRecordState::Prepared
    }

    fn transition(&self, next: CommittedGenerationLifecycle) -> bool {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let legal = matches!(
            (lifecycle.state, next),
            (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Current),
                CommittedGenerationLifecycle::Old | CommittedGenerationLifecycle::Replaced
            ) | (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Old),
                CommittedGenerationLifecycle::Current | CommittedGenerationLifecycle::Purging
            ) | (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Replaced),
                CommittedGenerationLifecycle::Retired
            ) | (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Purging),
                CommittedGenerationLifecycle::Retired
            )
        );
        if !legal {
            return lifecycle.state
                == GenerationRecordState::Sealed(CommittedGenerationLifecycle::Retired)
                && next == CommittedGenerationLifecycle::Retired;
        }
        let Some(revision) = lifecycle.revision.checked_add(1) else {
            lifecycle.revision_exhausted = true;
            lifecycle.state = GenerationRecordState::Sealed(CommittedGenerationLifecycle::Retired);
            return false;
        };
        lifecycle.revision = revision;
        lifecycle.state = GenerationRecordState::Sealed(next);
        true
    }

    fn snapshot(&self) -> CommittedGenerationSnapshot {
        let lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = match lifecycle.state {
            GenerationRecordState::Prepared | GenerationRecordState::Abandoned => None,
            GenerationRecordState::Sealed(state) => Some(state),
        };
        CommittedGenerationSnapshot {
            state,
            revision: lifecycle.revision,
            revision_exhausted: lifecycle.revision_exhausted,
        }
    }
}

/// The sole durable native capability for one completely published generation.
///
/// The value is retained privately by the code-server generation slot. It is
/// deliberately non-`Clone`, exposes no module or identity query, and has no
/// public take-by-name path. Later binding work must receive an exact
/// postcommit generation lease rather than reconstructing this value.
struct CommittedGenerationSeal {
    record: Arc<GenerationRecord>,
}

impl std::fmt::Debug for CommittedGenerationSeal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommittedGenerationSeal")
            .field("lifecycle", &self.record.snapshot())
            .finish_non_exhaustive()
    }
}

impl Drop for CommittedGenerationSeal {
    fn drop(&mut self) {
        let state = self.record.snapshot().state;
        match state {
            Some(CommittedGenerationLifecycle::Current)
            | Some(CommittedGenerationLifecycle::Old) => {
                let intermediate = if state == Some(CommittedGenerationLifecycle::Old) {
                    CommittedGenerationLifecycle::Purging
                } else {
                    CommittedGenerationLifecycle::Replaced
                };
                if self.record.transition(intermediate) {
                    let _ = self
                        .record
                        .transition(CommittedGenerationLifecycle::Retired);
                }
            }
            Some(CommittedGenerationLifecycle::Replaced)
            | Some(CommittedGenerationLifecycle::Purging) => {
                let _ = self
                    .record
                    .transition(CommittedGenerationLifecycle::Retired);
            }
            Some(CommittedGenerationLifecycle::Retired) | None => {}
        }
    }
}

/// Value-only maintainer snapshot of one retained committed generation.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommittedGenerationSnapshot {
    /// Current lifecycle, or `None` before the postcommit seal point.
    pub state: Option<CommittedGenerationLifecycle>,
    /// Checked route/lifecycle revision. It never wraps.
    pub revision: u64,
    /// Whether a requested transition exhausted the revision space and closed
    /// the capability instead of wrapping.
    pub revision_exhausted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenerationReservationState {
    Reserved,
    NativeServiceDisabled,
    GenerationExhausted,
}

struct ReservedGenerationRecord {
    module: Atom,
    record: Arc<GenerationRecord>,
}

struct GenerationReceiptRecord {
    module: Atom,
    record: Weak<GenerationRecord>,
}

struct PreparedStagedCommit {
    interception_module: String,
    vsn: Option<String>,
    opened_pending_resource_types: bool,
}

/// Allocation-complete CodeServer side of one joined generation publication.
///
/// This value retains the sole mutable CodeServer borrow. Dropping it before
/// commit reverses any pending resource publication and aborts every exact
/// staged token. Its commit methods only move preallocated values.
#[doc(hidden)]
#[must_use = "dropping a prepared generation publication aborts its staged cohort"]
pub struct PreparedGenerationPublication<'a> {
    server: &'a mut CodeServer,
    tokens: Option<Vec<StagedModuleToken>>,
    prepared_commits: Option<Vec<PreparedStagedCommit>>,
    generation_records: Option<Vec<ReservedGenerationRecord>>,
    receipt: Option<GenerationCommitReceipt>,
    results: Option<Vec<LoadResult>>,
}

impl PreparedGenerationPublication<'_> {
    fn commit_inner(&mut self) -> (Vec<LoadResult>, GenerationCommitReceipt) {
        let tokens = self
            .tokens
            .take()
            .expect("a prepared generation publication commits once");
        let prepared_commits = self
            .prepared_commits
            .take()
            .expect("a prepared generation publication retains its metadata");
        let generation_records = self
            .generation_records
            .take()
            .expect("a prepared generation publication retains native records");
        let mut results = self
            .results
            .take()
            .expect("a prepared generation publication retains result capacity");
        for (index, (token, prepared)) in tokens.into_iter().zip(prepared_commits).enumerate() {
            let native_record = generation_records.get(index).map(|reserved| {
                debug_assert_eq!(reserved.module, token.module);
                &reserved.record
            });
            results.push(self.server.commit_prepared_staged_module(
                token,
                prepared,
                native_record,
                None,
            ));
        }
        drop(generation_records);
        let receipt = self
            .receipt
            .take()
            .expect("a prepared generation publication retains its receipt");
        (results, receipt)
    }

    /// Commit callable current while returning its exact postcommit receipt.
    pub fn commit(mut self) -> (Vec<LoadResult>, GenerationCommitReceipt) {
        self.commit_inner()
    }

    /// Commit callable current and seal its exact native generation records.
    ///
    /// Preparation validated the whole batch and retained the CodeServer
    /// borrow, so neither step allocates, retries, or observes an intervening
    /// mutation.
    pub fn commit_and_seal(mut self) -> (Vec<LoadResult>, GenerationSealCompletion) {
        let (results, receipt) = self.commit_inner();
        let completion = self
            .server
            .finish_prevalidated_generation_publication(receipt);
        (results, completion)
    }
}

impl Drop for PreparedGenerationPublication<'_> {
    fn drop(&mut self) {
        let Some(tokens) = self.tokens.take() else {
            return;
        };
        let prepared = self
            .prepared_commits
            .take()
            .expect("an uncommitted publication retains rollback metadata");
        for (token, prepared) in tokens.iter().zip(&prepared) {
            self.server
                .roll_back_staged_commit_preparation(token, prepared);
        }
        self.server.terminalize_failed_publication_batch(&tokens);
    }
}

// Interpreter callable-generation authority.

/// The lifecycle of one code-server-owned callable generation slot.
///
/// This is maintainer observation only. It grants neither the retained module
/// nor a lease.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallableGenerationLifecycle {
    /// New local and external fun calls may enter this current generation.
    Current,
    /// Local funs with this generation's logical identity may still enter.
    Old,
    /// A purge has closed new entry while process-code scanning is in flight.
    PurgePending,
    /// A hard purge claimed the exact old slot and may terminate holders.
    PurgeKilling,
    /// Hard purge is terminal, but admitted holders still drain the old slot.
    PurgeRetiring,
}

/// Detached observation of one code-server-owned callable generation.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallableGenerationSnapshot {
    /// Code server that minted this generation.
    pub code_server: NonZeroU64,
    /// Nonwrapping staged-generation identity.
    pub generation: NonZeroU64,
    /// Current, old, pending, killing, or retiring lifecycle projection.
    pub lifecycle: CallableGenerationLifecycle,
    /// Activations that currently retain a lease.
    pub live_leases: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CallableGenerationIdentity {
    code_server: NonZeroU64,
    generation: NonZeroU64,
}

/// Immutable owner of one exact callable module generation.
///
/// The code server retains the registry Arc. Each admitted activation receives
/// one additional Arc inside [`CallableGenerationLease`]. A raw module owner,
/// module name, or digest cannot reconstruct this record.
struct CallableGenerationRecord {
    identity: CallableGenerationIdentity,
    module: Arc<ActivatedExecutionModule>,
}

impl std::fmt::Debug for CallableGenerationRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallableGenerationRecord")
            .field("module", &self.module.module().module_name())
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

/// One exact callable generation's admission of one activation.
///
/// The lease is move-only and never exposes its generation record or registry
/// owner. Its module projection is borrowed for interpreter dispatch. The
/// projection does not grant a callable lease, and a source guard keeps it out
/// of raw-owner construction and caches.
#[doc(hidden)]
#[must_use = "an admitted activation must retain its callable-generation lease"]
pub struct CallableGenerationLease {
    record: Arc<CallableGenerationRecord>,
}

impl CallableGenerationLease {
    /// Borrow the exact module this activation may execute.
    pub fn module(&self) -> &ActivatedExecutionModule {
        &self.record.module
    }
}

impl std::fmt::Debug for CallableGenerationLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallableGenerationLease")
            .field("module", &self.record.module.module().module_name())
            .finish_non_exhaustive()
    }
}

/// Move-only identity used solely to scan process holders for one old module.
///
/// The retained module owner and generation identity are private. Callers can
/// only compare Direct module identity or a callable lease, so this CPC bridge
/// cannot mint execution authority, expose an `Arc`, or become a module cache.
#[doc(hidden)]
pub struct OldCodeScanIdentity {
    identity: CallableGenerationIdentity,
    module: Arc<ActivatedExecutionModule>,
}

impl OldCodeScanIdentity {
    /// Whether a Direct holder names the exact old module object.
    pub fn matches_direct_module(&self, module: &ActivatedExecutionModule) -> bool {
        std::ptr::eq(self.module.as_ref(), module)
    }

    /// Whether `lease` belongs to this exact code server and generation.
    pub fn matches_callable_lease(&self, lease: &CallableGenerationLease) -> bool {
        self.identity == lease.record.identity
    }

    /// Whether a pending on-load execution lease belongs to this exact
    /// generation after the rejected candidate moved into the old purge lane.
    pub fn matches_pending_on_load_lease(&self, lease: &PendingOnLoadExecutionLease) -> bool {
        self.identity == lease.record.identity
    }
}

impl std::fmt::Debug for OldCodeScanIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OldCodeScanIdentity")
            .field("module", &self.module.module().module_name())
            .finish_non_exhaustive()
    }
}

/// Result of resolving one local closure through the code-server registry.
#[doc(hidden)]
#[derive(Debug)]
pub enum CallableGenerationAdmission {
    /// The exact current or old generation admitted this activation.
    Callable(CallableGenerationLease),
    /// Purge scan closed old-generation entry; suspend and retry after wakeup.
    Pending(CallableGenerationRetry),
    /// A current module exists but neither callable generation owns this fun.
    Unloaded,
    /// The defining module has no current generation.
    NoModule,
}

/// Terminal result observed by a fun call suspended on a pending purge.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallablePurgeResolution {
    /// Soft purge aborted; retry may enter the restored old generation.
    Aborted,
    /// Purge completed; retry must resolve again and cannot enter the old slot.
    Completed,
}

/// Wakeable retry proof returned instead of a lease during pending purge.
///
/// It owns no module or callable record.
#[doc(hidden)]
#[derive(Debug)]
pub struct CallableGenerationRetry {
    resolution: tokio::sync::watch::Receiver<Option<CallablePurgeResolution>>,
    control: Arc<CallablePurgeControl>,
}

impl CallableGenerationRetry {
    /// Wait until the purge aborts or completes.
    pub async fn wait(mut self) -> CallablePurgeResolution {
        loop {
            if let Some(resolution) = *self.resolution.borrow_and_update() {
                return resolution;
            }
            if self.resolution.changed().await.is_err() {
                // The sender lives in the pending registry slot and always
                // publishes a terminal value before leaving it.
                return CallablePurgeResolution::Completed;
            }
        }
    }

    /// Observe an already-published terminal without consuming the retry.
    #[doc(hidden)]
    pub fn current_resolution(&self) -> Option<CallablePurgeResolution> {
        *self.resolution.borrow()
    }

    /// Wake `notify` when this exact purge attempt becomes terminal.
    #[doc(hidden)]
    pub fn notify_on_resolution(&self, notify: Arc<tokio::sync::Notify>) {
        self.control
            .resolution_waiters
            .lock()
            .expect("callable purge waiters are not poisoned")
            .push(Arc::downgrade(&notify));
        if self.control.current().is_some() {
            notify.notify_one();
        }
    }
}

/// Exact non-cloneable token for one old-generation purge attempt.
#[doc(hidden)]
#[derive(Debug)]
pub struct CallablePurgeToken {
    module: Atom,
    code_server: NonZeroU64,
    generation: NonZeroU64,
    attempt: NonZeroU64,
    control: Arc<CallablePurgeControl>,
}

impl CallablePurgeToken {
    /// Whether this token names the module argument of a terminal purge call.
    #[doc(hidden)]
    pub fn matches_module(&self, module: &Atom) -> bool {
        &self.module == module
    }
}

impl Drop for CallablePurgeToken {
    fn drop(&mut self) {
        if !self.control.resolve(CallablePurgeResolution::Aborted) {
            // Once hard purge claims the slot, reopening admission would let a
            // new activation enter after holders may already have been killed.
            // Abandonment therefore closes logically. A later code-server
            // mutation clears the physical old slot only after every admitted
            // lease has drained.
            self.control.resolve(CallablePurgeResolution::Completed);
        }
    }
}

/// Result of preparing an old generation for purge.
#[doc(hidden)]
#[derive(Debug)]
pub enum PrepareCallablePurge {
    /// An out-of-lock module activation claim owns the mutation lane.
    ActivationReserved(ModuleActivationRetry),
    /// The module has no old generation.
    NoOldGeneration,
    /// Another purge attempt already closed entry to this old generation.
    AlreadyPending(CallableGenerationRetry),
    /// Another hard purge already claimed this old generation.
    AlreadyKilling(CallableGenerationRetry),
    /// This server exhausted its nonwrapping purge-attempt identity space.
    AttemptIdentityExhausted,
    /// New old-generation fun entry is closed until this attempt terminates.
    Prepared(CallablePurgeToken),
}

/// Why an old-generation purge token could not drive a terminal transition.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CallablePurgeTokenError {
    /// The token was issued by another CodeServer.
    #[error("the callable purge token belongs to another code server")]
    ForeignCodeServer,
    /// The old slot no longer carries this exact generation and purge attempt.
    #[error("the callable purge token is stale")]
    Stale,
}

/// Why a failed `on_load` candidate could not enter hard-purge preparation.
///
/// The operation is module-keyed because OTP's `prepare_on_load` BIF resolves
/// `Module::on_load` under the global code-operation permission. Rejection is
/// detected before the new attempt changes the pending candidate, old lane,
/// or purge-attempt cursor. A previous abandoned token may first have its
/// already-terminal lane change physically reconciled.
#[doc(hidden)]
#[derive(Debug, Clone, Error)]
pub enum PrepareFailedOnLoadPurgeError {
    /// VM shutdown closed the code server to new operations.
    #[error("code server is closed")]
    CodeServerClosed,
    /// An out-of-lock activation claim owns this module's mutation lane.
    #[error("module {module} has an activation reservation")]
    ActivationReserved {
        /// Reserved module name.
        module: Atom,
        /// Exact lock-held reservation observation.
        retry: ModuleActivationRetry,
    },
    /// The module name is neither logically registered nor preloaded.
    #[error("module {module} is not registered")]
    NoModule {
        /// Module name that has no live code-server registration.
        module: Atom,
    },
    /// The module no longer has the failed pending candidate.
    #[error("module {module} has no pending candidate")]
    NoCandidate {
        /// Module whose candidate is absent or was already moved.
        module: Atom,
    },
    /// The pending candidate has no `on_load` entry.
    #[error("module {module} has no pending on_load function")]
    NoOnLoad {
        /// Module whose pending candidate is not an on-load generation.
        module: Atom,
    },
    /// `finish_after_on_load(Mod, false)` has not rejected the candidate.
    #[error("pending on_load candidate for module {module} has not failed")]
    NotFailed {
        /// Module whose candidate still awaits an on-load result.
        module: Atom,
    },
    /// The candidate still has an out-of-lock NIF initialization callback.
    #[error("pending on_load candidate for module {module} has a NIF load in flight")]
    NifLoadInFlight {
        /// Module whose pending NIF state is not terminal.
        module: Atom,
    },
    /// Another purge operation already owns the visible old lane.
    #[error("module {module} already has a purge in progress")]
    PurgeInProgress {
        /// Module whose old lane cannot be displaced safely.
        module: Atom,
    },
    /// This server exhausted its nonwrapping purge-attempt identity space.
    #[error("callable purge attempt identity space is exhausted")]
    AttemptIdentityExhausted,
}

impl PartialEq for PrepareFailedOnLoadPurgeError {
    fn eq(&self, other: &Self) -> bool {
        use PrepareFailedOnLoadPurgeError as Error;

        match (self, other) {
            (Error::CodeServerClosed, Error::CodeServerClosed)
            | (Error::AttemptIdentityExhausted, Error::AttemptIdentityExhausted) => true,
            (
                Error::ActivationReserved { module: left, .. },
                Error::ActivationReserved { module: right, .. },
            )
            | (Error::NoModule { module: left }, Error::NoModule { module: right })
            | (Error::NoCandidate { module: left }, Error::NoCandidate { module: right })
            | (Error::NoOnLoad { module: left }, Error::NoOnLoad { module: right })
            | (Error::NotFailed { module: left }, Error::NotFailed { module: right })
            | (Error::NifLoadInFlight { module: left }, Error::NifLoadInFlight { module: right })
            | (Error::PurgeInProgress { module: left }, Error::PurgeInProgress { module: right }) => {
                left == right
            }
            _ => false,
        }
    }
}

impl Eq for PrepareFailedOnLoadPurgeError {}

#[derive(Debug)]
enum CallableOldGeneration {
    Old(Arc<CallableGenerationRecord>),
    PurgePending {
        record: Arc<CallableGenerationRecord>,
        attempt: NonZeroU64,
        control: Arc<CallablePurgeControl>,
    },
    PurgeKilling {
        record: Arc<CallableGenerationRecord>,
        attempt: NonZeroU64,
        control: Arc<CallablePurgeControl>,
    },
}

/// Complete old-generation lane displaced by `prepare_on_load`.
///
/// OTP retains this as `purge_state.saved_old` while the rejected on-load
/// generation temporarily occupies `Module::old`. DREAM keeps every piece of
/// generation-coupled registry state together so completion cannot restore
/// code with mismatched metadata or authority.
#[derive(Debug)]
struct SavedOldGeneration {
    module: Option<Arc<ActivatedExecutionModule>>,
    info: Option<LoadedModuleInfo>,
    source_path: Option<LoadedFilename>,
    nif: Option<ModuleNifBinding>,
    native_generation_record: Option<Arc<GenerationRecord>>,
    native_generation: Option<CommittedGenerationSeal>,
    callable: Option<CallableOldGeneration>,
}

const CALLABLE_PURGE_PENDING: u8 = 0;
const CALLABLE_PURGE_KILLING: u8 = 1;
const CALLABLE_PURGE_ABORTED: u8 = 2;
const CALLABLE_PURGE_COMPLETED: u8 = 3;

#[derive(Debug)]
struct CallablePurgeControl {
    state: AtomicU8,
    resolution: tokio::sync::watch::Sender<Option<CallablePurgeResolution>>,
    resolution_waiters: Mutex<Vec<Weak<tokio::sync::Notify>>>,
}

impl CallablePurgeControl {
    fn new() -> Self {
        let (resolution, _) = tokio::sync::watch::channel(None);
        Self {
            state: AtomicU8::new(CALLABLE_PURGE_PENDING),
            resolution,
            resolution_waiters: Mutex::new(Vec::new()),
        }
    }

    fn current(&self) -> Option<CallablePurgeResolution> {
        match self.state.load(Ordering::Acquire) {
            CALLABLE_PURGE_PENDING | CALLABLE_PURGE_KILLING => None,
            CALLABLE_PURGE_ABORTED => Some(CallablePurgeResolution::Aborted),
            CALLABLE_PURGE_COMPLETED => Some(CallablePurgeResolution::Completed),
            _ => unreachable!("the private callable purge state is closed"),
        }
    }

    fn resolve(&self, resolution: CallablePurgeResolution) -> bool {
        let terminal = match resolution {
            CallablePurgeResolution::Aborted => CALLABLE_PURGE_ABORTED,
            CallablePurgeResolution::Completed => CALLABLE_PURGE_COMPLETED,
        };
        let transitioned = match resolution {
            CallablePurgeResolution::Aborted => self
                .state
                .compare_exchange(
                    CALLABLE_PURGE_PENDING,
                    terminal,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok(),
            CallablePurgeResolution::Completed => {
                let mut state = self.state.load(Ordering::Acquire);
                loop {
                    if !matches!(state, CALLABLE_PURGE_PENDING | CALLABLE_PURGE_KILLING) {
                        break false;
                    }
                    match self.state.compare_exchange(
                        state,
                        terminal,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => break true,
                        Err(actual) => state = actual,
                    }
                }
            }
        };
        if !transitioned {
            return false;
        }
        self.resolution.send_replace(Some(resolution));
        self.resolution_waiters
            .lock()
            .expect("callable purge waiters are not poisoned")
            .retain(|waiter| {
                let Some(waiter) = waiter.upgrade() else {
                    return false;
                };
                waiter.notify_one();
                true
            });
        true
    }

    fn claim_killing(&self) -> bool {
        self.state
            .compare_exchange(
                CALLABLE_PURGE_PENDING,
                CALLABLE_PURGE_KILLING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

impl CallableOldGeneration {
    fn record(&self) -> &Arc<CallableGenerationRecord> {
        match self {
            Self::Old(record)
            | Self::PurgePending { record, .. }
            | Self::PurgeKilling { record, .. } => record,
        }
    }

    fn lifecycle(&self) -> CallableGenerationLifecycle {
        match self {
            Self::Old(_) => CallableGenerationLifecycle::Old,
            Self::PurgePending { control, .. }
                if control.current() == Some(CallablePurgeResolution::Aborted) =>
            {
                CallableGenerationLifecycle::Old
            }
            Self::PurgePending { .. } => CallableGenerationLifecycle::PurgePending,
            Self::PurgeKilling { control, .. }
                if control.current() == Some(CallablePurgeResolution::Completed) =>
            {
                CallableGenerationLifecycle::PurgeRetiring
            }
            Self::PurgeKilling { .. } => CallableGenerationLifecycle::PurgeKilling,
        }
    }

    fn is_retiring(&self) -> bool {
        matches!(
            self,
            Self::PurgeKilling { control, .. }
                if control.current() == Some(CallablePurgeResolution::Completed)
        )
    }

    fn has_live_leases(&self) -> bool {
        Arc::strong_count(self.record()) > 1
    }

    fn is_logically_resident(&self) -> bool {
        !self.is_retiring() || self.has_live_leases()
    }

    fn restore_to_current(self) -> Arc<CallableGenerationRecord> {
        match self {
            Self::Old(record) => record,
            Self::PurgePending {
                record, control, ..
            } => {
                control.resolve(CallablePurgeResolution::Aborted);
                record
            }
            Self::PurgeKilling { .. } => {
                unreachable!("a claimed hard purge cannot restore old code to current")
            }
        }
    }
}

/// Exact non-cloneable receipt retained from code-server commit through the
/// scheduler's dispatch, generation, and epoch publication steps.
///
/// The code server owns every prepared record in its exact module slot; the
/// receipt carries only weak one-shot references, so it cannot pin a torn-down
/// server. Dropping the receipt terminalizes each still-prepared record without
/// changing the already committed interpreter generation. Only
/// [`CodeServer::finish_generation_publication`] can consume it into durable
/// seals, and that operation first validates the complete batch before
/// installing any member.
#[doc(hidden)]
#[must_use = "dropping the receipt leaves the committed generation native-incapable"]
pub struct GenerationCommitReceipt {
    code_server_id: u64,
    state: GenerationReservationState,
    records: Vec<GenerationReceiptRecord>,
}

impl std::fmt::Debug for GenerationCommitReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GenerationCommitReceipt")
            .field("state", &self.state)
            .field("generations", &self.records.len())
            .finish_non_exhaustive()
    }
}

impl Drop for GenerationCommitReceipt {
    fn drop(&mut self) {
        for prepared in &self.records {
            if let Some(record) = prepared.record.upgrade() {
                record.abandon_prepared();
            }
        }
    }
}

/// Typed result of consuming one exact postcommit generation receipt.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationSealCompletion {
    /// Every reserved generation was sealed as one all-or-none batch.
    Sealed {
        /// Number of exact generation records installed.
        generations: usize,
    },
    /// This VM has no native-code service and therefore mints no seals.
    NativeServiceDisabled,
    /// Native generation identity was exhausted before interpreter mutation.
    GenerationExhausted,
}

/// An exact postcommit receipt could not be consumed.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum GenerationSealError {
    /// The receipt belongs to another code server.
    #[error("generation commit receipt belongs to another code server")]
    ForeignReceipt,
    /// A committed generation changed before the complete publication point.
    #[error("committed generation for module {module} changed before sealing")]
    StaleGeneration {
        /// Module whose exact current generation no longer matches.
        module: Atom,
    },
    /// One batch named the same module more than once.
    #[error("generation publication batch contains duplicate module {module}")]
    DuplicateModule {
        /// Duplicated module name.
        module: Atom,
    },
    /// A later activation claim owns one module in this receipt.
    #[error("module {module} has an activation reservation")]
    ActivationReserved {
        /// Module whose postcommit publication must finish before reloading.
        module: Atom,
    },
}

/// A publication-aware staged commit could not complete.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum GenerationCommitError {
    /// Ordinary staged-candidate validation or NIF publication failed.
    #[error(transparent)]
    Pending(#[from] PendingModuleError),
    /// One atomic batch named the same staged module more than once.
    #[error("generation publication batch contains duplicate module {module}")]
    DuplicateModule {
        /// Duplicated module name.
        module: Atom,
    },
}

// ---------------------------------------------------------------------------
// ModuleEntry
// ---------------------------------------------------------------------------

/// A registered module's callable generations and pending candidate.
///
/// At most one `curr` and one `old` may exist simultaneously.
/// The activated owner lets the code server and interpreter share one exact
/// VM-qualified generation
/// to share a reference without copying.
#[derive(Debug)]
pub struct ModuleEntry {
    /// The module name atom.
    pub name: Atom,
    /// Current (active) generation.
    curr: Option<Arc<ActivatedExecutionModule>>,
    /// Old generation awaiting purge.
    old: Option<Arc<ActivatedExecutionModule>>,
    /// Durable format metadata for `curr`.
    ///
    /// Symmetric with `curr`: updated in step with `curr` on every load/upgrade.
    pub info: Option<LoadedModuleInfo>,
    /// Durable format metadata for `old`.
    ///
    /// Symmetric with `old`: set when `curr` is promoted to `old`, cleared when
    /// `old` is purged, and restored to `info` on rollback.
    pub info_old: Option<LoadedModuleInfo>,
    /// The loaded-from filename for the current generation.
    ///
    /// Used by `code:is_loaded/1` to return the OTP-shaped `{file, Filename}`
    /// shape. `None` for modules with no recorded filename (boot-preloaded
    /// modules), which surface as `preloaded`.
    ///
    /// OTP stores this in the module database as `{Mod, File}` where `File` is
    /// the absolute path (a charlist), or an atom such as `preloaded` or
    /// `cover_compiled`. The [`LoadedFilename`] variant preserves the term type
    /// so `code:which/1` returns a charlist for paths and an atom for atoms.
    pub source_path: Option<LoadedFilename>,
    /// The loaded-from filename recorded for the `old` generation.
    ///
    /// Symmetric with `source_path` the way `info_old` is symmetric with
    /// `info`: set when `curr` is promoted to `old` (carrying that generation's
    /// recorded filename), cleared when `old` is purged, and restored to
    /// `source_path` on a rollback (`on_load` Keep=false or `rollback_to_old`).
    /// Without this, a rolled-back module reports the newer filename through
    /// `code:is_loaded/1` while running the older code, so the active
    /// generation and the reported filename diverge.
    pub source_path_old: Option<LoadedFilename>,
    /// Module-keyed Rustler registration loaded for `curr`.
    nif: Option<ModuleNifBinding>,
    /// Module-keyed Rustler registration loaded for `old`.
    nif_old: Option<ModuleNifBinding>,
    /// Exact code-server-owned native record for `curr`, including a prepared
    /// record whose sole receipt has not reached the postcommit seal point.
    native_generation_record: Option<Arc<GenerationRecord>>,
    /// Exact native record retained with `old`.
    native_generation_record_old: Option<Arc<GenerationRecord>>,
    /// Sole unissued native generation capability for `curr`, when this VM
    /// has a native-code service and the complete publication transaction
    /// reached its postcommit seal point.
    native_generation: Option<CommittedGenerationSeal>,
    /// Native generation capability retained with the exact `old` module.
    native_generation_old: Option<CommittedGenerationSeal>,
    /// Sole callable authority for the exact `curr` generation.
    ///
    /// Unlike the native seal this exists in every VM, including one with no
    /// native-code service: interpreter execution is what it admits. It is
    /// moved, never re-minted, when the generation changes slot, and
    /// dropping it retires the generation, so an entry or code server that
    /// goes away cannot leave callable authority behind.
    callable: Option<Arc<CallableGenerationRecord>>,
    /// Callable authority retained with the exact `old` module.
    callable_old: Option<CallableOldGeneration>,
    /// Candidate generation awaiting an `on_load` decision.
    ///
    /// Kept private so callers cannot publish or discard a candidate without
    /// using the code server's stage/commit/abort transaction.
    pending: Option<PendingModule>,
    /// Ordinary old lane displaced while a failed on-load candidate is purged.
    ///
    /// `Some` is also meaningful when every saved field is empty: it marks
    /// that the visible old lane is the rejected candidate and must not be
    /// confused with an ordinary old generation.
    saved_old_during_on_load_purge: Option<SavedOldGeneration>,
    /// Invisible out-of-lock activation reservation for this module name.
    ///
    /// Portable and activated owners remain in the external claim or
    /// prepared candidate. The registry retains only scalar identity and the
    /// shared one-shot terminal control.
    activation_reservation: Option<ModuleActivationReservation>,
}

impl ModuleEntry {
    fn new(name: Atom) -> Self {
        Self {
            name,
            curr: None,
            old: None,
            info: None,
            info_old: None,
            source_path: None,
            source_path_old: None,
            nif: None,
            nif_old: None,
            native_generation_record: None,
            native_generation_record_old: None,
            native_generation: None,
            native_generation_old: None,
            callable: None,
            callable_old: None,
            pending: None,
            saved_old_during_on_load_purge: None,
            activation_reservation: None,
        }
    }

    fn has_generation(&self) -> bool {
        self.curr.is_some() || self.old.is_some() || self.pending.is_some()
    }

    /// Borrow the current executable generation without acquiring authority
    /// to retain or execute it.
    #[must_use]
    pub fn current_module(&self) -> Option<&ActivatedExecutionModule> {
        self.curr.as_deref()
    }

    /// Borrow the old executable generation without acquiring authority to
    /// retain or execute it.
    #[must_use]
    pub fn old_module(&self) -> Option<&ActivatedExecutionModule> {
        self.old.as_deref()
    }

    /// Each callable record names exactly the generation in its own slot.
    ///
    /// Debug-only and cheap: a slot that drifted out of step with its owner
    /// would let one generation's retirement close another's authority, which
    /// is the one way this bookkeeping can go wrong silently.
    fn debug_assert_callable_pairing(&self) {
        debug_assert!(
            self.callable.as_ref().is_none_or(|record| self
                .curr
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &record.module))),
            "the current callable record must name the current generation"
        );
        debug_assert!(
            self.callable_old.as_ref().is_none_or(|generation| self
                .old
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &generation.record().module))),
            "the old callable record must name the old generation"
        );
    }

    fn take_old_lane(&mut self) -> SavedOldGeneration {
        SavedOldGeneration {
            module: self.old.take(),
            info: self.info_old.take(),
            source_path: self.source_path_old.take(),
            nif: self.nif_old.take(),
            native_generation_record: self.native_generation_record_old.take(),
            native_generation: self.native_generation_old.take(),
            callable: self.callable_old.take(),
        }
    }

    fn restore_old_lane(&mut self, saved: SavedOldGeneration) {
        self.old = saved.module;
        self.info_old = saved.info;
        self.source_path_old = saved.source_path;
        self.nif_old = saved.nif;
        self.native_generation_record_old = saved.native_generation_record;
        self.native_generation_old = saved.native_generation;
        self.callable_old = saved.callable;
        self.debug_assert_callable_pairing();
    }

    fn restore_failed_on_load_candidate(
        &mut self,
        record: Arc<CallableGenerationRecord>,
        saved_old: SavedOldGeneration,
    ) {
        let module = self
            .old
            .take()
            .expect("a failed on-load purge retains its candidate owner");
        debug_assert!(Arc::ptr_eq(&module, &record.module));
        let info = self
            .info_old
            .take()
            .expect("a failed on-load purge retains candidate metadata");
        let source_path = self.source_path_old.take();
        let nif = self.nif_old.take();
        debug_assert!(self.native_generation_record_old.is_none());
        debug_assert!(self.native_generation_old.is_none());
        self.native_generation_record_old = None;
        self.native_generation_old = None;
        self.pending = Some(PendingModule {
            module,
            callable: Arc::clone(&record),
            info,
            source_path,
            nif,
            generation: record.identity.generation,
            on_load: Some(PendingOnLoadState::FailedAwaitingPurge),
        });
        self.restore_old_lane(saved_old);
    }
}

/// Module-keyed native state attached to one exact code generation.
#[derive(Debug, Clone)]
enum ModuleNifBinding {
    /// A callback is running without the code-server lock.
    Loading { attempt_id: u64 },
    /// Registration committed for this generation.
    Loaded {
        resources: Arc<dreamvm_resources::NativeResourceSet>,
        searchable: bool,
    },
}

impl ModuleNifBinding {
    fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    fn publish_resource_types(
        &mut self,
    ) -> Result<bool, dreamvm_resources::NativeResourceOpenError> {
        if let Self::Loaded {
            resources,
            searchable,
        } = self
            && !*searchable
        {
            resources.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)?;
            *searchable = true;
            return Ok(true);
        }
        Ok(false)
    }

    fn unlink_resource_types(&mut self) {
        if let Self::Loaded {
            resources,
            searchable,
        } = self
            && *searchable
        {
            resources.unlink_resource_types();
            *searchable = false;
        }
    }
}

enum ModuleNifLoadTarget {
    Pending {
        generation: NonZeroU64,
    },
    Current {
        module: Arc<ActivatedExecutionModule>,
    },
}

/// Exclusive authority to finalize one module-generation NIF load attempt.
///
/// The token is non-`Clone` and scoped to its code server, exact generation,
/// and monotonic attempt. A callback runs without the registry lock; this token
/// prevents a late result from publishing into a replacement generation.
///
/// Rustler compatibility seam. DREAM-native extensions are assembled through
/// basename-keyed interception and do not begin module-keyed NIF loads.
#[doc(hidden)]
#[must_use = "a begun module NIF load remains in-flight until finalized"]
pub struct ModuleNifLoadAttempt {
    module: Atom,
    code_server_id: u64,
    attempt_id: u64,
    target: ModuleNifLoadTarget,
    interception: &'static crate::nif_interception::ModuleNifInterception,
}

impl ModuleNifLoadAttempt {
    /// BEAM module whose exact generation this attempt targets.
    pub fn module(&self) -> &'static str {
        self.interception.module
    }

    /// Linked native crate that owns the registration inventory.
    pub fn native_impl(&self) -> &'static str {
        self.interception.native_impl
    }

    /// Optional Rustler load callback for this declaration.
    pub fn load_callback(&self) -> Option<crate::nif_interception::ModuleNifLoadCallback> {
        self.interception.load
    }

    /// Optional source-free Rustler load callback for selected execution.
    pub fn selected_load_callback(
        &self,
    ) -> Option<crate::nif_interception::SelectedModuleNifLoadCallback> {
        crate::nif_interception::selected_module_load_callback(self.interception)
    }
}

impl std::fmt::Debug for ModuleNifLoadAttempt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModuleNifLoadAttempt")
            .field("module", &self.module)
            .field("attempt_id", &self.attempt_id)
            .finish_non_exhaustive()
    }
}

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
    /// Immediate load rejected because both callable generations or a pending
    /// candidate already occupy the available slots.
    ///
    /// OTP's occupied-old case is `{error, not_purged}`. The compatibility API
    /// uses the same result while a staged transaction is in progress.
    NotPurged,
}

/// Why [`CodeServer::stage_module`] rejected a candidate.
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
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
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
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "retain this rejection until requested portable owners may be destroyed"]
pub struct ModuleActivationBatchReservationRejection {
    failure: ModuleActivationBatchReservationFailure,
    requested: Vec<(Arc<DreamModule>, LoadedModuleInfo, Option<LoadedFilename>)>,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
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

    fn into_single_error(self) -> StageModuleError {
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

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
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
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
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
}

/// Rejected single-module stage retaining every prepared owner for
/// destruction after the CodeServer lock is released.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "retain this rejection until after releasing the code-server lock"]
pub struct StageActivatedRejection {
    error: StageModuleInvariantError,
    _candidate: PreparedActivatedModuleCandidate,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl StageActivatedRejection {
    /// Framework invariant that rejected the prepared owner.
    #[must_use]
    pub fn error(&self) -> &StageModuleInvariantError {
        &self.error
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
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
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "retain this rejection until after releasing the code-server lock"]
pub struct CompleteActivatedDirectRejection {
    error: StageModuleInvariantError,
    _candidate: PreparedActivatedModuleCandidate,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl CompleteActivatedDirectRejection {
    /// Framework invariant that rejected the prepared owner.
    #[must_use]
    pub fn error(&self) -> &StageModuleInvariantError {
        &self.error
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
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
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
#[must_use = "retain this rejection until after releasing the code-server lock"]
pub struct StageActivatedBatchRejection {
    error: StageModuleInvariantError,
    _batch: PreparedActivatedModuleBatchCandidate,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl StageActivatedBatchRejection {
    /// Framework invariant that rejected the prepared batch.
    #[must_use]
    pub fn error(&self) -> &StageModuleInvariantError {
        &self.error
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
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

// ---------------------------------------------------------------------------
// CodeServer
// ---------------------------------------------------------------------------

static NEXT_CODE_SERVER_ID: AtomicU64 = AtomicU64::new(1);

/// The DREAM code server: current/old module registry with pending candidates.
///
/// # Concurrency
///
/// `CodeServer` itself carries no interior mutability or locking: it is a plain
/// `HashMap<Atom, ModuleEntry>` whose generations retain exact activated
/// execution owners with small [`LoadedModuleInfo`] values. Under the
/// multi-scheduler runtime the
/// scheduler threads share one instance as `Arc<Mutex<CodeServer>>` on the
/// shared environment, and the mutex serialises every load, purge, rollback,
/// and finish-after-on-load, matching OTP's global staging model where code
/// loading flips a single active code index. The mutex is held only for the
/// operation, never across a scheduler slot.
///
/// Ordinary MFA dispatch resolves through a per-slot module-table snapshot; a
/// load or reload installs into that table with a copy-on-write swap. Local and
/// external fun entry instead locks the code server briefly to admit the exact
/// current or old generation and move a lease into the interpreter activation.
/// That lease stays in the structural execution owner across frames, higher-
/// order continuations, catches, and suspension. Purge admission and terminal
/// transitions use the same registry mutex, so no scan can race a new old-fun
/// activation through the pending window.
pub struct CodeServer {
    /// Map from module name atom to entry (current + old + pending).
    modules: HashMap<Atom, ModuleEntry>,

    /// Exact VM identity and atom-admission pair for every activated
    /// generation in this registry.
    domain: CodeServerVmDomain,

    /// Idempotent shutdown gate for out-of-lock activation claims.
    closed: bool,

    /// Opaque resource identity shared by generations committed in this VM.
    ///
    /// Native allocations retain their exact generation set while this token
    /// distinguishes otherwise-identical registrations in another VM hosted
    /// by the same process.
    native_resource_domain: Arc<dreamvm_resources::NativeResourceDomain>,

    /// Identity that prevents a token minted by another VM's code server from
    /// finalizing this server's candidate.
    code_server_id: u64,

    /// Nonwrapping candidate generation within this code server.
    candidate_generation: CandidateGenerationCursor,

    /// Monotonic identity for callbacks that temporarily release this lock.
    next_module_nif_attempt: u64,

    /// Nonwrapping identity for old-generation purge attempts.
    callable_purge_attempt: CandidateGenerationCursor,

    /// Exact construction pairing for this VM's optional native-code service.
    ///
    /// `None` means this interpreter-only code server can never reserve or
    /// mint a committed-generation seal.
    native_generation_authority: Option<Arc<NativeGenerationAuthority>>,

    /// Next nonzero committed-generation identity reserved by this server.
    /// Exhaustion disables later native seals without invalidating interpreter
    /// publication; the counter never wraps or reuses an abandoned identity.
    next_native_generation: u64,

    /// The set of modules flagged sticky.
    ///
    /// OTP tracks stickiness per module as `{{sticky, M}, true}` records
    /// inserted by `code:stick_dir/1` (one per `.beam` in the directory) and
    /// removed by `code:unstick_dir/1`. A loaded module in a sticky directory
    /// cannot be reloaded by an ordinary `code:load_*` without an explicit
    /// unstick (the OTP kernel ships the preloaded and kernel/stdlib dirs
    /// sticky). DREAM mirrors the per-module flag here; `is_sticky/1` is
    /// `module_loaded(M) andalso flag_set(M)`.
    sticky_modules: HashSet<Atom>,

    /// Modules that are known to be preloaded in ERTS (their bytecode is
    /// embedded in the VM, not loaded from disk).
    ///
    /// OTP's `code:is_loaded/1` returns `{file, preloaded}` for these modules.
    /// In DREAM, their BIFs are dispatched natively and their Erlang wrapper
    /// bytecode is lowered lazily, so they are not initially registered via
    /// `load_module/2`. The `preloaded_set` lets `is_loaded/1` and
    /// `all_loaded/0` report them correctly; the scheduler separately seeds
    /// their decoded exports for `function_exported/3`.
    ///
    /// Populated at startup by the scheduler when the OTP root is discovered
    /// (the ERTS preloaded module list is fixed at compile time per OTP
    /// version).
    preloaded_set: HashSet<Atom>,

    /// The native NIF-package interceptions observed at load, keyed by package
    /// (`crate::nif_interception::NifInterception::package`).
    ///
    /// Populated when an intercepted module's `.beam` commits: the
    /// interception is announced once and recorded here for introspection via
    /// [`CodeServer::observed_nif_interceptions`].
    observed_nif_interceptions: HashSet<&'static str>,
}

impl CodeServer {
    /// This code server's identity as it is stamped onto every generation it
    /// publishes.
    ///
    /// `NEXT_CODE_SERVER_ID` starts at one, so the identity is always nonzero.
    fn code_server_identity(&self) -> NonZeroU64 {
        NonZeroU64::new(self.code_server_id).expect("code server ids start at one")
    }

    /// Exact VM identity domain shared by every executable generation.
    #[doc(hidden)]
    #[must_use]
    pub fn vm_identity_domain(&self) -> &VmIdentityDomain {
        self.domain.identity()
    }

    /// Close activation admission and abort every outstanding reservation.
    ///
    /// Repeated closure is a no-op. Claim and retry owners may outlive the
    /// CodeServer, but each observes `Aborted` before this method returns.
    #[doc(hidden)]
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        for reservation in self
            .modules
            .values()
            .filter_map(|entry| entry.activation_reservation.as_ref())
        {
            reservation
                .control
                .resolve(ModuleActivationResolution::Aborted);
        }
    }

    /// Whether this server has entered its one-way terminal phase.
    #[doc(hidden)]
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Create an empty code server.
    ///
    /// # Panics
    ///
    /// Panics when `nif_interception::validate` rejects the
    /// binary's link-time NIF interception registry: a duplicate or missing
    /// function descriptor, a `#[bif]` in an intercepted module omitted from
    /// its declared surface, or two interceptions claiming the same module.
    /// These are linked-application configuration errors fixed at compile
    /// time, not conditions an ordinary caller of `new()` can trigger or
    /// recover from at runtime.
    ///
    /// The scheduler Environment must pass the atom table owned by this exact
    /// VM construction. `AtomTable` has no independent VM-identity brand, so
    /// this constructor is the sole production join point for the pair.
    pub fn new(vm: VmIdentityDomain, atoms: Arc<dreamvm_atom_table::AtomTable>) -> Self {
        Self::new_inner(vm, atoms, None)
    }

    /// Create one code server paired to the exact native-code service owner
    /// from the same VM construction.
    ///
    /// The one-shot grant prevents two code servers from authenticating as the
    /// same service. The resulting witness remains private to generation
    /// records and exposes no semantic VM identity.
    #[doc(hidden)]
    pub fn new_with_native_code(
        vm: VmIdentityDomain,
        atoms: Arc<dreamvm_atom_table::AtomTable>,
        grant: dreamvm_native_code::NativeCodeCodeServerGrant,
    ) -> Self {
        Self::new_inner(
            vm,
            atoms,
            Some(Arc::new(NativeGenerationAuthority {
                _service: grant.into_witness(),
            })),
        )
    }

    fn new_inner(
        vm: VmIdentityDomain,
        atoms: Arc<dreamvm_atom_table::AtomTable>,
        native_generation_authority: Option<Arc<NativeGenerationAuthority>>,
    ) -> Self {
        crate::nif_interception::validate().expect("invalid link-time NIF interception registry");
        Self {
            modules: HashMap::new(),
            domain: CodeServerVmDomain {
                identity: vm,
                atoms,
            },
            closed: false,
            native_resource_domain: Arc::new(dreamvm_resources::NativeResourceDomain::new()),
            code_server_id: NEXT_CODE_SERVER_ID
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                    current.checked_add(1)
                })
                .expect("code server identity space exhausted"),
            candidate_generation: CandidateGenerationCursor::new(),
            next_module_nif_attempt: 1,
            callable_purge_attempt: CandidateGenerationCursor::new(),
            native_generation_authority,
            next_native_generation: 1,
            sticky_modules: HashSet::new(),
            preloaded_set: HashSet::new(),
            observed_nif_interceptions: HashSet::new(),
        }
    }

    /// VM-local Rustler resource domain driven by scheduler auxiliary work.
    #[doc(hidden)]
    pub fn native_resource_domain(&self) -> Arc<dreamvm_resources::NativeResourceDomain> {
        Arc::clone(&self.native_resource_domain)
    }

    fn validate_staged_publication_token(
        &self,
        token: &StagedModuleToken,
    ) -> Result<Arc<ActivatedExecutionModule>, PendingModuleError> {
        if self.closed {
            return Err(PendingModuleError::CodeServerClosed);
        }
        if token.code_server_id != self.code_server_id {
            return Err(PendingModuleError::StaleCandidate {
                module: token.module.clone(),
            });
        }
        let pending = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.pending.as_ref())
            .ok_or_else(|| PendingModuleError::NoCandidate {
                module: token.module.clone(),
            })?;
        if pending.generation != token.generation {
            return Err(PendingModuleError::StaleCandidate {
                module: token.module.clone(),
            });
        }
        if pending
            .nif
            .as_ref()
            .is_some_and(ModuleNifBinding::is_loading)
        {
            return Err(PendingModuleError::NifLoadInFlight {
                module: token.module.clone(),
            });
        }
        Ok(Arc::clone(&pending.module))
    }

    /// Acquire the exact pending execution owner named by an `on_load` token.
    ///
    /// A module-name query never grants this authority. The non-cloneable
    /// token pins the originating CodeServer and candidate generation, so a
    /// late hook cannot acquire a replacement candidate.
    #[doc(hidden)]
    pub fn acquire_pending_for_on_load(
        &self,
        token: &StagedModuleToken,
    ) -> Result<Arc<ActivatedExecutionModule>, PendingModuleError> {
        self.validate_staged_publication_token(token)
    }

    fn pending_on_load_token(&self, name: &Atom) -> Result<StagedModuleToken, PendingModuleError> {
        if self.closed {
            return Err(PendingModuleError::CodeServerClosed);
        }
        let pending = self
            .modules
            .get(name)
            .and_then(|entry| entry.pending.as_ref())
            .ok_or_else(|| PendingModuleError::NoCandidate {
                module: name.clone(),
            })?;
        if pending.on_load.is_none() {
            return Err(PendingModuleError::NoOnLoad {
                module: name.clone(),
            });
        }
        Ok(StagedModuleToken {
            module: name.clone(),
            code_server_id: self.code_server_id,
            generation: pending.generation,
        })
    }

    /// Acquire one exact execution lease for the pending hook named by `Mod`.
    ///
    /// This is deliberately module-keyed. OTP's
    /// `erlang:call_on_load_function/1` accepts any caller and resolves the
    /// single `Module::on_load` slot by canonical module identity. The pending
    /// slot and the registry's module activation reservation prevent another
    /// candidate for the same module from overtaking this acquisition.
    #[doc(hidden)]
    pub fn acquire_pending_on_load(
        &self,
        name: &Atom,
    ) -> Result<PendingOnLoadExecutionLease, PendingModuleError> {
        let token = self.pending_on_load_token(name)?;
        let pending = self
            .modules
            .get(name)
            .and_then(|entry| entry.pending.as_ref())
            .expect("an on-load token was derived from this pending candidate");
        let on_load = pending
            .info
            .on_load
            .as_ref()
            .expect("an on-load state retains loader metadata");
        debug_assert_eq!(&on_load.module, name);
        debug_assert_eq!(on_load.arity, 0);
        let entry_ip = pending
            .module
            .module()
            .resolve_function(&on_load.function, 0)
            .expect("loader-validated on-load metadata retains an executable entry");
        Ok(PendingOnLoadExecutionLease {
            record: Arc::clone(&pending.callable),
            entry_ip,
            code_server_id: token.code_server_id,
            generation: token.generation,
        })
    }

    /// Record `finish_after_on_load(Mod, false)` without consuming the
    /// candidate.
    ///
    /// OTP clears deferred export publication in this operation but leaves the
    /// prepared generation in `Module::on_load`. The purger's later
    /// `prepare_on_load` operation owns the move into the purge slot. Repeated
    /// false calls and direct on-load calls therefore remain valid until that
    /// later transition.
    #[doc(hidden)]
    pub fn mark_pending_on_load_failed(&mut self, name: &Atom) -> Result<(), PendingModuleError> {
        let token = self.pending_on_load_token(name)?;
        self.mark_pending_on_load_failed_token(token)
    }

    pub(crate) fn mark_pending_on_load_failed_token(
        &mut self,
        token: StagedModuleToken,
    ) -> Result<(), PendingModuleError> {
        self.validate_staged_publication_token(&token)?;
        let pending = self
            .modules
            .get_mut(&token.module)
            .and_then(|entry| entry.pending.as_mut())
            .expect("a validated on-load token retains its pending candidate");
        if pending.on_load.is_none() {
            return Err(PendingModuleError::NoOnLoad {
                module: token.module,
            });
        }
        debug_assert_eq!(pending.generation, token.generation);
        pending.on_load = Some(PendingOnLoadState::FailedAwaitingPurge);
        Ok(())
    }

    /// Commit the single pending on-load candidate selected by canonical
    /// module identity and retain its exact postcommit publication receipt.
    ///
    /// The caller must publish the activated generation into scheduler
    /// dispatch, advance the VM generation and code-cache epoch, then consume
    /// the returned receipt through [`Self::finish_generation_publication`].
    #[doc(hidden)]
    pub fn commit_pending_on_load_for_publication(
        &mut self,
        name: &Atom,
    ) -> Result<(LoadResult, GenerationCommitReceipt), GenerationCommitError> {
        let token = self.pending_on_load_token(name)?;
        let (mut results, receipt) = self.commit_staged_modules_for_publication(vec![token])?;
        let result = results
            .pop()
            .expect("one pending on-load token produces one load result");
        debug_assert!(results.is_empty());
        Ok((result, receipt))
    }

    fn prepare_staged_module_metadata(&self, token: &StagedModuleToken) -> PreparedStagedCommit {
        let pending = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.pending.as_ref())
            .expect("a validated publication token retains its candidate");
        debug_assert_eq!(pending.generation, token.generation);
        let interception_module = pending.info.name.as_str().to_owned();
        let vsn = crate::nif_interception::vsn_from_module(pending.module.module());
        PreparedStagedCommit {
            interception_module,
            vsn,
            opened_pending_resource_types: false,
        }
    }

    fn publish_staged_module_resource_types(
        &mut self,
        token: &StagedModuleToken,
        prepared: &mut PreparedStagedCommit,
    ) -> Result<(), PendingModuleError> {
        let pending = self
            .modules
            .get_mut(&token.module)
            .and_then(|entry| entry.pending.as_mut())
            .expect("prepared publication metadata retains its candidate");
        debug_assert_eq!(pending.generation, token.generation);
        prepared.opened_pending_resource_types = match pending.nif.as_mut() {
            Some(nif) => {
                nif.publish_resource_types()
                    .map_err(|source| PendingModuleError::ResourceType {
                        module: token.module.clone(),
                        source,
                    })?
            }
            None => false,
        };
        Ok(())
    }

    fn roll_back_staged_commit_preparation(
        &mut self,
        token: &StagedModuleToken,
        prepared: &PreparedStagedCommit,
    ) {
        if !prepared.opened_pending_resource_types {
            return;
        }
        let Some(pending) = self
            .modules
            .get_mut(&token.module)
            .and_then(|entry| entry.pending.as_mut())
            .filter(|pending| pending.generation == token.generation)
        else {
            return;
        };
        if let Some(nif) = &mut pending.nif {
            nif.unlink_resource_types();
        }
    }

    fn abort_staged_module_ref(
        &mut self,
        token: &StagedModuleToken,
    ) -> Result<(), PendingModuleError> {
        let name = &token.module;
        if token.code_server_id != self.code_server_id {
            return Err(PendingModuleError::StaleCandidate {
                module: name.clone(),
            });
        }
        let remove_entry = {
            let entry =
                self.modules
                    .get_mut(name)
                    .ok_or_else(|| PendingModuleError::NoCandidate {
                        module: name.clone(),
                    })?;
            let pending =
                entry
                    .pending
                    .as_ref()
                    .ok_or_else(|| PendingModuleError::NoCandidate {
                        module: name.clone(),
                    })?;
            if pending.generation != token.generation {
                return Err(PendingModuleError::StaleCandidate {
                    module: name.clone(),
                });
            }
            let mut candidate = entry.pending.take().expect("candidate was just observed");
            if let Some(nif) = &mut candidate.nif {
                nif.unlink_resource_types();
            }
            !entry.has_generation()
        };
        if remove_entry {
            self.modules.remove(name);
        }
        Ok(())
    }

    fn terminalize_failed_publication_batch(&mut self, tokens: &[StagedModuleToken]) {
        for token in tokens {
            // An exact offered candidate has lost its sole token and therefore
            // must not remain pending. Foreign or stale tokens cannot remove a
            // newer candidate and are deliberately ignored here.
            let _ = self.abort_staged_module_ref(token);
        }
    }

    fn commit_prepared_staged_module(
        &mut self,
        token: StagedModuleToken,
        prepared: PreparedStagedCommit,
        native_record: Option<&Arc<GenerationRecord>>,
        started: Option<std::time::Instant>,
    ) -> LoadResult {
        let name = token.module;
        // The candidate ordinal this transaction consumed is also the exact
        // committed generation's ordinal: staging issues it once from a
        // nonwrapping cursor and never reuses it, so two loads of identical
        // bytes carry distinct callable identities.
        let generation = token.generation;
        let code_server = self.code_server_identity();
        let result = {
            let entry = self
                .modules
                .get_mut(&name)
                .expect("a prepared staged commit retains its module entry");
            let pending = entry
                .pending
                .as_ref()
                .expect("a prepared staged commit retains its candidate");
            assert_eq!(
                pending.generation, token.generation,
                "a prepared staged commit retains its exact candidate"
            );
            let candidate = entry.pending.take().expect("candidate was just observed");

            let result = if entry.curr.is_some() {
                debug_assert!(entry.old.is_none(), "stage rejects an occupied old slot");
                if entry.native_generation.is_none()
                    && let Some(record) = &entry.native_generation_record
                {
                    record.abandon_prepared();
                }
                if let Some(callable) = entry.callable.take() {
                    entry.callable_old = Some(CallableOldGeneration::Old(callable));
                }
                entry.old = entry.curr.take();
                entry.info_old = entry.info.take();
                entry.source_path_old = entry.source_path.take();
                entry.nif_old = entry.nif.take();
                entry.native_generation_record_old = entry.native_generation_record.take();
                entry.native_generation_old = entry.native_generation.take().and_then(|seal| {
                    seal.record
                        .transition(CommittedGenerationLifecycle::Old)
                        .then_some(seal)
                });
                LoadResult::Upgraded
            } else {
                LoadResult::Loaded
            };
            debug_assert_eq!(candidate.callable.identity.code_server, code_server);
            debug_assert_eq!(candidate.callable.identity.generation, generation);
            debug_assert!(Arc::ptr_eq(&candidate.callable.module, &candidate.module));
            entry.callable = Some(candidate.callable);
            entry.curr = Some(candidate.module);
            entry.info = Some(candidate.info);
            entry.source_path = candidate.source_path;
            entry.nif = candidate.nif;
            entry.native_generation_record = native_record.map(Arc::clone);
            debug_assert!(
                entry.native_generation.is_none(),
                "a newly committed current generation is unsealed until postcommit"
            );
            entry.debug_assert_callable_pairing();
            result
        };

        self.note_nif_interception(&prepared.interception_module, prepared.vsn.as_deref());
        if let Some(started) = started {
            let outcome = match &result {
                LoadResult::Loaded => "loaded",
                LoadResult::Upgraded => "upgraded",
                LoadResult::NotPurged => "not_purged",
            };
            tracing::trace!(
                target: "dreamvm_code_server::load",
                module = prepared.interception_module,
                outcome,
                publish_us = started.elapsed().as_micros(),
                "module generation published"
            );
        }
        result
    }

    fn reserve_generation_records(
        &mut self,
        modules: Vec<(Atom, Arc<ActivatedExecutionModule>)>,
    ) -> (Vec<ReservedGenerationRecord>, GenerationCommitReceipt) {
        let Some(authority) = self.native_generation_authority.as_ref().map(Arc::clone) else {
            return (
                Vec::new(),
                GenerationCommitReceipt {
                    code_server_id: self.code_server_id,
                    state: GenerationReservationState::NativeServiceDisabled,
                    records: Vec::new(),
                },
            );
        };
        let Ok(count) = u64::try_from(modules.len()) else {
            return (
                Vec::new(),
                GenerationCommitReceipt {
                    code_server_id: self.code_server_id,
                    state: GenerationReservationState::GenerationExhausted,
                    records: Vec::new(),
                },
            );
        };
        let Some(next_native_generation) = self.next_native_generation.checked_add(count) else {
            return (
                Vec::new(),
                GenerationCommitReceipt {
                    code_server_id: self.code_server_id,
                    state: GenerationReservationState::GenerationExhausted,
                    records: Vec::new(),
                },
            );
        };

        // Allocate every record and the complete receipt vector before the
        // caller mutates any interpreter generation. `Arc::new` is the only
        // owner allocation; postcommit sealing only moves these values.
        let mut records = Vec::with_capacity(modules.len());
        let mut receipt_records = Vec::with_capacity(modules.len());
        for (offset, (module, exact_owner)) in modules.into_iter().enumerate() {
            let offset = u64::try_from(offset).expect("offset is bounded by the converted count");
            let generation = NonZeroU64::new(
                self.next_native_generation
                    .checked_add(offset)
                    .expect("the complete identity range was checked"),
            )
            .expect("native generation identities start at one");
            let record = Arc::new(GenerationRecord::prepared(
                Arc::clone(&authority),
                generation,
                exact_owner,
            ));
            receipt_records.push(GenerationReceiptRecord {
                module: module.clone(),
                record: Arc::downgrade(&record),
            });
            records.push(ReservedGenerationRecord { module, record });
        }
        self.next_native_generation = next_native_generation;
        (
            records,
            GenerationCommitReceipt {
                code_server_id: self.code_server_id,
                state: GenerationReservationState::Reserved,
                records: receipt_records,
            },
        )
    }

    /// Prepare staged modules while retaining the sole CodeServer mutation.
    ///
    /// Every token and native identity is validated and reserved before the
    /// first interpreter generation changes. NIF resource publication,
    /// interception metadata, and result/container capacity are prepared in
    /// that same precommit interval. A validation or preparation failure
    /// reverses resource publication already performed for earlier batch
    /// members and terminal-aborts every exact offered candidate because its
    /// token has been consumed. Foreign and stale tokens cannot remove a newer
    /// candidate. Once preparation completes, the whole code-server commit
    /// only moves preallocated values. The returned owner retains the exact
    /// postcommit receipt and the sole CodeServer borrow. Ordinary callers may
    /// commit it and later consume the receipt through
    /// [`Self::finish_generation_publication`]. A joined scheduler publication
    /// instead seals through its infallible commit before exposing dispatch.
    /// Dropping the prepared owner aborts the still-pending cohort.
    #[doc(hidden)]
    pub fn prepare_staged_modules_for_publication(
        &mut self,
        tokens: Vec<StagedModuleToken>,
    ) -> Result<PreparedGenerationPublication<'_>, GenerationCommitError> {
        let mut names = HashSet::with_capacity(tokens.len());
        let mut modules = Vec::with_capacity(tokens.len());
        for token in &tokens {
            if !names.insert(token.module.clone()) {
                let error = GenerationCommitError::DuplicateModule {
                    module: token.module.clone(),
                };
                self.terminalize_failed_publication_batch(&tokens);
                return Err(error);
            }
            let module = match self.validate_staged_publication_token(token) {
                Ok(module) => module,
                Err(error) => {
                    self.terminalize_failed_publication_batch(&tokens);
                    return Err(error.into());
                }
            };
            modules.push((token.module.clone(), module));
        }
        let (generation_records, receipt) = self.reserve_generation_records(modules);
        self.observed_nif_interceptions.reserve(tokens.len());
        let mut prepared_commits = Vec::with_capacity(tokens.len());
        let results = Vec::with_capacity(tokens.len());
        for token in &tokens {
            prepared_commits.push(self.prepare_staged_module_metadata(token));
        }
        for index in 0..tokens.len() {
            if let Err(error) = self
                .publish_staged_module_resource_types(&tokens[index], &mut prepared_commits[index])
            {
                for (prepared_token, prepared) in
                    tokens[..index].iter().zip(&prepared_commits[..index])
                {
                    self.roll_back_staged_commit_preparation(prepared_token, prepared);
                }
                self.terminalize_failed_publication_batch(&tokens);
                return Err(error.into());
            }
        }
        Ok(PreparedGenerationPublication {
            server: self,
            tokens: Some(tokens),
            prepared_commits: Some(prepared_commits),
            generation_records: Some(generation_records),
            receipt: Some(receipt),
            results: Some(results),
        })
    }

    /// Commit staged modules while retaining exact native postcommit receipts.
    ///
    /// This convenience boundary prepares the whole transaction first, then
    /// consumes its allocation-free commit. Joined scheduler publication uses
    /// [`Self::prepare_staged_modules_for_publication`] directly so its other
    /// registry leg can be prepared before either current owner is visible.
    #[doc(hidden)]
    pub fn commit_staged_modules_for_publication(
        &mut self,
        tokens: Vec<StagedModuleToken>,
    ) -> Result<(Vec<LoadResult>, GenerationCommitReceipt), GenerationCommitError> {
        Ok(self
            .prepare_staged_modules_for_publication(tokens)?
            .commit())
    }

    fn finish_prevalidated_generation_publication(
        &mut self,
        mut receipt: GenerationCommitReceipt,
    ) -> GenerationSealCompletion {
        debug_assert_eq!(receipt.code_server_id, self.code_server_id);
        match receipt.state {
            GenerationReservationState::NativeServiceDisabled => {
                return GenerationSealCompletion::NativeServiceDisabled;
            }
            GenerationReservationState::GenerationExhausted => {
                return GenerationSealCompletion::GenerationExhausted;
            }
            GenerationReservationState::Reserved => {}
        }

        let generations = receipt.records.len();
        let records = std::mem::take(&mut receipt.records);
        for prepared in records {
            let record = prepared
                .record
                .upgrade()
                .expect("the prevalidated record remains owned by its committed entry");
            debug_assert!(record.is_prepared());
            record.seal_current();
            let entry = self
                .modules
                .get_mut(&prepared.module)
                .expect("the prevalidated generation retains its module entry");
            debug_assert!(
                entry
                    .native_generation_record
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record))
            );
            debug_assert!(
                entry
                    .curr
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record.module))
            );
            entry.native_generation = Some(CommittedGenerationSeal { record });
        }
        GenerationSealCompletion::Sealed { generations }
    }

    /// Consume an exact receipt after the complete scheduler publication.
    ///
    /// The method validates the whole batch before installing any seal. Once
    /// validation succeeds, sealing is allocation-free and infallible because
    /// every record and identity was reserved before interpreter mutation.
    #[doc(hidden)]
    pub fn finish_generation_publication(
        &mut self,
        mut receipt: GenerationCommitReceipt,
    ) -> Result<GenerationSealCompletion, GenerationSealError> {
        if receipt.code_server_id != self.code_server_id {
            return Err(GenerationSealError::ForeignReceipt);
        }
        match receipt.state {
            GenerationReservationState::NativeServiceDisabled => {
                return Ok(GenerationSealCompletion::NativeServiceDisabled);
            }
            GenerationReservationState::GenerationExhausted => {
                return Ok(GenerationSealCompletion::GenerationExhausted);
            }
            GenerationReservationState::Reserved => {}
        }

        for (index, prepared) in receipt.records.iter().enumerate() {
            if receipt.records[..index]
                .iter()
                .any(|earlier| earlier.module == prepared.module)
            {
                return Err(GenerationSealError::DuplicateModule {
                    module: prepared.module.clone(),
                });
            }
            if self.module_activation_is_reserved(&prepared.module) {
                return Err(GenerationSealError::ActivationReserved {
                    module: prepared.module.clone(),
                });
            }
            let Some(entry) = self.modules.get(&prepared.module) else {
                return Err(GenerationSealError::StaleGeneration {
                    module: prepared.module.clone(),
                });
            };
            let Some(record) = prepared.record.upgrade() else {
                return Err(GenerationSealError::StaleGeneration {
                    module: prepared.module.clone(),
                });
            };
            if entry.native_generation.is_some()
                || !entry
                    .native_generation_record
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record))
                || !entry
                    .curr
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record.module))
                || !self
                    .native_generation_authority
                    .as_ref()
                    .is_some_and(|authority| Arc::ptr_eq(authority, &record.authority))
                || !record.is_prepared()
            {
                return Err(GenerationSealError::StaleGeneration {
                    module: prepared.module.clone(),
                });
            }
        }

        let generations = receipt.records.len();
        let records = std::mem::take(&mut receipt.records);
        for prepared in records {
            let record = prepared
                .record
                .upgrade()
                .expect("the validated code-server record remains owned by its entry");
            record.seal_current();
            let entry = self
                .modules
                .get_mut(&prepared.module)
                .expect("the complete receipt batch was validated");
            debug_assert!(
                entry
                    .native_generation_record
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record))
            );
            entry.native_generation = Some(CommittedGenerationSeal { record });
        }
        Ok(GenerationSealCompletion::Sealed { generations })
    }

    /// Observe lifecycle only; this grants no seal or generation identity.
    #[doc(hidden)]
    pub fn committed_generation_snapshot(
        &self,
        name: &Atom,
        generation: ModuleGeneration,
    ) -> Option<CommittedGenerationSnapshot> {
        let entry = self.modules.get(name)?;
        match generation {
            ModuleGeneration::Current => entry.native_generation.as_ref(),
            ModuleGeneration::Old => entry.native_generation_old.as_ref(),
        }
        .map(|seal| seal.record.snapshot())
    }

    /// The exact callable identity this server stamped onto one of `name`'s
    /// generations: `(code server, generation ordinal)`.
    ///
    /// Maintainer evidence for the generation lifecycle. `None` means the slot
    /// holds no published generation. Unlike the native seal this exists in
    /// every VM, because interpreter execution is what the authority admits.
    #[doc(hidden)]
    pub fn callable_generation_snapshot(
        &self,
        name: &Atom,
        generation: ModuleGeneration,
    ) -> Option<CallableGenerationSnapshot> {
        let entry = self.modules.get(name)?;
        let (record, lifecycle) = match generation {
            ModuleGeneration::Current => (
                entry.callable.as_ref()?,
                CallableGenerationLifecycle::Current,
            ),
            ModuleGeneration::Old => {
                let generation = entry.callable_old.as_ref()?;
                if !generation.is_logically_resident() {
                    return None;
                }
                (generation.record(), generation.lifecycle())
            }
        };
        Some(CallableGenerationSnapshot {
            code_server: record.identity.code_server,
            generation: record.identity.generation,
            lifecycle,
            live_leases: Arc::strong_count(record).saturating_sub(1),
        })
    }

    /// Resolve and admit one local closure against this server's exact slots.
    ///
    /// Current is checked first by the closure's logical ErlFunEntry identity.
    /// Old is considered only when a distinct current generation does not own
    /// that identity. Raw module owners do not enter this authority seam.
    #[doc(hidden)]
    pub fn admit_local_fun(&self, closure: &FunClosure) -> CallableGenerationAdmission {
        self.admit_local_fun_identity(closure.module.atom(), closure.new_uniq.as_deref())
    }

    /// Resolve and admit one rootless local-fun identity.
    ///
    /// Selected execution projects these two scalar fields from its resident
    /// fun descriptor without constructing the legacy owning fun value. The
    /// generation law is identical to [`Self::admit_local_fun`].
    #[doc(hidden)]
    pub fn admit_local_fun_identity(
        &self,
        module: &Atom,
        digest: Option<&[u8; 16]>,
    ) -> CallableGenerationAdmission {
        let Some(entry) = self.modules.get(module) else {
            return CallableGenerationAdmission::NoModule;
        };
        if let Some(record) = entry.callable.as_ref()
            && record.module.module().owns_local_fun(digest)
        {
            return CallableGenerationAdmission::Callable(CallableGenerationLease {
                record: Arc::clone(record),
            });
        }
        if let Some(old) = entry.callable_old.as_ref()
            && old.record().module.module().owns_local_fun(digest)
        {
            return match old {
                CallableOldGeneration::Old(record) => {
                    CallableGenerationAdmission::Callable(CallableGenerationLease {
                        record: Arc::clone(record),
                    })
                }
                CallableOldGeneration::PurgePending {
                    record, control, ..
                }
                | CallableOldGeneration::PurgeKilling {
                    record, control, ..
                } => match control.current() {
                    None => CallableGenerationAdmission::Pending(CallableGenerationRetry {
                        resolution: control.resolution.subscribe(),
                        control: Arc::clone(control),
                    }),
                    Some(CallablePurgeResolution::Aborted) => {
                        CallableGenerationAdmission::Callable(CallableGenerationLease {
                            record: Arc::clone(record),
                        })
                    }
                    Some(CallablePurgeResolution::Completed) => {
                        if entry.curr.is_some() {
                            CallableGenerationAdmission::Unloaded
                        } else {
                            CallableGenerationAdmission::NoModule
                        }
                    }
                },
            };
        }
        if entry.curr.is_some() {
            CallableGenerationAdmission::Unloaded
        } else {
            CallableGenerationAdmission::NoModule
        }
    }

    /// Admit a call that resolves by MFA into the exact current generation.
    #[doc(hidden)]
    pub fn admit_current_module(&self, name: &Atom) -> Option<CallableGenerationLease> {
        let record = self.modules.get(name)?.callable.as_ref()?;
        Some(CallableGenerationLease {
            record: Arc::clone(record),
        })
    }

    // -----------------------------------------------------------------------
    // Module loading
    // -----------------------------------------------------------------------

    /// Stage one default-runtime candidate behind its exact activated owner.
    ///
    /// Default execution uses the same current, old, pending, callable, and
    /// direct-owner lifecycle as the selected RegionSet runtime. Only the
    /// activation-time literal representation differs.
    ///
    /// # Errors
    ///
    /// Returns [`StageModuleError::CodeServerClosed`] after shutdown;
    /// [`StageModuleError::ModuleNameMismatch`] when the portable module and
    /// loader metadata disagree; [`StageModuleError::StickyDirectory`] for a
    /// loaded sticky module; [`StageModuleError::PendingCandidate`] when the
    /// module already has a staged candidate; [`StageModuleError::NifLoadInFlight`]
    /// while native initialization is running; or
    /// [`StageModuleError::PublicationInFlight`] while generation publication
    /// is unfinished. It returns [`StageModuleError::NotPurged`] when both
    /// callable generations are occupied or the old generation is retiring;
    /// [`StageModuleError::GenerationExhausted`] when the candidate-generation
    /// clock is exhausted; [`StageModuleError::ActivationStorage`] when
    /// reservation, atom, or activation storage cannot be allocated; and
    /// [`StageModuleError::ActivationImage`] when the portable literal image
    /// cannot be activated.
    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    pub fn stage_module(
        &mut self,
        module: Arc<DreamModule>,
        info: LoadedModuleInfo,
        source_path: Option<LoadedFilename>,
    ) -> Result<StagedModuleToken, StageModuleError> {
        if self.closed {
            return Err(StageModuleError::CodeServerClosed);
        }
        let name = info.name.clone();
        let actual = module.module_name();
        if actual != &name {
            return Err(StageModuleError::ModuleNameMismatch {
                expected: name,
                actual: actual.clone(),
            });
        }
        self.reconcile_abandoned_hard_purge(&name);
        let activates_preloaded_wrapper =
            self.preloaded_set.contains(&name) && !self.is_curr_loaded(&name);
        if self.is_sticky(&name) && !activates_preloaded_wrapper {
            return Err(StageModuleError::StickyDirectory { module: name });
        }
        if let Some(entry) = self.modules.get(&name) {
            if entry.pending.is_some() {
                return Err(StageModuleError::PendingCandidate { module: name });
            }
            if entry.nif.as_ref().is_some_and(ModuleNifBinding::is_loading)
                || entry
                    .nif_old
                    .as_ref()
                    .is_some_and(ModuleNifBinding::is_loading)
            {
                return Err(StageModuleError::NifLoadInFlight { module: name });
            }
            if entry
                .native_generation_record
                .as_ref()
                .is_some_and(|record| record.is_prepared())
                || entry
                    .native_generation_record_old
                    .as_ref()
                    .is_some_and(|record| record.is_prepared())
            {
                return Err(StageModuleError::PublicationInFlight { module: name });
            }
            if entry
                .callable_old
                .as_ref()
                .is_some_and(CallableOldGeneration::is_retiring)
                || entry.curr.is_some() && entry.old.is_some()
            {
                return Err(StageModuleError::NotPurged { module: name });
            }
        }
        self.modules
            .try_reserve(1)
            .map_err(|_| StageModuleError::ActivationStorage)?;
        let generation = self.candidate_generation.issue().ok_or_else(|| {
            StageModuleError::GenerationExhausted {
                module: name.clone(),
            }
        })?;
        let activated = ActivatedExecutionModule::prepare_default(
            self.domain.identity(),
            &self.domain.atoms,
            self.code_server_identity(),
            generation,
            module,
        )
        .map_err(|rejection| match rejection {
            DefaultActivatedExecutionModuleBuildRejection::Allocation
            | DefaultActivatedExecutionModuleBuildRejection::AtomIdentity => {
                StageModuleError::ActivationStorage
            }
            DefaultActivatedExecutionModuleBuildRejection::Literal => {
                StageModuleError::ActivationImage {
                    module: name.clone(),
                }
            }
        })?;
        let callable = Arc::new(CallableGenerationRecord {
            identity: CallableGenerationIdentity {
                code_server: self.code_server_identity(),
                generation,
            },
            module: Arc::clone(&activated),
        });
        let on_load = info
            .on_load
            .as_ref()
            .map(|_| PendingOnLoadState::AwaitingResult);
        let entry = self
            .modules
            .entry(name.clone())
            .or_insert_with(|| ModuleEntry::new(name.clone()));
        entry.pending = Some(PendingModule {
            module: activated,
            callable,
            info,
            source_path,
            nif: None,
            generation,
            on_load,
        });
        Ok(StagedModuleToken {
            module: name,
            code_server_id: self.code_server_id,
            generation,
        })
    }

    /// Stage one complete default-runtime batch without partial publication.
    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    #[doc(hidden)]
    pub fn stage_modules_atomically(
        &mut self,
        candidates: Vec<(Arc<DreamModule>, LoadedModuleInfo, Option<LoadedFilename>)>,
    ) -> Result<Vec<StagedModuleToken>, StageModuleError> {
        let mut staged = Vec::new();
        staged
            .try_reserve_exact(candidates.len())
            .map_err(|_| StageModuleError::ActivationStorage)?;
        for (module, info, source_path) in candidates {
            match self.stage_module(module, info, source_path) {
                Ok(token) => staged.push(token),
                Err(error) => {
                    for token in staged {
                        self.abort_staged_module(token)
                            .expect("an atomic stage prefix retains its exact candidates");
                    }
                    return Err(error);
                }
            }
        }
        Ok(staged)
    }

    /// Activate one hidden default-runtime module without registry publication.
    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    #[doc(hidden)]
    pub fn activate_default_direct(
        &mut self,
        module: Arc<DreamModule>,
    ) -> Result<Arc<ActivatedExecutionModule>, StageModuleError> {
        if self.closed {
            return Err(StageModuleError::CodeServerClosed);
        }
        let module_name = module.module_name().clone();
        let generation = self.candidate_generation.issue().ok_or_else(|| {
            StageModuleError::GenerationExhausted {
                module: module_name.clone(),
            }
        })?;
        ActivatedExecutionModule::prepare_default(
            self.domain.identity(),
            &self.domain.atoms,
            self.code_server_identity(),
            generation,
            module,
        )
        .map_err(|rejection| match rejection {
            DefaultActivatedExecutionModuleBuildRejection::Allocation
            | DefaultActivatedExecutionModuleBuildRejection::AtomIdentity => {
                StageModuleError::ActivationStorage
            }
            DefaultActivatedExecutionModuleBuildRejection::Literal => {
                StageModuleError::ActivationImage {
                    module: module_name,
                }
            }
        })
    }

    /// Reserve one module's mutation lane for out-of-lock VM activation.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[doc(hidden)]
    pub fn reserve_module_activation(
        &mut self,
        module: Arc<DreamModule>,
        info: LoadedModuleInfo,
        source_path: Option<LoadedFilename>,
    ) -> Result<ModuleActivationClaim, StageModuleError> {
        let mut batch = self
            .reserve_module_activation_batch(vec![(module, info, source_path)])
            .map_err(ModuleActivationBatchReservationRejection::into_single_error)?;
        batch
            .claims
            .pop()
            .ok_or(StageModuleError::ActivationStorage)
    }

    /// Validate and reserve a complete all-or-none activation batch.
    ///
    /// Validation scans the complete request in stable input order and
    /// reports every prepublication conflict before reserving any member.
    /// Generation planning mutates only a local cursor until every result,
    /// control, token, and final candidate container is allocated.
    ///
    /// No portable module owner enters registry state. Each affected
    /// `ModuleEntry` retains only a shared scalar control and the generation
    /// already burned from the nonwrapping clock.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[doc(hidden)]
    pub fn reserve_module_activation_batch(
        &mut self,
        candidates: Vec<(Arc<DreamModule>, LoadedModuleInfo, Option<LoadedFilename>)>,
    ) -> Result<ModuleActivationBatchClaim, ModuleActivationBatchReservationRejection> {
        if self.closed {
            return Err(ModuleActivationBatchReservationRejection {
                failure: ModuleActivationBatchReservationFailure::CodeServerClosed,
                requested: candidates,
            });
        }

        let Some(max_failures) = candidates.len().checked_mul(9) else {
            return Err(ModuleActivationBatchReservationRejection {
                failure: ModuleActivationBatchReservationFailure::ActivationStorage,
                requested: candidates,
            });
        };
        let mut failures = Vec::new();
        if failures.try_reserve_exact(max_failures).is_err() {
            return Err(ModuleActivationBatchReservationRejection {
                failure: ModuleActivationBatchReservationFailure::ActivationStorage,
                requested: candidates,
            });
        }

        for (position, (_, info, _)) in candidates.iter().enumerate() {
            if candidates[..position]
                .iter()
                .any(|(_, earlier, _)| earlier.name == info.name)
            {
                continue;
            }
            self.reconcile_module_activation(&info.name);
            self.reconcile_abandoned_hard_purge(&info.name);
        }

        let generation_space_available = self.candidate_generation.can_issue(candidates.len());
        for (position, (module, info, _)) in candidates.iter().enumerate() {
            let name = &info.name;
            let actual = module.module_name();
            if actual != name {
                failures.push(StageModuleError::ModuleNameMismatch {
                    expected: name.clone(),
                    actual: actual.clone(),
                });
            }
            if candidates
                .iter()
                .enumerate()
                .any(|(other_position, (_, other, _))| {
                    other_position != position && other.name == *name
                })
            {
                failures.push(StageModuleError::DuplicateModule {
                    module: name.clone(),
                });
            }
            let activates_preloaded_wrapper =
                self.preloaded_set.contains(name) && !self.is_curr_loaded(name);
            if self.is_sticky(name) && !activates_preloaded_wrapper {
                failures.push(StageModuleError::StickyDirectory {
                    module: name.clone(),
                });
            }
            if let Some(entry) = self.modules.get(name) {
                if entry.activation_reservation.is_some() {
                    failures.push(StageModuleError::ActivationReserved {
                        module: name.clone(),
                    });
                }
                if entry.pending.is_some() {
                    failures.push(StageModuleError::PendingCandidate {
                        module: name.clone(),
                    });
                }
                if entry.nif.as_ref().is_some_and(ModuleNifBinding::is_loading)
                    || entry
                        .nif_old
                        .as_ref()
                        .is_some_and(ModuleNifBinding::is_loading)
                {
                    failures.push(StageModuleError::NifLoadInFlight {
                        module: name.clone(),
                    });
                }
                if entry
                    .native_generation_record
                    .as_ref()
                    .is_some_and(|record| record.is_prepared())
                    || entry
                        .native_generation_record_old
                        .as_ref()
                        .is_some_and(|record| record.is_prepared())
                {
                    failures.push(StageModuleError::PublicationInFlight {
                        module: name.clone(),
                    });
                }
                if entry
                    .callable_old
                    .as_ref()
                    .is_some_and(|old| !matches!(old, CallableOldGeneration::Old(_)))
                    || entry
                        .callable_old
                        .as_ref()
                        .is_some_and(CallableOldGeneration::is_retiring)
                    || entry.curr.is_some() && entry.old.is_some()
                {
                    failures.push(StageModuleError::NotPurged {
                        module: name.clone(),
                    });
                }
            }
            if !generation_space_available {
                failures.push(StageModuleError::GenerationExhausted {
                    module: name.clone(),
                });
            }
        }
        if !failures.is_empty() {
            return Err(ModuleActivationBatchReservationRejection {
                failure: ModuleActivationBatchReservationFailure::Rejected(failures),
                requested: candidates,
            });
        }

        let mut claims = Vec::new();
        if claims.try_reserve_exact(candidates.len()).is_err() {
            return Err(ModuleActivationBatchReservationRejection {
                failure: ModuleActivationBatchReservationFailure::ActivationStorage,
                requested: candidates,
            });
        }
        let mut prepared = Vec::new();
        if prepared.try_reserve_exact(candidates.len()).is_err() {
            return Err(ModuleActivationBatchReservationRejection {
                failure: ModuleActivationBatchReservationFailure::ActivationStorage,
                requested: candidates,
            });
        }
        let mut tokens = Vec::new();
        if tokens.try_reserve_exact(candidates.len()).is_err() {
            return Err(ModuleActivationBatchReservationRejection {
                failure: ModuleActivationBatchReservationFailure::ActivationStorage,
                requested: candidates,
            });
        }
        let mut generations = Vec::new();
        if generations.try_reserve_exact(candidates.len()).is_err() {
            return Err(ModuleActivationBatchReservationRejection {
                failure: ModuleActivationBatchReservationFailure::ActivationStorage,
                requested: candidates,
            });
        }
        let mut planned_generation = self.candidate_generation;
        for _ in &candidates {
            let Some(generation) = planned_generation.issue() else {
                for (_, info, _) in &candidates {
                    failures.push(StageModuleError::GenerationExhausted {
                        module: info.name.clone(),
                    });
                }
                return Err(ModuleActivationBatchReservationRejection {
                    failure: ModuleActivationBatchReservationFailure::Rejected(failures),
                    requested: candidates,
                });
            };
            generations.push(generation);
        }
        if self.modules.try_reserve(candidates.len()).is_err() {
            return Err(ModuleActivationBatchReservationRejection {
                failure: ModuleActivationBatchReservationFailure::ActivationStorage,
                requested: candidates,
            });
        }

        let code_server_id = self.code_server_identity();
        for ((module, info, source_path), generation) in candidates.into_iter().zip(generations) {
            let name = info.name.clone();
            let control = Arc::new(ModuleActivationControl::new());
            tokens.push(StagedModuleToken {
                module: name.clone(),
                code_server_id: self.code_server_id,
                generation,
            });
            claims.push(ModuleActivationClaim {
                module_name: name,
                domain: self.domain.clone(),
                code_server_id,
                generation,
                control,
                payload: Some(ModuleActivationClaimPayload {
                    module,
                    info,
                    source_path,
                }),
                activated: None,
                owns_reservation: true,
            });
        }

        self.candidate_generation = planned_generation;
        for claim in &claims {
            let entry = self
                .modules
                .entry(claim.module_name.clone())
                .or_insert_with(|| ModuleEntry::new(claim.module_name.clone()));
            debug_assert!(entry.activation_reservation.is_none());
            entry.activation_reservation = Some(ModuleActivationReservation {
                generation: claim.generation,
                control: Arc::clone(&claim.control),
            });
        }
        Ok(ModuleActivationBatchClaim {
            claims,
            prepared,
            tokens,
        })
    }

    /// Observe the exact reservation currently blocking a module mutation.
    #[doc(hidden)]
    pub fn module_activation_retry(&self, name: &Atom) -> Option<ModuleActivationRetry> {
        let reservation = self.modules.get(name)?.activation_reservation.as_ref()?;
        (reservation.control.resolution().is_none()).then(|| ModuleActivationRetry {
            control: Arc::clone(&reservation.control),
            resolution: reservation.control.resolved.subscribe(),
        })
    }

    /// Classify and retain the exact reservation blocking one locked mutation.
    ///
    /// The control is cloned from the occupied entry before a receiver is
    /// created. If its out-of-lock owner resolves between that classification
    /// and receiver creation, `watch::subscribe` observes the already-published
    /// terminal and the rejected mutator wakes immediately.
    fn probe_module_activation_retry(&mut self, name: &Atom) -> Option<ModuleActivationRetry> {
        use std::collections::hash_map::Entry;

        let control = match self.modules.entry(name.clone()) {
            Entry::Vacant(_) => return None,
            Entry::Occupied(mut occupied) => {
                let reservation = occupied.get().activation_reservation.as_ref()?;
                let control = Arc::clone(&reservation.control);
                if control.resolution().is_some() {
                    let remove_entry = {
                        let entry = occupied.get_mut();
                        entry.activation_reservation = None;
                        !entry.has_generation()
                    };
                    if remove_entry {
                        occupied.remove();
                    }
                    return None;
                }
                control
            }
        };

        #[cfg(test)]
        MODULE_ACTIVATION_RETRY_PROBE_RESOLUTION.with(|armed| {
            if let Some(resolution) = armed.take() {
                assert!(
                    control.resolve(resolution),
                    "the armed retry probe resolves the classified reservation"
                );
            }
        });

        let resolution = control.resolved.subscribe();
        Some(ModuleActivationRetry {
            control,
            resolution,
        })
    }

    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    fn validate_prepared_activation(
        &self,
        candidate: &PreparedActivatedModuleCandidate,
    ) -> Result<(), StageModuleInvariantError> {
        if candidate.code_server_id.get() != self.code_server_id {
            return Err(StageModuleInvariantError::ForeignCodeServer);
        }
        let reservation = self
            .modules
            .get(&candidate.module_name)
            .and_then(|entry| entry.activation_reservation.as_ref())
            .ok_or(StageModuleInvariantError::StaleReservation)?;
        if reservation.generation != candidate.generation
            || !Arc::ptr_eq(&reservation.control, &candidate.control)
        {
            return Err(StageModuleInvariantError::StaleReservation);
        }
        if candidate.control.resolution().is_some() {
            return Err(StageModuleInvariantError::TerminalReservation);
        }
        let activated = candidate
            .activated
            .as_ref()
            .expect("a prepared candidate retains its activated owner");
        let info = candidate
            .info
            .as_ref()
            .expect("a prepared candidate retains its metadata");
        assert!(
            activated.belongs_to_vm(self.domain.identity()),
            "a prepared candidate must belong to its CodeServer VM"
        );
        assert_eq!(
            activated.module().module_name(),
            &candidate.module_name,
            "a prepared candidate must retain its reserved module"
        );
        assert_eq!(
            &info.name, &candidate.module_name,
            "a prepared candidate's metadata must retain its reserved module"
        );
        Ok(())
    }

    /// Install one allocation-complete activated generation as non-callable
    /// pending code.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn stage_activated(
        &mut self,
        mut candidate: PreparedActivatedModuleCandidate,
    ) -> Result<StagedModuleToken, StageActivatedRejection> {
        if let Err(error) = self.validate_prepared_activation(&candidate) {
            return Err(StageActivatedRejection {
                error,
                _candidate: candidate,
            });
        }
        let module = ActivatedExecutionModule::bind_candidate(&mut candidate);
        let callable = Arc::new(CallableGenerationRecord {
            identity: CallableGenerationIdentity {
                code_server: self.code_server_identity(),
                generation: candidate.generation,
            },
            module: Arc::clone(&module),
        });
        let info = candidate
            .info
            .take()
            .expect("a validated candidate retains metadata");
        let on_load = info
            .on_load
            .as_ref()
            .map(|_| PendingOnLoadState::AwaitingResult);
        let source_path = candidate
            .source_path
            .take()
            .expect("a validated candidate retains loaded-filename state");
        let entry = self
            .modules
            .get_mut(&candidate.module_name)
            .expect("a validated candidate retains its reserved entry");
        assert!(
            entry.pending.is_none(),
            "a reservation excludes pending code"
        );
        entry.pending = Some(PendingModule {
            module,
            callable,
            info,
            source_path,
            nif: None,
            generation: candidate.generation,
            on_load,
        });
        let reservation = entry
            .activation_reservation
            .take()
            .expect("a validated candidate retains its reservation");
        assert!(
            reservation
                .control
                .resolve(ModuleActivationResolution::Completed),
            "a validated reservation completes exactly once"
        );
        candidate.owns_reservation = false;
        Ok(StagedModuleToken {
            module: candidate.module_name.clone(),
            code_server_id: self.code_server_id,
            generation: candidate.generation,
        })
    }

    /// Complete one VM-internal activated owner without publishing code.
    ///
    /// The exact reservation, VM, code-server identity, and generation are
    /// validated before the prepared owner is moved. Success removes the
    /// invisible reservation and leaves any previously committed generation
    /// for the same name unchanged. The returned owner is not pending,
    /// current, old, callable, native-capable, NIF-associated, source-backed,
    /// or visible to ordinary code queries.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn complete_activated_direct(
        &mut self,
        mut candidate: PreparedActivatedModuleCandidate,
    ) -> Result<Arc<ActivatedExecutionModule>, CompleteActivatedDirectRejection> {
        if let Err(error) = self.validate_prepared_activation(&candidate) {
            return Err(CompleteActivatedDirectRejection {
                error,
                _candidate: candidate,
            });
        }

        let activated = ActivatedExecutionModule::bind_candidate(&mut candidate);
        let remove_entry = {
            let entry = self
                .modules
                .get_mut(&candidate.module_name)
                .expect("a validated candidate retains its reserved entry");
            let reservation = entry
                .activation_reservation
                .take()
                .expect("a validated candidate retains its reservation");
            assert!(
                reservation
                    .control
                    .resolve(ModuleActivationResolution::Completed),
                "a validated reservation completes exactly once"
            );
            !entry.has_generation()
        };
        if remove_entry {
            self.modules.remove(&candidate.module_name);
        }
        candidate.owns_reservation = false;
        Ok(activated)
    }

    /// Install a complete prepared batch without exposing a partial pending
    /// subset.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[doc(hidden)]
    pub fn stage_activated_batch(
        &mut self,
        mut batch: PreparedActivatedModuleBatchCandidate,
    ) -> Result<Vec<StagedModuleToken>, StageActivatedBatchRejection> {
        let validation_error =
            batch
                .candidates
                .iter()
                .enumerate()
                .find_map(|(position, candidate)| {
                    if batch.candidates[..position]
                        .iter()
                        .any(|earlier| earlier.module_name == candidate.module_name)
                    {
                        return Some(StageModuleInvariantError::DuplicateModule {
                            module: candidate.module_name.clone(),
                        });
                    }
                    self.validate_prepared_activation(candidate).err()
                });
        if let Some(error) = validation_error {
            return Err(StageActivatedBatchRejection {
                error,
                _batch: batch,
            });
        }

        for (position, candidate) in batch.candidates.iter().enumerate() {
            let token = &batch.tokens[position];
            assert_eq!(token.module, candidate.module_name);
            assert_eq!(token.code_server_id, self.code_server_id);
            assert_eq!(token.generation, candidate.generation);
        }

        let code_server = self.code_server_identity();
        for candidate in &mut batch.candidates {
            let module = ActivatedExecutionModule::bind_candidate(candidate);
            let callable = Arc::new(CallableGenerationRecord {
                identity: CallableGenerationIdentity {
                    code_server,
                    generation: candidate.generation,
                },
                module: Arc::clone(&module),
            });
            let info = candidate
                .info
                .take()
                .expect("a validated candidate retains metadata");
            let on_load = info
                .on_load
                .as_ref()
                .map(|_| PendingOnLoadState::AwaitingResult);
            let source_path = candidate
                .source_path
                .take()
                .expect("a validated candidate retains loaded-filename state");
            let entry = self
                .modules
                .get_mut(&candidate.module_name)
                .expect("a validated candidate retains its reserved entry");
            assert!(
                entry.pending.is_none(),
                "a reservation excludes pending code"
            );
            entry.pending = Some(PendingModule {
                module,
                callable,
                info,
                source_path,
                nif: None,
                generation: candidate.generation,
                on_load,
            });
        }
        for candidate in &mut batch.candidates {
            let reservation = self
                .modules
                .get_mut(&candidate.module_name)
                .and_then(|entry| entry.activation_reservation.take())
                .expect("a validated candidate retains its reservation");
            assert!(
                reservation
                    .control
                    .resolve(ModuleActivationResolution::Completed),
                "a validated reservation completes exactly once"
            );
            candidate.owns_reservation = false;
        }
        Ok(std::mem::take(&mut batch.tokens))
    }

    /// Abort one exact live claim without dropping its portable owner while
    /// the registry lock is held. The caller drops `claim` after releasing the
    /// CodeServer lock.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[doc(hidden)]
    pub fn abort_module_activation(
        &mut self,
        claim: &mut ModuleActivationClaim,
    ) -> Result<(), StageModuleInvariantError> {
        if claim.code_server_id.get() != self.code_server_id {
            return Err(StageModuleInvariantError::ForeignCodeServer);
        }
        let reservation = self
            .modules
            .get(&claim.module_name)
            .and_then(|entry| entry.activation_reservation.as_ref())
            .ok_or(StageModuleInvariantError::StaleReservation)?;
        if reservation.generation != claim.generation
            || !Arc::ptr_eq(&reservation.control, &claim.control)
        {
            return Err(StageModuleInvariantError::StaleReservation);
        }
        match claim.control.resolution() {
            None => {
                assert!(claim.control.resolve(ModuleActivationResolution::Aborted));
            }
            Some(ModuleActivationResolution::Aborted) => {}
            Some(ModuleActivationResolution::Completed) => {
                return Err(StageModuleInvariantError::TerminalReservation);
            }
        }
        claim.owns_reservation = false;
        self.reconcile_module_activation(&claim.module_name);
        Ok(())
    }

    /// Abort every still-live reservation in one exact activation batch.
    ///
    /// Validation completes for the whole batch before any control reaches a
    /// terminal state. The caller may therefore release the CodeServer lock
    /// before dropping the portable module owners retained by `batch`.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[doc(hidden)]
    pub fn abort_module_activation_batch(
        &mut self,
        batch: &mut ModuleActivationBatchClaim,
    ) -> Result<(), StageModuleInvariantError> {
        for (position, claim) in batch.claims.iter().enumerate() {
            if batch.claims[..position]
                .iter()
                .any(|earlier| earlier.module_name == claim.module_name)
            {
                return Err(StageModuleInvariantError::DuplicateModule {
                    module: claim.module_name.clone(),
                });
            }
            if claim.code_server_id.get() != self.code_server_id {
                return Err(StageModuleInvariantError::ForeignCodeServer);
            }
            let reservation = self
                .modules
                .get(&claim.module_name)
                .and_then(|entry| entry.activation_reservation.as_ref())
                .ok_or(StageModuleInvariantError::StaleReservation)?;
            if reservation.generation != claim.generation
                || !Arc::ptr_eq(&reservation.control, &claim.control)
            {
                return Err(StageModuleInvariantError::StaleReservation);
            }
            if claim.control.resolution() == Some(ModuleActivationResolution::Completed) {
                return Err(StageModuleInvariantError::TerminalReservation);
            }
        }
        for (position, candidate) in batch.prepared.iter().enumerate() {
            if batch.prepared[..position]
                .iter()
                .any(|earlier| earlier.module_name == candidate.module_name)
                || batch
                    .claims
                    .iter()
                    .any(|claim| claim.module_name == candidate.module_name)
            {
                return Err(StageModuleInvariantError::DuplicateModule {
                    module: candidate.module_name.clone(),
                });
            }
            if candidate.code_server_id.get() != self.code_server_id {
                return Err(StageModuleInvariantError::ForeignCodeServer);
            }
            let reservation = self
                .modules
                .get(&candidate.module_name)
                .and_then(|entry| entry.activation_reservation.as_ref())
                .ok_or(StageModuleInvariantError::StaleReservation)?;
            if reservation.generation != candidate.generation
                || !Arc::ptr_eq(&reservation.control, &candidate.control)
            {
                return Err(StageModuleInvariantError::StaleReservation);
            }
            if candidate.control.resolution() == Some(ModuleActivationResolution::Completed) {
                return Err(StageModuleInvariantError::TerminalReservation);
            }
        }

        for claim in &mut batch.claims {
            match claim.control.resolution() {
                None => {
                    if !claim.control.resolve(ModuleActivationResolution::Aborted) {
                        return Err(StageModuleInvariantError::TerminalReservation);
                    }
                }
                Some(ModuleActivationResolution::Aborted) => {}
                Some(ModuleActivationResolution::Completed) => {
                    return Err(StageModuleInvariantError::TerminalReservation);
                }
            }
            claim.owns_reservation = false;
            self.reconcile_module_activation(&claim.module_name);
        }
        for candidate in &mut batch.prepared {
            match candidate.control.resolution() {
                None => {
                    if !candidate
                        .control
                        .resolve(ModuleActivationResolution::Aborted)
                    {
                        return Err(StageModuleInvariantError::TerminalReservation);
                    }
                }
                Some(ModuleActivationResolution::Aborted) => {}
                Some(ModuleActivationResolution::Completed) => {
                    return Err(StageModuleInvariantError::TerminalReservation);
                }
            }
            candidate.owns_reservation = false;
            self.reconcile_module_activation(&candidate.module_name);
        }
        Ok(())
    }

    /// Return the candidate awaiting an `on_load` decision for `name`.
    ///
    /// This query is intentionally separate from [`Self::current_module`]: a
    /// pending candidate is not callable and does not make `is_loaded` true.
    pub fn pending_module(&self, name: &Atom) -> Option<&PendingModule> {
        self.modules.get(name)?.pending.as_ref()
    }

    /// Commit the token's staged candidate as one atomic generation transition.
    ///
    /// With no current generation this is a first load. Otherwise the complete
    /// current generation moves to old before the complete candidate becomes
    /// current. NIF interception is recorded here, never at stage time.
    ///
    /// # Errors
    ///
    /// Returns [`PendingModuleError`] when the module has no staged candidate
    /// (`NoCandidate`), the token belongs to another code server or an earlier
    /// candidate (`StaleCandidate`), the candidate is still running its NIF
    /// initialization callback (`NifLoadInFlight`), or its resource types
    /// collide with the VM's resource table (`ResourceType`). Because this
    /// operation consumes the token, a precommit error terminal-aborts the
    /// exact offered candidate. A foreign or stale token cannot remove a newer
    /// candidate.
    ///
    /// # Panics
    ///
    /// Does not panic under ordinary use. The internal
    /// `entry.pending.take().expect("candidate was just observed")` is safe
    /// by construction: this method holds `&mut self` for its whole body, so
    /// nothing can clear `pending` between the `NoCandidate` check above and
    /// the `take()` a few lines later.
    pub fn commit_staged_module(
        &mut self,
        token: StagedModuleToken,
    ) -> Result<LoadResult, PendingModuleError> {
        let timed = tracing::enabled!(
            target: "dreamvm_code_server::load",
            tracing::Level::TRACE
        );
        let started = timed.then(std::time::Instant::now);
        if let Err(error) = self.validate_staged_publication_token(&token) {
            // The consumed token cannot be returned to its caller. Make the
            // exact candidate terminal instead of orphaning a pending
            // generation with no remaining finalization authority.
            let _ = self.abort_staged_module_ref(&token);
            return Err(error);
        }
        self.observed_nif_interceptions.reserve(1);
        let mut prepared = self.prepare_staged_module_metadata(&token);
        if let Err(error) = self.publish_staged_module_resource_types(&token, &mut prepared) {
            let _ = self.abort_staged_module_ref(&token);
            return Err(error);
        }
        Ok(self.commit_prepared_staged_module(token, prepared, None, started))
    }

    /// Discard the token's staged candidate without changing current or old code.
    ///
    /// Aborting a first load removes the otherwise-empty registry entry, so it
    /// remains absent from current lookup and registry enumeration.
    ///
    /// # Errors
    ///
    /// Returns [`PendingModuleError::NoCandidate`] when the module has no
    /// staged candidate, or [`PendingModuleError::StaleCandidate`] when the
    /// token belongs to another code server or an earlier candidate.
    ///
    /// # Panics
    ///
    /// Does not panic under ordinary use. The internal
    /// `entry.pending.take().expect("candidate was just observed")` is safe
    /// by construction: this method holds `&mut self` for its whole body, so
    /// nothing can clear `pending` between the `NoCandidate` check above and
    /// the `take()` a few lines later.
    pub fn abort_staged_module(
        &mut self,
        token: StagedModuleToken,
    ) -> Result<(), PendingModuleError> {
        self.abort_staged_module_ref(&token)
    }

    /// Announce and record a native NIF-package interception when its module
    /// loads. Loud-once on the collision; warn-not-fail on version drift.
    ///
    /// No-op for any module not in [`crate::nif_interception`], the common
    /// case, one cheap linear scan of a handful of static entries.
    fn note_nif_interception(&mut self, module: &str, vsn: Option<&str>) {
        let Some(entry) = crate::nif_interception::by_module(module) else {
            return;
        };
        let first_seen = self.observed_nif_interceptions.insert(entry.package);
        if first_seen {
            tracing::info!(
                package = entry.package,
                module,
                native_impl = entry.native_impl,
                verified_against = entry.verified_against.provenance,
                "Native NIF interception: DREAM serves this package's NIF surface \
                 with native kernels; the .so is not loaded"
            );
        }
        // Drift is a real per-load signal (a drifted reload is worth re-flagging),
        // so it is not gated on first_seen -- but it only fires for a module that
        // carries a range-checkable `-vsn`; an implicit MD5 vsn stays silent.
        if let Some(vsn) = vsn
            && entry.verified_against.is_drift(vsn)
        {
            tracing::warn!(
                package = entry.package,
                module,
                loaded_vsn = vsn,
                verified_against = entry.verified_against.provenance,
                "Native NIF interception: loaded module version is outside the \
                 verified-against range; native kernels may not match this \
                 package version (warn-not-fail)"
            );
        }
    }

    /// The native NIF-package interceptions this code server has observed at
    /// load, keyed by package name.
    ///
    /// This is the read seam used by `dreamvm:native_info`.
    pub fn observed_nif_interceptions(&self) -> &HashSet<&'static str> {
        &self.observed_nif_interceptions
    }

    /// Whether a `CodeServer::load_module` of `name` would succeed without a
    /// preceding purge or pending-candidate finalization.
    ///
    /// This is the purge-state probe the cluster-reload coordinator needs at
    /// *prepare* time so that a `prepared` vote implies the per-node commit can
    /// install. A module that is unregistered, holds only a `curr`, or holds
    /// only a deleted `old` generation can load. A pending candidate or two
    /// occupied callable slots makes the immediate compatibility load return
    /// [`LoadResult::NotPurged`].
    ///
    /// This is the pure-predicate version of OTP's `code_server` prepare-old
    /// branch, which returns `{error, not_purged}` when preparing a new
    /// generation would require a third callable slot.
    pub fn can_load(&self, name: &Atom) -> bool {
        match self.modules.get(name) {
            None => true,
            Some(entry) => {
                entry
                    .activation_reservation
                    .as_ref()
                    .is_none_or(|reservation| reservation.control.resolution().is_some())
                    && entry.pending.is_none()
                    && !entry
                        .callable_old
                        .as_ref()
                        .is_some_and(|old| old.is_retiring() && old.has_live_leases())
                    && !(entry.curr.is_some() && self.has_old_code(name))
            }
        }
    }

    /// Classify canonical load-binary staging before sticky validation.
    #[doc(hidden)]
    pub fn load_binary_stage_state(&mut self, name: &Atom) -> LoadBinaryStageState {
        if let Some(retry) = self.probe_module_activation_retry(name) {
            return LoadBinaryStageState::ActivationReserved(retry);
        }
        self.reconcile_abandoned_hard_purge(name);
        let Some(entry) = self.modules.get(name) else {
            return LoadBinaryStageState::Ready;
        };
        if entry.pending.is_some() {
            return LoadBinaryStageState::PendingCandidate;
        }
        match entry.callable_old.as_ref() {
            Some(CallableOldGeneration::PurgePending { control, .. })
                if control.current().is_none() =>
            {
                LoadBinaryStageState::PurgePending(CallableGenerationRetry {
                    resolution: control.resolution.subscribe(),
                    control: Arc::clone(control),
                })
            }
            Some(CallableOldGeneration::PurgeKilling { control, .. })
                if control.current().is_none() =>
            {
                LoadBinaryStageState::PurgeKilling(CallableGenerationRetry {
                    resolution: control.resolution.subscribe(),
                    control: Arc::clone(control),
                })
            }
            Some(old) if old.is_retiring() => LoadBinaryStageState::PurgeRetiring,
            _ if entry.curr.is_some() && entry.old.is_some() => LoadBinaryStageState::OccupiedOld,
            _ => LoadBinaryStageState::Ready,
        }
    }

    /// Attach a linked module-keyed Rustler registration to the exact calling
    /// code generation.
    ///
    /// OTP implements `load_nif/2` as an instruction because the caller's
    /// program counter identifies current, old, or the `on_load` candidate.
    /// DREAM uses `DreamModule` object identity for the same purpose. The
    /// immutable registration inventory only declares availability; this
    /// per-code-server state records whether one VM loaded it.
    ///
    /// Rustler compatibility seam. DREAM-native extensions should use the
    /// basename-keyed interception and ordinary code-loading path.
    #[doc(hidden)]
    pub fn begin_module_nif_load(
        &mut self,
        caller: &ActivatedExecutionModule,
    ) -> ModuleNifLoadResult {
        use crate::nif_interception::{module_has_owned_native_surface, module_interception};

        let caller_module = caller.module().module_name();
        if let Some(retry) = self.probe_module_activation_retry(caller_module) {
            return ModuleNifLoadResult::ActivationReserved(retry);
        }
        let module = caller_module.as_str();
        let Some(interception) = module_interception(module) else {
            return ModuleNifLoadResult::NotIntercepted;
        };
        if !module_has_owned_native_surface(interception) {
            return ModuleNifLoadResult::UnsupportedEmptyRegistration;
        }

        let attempt_id = self.next_module_nif_attempt;
        self.next_module_nif_attempt = self
            .next_module_nif_attempt
            .checked_add(1)
            .expect("one code server cannot begin u64::MAX module NIF loads");

        let Some(entry) = self.modules.get_mut(caller.module().module_name()) else {
            return ModuleNifLoadResult::UnknownGeneration;
        };

        if entry
            .old
            .as_deref()
            .is_some_and(|old| std::ptr::eq(old, caller))
        {
            return ModuleNifLoadResult::OldCode;
        }

        let caller_is_pending = entry
            .pending
            .as_ref()
            .is_some_and(|pending| std::ptr::eq(pending.module.as_ref(), caller));
        let caller_is_current = entry
            .curr
            .as_deref()
            .is_some_and(|current| std::ptr::eq(current, caller));
        if !caller_is_pending && !caller_is_current {
            return ModuleNifLoadResult::UnknownGeneration;
        }

        // While an on_load candidate exists, OTP targets that candidate even
        // if the direct instruction happened to run from the current code.
        // Caller identity still rejects old/foreign code; module on_load state
        // selects `this_mi` (`erl_nif.c::erts_load_nif`).
        if let Some(pending) = entry.pending.as_mut() {
            let predecessor_has_nif = if entry.curr.is_some() {
                entry.nif.is_some()
            } else {
                entry.nif_old.is_some()
            };
            if pending.nif.is_some() {
                return ModuleNifLoadResult::Reload;
            }
            if predecessor_has_nif {
                return ModuleNifLoadResult::Upgrade;
            }
            let generation = pending.generation;
            pending.nif = Some(ModuleNifBinding::Loading { attempt_id });
            return ModuleNifLoadResult::Started(ModuleNifLoadAttempt {
                module: caller.module().module_name().clone(),
                code_server_id: self.code_server_id,
                attempt_id,
                target: ModuleNifLoadTarget::Pending { generation },
                interception,
            });
        }

        if caller_is_current {
            if entry.nif.is_some() {
                return ModuleNifLoadResult::Reload;
            }
            if entry.nif_old.is_some() {
                return ModuleNifLoadResult::Upgrade;
            }
            entry.nif = Some(ModuleNifBinding::Loading { attempt_id });
            return ModuleNifLoadResult::Started(ModuleNifLoadAttempt {
                module: caller.module().module_name().clone(),
                code_server_id: self.code_server_id,
                attempt_id,
                target: ModuleNifLoadTarget::Current {
                    module: entry
                        .curr
                        .as_ref()
                        .expect("caller was identified as current")
                        .clone(),
                },
                interception,
            });
        }

        // A pending caller cannot reach this branch because its slot was
        // observed above; keep the fallback loud if a transition invariant is
        // ever broken.
        ModuleNifLoadResult::UnknownGeneration
    }

    /// Commit or roll back a callback result against its exact load attempt.
    ///
    /// `resources = None` is a veto (automatic registration failure, callback
    /// `false`, or panic) and clears only this attempt's staging marker. A
    /// successful set becomes immutable generation-owned state. Any intervening
    /// abort, replacement, or retry makes the token stale and publishes nothing.
    ///
    /// Rustler compatibility seam. Only the interpreter's Rustler load adapter
    /// should finalize this token; native extensions use ordinary assembly.
    ///
    /// # Errors
    ///
    /// Returns [`ModuleNifFinalizeError::Stale`] when the attempt no longer
    /// owns the generation slot it began against, and
    /// [`ModuleNifFinalizeError::ResourceType`] when a resource type in
    /// `resources` is still searchable in this VM.
    #[doc(hidden)]
    pub fn finalize_module_nif_load(
        &mut self,
        attempt: ModuleNifLoadAttempt,
        resources: Option<dreamvm_resources::NativeResourceSet>,
    ) -> Result<(), ModuleNifFinalizeError> {
        let resource_domain = Arc::clone(&self.native_resource_domain);
        let ModuleNifLoadAttempt {
            module,
            code_server_id,
            attempt_id,
            target,
            interception,
        } = attempt;
        if code_server_id != self.code_server_id {
            return Err(ModuleNifFinalizeError::Stale { module });
        }
        let Some(entry) = self.modules.get_mut(&module) else {
            return Err(ModuleNifFinalizeError::Stale { module });
        };

        let (binding, publish_now) = match target {
            ModuleNifLoadTarget::Pending { generation } => {
                let Some(pending) = entry.pending.as_mut() else {
                    return Err(ModuleNifFinalizeError::Stale { module });
                };
                if pending.generation != generation {
                    return Err(ModuleNifFinalizeError::Stale { module });
                }
                (&mut pending.nif, false)
            }
            ModuleNifLoadTarget::Current { module: target } => {
                if !entry
                    .curr
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &target))
                {
                    return Err(ModuleNifFinalizeError::Stale { module });
                }
                (&mut entry.nif, true)
            }
        };
        if !matches!(
            binding,
            Some(ModuleNifBinding::Loading {
                attempt_id: active
            }) if *active == attempt_id
        ) {
            return Err(ModuleNifFinalizeError::Stale { module });
        }

        let finalized_binding = match resources {
            Some(resources) => {
                let resources =
                    Arc::new(resources.bind_to_domain(resource_domain, interception.module));
                let opened = if publish_now {
                    resources.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
                } else {
                    resources
                        .preflight_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
                };
                if let Err(source) = opened {
                    *binding = None;
                    return Err(ModuleNifFinalizeError::ResourceType { module, source });
                }
                Some(ModuleNifBinding::Loaded {
                    resources,
                    searchable: publish_now,
                })
            }
            None => None,
        };
        *binding = finalized_binding;
        Ok(())
    }

    /// Resolve native resource registrations for one exact owned generation.
    ///
    /// Pointer identity is deliberate: a same-named `DreamModule` constructed
    /// elsewhere cannot borrow the current generation's native state. The
    /// returned `Arc` is also the generation lease retained by future resource
    /// allocations after delete/purge removes the code-server binding.
    ///
    /// Rustler compatibility seam. DREAM-native resources should carry
    /// `dreamvm_resources::Resource<T>` or `ResourceRef` explicitly rather
    /// than resolve a module-keyed generation.
    #[doc(hidden)]
    pub fn module_nif_resources(
        &self,
        module: &ActivatedExecutionModule,
    ) -> Option<Arc<dreamvm_resources::NativeResourceSet>> {
        match self.module_nif_binding(module)? {
            ModuleNifBinding::Loaded { resources, .. } => Some(Arc::clone(resources)),
            ModuleNifBinding::Loading { .. } => None,
        }
    }

    /// Whether a linked module-keyed NIF interception has completed for its
    /// exact current code generation.
    ///
    /// `Some(false)` deliberately distinguishes a wrapper that is merely
    /// present in a scheduler dispatch table from one whose `load_nif`
    /// transaction committed. `None` means the module has no linked
    /// interception and therefore does not need this additional readiness
    /// authority.
    ///
    /// Rustler compatibility seam. DREAM-native extensions use basename-keyed
    /// interception and ordinary module readiness.
    #[doc(hidden)]
    pub fn module_nif_interception_ready(&self, module: &Atom) -> Option<bool> {
        crate::nif_interception::module_interception(module.as_str())?;
        Some(
            self.current_module(module)
                .is_some_and(|current| self.module_nif_resources(current).is_some()),
        )
    }

    /// Number of native resource types committed for an exact owned generation.
    ///
    /// Returns `None` for an unregistered, foreign, or in-flight generation.
    /// This is Rustler compatibility introspection; DREAM-native resources use
    /// their explicit resource handles and registries.
    #[doc(hidden)]
    pub fn module_nif_resource_count(&self, module: &ActivatedExecutionModule) -> Option<usize> {
        match self.module_nif_binding(module)? {
            ModuleNifBinding::Loaded { resources, .. } => Some(resources.len()),
            ModuleNifBinding::Loading { .. } => None,
        }
    }

    /// Native binding attached to one exact current, old, or pending module.
    fn module_nif_binding(&self, module: &ActivatedExecutionModule) -> Option<&ModuleNifBinding> {
        let entry = self.modules.get(module.module().module_name())?;
        if entry
            .curr
            .as_deref()
            .is_some_and(|current| std::ptr::eq(current, module))
        {
            entry.nif.as_ref()
        } else if entry
            .old
            .as_deref()
            .is_some_and(|old| std::ptr::eq(old, module))
        {
            entry.nif_old.as_ref()
        } else if entry
            .pending
            .as_ref()
            .is_some_and(|pending| std::ptr::eq(pending.module.as_ref(), module))
        {
            entry
                .pending
                .as_ref()
                .and_then(|pending| pending.nif.as_ref())
        } else {
            None
        }
    }

    /// Move the complete current generation to old without installing a
    /// replacement.
    ///
    /// Pending candidates are independent and remain staged. Callers map the
    /// typed outcome to `code:delete/1` or raw `erlang:delete_module/1` terms.
    pub fn delete_current(&mut self, name: &Atom) -> DeleteResult {
        if self.module_activation_is_reserved(name) {
            return DeleteResult::ActivationReserved;
        }
        self.reconcile_abandoned_hard_purge(name);
        let Some(entry) = self.modules.get_mut(name) else {
            return DeleteResult::NotLoaded;
        };
        if entry.old.is_some() {
            return DeleteResult::OldOccupied;
        }
        if entry.curr.is_none() {
            return DeleteResult::NotLoaded;
        }
        if entry.nif.as_ref().is_some_and(ModuleNifBinding::is_loading) {
            return DeleteResult::NifLoadInFlight;
        }
        if let Some(callable) = entry.callable.take() {
            // A deleted module keeps running the generation it was deleted
            // from, so its callable authority follows the module to `old`
            // rather than closing.
            entry.callable_old = Some(CallableOldGeneration::Old(callable));
        }
        entry.old = entry.curr.take();
        entry.info_old = entry.info.take();
        entry.source_path_old = entry.source_path.take();
        entry.nif_old = entry.nif.take();
        if entry.native_generation.is_none()
            && let Some(record) = &entry.native_generation_record
        {
            record.abandon_prepared();
        }
        entry.native_generation_record_old = entry.native_generation_record.take();
        entry.native_generation_old = entry.native_generation.take().and_then(|seal| {
            seal.record
                .transition(CommittedGenerationLifecycle::Old)
                .then_some(seal)
        });
        entry.debug_assert_callable_pairing();
        DeleteResult::Deleted
    }

    /// Reverse the most recent [`LoadResult::Upgraded`] swap: re-promote `old`
    /// back to `curr`, discarding the current generation.
    ///
    /// This is the registry leg of a cluster-reload rollback. After a hot reload
    /// installs v2 as `curr` (v1 demoted to `old`), an operator- or
    /// failure-driven rollback re-promotes v1: `curr` is dropped and `old`
    /// becomes `curr` again. The two-version model already retains the prior
    /// generation until it is purged, so rollback is a swap, not a reload.
    ///
    /// Returns:
    /// - [`RollbackResult::RolledBack`] when an `old` generation existed and was
    ///   re-promoted (the common case: rolling back a still-unpurged upgrade).
    /// - [`RollbackResult::NoPriorGeneration`] when there is no `old` to roll back
    ///   to (a fresh first-ever load, or the old generation was already purged).
    ///   The caller must treat this as a failed rollback: there is nothing to
    ///   restore, and silently leaving the broken `curr` in place is the hazard
    ///   the resilience guidance says to fail loud on.
    ///
    /// There is no single OTP `code:rollback/1` BIF. This explicit operator
    /// transaction is distinct from `on_load`, whose exact pending token
    /// commits or aborts before publication.
    pub fn rollback_to_old(&mut self, name: &Atom) -> RollbackResult {
        if self.module_activation_is_reserved(name) {
            return RollbackResult::ActivationReserved;
        }
        self.reconcile_abandoned_hard_purge(name);
        let entry = match self.modules.get_mut(name) {
            Some(e) => e,
            None => return RollbackResult::NoPriorGeneration,
        };
        if entry.old.is_none() {
            return RollbackResult::NoPriorGeneration;
        }
        if matches!(
            entry.callable_old,
            Some(
                CallableOldGeneration::PurgePending { .. }
                    | CallableOldGeneration::PurgeKilling { .. }
            )
        ) {
            return RollbackResult::PurgeInProgress;
        }
        // Re-promote old -> curr, discarding the current (rolled-back) version.
        // Symmetric with the on_load Keep=false restore: info and source_path
        // both follow curr so is_loaded reports the restored generation's path.
        if let Some(nif) = &mut entry.nif {
            nif.unlink_resource_types();
        }
        if entry.native_generation.is_none()
            && let Some(record) = &entry.native_generation_record
        {
            record.abandon_prepared();
        }
        if let Some(seal) = entry.native_generation.take()
            && seal
                .record
                .transition(CommittedGenerationLifecycle::Replaced)
        {
            let _ = seal
                .record
                .transition(CommittedGenerationLifecycle::Retired);
        }
        entry.native_generation_record = None;
        // The rolled-back generation retires here for the same reason a
        // rejected `on_load` retires its candidate: it was published and is
        // now being withdrawn.
        entry.callable = None;
        entry.curr = entry.old.take();
        entry.info = entry.info_old.take();
        entry.source_path = entry.source_path_old.take();
        entry.nif = entry.nif_old.take();
        if let Some(callable) = entry.callable_old.take() {
            entry.callable = Some(callable.restore_to_current());
        }
        entry.native_generation_record = entry.native_generation_record_old.take();
        entry.native_generation = entry.native_generation_old.take().and_then(|seal| {
            seal.record
                .transition(CommittedGenerationLifecycle::Current)
                .then_some(seal)
        });
        entry.debug_assert_callable_pairing();
        RollbackResult::RolledBack
    }

    // -----------------------------------------------------------------------
    // Lookup
    // -----------------------------------------------------------------------

    /// Borrow the current module for a read-only query.
    ///
    /// Returns `None` if the module is not loaded (not registered, pending
    /// first load, or only the old generation remains).
    #[must_use]
    pub fn current_module(&self, name: &Atom) -> Option<&ActivatedExecutionModule> {
        self.modules.get(name)?.curr.as_deref()
    }

    /// Acquire direct execution authority for ordinary current MFA dispatch.
    ///
    /// This is the sole name-based direct-owner acquisition. Fun-originated
    /// execution uses [`Self::admit_current_module`] and retains its callable
    /// generation lease instead.
    #[doc(hidden)]
    pub fn acquire_current_for_dispatch(
        &self,
        name: &Atom,
    ) -> Option<Arc<ActivatedExecutionModule>> {
        self.modules.get(name)?.curr.as_ref().map(Arc::clone)
    }

    /// Obtain a move-only exact identity for one logical old-code scan.
    ///
    /// A completed hard purge remains visible while admitted callable holders
    /// drain, then disappears once the registry is the record's sole owner.
    /// The returned value exposes only borrowed pointer matching.
    #[doc(hidden)]
    pub fn old_code_scan_identity(&self, name: &Atom) -> Option<OldCodeScanIdentity> {
        if !self.has_old_code(name) {
            return None;
        }
        Some(OldCodeScanIdentity {
            identity: self
                .modules
                .get(name)?
                .callable_old
                .as_ref()?
                .record()
                .identity,
            module: self.modules.get(name)?.old.clone()?,
        })
    }

    /// Look up the module entry by name.
    pub fn entry(&self, name: &Atom) -> Option<&ModuleEntry> {
        self.modules
            .get(name)
            .filter(|entry| entry.has_generation())
    }

    /// Whether a module name has any current, old, or pending generation.
    pub fn is_registered(&self, name: &Atom) -> bool {
        self.modules.get(name).is_some_and(|entry| {
            entry.curr.is_some() || entry.pending.is_some() || self.has_old_code(name)
        })
    }

    /// Whether a module is currently loaded (has a `curr` generation OR is a
    /// known ERTS preloaded module).
    ///
    /// OTP's `code:is_loaded/1` returns `{file, Filename}` or `false`. DREAM
    /// returns a bool; callers reconstruct the OTP tuple above this layer.
    ///
    /// The preloaded check covers the ERTS preloaded modules (`erlang`,
    /// `init`, `prim_file`, and the rest) that DREAM intercepts natively: they
    /// are never registered via `load_module/2`, so without the preloaded check
    /// `code:is_loaded(erlang)` returns `false` where OTP returns
    /// `{file, preloaded}`.
    ///
    /// This is for reporting only (`code:is_loaded/1`, `code:all_loaded/0`,
    /// `code:is_sticky/1`). Scheduler code-service admission uses
    /// `is_curr_loaded` (the physical `curr` slot only) so that `preloaded_set`
    /// entries do not prevent the module from being loaded from disk when first
    /// called.
    pub fn is_loaded(&self, name: &Atom) -> bool {
        let in_curr = self
            .modules
            .get(name)
            .map(|e| e.curr.is_some())
            .unwrap_or(false);
        in_curr || self.preloaded_set.contains(name)
    }

    /// Whether `name` has a `curr` entry in the registry. Does not count
    /// `preloaded_set` entries.
    ///
    /// The scheduler code-service path uses this as its physical-load
    /// short-circuit. A preloaded name without a current generation still needs
    /// its wrapper or resolved BEAM image activated before dispatch.
    pub fn is_curr_loaded(&self, name: &Atom) -> bool {
        self.modules
            .get(name)
            .map(|e| e.curr.is_some())
            .unwrap_or(false)
    }

    /// Whether the named module has logically visible old code.
    ///
    /// This normally mirrors physical old-slot residence. A completed
    /// `PurgeRetiring` slot becomes logically absent after its last admitted
    /// lease drains, before the next applicable mutation clears the physical
    /// record.
    pub fn has_old_code(&self, name: &Atom) -> bool {
        self.modules.get(name).is_some_and(|entry| {
            entry.old.is_some()
                && entry
                    .callable_old
                    .as_ref()
                    .is_none_or(CallableOldGeneration::is_logically_resident)
        })
    }

    /// Whether `name` is a sticky module.
    ///
    /// Mirrors OTP's `code:is_sticky/1`:
    /// `erlang:module_loaded(M) andalso (the {sticky, M} record exists)`. A
    /// module that is flagged sticky but not loaded reports `false`; the flag
    /// alone is not enough.
    pub fn is_sticky(&self, name: &Atom) -> bool {
        self.is_loaded(name) && self.sticky_modules.contains(name)
    }

    /// Whether `name` carries the sticky flag, ignoring whether it is loaded.
    ///
    /// OTP's `is_sticky/2` is `module_loaded(M) andalso flagged`. The registry's
    /// own [`is_sticky`](Self::is_sticky) AND-s the flag with this registry's
    /// `curr`-slot view of "loaded", which misses modules that are callable via
    /// the interpreter's flat dispatch `module_table` but were never registered
    /// in the code-server `curr` slot (preloaded or auto-loaded stdlib modules
    /// like `lists`). Callers that have the wider `module_loaded/1` union in
    /// hand combine this flag-only check with that union to reproduce OTP's
    /// exact `is_sticky` semantics for those modules. Used by the interp-level
    /// `code:is_sticky/1` and sticky load-path guards.
    pub fn is_flagged_sticky(&self, name: &Atom) -> bool {
        self.sticky_modules.contains(name)
    }

    /// Flag `name` as sticky.
    ///
    /// Mirrors OTP's `code:stick_dir/1`, which inserts one `{{sticky, M},
    /// true}` record per `.beam` in the directory. The per-module flag is the
    /// unit of stickiness, not the directory.
    ///
    /// # Errors
    ///
    /// Returns the exact activation retry while an invisible candidate owns
    /// the module name.
    pub fn stick_module(&mut self, name: Atom) -> Result<(), ModuleActivationRetry> {
        if let Some(retry) = self.probe_module_activation_retry(&name) {
            return Err(retry);
        }
        self.sticky_modules.insert(name);
        Ok(())
    }

    /// Clear the sticky flag on `name`.
    ///
    /// Mirrors OTP's `code:unstick_dir/1`, which deletes the `{sticky, M}`
    /// record per `.beam`.
    ///
    /// # Errors
    ///
    /// Returns the exact activation retry while an invisible candidate owns
    /// the module name.
    pub fn unstick_module(&mut self, name: &Atom) -> Result<(), ModuleActivationRetry> {
        if let Some(retry) = self.probe_module_activation_retry(name) {
            return Err(retry);
        }
        self.sticky_modules.remove(name);
        Ok(())
    }

    /// Return the recorded loaded-from filename for the current generation of
    /// `name`, if any.
    ///
    /// Used by `code:is_loaded/1` and `code:which/1` to return the OTP-shaped
    /// `{file, Filename}` / `Filename` response. Returns `None` if the module is
    /// not loaded or if no filename was recorded for an ordinary in-memory
    /// module.
    ///
    /// ERTS preloaded modules (in `preloaded_set`) surface as
    /// `Some(LoadedFilename::Atom("preloaded"))` when their current generation
    /// has no more specific recorded filename. A path or atom recorded for the
    /// current generation takes precedence.
    pub fn source_path(&self, name: &Atom) -> Option<&LoadedFilename> {
        if let Some(filename) = self
            .modules
            .get(name)
            .filter(|entry| entry.curr.is_some())
            .and_then(|entry| entry.source_path.as_ref())
        {
            return Some(filename);
        }

        // We return a reference to a static value because the borrow must
        // outlive the returned reference. Callers that need an owned value
        // reconstruct it.
        if self.preloaded_set.contains(name) {
            return Some(LoadedFilename::preloaded_ref());
        }
        None
    }

    /// Register `name` as an ERTS preloaded module.
    ///
    /// OTP loads the modules in `erts/preloaded/src/` before `code_server`
    /// starts and reports them via `code:all_loaded/0` with `{M, preloaded}`.
    /// DREAM intercepts their BIFs natively without loading a `.beam`, so they
    /// are never passed through `load_module/2`. Registering them here makes
    /// `code:is_loaded/1` and `code:all_loaded/0` report them correctly. OTP
    /// marks every preloaded module sticky as part of the same startup insert.
    ///
    /// # Errors
    ///
    /// Returns the exact activation retry while an invisible candidate owns
    /// the module name.
    pub fn register_preloaded(&mut self, name: Atom) -> Result<(), ModuleActivationRetry> {
        if let Some(retry) = self.probe_module_activation_retry(&name) {
            return Err(retry);
        }
        self.sticky_modules.insert(name.clone());
        self.preloaded_set.insert(name);
        Ok(())
    }

    /// Iterator over all module names registered as ERTS preloaded.
    ///
    /// Used by `code:all_loaded/0` to include preloaded modules in the result
    /// even when they have no `curr` code-server entry.
    pub fn preloaded_names(&self) -> impl Iterator<Item = &Atom> {
        self.preloaded_set.iter()
    }

    /// Whether `name` is registered as an ERTS preloaded module.
    ///
    /// Used by `erlang:get_module_info/{1,2}` to answer correctly for a
    /// natively-dispatched preloaded module (`erlang`, `init`, ...) that has no
    /// `DreamModule` in the module table or `curr` slot: OTP reports
    /// `module_loaded(erlang)` as `true` and `get_module_info(erlang, _)` as a
    /// real answer, so DREAM must not raise `badarg` for the same query.
    pub fn is_preloaded(&self, name: &Atom) -> bool {
        self.preloaded_set.contains(name)
    }

    /// Record a filesystem path as the loaded-from filename for the current
    /// generation of `name`.
    ///
    /// Called by the scheduler load transaction after a successful on-disk
    /// activation so that `code:is_loaded/1` can return the absolute path.
    ///
    /// # Errors
    ///
    /// Returns the exact activation retry while an invisible candidate owns
    /// the module name.
    pub fn set_source_path(
        &mut self,
        name: &Atom,
        path: PathBuf,
    ) -> Result<(), ModuleActivationRetry> {
        self.set_loaded_filename(name, LoadedFilename::Path(path))
    }

    /// Record the loaded-from filename for the current generation of `name`,
    /// preserving the OTP term type (charlist path vs. atom).
    ///
    /// Called by the `code:load_binary/3` intercept, whose `Filename` argument
    /// may be either a charlist or an atom (for example the `cover` tool's
    /// `cover_compiled`). OTP records `File` verbatim in the module database;
    /// this preserves the distinction so `code:which/1` reports an atom for an
    /// atom filename.
    ///
    /// # Errors
    ///
    /// Returns the exact activation retry while an invisible candidate owns
    /// the module name.
    pub fn set_loaded_filename(
        &mut self,
        name: &Atom,
        filename: LoadedFilename,
    ) -> Result<(), ModuleActivationRetry> {
        if let Some(retry) = self.probe_module_activation_retry(name) {
            return Err(retry);
        }
        if let Some(entry) = self.modules.get_mut(name) {
            entry.source_path = Some(filename);
        }
        Ok(())
    }

    /// Iterator over all registered module entries.
    pub fn iter(&self) -> impl Iterator<Item = (&Atom, &ModuleEntry)> {
        self.modules
            .iter()
            .filter(|(_, entry)| entry.has_generation())
    }

    /// Number of module names with any current, old, or pending generation.
    pub fn len(&self) -> usize {
        self.modules
            .values()
            .filter(|entry| entry.has_generation())
            .count()
    }

    /// True if no module has a current, old, or pending generation.
    pub fn is_empty(&self) -> bool {
        self.modules.values().all(|entry| !entry.has_generation())
    }

    /// Snapshot the loaded module table for crashdump capture.
    ///
    /// Returns one [`ModuleSnapshot`] per module with a callable generation.
    /// Pending first loads are excluded because their code is not loaded yet.
    /// Both `curr` and `old` sizes are included when present so the dump mirrors
    /// OTP's "Current size" / "Old size" distinction in its `=mod:<name>`
    /// section.
    ///
    /// The instruction count is used to approximate the code size in bytes:
    /// each IR instruction is 1 word (8 bytes on 64-bit). This is a rough
    /// upper bound (IR instructions are larger than BEAM's compact format) but
    /// it gives operators a meaningful relative size signal rather than `null`.
    pub fn module_snapshot(&self) -> Vec<ModuleSnapshot> {
        let mut out = Vec::with_capacity(self.modules.len());
        for entry in self.modules.values() {
            let old_is_resident = self.has_old_code(&entry.name);
            if entry.curr.is_none() && !old_is_resident {
                continue;
            }
            let name = entry.name.as_str().to_owned();
            // Approximate current code size in bytes: each IR instruction is
            // one machine word (8 bytes on the target 64-bit host).
            let current_size_bytes = entry
                .curr
                .as_ref()
                .map(|dm| (dm.module().instructions.len() * std::mem::size_of::<usize>()) as u64);
            let old_size_bytes = old_is_resident
                .then_some(entry.old.as_ref())
                .flatten()
                .map(|dm| (dm.module().instructions.len() * std::mem::size_of::<usize>()) as u64);
            out.push(ModuleSnapshot {
                name,
                current_size_bytes,
                old_size_bytes,
            });
        }
        out
    }

    // -----------------------------------------------------------------------
    // Purge operations
    // -----------------------------------------------------------------------

    /// Close entry to one old callable generation before process-code scan.
    ///
    /// The returned token is the sole authority to abort or complete this
    /// attempt. A local fun resolution that reaches the old logical identity
    /// while this state is pending receives a wakeable retry instead of a
    /// lease, matching OTP's pending-purger suspension protocol.
    #[doc(hidden)]
    pub fn prepare_old_callable_purge(&mut self, name: &Atom) -> PrepareCallablePurge {
        if let Some(retry) = self.probe_module_activation_retry(name) {
            return PrepareCallablePurge::ActivationReserved(retry);
        }
        self.reconcile_abandoned_hard_purge(name);
        let Some(entry) = self.modules.get(name) else {
            return PrepareCallablePurge::NoOldGeneration;
        };
        let Some(old) = entry.callable_old.as_ref() else {
            return PrepareCallablePurge::NoOldGeneration;
        };
        match old {
            CallableOldGeneration::PurgeKilling { control, .. } => {
                return PrepareCallablePurge::AlreadyKilling(CallableGenerationRetry {
                    resolution: control.resolution.subscribe(),
                    control: Arc::clone(control),
                });
            }
            CallableOldGeneration::PurgePending { control, .. } if control.current().is_none() => {
                return PrepareCallablePurge::AlreadyPending(CallableGenerationRetry {
                    resolution: control.resolution.subscribe(),
                    control: Arc::clone(control),
                });
            }
            _ => {}
        }
        let Some(attempt) = self.callable_purge_attempt.issue() else {
            return PrepareCallablePurge::AttemptIdentityExhausted;
        };
        let code_server = self.code_server_identity();
        let entry = self
            .modules
            .get_mut(name)
            .expect("the observed old callable generation remains installed");
        let old = entry
            .callable_old
            .take()
            .expect("the observed old callable generation remains installed");
        let record = match old {
            CallableOldGeneration::Old(record) => record,
            CallableOldGeneration::PurgePending {
                record, control, ..
            } if control.current() == Some(CallablePurgeResolution::Aborted) => record,
            other => {
                let pending = match &other {
                    CallableOldGeneration::PurgePending { control, .. } => {
                        PrepareCallablePurge::AlreadyPending(CallableGenerationRetry {
                            resolution: control.resolution.subscribe(),
                            control: Arc::clone(control),
                        })
                    }
                    CallableOldGeneration::PurgeKilling { control, .. } => {
                        PrepareCallablePurge::AlreadyKilling(CallableGenerationRetry {
                            resolution: control.resolution.subscribe(),
                            control: Arc::clone(control),
                        })
                    }
                    CallableOldGeneration::Old(_) => {
                        unreachable!("an observed old generation matched above")
                    }
                };
                entry.callable_old = Some(other);
                return pending;
            }
        };
        let generation = record.identity.generation;
        let control = Arc::new(CallablePurgeControl::new());
        entry.callable_old = Some(CallableOldGeneration::PurgePending {
            record,
            attempt,
            control: Arc::clone(&control),
        });
        PrepareCallablePurge::Prepared(CallablePurgeToken {
            module: name.clone(),
            code_server,
            generation,
            attempt,
            control,
        })
    }

    /// Move one rejected on-load candidate into the hard-purge old lane.
    ///
    /// This is OTP's `purge_module(Mod, prepare_on_load)` registry transition.
    /// The exact pending owner becomes the visible old generation only after
    /// every precondition and the nonwrapping attempt identity have succeeded.
    /// Any ordinary old generation is retained privately and restored when the
    /// rejected candidate leaves the purge protocol.
    #[doc(hidden)]
    pub fn prepare_failed_on_load_purge(
        &mut self,
        name: &Atom,
    ) -> Result<CallablePurgeToken, PrepareFailedOnLoadPurgeError> {
        if self.closed {
            return Err(PrepareFailedOnLoadPurgeError::CodeServerClosed);
        }
        if let Some(retry) = self.probe_module_activation_retry(name) {
            return Err(PrepareFailedOnLoadPurgeError::ActivationReserved {
                module: name.clone(),
                retry,
            });
        }
        // Token abandonment is terminal immediately in the shared control but
        // physical lane restoration is serialized by the next CodeServer
        // mutation. Reconcile it before resolving the module-keyed retry.
        self.reconcile_abandoned_hard_purge(name);
        if !self.is_registered(name) && !self.is_preloaded(name) {
            return Err(PrepareFailedOnLoadPurgeError::NoModule {
                module: name.clone(),
            });
        }
        let entry =
            self.modules
                .get(name)
                .ok_or_else(|| PrepareFailedOnLoadPurgeError::NoCandidate {
                    module: name.clone(),
                })?;
        if entry.saved_old_during_on_load_purge.is_some() {
            return Err(PrepareFailedOnLoadPurgeError::PurgeInProgress {
                module: name.clone(),
            });
        }
        let pending =
            entry
                .pending
                .as_ref()
                .ok_or_else(|| PrepareFailedOnLoadPurgeError::NoCandidate {
                    module: name.clone(),
                })?;
        match pending.on_load {
            None => {
                return Err(PrepareFailedOnLoadPurgeError::NoOnLoad {
                    module: name.clone(),
                });
            }
            Some(PendingOnLoadState::AwaitingResult) => {
                return Err(PrepareFailedOnLoadPurgeError::NotFailed {
                    module: name.clone(),
                });
            }
            Some(PendingOnLoadState::FailedAwaitingPurge) => {}
        }
        if pending
            .nif
            .as_ref()
            .is_some_and(ModuleNifBinding::is_loading)
        {
            return Err(PrepareFailedOnLoadPurgeError::NifLoadInFlight {
                module: name.clone(),
            });
        }
        if entry
            .callable_old
            .as_ref()
            .is_some_and(|old| !matches!(old, CallableOldGeneration::Old(_)) || old.is_retiring())
        {
            return Err(PrepareFailedOnLoadPurgeError::PurgeInProgress {
                module: name.clone(),
            });
        }
        let Some(attempt) = self.callable_purge_attempt.issue() else {
            return Err(PrepareFailedOnLoadPurgeError::AttemptIdentityExhausted);
        };
        let code_server = self.code_server_identity();
        let control = Arc::new(CallablePurgeControl::new());
        let entry = self
            .modules
            .get_mut(name)
            .expect("the validated failed on-load candidate remains registered");
        let pending = entry
            .pending
            .take()
            .expect("the validated failed on-load candidate remains pending");
        let generation = pending.generation;
        let saved_old = entry.take_old_lane();
        let record = pending.callable;
        debug_assert_eq!(record.identity.code_server, code_server);
        debug_assert_eq!(record.identity.generation, generation);
        debug_assert!(Arc::ptr_eq(&record.module, &pending.module));
        entry.old = Some(pending.module);
        entry.info_old = Some(pending.info);
        entry.source_path_old = pending.source_path;
        entry.nif_old = pending.nif;
        entry.native_generation_record_old = None;
        entry.native_generation_old = None;
        entry.callable_old = Some(CallableOldGeneration::PurgePending {
            record,
            attempt,
            control: Arc::clone(&control),
        });
        entry.saved_old_during_on_load_purge = Some(saved_old);
        entry.debug_assert_callable_pairing();
        Ok(CallablePurgeToken {
            module: name.clone(),
            code_server,
            generation,
            attempt,
            control,
        })
    }

    /// Reopen an exact pending old generation after a false process-code scan.
    #[doc(hidden)]
    pub fn abort_old_callable_purge(
        &mut self,
        token: CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(&token)?;
        let entry = self
            .modules
            .get_mut(&token.module)
            .ok_or(CallablePurgeTokenError::Stale)?;
        let pending = entry
            .callable_old
            .take()
            .ok_or(CallablePurgeTokenError::Stale)?;
        match pending {
            CallableOldGeneration::PurgePending {
                record,
                attempt,
                control,
            } if record.identity.generation == token.generation && attempt == token.attempt => {
                if !Arc::ptr_eq(&control, &token.control) {
                    entry.callable_old = Some(CallableOldGeneration::PurgePending {
                        record,
                        attempt,
                        control,
                    });
                    return Err(CallablePurgeTokenError::Stale);
                }
                control.resolve(CallablePurgeResolution::Aborted);
                if let Some(saved_old) = entry.saved_old_during_on_load_purge.take() {
                    entry.restore_failed_on_load_candidate(record, saved_old);
                } else {
                    entry.callable_old = Some(CallableOldGeneration::Old(record));
                }
                Ok(())
            }
            other => {
                entry.callable_old = Some(other);
                Err(CallablePurgeTokenError::Stale)
            }
        }
    }

    /// Retire an exact pending old generation after process-code scan.
    #[doc(hidden)]
    pub fn complete_old_callable_purge(
        &mut self,
        token: CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(&token)?;
        let matches = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.callable_old.as_ref())
            .is_some_and(|old| match old {
                CallableOldGeneration::PurgePending {
                    record,
                    attempt,
                    control,
                }
                | CallableOldGeneration::PurgeKilling {
                    record,
                    attempt,
                    control,
                } => {
                    record.identity.generation == token.generation
                        && *attempt == token.attempt
                        && Arc::ptr_eq(control, &token.control)
                        && control.current().is_none()
                }
                CallableOldGeneration::Old(_) => false,
            });
        if !matches {
            return Err(CallablePurgeTokenError::Stale);
        }
        self.clear_old_generation(&token.module, CallablePurgeResolution::Completed);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn complete_old_callable_purge_for_test(&mut self, name: &Atom) {
        match self.prepare_old_callable_purge(name) {
            PrepareCallablePurge::Prepared(token) => self
                .complete_old_callable_purge(token)
                .expect("a test purge completes its exact prepared attempt"),
            PrepareCallablePurge::NoOldGeneration => {}
            other => panic!("a test purge must prepare or find no old slot: {other:?}"),
        }
    }

    /// Claim an exact pending attempt before the first hard-purge kill.
    ///
    /// The claim is serialized with rollback and publication under the code
    /// server mutex. Once claimed, dropping the token cannot reopen admission.
    #[doc(hidden)]
    pub fn claim_hard_callable_purge(
        &mut self,
        token: &CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(token)?;
        let entry = self
            .modules
            .get_mut(&token.module)
            .ok_or(CallablePurgeTokenError::Stale)?;
        let old = entry
            .callable_old
            .take()
            .ok_or(CallablePurgeTokenError::Stale)?;
        match old {
            CallableOldGeneration::PurgePending {
                record,
                attempt,
                control,
            } if record.identity.generation == token.generation
                && attempt == token.attempt
                && Arc::ptr_eq(&control, &token.control)
                && control.claim_killing() =>
            {
                entry.callable_old = Some(CallableOldGeneration::PurgeKilling {
                    record,
                    attempt,
                    control,
                });
                Ok(())
            }
            other => {
                entry.callable_old = Some(other);
                Err(CallablePurgeTokenError::Stale)
            }
        }
    }

    /// Verify that a parked scan still belongs to the exact pending attempt.
    ///
    /// This is a non-consuming observation for purge orchestration. It does not
    /// grant terminal authority and cannot reopen or retire the old slot.
    #[doc(hidden)]
    pub fn validate_pending_callable_purge(
        &self,
        token: &CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(token)?;
        let matches = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.callable_old.as_ref())
            .is_some_and(|old| {
                matches!(
                    old,
                    CallableOldGeneration::PurgePending {
                        record,
                        attempt,
                        control,
                    } if record.identity.generation == token.generation
                        && *attempt == token.attempt
                        && Arc::ptr_eq(control, &token.control)
                        && control.current().is_none()
                )
            });
        if matches {
            Ok(())
        } else {
            Err(CallablePurgeTokenError::Stale)
        }
    }

    /// Verify that the exact hard-purge claim still owns the old slot.
    #[doc(hidden)]
    pub fn validate_killing_callable_purge(
        &self,
        token: &CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(token)?;
        let matches = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.callable_old.as_ref())
            .is_some_and(|old| {
                matches!(
                    old,
                    CallableOldGeneration::PurgeKilling {
                        record,
                        attempt,
                        control,
                    } if record.identity.generation == token.generation
                        && *attempt == token.attempt
                        && Arc::ptr_eq(control, &token.control)
                        && control.current().is_none()
                )
            });
        if matches {
            Ok(())
        } else {
            Err(CallablePurgeTokenError::Stale)
        }
    }

    fn validate_callable_purge_server(
        &self,
        token: &CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        if token.code_server != self.code_server_identity() {
            return Err(CallablePurgeTokenError::ForeignCodeServer);
        }
        Ok(())
    }

    fn reconcile_abandoned_hard_purge(&mut self, name: &Atom) {
        let aborted_pending = self
            .modules
            .get(name)
            .and_then(|entry| entry.callable_old.as_ref())
            .is_some_and(|old| {
                matches!(
                    old,
                    CallableOldGeneration::PurgePending { control, .. }
                        if control.current() == Some(CallablePurgeResolution::Aborted)
                )
            });
        if aborted_pending {
            let entry = self
                .modules
                .get_mut(name)
                .expect("the observed aborted purge remains registered");
            let old = entry
                .callable_old
                .take()
                .expect("the observed aborted purge retains old callable code");
            let CallableOldGeneration::PurgePending {
                record, control, ..
            } = old
            else {
                unreachable!("the observed aborted purge remains pending")
            };
            if let Some(saved_old) = entry.saved_old_during_on_load_purge.take() {
                entry.restore_failed_on_load_candidate(record, saved_old);
            } else {
                debug_assert_eq!(control.current(), Some(CallablePurgeResolution::Aborted));
                entry.callable_old = Some(CallableOldGeneration::Old(record));
            }
        }

        let completed = self
            .modules
            .get(name)
            .and_then(|entry| entry.callable_old.as_ref())
            .is_some_and(|old| {
                matches!(
                    old,
                    CallableOldGeneration::PurgeKilling { control, .. }
                        if control.current() == Some(CallablePurgeResolution::Completed)
                ) && !old.has_live_leases()
            });
        if completed {
            self.clear_old_generation(name, CallablePurgeResolution::Completed);
        }
    }

    fn reconcile_module_activation(&mut self, name: &Atom) {
        let resolved = self
            .modules
            .get(name)
            .and_then(|entry| entry.activation_reservation.as_ref())
            .is_some_and(|reservation| reservation.control.resolution().is_some());
        if !resolved {
            return;
        }
        let remove_entry = self.modules.get_mut(name).is_some_and(|entry| {
            entry.activation_reservation = None;
            !entry.has_generation()
        });
        if remove_entry {
            self.modules.remove(name);
        }
    }

    fn module_activation_is_reserved(&mut self, name: &Atom) -> bool {
        self.reconcile_module_activation(name);
        self.modules
            .get(name)
            .and_then(|entry| entry.activation_reservation.as_ref())
            .is_some_and(|reservation| reservation.control.resolution().is_none())
    }

    fn clear_old_generation(&mut self, name: &Atom, resolution: CallablePurgeResolution) {
        let remove_entry = self.modules.get_mut(name).is_some_and(|entry| {
            entry.old = None;
            entry.info_old = None;
            entry.source_path_old = None;
            if let Some(old) = entry.callable_old.take() {
                match old {
                    CallableOldGeneration::PurgePending { control, .. }
                    | CallableOldGeneration::PurgeKilling { control, .. } => {
                        control.resolve(resolution);
                    }
                    CallableOldGeneration::Old(_) => {}
                }
            }
            if let Some(nif) = &mut entry.nif_old {
                nif.unlink_resource_types();
            }
            entry.nif_old = None;
            if entry.native_generation_old.is_none()
                && let Some(record) = &entry.native_generation_record_old
            {
                record.abandon_prepared();
            }
            if let Some(seal) = entry.native_generation_old.take()
                && seal
                    .record
                    .transition(CommittedGenerationLifecycle::Purging)
            {
                let _ = seal
                    .record
                    .transition(CommittedGenerationLifecycle::Retired);
            }
            entry.native_generation_record_old = None;
            if let Some(saved_old) = entry.saved_old_during_on_load_purge.take() {
                entry.restore_old_lane(saved_old);
            }
            entry.debug_assert_callable_pairing();
            !entry.has_generation()
        });
        if remove_entry {
            self.modules.remove(name);
        }
    }
}

// ---------------------------------------------------------------------------
// Hard-purge kill primitive
// ---------------------------------------------------------------------------

/// Send a `kill` exit signal to each pid holding a live frame in the old module
/// generation.
///
/// The interpreter-layer purge orchestrator computes `pids_in_old` with a
/// per-process `check_process_code` frame scan. This function accepts that
/// already-decided set and only delivers the signals.
///
/// Each kill is `Signal::Exit { reason: ExitReason::Kill, link_exit: false }`,
/// pushed via `Process::push_signal`; the interpreter converts `kill` to reason
/// `killed` when it drains the signal queue. Bystander processes (not in the
/// set) are untouched.
///
/// This mirrors OTP's `erts_code_purger` hard-purge path: after the per-process
/// scan flags the holders, it sends each an exit signal.
///
/// # Panics
///
/// Never panics in practice: the internal
/// `Atom::from_utf8(b"nonode@nohost").expect(...)` only fails if that fixed
/// ASCII literal exceeded the atom table's 255-codepoint cap, which it does
/// not.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn kill_pids_in_old(processes: &mut ProcessTable, pids_in_old: &[dreamvm_term::Pid]) {
    use dreamvm_resources::cross_sched::CrossSchedSignal;
    use dreamvm_term::{OffHeapTerm, Pid, Term};

    // Hard purge originates from the code server rather than a user process.
    let from_atom = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("static atom is valid");
    let from_pid = Pid::external(ErlPid::new(from_atom, 0, 0, 0));
    let kill_term = Term::atom(Atom::known("kill"));

    for pid in pids_in_old {
        if pid.local_parts(processes.identity_domain()).is_none() {
            continue;
        }
        // The old-frame holder may live on another scheduler (or have migrated
        // since its CPC verdict). Route the exit through the same consuming
        // exact-route seam as linked exits before trying the resident table.
        let routed = CrossSchedSignal::Exit {
            target: pid.clone(),
            from: from_pid.clone(),
            reason: OffHeapTerm::detach(&kill_term),
            link_exit: false,
            priority: false,
        };
        if processes.try_route_cross_sched(routed) {
            continue;
        }

        let signal = Signal::Exit {
            from: from_pid.clone(),
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        };

        if let Some(proc) = processes.get_mut(pid) {
            proc.push_signal(signal);
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(
    test,
    feature = "term-heap-kernel-migration",
    target_pointer_width = "64"
))]
#[path = "registry_activation_claim_tests.rs"]
mod activation_claim_tests;

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_ir::{DreamModule, FunctionIr, Label, PortableModuleAtomImage};
    use dreamvm_loader::ModuleRepr;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::VmIdentityDomain;
    use erly_symbols::Atom;

    struct NoopNativeCodeFactory;

    struct NoopNativeCodeLifecycle;

    struct FirstBatchResource;

    struct ExistingBatchResource;

    struct ConflictingBatchResource;

    impl dreamvm_native_code::NativeCodeServiceBackendFactory for NoopNativeCodeFactory {
        fn build(
            &self,
            _plan: Arc<dreamvm_native_code::VmNativeTextPlan>,
            _witness: dreamvm_native_code::NativeCodeBackendWitness,
        ) -> Box<dyn dreamvm_native_code::NativeCodeServiceLifecycle> {
            Box::new(NoopNativeCodeLifecycle)
        }
    }

    impl dreamvm_native_code::NativeCodeServiceLifecycle for NoopNativeCodeLifecycle {
        fn begin_close(&self) {}
    }

    fn native_text_plan() -> dreamvm_native_code::VmNativeTextPlan {
        let runtime = dreamvm_native_code::RuntimeIdentity {
            otp_release: "28".to_owned(),
            runtime_profile: "generation-seal-test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::Fingerprint::new([1; 32]),
            bif_abi: dreamvm_native_code::Fingerprint::new([2; 32]),
        };
        dreamvm_native_code::VmNativeTextPlanExpectation::new(runtime.clone(), BTreeSet::new())
            .bind_runtime("28", "generation-seal-test", BTreeMap::new())
            .finalize(BTreeSet::new(), runtime.helper_abi, runtime.bif_abi)
            .expect("exact test runtime produces a native-text plan")
    }

    fn native_code_server() -> (CodeServer, dreamvm_native_code::NativeCodeServiceOwner) {
        let factory = dreamvm_native_code::NativeCodeServiceFactory::new(NoopNativeCodeFactory);
        let mut owner = factory.build(native_text_plan());
        let grant = owner
            .take_code_server_grant()
            .expect("one owner has one code-server construction grant");
        (
            CodeServer::new_with_native_code(
                VmIdentityDomain::new(),
                Arc::new(AtomTable::default()),
                grant,
            ),
            owner,
        )
    }

    fn bound_resource_set<T: Send + Sync + 'static>(
        server: &CodeServer,
        module: &'static str,
        name: &'static str,
    ) -> Arc<dreamvm_resources::NativeResourceSet> {
        let mut transaction =
            dreamvm_resources::NativeResourceTransaction::new(module, "generation-seal-test");
        transaction
            .register(dreamvm_resources::NativeResourceRegistration::new::<T>().with_name(name))
            .expect("test resource registration is unique within its set");
        Arc::new(
            transaction
                .finish()
                .bind_to_domain(server.native_resource_domain(), module),
        )
    }

    fn publish_staged_generation(
        server: &mut CodeServer,
        module: Arc<DreamModule>,
        info: LoadedModuleInfo,
    ) -> GenerationSealCompletion {
        let token = server
            .stage_module(module, info, None)
            .expect("test candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("test candidate commits with an exact receipt");
        server
            .finish_generation_publication(receipt)
            .expect("exact postcommit receipt seals")
    }

    fn make_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    fn test_code_server() -> CodeServer {
        CodeServer::new(VmIdentityDomain::new(), Arc::new(AtomTable::default()))
    }

    fn publish_module(
        server: &mut CodeServer,
        module: Arc<DreamModule>,
        info: LoadedModuleInfo,
    ) -> LoadResult {
        let token = server
            .stage_module(module, info, None)
            .expect("test module stages");
        server
            .commit_staged_module(token)
            .expect("test module publishes")
    }

    trait RegistryTestExt {
        fn load_module(&mut self, module: Arc<DreamModule>, info: LoadedModuleInfo) -> LoadResult;
        fn lookup_current(&self, name: &Atom) -> Option<Arc<ActivatedExecutionModule>>;
    }

    impl RegistryTestExt for CodeServer {
        fn load_module(&mut self, module: Arc<DreamModule>, info: LoadedModuleInfo) -> LoadResult {
            match self.stage_module(module, info, None) {
                Ok(token) => self
                    .commit_staged_module(token)
                    .expect("test module publishes"),
                Err(StageModuleError::NotPurged { .. })
                | Err(StageModuleError::PendingCandidate { .. })
                | Err(StageModuleError::GenerationExhausted { .. }) => LoadResult::NotPurged,
                Err(error) => panic!("test module failed to stage: {error}"),
            }
        }

        fn lookup_current(&self, name: &Atom) -> Option<Arc<ActivatedExecutionModule>> {
            self.modules.get(name)?.curr.clone()
        }
    }

    fn make_module_with_md5(name: &str, md5_byte: u8) -> (Arc<DreamModule>, LoadedModuleInfo) {
        let atom = make_atom(name);
        // Build a minimal portable module so activation remains VM-local.
        let atom_image = PortableModuleAtomImage::new(vec![atom.clone()])
            .expect("one canonical atom is a valid module image");
        let idx = atom_image
            .locus_of(&atom)
            .expect("the module atom belongs to its image");
        let mut dm = DreamModule::with_defaults(
            atom_image,
            idx,
            vec![FunctionIr {
                name: idx,
                arity: 0,
                entry: Label(1),
            }],
            vec![],
            dreamvm_ir::LabelOffsets::new(),
        );
        dm.metadata.md5 = [md5_byte; 16];
        dm.metadata.source_identity =
            dreamvm_ir::BeamSourceIdentity::RawBeam(dreamvm_ir::RawBeamSha256::new([md5_byte; 32]));
        let dm = Arc::new(dm);
        let info = LoadedModuleInfo {
            name: atom,
            md5: [md5_byte; 16],
            on_load: None,
        };
        (dm, info)
    }

    fn make_module(name: &str) -> (Arc<DreamModule>, LoadedModuleInfo) {
        make_module_with_md5(name, 0)
    }

    #[test]
    fn no_store_commit_and_raw_compatibility_load_mint_no_seal() {
        let mut server = test_code_server();
        let (module, info) = make_module("no_native_store");
        let token = server
            .stage_module(Arc::clone(&module), info.clone(), None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("interpreter commit succeeds without a native service");
        assert_eq!(
            server
                .finish_generation_publication(receipt)
                .expect("disabled receipt is terminal"),
            GenerationSealCompletion::NativeServiceDisabled
        );
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None
        );

        let (replacement, replacement_info) = make_module("no_native_store");
        assert_eq!(
            publish_module(&mut server, replacement, replacement_info),
            LoadResult::Upgraded
        );
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None,
            "the raw compatibility API cannot mint a generation seal"
        );
    }

    #[test]
    fn abandoned_postcommit_receipt_terminalizes_the_code_server_owned_record() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("abandoned_seal");
        let token = server
            .stage_module(module, info.clone(), None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("candidate commits");
        let record = receipt.records[0].record.clone();
        drop(receipt);
        assert!(server.lookup_current(&info.name).is_some());
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None
        );
        let record = record
            .upgrade()
            .expect("the exact committed generation remains code-server-owned");
        assert_eq!(
            record
                .lifecycle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .state,
            GenerationRecordState::Abandoned,
            "receipt drop terminalizes the unissued native authority",
        );
    }

    #[test]
    fn same_arc_replacement_waits_for_the_exact_publication_receipt() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("same_arc_aba");
        let token = server
            .stage_module(Arc::clone(&module), info.clone(), None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("candidate commits with an exact prepared record");
        let record = receipt.records[0]
            .record
            .upgrade()
            .expect("the committed entry owns the prepared record");
        let first_owner = server
            .lookup_current(&info.name)
            .expect("the first activation is current");

        assert!(matches!(
            server.stage_module(Arc::clone(&module), info.clone(), None),
            Err(StageModuleError::PublicationInFlight { module }) if module == info.name
        ));
        assert_eq!(
            server
                .finish_generation_publication(receipt)
                .expect("the exact current owner seals before replacement"),
            GenerationSealCompletion::Sealed { generations: 1 },
        );
        assert_eq!(
            record
                .lifecycle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .state,
            GenerationRecordState::Sealed(CommittedGenerationLifecycle::Current),
        );
        assert_eq!(
            server.load_module(Arc::clone(&module), info.clone()),
            LoadResult::Upgraded,
            "the same Arc can occupy a later interpreter generation after sealing",
        );
        assert_eq!(
            server.rollback_to_old(&info.name),
            RollbackResult::RolledBack,
        );
        assert!(
            server
                .lookup_current(&info.name)
                .is_some_and(|current| Arc::ptr_eq(&current, &first_owner))
        );
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current),
            Some(CommittedGenerationSnapshot {
                state: Some(CommittedGenerationLifecycle::Current),
                revision: 3,
                revision_exhausted: false,
            }),
        );
    }

    // Callable-generation authority

    fn local_closure(module: &ActivatedExecutionModule, digest: u8) -> FunClosure {
        let name = module
            .atom(module.module().name)
            .expect("the activated module owns its name atom")
            .clone();
        FunClosure {
            module: name.clone(),
            function: name,
            arity: 0,
            fun_label: 1,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: Some(Box::new([digest; 16])),
            kind: dreamvm_term::FunKind::Local,
            creator: None,
        }
    }

    #[test]
    fn publication_mints_a_private_callable_record_and_lease() {
        let mut server = test_code_server();
        let (module, info) = make_module_with_md5("callable_publish", 4);
        let name = info.name.clone();
        assert_eq!(
            server.load_module(Arc::clone(&module), info),
            LoadResult::Loaded
        );
        let snapshot = server
            .callable_generation_snapshot(&name, ModuleGeneration::Current)
            .expect("publication installs one callable record");
        assert_eq!(snapshot.lifecycle, CallableGenerationLifecycle::Current);
        assert_eq!(snapshot.live_leases, 0);
        let current = server
            .lookup_current(&name)
            .expect("the published module is current");
        let lease = match server.admit_local_fun(&local_closure(&current, 4)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("published local fun must be callable: {other:?}"),
        };
        assert!(std::ptr::eq(lease.module(), current.as_ref()));
        assert_eq!(
            server
                .callable_generation_snapshot(&name, ModuleGeneration::Current)
                .expect("current record survives")
                .live_leases,
            1
        );
    }

    #[test]
    fn identical_byte_reload_resolves_current_first_with_distinct_identities() {
        let mut server = test_code_server();
        let (old, old_info) = make_module_with_md5("callable_identical", 7);
        let (current, current_info) = make_module_with_md5("callable_identical", 7);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        let old_owner = server
            .lookup_current(&name)
            .expect("first activation is current");
        let old_identity = server
            .callable_generation_snapshot(&name, ModuleGeneration::Current)
            .expect("first publication");
        server.load_module(Arc::clone(&current), current_info);
        let current_owner = server
            .lookup_current(&name)
            .expect("replacement activation is current");
        let current_identity = server
            .callable_generation_snapshot(&name, ModuleGeneration::Current)
            .expect("second publication");
        assert_eq!(old_identity.code_server, current_identity.code_server);
        assert_ne!(old_identity.generation, current_identity.generation);
        let lease = match server.admit_local_fun(&local_closure(&old_owner, 7)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("identical current bytes must win: {other:?}"),
        };
        assert!(std::ptr::eq(lease.module(), current_owner.as_ref()));
        assert!(!std::ptr::eq(lease.module(), old_owner.as_ref()));
    }

    #[test]
    fn old_code_scan_identity_distinguishes_same_arc_and_foreign_callable_records() {
        let mut server = test_code_server();
        let (shared, first_info) = make_module_with_md5("callable_cpc_identity", 7);
        let name = first_info.name.clone();
        server.load_module(Arc::clone(&shared), first_info);
        let old_owner = server.lookup_current(&name).expect("first activation");
        let old_lease = match server.admit_local_fun(&local_closure(&old_owner, 7)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("first generation must admit: {other:?}"),
        };
        let (_, second_info) = make_module_with_md5("callable_cpc_identity", 7);
        server.load_module(Arc::clone(&shared), second_info);
        let current_owner = server.lookup_current(&name).expect("second activation");
        let current_lease = match server.admit_local_fun(&local_closure(&current_owner, 7)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("identical current generation must admit first: {other:?}"),
        };
        let scan = server
            .old_code_scan_identity(&name)
            .expect("the first generation remains the old CPC target");
        assert!(scan.matches_callable_lease(&old_lease));
        assert!(
            !scan.matches_callable_lease(&current_lease),
            "the same DreamModule Arc does not collapse two generation records",
        );

        let mut foreign = test_code_server();
        let (_, foreign_info) = make_module_with_md5("callable_cpc_identity", 7);
        foreign.load_module(Arc::clone(&shared), foreign_info);
        let foreign_owner = foreign.lookup_current(&name).expect("foreign activation");
        let foreign_lease = match foreign.admit_local_fun(&local_closure(&foreign_owner, 7)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("foreign server generation must admit locally: {other:?}"),
        };
        assert!(
            !scan.matches_callable_lease(&foreign_lease),
            "a shared module Arc cannot cross code-server generation authority",
        );
    }

    #[test]
    fn pending_purge_refuses_new_old_leases_then_abort_and_complete_wake_retry() {
        let mut server = test_code_server();
        let (old, old_info) = make_module_with_md5("callable_purge", 1);
        let (current, current_info) = make_module_with_md5("callable_purge", 2);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        let old_owner = server.lookup_current(&name).expect("old activation");
        server.load_module(current, current_info);
        let closure = local_closure(&old_owner, 1);

        let first = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        let stale_first = CallablePurgeToken {
            module: first.module.clone(),
            code_server: first.code_server,
            generation: first.generation,
            attempt: first.attempt,
            control: Arc::clone(&first.control),
        };
        let retry = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Pending(retry) => retry,
            other => panic!("pending purge must refuse a fresh lease: {other:?}"),
        };
        assert_eq!(retry.current_resolution(), None);
        server
            .abort_old_callable_purge(first)
            .expect("the exact attempt aborts");
        assert_eq!(
            retry.current_resolution(),
            Some(CallablePurgeResolution::Aborted)
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::Callable(_)
        ));

        let second = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("restored old generation must prepare again: {other:?}"),
        };
        assert_eq!(
            server.complete_old_callable_purge(stale_first),
            Err(CallablePurgeTokenError::Stale),
            "the earlier token cannot terminate a later attempt"
        );
        let retry = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Pending(retry) => retry,
            other => panic!("the second attempt closes entry: {other:?}"),
        };
        server
            .complete_old_callable_purge(second)
            .expect("the exact second attempt completes");
        assert_eq!(
            retry.current_resolution(),
            Some(CallablePurgeResolution::Completed)
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::Unloaded
        ));
    }

    #[test]
    fn abandoned_pending_purge_token_reopens_admission_without_a_module_owner() {
        let mut server = test_code_server();
        let (old, old_info) = make_module_with_md5("callable_abandoned_scan", 1);
        let (current, current_info) = make_module_with_md5("callable_abandoned_scan", 2);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        let old_owner = server.lookup_current(&name).expect("old activation");
        server.load_module(current, current_info);
        let closure = local_closure(&old_owner, 1);
        let token = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        let retry = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Pending(retry) => retry,
            other => panic!("scan overlap must suspend: {other:?}"),
        };
        drop(token);
        assert_eq!(
            retry.current_resolution(),
            Some(CallablePurgeResolution::Aborted)
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::Callable(_)
        ));
        let reconciled = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("a later attempt reconciles the abandoned scan: {other:?}"),
        };
        server
            .abort_old_callable_purge(reconciled)
            .expect("the reconciled attempt remains usable");
    }

    #[test]
    fn token_drop_races_keep_pending_reopenable_and_hard_claim_closed() {
        use std::sync::{Barrier, Mutex, mpsc};

        let mut initial = test_code_server();
        let (old, old_info) = make_module_with_md5("callable_drop_race", 1);
        let (current, current_info) = make_module_with_md5("callable_drop_race", 2);
        let name = old_info.name.clone();
        initial.load_module(Arc::clone(&old), old_info);
        let old_owner = initial.lookup_current(&name).expect("old activation");
        initial.load_module(current, current_info);
        let closure = local_closure(&old_owner, 1);
        let server = Arc::new(Mutex::new(initial));

        let pending_token = match server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .prepare_old_callable_purge(&name)
        {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        let pending_start = Arc::new(Barrier::new(3));
        let (pending_send, pending_receive) = mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            let start = Arc::clone(&pending_start);
            scope.spawn(move || {
                start.wait();
                drop(pending_token);
            });
            let start = Arc::clone(&pending_start);
            let server = Arc::clone(&server);
            let old_owner = Arc::clone(&old_owner);
            scope.spawn(move || {
                start.wait();
                let admission = server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .admit_local_fun(&local_closure(&old_owner, 1));
                pending_send
                    .send(admission)
                    .expect("pending race observation receiver remains live");
            });
            pending_start.wait();
        });
        match pending_receive
            .recv()
            .expect("pending race produces one observation")
        {
            CallableGenerationAdmission::Callable(lease) => drop(lease),
            CallableGenerationAdmission::Pending(retry) => assert_eq!(
                retry.current_resolution(),
                Some(CallablePurgeResolution::Aborted),
                "a retry observed before token drop wakes to the abort terminal",
            ),
            other => panic!("pending token drop cannot close old admission: {other:?}"),
        }
        assert!(matches!(
            server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .admit_local_fun(&closure),
            CallableGenerationAdmission::Callable(_)
        ));

        let retained = match server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit_local_fun(&closure)
        {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("restored old generation must admit: {other:?}"),
        };
        let killing_token = {
            let mut server = server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let token = match server.prepare_old_callable_purge(&name) {
                PrepareCallablePurge::Prepared(token) => token,
                other => panic!("restored old generation must prepare: {other:?}"),
            };
            server
                .claim_hard_callable_purge(&token)
                .expect("the exact attempt claims before the drop race");
            token
        };
        let killing_start = Arc::new(Barrier::new(3));
        let (killing_send, killing_receive) = mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            let start = Arc::clone(&killing_start);
            scope.spawn(move || {
                start.wait();
                drop(killing_token);
            });
            let start = Arc::clone(&killing_start);
            let server = Arc::clone(&server);
            let old_owner = Arc::clone(&old_owner);
            scope.spawn(move || {
                start.wait();
                let admission = server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .admit_local_fun(&local_closure(&old_owner, 1));
                killing_send
                    .send(admission)
                    .expect("hard-claim race observation receiver remains live");
            });
            killing_start.wait();
        });
        match killing_receive
            .recv()
            .expect("hard-claim race produces one observation")
        {
            CallableGenerationAdmission::Unloaded => {}
            CallableGenerationAdmission::Pending(retry) => assert_eq!(
                retry.current_resolution(),
                Some(CallablePurgeResolution::Completed),
                "a retry observed before claimed-token drop wakes terminally closed",
            ),
            other => panic!("hard-claimed token drop must never reopen entry: {other:?}"),
        }
        assert!(matches!(
            server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .admit_local_fun(&closure),
            CallableGenerationAdmission::Unloaded
        ));
        drop(retained);
    }

    #[test]
    fn abandoned_hard_purge_retires_logically_then_reconciles_after_lease_drain() {
        let mut server = test_code_server();
        let (old, old_info) = make_module_with_md5("callable_abandoned_kill", 1);
        let (current, current_info) = make_module_with_md5("callable_abandoned_kill", 2);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        let old_owner = server.lookup_current(&name).expect("old activation");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/callable_abandoned_kill.beam"));
        server
            .set_loaded_filename(&name, old_path.clone())
            .expect("unreserved test filename mutation succeeds");
        server.load_module(current, current_info);
        let closure = local_closure(&old_owner, 1);
        let lease = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("old generation admits before purge: {other:?}"),
        };
        let token = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        let retry = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Pending(retry) => retry,
            other => panic!("pending generation must return retry: {other:?}"),
        };
        server
            .claim_hard_callable_purge(&token)
            .expect("the exact attempt claims before any hard action");
        drop(token);

        assert_eq!(
            retry.current_resolution(),
            Some(CallablePurgeResolution::Completed),
            "coordinator teardown wakes waiters without reopening admission",
        );
        let retiring = server
            .callable_generation_snapshot(&name, ModuleGeneration::Old)
            .expect("a live lease keeps the retiring generation observable");
        assert_eq!(
            retiring.lifecycle,
            CallableGenerationLifecycle::PurgeRetiring
        );
        assert_eq!(retiring.live_leases, 1);
        assert!(server.has_old_code(&name));
        assert!(server.old_code_scan_identity(&name).is_some());
        assert!(!server.can_load(&name));
        assert!(matches!(
            server.prepare_old_callable_purge(&name),
            PrepareCallablePurge::AlreadyKilling(_)
        ));
        let (blocked, blocked_info) = make_module_with_md5("callable_abandoned_kill", 3);
        assert_eq!(
            server
                .stage_module(blocked, blocked_info, None)
                .expect_err("a live retiring generation keeps the old slot occupied"),
            StageModuleError::NotPurged {
                module: name.clone(),
            }
        );
        assert_eq!(
            server.rollback_to_old(&name),
            RollbackResult::PurgeInProgress
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::Unloaded
        ));
        assert_eq!(
            server.entry(&name).unwrap().source_path_old.as_ref(),
            Some(&old_path),
            "retirement keeps old metadata until the last callable holder drains",
        );
        assert!(
            server
                .module_snapshot()
                .iter()
                .any(|module| module.name == name.as_str() && module.old_size_bytes.is_some())
        );

        drop(lease);
        assert!(!server.has_old_code(&name));
        assert!(server.old_code_scan_identity(&name).is_none());
        assert!(server.can_load(&name));
        assert_eq!(
            server.callable_generation_snapshot(&name, ModuleGeneration::Old),
            None,
        );
        assert!(matches!(
            server.prepare_old_callable_purge(&name),
            PrepareCallablePurge::NoOldGeneration
        ));
        assert!(server.entry(&name).unwrap().old.is_none());
        let (replacement, replacement_info) = make_module_with_md5("callable_abandoned_kill", 4);
        assert_eq!(
            server.load_module(replacement, replacement_info),
            LoadResult::Upgraded,
            "the first later load reconciles and reuses the drained old slot",
        );
    }

    #[test]
    fn abandoned_old_only_hard_purge_never_exposes_physical_retiring_code() {
        let mut server = test_code_server();
        let (old, old_info) = make_module_with_md5("callable_old_only_retiring", 1);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        let old_owner = server.lookup_current(&name).expect("old activation");
        let closure = local_closure(&old_owner, 1);
        let lease = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("the current generation admits before deletion: {other:?}"),
        };
        assert_eq!(server.delete_current(&name), DeleteResult::Deleted);
        let token = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("the deleted generation must prepare: {other:?}"),
        };
        server
            .claim_hard_callable_purge(&token)
            .expect("the exact old-only attempt claims");
        drop(token);

        assert!(server.has_old_code(&name));
        assert_eq!(
            server
                .callable_generation_snapshot(&name, ModuleGeneration::Old)
                .expect("the lease keeps retiring code visible to CPC")
                .lifecycle,
            CallableGenerationLifecycle::PurgeRetiring,
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::NoModule
        ));

        drop(lease);
        assert!(!server.has_old_code(&name));
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::NoModule
        ));
    }

    #[test]
    fn raw_module_clones_and_other_code_servers_cannot_resurrect_authority() {
        let mut first = test_code_server();
        let second = test_code_server();
        let (old, old_info) = make_module_with_md5("callable_isolation", 1);
        let (current, current_info) = make_module_with_md5("callable_isolation", 2);
        let name = old_info.name.clone();
        first.load_module(Arc::clone(&old), old_info);
        let old_owner = first.lookup_current(&name).expect("old activation");
        first.load_module(current, current_info);
        let closure = local_closure(&old_owner, 1);
        assert!(matches!(
            second.admit_local_fun(&closure),
            CallableGenerationAdmission::NoModule
        ));
        let token = match first.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        first
            .complete_old_callable_purge(token)
            .expect("exact purge completes");
        assert!(Arc::strong_count(&old) >= 1, "the test retains a raw clone");
        assert!(matches!(
            first.admit_local_fun(&closure),
            CallableGenerationAdmission::Unloaded
        ));
    }

    #[test]
    fn retained_receipt_does_not_pin_a_torn_down_code_server_record() {
        let (mut server, owner) = native_code_server();
        let (module, info) = make_module("receipt_teardown");
        let token = server
            .stage_module(module, info, None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("candidate commits with an exact prepared record");
        let record = receipt.records[0].record.clone();

        drop(server);
        assert!(
            record.upgrade().is_none(),
            "the receipt carries only a weak one-shot reference",
        );
        drop(receipt);
        drop(owner);
    }

    #[test]
    fn abort_raw_commit_and_current_lookup_cannot_create_native_authority() {
        let (mut server, _owner) = native_code_server();
        let (aborted, aborted_info) = make_module("aborted_native_seal");
        let token = server
            .stage_module(aborted, aborted_info.clone(), None)
            .expect("candidate stages");
        server
            .abort_staged_module(token)
            .expect("exact staged token aborts");
        assert_eq!(
            server.committed_generation_snapshot(&aborted_info.name, ModuleGeneration::Current,),
            None
        );

        let (raw, raw_info) = make_module("raw_native_seal");
        assert_eq!(
            server.load_module(raw, raw_info.clone()),
            LoadResult::Loaded
        );
        let _current = server
            .lookup_current(&raw_info.name)
            .expect("raw compatibility load is callable to the interpreter");
        assert_eq!(
            server.committed_generation_snapshot(&raw_info.name, ModuleGeneration::Current,),
            None,
            "neither raw commit nor current lookup mints a seal"
        );
    }

    #[test]
    fn exact_postcommit_receipt_seals_once_and_retains_the_module_owner() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("sealed_once");
        assert_eq!(
            publish_staged_generation(&mut server, module, info.clone()),
            GenerationSealCompletion::Sealed { generations: 1 }
        );
        let exact_module = server
            .lookup_current(&info.name)
            .expect("sealed generation is current");
        let entry = server
            .entry(&info.name)
            .expect("generation remains current");
        let seal = entry
            .native_generation
            .as_ref()
            .expect("postcommit retained the sole seal");
        assert!(Arc::ptr_eq(&seal.record.module, &exact_module));
        assert_eq!(
            seal.record.snapshot(),
            CommittedGenerationSnapshot {
                state: Some(CommittedGenerationLifecycle::Current),
                revision: 1,
                revision_exhausted: false,
            }
        );
    }

    #[test]
    fn foreign_receipt_cannot_cross_equal_plan_vm_boundary() {
        let (mut first, _first_owner) = native_code_server();
        let (mut second, _second_owner) = native_code_server();
        let (first_module, first_info) = make_module("vm_local_seal");
        let token = first
            .stage_module(first_module, first_info.clone(), None)
            .expect("first candidate stages");
        let (_, foreign_receipt) = first
            .commit_staged_modules_for_publication(vec![token])
            .expect("first candidate commits");
        assert_eq!(
            second.finish_generation_publication(foreign_receipt),
            Err(GenerationSealError::ForeignReceipt)
        );
        assert_eq!(
            first.committed_generation_snapshot(&first_info.name, ModuleGeneration::Current,),
            None,
            "a foreign consume drops the prepared record without sealing it"
        );

        let _current = first
            .lookup_current(&first_info.name)
            .expect("interpreter generation remains current");
        assert_eq!(
            first.committed_generation_snapshot(&first_info.name, ModuleGeneration::Current,),
            None,
            "current lookup cannot reconstruct an abandoned generation receipt",
        );

        let (second_module, second_info) = make_module("vm_local_seal");
        publish_staged_generation(&mut second, second_module, second_info.clone());
        assert!(
            second
                .entry(&second_info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .is_some()
        );
    }

    #[test]
    fn generation_identity_exhaustion_is_typed_and_keeps_interpreter_commit() {
        let (mut server, _owner) = native_code_server();
        server.next_native_generation = u64::MAX;
        let (module, info) = make_module("generation_exhausted");
        let token = server
            .stage_module(module, info.clone(), None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("interpreter commit remains valid");
        assert_eq!(
            server
                .finish_generation_publication(receipt)
                .expect("exhaustion is a typed terminal"),
            GenerationSealCompletion::GenerationExhausted
        );
        assert!(server.lookup_current(&info.name).is_some());
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None
        );
        assert_eq!(server.next_native_generation, u64::MAX);
    }

    #[test]
    fn duplicate_batch_fails_before_identity_reservation_or_interpreter_commit() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("duplicate_batch");
        let token = server
            .stage_module(module, info.clone(), None)
            .expect("candidate stages");
        let duplicate = StagedModuleToken {
            module: token.module.clone(),
            code_server_id: token.code_server_id,
            generation: token.generation,
        };

        assert!(matches!(
            server.commit_staged_modules_for_publication(vec![token, duplicate]),
            Err(GenerationCommitError::DuplicateModule { module })
                if module == info.name
        ));
        assert_eq!(server.next_native_generation, 1);
        assert!(server.pending_module(&info.name).is_none());
        assert!(server.lookup_current(&info.name).is_none());
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None,
        );
    }

    #[test]
    fn stale_batch_member_fails_before_any_interpreter_commit() {
        let (mut server, _owner) = native_code_server();
        let (first, first_info) = make_module("preflight_batch_first");
        let (second, second_info) = make_module("preflight_batch_second");
        let first_token = server
            .stage_module(first, first_info.clone(), None)
            .expect("first candidate stages");
        let stale_second = server
            .stage_module(second, second_info.clone(), None)
            .expect("second candidate stages");
        let stale_copy = StagedModuleToken {
            module: stale_second.module.clone(),
            code_server_id: stale_second.code_server_id,
            generation: stale_second.generation,
        };
        server
            .abort_staged_module(stale_second)
            .expect("second candidate aborts");
        let (replacement, replacement_info) = make_module("preflight_batch_second");
        let _replacement_token = server
            .stage_module(replacement, replacement_info, None)
            .expect("replacement occupies the pending slot");

        assert!(matches!(
            server.commit_staged_modules_for_publication(vec![
                first_token,
                stale_copy,
            ]),
            Err(GenerationCommitError::Pending(
                PendingModuleError::StaleCandidate { module }
            )) if module == second_info.name
        ));
        assert_eq!(server.next_native_generation, 1);
        assert!(server.pending_module(&first_info.name).is_none());
        assert!(server.pending_module(&second_info.name).is_some());
        assert!(server.lookup_current(&first_info.name).is_none());
        assert!(server.lookup_current(&second_info.name).is_none());
    }

    #[test]
    fn resource_collision_rolls_back_rows_and_terminalizes_the_exact_batch() {
        const FIRST: &str = "seal_resource_first";
        const CONFLICT: &str = "seal_resource_conflict";

        let (mut server, _owner) = native_code_server();
        let (existing_module, existing_info) = make_module(CONFLICT);
        assert_eq!(
            server.load_module(Arc::clone(&existing_module), existing_info.clone()),
            LoadResult::Loaded,
        );
        let existing_resources =
            bound_resource_set::<ExistingBatchResource>(&server, CONFLICT, "shared");
        existing_resources
            .open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
            .expect("existing current generation publishes its test resource");
        let existing_entry = server
            .modules
            .get_mut(&existing_info.name)
            .expect("existing generation remains registered");
        existing_entry.nif = Some(ModuleNifBinding::Loaded {
            resources: Arc::clone(&existing_resources),
            searchable: true,
        });

        let (first_module, first_info) = make_module(FIRST);
        let first_token = server
            .stage_module(first_module, first_info.clone(), None)
            .expect("first batch candidate stages");
        let first_resources = bound_resource_set::<FirstBatchResource>(&server, FIRST, "first");
        let first_pending = server
            .modules
            .get_mut(&first_info.name)
            .and_then(|entry| entry.pending.as_mut())
            .expect("first batch candidate remains pending");
        first_pending.nif = Some(ModuleNifBinding::Loaded {
            resources: Arc::clone(&first_resources),
            searchable: false,
        });

        let (conflicting_module, conflicting_info) = make_module(CONFLICT);
        let conflicting_token = server
            .stage_module(conflicting_module, conflicting_info.clone(), None)
            .expect("conflicting replacement stages");
        let conflicting_resources =
            bound_resource_set::<ConflictingBatchResource>(&server, CONFLICT, "shared");
        let conflicting_pending = server
            .modules
            .get_mut(&conflicting_info.name)
            .and_then(|entry| entry.pending.as_mut())
            .expect("conflicting batch candidate remains pending");
        conflicting_pending.nif = Some(ModuleNifBinding::Loaded {
            resources: Arc::clone(&conflicting_resources),
            searchable: false,
        });

        assert!(matches!(
            server.commit_staged_modules_for_publication(vec![
                first_token,
                conflicting_token,
            ]),
            Err(GenerationCommitError::Pending(
                PendingModuleError::ResourceType {
                    module,
                    source: dreamvm_resources::NativeResourceOpenError::AlreadyExists {
                        module: CONFLICT,
                        name: "shared",
                    },
                }
            )) if module == conflicting_info.name
        ));

        assert_eq!(
            server.next_native_generation, 3,
            "abandoned identities are released but never reused",
        );
        assert!(server.pending_module(&first_info.name).is_none());
        assert!(server.pending_module(&conflicting_info.name).is_none());
        assert!(server.lookup_current(&first_info.name).is_none());
        let existing_owner = server
            .lookup_current(&existing_info.name)
            .expect("existing generation remains current");
        assert!(
            server
                .lookup_current(&existing_info.name)
                .is_some_and(|current| Arc::ptr_eq(&current, &existing_owner))
        );
        assert!(!first_resources.is_resource_type_searchable("first"));
        assert!(!conflicting_resources.is_resource_type_searchable("shared"));
        assert!(existing_resources.is_resource_type_searchable("shared"));
        assert_eq!(
            server.committed_generation_snapshot(&existing_info.name, ModuleGeneration::Current,),
            None,
            "resource rollback cannot mint a seal for raw current code",
        );
    }

    #[test]
    fn shared_batch_receipt_blocks_member_replacement_until_atomic_finish() {
        let (mut server, _owner) = native_code_server();
        let (first, first_info) = make_module("batch_first");
        let (second, second_info) = make_module("batch_second");
        let first_token = server
            .stage_module(first, first_info.clone(), None)
            .expect("first candidate stages");
        let second_token = server
            .stage_module(second, second_info.clone(), None)
            .expect("second candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![first_token, second_token])
            .expect("batch commits under one code-server owner");

        let (replacement, replacement_info) = make_module("batch_second");
        assert!(matches!(
            server.stage_module(Arc::clone(&replacement), replacement_info.clone(), None),
            Err(StageModuleError::PublicationInFlight { module }) if module == second_info.name
        ));
        assert_eq!(
            server
                .finish_generation_publication(receipt)
                .expect("the full exact batch seals together"),
            GenerationSealCompletion::Sealed { generations: 2 },
        );
        assert_eq!(
            server.load_module(replacement, replacement_info),
            LoadResult::Upgraded,
        );
        assert_eq!(
            server.committed_generation_snapshot(&first_info.name, ModuleGeneration::Current,),
            Some(CommittedGenerationSnapshot {
                state: Some(CommittedGenerationLifecycle::Current),
                revision: 1,
                revision_exhausted: false,
            }),
        );
        assert!(matches!(
            server.committed_generation_snapshot(&second_info.name, ModuleGeneration::Old,),
            Some(CommittedGenerationSnapshot {
                state: Some(CommittedGenerationLifecycle::Old),
                ..
            })
        ));
    }

    #[test]
    fn identical_reload_keeps_distinct_current_and_old_generation_records() {
        let (mut server, _owner) = native_code_server();
        let (first, first_info) = make_module_with_md5("identical_reload", 7);
        publish_staged_generation(&mut server, first, first_info.clone());
        let first_record = Arc::clone(
            &server
                .entry(&first_info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("first seal exists")
                .record,
        );

        let (second, second_info) = make_module_with_md5("identical_reload", 7);
        publish_staged_generation(&mut server, second, second_info.clone());
        let entry = server.entry(&second_info.name).expect("reload is retained");
        let current = &entry
            .native_generation
            .as_ref()
            .expect("second seal exists")
            .record;
        let old = &entry
            .native_generation_old
            .as_ref()
            .expect("first seal moved to old")
            .record;
        assert!(!Arc::ptr_eq(current, old));
        assert!(Arc::ptr_eq(old, &first_record));
        assert_ne!(current._generation, old._generation);
        assert_eq!(
            current.snapshot().state,
            Some(CommittedGenerationLifecycle::Current)
        );
        assert_eq!(
            old.snapshot().state,
            Some(CommittedGenerationLifecycle::Old)
        );
    }

    #[test]
    fn delete_rollback_and_purge_drive_distinct_terminal_lifecycles() {
        let (mut server, _owner) = native_code_server();
        let (first, first_info) = make_module("seal_lifecycle");
        publish_staged_generation(&mut server, first, first_info.clone());
        let first_record = Arc::clone(
            &server
                .entry(&first_info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("first seal exists")
                .record,
        );
        assert_eq!(
            server.delete_current(&first_info.name),
            DeleteResult::Deleted
        );
        assert_eq!(
            first_record.snapshot().state,
            Some(CommittedGenerationLifecycle::Old)
        );
        server.complete_old_callable_purge_for_test(&first_info.name);
        assert_eq!(
            first_record.snapshot().state,
            Some(CommittedGenerationLifecycle::Retired)
        );
        assert_eq!(first_record.snapshot().revision, 4);

        let (old, info) = make_module("seal_rollback");
        publish_staged_generation(&mut server, old, info.clone());
        let old_record = Arc::clone(
            &server
                .entry(&info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("old candidate starts current")
                .record,
        );
        let (new, new_info) = make_module("seal_rollback");
        publish_staged_generation(&mut server, new, new_info);
        let replaced_record = Arc::clone(
            &server
                .entry(&info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("replacement seal exists")
                .record,
        );
        assert_eq!(
            server.rollback_to_old(&info.name),
            RollbackResult::RolledBack
        );
        assert_eq!(
            replaced_record.snapshot().state,
            Some(CommittedGenerationLifecycle::Retired)
        );
        assert_eq!(
            old_record.snapshot().state,
            Some(CommittedGenerationLifecycle::Current)
        );
    }

    #[test]
    fn lifecycle_revision_exhaustion_retires_instead_of_wrapping() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("route_exhaustion");
        publish_staged_generation(&mut server, module, info.clone());
        let record = Arc::clone(
            &server
                .entry(&info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("seal exists")
                .record,
        );
        {
            let mut lifecycle = record
                .lifecycle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lifecycle.revision = u64::MAX;
        }
        assert_eq!(server.delete_current(&info.name), DeleteResult::Deleted);
        assert_eq!(
            record.snapshot(),
            CommittedGenerationSnapshot {
                state: Some(CommittedGenerationLifecycle::Retired),
                revision: u64::MAX,
                revision_exhausted: true,
            }
        );
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Old),
            None,
            "an exhausted route retains no callable seal"
        );
    }

    // -----------------------------------------------------------------------
    // Two-version model: basic load paths
    // -----------------------------------------------------------------------

    #[test]
    fn load_into_empty_server_gives_loaded() {
        let mut cs = test_code_server();
        let (dm, repr) = make_module("mymod");
        let result = cs.load_module(dm, repr);
        assert_eq!(result, LoadResult::Loaded);
    }

    #[test]
    fn second_load_promotes_curr_to_old() {
        let mut cs = test_code_server();
        let (dm1, repr1) = make_module("mymod");
        let (dm2, repr2) = make_module("mymod");
        cs.load_module(dm1, repr1);
        let result = cs.load_module(dm2, repr2);
        assert_eq!(result, LoadResult::Upgraded);
        let entry = cs.entry(&make_atom("mymod")).unwrap();
        assert!(entry.curr.is_some(), "curr must be set after upgrade");
        assert!(entry.old.is_some(), "old must be set after upgrade");
    }

    #[test]
    fn third_load_fails_with_not_purged() {
        let mut cs = test_code_server();
        for _ in 0..2 {
            let (dm, repr) = make_module("mymod");
            cs.load_module(dm, repr);
        }
        let (dm3, repr3) = make_module("mymod");
        let result = cs.load_module(dm3, repr3);
        assert_eq!(result, LoadResult::NotPurged);
    }

    #[test]
    fn staged_first_load_is_explicit_and_not_current_until_commit() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let path = LoadedFilename::Path(PathBuf::from("/candidate/m.beam"));
        let (module, info) = make_module_with_md5("m", 1);
        let expected_info = info.clone();

        let token = cs
            .stage_module(module, info, Some(path.clone()))
            .expect("empty module slot accepts a candidate");

        assert!(cs.lookup_current(&name).is_none());
        assert!(!cs.is_loaded(&name));
        assert!(cs.source_path(&name).is_none());
        assert_eq!(
            cs.iter().filter(|(_, entry)| entry.curr.is_some()).count(),
            0,
            "all_loaded's current-entry enumeration excludes the candidate"
        );
        assert!(
            cs.module_snapshot().is_empty(),
            "a pending first load is not reported as loaded in a crashdump"
        );
        let pending = cs.pending_module(&name).expect("candidate is explicit");
        let pending_ptr = std::ptr::from_ref(pending.module());
        assert_eq!(pending.info(), &expected_info);
        assert_eq!(pending.source_path(), Some(&path));

        assert_eq!(cs.commit_staged_module(token), Ok(LoadResult::Loaded));
        assert!(cs.pending_module(&name).is_none());
        assert_eq!(
            std::ptr::from_ref(cs.current_module(&name).expect("candidate becomes current")),
            pending_ptr
        );
        assert_eq!(cs.source_path(&name), Some(&path));
        assert_eq!(cs.module_snapshot().len(), 1);
    }

    #[test]
    fn preloaded_source_path_is_the_fallback_for_an_installed_generation() {
        let mut cs = test_code_server();
        let name = make_atom("preloaded_module");
        cs.register_preloaded(name.clone())
            .expect("unreserved test preload mutation succeeds");
        assert!(cs.is_flagged_sticky(&name));
        assert!(cs.is_sticky(&name));

        let (module, info) = make_module("preloaded_module");
        assert_eq!(cs.load_module(module, info), LoadResult::Loaded);
        assert_eq!(
            cs.source_path(&name),
            Some(LoadedFilename::preloaded_ref()),
            "an installed wrapper generation does not hide the preloaded identity"
        );

        let (blocked, blocked_info) = make_module("preloaded_module");
        assert_eq!(
            cs.stage_module(blocked, blocked_info, None)
                .expect_err("a populated preloaded module rejects replacement"),
            StageModuleError::StickyDirectory {
                module: name.clone()
            }
        );

        let recorded = LoadedFilename::Atom("cover_compiled".to_owned());
        cs.set_loaded_filename(&name, recorded.clone())
            .expect("unreserved test filename mutation succeeds");
        assert_eq!(
            cs.source_path(&name),
            Some(&recorded),
            "an explicit current-generation filename takes precedence"
        );
    }

    #[test]
    fn stage_rejects_a_loaded_sticky_module_without_mutation() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let (current, current_info) = make_module("m");
        assert_eq!(cs.load_module(current, current_info), LoadResult::Loaded);
        let current_owner = cs.lookup_current(&name).expect("current activation");
        cs.stick_module(name.clone())
            .expect("unreserved test sticky mutation succeeds");

        let (candidate, candidate_info) = make_module("m");
        assert_eq!(
            cs.stage_module(candidate, candidate_info, None)
                .expect_err("a loaded sticky module rejects a candidate"),
            StageModuleError::StickyDirectory {
                module: name.clone()
            }
        );
        assert!(Arc::ptr_eq(
            &cs.lookup_current(&name).expect("current remains installed"),
            &current_owner
        ));
        assert!(cs.pending_module(&name).is_none());
        assert!(!cs.has_old_code(&name));
    }

    #[test]
    fn stage_allows_a_flagged_module_that_is_not_loaded() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        cs.stick_module(name.clone())
            .expect("unreserved test sticky mutation succeeds");
        assert!(!cs.is_sticky(&name));

        let (candidate, candidate_info) = make_module("m");
        let token = cs
            .stage_module(candidate, candidate_info, None)
            .expect("OTP allows the first load of an unloaded flagged module");
        assert_eq!(cs.commit_staged_module(token), Ok(LoadResult::Loaded));
        assert!(cs.is_sticky(&name));
    }

    #[test]
    fn staged_upgrade_preserves_current_then_commits_complete_generations() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/m.beam"));
        let new_path = LoadedFilename::Atom("cover_compiled".to_owned());
        let (old_module, old_info) = make_module_with_md5("m", 1);
        let expected_old_info = old_info.clone();
        cs.load_module(old_module, old_info);
        let old_module_owner = cs.lookup_current(&name).expect("old activation");
        cs.set_loaded_filename(&name, old_path.clone())
            .expect("unreserved test filename mutation succeeds");

        let (candidate, candidate_info) = make_module_with_md5("m", 2);
        let expected_candidate_info = candidate_info.clone();
        let token = cs
            .stage_module(candidate, candidate_info, Some(new_path.clone()))
            .expect("free old and pending slots accept an upgrade candidate");
        let candidate_ptr = std::ptr::from_ref(
            cs.pending_module(&name)
                .expect("candidate remains pending")
                .module(),
        );

        assert!(Arc::ptr_eq(
            &cs.lookup_current(&name)
                .expect("old current stays callable"),
            &old_module_owner
        ));
        assert!(!cs.has_old_code(&name));
        assert_eq!(cs.source_path(&name), Some(&old_path));

        assert_eq!(cs.commit_staged_module(token), Ok(LoadResult::Upgraded));
        let entry = cs.entry(&name).expect("committed entry remains registered");
        assert_eq!(
            std::ptr::from_ref(entry.current_module().unwrap()),
            candidate_ptr
        );
        assert_eq!(entry.info.as_ref(), Some(&expected_candidate_info));
        assert!(std::ptr::eq(
            entry.old_module().unwrap(),
            old_module_owner.as_ref()
        ));
        assert_eq!(entry.info_old.as_ref(), Some(&expected_old_info));
        assert_eq!(entry.source_path.as_ref(), Some(&new_path));
        assert_eq!(entry.source_path_old.as_ref(), Some(&old_path));
    }

    #[test]
    fn stage_rejections_do_not_mutate_current_or_existing_candidate() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let (current, current_repr) = make_module("m");
        cs.load_module(current, current_repr);
        let current_owner = cs.lookup_current(&name).expect("current activation");

        let (first, first_repr) = make_module("m");
        let _token = cs
            .stage_module(first, first_repr, None)
            .expect("first candidate stages");
        let first_ptr = std::ptr::from_ref(cs.pending_module(&name).unwrap().module());
        let (second, second_repr) = make_module("m");
        assert_eq!(
            cs.stage_module(second, second_repr, None)
                .expect_err("a second pending candidate is rejected"),
            StageModuleError::PendingCandidate {
                module: name.clone()
            }
        );
        assert!(Arc::ptr_eq(
            &cs.lookup_current(&name).unwrap(),
            &current_owner
        ));
        assert_eq!(
            std::ptr::from_ref(cs.pending_module(&name).unwrap().module()),
            first_ptr
        );
        assert!(!cs.can_load(&name));

        let (immediate, immediate_repr) = make_module("m");
        assert_eq!(
            cs.load_module(immediate, immediate_repr),
            LoadResult::NotPurged,
            "the immediate compatibility path must not displace a candidate"
        );
        assert_eq!(
            std::ptr::from_ref(cs.pending_module(&name).unwrap().module()),
            first_ptr
        );
    }

    #[test]
    fn final_candidate_generation_commits_once_then_exhausts_without_reuse() {
        let mut server = test_code_server();
        server.candidate_generation = CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (final_module, final_info) = make_module_with_md5("final_candidate_commit", 7);
        let final_token = server
            .stage_module(final_module, final_info.clone(), None)
            .expect("the final candidate generation remains issuable");
        let final_ptr = std::ptr::from_ref(
            server
                .pending_module(&final_info.name)
                .expect("final candidate remains pending")
                .module(),
        );
        assert_eq!(final_token.generation, NonZeroU64::MAX);
        assert_eq!(
            server.candidate_generation,
            CandidateGenerationCursor::Exhausted,
            "issuing the final token latches exhaustion before publication",
        );
        assert_eq!(
            server.commit_staged_module(final_token),
            Ok(LoadResult::Loaded)
        );

        let (rejected, rejected_info) = make_module("after_final_candidate_commit");
        assert_eq!(
            server
                .stage_module(rejected, rejected_info.clone(), None)
                .expect_err("the candidate generation cannot wrap"),
            StageModuleError::GenerationExhausted {
                module: rejected_info.name.clone(),
            }
        );
        assert!(!server.is_registered(&rejected_info.name));
        assert_eq!(
            std::ptr::from_ref(
                server
                    .current_module(&final_info.name)
                    .expect("the final committed generation remains current"),
            ),
            final_ptr,
        );
        assert!(server.pending_module(&final_info.name).is_none());

        let (compatibility, compatibility_info) = make_module("compatibility_exhausted");
        assert_eq!(
            server.load_module(compatibility, compatibility_info.clone()),
            LoadResult::NotPurged,
            "the immediate compatibility path keeps its collapsed result surface",
        );
        assert!(!server.is_registered(&compatibility_info.name));
    }

    #[test]
    fn aborting_final_candidate_burns_id_and_preserves_all_existing_slots() {
        let mut server = test_code_server();
        let name = make_atom("stable_candidate_state");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/stable.beam"));
        let current_path = LoadedFilename::Atom("cover_compiled".to_owned());
        let (old, old_info) = make_module_with_md5("stable_candidate_state", 1);
        server.load_module(old, old_info.clone());
        let old_owner = server.lookup_current(&name).expect("old activation");
        server
            .set_loaded_filename(&name, old_path.clone())
            .expect("unreserved test filename mutation succeeds");
        let (current, current_info) = make_module_with_md5("stable_candidate_state", 2);
        server.load_module(current, current_info.clone());
        let current_owner = server.lookup_current(&name).expect("current activation");
        server
            .set_loaded_filename(&name, current_path.clone())
            .expect("unreserved test filename mutation succeeds");

        server.candidate_generation = CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (aborted, aborted_info) = make_module("final_candidate_abort");
        let final_token = server
            .stage_module(aborted, aborted_info.clone(), None)
            .expect("the final candidate generation stages");
        let stale_final = StagedModuleToken {
            module: final_token.module.clone(),
            code_server_id: final_token.code_server_id,
            generation: final_token.generation,
        };

        let (blocked_pending, blocked_pending_info) = make_module("final_candidate_abort");
        assert_eq!(
            server
                .stage_module(blocked_pending, blocked_pending_info, None)
                .expect_err("pending state precedes clock exhaustion"),
            StageModuleError::PendingCandidate {
                module: aborted_info.name.clone(),
            }
        );
        let (rejected, rejected_info) = make_module("after_final_candidate_abort");
        assert_eq!(
            server
                .stage_module(rejected, rejected_info.clone(), None)
                .expect_err("a later batch member observes terminal exhaustion"),
            StageModuleError::GenerationExhausted {
                module: rejected_info.name.clone(),
            }
        );
        assert!(!server.is_registered(&rejected_info.name));
        server
            .abort_staged_module(final_token)
            .expect("batch rollback aborts the earlier final candidate");
        assert!(!server.is_registered(&aborted_info.name));
        assert_eq!(
            server.commit_staged_module(stale_final),
            Err(PendingModuleError::NoCandidate {
                module: aborted_info.name.clone(),
            }),
            "a retained test duplicate cannot resurrect the exhausted ID",
        );

        let entry = server
            .entry(&name)
            .expect("existing slots remain registered");
        assert!(std::ptr::eq(
            entry.current_module().unwrap(),
            current_owner.as_ref()
        ));
        assert!(std::ptr::eq(
            entry.old_module().unwrap(),
            old_owner.as_ref()
        ));
        assert_eq!(entry.info.as_ref(), Some(&current_info));
        assert_eq!(entry.info_old.as_ref(), Some(&old_info));
        assert_eq!(entry.source_path.as_ref(), Some(&current_path));
        assert_eq!(entry.source_path_old.as_ref(), Some(&old_path));
        assert!(entry.pending.is_none());
        assert!(entry.nif.is_none());
        assert!(entry.nif_old.is_none());
        assert!(entry.native_generation.is_none());
        assert!(entry.native_generation_old.is_none());
        assert!(entry.native_generation_record.is_none());
        assert!(entry.native_generation_record_old.is_none());

        let (not_purged, not_purged_info) = make_module("stable_candidate_state");
        assert_eq!(
            server
                .stage_module(not_purged, not_purged_info, None)
                .expect_err("occupied callable slots precede exhaustion"),
            StageModuleError::NotPurged {
                module: name.clone(),
            }
        );
        server
            .stick_module(name.clone())
            .expect("unreserved test sticky mutation succeeds");
        let (sticky, sticky_info) = make_module("stable_candidate_state");
        assert_eq!(
            server
                .stage_module(sticky, sticky_info, None)
                .expect_err("sticky state precedes exhaustion"),
            StageModuleError::StickyDirectory { module: name }
        );
    }

    #[test]
    fn exhausted_stage_preserves_deleted_old_generation_exactly() {
        let mut server = test_code_server();
        let name = make_atom("exhausted_deleted_old");
        let path = LoadedFilename::Path(PathBuf::from("/old/deleted.beam"));
        let (old, old_info) = make_module_with_md5("exhausted_deleted_old", 3);
        server.load_module(old, old_info.clone());
        let old_owner = server.lookup_current(&name).expect("old activation");
        server
            .set_loaded_filename(&name, path.clone())
            .expect("unreserved test filename mutation succeeds");
        assert_eq!(server.delete_current(&name), DeleteResult::Deleted);
        server.candidate_generation = CandidateGenerationCursor::Exhausted;

        let (candidate, candidate_info) = make_module("exhausted_deleted_old");
        assert_eq!(
            server
                .stage_module(candidate, candidate_info, None)
                .expect_err("old-only shape is admissible until clock exhaustion"),
            StageModuleError::GenerationExhausted {
                module: name.clone(),
            }
        );
        let entry = server.entry(&name).expect("old-only entry remains exact");
        assert!(entry.curr.is_none());
        assert!(std::ptr::eq(
            entry.old_module().unwrap(),
            old_owner.as_ref()
        ));
        assert_eq!(entry.info_old.as_ref(), Some(&old_info));
        assert_eq!(entry.source_path_old.as_ref(), Some(&path));
        assert!(entry.pending.is_none());
        assert!(entry.nif.is_none());
        assert!(entry.nif_old.is_none());
        assert!(entry.native_generation.is_none());
        assert!(entry.native_generation_old.is_none());
        assert!(entry.native_generation_record.is_none());
        assert!(entry.native_generation_record_old.is_none());
    }

    #[test]
    fn semantic_stage_rejections_do_not_burn_the_final_generation() {
        let mut sticky_server = test_code_server();
        let sticky_name = make_atom("final_generation_sticky");
        let (sticky_current, sticky_current_info) = make_module("final_generation_sticky");
        sticky_server.load_module(sticky_current, sticky_current_info);
        let sticky_current_owner = sticky_server
            .lookup_current(&sticky_name)
            .expect("sticky current activation");
        sticky_server
            .stick_module(sticky_name.clone())
            .expect("unreserved test sticky mutation succeeds");
        sticky_server.candidate_generation =
            CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (sticky_candidate, sticky_info) = make_module("final_generation_sticky");
        assert_eq!(
            sticky_server
                .stage_module(sticky_candidate, sticky_info, None)
                .expect_err("sticky rejection precedes generation issue"),
            StageModuleError::StickyDirectory {
                module: sticky_name.clone(),
            }
        );
        assert_eq!(
            sticky_server.candidate_generation,
            CandidateGenerationCursor::Next(NonZeroU64::MAX),
        );
        assert!(Arc::ptr_eq(
            &sticky_server.lookup_current(&sticky_name).unwrap(),
            &sticky_current_owner,
        ));
        sticky_server
            .unstick_module(&sticky_name)
            .expect("unreserved test sticky mutation succeeds");
        let (sticky_retry, sticky_retry_info) = make_module("final_generation_sticky");
        let sticky_token = sticky_server
            .stage_module(sticky_retry, sticky_retry_info, None)
            .expect("the sticky rejection did not burn the final ID");
        assert_eq!(sticky_token.generation, NonZeroU64::MAX);
        sticky_server.abort_staged_module(sticky_token).unwrap();

        let mut pending_server = test_code_server();
        let pending_name = make_atom("final_generation_pending");
        let (pending_current, pending_current_info) = make_module("final_generation_pending");
        pending_server.load_module(pending_current, pending_current_info);
        let pending_current_owner = pending_server
            .lookup_current(&pending_name)
            .expect("pending current activation");
        let (pending, pending_info) = make_module_with_md5("final_generation_pending", 1);
        let pending_token = pending_server
            .stage_module(pending, pending_info, None)
            .expect("setup candidate stages");
        let pending_ptr = std::ptr::from_ref(
            pending_server
                .pending_module(&pending_name)
                .unwrap()
                .module(),
        );
        pending_server.candidate_generation =
            CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (pending_blocked, pending_blocked_info) = make_module("final_generation_pending");
        assert_eq!(
            pending_server
                .stage_module(pending_blocked, pending_blocked_info, None)
                .expect_err("pending rejection precedes generation issue"),
            StageModuleError::PendingCandidate {
                module: pending_name.clone(),
            }
        );
        assert_eq!(
            pending_server.candidate_generation,
            CandidateGenerationCursor::Next(NonZeroU64::MAX),
        );
        assert!(Arc::ptr_eq(
            &pending_server.lookup_current(&pending_name).unwrap(),
            &pending_current_owner,
        ));
        assert_eq!(
            std::ptr::from_ref(
                pending_server
                    .pending_module(&pending_name)
                    .unwrap()
                    .module(),
            ),
            pending_ptr,
        );
        pending_server.abort_staged_module(pending_token).unwrap();
        let (pending_retry, pending_retry_info) = make_module("final_generation_pending");
        let pending_retry_token = pending_server
            .stage_module(pending_retry, pending_retry_info, None)
            .expect("the pending rejection did not burn the final ID");
        assert_eq!(pending_retry_token.generation, NonZeroU64::MAX);
        pending_server
            .abort_staged_module(pending_retry_token)
            .unwrap();

        let mut occupied_server = test_code_server();
        let occupied_name = make_atom("final_generation_not_purged");
        let (occupied_old, occupied_old_info) = make_module("final_generation_not_purged");
        occupied_server.load_module(occupied_old, occupied_old_info);
        let occupied_old_owner = occupied_server
            .lookup_current(&occupied_name)
            .expect("occupied old activation");
        let (occupied_current, occupied_current_info) =
            make_module_with_md5("final_generation_not_purged", 2);
        occupied_server.load_module(occupied_current, occupied_current_info);
        let occupied_current_owner = occupied_server
            .lookup_current(&occupied_name)
            .expect("occupied current activation");
        occupied_server.candidate_generation =
            CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (occupied_candidate, occupied_info) = make_module("final_generation_not_purged");
        assert_eq!(
            occupied_server
                .stage_module(occupied_candidate, occupied_info, None)
                .expect_err("occupied slots precede generation issue"),
            StageModuleError::NotPurged {
                module: occupied_name.clone(),
            }
        );
        assert_eq!(
            occupied_server.candidate_generation,
            CandidateGenerationCursor::Next(NonZeroU64::MAX),
        );
        let occupied_entry = occupied_server.entry(&occupied_name).unwrap();
        assert!(std::ptr::eq(
            occupied_entry.current_module().unwrap(),
            occupied_current_owner.as_ref(),
        ));
        assert!(std::ptr::eq(
            occupied_entry.old_module().unwrap(),
            occupied_old_owner.as_ref(),
        ));
        occupied_server.complete_old_callable_purge_for_test(&occupied_name);
        let (occupied_retry, occupied_retry_info) = make_module("final_generation_not_purged");
        let occupied_token = occupied_server
            .stage_module(occupied_retry, occupied_retry_info, None)
            .expect("the occupied-slot rejection did not burn the final ID");
        assert_eq!(occupied_token.generation, NonZeroU64::MAX);
        occupied_server.abort_staged_module(occupied_token).unwrap();
    }

    #[test]
    fn atomic_stage_exhaustion_aborts_every_issued_prefix() {
        let mut first_server = test_code_server();
        first_server.candidate_generation = CandidateGenerationCursor::Exhausted;
        let (first, first_info) = make_module("atomic_exhausted_first");
        let first_owner = Arc::downgrade(&first);
        let (second, second_info) = make_module("atomic_exhausted_later");
        let second_owner = Arc::downgrade(&second);
        assert_eq!(
            first_server
                .stage_modules_atomically(vec![
                    (first, first_info.clone(), None),
                    (second, second_info.clone(), None),
                ])
                .expect_err("first batch member observes terminal exhaustion"),
            StageModuleError::GenerationExhausted {
                module: first_info.name.clone(),
            }
        );
        assert!(!first_server.is_registered(&first_info.name));
        assert!(!first_server.is_registered(&second_info.name));
        assert!(first_owner.upgrade().is_none());
        assert!(second_owner.upgrade().is_none());

        let mut prefix_server = test_code_server();
        let (unrelated, unrelated_info) = make_module("atomic_unrelated_pending");
        let unrelated_token = prefix_server
            .stage_module(unrelated, unrelated_info.clone(), None)
            .expect("unrelated candidate stages before the batch");
        let unrelated_owner = std::ptr::from_ref(
            prefix_server
                .pending_module(&unrelated_info.name)
                .unwrap()
                .module(),
        );
        prefix_server.candidate_generation =
            CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (prefix, prefix_info) = make_module("atomic_exhausted_prefix");
        let prefix_owner = Arc::downgrade(&prefix);
        let (failing, failing_info) = make_module("atomic_exhausted_second");
        let failing_owner = Arc::downgrade(&failing);
        assert_eq!(
            prefix_server
                .stage_modules_atomically(vec![
                    (prefix, prefix_info.clone(), None),
                    (failing, failing_info.clone(), None),
                ])
                .expect_err("second batch member observes terminal exhaustion"),
            StageModuleError::GenerationExhausted {
                module: failing_info.name.clone(),
            }
        );
        assert_eq!(
            prefix_server.candidate_generation,
            CandidateGenerationCursor::Exhausted,
        );
        assert!(!prefix_server.is_registered(&prefix_info.name));
        assert!(!prefix_server.is_registered(&failing_info.name));
        assert_eq!(
            std::ptr::from_ref(
                prefix_server
                    .pending_module(&unrelated_info.name)
                    .expect("batch rollback preserves unrelated pending state")
                    .module(),
            ),
            unrelated_owner,
        );
        assert!(prefix_owner.upgrade().is_none());
        assert!(failing_owner.upgrade().is_none());
        prefix_server
            .abort_staged_module(unrelated_token)
            .expect("unrelated candidate retains its exact token");
    }

    #[test]
    fn two_occupied_callable_slots_reject_staging_without_mutating_current() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let (v1, repr1) = make_module("m");
        cs.load_module(v1, repr1);
        let (v2, repr2) = make_module("m");
        cs.load_module(v2, repr2);
        let v2_owner = cs.lookup_current(&name).expect("v2 activation");

        let (v3, repr3) = make_module("m");
        assert_eq!(
            cs.stage_module(v3, repr3, None)
                .expect_err("two occupied callable generations reject staging"),
            StageModuleError::NotPurged {
                module: name.clone()
            }
        );
        assert!(Arc::ptr_eq(&cs.lookup_current(&name).unwrap(), &v2_owner));
        assert!(cs.pending_module(&name).is_none());
    }

    #[test]
    fn deleted_old_generation_leaves_current_slot_available_for_reload() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/m.beam"));
        let new_path = LoadedFilename::Path(PathBuf::from("/new/m.beam"));
        let (old, old_info) = make_module_with_md5("m", 1);
        let expected_old_info = old_info.clone();
        cs.load_module(old, old_info);
        let old_owner = cs.lookup_current(&name).expect("old activation");
        cs.set_loaded_filename(&name, old_path.clone())
            .expect("unreserved test filename mutation succeeds");

        // Registry shape after code:delete/1: the complete current
        // generation becomes old and the current slot is empty.
        assert_eq!(cs.delete_current(&name), DeleteResult::Deleted);
        assert!(
            cs.can_load(&name),
            "delete leaves room for replacement code"
        );

        let (replacement, replacement_repr) = make_module("m");
        let token = cs
            .stage_module(replacement, replacement_repr, Some(new_path.clone()))
            .expect("an empty current slot accepts a replacement candidate");
        let replacement_ptr = std::ptr::from_ref(cs.pending_module(&name).unwrap().module());
        assert!(cs.lookup_current(&name).is_none());
        assert_eq!(cs.commit_staged_module(token), Ok(LoadResult::Loaded));

        let entry = cs.entry(&name).expect("reload keeps the module registered");
        assert_eq!(
            std::ptr::from_ref(entry.current_module().unwrap()),
            replacement_ptr
        );
        assert!(std::ptr::eq(
            entry.old_module().unwrap(),
            old_owner.as_ref()
        ));
        assert_eq!(entry.info_old.as_ref(), Some(&expected_old_info));
        assert_eq!(entry.source_path.as_ref(), Some(&new_path));
        assert_eq!(entry.source_path_old.as_ref(), Some(&old_path));
    }

    #[test]
    fn abort_preserves_current_and_removes_an_empty_first_load_entry() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let (candidate, candidate_repr) = make_module("m");
        let token = cs
            .stage_module(candidate, candidate_repr, None)
            .expect("first-load candidate stages");
        cs.abort_staged_module(token)
            .expect("first-load candidate aborts");
        assert!(!cs.is_registered(&name));
        assert!(cs.lookup_current(&name).is_none());

        let (current, current_repr) = make_module("m");
        cs.load_module(current, current_repr);
        let current_owner = cs.lookup_current(&name).expect("current activation");
        let (replacement, replacement_repr) = make_module("m");
        let token = cs
            .stage_module(replacement, replacement_repr, None)
            .expect("upgrade candidate stages");
        cs.abort_staged_module(token)
            .expect("upgrade candidate aborts");
        assert!(Arc::ptr_eq(
            &cs.lookup_current(&name).unwrap(),
            &current_owner
        ));
        assert!(!cs.has_old_code(&name));
        assert!(cs.pending_module(&name).is_none());
    }

    #[test]
    fn stale_candidate_token_cannot_finalize_a_replacement() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let (candidate_a, repr_a) = make_module("m");
        let token_a = cs
            .stage_module(candidate_a, repr_a, None)
            .expect("candidate A stages");
        // Tests inside the registry can model a delayed duplicate capability;
        // public callers cannot clone or construct this opaque token.
        let late_a = StagedModuleToken {
            module: token_a.module.clone(),
            code_server_id: token_a.code_server_id,
            generation: token_a.generation,
        };
        cs.abort_staged_module(token_a)
            .expect("coordinator aborts candidate A");

        let (candidate_b, repr_b) = make_module("m");
        let token_b = cs
            .stage_module(candidate_b, repr_b, None)
            .expect("candidate B stages after A aborts");
        let candidate_b_ptr = std::ptr::from_ref(cs.pending_module(&name).unwrap().module());
        assert_eq!(
            cs.commit_staged_module(late_a),
            Err(PendingModuleError::StaleCandidate {
                module: name.clone()
            })
        );
        assert!(cs.lookup_current(&name).is_none());
        assert_eq!(
            std::ptr::from_ref(cs.pending_module(&name).unwrap().module()),
            candidate_b_ptr
        );
        assert_eq!(cs.commit_staged_module(token_b), Ok(LoadResult::Loaded));
    }

    // -----------------------------------------------------------------------
    // Sticky-module tracking (code:is_sticky/1, stick_dir/1, unstick_dir/1)
    // -----------------------------------------------------------------------

    #[test]
    fn is_sticky_is_false_for_unloaded_module_even_when_flagged() {
        // OTP: `is_sticky/2` is `module_loaded(M) andalso flag_set`. A module
        // flagged sticky but NOT loaded is `false` -- the flag alone is not
        // enough.
        let mut cs = test_code_server();
        cs.stick_module(make_atom("ghost"))
            .expect("unreserved test sticky mutation succeeds");
        assert!(
            !cs.is_sticky(&make_atom("ghost")),
            "a flagged-but-unloaded module must not be sticky"
        );
    }

    #[test]
    fn is_sticky_is_false_for_loaded_unflagged_module() {
        let mut cs = test_code_server();
        let (dm, repr) = make_module("mymod");
        cs.load_module(dm, repr);
        assert!(
            !cs.is_sticky(&make_atom("mymod")),
            "a loaded module without the sticky flag must not be sticky"
        );
    }

    #[test]
    fn is_sticky_is_true_only_when_loaded_and_flagged() {
        let mut cs = test_code_server();
        let (dm, repr) = make_module("mymod");
        cs.load_module(dm, repr);
        cs.stick_module(make_atom("mymod"))
            .expect("unreserved test sticky mutation succeeds");
        assert!(
            cs.is_sticky(&make_atom("mymod")),
            "a loaded + flagged module must be sticky"
        );
        cs.unstick_module(&make_atom("mymod"))
            .expect("unreserved test sticky mutation succeeds");
        assert!(
            !cs.is_sticky(&make_atom("mymod")),
            "unstick clears the flag"
        );
    }

    // -----------------------------------------------------------------------
    // can_load: the prepare-time purge-state probe
    // -----------------------------------------------------------------------

    #[test]
    fn can_load_is_true_for_unregistered_module() {
        let cs = test_code_server();
        assert!(cs.can_load(&make_atom("ghost")));
    }

    #[test]
    fn can_load_is_true_when_only_curr_present() {
        let mut cs = test_code_server();
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        assert!(cs.can_load(&make_atom("m")), "free old slot can load");
    }

    #[test]
    fn can_load_is_true_when_only_deleted_old_present() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        assert_eq!(cs.delete_current(&name), DeleteResult::Deleted);
        assert!(cs.can_load(&name), "empty current slot can be reloaded");
    }

    #[test]
    fn can_load_is_false_when_both_slots_occupied() {
        let mut cs = test_code_server();
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        assert!(
            !cs.can_load(&make_atom("m")),
            "two occupied callable slots would return NotPurged; can_load must say no"
        );
        // And it agrees with what a real load would actually return.
        let (dm3, repr3) = make_module("m");
        assert_eq!(cs.load_module(dm3, repr3), LoadResult::NotPurged);
    }

    // -----------------------------------------------------------------------
    // rollback_to_old: the registry leg of cluster rollback
    // -----------------------------------------------------------------------

    #[test]
    fn rollback_re_promotes_old_to_curr() {
        let mut cs = test_code_server();
        let (dm1, repr1) = make_module("m");
        cs.load_module(dm1, repr1);
        let dm1_owner = cs
            .lookup_current(&make_atom("m"))
            .expect("first activation");
        let (dm2, repr2) = make_module("m");
        assert_eq!(cs.load_module(dm2, repr2), LoadResult::Upgraded);

        // Roll back: v1 (old) must become curr again, v2 discarded.
        assert_eq!(
            cs.rollback_to_old(&make_atom("m")),
            RollbackResult::RolledBack
        );
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(std::ptr::eq(
            entry.current_module().unwrap(),
            dm1_owner.as_ref()
        ));
        assert!(entry.old.is_none(), "old slot empty after re-promotion");
    }

    #[test]
    fn rollback_restores_old_generations_source_path() {
        // v1 loaded from /old/m.beam, upgraded to v2 from /new/m.beam.
        // After a rollback to v1, is_loaded must report /old/m.beam, not /new.
        let mut cs = test_code_server();
        let m = make_atom("m");
        let old_path = PathBuf::from("/old/m.beam");
        let new_path = PathBuf::from("/new/m.beam");

        let (dm1, repr1) = make_module("m");
        cs.load_module(dm1, repr1);
        cs.set_source_path(&m, old_path.clone())
            .expect("unreserved test source mutation succeeds");

        let (dm2, repr2) = make_module("m");
        assert_eq!(cs.load_module(dm2, repr2), LoadResult::Upgraded);
        cs.set_source_path(&m, new_path.clone())
            .expect("unreserved test source mutation succeeds");
        assert_eq!(
            cs.source_path(&m),
            Some(&LoadedFilename::Path(new_path)),
            "v2 path before rollback"
        );

        assert_eq!(cs.rollback_to_old(&m), RollbackResult::RolledBack);
        assert_eq!(
            cs.source_path(&m),
            Some(&LoadedFilename::Path(old_path)),
            "after rollback, is_loaded must report v1's recorded path, not v2's"
        );
    }

    #[test]
    fn set_loaded_filename_preserves_atom_verbatim() {
        // A `code:load_binary/3` with an atom filename (the `cover` tool's
        // `cover_compiled`) must round-trip as an atom, not a path.
        let mut cs = test_code_server();
        let m = make_atom("m");
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        cs.set_loaded_filename(&m, LoadedFilename::Atom("cover_compiled".to_owned()))
            .expect("unreserved test filename mutation succeeds");
        assert_eq!(
            cs.source_path(&m),
            Some(&LoadedFilename::Atom("cover_compiled".to_owned())),
            "an atom filename must be recorded and returned verbatim"
        );
    }

    #[test]
    fn rollback_with_no_old_reports_no_prior_generation() {
        let mut cs = test_code_server();
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr); // fresh load, no old
        assert_eq!(
            cs.rollback_to_old(&make_atom("m")),
            RollbackResult::NoPriorGeneration,
            "a fresh load has nothing to roll back to"
        );
        // curr is left intact (we do not blow away the only version).
        assert!(cs.is_loaded(&make_atom("m")));
    }

    #[test]
    fn rollback_of_unregistered_module_reports_no_prior_generation() {
        let mut cs = test_code_server();
        assert_eq!(
            cs.rollback_to_old(&make_atom("ghost")),
            RollbackResult::NoPriorGeneration
        );
    }

    #[test]
    fn lookup_current_returns_none_for_unknown_module() {
        let cs = test_code_server();
        assert!(cs.lookup_current(&make_atom("ghost")).is_none());
    }

    #[test]
    fn lookup_current_returns_module_after_load() {
        let mut cs = test_code_server();
        let (dm, repr) = make_module("mymod");
        cs.load_module(dm, repr);
        assert!(cs.lookup_current(&make_atom("mymod")).is_some());
    }

    #[test]
    fn is_loaded_is_false_before_load() {
        let cs = test_code_server();
        assert!(!cs.is_loaded(&make_atom("x")));
    }

    #[test]
    fn is_loaded_is_true_after_load() {
        let mut cs = test_code_server();
        let (dm, repr) = make_module("x");
        cs.load_module(dm, repr);
        assert!(cs.is_loaded(&make_atom("x")));
    }

    #[test]
    fn len_tracks_distinct_modules() {
        let mut cs = test_code_server();
        assert_eq!(cs.len(), 0);
        let (dm, repr) = make_module("a");
        cs.load_module(dm, repr);
        assert_eq!(cs.len(), 1);
        let (dm2, repr2) = make_module("b");
        cs.load_module(dm2, repr2);
        assert_eq!(cs.len(), 2);
    }

    // -----------------------------------------------------------------------
    // Soft purge
    // -----------------------------------------------------------------------

    // The DECISION (which processes hold a live frame in the old instance) is
    // made by the interpreter-layer orchestrator over a real frame scan and
    // proven end-to-end by the `purge_live_frame` differential oracle. These
    // unit tests cover the registry's typed prepare/complete terminal and the
    // already-decided hard-purge signal set.

    #[test]
    fn complete_old_purge_on_absent_module_is_a_noop() {
        let mut cs = test_code_server();
        // No panic, no entry created.
        cs.complete_old_callable_purge_for_test(&make_atom("ghost"));
        assert!(cs.entry(&make_atom("ghost")).is_none());
    }

    #[test]
    fn complete_old_purge_clears_the_old_generation() {
        let mut cs = test_code_server();
        // Load twice to create curr + old.
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        assert!(cs.entry(&make_atom("m")).unwrap().old.is_some());
        cs.complete_old_callable_purge_for_test(&make_atom("m"));
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(entry.old.is_none(), "old must be cleared after completion");
        assert!(entry.curr.is_some(), "curr must be untouched by completion");
    }

    #[test]
    fn complete_old_purge_prunes_a_deleted_module_entry() {
        let mut cs = test_code_server();
        let name = make_atom("m");
        let (module, info) = make_module("m");
        assert_eq!(cs.load_module(module, info), LoadResult::Loaded);
        assert_eq!(cs.delete_current(&name), DeleteResult::Deleted);
        assert!(cs.is_registered(&name));

        cs.complete_old_callable_purge_for_test(&name);

        assert!(!cs.is_registered(&name));
        assert!(cs.entry(&name).is_none());
        assert_eq!(cs.len(), 0);
        assert_eq!(cs.iter().count(), 0);
    }

    #[test]
    fn kill_pids_in_old_signals_only_the_named_set() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        let victim = pt.spawn(SpawnOpts::default());
        let bystander = pt.spawn(SpawnOpts::default());

        // The orchestrator decided `victim` holds a live old frame; `bystander`
        // does not. Only `victim` is in the set.
        kill_pids_in_old(&mut pt, std::slice::from_ref(&victim));

        assert!(
            pt.get(&victim)
                .expect("victim in table")
                .has_pending_signals(),
            "the named victim must have a kill signal queued"
        );
        assert!(
            !pt.get(&bystander)
                .expect("bystander in table")
                .has_pending_signals(),
            "a bystander not in the decided set must be untouched"
        );
    }

    #[test]
    fn kill_pids_in_old_uses_exact_route_when_pure_home_is_stale() {
        use dreamvm_resources::cross_sched::{Channel, CrossSchedSignal};

        let atoms = Arc::new(AtomTable::default());
        let mut source = ProcessTable::new(Arc::clone(&atoms));
        let mut owner = ProcessTable::with_pid_directory_in_domain(
            source.pid_directory_handle(),
            atoms,
            source.identity_domain().clone(),
        );
        let victim = owner.spawn(SpawnOpts::default());
        let producer = owner
            .get(&victim)
            .expect("victim is resident on its owner")
            .inbox
            .producer();
        let pid_directory = source.pid_directory_handle();
        let inbox_directory = pid_directory.enable_inbox_routes();
        let generation = pid_directory
            .directory_generation(&victim)
            .expect("victim has one live directory generation");
        pid_directory
            .seed_initial_route(&victim, generation, 1, producer)
            .expect("victim receives one exact route");

        let (raw_zero_tx, raw_zero_rx) = Channel::<CrossSchedSignal>::new();
        let (raw_one_tx, raw_one_rx) = Channel::<CrossSchedSignal>::new();
        source.install_cross_sched_outbox(0, vec![raw_zero_tx, raw_one_tx], Box::new(|_| 0));
        let (exact_zero_tx, exact_zero_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        let (exact_one_tx, exact_one_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        source.install_routed_cross_sched_outbox(
            vec![exact_zero_tx, exact_one_tx],
            Box::new(|_| None),
        );
        source.install_inbox_directory(inbox_directory);

        kill_pids_in_old(&mut source, std::slice::from_ref(&victim));

        assert!(raw_zero_rx.drain().is_empty());
        assert!(raw_one_rx.drain().is_empty());
        assert!(exact_zero_rx.drain().is_empty());
        assert!(matches!(
            exact_one_rx.drain().as_slice(),
            [routed]
                if matches!(routed.signal(), CrossSchedSignal::Wake { target } if target == &victim)
        ));
        assert_eq!(
            owner
                .get(&victim)
                .expect("victim remains resident before owner drain")
                .inbox
                .signal_len(),
            0,
            "hard-purge exit remains staged until the exact owner ingests"
        );
        owner.ingest(&victim);
        assert!(
            owner
                .get(&victim)
                .expect("victim remains resident after ingest")
                .has_pending_signals(),
            "the exact producer receives the hard-purge exit"
        );
    }

    #[test]
    fn kill_pids_in_old_with_empty_set_is_a_noop() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        let p = pt.spawn(SpawnOpts::default());
        kill_pids_in_old(&mut pt, &[]);
        assert!(
            !pt.get(&p).expect("process in table").has_pending_signals(),
            "an empty holder set must signal nobody"
        );
    }

    // -----------------------------------------------------------------------
    // on_load detection (real OTP-compiled fixtures, ADR 0008)
    //
    // OTP strips the `on_load` key from the Attr chunk and encodes an `on_load`
    // instruction in the Code chunk (`beam_asm.erl:101-122`). Detection must
    // therefore read the Code chunk, not the attributes. These tests use real
    // `.beam` bytes produced by the pinned OTP `erlc` (29.0.5); a constructed
    // Attr term would never reproduce what `erlc` actually emits and would let
    // the Attr-scan bug pass undetected.
    // -----------------------------------------------------------------------

    /// `tests/fixtures/on_load_test.beam` -- `-on_load(init/0)`, compiled
    /// against the pinned OTP. The `on_load` instruction lives in `init/0`'s
    /// body; the Attr chunk carries only `vsn` (no `on_load` key).
    static ON_LOAD_TEST_BEAM: &[u8] = include_bytes!("../tests/fixtures/on_load_test.beam");

    /// `factorial.beam` -- a module with no `-on_load` directive, used as the
    /// negative case.
    fn factorial_repr() -> ModuleRepr {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        dreamvm_loader::parse_beam(bytes).expect("factorial fixture parses")
    }

    #[test]
    fn on_load_detected_from_code_chunk_not_attr() {
        let repr = dreamvm_loader::parse_beam(ON_LOAD_TEST_BEAM).expect("on_load fixture parses");

        // The Attr chunk must NOT carry the on_load key (OTP deletes it);
        // detection has to come from the Code-chunk instruction.
        if let Some(attrs) = &repr.attributes {
            let has_on_load_attr = match attrs {
                erly_etf::Term::List { elements, .. } => elements.iter().any(|item| {
                    matches!(item, erly_etf::Term::Tuple(t)
                        if matches!(&t.first(), Some(erly_etf::Term::Atom(a)) if a.as_str() == "on_load"))
                }),
                _ => false,
            };
            assert!(
                !has_on_load_attr,
                "OTP strips on_load from Attr; fixture must not carry it"
            );
        }

        let fn_name = repr.loaded_info().on_load.map(|mfa| mfa.function);
        assert_eq!(
            fn_name.map(|a| a.as_str().to_string()),
            Some("init".to_string()),
            "on_load function must be detected from the Code-chunk instruction"
        );
    }

    #[test]
    fn on_load_function_absent_when_no_directive() {
        let repr = factorial_repr();
        assert!(
            repr.loaded_info().on_load.is_none(),
            "a module without -on_load must report no on_load function"
        );
    }
}
