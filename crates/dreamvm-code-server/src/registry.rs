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
//! not block the empty current slot. Activation and stage remain explicit
//! transactions even when the module has no hook.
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
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;
use thiserror::Error;

use crate::ActivatedExecutionModule;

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
#[derive(Debug, Clone)]
pub enum LoadedFilename {
    /// A filesystem path (a charlist in OTP, e.g. from `ensure_loaded` or a
    /// `code:load_binary/3` call whose `Filename` argument was a charlist).
    Path(PathBuf),
    /// A `code:load_binary/3` filename list, preserved as exact Erlang
    /// integers. OTP accepts every proper integer list, including negative
    /// and arbitrary-precision elements, and reports it unchanged.
    IntegerList(Vec<num_bigint::BigInt>),
    /// An advisory filename list retained exactly as an immutable owned graph.
    ///
    /// Atomic loading accepts arbitrary list elements. Cloning this metadata
    /// shares its canonical Fragment capability without copying the graph or
    /// changing native process, reference, or resource identities.
    Term(dreamvm_term::OwnedTerm),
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

    /// Retain the exact activated owner for joined dispatch preparation.
    /// The pending invocation lease remains the generation qualification.
    #[doc(hidden)]
    #[must_use]
    pub fn activated_owner(&self) -> &Arc<ActivatedExecutionModule> {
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

#[cfg(test)]
fn resolve_module_activation_during_retry_probe(resolution: ModuleActivationResolution) {
    MODULE_ACTIVATION_RETRY_PROBE_RESOLUTION.with(|armed| {
        assert!(
            armed.replace(Some(resolution)).is_none(),
            "one test thread arms at most one activation-retry probe resolution"
        );
    });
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
    generation: NonZeroU64,
    control: Arc<ModuleActivationControl>,
}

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
pub(crate) struct ModuleActivationBindingAuthority {
    _private: (),
}

/// Why an exact claim could not prepare its activated executable owner.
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
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[error("portable module atom image is missing {atom}")]
pub struct ModuleActivationAtomImageError {
    atom: Atom,
}

/// Allocation-complete activated owner for one exact reserved generation.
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

impl PreparedActivatedModuleCandidate {
    pub(crate) fn take_activated_for_binding(&mut self) -> Arc<ActivatedExecutionModule> {
        self.activated
            .take()
            .expect("a prepared activation candidate retains its exact wrapper")
    }
}

/// Complete all-or-none set of reserved module activation claims.
#[doc(hidden)]
#[must_use = "dropping an activation batch aborts every reserved member"]
pub struct ModuleActivationBatchClaim {
    claims: Vec<ModuleActivationClaim>,
    prepared: Vec<PreparedActivatedModuleCandidate>,
    tokens: Vec<StagedModuleToken>,
}

/// Complete allocation-ready set for one atomic pending-stage operation.
#[doc(hidden)]
#[must_use = "dropping a prepared activation batch aborts every member"]
pub struct PreparedActivatedModuleBatchCandidate {
    candidates: Vec<PreparedActivatedModuleCandidate>,
    tokens: Vec<StagedModuleToken>,
}

/// Fully activated batch whose final stage container is already allocated.
#[doc(hidden)]
#[must_use = "dropping an activated batch aborts every member"]
pub struct ActivatedModuleBatchClaim {
    candidates: Vec<PreparedActivatedModuleCandidate>,
    tokens: Vec<StagedModuleToken>,
}

/// Why complete batch activation did not reach its infallible conversion.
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
#[doc(hidden)]
#[must_use = "retain this rejection to retain or explicitly abort the batch owners"]
pub struct ModuleActivationBatchPreparationRejection {
    failure: ModuleActivationBatchPreparationFailure,
    batch: ModuleActivationBatchClaim,
}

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

impl std::fmt::Debug for ModuleActivationBatchPreparationRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModuleActivationBatchPreparationRejection")
            .field("failure", &self.failure)
            .finish_non_exhaustive()
    }
}

/// A claim cannot become allocation-complete before activation succeeds.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Error, PartialEq, Eq)]
#[error("the module activation claim has no complete activated owner")]
pub struct ModuleActivationNotPrepared;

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

impl Drop for ModuleActivationClaim {
    fn drop(&mut self) {
        if self.owns_reservation {
            self.control.resolve(ModuleActivationResolution::Aborted);
        }
    }
}

impl Drop for PreparedActivatedModuleCandidate {
    fn drop(&mut self) {
        if self.owns_reservation {
            self.control.resolve(ModuleActivationResolution::Aborted);
        }
    }
}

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

    // Callable purge closes entry before native retirement. Advance the
    // existing lifecycle revision even if the displayed state remains Old;
    // abort reopens the route but cannot resurrect a prior binding claim.
    fn invalidate_binding_admission(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if lifecycle.state != GenerationRecordState::Sealed(CommittedGenerationLifecycle::Old) {
            return;
        }
        match lifecycle.revision.checked_add(1) {
            Some(revision) => lifecycle.revision = revision,
            None => {
                lifecycle.revision_exhausted = true;
                lifecycle.state =
                    GenerationRecordState::Sealed(CommittedGenerationLifecycle::Retired);
            }
        }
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
    binding_open_issued: bool,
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
    _permission: &'a crate::CodePermission,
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
    /// Observe this exact generation without retaining an activation.
    pub fn observe(&self) -> CallableGenerationObserver {
        CallableGenerationObserver {
            record: Arc::downgrade(&self.record),
        }
    }

    /// Borrow the exact module this activation may execute.
    pub fn module(&self) -> &ActivatedExecutionModule {
        &self.record.module
    }
}

