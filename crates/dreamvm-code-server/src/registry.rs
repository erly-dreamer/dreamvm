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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use dreamvm_process::RuntimeLiteralReleaseQueue;
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;

use crate::ActivatedExecutionModule;
use crate::nif_interception::NifInterception;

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

mod filename;
pub use filename::LoadedFilename;

mod links;
pub use links::{
    CallLinkPublicationGuard, CodeServerLinkDirectory, ExportLinkCell, ModuleLinkCell,
};

mod entry;
pub use entry::{
    ModuleEntry, ModuleNifLoadAttempt, ModuleNifLoadCompletion, PendingModule,
    PendingOnLoadExecutionLease, PendingOnLoadState, StagedModuleToken,
};
use entry::{ModuleNifBinding, OldGeneration, OnLoadWaitGuard};

mod activation;
#[cfg(test)]
use activation::resolve_module_activation_during_retry_probe;
pub use activation::{
    ActivatedModuleBatchClaim, ModuleActivationAtomImageError, ModuleActivationBatchClaim,
    ModuleActivationBatchPreparationFailure, ModuleActivationBatchPreparationRejection,
    ModuleActivationClaim, ModuleActivationFailure, ModuleActivationNotPrepared,
    ModuleActivationResolution, ModuleActivationRetry, PreparedActivatedModuleBatchCandidate,
    PreparedActivatedModuleCandidate,
};
use activation::{CodeServerVmDomain, ModuleActivationReservation};
pub(crate) use activation::{ModuleActivationBindingAuthority, ModuleActivationImage};

mod native_generation;
pub use native_generation::{
    CommittedGenerationLifecycle, CommittedGenerationSnapshot, GenerationCommitError,
    GenerationCommitReceipt, GenerationSealCompletion, GenerationSealError,
    PreparedGenerationPublication,
};
use native_generation::{CommittedGenerationSeal, GenerationRecord, NativeGenerationAuthority};

mod callable;
pub use callable::{
    CallableGenerationAdmission, CallableGenerationLease, CallableGenerationLifecycle,
    CallableGenerationObserver, CallableGenerationRetry, CallableGenerationSnapshot,
    CallablePurgeResolution, CallablePurgeToken, CallablePurgeTokenError, OldCodeScanIdentity,
    PrepareCallablePurge, PrepareFailedOnLoadPurgeError,
};
use callable::{
    CallableGenerationIdentity, CallableGenerationRecord, CallableOldGeneration,
    CallablePurgeControl, SavedOldGeneration,
};

mod results;
pub use results::{
    CompleteActivatedDirectRejection, DeleteResult, LoadBinaryStageState, LoadResult,
    ModuleActivationBatchReservationFailure, ModuleActivationBatchReservationRejection,
    ModuleNifFinalizeError, ModuleNifLoadResult, ModuleSnapshot, PendingModuleError,
    RollbackResult, StageActivatedBatchRejection, StageActivatedRejection, StageModuleError,
    StageModuleInvariantError,
};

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
/// execution owners with small [`dreamvm_loader::LoadedModuleInfo`] values. Under the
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
    links: Arc<CodeServerLinkDirectory>,
    /// The actual runtime release owner, absent for standalone copy-only use.
    literal_release_queue: Option<Arc<RuntimeLiteralReleaseQueue>>,
    /// Map from module name atom to entry (current + old + pending).
    modules: HashMap<Atom, ModuleEntry>,

    /// Advanced, with release ordering, after every write to a module entry's
    /// callable record. A cache of resolved remote calls compares it to decide
    /// whether a remembered target can still be current.
    callable_epoch: Arc<AtomicU64>,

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

mod boot_loaded;
use boot_loaded::RecordedBootLoad;
pub use boot_loaded::{
    BootLoadPosition, BootLoadedClaim, BootLoadedEntry, BootLoadedNotification, BootLoadedRejection,
};

/// Lock-free handle that advances the VM callable epoch and every allocated
/// per-module epoch on a trace-pattern code barrier.
#[doc(hidden)]
#[derive(Clone)]
pub struct CodeTraceBarrier {
    callable_epoch: Arc<AtomicU64>,
    links: Arc<CodeServerLinkDirectory>,
}

