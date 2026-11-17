//! Out-of-lock activation claims, reservations, and batches.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use dreamvm_ir::DreamModule;
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;
use thiserror::Error;

use crate::ActivatedExecutionModule;

use super::*;

pub(super) const ACTIVATION_RESERVED: u8 = 0;
pub(super) const ACTIVATION_ABORTED: u8 = 1;
pub(super) const ACTIVATION_COMPLETED: u8 = 2;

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
pub(super) struct ModuleActivationControl {
    state: AtomicU8,
    pub(super) resolved: tokio::sync::watch::Sender<Option<ModuleActivationResolution>>,
}

impl ModuleActivationControl {
    pub(super) fn new() -> Self {
        let (resolved, _) = tokio::sync::watch::channel(None);
        Self {
            state: AtomicU8::new(ACTIVATION_RESERVED),
            resolved,
        }
    }

    pub(super) fn resolution(&self) -> Option<ModuleActivationResolution> {
        match self.state.load(Ordering::Acquire) {
            ACTIVATION_RESERVED => None,
            ACTIVATION_ABORTED => Some(ModuleActivationResolution::Aborted),
            ACTIVATION_COMPLETED => Some(ModuleActivationResolution::Completed),
            _ => unreachable!("module activation control has a closed state set"),
        }
    }

