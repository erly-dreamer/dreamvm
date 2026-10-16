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
    pub(super) activated: Option<Arc<ActivatedExecutionModule>>,
    pub(super) owns_reservation: bool,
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