impl CodeTraceBarrier {
    /// Advance the VM-wide callable epoch and every allocated per-module epoch.
    pub fn bump(&self) {
        self.callable_epoch.fetch_add(1, Ordering::Release);
        self.links.bump_all_module_epochs();
    }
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
        for entry in self.modules.values_mut() {
            drop(entry.curr_literal_publisher.take());
            if let Some(pending) = &mut entry.pending {
                drop(pending.literal_publisher.take());
            }
            if let Some(old) = &mut entry.old {
                drop(old.literal_publisher.take());
            }
            if let Some(saved) = &mut entry.saved_old_during_on_load_purge
                && let Some(old) = &mut saved.old
            {
                drop(old.literal_publisher.take());
            }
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
            links: Arc::default(),
            literal_release_queue: None,
            callable_epoch: Arc::new(AtomicU64::new(0)),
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

    /// Make this server advance `epoch` instead of its own.
    ///
    /// The scheduler hands the server the VM's code-load epoch so one counter
    /// answers "did the code a call resolves to change". Only valid before the
    /// first module enters the registry, because entries clone the handle when
    /// they are created.
    ///
    /// # Panics
    ///
    /// Panics if a module entry already exists.
    #[doc(hidden)]
    #[must_use]
    pub fn with_callable_epoch(mut self, epoch: Arc<AtomicU64>) -> Self {
        assert!(
            self.modules.is_empty(),
            "the callable epoch is chosen before any module is registered"
        );
        self.callable_epoch = epoch;
        self
    }

    /// Attach the shared runtime release owner before the first module is staged.
    #[doc(hidden)]
    #[must_use]
    pub fn with_literal_release_queue(mut self, queue: Arc<RuntimeLiteralReleaseQueue>) -> Self {
        assert!(
            self.modules.is_empty(),
            "literal release custody is selected before module publication"
        );
        self.literal_release_queue = Some(queue);
        self
    }

    /// The epoch advanced after every change to what a module name resolves to.
    #[doc(hidden)]
    #[must_use]
    pub fn callable_epoch(&self) -> &Arc<AtomicU64> {
        &self.callable_epoch
    }

    /// Borrow or allocate the permanent per-module epoch counter for `name`.
    #[doc(hidden)]
    #[must_use]
    pub fn module_epoch(&self, name: &Atom) -> Arc<AtomicU64> {
        self.links.module_epoch(name)
    }

    /// Borrow this code server's permanent link directory.
    #[doc(hidden)]
    #[must_use]
    pub fn link_directory(&self) -> &Arc<CodeServerLinkDirectory> {
        &self.links
    }

    /// Advance the VM-wide callable epoch and every allocated per-module epoch
    /// on a trace-pattern code barrier so active native regions in every module
    /// observe new trace patterns.
    #[doc(hidden)]
    pub fn bump_trace_barrier(&self) {
        self.callable_epoch.fetch_add(1, Ordering::Release);
        self.links.bump_all_module_epochs();
    }

    /// Return a lock-free trace-barrier handle sharing this code server's
    /// callable epoch and permanent per-module epoch directory.
    #[doc(hidden)]
    #[must_use]
    pub fn trace_code_barrier_handle(&self) -> CodeTraceBarrier {
        CodeTraceBarrier {
            callable_epoch: Arc::clone(&self.callable_epoch),
            links: Arc::clone(&self.links),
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
    ) -> Result<&Arc<ActivatedExecutionModule>, PendingModuleError> {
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
        Ok(&pending.module)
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
        self.validate_staged_publication_token(token).cloned()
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
        pending.complete_on_load_wait();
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
        if let Some(record) = entry.callable()
            && record.module.module().owns_local_fun(digest)
        {
            return CallableGenerationAdmission::Callable(CallableGenerationLease {
                record: Arc::clone(record),
            });
        }
        if let Some(old) = entry.old_callable()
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
        let record = self.modules.get(name)?.callable()?;
        Some(CallableGenerationLease {
            record: Arc::clone(record),
        })
    }

    /// Return the candidate awaiting an `on_load` decision for `name`.
    ///
    /// This query is intentionally separate from [`Self::current_module`]: a
    /// pending candidate is not callable and does not make `is_loaded` true.
    pub fn pending_module(&self, name: &Atom) -> Option<&PendingModule> {
        self.modules.get(name)?.pending.as_ref()
    }

    /// Return a retry handle if the module is currently undergoing its first-load `on_load` execution.
    ///
    /// Concurrent callers park on this handle until the candidate either commits (becoming current)
    /// or fails/aborts (raising undef).
    #[must_use]
    pub fn first_load_on_load_retry(&self, name: &Atom) -> Option<CallableGenerationRetry> {
        if self.is_preloaded(name) {
            return None;
        }
        let entry = self.modules.get(name)?;
        if entry.curr.is_some() {
            return None;
        }
        let pending = entry.pending.as_ref()?;
        if !matches!(pending.on_load, Some(PendingOnLoadState::AwaitingResult)) {
            return None;
        }
        pending.on_load_wait.retry()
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
    pub(super) fn record_nif_interception(
        &mut self,
        entry: &'static NifInterception,
        module: &str,
        vsn: Option<&str>,
    ) {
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
        // carries a checkable `-vsn`; an implicit MD5 vsn stays silent.
        if let Some(vsn) = vsn
            && entry.verified_against.is_drift(vsn)
        {
            tracing::warn!(
                package = entry.package,
                module,
                loaded_vsn = vsn,
                verified_against = entry.verified_against.provenance,
                "Native NIF interception: loaded module version differs from the \
                 verified version; native kernels may not match this \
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
                        .old_callable()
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
        match entry.effective_old().map(|old| &old.callable) {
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
        entry.demote_current();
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
        let _publication = self.links.suspend_admission();
        if self.module_activation_is_reserved(name) {
            return Ok(RollbackResult::ActivationReserved);
        }
        self.reconcile_abandoned_hard_purge(name);
        let entry = match self.modules.get_mut(name) {
            Some(e) => e,
            None => return Ok(RollbackResult::NoPriorGeneration),
        };
        let Some(old) = entry.old.take() else {
            return Ok(RollbackResult::NoPriorGeneration);
        };
        if matches!(
            old.callable,
            CallableOldGeneration::PurgePending { .. } | CallableOldGeneration::PurgeKilling { .. }
        ) {
            entry.old = Some(old);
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
        entry.set_callable(None);
        let OldGeneration {
            callable,
            info,
            source_path,
            nif,
            native_generation_record,
            native_generation,
            literal_publisher,
        } = old;
        drop(entry.curr_literal_publisher.take());
        let record = callable.restore_to_current();
        entry.curr = Some(Arc::clone(&record.module));
        entry.curr_literal_publisher = literal_publisher;
        entry.set_callable(Some(record));
        entry.info = Some(info);
        entry.source_path = source_path;
        entry.nif = nif;
        entry.native_generation_record = native_generation_record;
        entry.native_generation = native_generation.and_then(|seal| {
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
            identity: self.modules.get(name)?.old_callable()?.record().identity,
            module: Arc::clone(self.modules.get(name)?.old.as_ref()?.module()),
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

    /// Refresh line breakpoint instrumentation on all activated modules.
    pub fn refresh_activated_debugger_instrumentation(&self, instrumented: bool) {
        for entry in self.modules.values() {
            if let Some(curr) = &entry.curr {
                curr.set_line_breakpoint_instrumented(instrumented);
            }
            if let Some(old) = &entry.old {
                old.module().set_line_breakpoint_instrumented(instrumented);
            }
            if let Some(pending) = &entry.pending {
                pending
                    .module
                    .set_line_breakpoint_instrumented(instrumented);
            }
        }
    }

    /// Refresh coverage mode on all activated modules.
    pub fn refresh_activated_coverage_mode(&self, mode: dreamvm_term::CoverageMode) {
        for entry in self.modules.values() {
            if let Some(curr) = &entry.curr {
                curr.configure_coverage_mode(mode);
            }
            if let Some(old) = &entry.old {
                old.module().configure_coverage_mode(mode);
            }
            if let Some(pending) = &entry.pending {
                pending.module.configure_coverage_mode(mode);
            }
        }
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
            let old_is_resident = entry.effective_old_present();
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
            let old_size_bytes =
                old_is_resident
                    .then_some(entry.old.as_ref())
                    .flatten()
                    .map(|old| {
                        (old.module().module().instructions.len() * std::mem::size_of::<usize>())
                            as u64
                    });
            out.push(ModuleSnapshot {
                name,
                current_size_bytes,
                old_size_bytes,
            });
        }
        out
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

impl CodeServer {
    /// Defer lock-free call admission through a joined scheduler publication.
    ///
    /// Retain this scope while holding the registry writer, until dispatch and
    /// trace registration join callable current. Readers fall back to the
    /// canonical registry lock; existing execution leases remain valid.
    #[doc(hidden)]
    pub fn suspend_call_link_admission(&mut self) -> CallLinkPublicationGuard {
        self.links.suspend_admission()
    }
}
