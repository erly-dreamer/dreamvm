//! VM-qualified executable module generation.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use dreamvm_ir::{DreamModule, ModuleAtomIndex};
use dreamvm_term::{AtomIndex, VmIdentityDomain};

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
use dreamvm_ir::{ModuleTermIndex, ModuleValue};
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
use dreamvm_term::{ActivatedModuleLiteralCohort, ActivatedModuleLiteralValue};

/// One native-function descriptor retained by an exact executable generation.
///
/// The descriptor carries the activated function identity rather than a
/// portable atom locus. Its order is the module's declared function order,
/// matching the order retained by OTP's loaded NIF function table.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivatedNifDescriptor {
    name: AtomIndex,
    arity: u32,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl ActivatedNifDescriptor {
    /// Borrow the VM-qualified function atom.
    #[must_use]
    pub fn name(&self) -> &AtomIndex {
        &self.name
    }

    /// Return the function arity.
    #[must_use]
    pub const fn arity(&self) -> u32 {
        self.arity
    }
}

/// One executable module generation activated for an exact VM.
///
/// The code server is the sole constructor. It binds the portable module and
/// the complete activated literal cohort to one candidate generation before
/// the generation enters pending, current, or old storage. Runtime holders
/// retain `Arc<ActivatedExecutionModule>` and may borrow the portable IR or
/// select one typed literal value, but they cannot recover the raw module
/// `Arc`, the literal cohort, or an image ordinal.
#[doc(hidden)]
pub struct ActivatedExecutionModule {
    module: Arc<DreamModule>,
    atoms: HashMap<erly_symbols::Atom, AtomIndex>,
    vm: VmIdentityDomain,
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    literals: Vec<(ModuleTermIndex, ActivatedModuleLiteralValue)>,
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    operand_activation: ActivatedModuleLiteralCohort,
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    nifs: Vec<ActivatedNifDescriptor>,
    code_server_id: NonZeroU64,
    generation: NonZeroU64,
}
/// Why the code server could not bind one activated executable generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
pub(crate) enum ActivatedExecutionModuleBuildRejection {
    /// The destination atom image does not cover the complete portable image.
    AtomImageArity { image: usize, activated: usize },
    /// A destination atom does not preserve the canonical source identity.
    AtomIdentity,
    /// The literal cohort belongs to another VM.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    SourceVmMismatch,
    /// The activated cohort and portable image do not describe the same
    /// complete set of stable image loci.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    LiteralImageArity { image: usize, activated: usize },
    /// Retained typed-locus storage could not be reserved before publication.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    Allocation,
}

/// Why one portable executable operand could not bind to this activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
pub enum ActivatedModuleOperandRejection {
    /// The value carries a locus or atom absent from this exact module image.
    ForeignLocus,
    /// An inline value violates the activated execution-word representation.
    InlineRepresentation,
}

