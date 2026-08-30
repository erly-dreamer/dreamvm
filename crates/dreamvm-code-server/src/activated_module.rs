//! VM-qualified executable module generation.

use std::num::NonZeroU64;
use std::sync::Arc;

use dreamvm_ir::{DreamModule, ModuleAtomIndex};
use dreamvm_term::{AtomIndex, VmIdentityDomain};
#[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
use dreamvm_term::{FunClosure, FunKind, OffHeapTerm, Term};

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
use dreamvm_ir::{ModuleTermIndex, ModuleValue};
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
use dreamvm_term::{
    ActivatedModuleLiteralCohort, ActivatedModuleLiteralSelection,
    ActivatedModuleLiteralSemanticCapability, ModuleLiteralActivationIdentity,
};

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
fn is_nif_intercept(
    module: &DreamModule,
    function_index: usize,
    function: &dreamvm_ir::FunctionIr,
) -> bool {
    let Some(&start) = module.label_offsets.get(&function.entry) else {
        return false;
    };
    let end = module
        .functions
        .get(function_index + 1)
        .and_then(|next| module.label_offsets.get(&next.entry).copied())
        .unwrap_or(module.instructions.len());
    matches!(
        module.instructions[start..end].iter().find(|instruction| {
            !matches!(
                instruction,
                dreamvm_ir::Instruction::Label { .. }
                    | dreamvm_ir::Instruction::Line { .. }
                    | dreamvm_ir::Instruction::FuncInfo { .. }
            )
        }),
        Some(dreamvm_ir::Instruction::NifStartBifIntercept { .. })
    )
}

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
    atoms: Box<[AtomIndex]>,
    vm: VmIdentityDomain,
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    literals: ActivatedModuleLiteralCohort,
    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    literals: Box<[OffHeapTerm]>,
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    nifs: Box<[ActivatedNifDescriptor]>,
    code_server_id: NonZeroU64,
    generation: NonZeroU64,
}

/// One lexical operand selected through an exact activated generation.
///
/// The selection is non-cloneable and cannot outlive the activated module it
/// borrows. It carries no raw word, owner, Fragment root, Store, or image
/// ordinal.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
pub struct ActivatedModuleOperandRef<'activation> {
    selection: ActivatedModuleLiteralSelection<'activation>,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
impl<'activation> ActivatedModuleOperandRef<'activation> {
    /// Lend this operand through one non-escaping activated semantic view.
    ///
    /// The callback observes no portable coordinate, execution word, Fragment
    /// root, Store, backing, or owning `Arc`.
    pub fn with_term_ref<R>(
        &self,
        read: impl for<'term> FnOnce(dreamvm_term::ActivatedModuleLiteralTermRef<'term>) -> R,
    ) -> Result<R, dreamvm_term::RegionSetTermProjectionRejection> {
        self.selection.with_term_ref(read)
    }

    /// Consume this wrapper into the term-domain lexical selection.
    #[doc(hidden)]
    #[must_use]
    pub fn into_selection(self) -> ActivatedModuleLiteralSelection<'activation> {
        self.selection
    }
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
    /// The literal cohort was minted for another reserved generation.
    SourceActivationMismatch,
    /// The activated cohort and portable image do not describe the same
    /// complete set of stable image loci.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    LiteralImageArity { image: usize, activated: usize },
    /// Retained typed-locus storage could not be reserved before publication.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    Allocation,
}