/// Passive identity and lifetime observation of an original callable generation.
///
/// This weak observation cannot recover a module or admit execution.
#[doc(hidden)]
pub struct CallableGenerationObserver {
    record: Weak<CallableGenerationRecord>,
}

impl CallableGenerationObserver {
    /// Compare with the exact allocation retained by an admitted activation.
    pub fn matches(&self, lease: &CallableGenerationLease) -> bool {
        core::ptr::eq(self.record.as_ptr(), Arc::as_ptr(&lease.record))
    }

    /// Observe whether the original generation still has a strong owner.
    ///
    /// This result may become stale immediately and grants no admission.
    pub fn is_alive(&self) -> bool {
        self.record.strong_count() != 0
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
    /// Mutation permission refused before the caller's token was withdrawn.
    #[error(transparent)]
    Permission(#[from] crate::CodePermissionRejection),
    /// The caller's token owner is empty.
    #[error("callable purge token is absent")]
    MissingToken,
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
    /// Mutation permission refused before any candidate or old-lane changes.
    #[error(transparent)]
    Permission(#[from] crate::CodePermissionRejection),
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
    /// No staged token remains in the caller's single-token owner.
    #[error("generation publication token is absent")]
    MissingToken,
    /// Permission refusal leaves the caller's staged tokens untouched.
    #[error(transparent)]
    Permission(#[from] crate::CodePermissionRejection),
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
    fn has_restorable_failed_candidate(&self) -> bool {
        self.saved_old_during_on_load_purge.is_some()
            && matches!(self.callable_old.as_ref(),
                Some(CallableOldGeneration::PurgePending { control, .. })
                if control.current() == Some(CallablePurgeResolution::Aborted))
    }

    fn effective_pending_present(&self) -> bool {
        self.pending.is_some() || self.has_restorable_failed_candidate()
    }

    fn effective_old(&self) -> (bool, Option<&CallableOldGeneration>) {
        if self.has_restorable_failed_candidate() {
            let saved = self
                .saved_old_during_on_load_purge
                .as_ref()
                .expect("restorable candidate retains its saved lane");
            (saved.module.is_some(), saved.callable.as_ref())
        } else {
            (self.old.is_some(), self.callable_old.as_ref())
        }
    }

    fn effective_old_present(&self) -> bool {
        let (present, callable) = self.effective_old();
        present && callable.is_none_or(CallableOldGeneration::is_logically_resident)
    }

    fn effective_purge_blocks_activation(&self) -> bool {
        self.effective_old().1.is_some_and(|old| match old {
            CallableOldGeneration::Old(_) => false,
            CallableOldGeneration::PurgePending { control, .. } => control.current().is_none(),
            CallableOldGeneration::PurgeKilling { .. } => old.is_logically_resident(),
        })
    }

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
    target: Option<ModuleNifLoadTarget>,
    permission: Option<crate::CodePermission>,
    cleanup_resources: Option<dreamvm_resources::NativeResourceSet>,
    cleanup_bound_resources: Option<Arc<dreamvm_resources::NativeResourceSet>>,
    interception: &'static crate::nif_interception::ModuleNifInterception,
}

impl ModuleNifLoadAttempt {
    /// Retire permission and retained callback owners outside registry guards.
    /// The first cleanup panic is returned; subsequent incidents are contained.
    ///
    /// # Errors
    ///
    /// Returns the first panic payload from retained-owner cleanup or permission
    /// release. Remaining owners are still retired under containment.
    pub fn retire(mut self) -> std::thread::Result<()> {
        self.retire_inner()
    }

    fn retire_inner(&mut self) -> std::thread::Result<()> {
        let mut first = None;
        let permission = self.permission.take();
        for incident in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.target.take()))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.cleanup_resources.take())
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.cleanup_bound_resources.take())
            })),
        ]
        .into_iter()
        .filter_map(Result::err)
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::code_permission::retire_incident_contained(incident);
            }
        }
        if let Some(permission) = permission
            && let Err(incident) = permission.release()
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::code_permission::retire_incident_contained(incident);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// BEAM module whose exact generation this attempt targets.
    pub fn module(&self) -> &'static str {
        self.interception.module
    }

    /// Linked native crate that owns the registration inventory.
    pub fn native_impl(&self) -> &'static str {
        self.interception.native_impl
    }

    /// Optional source-free Rustler load callback for selected execution.
    pub fn selected_load_callback(
        &self,
    ) -> Option<crate::nif_interception::SelectedModuleNifLoadCallback> {
        crate::nif_interception::selected_module_load_callback(self.interception)
    }
}

impl Drop for ModuleNifLoadAttempt {
    fn drop(&mut self) {
        if let Err(incident) = self.retire_inner() {
            crate::code_permission::retire_incident_contained(incident);
        }
    }
}

/// NIF finalization result with its out-of-lock cleanup owner.
#[doc(hidden)]
#[must_use = "finalization owners must retire outside registry guards"]
pub struct ModuleNifLoadCompletion {
    result: Result<(), ModuleNifFinalizeError>,
    attempt: ModuleNifLoadAttempt,
}

