//! Module entries, pending candidates, and NIF binding state.

use std::num::NonZeroU64;
use std::sync::Arc;

use dreamvm_loader::LoadedModuleInfo;
use erly_symbols::Atom;

use crate::ActivatedExecutionModule;

use super::*;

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
    pub(super) module: Arc<ActivatedExecutionModule>,
    /// Exact callable-generation record shared with every pending hook lease
    /// and later moved unchanged into current publication or failed purge.
    pub(super) callable: Arc<CallableGenerationRecord>,
    pub(super) info: LoadedModuleInfo,
    pub(super) source_path: Option<LoadedFilename>,
    /// Module-keyed Rustler registration attached to this exact candidate.
    ///
    /// The declaration inventory is process-wide and immutable; whether it has
    /// been loaded is VM-local generation state and therefore travels with the
    /// candidate through commit or abort.
    pub(super) nif: Option<ModuleNifBinding>,
    pub(super) generation: NonZeroU64,
    pub(super) on_load: Option<PendingOnLoadState>,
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
    pub(super) record: Arc<CallableGenerationRecord>,
    pub(super) entry_ip: usize,
    pub(super) code_server_id: u64,
    pub(super) generation: NonZeroU64,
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
    pub(super) module: Atom,
    pub(super) code_server_id: u64,
    pub(super) generation: NonZeroU64,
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
    pub(super) curr: Option<Arc<ActivatedExecutionModule>>,
    /// Old generation awaiting purge.
    pub(super) old: Option<Arc<ActivatedExecutionModule>>,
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
    pub(super) nif: Option<ModuleNifBinding>,
    /// Module-keyed Rustler registration loaded for `old`.
    pub(super) nif_old: Option<ModuleNifBinding>,
    /// Exact code-server-owned native record for `curr`, including a prepared
    /// record whose sole receipt has not reached the postcommit seal point.
    pub(super) native_generation_record: Option<Arc<GenerationRecord>>,
    /// Exact native record retained with `old`.
    pub(super) native_generation_record_old: Option<Arc<GenerationRecord>>,
    /// Sole unissued native generation capability for `curr`, when this VM
    /// has a native-code service and the complete publication transaction
    /// reached its postcommit seal point.
    pub(super) native_generation: Option<CommittedGenerationSeal>,
    /// Native generation capability retained with the exact `old` module.
    pub(super) native_generation_old: Option<CommittedGenerationSeal>,
    /// Sole callable authority for the exact `curr` generation.
    ///
    /// Unlike the native seal this exists in every VM, including one with no
    /// native-code service: interpreter execution is what it admits. It is
    /// moved, never re-minted, when the generation changes slot, and
    /// dropping it retires the generation, so an entry or code server that
    /// goes away cannot leave callable authority behind.
    pub(super) callable: Option<Arc<CallableGenerationRecord>>,
    /// Callable authority retained with the exact `old` module.
    pub(super) callable_old: Option<CallableOldGeneration>,
    /// Candidate generation awaiting an `on_load` decision.
    ///
    /// Kept private so callers cannot publish or discard a candidate without
    /// using the code server's stage/commit/abort transaction.
    pub(super) pending: Option<PendingModule>,
    /// Ordinary old lane displaced while a failed on-load candidate is purged.
    ///
    /// `Some` is also meaningful when every saved field is empty: it marks
    /// that the visible old lane is the rejected candidate and must not be
    /// confused with an ordinary old generation.
    pub(super) saved_old_during_on_load_purge: Option<SavedOldGeneration>,
    /// Invisible out-of-lock activation reservation for this module name.
    ///
    /// Portable and activated owners remain in the external claim or
    /// prepared candidate. The registry retains only scalar identity and the
    /// shared one-shot terminal control.
    pub(super) activation_reservation: Option<ModuleActivationReservation>,
}

impl ModuleEntry {
    fn has_restorable_failed_candidate(&self) -> bool {
        self.saved_old_during_on_load_purge.is_some()
            && matches!(self.callable_old.as_ref(),
                Some(CallableOldGeneration::PurgePending { control, .. })
                if control.current() == Some(CallablePurgeResolution::Aborted))
    }

    pub(super) fn effective_pending_present(&self) -> bool {
        self.pending.is_some() || self.has_restorable_failed_candidate()
    }

    pub(super) fn effective_old(&self) -> (bool, Option<&CallableOldGeneration>) {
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

    pub(super) fn effective_old_present(&self) -> bool {
        let (present, callable) = self.effective_old();
        present && callable.is_none_or(CallableOldGeneration::is_logically_resident)
    }

    pub(super) fn effective_purge_blocks_activation(&self) -> bool {
        self.effective_old().1.is_some_and(|old| match old {
            CallableOldGeneration::Old(_) => false,
            CallableOldGeneration::PurgePending { control, .. } => control.current().is_none(),
            CallableOldGeneration::PurgeKilling { .. } => old.is_logically_resident(),
        })
    }

    pub(super) fn new(name: Atom) -> Self {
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

    pub(super) fn has_generation(&self) -> bool {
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
    pub(super) fn debug_assert_callable_pairing(&self) {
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

    pub(super) fn take_old_lane(&mut self) -> SavedOldGeneration {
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

    pub(super) fn restore_old_lane(&mut self, saved: SavedOldGeneration) {
        self.old = saved.module;
        self.info_old = saved.info;
        self.source_path_old = saved.source_path;
        self.nif_old = saved.nif;
        self.native_generation_record_old = saved.native_generation_record;
        self.native_generation_old = saved.native_generation;
        self.callable_old = saved.callable;
        self.debug_assert_callable_pairing();
    }

    pub(super) fn restore_failed_on_load_candidate(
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
pub(super) enum ModuleNifBinding {
    /// A callback is running without the code-server lock.
    Loading { attempt_id: u64 },
    /// Registration committed for this generation.
    Loaded {
        resources: Arc<dreamvm_resources::NativeResourceSet>,
        searchable: bool,
    },
}

impl ModuleNifBinding {
    pub(super) fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    pub(super) fn publish_resource_types(
        &mut self,
    ) -> Result<bool, dreamvm_resources::NativeResourceOpenError> {
        if let Self::Loaded {
            resources,
            searchable,
        } = self
            && !*searchable
        {
            resources.open_resource_types()?;
            *searchable = true;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn unlink_resource_types(&mut self) {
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

pub(super) enum ModuleNifLoadTarget {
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
    pub(super) module: Atom,
    pub(super) code_server_id: u64,
    pub(super) attempt_id: u64,
    pub(super) target: Option<ModuleNifLoadTarget>,
    pub(super) permission: Option<crate::CodePermission>,
    pub(super) cleanup_resources: Option<dreamvm_resources::NativeResourceSet>,
    pub(super) cleanup_bound_resources: Option<Arc<dreamvm_resources::NativeResourceSet>>,
    pub(super) interception: &'static crate::nif_interception::ModuleNifInterception,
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
    pub(super) result: Result<(), ModuleNifFinalizeError>,
    pub(super) attempt: ModuleNifLoadAttempt,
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