#[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DefaultActivatedExecutionModuleBuildRejection {
    Allocation,
    AtomIdentity,
    Literal,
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
    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    pub(crate) fn prepare_default(
        vm: &VmIdentityDomain,
        atoms: &dreamvm_atom_table::AtomTable,
        code_server_id: NonZeroU64,
        generation: NonZeroU64,
        module: Arc<DreamModule>,
    ) -> Result<Arc<Self>, DefaultActivatedExecutionModuleBuildRejection> {
        let atom_count = module.atom_image.len();
        let mut activated_atoms = Vec::new();
        activated_atoms
            .try_reserve_exact(atom_count)
            .map_err(|_| DefaultActivatedExecutionModuleBuildRejection::Allocation)?;
        if activated_atoms.capacity() != atom_count {
            return Err(DefaultActivatedExecutionModuleBuildRejection::Allocation);
        }
        for canonical in module.atom_image.iter() {
            let activated = atoms
                .intern(canonical.as_str())
                .map_err(|_| DefaultActivatedExecutionModuleBuildRejection::AtomIdentity)?;
            if activated.atom() != canonical
                || atoms.by_index(activated.clone()).as_deref() != Some(canonical.as_str())
            {
                return Err(DefaultActivatedExecutionModuleBuildRejection::AtomIdentity);
            }
            activated_atoms.push(activated);
        }

        let literal_count = module.literal_image.len();
        let mut literals = Vec::new();
        literals
            .try_reserve_exact(literal_count)
            .map_err(|_| DefaultActivatedExecutionModuleBuildRejection::Allocation)?;
        if literals.capacity() != literal_count {
            return Err(DefaultActivatedExecutionModuleBuildRejection::Allocation);
        }
        for literal in module.literal_image.iter() {
            let literal = match literal {
                dreamvm_ir::PortableModuleTermRef::Etf(term) => {
                    dreamvm_etf::etf_to_dream_in_domain(term, atoms, vm, None)
                        .map_err(|_| DefaultActivatedExecutionModuleBuildRejection::Literal)?
                }
                dreamvm_ir::PortableModuleTermRef::LocalFun(fun) => {
                    let module_atom = atoms
                        .intern(fun.module.as_str())
                        .map_err(|_| DefaultActivatedExecutionModuleBuildRejection::AtomIdentity)?;
                    let function = atoms
                        .intern(fun.function.as_str())
                        .map_err(|_| DefaultActivatedExecutionModuleBuildRejection::AtomIdentity)?;
                    Term::fun(FunClosure {
                        module: module_atom,
                        function,
                        arity: fun.arity,
                        fun_label: fun.fun_label,
                        env: Vec::new(),
                        index: fun.index,
                        old_index: fun.old_index,
                        old_uniq: fun.old_uniq,
                        new_uniq: fun.new_uniq.map(Box::new),
                        kind: FunKind::Local,
                        creator: None,
                    })
                }
            };
            literals.push(OffHeapTerm::detach(&literal));
        }

        Ok(Arc::new(Self {
            module,
            atoms: activated_atoms.into_boxed_slice(),
            vm: vm.clone(),
            literals: literals.into_boxed_slice(),
            code_server_id,
            generation,
        }))
    }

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
        activated_atoms: Vec<AtomIndex>,
        cohort: ActivatedModuleLiteralCohort,
    ) -> Result<Arc<Self>, ActivatedExecutionModuleBuildRejection> {
        let atom_image_len = module.atom_image.len();
        if atom_image_len != activated_atoms.len() {
            return Err(ActivatedExecutionModuleBuildRejection::AtomImageArity {
                image: atom_image_len,
                activated: activated_atoms.len(),
            });
        }
        if activated_atoms.capacity() != atom_image_len {
            return Err(ActivatedExecutionModuleBuildRejection::Allocation);
        }
        if module
            .atom_image
            .iter()
            .zip(activated_atoms.iter())
            .any(|(canonical, activated)| canonical != activated.atom())
        {
            return Err(ActivatedExecutionModuleBuildRejection::AtomIdentity);
        }
        if !cohort.belongs_to_vm(vm) {
            return Err(ActivatedExecutionModuleBuildRejection::SourceVmMismatch);
        }
        if !cohort.belongs_to_activation(ModuleLiteralActivationIdentity::new(
            code_server_id,
            generation,
        )) {
            return Err(ActivatedExecutionModuleBuildRejection::SourceActivationMismatch);
        }
        let image_len = module.literal_image.len();
        let activated_len = cohort.len();
        if image_len != activated_len {
            return Err(ActivatedExecutionModuleBuildRejection::LiteralImageArity {
                image: image_len,
                activated: activated_len,
            });
        }

        let nif_count = module
            .functions
            .iter()
            .enumerate()
            .filter(|(index, function)| is_nif_intercept(&module, *index, function))
            .count();
        let mut nifs = Vec::new();
        nifs.try_reserve_exact(nif_count)
            .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
        if nifs.capacity() != nif_count {
            return Err(ActivatedExecutionModuleBuildRejection::Allocation);
        }
        for (function_index, function) in module.functions.iter().enumerate() {
            if !is_nif_intercept(&module, function_index, function) {
                continue;
            }
            let name = module
                .atom_image
                .project_dense(function.name, &activated_atoms)
                .cloned()
                .ok_or(ActivatedExecutionModuleBuildRejection::AtomIdentity)?;
            nifs.push(ActivatedNifDescriptor {
                name,
                arity: function.arity,
            });
        }
        Ok(Arc::new(Self {
            module,
            atoms: activated_atoms.into_boxed_slice(),
            vm: vm.clone(),
            literals: cohort,
            nifs: nifs.into_boxed_slice(),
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
        self.module.atom_image.project_dense(index, &self.atoms)
    }

    /// Lend one default-runtime operand through this exact activated owner.
    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    pub fn with_default_operand<R>(
        &self,
        value: &dreamvm_ir::ModuleValue,
        read: impl for<'term> FnOnce(&'term Term) -> R,
    ) -> Option<R> {
        match value {
            dreamvm_ir::ModuleValue::Small(value) => Some(read(&Term::int(*value))),
            dreamvm_ir::ModuleValue::Atom(index) => {
                Some(read(&Term::atom(self.atom(*index)?.atom().clone())))
            }
            dreamvm_ir::ModuleValue::Nil => Some(read(&Term::nil())),
            dreamvm_ir::ModuleValue::Image(index) => {
                let literal = self
                    .module
                    .literal_image
                    .project_dense(*index, &self.literals)?;
                Some(read(literal.as_term()))
            }
        }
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
    pub fn literal(&self, index: ModuleTermIndex) -> Option<ActivatedModuleOperandRef<'_>> {
        let role = self
            .module
            .literal_image
            .project_dense(index, self.literals.roles())?;
        self.literals
            .select_role(role)
            .map(|selection| ActivatedModuleOperandRef { selection })
    }

    /// Borrow the nonforgable literal-semantic authority of this exact
    /// executable generation.
    ///
    /// The capability cannot outlive this wrapper and exposes no portable
    /// ordinal, Store, backing, semantic root, or topology count.
    #[doc(hidden)]
    #[must_use]
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    pub fn lexical_semantic_capability(&self) -> ActivatedModuleLiteralSemanticCapability<'_> {
        self.literals.lexical_semantic_capability()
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
    ) -> Result<ActivatedModuleOperandRef<'_>, ActivatedModuleOperandRejection> {
        match value {
            ModuleValue::Small(value) => self
                .literals
                .select_inline_small(*value)
                .map(|selection| ActivatedModuleOperandRef { selection })
                .map_err(|_| ActivatedModuleOperandRejection::InlineRepresentation),
            ModuleValue::Atom(atom) => {
                let atom = self
                    .atom(*atom)
                    .ok_or(ActivatedModuleOperandRejection::ForeignLocus)?;
                self.literals
                    .select_inline_atom(atom)
                    .map(|selection| ActivatedModuleOperandRef { selection })
                    .map_err(|_| ActivatedModuleOperandRejection::InlineRepresentation)
            }
            ModuleValue::Nil => Ok(ActivatedModuleOperandRef {
                selection: self.literals.select_inline_nil(),
            }),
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