impl ActivatedExecutionModule {
    /// Move the already allocated exact wrapper out of one prepared claim.
    ///
    /// Candidate construction is private to `ModuleActivationClaim`, so this
    /// terminal performs no user-data validation or allocation. CodeServer
    /// validates the reservation, VM, module, and generation before calling
    /// this method.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    pub(crate) fn bind_candidate(
        candidate: &mut crate::registry::PreparedActivatedModuleCandidate,
    ) -> Arc<Self> {
        candidate.take_activated_for_binding()
    }

    /// Bind one preactivation module and its complete literal cohort to the
    /// exact code-server candidate generation.
    ///
    /// This remains crate-private so only the CodeServer staging transaction
    /// can mint an executable wrapper. All validation and retained allocation
    /// complete before the wrapper can enter a registry slot.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    pub(crate) fn prepare_candidate(
        _authority: crate::registry::ModuleActivationBindingAuthority,
        vm: &VmIdentityDomain,
        code_server_id: NonZeroU64,
        generation: NonZeroU64,
        module: Arc<DreamModule>,
        activated_atoms: HashMap<erly_symbols::Atom, AtomIndex>,
        cohort: ActivatedModuleLiteralCohort,
    ) -> Result<Arc<Self>, ActivatedExecutionModuleBuildRejection> {
        let atom_image_len = module.atom_image.len();
        if atom_image_len != activated_atoms.len() {
            return Err(ActivatedExecutionModuleBuildRejection::AtomImageArity {
                image: atom_image_len,
                activated: activated_atoms.len(),
            });
        }
        if module.atom_image.iter().any(|canonical| {
            activated_atoms
                .get(canonical)
                .is_none_or(|activated| canonical != activated.atom())
        }) {
            return Err(ActivatedExecutionModuleBuildRejection::AtomIdentity);
        }
        if !cohort.belongs_to_vm(vm) {
            return Err(ActivatedExecutionModuleBuildRejection::SourceVmMismatch);
        }
        let image_len = module.literal_image.len();
        let activated_len = cohort.len();
        if image_len != activated_len {
            return Err(ActivatedExecutionModuleBuildRejection::LiteralImageArity {
                image: image_len,
                activated: activated_len,
            });
        }

        let operand_activation = cohort.clone();
        let mut nifs = Vec::new();
        nifs.try_reserve_exact(module.functions.len())
            .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
        for (function_index, function) in module.functions.iter().enumerate() {
            let Some(&start) = module.label_offsets.get(&function.entry) else {
                continue;
            };
            let end = module
                .functions
                .get(function_index + 1)
                .and_then(|next| module.label_offsets.get(&next.entry).copied())
                .unwrap_or(module.instructions.len());
            let first_body_instruction =
                module.instructions[start..end].iter().find(|instruction| {
                    !matches!(
                        instruction,
                        dreamvm_ir::Instruction::Label { .. }
                            | dreamvm_ir::Instruction::Line { .. }
                            | dreamvm_ir::Instruction::FuncInfo { .. }
                    )
                });
            if !matches!(
                first_body_instruction,
                Some(dreamvm_ir::Instruction::NifStartBifIntercept { .. })
            ) {
                continue;
            }
            let canonical = module
                .atom_image
                .get(function.name)
                .ok_or(ActivatedExecutionModuleBuildRejection::AtomIdentity)?;
            let name = activated_atoms
                .get(canonical)
                .cloned()
                .ok_or(ActivatedExecutionModuleBuildRejection::AtomIdentity)?;
            nifs.push(ActivatedNifDescriptor {
                name,
                arity: function.arity,
            });
        }
        let mut literals = Vec::new();
        literals
            .try_reserve_exact(image_len)
            .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
        literals.extend(module.literal_image.indices().zip(cohort.into_values()));
        debug_assert_eq!(literals.len(), image_len);

        Ok(Arc::new(Self {
            module,
            atoms: activated_atoms,
            vm: vm.clone(),
            literals,
            operand_activation,
            nifs,
            code_server_id,
            generation,
        }))
    }

    /// Borrow the portable executable IR without recovering its owning Arc.
    #[must_use]
    pub fn module(&self) -> &DreamModule {
        &self.module
    }

    /// Select one packed destination identity through this module's exact
    /// portable atom locus.
    #[must_use]
    pub fn atom(&self, index: ModuleAtomIndex) -> Option<&AtomIndex> {
        self.atoms.get(self.module.atom_image.get(index)?)
    }

    /// Whether this executable generation belongs to the exact VM domain.
    #[must_use]
    pub fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.vm.same_vm(vm)
    }

    /// Borrow the ordered NIF descriptor snapshot for this exact generation.
    #[must_use]
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    pub fn nif_descriptors(&self) -> &[ActivatedNifDescriptor] {
        &self.nifs
    }

    /// Select one VM-qualified value through this generation's typed image
    /// locus.
    #[must_use]
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    pub fn literal(&self, index: ModuleTermIndex) -> Option<ActivatedModuleLiteralValue> {
        self.module.literal_image.get(index)?;
        self.literals
            .binary_search_by_key(&index, |(candidate, _)| *candidate)
            .ok()
            .map(|position| self.literals[position].1.clone())
    }

    /// Bind every portable operand family to one opaque activated value.
    ///
    /// Callers receive no inline-versus-image selector. Canonical atoms resolve
    /// only through this exact module's activated atom image.
    ///
    /// # Errors
    ///
    /// Returns [`ActivatedModuleOperandRejection::ForeignLocus`] when the
    /// operand does not belong to this module image, or
    /// [`ActivatedModuleOperandRejection::InlineRepresentation`] when an
    /// inline value cannot fit the selected execution-word representation.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    pub fn operand(
        &self,
        value: &ModuleValue,
    ) -> Result<ActivatedModuleLiteralValue, ActivatedModuleOperandRejection> {
        match value {
            ModuleValue::Small(value) => self
                .operand_activation
                .activate_inline_small(*value)
                .map_err(|_| ActivatedModuleOperandRejection::InlineRepresentation),
            ModuleValue::Atom(atom) => {
                let locus = self
                    .module
                    .atom_image
                    .locus_of(atom)
                    .ok_or(ActivatedModuleOperandRejection::ForeignLocus)?;
                let atom = self
                    .atom(locus)
                    .cloned()
                    .ok_or(ActivatedModuleOperandRejection::ForeignLocus)?;
                self.operand_activation
                    .activate_inline_atom(atom)
                    .map_err(|_| ActivatedModuleOperandRejection::InlineRepresentation)
            }
            ModuleValue::Nil => Ok(self.operand_activation.activate_inline_nil()),
            ModuleValue::Image(index) => self
                .literal(*index)
                .ok_or(ActivatedModuleOperandRejection::ForeignLocus),
        }
    }
}

impl std::fmt::Debug for ActivatedExecutionModule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("ActivatedExecutionModule");
        debug
            .field("module", &self.module.module_name())
            .field("atom_count", &self.atoms.len())
            .field("code_server", &self.code_server_id)
            .field("generation", &self.generation);
        #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
        debug.field("literal_count", &self.literals.len());
        debug.finish_non_exhaustive()
    }
}