    pub(super) fn resolve(&self, resolution: ModuleActivationResolution) -> bool {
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
    pub(super) static MODULE_ACTIVATION_RETRY_PROBE_RESOLUTION: std::cell::Cell<Option<ModuleActivationResolution>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn resolve_module_activation_during_retry_probe(resolution: ModuleActivationResolution) {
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
    pub(super) control: Arc<ModuleActivationControl>,
    pub(super) resolution: tokio::sync::watch::Receiver<Option<ModuleActivationResolution>>,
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
pub(super) struct ModuleActivationReservation {
    pub(super) generation: NonZeroU64,
    pub(super) control: Arc<ModuleActivationControl>,
}

pub(super) struct ModuleActivationClaimPayload {
    pub(super) module: Arc<DreamModule>,
    pub(super) info: LoadedModuleInfo,
    pub(super) source_path: Option<LoadedFilename>,
}

/// Exact VM construction pair retained by CodeServer and every external
/// activation claim.
///
/// The scheduler Environment is the sole production join point for these
/// existing owners. Keeping the pair private prevents an activation caller
/// from substituting another VM's atom table after reservation.
#[derive(Clone)]
pub(super) struct CodeServerVmDomain {
    pub(super) identity: VmIdentityDomain,
    pub(super) atoms: Arc<dreamvm_atom_table::AtomTable>,
}

impl CodeServerVmDomain {
    pub(super) fn identity(&self) -> &VmIdentityDomain {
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
    pub(super) module_name: Atom,
    pub(super) domain: CodeServerVmDomain,
    pub(super) code_server_id: NonZeroU64,
    pub(super) generation: NonZeroU64,
    pub(super) control: Arc<ModuleActivationControl>,
    pub(super) payload: Option<ModuleActivationClaimPayload>,
    pub(super) preparation: ModuleActivationPreparation,
    pub(super) owns_reservation: bool,
    pub(super) links: Arc<super::CodeServerLinkDirectory>,
}

pub(super) enum ModuleActivationPreparation {
    Unprepared,
    Image(ModuleActivationImage),
    Activated(Arc<ActivatedExecutionModule>),
}

/// Pure prepared data retained by its exact unpublished activation claim.
pub(crate) struct ModuleActivationImage {
    pub(crate) atoms: Vec<dreamvm_term::AtomIndex>,
    pub(crate) literals: dreamvm_term::ActivatedModuleLiteralCohort,
    // One fallibly allocated seat keeps the bytecode descriptor out of every
    // claim's inline state. Its result is consumed at the original bind point.
    #[cfg(feature = "worker-bytecode-preparation")]
    pub(crate) bytecode: Result<
        Vec<crate::ActivatedBytecode>,
        crate::activated_module::ActivatedExecutionModuleBuildRejection,
    >,
}

/// Unforgeable witness carrying the exact claim's code-link directory.
pub(crate) struct ModuleActivationBindingAuthority {
    links: Arc<super::CodeServerLinkDirectory>,
}

impl ModuleActivationBindingAuthority {
    pub(crate) fn into_links(self) -> Arc<super::CodeServerLinkDirectory> {
        self.links
    }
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
    pub(super) module_name: Atom,
    pub(super) code_server_id: NonZeroU64,
    pub(super) generation: NonZeroU64,
    pub(super) control: Arc<ModuleActivationControl>,
    pub(super) activated: Option<Arc<ActivatedExecutionModule>>,
    pub(super) info: Option<LoadedModuleInfo>,
    pub(super) source_path: Option<Option<LoadedFilename>>,
    pub(super) owns_reservation: bool,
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
    pub(super) claims: Vec<ModuleActivationClaim>,
    pub(super) prepared: Vec<PreparedActivatedModuleCandidate>,
    pub(super) tokens: Vec<StagedModuleToken>,
}

/// Complete allocation-ready set for one atomic pending-stage operation.
#[doc(hidden)]
#[must_use = "dropping a prepared activation batch aborts every member"]
pub struct PreparedActivatedModuleBatchCandidate {
    pub(super) candidates: Vec<PreparedActivatedModuleCandidate>,
    pub(super) tokens: Vec<StagedModuleToken>,
}

/// Fully activated batch whose final stage container is already allocated.
#[doc(hidden)]
#[must_use = "dropping an activated batch aborts every member"]
pub struct ActivatedModuleBatchClaim {
    pub(super) candidates: Vec<PreparedActivatedModuleCandidate>,
    pub(super) tokens: Vec<StagedModuleToken>,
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
            | crate::activated_module::ActivatedExecutionModuleBuildRejection::RecordDefinitionArity { .. }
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
        if self.payload.is_none()
            || !matches!(self.preparation, ModuleActivationPreparation::Activated(_))
        {
            return Err(self);
        }
        let ModuleActivationPreparation::Activated(activated) = std::mem::replace(
            &mut self.preparation,
            ModuleActivationPreparation::Unprepared,
        ) else {
            unreachable!("the complete activation was checked above");
        };
        let payload = self.payload.take().expect("the claim retains its payload");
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
        self.prepare_activation_scoped(lease.scoped_module_activation_lease())
    }

    /// Prepare under the original scheduler lease's joined activation scope.
    ///
    /// # Errors
    /// Returns the same exact activation failures as `prepare_activation`.
    ///
    /// # Panics
    /// Panics if the claim was transferred or prepared twice.
    pub fn prepare_activation_scoped(
        &mut self,
        lease: dreamvm_term::ScopedModuleActivationLease<'_>,
    ) -> Result<(), ModuleActivationFailure> {
        self.prepare_activation_image_scoped(lease)?;
        self.bind_prepared_image()
    }

    fn prepare_activation_image_scoped(
        &mut self,
        lease: dreamvm_term::ScopedModuleActivationLease<'_>,
    ) -> Result<(), ModuleActivationFailure> {
        assert!(
            self.owns_reservation,
            "a transferred module activation claim cannot prepare"
        );
        assert!(
            matches!(self.preparation, ModuleActivationPreparation::Unprepared),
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
        let mut record_definitions = Vec::new();
        record_definitions
            .try_reserve_exact(payload.module.records.len())
            .map_err(|_| ModuleActivationFailure::Allocation)?;
        if !payload.module.records.is_empty() {
            // Definition booleans are private tuple fields, outside the portable
            // atom image but admitted through this VM's ordinary atom owner.
            for flag in [Atom::known("true"), Atom::known("false")] {
                let atom = self.domain.atoms.intern(flag.as_str())?;
                atom_resolver.insert(flag, atom);
            }
        }
        let definition_atom = |index| {
            payload
                .module
                .atom_image
                .project_dense(index, &activated_atoms)
                .ok_or(ModuleActivationFailure::AtomIdentity)
        };
        for record in &payload.module.records {
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(record.fields.len())
                .map_err(|_| ModuleActivationFailure::Allocation)?;
            for field in &record.fields {
                fields.push(definition_atom(field.name)?.clone());
            }
            record_definitions.push(
                dreamvm_term::SchedulerTermLease::native_record_definition_literal(
                    definition_atom(payload.module.name)?,
                    definition_atom(record.name)?,
                    record.is_exported,
                    &fields,
                )
                .map_err(ModuleActivationFailure::Literal)?,
            );
        }
        let literals = lease
            .activate_module_literal_image_with_record_definitions(
                &inputs,
                &record_definitions,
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
        self.ensure_preparation_open()?;
        #[cfg(feature = "worker-bytecode-preparation")]
        let bytecode = (|| {
            let bytecode =
                crate::ActivatedBytecode::compile(&payload.module, &activated_atoms, &literals)?;
            let mut seat = Vec::new();
            seat.try_reserve_exact(1).map_err(|_| {
                crate::activated_module::ActivatedExecutionModuleBuildRejection::Allocation
            })?;
            seat.push(bytecode);
            Ok(seat)
        })();
        #[cfg(feature = "worker-bytecode-preparation")]
        self.ensure_preparation_open()?;
        self.preparation = ModuleActivationPreparation::Image(ModuleActivationImage {
            atoms: activated_atoms,
            literals,
            #[cfg(feature = "worker-bytecode-preparation")]
            bytecode,
        });
        Ok(())
    }

    fn bind_prepared_image(&mut self) -> Result<(), ModuleActivationFailure> {
        self.ensure_preparation_open()?;
        let ModuleActivationPreparation::Image(image) = std::mem::replace(
            &mut self.preparation,
            ModuleActivationPreparation::Unprepared,
        ) else {
            unreachable!("binding follows complete image preparation");
        };
        let payload = self
            .payload
            .as_ref()
            .expect("a live claim retains its module");
        let activated = crate::activated_module::ActivatedExecutionModule::prepare_candidate(
            ModuleActivationBindingAuthority {
                links: Arc::clone(&self.links),
            },
            self.domain.identity(),
            self.code_server_id,
            self.generation,
            Arc::clone(&payload.module),
            image,
        )
        .map_err(Self::map_build_rejection)?;
        self.ensure_preparation_open()?;
        self.preparation = ModuleActivationPreparation::Activated(activated);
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
    ///
    /// # Panics
    /// Propagates a worker panic after every scoped worker has joined.
    pub fn prepare_all(
        mut self,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<ActivatedModuleBatchClaim, ModuleActivationBatchPreparationRejection> {
        let failure = if self.claims.len() < 2 {
            self.claims
                .iter_mut()
                .find_map(|claim| claim.prepare_activation(lease).err())
        } else {
            let workers = self.claims.len().min(
                std::thread::available_parallelism()
                    .map_or(4, |n| n.get())
                    .min(8),
            );
            let lease = lease.scoped_module_activation_lease();
            let allocation_context = lease.allocation_context();
            let first_error = std::sync::atomic::AtomicUsize::new(usize::MAX);
            let queue = std::sync::Mutex::new(self.claims.iter_mut().enumerate());
            let failure = std::sync::Mutex::new(None);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        dreamvm_alloc::use_thread_caches();
                        let _allocation_scope =
                            allocation_context.as_ref().map(|context| context.enter());
                        loop {
                            let next = queue
                                .lock()
                                .expect("activation queue is not poisoned")
                                .next();
                            let Some((index, claim)) = next else { break };
                            if index > first_error.load(Ordering::Relaxed) {
                                break;
                            }
                            if let Err(error) = claim.prepare_activation_image_scoped(lease) {
                                first_error.fetch_min(index, Ordering::Relaxed);
                                let mut failure =
                                    failure.lock().expect("activation failure is not poisoned");
                                if failure.as_ref().is_none_or(|(earlier, _)| index < *earlier) {
                                    *failure = Some((index, error));
                                }
                            }
                        }
                    });
                }
            });
            let failure = failure
                .into_inner()
                .expect("activation failure is not poisoned");
            // Link binding uses ArcSwap, whose per-thread debt nodes live for
            // the host process. Keep that work on the calling runtime thread:
            // short-lived image workers must not leave VM-charged TLS nodes.
            // Bind only the successful prefix to preserve input-order errors.
            let prefix = failure
                .as_ref()
                .map_or(self.claims.len(), |(index, _)| *index);
            self.claims[..prefix]
                .iter_mut()
                .find_map(|claim| claim.bind_prepared_image().err())
                .or_else(|| failure.map(|(_, error)| error))
        };
        if let Some(error) = failure {
            return Err(ModuleActivationBatchPreparationRejection {
                failure: ModuleActivationBatchPreparationFailure::Activation(error),
                batch: self,
            });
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

impl CodeServer {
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
                        .old
                        .as_ref()
                        .and_then(|old| old.nif.as_ref())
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
                        .old
                        .as_ref()
                        .and_then(|old| old.native_generation_record.as_ref())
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
                preparation: ModuleActivationPreparation::Unprepared,
                owns_reservation: true,
                links: Arc::clone(&self.links),
            });
        }

        self.candidate_generation = planned_generation;
        for claim in &claims {
            let entry = self
                .modules
                .entry(claim.module_name.clone())
                .or_insert_with(|| {
                    ModuleEntry::new(
                        claim.module_name.clone(),
                        Arc::clone(&self.callable_epoch),
                        self.links.intern_module(&claim.module_name),
                    )
                });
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
    pub(super) fn probe_module_activation_retry(
        &mut self,
        name: &Atom,
    ) -> Option<ModuleActivationRetry> {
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
        let literal_publisher = match candidate
            .activated
            .as_ref()
            .and_then(|module| module.resident_literal_area())
        {
            Some(area) => match &self.literal_release_queue {
                Some(queue) => match queue.reserve_slot() {
                    Ok(reservation) => Some(reservation.publish(
                        area.clone(),
                        dreamvm_process::RuntimeLiteralReleaseKind::Module,
                    )),
                    Err(_) => {
                        return Err(StageActivatedRejection {
                            error: StageModuleInvariantError::LiteralReleaseStorage,
                            _candidate: candidate,
                        });
                    }
                },
                None => {
                    area.close_admission();
                    None
                }
            },
            None => None,
        };
        let module = ActivatedExecutionModule::bind_candidate(&mut candidate);
        let callable = CallableGenerationRecord::new(
            CallableGenerationIdentity {
                code_server: self.code_server_identity(),
                generation: candidate.generation,
            },
            Arc::clone(&module),
        );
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
            on_load_wait: OnLoadWaitGuard::new(
                matches!(on_load, Some(PendingOnLoadState::AwaitingResult))
                    .then(|| Arc::new(CallablePurgeControl::new())),
            ),
            literal_publisher,
        });
        if let Some(publisher) = entry
            .pending
            .as_mut()
            .and_then(|pending| pending.literal_publisher.as_mut())
        {
            publisher.publish();
        }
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

        if let Some(area) = candidate
            .activated
            .as_ref()
            .and_then(|module| module.resident_literal_area())
        {
            area.close_admission();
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
                    if cfg!(debug_assertions)
                        && batch.candidates[..position]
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

        let mut literal_publishers = Vec::new();
        if literal_publishers
            .try_reserve_exact(batch.candidates.len())
            .is_err()
        {
            return Err(StageActivatedBatchRejection {
                error: StageModuleInvariantError::LiteralReleaseStorage,
                _batch: batch,
            });
        }
        let mut literal_release_storage_refused = false;
        for candidate in &batch.candidates {
            let area = candidate
                .activated
                .as_ref()
                .and_then(|module| module.resident_literal_area());
            let publisher = match (area, &self.literal_release_queue) {
                (Some(area), Some(queue)) => match queue.reserve_slot() {
                    Ok(reservation) => Some(reservation.publish(
                        area.clone(),
                        dreamvm_process::RuntimeLiteralReleaseKind::Module,
                    )),
                    Err(_) => {
                        literal_release_storage_refused = true;
                        break;
                    }
                },
                (Some(area), None) => {
                    area.close_admission();
                    None
                }
                (None, _) => None,
            };
            literal_publishers.push(publisher);
        }
        if literal_release_storage_refused {
            drop(literal_publishers);
            return Err(StageActivatedBatchRejection {
                error: StageModuleInvariantError::LiteralReleaseStorage,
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
        for (candidate, literal_publisher) in batch.candidates.iter_mut().zip(literal_publishers) {
            let module = ActivatedExecutionModule::bind_candidate(candidate);
            let callable = CallableGenerationRecord::new(
                CallableGenerationIdentity {
                    code_server,
                    generation: candidate.generation,
                },
                Arc::clone(&module),
            );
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
                on_load_wait: OnLoadWaitGuard::new(
                    matches!(on_load, Some(PendingOnLoadState::AwaitingResult))
                        .then(|| Arc::new(CallablePurgeControl::new())),
                ),
                literal_publisher,
            });
        }
        for candidate in &batch.candidates {
            if let Some(publisher) = self
                .modules
                .get_mut(&candidate.module_name)
                .and_then(|entry| entry.pending.as_mut())
                .and_then(|pending| pending.literal_publisher.as_mut())
            {
                publisher.publish();
            }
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
            if cfg!(debug_assertions)
                && batch.claims[..position]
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
            if cfg!(debug_assertions)
                && (batch.prepared[..position]
                    .iter()
                    .any(|earlier| earlier.module_name == candidate.module_name)
                    || batch
                        .claims
                        .iter()
                        .any(|claim| claim.module_name == candidate.module_name))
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
}

#[cfg(all(test, feature = "worker-bytecode-preparation"))]
mod worker_bytecode_tests {
    use super::*;

    #[test]
    fn prepared_bytecode_refusal_keeps_original_binding_validation_order() {
        for invalid_atoms in [false, true] {
            let vm = VmIdentityDomain::new();
            let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(vm.clone());
            let (_term_owner, lease) = runtime.claim_term_domain_owner().unwrap();
            let mut server =
                CodeServer::new(vm, Arc::new(dreamvm_atom_table::AtomTable::default()));
            let name = Atom::known("prepared_bytecode_refusal");
            let module = Arc::new(
                DreamModule::native_entry_module(
                    &name,
                    vec![erly_symbols::Mfa::new(name.clone(), Atom::known("run"), 0)],
                )
                .unwrap(),
            );
            let info = module.loaded_info();
            let mut claim = server
                .reserve_module_activation(Arc::clone(&module), info.clone(), None)
                .unwrap();
            claim
                .prepare_activation_image_scoped(lease.scoped_module_activation_lease())
                .unwrap();
            let ModuleActivationPreparation::Image(image) = &mut claim.preparation else {
                panic!("the exact claim retains its prepared image");
            };
            image.bytecode =
                Err(crate::activated_module::ActivatedExecutionModuleBuildRejection::Allocation);
            if invalid_atoms {
                assert!(image.atoms.len() >= 2);
                image.atoms.swap(0, 1);
            }
            let failure = claim.bind_prepared_image().unwrap_err();
            assert!(
                matches!(
                    (invalid_atoms, &failure),
                    (false, ModuleActivationFailure::Allocation)
                        | (true, ModuleActivationFailure::AtomIdentity)
                ),
                "{failure:?}"
            );
            assert!(server.current_module(&name).is_none());
            assert!(server.pending_module(&name).is_none());
            drop(claim);
            assert!(server.reserve_module_activation(module, info, None).is_ok());
        }
    }
}