impl ModuleNifLoadCompletion {
    /// Separate publication outcome from the retained permission and resources.
    pub fn into_parts(self) -> (Result<(), ModuleNifFinalizeError>, ModuleNifLoadAttempt) {
        (self.result, self.attempt)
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
    failure: ModuleActivationBatchReservationFailure,
    requested: Vec<(Arc<DreamModule>, LoadedModuleInfo, Option<LoadedFilename>)>,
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
}

/// Rejected single-module stage retaining every prepared owner for
/// destruction after the CodeServer lock is released.
#[doc(hidden)]
#[must_use = "retain this rejection until after releasing the code-server lock"]
pub struct StageActivatedRejection {
    error: StageModuleInvariantError,
    _candidate: PreparedActivatedModuleCandidate,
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
    error: StageModuleInvariantError,
    _candidate: PreparedActivatedModuleCandidate,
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
    error: StageModuleInvariantError,
    _batch: PreparedActivatedModuleBatchCandidate,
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
    code_permission: Arc<crate::code_permission::CodePermissionGate>,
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
    /// DREAM's boot owner lowers the complete installed ERTS cohort, records
    /// this classification, and publishes executable current plus scheduler
    /// dispatch before admitting BEAM execution. The set remains the reporting
    /// authority for the `preloaded` filename and `all_loaded/0` identity.
    ///
    /// Populated at startup by the scheduler from the installed or embedded
    /// ERTS preload cohort selected for this runtime.
    preloaded_set: HashSet<Atom>,

    /// The native NIF-package interceptions observed at load, keyed by package
    /// (`crate::nif_interception::NifInterception::package`).
    ///
    /// Populated when an intercepted module's `.beam` commits: the
    /// interception is announced once and recorded here for introspection via
    /// [`CodeServer::observed_nif_interceptions`].
    observed_nif_interceptions: HashSet<&'static str>,
    boot_loaded: Vec<RecordedBootLoad>,
    boot_load_plan: Vec<BootLoadPosition>,
    boot_load_cursor: usize,
    next_boot_load_group: Option<u64>,
    boot_loaded_claim: Option<u64>,
    next_boot_loaded_claim: Option<u64>,
}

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
    server: u64,
    generation: NonZeroU64,
    entries: Vec<RecordedBootLoad>,
}

/// An exclusive, nondestructive claim of the current boot-loaded prefix.
#[must_use = "a boot-loaded claim must commit or cancel"]
pub struct BootLoadedClaim {
    server: u64,
    generation: u64,
    entries: Vec<RecordedBootLoad>,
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
    server: u64,
    module: Atom,
    group: u64,
    ordinal: usize,
}

#[derive(Clone)]
struct RecordedBootLoad {
    entry: Arc<BootLoadedEntry>,
    group: u64,
    ordinal: usize,
    singleton: bool,
}

impl CodeServer {
    /// Install the actual boot script's prim-load positions before admission.
    /// Existing fetch claims and notifications keep their earlier identities.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if the position count overflows or storage cannot
    /// be reserved, or `GenerationExhausted` if a load-group identity is
    /// unavailable. Rejection leaves the installed plan and cursor unchanged.
    pub fn prepare_boot_load_plan(
        &mut self,
        script: &crate::BootScript,
    ) -> Result<(), BootLoadedRejection> {
        let count = script
            .instructions
            .iter()
            .try_fold(0usize, |count, instruction| match instruction {
                crate::BootInstruction::PrimLoad(modules) => count.checked_add(modules.len()),
                _ => Some(count),
            })
            .ok_or(BootLoadedRejection::Allocation)?;
        let mut plan = Vec::new();
        plan.try_reserve_exact(count)
            .map_err(|_| BootLoadedRejection::Allocation)?;
        let mut next = self.next_boot_load_group;
        for instruction in &script.instructions {
            if let crate::BootInstruction::PrimLoad(modules) = instruction {
                let group = next.ok_or(BootLoadedRejection::GenerationExhausted)?;
                next = group.checked_add(1);
                for (ordinal, module) in modules.iter().enumerate() {
                    plan.push(BootLoadPosition {
                        server: self.code_server_id,
                        module: module.clone(),
                        group,
                        ordinal,
                    });
                }
            }
        }
        self.boot_load_plan = plan;
        self.boot_load_cursor = 0;
        self.next_boot_load_group = next;
        Ok(())
    }

    /// Consume one exact script position, including already-loaded requests.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the next script position is absent or names a
    /// different module. Rejection does not advance the cursor.
    pub fn admit_boot_load_position(
        &mut self,
        module: &Atom,
    ) -> Result<BootLoadPosition, BootLoadedRejection> {
        let position = self
            .boot_load_plan
            .get(self.boot_load_cursor)
            .filter(|position| &position.module == module)
            .ok_or(BootLoadedRejection::Invariant)?
            .clone();
        self.boot_load_cursor += 1;
        Ok(position)
    }

