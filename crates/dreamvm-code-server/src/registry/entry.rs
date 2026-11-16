//! Module entries, pending candidates, and NIF binding state.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_loader::LoadedModuleInfo;
use erly_symbols::Atom;

use crate::ActivatedExecutionModule;

use super::*;

// ---------------------------------------------------------------------------
// PendingModule
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(super) struct OnLoadWaitGuard(Option<Arc<CallablePurgeControl>>);

impl OnLoadWaitGuard {
    pub(super) fn new(control: Option<Arc<CallablePurgeControl>>) -> Self {
        Self(control)
    }

    pub(super) fn complete(&mut self) {
        if let Some(control) = self.0.take() {
            control.complete();
        }
    }

    pub(super) fn retry(&self) -> Option<CallableGenerationRetry> {
        self.0.as_ref().map(|control| CallableGenerationRetry {
            resolution: control.resolution.subscribe(),
            control: Arc::clone(control),
        })
    }
}

impl Drop for OnLoadWaitGuard {
    fn drop(&mut self) {
        self.complete();
    }
}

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
    pub(super) on_load_wait: OnLoadWaitGuard,
    /// Literal source custody follows this exact candidate through commit or purge.
    pub(super) literal_publisher: Option<dreamvm_process::RuntimeLiteralPublisherGuard>,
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

    pub(super) fn complete_on_load_wait(&mut self) {
        self.on_load_wait.complete();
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
    /// Literal source custody published with the current generation.
    pub(super) curr_literal_publisher: Option<dreamvm_process::RuntimeLiteralPublisherGuard>,
    /// Durable format metadata for `curr`.
    ///
    /// Symmetric with `curr`: updated in step with `curr` on every load/upgrade.
    pub info: Option<LoadedModuleInfo>,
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
    /// Module-keyed Rustler registration loaded for `curr`.
    pub(super) nif: Option<ModuleNifBinding>,
    /// Exact code-server-owned native record for `curr`, including a prepared
    /// record whose sole receipt has not reached the postcommit seal point.
    pub(super) native_generation_record: Option<Arc<GenerationRecord>>,
    /// Sole unissued native generation capability for `curr`, when this VM
    /// has a native-code service and the complete publication transaction
    /// reached its postcommit seal point.
    pub(super) native_generation: Option<CommittedGenerationSeal>,
    /// Sole callable authority for the exact `curr` generation.
    ///
    /// Unlike the native seal this exists in every VM, including one with no
    /// native-code service: interpreter execution is what it admits. It is
    /// moved, never re-minted, when the generation changes slot, and
    /// dropping it retires the generation, so an entry or code server that
    /// goes away cannot leave callable authority behind.
    ///
    /// Private so that every write goes through [`Self::set_callable`] or
    /// [`Self::take_callable`], which advance the code server's callable epoch.
    /// A remote-call cache keyed on that epoch is only as sound as this
    /// property, and the compiler enforces it.
    callable: Option<Arc<CallableGenerationRecord>>,
    /// The owning code server's callable epoch, advanced after every write to
    /// `callable`.
    callable_epoch: Arc<AtomicU64>,
    link: Arc<super::ModuleLinkCell>,
    /// Old generation awaiting purge, with everything bound to it.
    pub(super) old: Option<OldGeneration>,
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

impl Drop for ModuleEntry {
    fn drop(&mut self) {
        self.link.publish(None);
    }
}

impl ModuleEntry {
    pub(super) fn old_callable(&self) -> Option<&CallableOldGeneration> {
        self.old.as_ref().map(|old| &old.callable)
    }

    fn has_restorable_failed_candidate(&self) -> bool {
        self.saved_old_during_on_load_purge.is_some()
            && matches!(self.old_callable(),
                Some(CallableOldGeneration::PurgePending { control, .. })
                if control.current() == Some(CallablePurgeResolution::Aborted))
    }

    pub(super) fn effective_pending_present(&self) -> bool {
        self.pending.is_some() || self.has_restorable_failed_candidate()
    }

    pub(super) fn effective_old(&self) -> Option<&OldGeneration> {
        if self.has_restorable_failed_candidate() {
            self.saved_old_during_on_load_purge
                .as_ref()
                .expect("restorable candidate retains its saved lane")
                .old
                .as_ref()
        } else {
            self.old.as_ref()
        }
    }

    pub(super) fn effective_old_present(&self) -> bool {
        self.effective_old()
            .is_some_and(|old| old.callable.is_logically_resident())
    }

    pub(super) fn effective_purge_blocks_activation(&self) -> bool {
        self.effective_old().is_some_and(|old| match &old.callable {
            CallableOldGeneration::Old(_) => false,
            CallableOldGeneration::PurgePending { control, .. } => control.current().is_none(),
            CallableOldGeneration::PurgeKilling { .. } => old.callable.is_logically_resident(),
        })
    }

    pub(super) fn new(
        name: Atom,
        callable_epoch: Arc<AtomicU64>,
        link: Arc<super::ModuleLinkCell>,
    ) -> Self {
        Self {
            callable_epoch,
            link,
            name,
            curr: None,
            curr_literal_publisher: None,
            info: None,
            source_path: None,
            nif: None,
            native_generation_record: None,
            native_generation: None,
            callable: None,
            old: None,
            pending: None,
            saved_old_during_on_load_purge: None,
            activation_reservation: None,
        }
    }

    /// The record that admits calls into the current generation.
    pub(super) fn callable(&self) -> Option<&Arc<CallableGenerationRecord>> {
        self.callable.as_ref()
    }

    /// Replace the current callable record and advance the callable epoch.
    ///
    /// The epoch moves after the write, under the code server's lock, so a
    /// reader that sees the new epoch also sees the new record. A reader that
    /// still holds the old epoch is concurrent with the change and may use the
    /// previous generation, which OTP also allows.
    pub(super) fn set_callable(&mut self, record: Option<Arc<CallableGenerationRecord>>) {
        self.link.publish(record.as_ref());
        self.callable = record;
        self.link.bump_epoch();
        self.callable_epoch.fetch_add(1, Ordering::Release);
    }

    /// Remove the current callable record and advance the callable epoch.
    pub(super) fn take_callable(&mut self) -> Option<Arc<CallableGenerationRecord>> {
        self.link.publish(None);
        let record = self.callable.take();
        self.link.bump_epoch();
        self.callable_epoch.fetch_add(1, Ordering::Release);
        record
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
        self.old.as_ref().map(|old| old.module().as_ref())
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
    }

    /// Move the current generation, with all its metadata and authority, into
    /// the empty old slot.
    ///
    /// OTP copies `Module::curr` to `Module::old` whole on delete and upgrade.
    /// A published generation always carries its callable record and
    /// metadata: every writer of `curr` sets all three together.
    pub(super) fn demote_current(&mut self) {
        debug_assert!(self.old.is_none(), "demotion requires an empty old slot");
        let module = self
            .curr
            .take()
            .expect("demotion requires a current generation");
        let callable = self
            .take_callable()
            .expect("a current generation carries its callable record");
        let info = self
            .info
            .take()
            .expect("a current generation carries its metadata");
        if self.native_generation.is_none()
            && let Some(record) = &self.native_generation_record
        {
            record.abandon_prepared();
        }
        debug_assert!(
            Arc::ptr_eq(&module, &callable.module),
            "the current callable record must name the current generation"
        );
        self.old = Some(OldGeneration {
            // A demoted module keeps running the generation it was demoted
            // from, so its callable authority follows the module to `old`
            // rather than closing.
            callable: CallableOldGeneration::Old(callable),
            info,
            source_path: self.source_path.take(),
            nif: self.nif.take(),
            native_generation_record: self.native_generation_record.take(),
            native_generation: self.native_generation.take().and_then(|seal| {
                seal.record
                    .transition(CommittedGenerationLifecycle::Old)
                    .then_some(seal)
            }),
            literal_publisher: self.curr_literal_publisher.take(),
        });
        self.debug_assert_callable_pairing();
    }

    /// Put a purge-aborted lane back where it belongs.
    ///
    /// The caller has already reopened `old.callable` as `Old`. An ordinary
    /// lane simply stays; a failed on-load candidate returns to `pending` and
    /// the ordinary lane it displaced is restored beneath it.
    pub(super) fn reopen_aborted_purge(&mut self, old: OldGeneration) {
        if let Some(saved) = self.saved_old_during_on_load_purge.take() {
            self.pending = Some(old.into_failed_candidate());
            self.old = saved.old;
        } else {
            self.old = Some(old);
        }
        self.debug_assert_callable_pairing();
    }
}

/// The retained old generation of one module: its code and every piece of
/// metadata and authority bound to it.
///
/// OTP keeps the same unit as `Module::old` and copies it whole on delete,
/// upgrade, and failed on-load purge. Holding the fields together means no
/// transition can move the code without its metadata.
///
/// This type must not implement `Drop`: the purge-state transitions move
/// `callable` out and back in place.
#[derive(Debug)]
pub(super) struct OldGeneration {
    /// Authority over the exact code of this generation; the record names the
    /// activated module itself.
    pub(super) callable: CallableOldGeneration,
    pub(super) info: LoadedModuleInfo,
    /// The loaded-from filename recorded for this generation.
    ///
    /// Set when `curr` is demoted (carrying that generation's recorded
    /// filename) and restored to `ModuleEntry::source_path` on a rollback.
    /// Without this, a rolled-back module reports the newer filename through
    /// `code:is_loaded/1` while running the older code, so the active
    /// generation and the reported filename diverge.
    pub(super) source_path: Option<LoadedFilename>,
    pub(super) nif: Option<ModuleNifBinding>,
    pub(super) native_generation_record: Option<Arc<GenerationRecord>>,
    pub(super) native_generation: Option<CommittedGenerationSeal>,
    /// Literal source custody published with this old generation.
    pub(super) literal_publisher: Option<dreamvm_process::RuntimeLiteralPublisherGuard>,
}

impl OldGeneration {
    pub(super) fn module(&self) -> &Arc<ActivatedExecutionModule> {
        &self.callable.record().module
    }

    /// A rejected on-load candidate occupying the old lane for hard purge.
    pub(super) fn failed_on_load(
        pending: PendingModule,
        attempt: NonZeroU64,
        control: Arc<CallablePurgeControl>,
    ) -> Self {
        let PendingModule {
            module,
            callable,
            info,
            source_path,
            nif,
            generation,
            on_load,
            mut on_load_wait,
            literal_publisher,
        } = pending;
        on_load_wait.complete();
        debug_assert_eq!(on_load, Some(PendingOnLoadState::FailedAwaitingPurge));
        debug_assert_eq!(callable.identity.generation, generation);
        debug_assert!(Arc::ptr_eq(&callable.module, &module));
        drop(module);
        Self {
            callable: CallableOldGeneration::PurgePending {
                record: callable,
                attempt,
                control,
            },
            info,
            source_path,
            nif,
            native_generation_record: None,
            native_generation: None,
            literal_publisher,
        }
    }

    /// The pending candidate this lane held before its purge was aborted.
    pub(super) fn into_failed_candidate(self) -> PendingModule {
        let Self {
            callable,
            info,
            source_path,
            nif,
            native_generation_record,
            native_generation,
            literal_publisher,
        } = self;
        debug_assert!(
            native_generation_record.is_none() && native_generation.is_none(),
            "a failed on-load candidate never carries native state"
        );
        let CallableOldGeneration::Old(record) = callable else {
            unreachable!("an aborted failed candidate is reopened before it returns to pending")
        };
        PendingModule {
            module: Arc::clone(&record.module),
            generation: record.identity.generation,
            callable: record,
            info,
            source_path,
            nif,
            on_load: Some(PendingOnLoadState::FailedAwaitingPurge),
            on_load_wait: OnLoadWaitGuard::default(),
            literal_publisher,
        }
    }

    /// Retire this lane: resolve its purge, unlink its native state, and
    /// drop its code.
    pub(super) fn retire(self, resolution: CallablePurgeResolution) {
        let Self {
            callable,
            info,
            source_path,
            nif,
            native_generation_record,
            native_generation,
            literal_publisher,
        } = self;
        drop((info, source_path));
        drop(literal_publisher);
        match callable {
            CallableOldGeneration::PurgePending {
                record, control, ..
            }
            | CallableOldGeneration::PurgeKilling {
                record, control, ..
            } => {
                control.resolve(resolution);
                drop(record);
            }
            CallableOldGeneration::Old(record) => drop(record),
        }
        if let Some(mut nif) = nif {
            nif.unlink_resource_types();
        }
        if native_generation.is_none()
            && let Some(record) = &native_generation_record
        {
            record.abandon_prepared();
        }
        if let Some(seal) = native_generation
            && seal
                .record
                .transition(CommittedGenerationLifecycle::Purging)
        {
            let _ = seal
                .record
                .transition(CommittedGenerationLifecycle::Retired);
        }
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

impl CodeServer {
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
            .as_ref()
            .is_some_and(|old| std::ptr::eq(old.module().as_ref(), caller))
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
                entry.old.as_ref().is_some_and(|old| old.nif.is_some())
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
            if entry.old.as_ref().is_some_and(|old| old.nif.is_some()) {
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
                    resources.open_resource_types()
                } else {
                    resources.preflight_resource_types()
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
    /// `Some(false)` distinguishes a loaded bytecode wrapper from one whose
    /// native callback initialization committed. It does not make the wrapper's
    /// ordinary bytecode unavailable. `None` means the module has no linked
    /// interception and needs no module-keyed callback binding.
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
            .as_ref()
            .is_some_and(|old| std::ptr::eq(old.module().as_ref(), module))
        {
            entry.old.as_ref().and_then(|old| old.nif.as_ref())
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
}