    /// Prepare a successful boot-origin load notification before publication.
    /// Only the exact pending generation's filesystem source produces notices.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the token and position do not identify this
    /// registry's exact pending module generation, or `Allocation` if filename
    /// or notification storage cannot be reserved. No notice is published on
    /// rejection. A pending generation without a filesystem path returns `None`.
    pub fn prepare_boot_loaded_notification(
        &mut self,
        token: &StagedModuleToken,
        position: &BootLoadPosition,
    ) -> Result<Option<BootLoadedNotification>, BootLoadedRejection> {
        if token.code_server_id != self.code_server_id
            || position.server != self.code_server_id
            || token.module() != &position.module
        {
            return Err(BootLoadedRejection::Invariant);
        }
        let module = token.module();
        let pending = self
            .modules
            .get(module)
            .and_then(|entry| entry.pending.as_ref())
            .filter(|pending| pending.generation == token.generation)
            .ok_or(BootLoadedRejection::Invariant)?;
        let Some(LoadedFilename::Path(path)) = pending.source_path.as_ref() else {
            return Ok(None);
        };
        let on_load = pending.on_load.is_some();
        let mut filename = std::ffi::OsString::new();
        filename
            .try_reserve_exact(path.as_os_str().len())
            .map_err(|_| BootLoadedRejection::Allocation)?;
        filename.push(path.as_os_str());
        let entry = Arc::new(BootLoadedEntry {
            module: module.clone(),
            filename: PathBuf::from(filename),
        });
        let count = if on_load { 2 } else { 1 };
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|_| BootLoadedRejection::Allocation)?;
        self.boot_loaded
            .try_reserve(count)
            .map_err(|_| BootLoadedRejection::Allocation)?;
        entries.push(RecordedBootLoad {
            entry: Arc::clone(&entry),
            group: position.group,
            ordinal: position.ordinal,
            singleton: false,
        });
        if on_load {
            // init:do_load_modules announces the initial cohort; load_rest then
            // announces each successfully completed on-load member separately.
            entries.push(RecordedBootLoad {
                entry,
                group: position.group,
                ordinal: position.ordinal,
                singleton: true,
            });
        }
        Ok(Some(BootLoadedNotification {
            server: self.code_server_id,
            generation: token.generation,
            entries,
        }))
    }

    /// Publish preallocated notices under the same module-publication lock.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the notice belongs to another registry, is empty,
    /// does not name the current callable generation, or lacks reserved storage.
    /// Rejection publishes no notification.
    pub fn commit_boot_loaded_notification(
        &mut self,
        notice: BootLoadedNotification,
    ) -> Result<(), BootLoadedRejection> {
        if notice.server != self.code_server_id
            || notice.entries.is_empty()
            || self
                .modules
                .get(&notice.entries[0].entry.module)
                .and_then(|entry| entry.callable.as_ref())
                .is_none_or(|callable| callable.identity.generation != notice.generation)
            || self.boot_loaded.capacity() - self.boot_loaded.len() < notice.entries.len()
        {
            return Err(BootLoadedRejection::Invariant);
        }
        self.boot_loaded.extend(notice.entries);
        Ok(())
    }

    /// Claim the exact current prefix without removing any notification.
    /// Concurrent publication can append entries while this claim is retained.
    ///
    /// # Errors
    ///
    /// Returns `Busy` while another claim is retained, `GenerationExhausted`
    /// when no claim identity remains, or `Allocation` if the retained prefix
    /// cannot be reserved. Rejection leaves notifications and claim state intact.
    pub fn claim_boot_loaded(&mut self) -> Result<BootLoadedClaim, BootLoadedRejection> {
        if self.boot_loaded_claim.is_some() {
            return Err(BootLoadedRejection::Busy);
        }
        let generation = self
            .next_boot_loaded_claim
            .ok_or(BootLoadedRejection::GenerationExhausted)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(self.boot_loaded.len())
            .map_err(|_| BootLoadedRejection::Allocation)?;
        entries.extend(self.boot_loaded.iter().cloned());
        // Only scalar script positions are compared. No execution words or
        // arbitrary term graph is read while the registry is locked.
        entries.sort_unstable_by(|left, right| {
            right
                .group
                .cmp(&left.group)
                .then_with(|| right.singleton.cmp(&left.singleton))
                .then_with(|| {
                    if left.singleton {
                        right.ordinal.cmp(&left.ordinal)
                    } else {
                        left.ordinal.cmp(&right.ordinal)
                    }
                })
        });
        self.next_boot_loaded_claim = generation.checked_add(1);
        self.boot_loaded_claim = Some(generation);
        Ok(BootLoadedClaim {
            server: self.code_server_id,
            generation,
            entries,
        })
    }

    /// Clear only the claimed prefix after its process result publishes.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the claim belongs to another registry, is not
    /// the current claim, or exceeds the retained notification count. Rejection
    /// leaves the notifications and current claim unchanged.
    pub fn commit_boot_loaded_claim(
        &mut self,
        claim: BootLoadedClaim,
    ) -> Result<(), BootLoadedRejection> {
        if claim.server != self.code_server_id
            || self.boot_loaded_claim != Some(claim.generation)
            || claim.entries.len() > self.boot_loaded.len()
        {
            return Err(BootLoadedRejection::Invariant);
        }
        self.boot_loaded.drain(..claim.entries.len());
        self.boot_loaded_claim = None;
        Ok(())
    }

    /// Cancel a claim without discarding any successful boot notification.
    ///
    /// # Errors
    ///
    /// Returns `Invariant` if the claim does not identify this registry's
    /// current claim. Rejection leaves that claim and all notifications intact.
    pub fn cancel_boot_loaded_claim(
        &mut self,
        claim: BootLoadedClaim,
    ) -> Result<(), BootLoadedRejection> {
        if claim.server != self.code_server_id || self.boot_loaded_claim != Some(claim.generation) {
            return Err(BootLoadedRejection::Invariant);
        }
        self.boot_loaded_claim = None;
        Ok(())
    }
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
            code_permission: Arc::default(),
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
            boot_loaded: Vec::new(),
            boot_load_plan: Vec::new(),
            boot_load_cursor: 0,
            next_boot_load_group: Some(1),
            boot_loaded_claim: None,
            next_boot_loaded_claim: Some(1),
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
        self.acquire_pending_on_load_for_token(&token)
    }

    /// Acquire the pending hook from the caller's exact retained staged token.
    /// A stale or foreign token cannot acquire a later same-named candidate.
    #[doc(hidden)]
    pub fn acquire_pending_on_load_for_token(
        &self,
        token: &StagedModuleToken,
    ) -> Result<PendingOnLoadExecutionLease, PendingModuleError> {
        self.acquire_pending_for_on_load(token)?;
        let name = &token.module;
        let pending = self
            .modules
            .get(name)
            .and_then(|entry| entry.pending.as_ref())
            .expect("an on-load token was derived from this pending candidate");
        if pending.on_load.is_none() {
            return Err(PendingModuleError::NoOnLoad {
                module: name.clone(),
            });
        }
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
        permission: &crate::CodePermission,
        name: &Atom,
    ) -> Result<(LoadResult, GenerationCommitReceipt), GenerationCommitError> {
        self.require_mutation_permission(permission)?;
        let token = self.pending_on_load_token(name)?;
        let mut tokens = vec![token];
        let (mut results, receipt) =
            self.commit_staged_modules_for_publication(permission, &mut tokens)?;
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
    /// Dropping the prepared owner aborts the still-pending cohort. The exact
    /// mutation permission remains borrowed through preparation and commit.
    /// Permission refusal preserves the caller's token vector unchanged;
    /// admitted preparation withdraws it before ordinary validation.
    #[doc(hidden)]
    pub fn prepare_staged_modules_for_publication<'a>(
        &'a mut self,
        permission: &'a crate::CodePermission,
        tokens: &mut Vec<StagedModuleToken>,
    ) -> Result<PreparedGenerationPublication<'a>, GenerationCommitError> {
        self.require_mutation_permission(permission)?;
        let tokens = std::mem::take(tokens);
        for token in &tokens {
            self.reconcile_abandoned_hard_purge(&token.module);
        }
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
            _permission: permission,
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
        permission: &crate::CodePermission,
        tokens: &mut Vec<StagedModuleToken>,
    ) -> Result<(Vec<LoadResult>, GenerationCommitReceipt), GenerationCommitError> {
        Ok(self
            .prepare_staged_modules_for_publication(permission, tokens)?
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
            entry.native_generation = Some(CommittedGenerationSeal {
                record,
                binding_open_issued: false,
            });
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
            entry.native_generation = Some(CommittedGenerationSeal {
                record,
                binding_open_issued: false,
            });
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

    /// Resolve and admit one rootless local-fun identity.
    ///
    /// Selected execution projects these two scalar fields from its resident
    /// fun descriptor without constructing the legacy owning fun value. The
    /// current generation is checked first; old is considered only when a
    /// distinct current generation does not own the logical fun identity.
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

    /// Try to own this code server's exclusive out-of-lock permission.
    ///
    /// Busy admission consumes no source state. This inactive precursor is not
    /// enforced by canonical mutators until their complete permission join.
    #[doc(hidden)]
    pub fn try_code_permission(
        &self,
        purpose: crate::CodePermissionPurpose,
    ) -> crate::CodePermissionAdmission {
        if self.closed {
            return crate::CodePermissionAdmission::Closed;
        }
        self.code_permission.try_acquire(purpose)
    }

    /// Check that a retained permission belongs to this exact code server.
    #[doc(hidden)]
    #[must_use]
    pub fn owns_code_permission(&self, permission: &crate::CodePermission) -> bool {
        !self.closed && permission.belongs_to(&self.code_permission)
    }

    fn require_mutation_permission(
        &self,
        permission: &crate::CodePermission,
    ) -> Result<(), crate::CodePermissionRejection> {
        if self.closed {
            return Err(crate::CodePermissionRejection::Closed);
        }
        if !permission.belongs_to(&self.code_permission) {
            return Err(crate::CodePermissionRejection::ForeignPermission);
        }
        if permission.purpose() != crate::CodePermissionPurpose::Mutation {
            return Err(crate::CodePermissionRejection::WrongPurpose);
        }
        Ok(())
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

    /// Reserve one module's mutation lane for out-of-lock VM activation.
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
                if entry.effective_pending_present() {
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
                if entry.effective_purge_blocks_activation()
                    || entry.curr.is_some() && entry.effective_old_present()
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
    /// Exact permission refusal preserves the caller's token. Admitted commit
    /// consumes it and retains the ordinary candidate-abort behavior on failure.
    pub fn commit_staged_module(
        &mut self,
        permission: &crate::CodePermission,
        token: &mut Option<StagedModuleToken>,
    ) -> Result<LoadResult, GenerationCommitError> {
        self.require_mutation_permission(permission)?;
        let token = token.take().ok_or(GenerationCommitError::MissingToken)?;
        self.reconcile_abandoned_hard_purge(&token.module);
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
            return Err(error.into());
        }
        self.observed_nif_interceptions.reserve(1);
        let mut prepared = self.prepare_staged_module_metadata(&token);
        if let Err(error) = self.publish_staged_module_resource_types(&token, &mut prepared) {
            let _ = self.abort_staged_module_ref(&token);
            return Err(error.into());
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

    /// Whether a new activation of `name` could publish without a preceding
    /// purge or pending-candidate finalization.
    ///
    /// This is the purge-state probe the cluster-reload coordinator needs at
    /// *prepare* time so that a `prepared` vote implies the per-node commit can
    /// install. A module that is unregistered, holds only a `curr`, or holds
    /// only a deleted `old` generation can load. A pending candidate or two
    /// occupied callable slots make activation reservation reject the load.
    ///
    /// This is the pure-predicate version of OTP's `code_server` prepare-old
    /// branch, which returns `{error, not_purged}` when preparing a new
    /// generation would require a third callable slot.
    pub fn can_load(&self, name: &Atom) -> bool {
        match self.modules.get(name) {
            None => true,
            Some(entry) => {
                !(entry
                    .activation_reservation
                    .as_ref()
                    .is_some_and(|reservation| reservation.control.resolution().is_none())
                    || entry.effective_pending_present()
                    || entry
                        .callable_old
                        .as_ref()
                        .is_some_and(|old| old.is_retiring() && old.has_live_leases())
                    || (entry.curr.is_some() && self.has_old_code(name)))
            }
        }
    }

    /// Classify canonical load-binary staging before sticky validation.
    #[doc(hidden)]
    pub fn load_binary_stage_state(&mut self, name: &Atom) -> LoadBinaryStageState {
        if let Some(retry) = self.probe_module_activation_retry(name) {
            return LoadBinaryStageState::ActivationReserved(retry);
        }
        let Some(entry) = self.modules.get(name) else {
            return LoadBinaryStageState::Ready;
        };
        if entry.effective_pending_present() {
            return LoadBinaryStageState::PendingCandidate;
        }
        match entry.effective_old().1 {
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
            Some(old) if old.is_retiring() && old.has_live_leases() => {
                LoadBinaryStageState::PurgeRetiring
            }
            _ if entry.curr.is_some() && entry.effective_old_present() => {
                LoadBinaryStageState::OccupiedOld
            }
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
    /// Only a started attempt takes the exact mutation permission. Refusal and
    /// nonstarted outcomes retain the caller's permission unchanged.
    #[doc(hidden)]
    pub fn begin_module_nif_load(
        &mut self,
        permission: &mut Option<crate::CodePermission>,
        caller: &ActivatedExecutionModule,
    ) -> Result<ModuleNifLoadResult, crate::CodePermissionRejection> {
        self.require_mutation_permission(
            permission
                .as_ref()
                .ok_or(crate::CodePermissionRejection::ForeignPermission)?,
        )?;
        use crate::nif_interception::{module_has_owned_native_surface, module_interception};

        let caller_module = caller.module().module_name();
        // Permission admission permits physical retirement before selecting
        // a predecessor NIF binding or opening new same-key resource types.
        self.reconcile_abandoned_hard_purge(caller_module);
        if let Some(retry) = self.probe_module_activation_retry(caller_module) {
            return Ok(ModuleNifLoadResult::ActivationReserved(retry));
        }
        let module = caller_module.as_str();
        let Some(interception) = module_interception(module) else {
            return Ok(ModuleNifLoadResult::NotIntercepted);
        };
        if !module_has_owned_native_surface(interception) {
            return Ok(ModuleNifLoadResult::UnsupportedEmptyRegistration);
        }

        let attempt_id = self.next_module_nif_attempt;
        self.next_module_nif_attempt = self
            .next_module_nif_attempt
            .checked_add(1)
            .expect("one code server cannot begin u64::MAX module NIF loads");

        let Some(entry) = self.modules.get_mut(caller.module().module_name()) else {
            return Ok(ModuleNifLoadResult::UnknownGeneration);
        };

        if entry
            .old
            .as_deref()
            .is_some_and(|old| std::ptr::eq(old, caller))
        {
            return Ok(ModuleNifLoadResult::OldCode);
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
            return Ok(ModuleNifLoadResult::UnknownGeneration);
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
                return Ok(ModuleNifLoadResult::Reload);
            }
            if predecessor_has_nif {
                return Ok(ModuleNifLoadResult::Upgrade);
            }
            let generation = pending.generation;
            pending.nif = Some(ModuleNifBinding::Loading { attempt_id });
            return Ok(ModuleNifLoadResult::Started(ModuleNifLoadAttempt {
                module: caller.module().module_name().clone(),
                code_server_id: self.code_server_id,
                attempt_id,
                target: Some(ModuleNifLoadTarget::Pending { generation }),
                permission: permission.take(),
                cleanup_resources: None,
                cleanup_bound_resources: None,
                interception,
            }));
        }

        if caller_is_current {
            if entry.nif.is_some() {
                return Ok(ModuleNifLoadResult::Reload);
            }
            if entry.nif_old.is_some() {
                return Ok(ModuleNifLoadResult::Upgrade);
            }
            entry.nif = Some(ModuleNifBinding::Loading { attempt_id });
            return Ok(ModuleNifLoadResult::Started(ModuleNifLoadAttempt {
                module: caller.module().module_name().clone(),
                code_server_id: self.code_server_id,
                attempt_id,
                target: Some(ModuleNifLoadTarget::Current {
                    module: entry
                        .curr
                        .as_ref()
                        .expect("caller was identified as current")
                        .clone(),
                }),
                permission: permission.take(),
                cleanup_resources: None,
                cleanup_bound_resources: None,
                interception,
            }));
        }

        // A pending caller cannot reach this branch because its slot was
        // observed above; keep the fallback loud if a transition invariant is
        // ever broken.
        Ok(ModuleNifLoadResult::UnknownGeneration)
    }

    /// Commit or roll back a callback result against its exact load attempt.
    ///
    /// The returned completion retains the attempt, permission and cleanup
    /// resources. Extract and retire its owner after releasing the registry guard.
    /// Closed or invalid permission refuses publication without consuming resources.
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
    ) -> ModuleNifLoadCompletion {
        let mut attempt = attempt;
        attempt.cleanup_resources = resources;
        let result = self.finalize_module_nif_load_inner(&mut attempt);
        ModuleNifLoadCompletion { result, attempt }
    }

    fn finalize_module_nif_load_inner(
        &mut self,
        attempt: &mut ModuleNifLoadAttempt,
    ) -> Result<(), ModuleNifFinalizeError> {
        self.require_mutation_permission(
            attempt
                .permission
                .as_ref()
                .ok_or(crate::CodePermissionRejection::ForeignPermission)?,
        )?;
        let resource_domain = Arc::clone(&self.native_resource_domain);
        let module = attempt.module.clone();
        let code_server_id = attempt.code_server_id;
        let attempt_id = attempt.attempt_id;
        let interception = attempt.interception;
        if code_server_id != self.code_server_id {
            return Err(ModuleNifFinalizeError::Stale { module });
        }
        let Some(entry) = self.modules.get_mut(&module) else {
            return Err(ModuleNifFinalizeError::Stale { module });
        };

        let (binding, publish_now) = match attempt
            .target
            .as_ref()
            .expect("load attempt retains its target")
        {
            ModuleNifLoadTarget::Pending { generation } => {
                let Some(pending) = entry.pending.as_mut() else {
                    return Err(ModuleNifFinalizeError::Stale { module });
                };
                if pending.generation != *generation {
                    return Err(ModuleNifFinalizeError::Stale { module });
                }
                (&mut pending.nif, false)
            }
            ModuleNifLoadTarget::Current { module: target } => {
                if !entry
                    .curr
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, target))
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

        let finalized_binding = match attempt.cleanup_resources.take() {
            Some(resources) => {
                let resources =
                    Arc::new(resources.bind_to_domain(resource_domain, interception.module));
                attempt.cleanup_bound_resources = Some(Arc::clone(&resources));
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
    /// The exact mutation permission is checked before any module state changes.
    /// Permission refusal leaves current, old and pending generations untouched.
    ///
    /// # Errors
    ///
    /// Returns a permission rejection if the server is closed or the token does
    /// not own this server's active mutation permission. No state is changed.
    pub fn delete_current(
        &mut self,
        permission: &crate::CodePermission,
        name: &Atom,
    ) -> Result<DeleteResult, crate::CodePermissionRejection> {
        self.require_mutation_permission(permission)?;
        if self.module_activation_is_reserved(name) {
            return Ok(DeleteResult::ActivationReserved);
        }
        self.reconcile_abandoned_hard_purge(name);
        let Some(entry) = self.modules.get_mut(name) else {
            return Ok(DeleteResult::NotLoaded);
        };
        if entry.old.is_some() {
            return Ok(DeleteResult::OldOccupied);
        }
        if entry.curr.is_none() {
            return Ok(DeleteResult::NotLoaded);
        }
        if entry.nif.as_ref().is_some_and(ModuleNifBinding::is_loading) {
            return Ok(DeleteResult::NifLoadInFlight);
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
        Ok(DeleteResult::Deleted)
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
    /// Permission refusal leaves both generations and their metadata untouched.
    ///
    /// # Errors
    ///
    /// Returns a permission rejection if the server is closed or the token does
    /// not own this server's active mutation permission. No state is changed.
    pub fn rollback_to_old(
        &mut self,
        permission: &crate::CodePermission,
        name: &Atom,
    ) -> Result<RollbackResult, crate::CodePermissionRejection> {
        self.require_mutation_permission(permission)?;
        if self.module_activation_is_reserved(name) {
            return Ok(RollbackResult::ActivationReserved);
        }
        self.reconcile_abandoned_hard_purge(name);
        let entry = match self.modules.get_mut(name) {
            Some(e) => e,
            None => return Ok(RollbackResult::NoPriorGeneration),
        };
        if entry.old.is_none() {
            return Ok(RollbackResult::NoPriorGeneration);
        }
        if matches!(
            entry.callable_old,
            Some(
                CallableOldGeneration::PurgePending { .. }
                    | CallableOldGeneration::PurgeKilling { .. }
            )
        ) {
            return Ok(RollbackResult::PurgeInProgress);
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
        Ok(RollbackResult::RolledBack)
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
    /// The preloaded check preserves reporting identity independently of the
    /// physical current slot. Normal runtime setup publishes current code for
    /// every preloaded name before BEAM execution, but failed boot assembly and
    /// focused registry tests may observe the classification by itself.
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
    /// Runtime boot uses this physical observation to verify that every
    /// classified preloaded module joined the initial callable publication.
    /// It deliberately remains distinct from reporting-only `is_loaded`.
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
        self.modules
            .get(name)
            .is_some_and(ModuleEntry::effective_old_present)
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
    /// DREAM's boot owner calls this after lowering the complete ERTS cohort
    /// and immediately before its one joined callable-and-dispatch publication.
    /// The classification makes `code:is_loaded/1` and `code:all_loaded/0`
    /// report correctly and supplies the `preloaded` source filename. OTP marks
    /// every preloaded module sticky as part of the same startup insert.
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
    /// Used by `code:all_loaded/0` to preserve the ERTS preload classification
    /// independently of ordinary source-path metadata.
    pub fn preloaded_names(&self) -> impl Iterator<Item = &Atom> {
        self.preloaded_set.iter()
    }

    /// Whether `name` is registered as an ERTS preloaded module.
    ///
    /// Used by `erlang:get_module_info/{1,2}` and code queries to preserve the
    /// ERTS-preloaded identity. Normal runtime setup also installs the exact
    /// executable owner in current and scheduler dispatch before BEAM runs.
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
    pub fn prepare_old_callable_purge(
        &mut self,
        permission: &crate::CodePermission,
        name: &Atom,
    ) -> Result<PrepareCallablePurge, crate::CodePermissionRejection> {
        self.require_mutation_permission(permission)?;
        if let Some(retry) = self.probe_module_activation_retry(name) {
            return Ok(PrepareCallablePurge::ActivationReserved(retry));
        }
        self.reconcile_abandoned_hard_purge(name);
        let Some(entry) = self.modules.get(name) else {
            return Ok(PrepareCallablePurge::NoOldGeneration);
        };
        let Some(old) = entry.callable_old.as_ref() else {
            return Ok(PrepareCallablePurge::NoOldGeneration);
        };
        match old {
            CallableOldGeneration::PurgeKilling { control, .. } => {
                return Ok(PrepareCallablePurge::AlreadyKilling(
                    CallableGenerationRetry {
                        resolution: control.resolution.subscribe(),
                        control: Arc::clone(control),
                    },
                ));
            }
            CallableOldGeneration::PurgePending { control, .. } if control.current().is_none() => {
                return Ok(PrepareCallablePurge::AlreadyPending(
                    CallableGenerationRetry {
                        resolution: control.resolution.subscribe(),
                        control: Arc::clone(control),
                    },
                ));
            }
            _ => {}
        }
        let Some(attempt) = self.callable_purge_attempt.issue() else {
            return Ok(PrepareCallablePurge::AttemptIdentityExhausted);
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
                return Ok(pending);
            }
        };
        let generation = record.identity.generation;
        let control = Arc::new(CallablePurgeControl::new());
        if let Some(record) = &entry.native_generation_record_old {
            record.invalidate_binding_admission();
        }
        entry.callable_old = Some(CallableOldGeneration::PurgePending {
            record,
            attempt,
            control: Arc::clone(&control),
        });
        Ok(PrepareCallablePurge::Prepared(CallablePurgeToken {
            module: name.clone(),
            code_server,
            generation,
            attempt,
            control,
        }))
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
        permission: &crate::CodePermission,
        name: &Atom,
    ) -> Result<CallablePurgeToken, PrepareFailedOnLoadPurgeError> {
        self.require_mutation_permission(permission)?;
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
        if let Some(record) = &entry.native_generation_record_old {
            record.invalidate_binding_admission();
        }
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
    /// Permission refusal preserves the token; admitted validation consumes it.
    #[doc(hidden)]
    pub fn abort_old_callable_purge(
        &mut self,
        permission: &crate::CodePermission,
        token: &mut Option<CallablePurgeToken>,
    ) -> Result<(), CallablePurgeTokenError> {
        self.require_mutation_permission(permission)?;
        let token = token.take().ok_or(CallablePurgeTokenError::MissingToken)?;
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
    /// Permission refusal preserves the token; admitted validation consumes it.
    #[doc(hidden)]
    pub fn complete_old_callable_purge(
        &mut self,
        permission: &crate::CodePermission,
        token: &mut Option<CallablePurgeToken>,
    ) -> Result<(), CallablePurgeTokenError> {
        self.require_mutation_permission(permission)?;
        let token = token.take().ok_or(CallablePurgeTokenError::MissingToken)?;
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
        let permission = match self.try_code_permission(crate::CodePermissionPurpose::Mutation) {
            crate::CodePermissionAdmission::Acquired(permission) => permission,
            crate::CodePermissionAdmission::Busy(_) => panic!("isolated test purge is uncontended"),
            crate::CodePermissionAdmission::Closed => panic!("test purge code server remains open"),
        };
        let result = match self
            .prepare_old_callable_purge(&permission, name)
            .expect("exact test mutation permission admits purge preparation")
        {
            PrepareCallablePurge::Prepared(token) => {
                self.complete_old_callable_purge(&permission, &mut Some(token))
            }
            PrepareCallablePurge::NoOldGeneration => Ok(()),
            other => panic!("a test purge must prepare or find no old slot: {other:?}"),
        };
        permission
            .release()
            .unwrap_or_else(|_| panic!("test purge permission cleanup must not panic"));
        result.expect("a test purge completes its exact prepared attempt");
    }

    /// Claim an exact pending attempt before the first hard-purge kill.
    ///
    /// The claim is serialized with rollback and publication under the code
    /// server mutex. Once claimed, dropping the token cannot reopen admission.
    #[doc(hidden)]
    pub fn claim_hard_callable_purge(
        &mut self,
        permission: &crate::CodePermission,
        token: &CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.require_mutation_permission(permission)?;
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
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "registry_activation_claim_tests.rs"]
mod activation_claim_tests;

#[path = "registry_native_binding.rs"]
mod native_binding;
pub use native_binding::{
    NativeGenerationAdmissionLease, NativeGenerationBindingClaim, NativeGenerationBindingRefusal,
    NativeGenerationBindingRejection,
};
