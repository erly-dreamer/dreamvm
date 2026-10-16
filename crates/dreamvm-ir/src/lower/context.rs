//! Per-module lowering state: the atom and literal builders and validated local-fun plans.

use std::cell::RefCell;

use dreamvm_loader::{LiteralIndex, ModuleRepr};
use erly_beam_disasm::{Lambda, Operand as DisasmOperand};
use erly_symbols::Atom;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    CanonicalLocalFunProjection, IrError, LocalFunDeclaration, LocalFunDeclarationError,
    LocalFunDeclarations, ModuleAtomIndex, ModuleTermIndex, ModuleValue, PortableAtomImageBuilder,
    PortableModuleAtomImage, PortableModuleTerm, PortableModuleTermImage, PortableTermImageId,
};

pub(super) struct ModuleLoweringContext<'a> {
    pub(super) atoms: PortableAtomImageBuilder,
    term_image_id: PortableTermImageId,
    source_literals: &'a dreamvm_loader::PortableModuleLiteralImage,
    appended: RefCell<Vec<PortableModuleTerm>>,
}

impl<'a> ModuleLoweringContext<'a> {
    pub(super) fn for_module(module: &'a ModuleRepr) -> Result<Self, IrError> {
        let context = Self {
            atoms: PortableAtomImageBuilder::new(),
            term_image_id: PortableTermImageId::mint(),
            source_literals: &module.literal_image,
            appended: RefCell::new(Vec::new()),
        };
        for atom in &module.atoms {
            context.atoms.intern(atom)?;
        }
        for literal in module.literal_image.iter() {
            context.intern_etf_atoms(literal)?;
        }
        if let Some(attributes) = &module.attributes {
            context.intern_etf_atoms(attributes)?;
        }
        if let Some(compile_info) = &module.compile_info {
            context.intern_etf_atoms(compile_info)?;
        }
        Ok(context)
    }

    fn intern_etf_atoms(&self, term: &erly_etf::Term) -> Result<(), IrError> {
        match term {
            erly_etf::Term::Atom(atom) => {
                self.atoms.intern(atom)?;
            }
            erly_etf::Term::Tuple(elements) => {
                for element in elements {
                    self.intern_etf_atoms(element)?;
                }
            }
            erly_etf::Term::List { elements, tail } => {
                for element in elements {
                    self.intern_etf_atoms(element)?;
                }
                self.intern_etf_atoms(tail)?;
            }
            erly_etf::Term::Map(pairs) => {
                for (key, value) in pairs {
                    self.intern_etf_atoms(key)?;
                    self.intern_etf_atoms(value)?;
                }
            }
            erly_etf::Term::Export(export) => {
                self.atoms.intern(&export.module)?;
                self.atoms.intern(&export.function)?;
            }
            erly_etf::Term::NativeRecord(record) => {
                self.atoms.intern(&record.module)?;
                self.atoms.intern(&record.name)?;
                for (field, value) in &record.fields {
                    self.atoms.intern(field)?;
                    self.intern_etf_atoms(value)?;
                }
            }
            erly_etf::Term::NewFun(fun) => {
                self.atoms.intern(&fun.module)?;
                self.atoms.intern(fun.pid.node())?;
                for value in &fun.free_vars {
                    self.intern_etf_atoms(value)?;
                }
            }
            erly_etf::Term::Pid(pid) => {
                self.atoms.intern(pid.node())?;
            }
            erly_etf::Term::Port(port) => {
                self.atoms.intern(port.node())?;
            }
            erly_etf::Term::Reference(reference) => {
                self.atoms.intern(reference.node())?;
            }
            erly_etf::Term::SmallInteger(_)
            | erly_etf::Term::Integer(_)
            | erly_etf::Term::BigInt(_)
            | erly_etf::Term::Float(_)
            | erly_etf::Term::Nil
            | erly_etf::Term::Binary(_)
            | erly_etf::Term::BitBinary(_) => {}
        }
        Ok(())
    }

    pub(super) fn finish(self) -> (PortableModuleAtomImage, PortableModuleTermImage) {
        (
            self.atoms.finish(),
            PortableModuleTermImage::from_parts_with_id(
                self.term_image_id,
                self.source_literals.clone(),
                self.appended.into_inner(),
            ),
        )
    }

    pub(super) fn intern_atom(&self, atom: &Atom) -> Result<ModuleAtomIndex, IrError> {
        self.atoms.intern(atom)
    }

    pub(super) fn append_portable_term(
        &self,
        term: PortableModuleTerm,
    ) -> Result<ModuleTermIndex, IrError> {
        match &term {
            PortableModuleTerm::Etf(term) => self.intern_etf_atoms(term)?,
            PortableModuleTerm::LocalFun(fun) => {
                self.atoms.intern(&fun.module)?;
                self.atoms.intern(&fun.function)?;
            }
        }
        let mut appended = self.appended.borrow_mut();
        let ordinal = self
            .source_literals
            .len()
            .checked_add(appended.len())
            .ok_or(IrError::ModuleTermImageIndexOverflow)?;
        let index = ModuleTermIndex::from_ordinal(self.term_image_id, ordinal)?;
        appended
            .try_reserve(1)
            .map_err(|_| IrError::ModuleTermImageStorage)?;
        appended.push(term);
        Ok(index)
    }

    pub(super) fn exact_source_literal(
        &self,
        index: LiteralIndex,
        value: &erly_etf::Term,
    ) -> Result<ModuleValue, IrError> {
        if self.source_literals.get(index) != Some(value) {
            return Err(IrError::LiteralProvenanceMismatch { index: index.get() });
        }
        Ok(ModuleValue::Image(ModuleTermIndex::from_ordinal(
            self.term_image_id,
            index.get() as usize,
        )?))
    }
}

#[derive(Debug)]
pub(super) struct ValidatedLocalFunPlan<'a> {
    pub(super) source: &'a [Lambda],
    target_functions: Vec<usize>,
    canonical: Vec<CanonicalLocalFunProjection>,
    rows: Vec<LocalFunDeclaration>,
}

pub(super) struct LocalFunLoweringContext<'a> {
    pub(super) source: &'a [Lambda],
    pub(super) declarations: &'a LocalFunDeclarations,
    pub(super) portable_roots: &'a [Option<ModuleTermIndex>],
}

impl<'a> ValidatedLocalFunPlan<'a> {
    pub(super) fn validate(module: &'a ModuleRepr) -> Result<Self, IrError> {
        let mut canonical_lookup: FxHashMap<(u32, u32), usize> = FxHashMap::default();
        canonical_lookup
            .try_reserve(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        let mut canonical: Vec<CanonicalLocalFunProjection> = Vec::new();
        canonical
            .try_reserve_exact(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        let mut target_functions = Vec::new();
        target_functions
            .try_reserve_exact(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        let mut rows = Vec::new();
        rows.try_reserve_exact(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;

        if module.lambdas.is_empty() {
            return Ok(Self {
                source: &module.lambdas,
                target_functions,
                canonical,
                rows,
            });
        }

        let mut requested_labels = FxHashSet::default();
        requested_labels
            .try_reserve(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        requested_labels.extend(module.lambdas.iter().map(|lambda| lambda.label));
        let mut label_owners = FxHashMap::default();
        label_owners
            .try_reserve(requested_labels.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        for (function_index, function) in module.functions.iter().enumerate() {
            for instruction in &function.instructions {
                let [DisasmOperand::U(raw_label)] = instruction.args.as_slice() else {
                    continue;
                };
                if instruction.op.name != "label" {
                    continue;
                }
                let label = u32::try_from(*raw_label)
                    .map_err(|_| IrError::LabelNumberOutOfRange { label: *raw_label })?;
                if !requested_labels.contains(&label) {
                    continue;
                }
                if label_owners.insert(label, function_index).is_some() {
                    return Err(IrError::AmbiguousLabelOwner { label });
                }
            }
        }
        let mut target_labels = FxHashSet::default();
        target_labels
            .try_reserve(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;

        for (ordinal, lambda) in module.lambdas.iter().enumerate() {
            let invalid = |reason| IrError::InvalidLocalFunDeclaration {
                row: ordinal,
                reason,
            };
            if lambda.module != module.name {
                return Err(invalid(LocalFunDeclarationError::ModuleMismatch));
            }
            i32::try_from(lambda.old_index)
                .map_err(|_| invalid(LocalFunDeclarationError::LegacyIndexOverflow))?;
            let ordinal_u32 = u32::try_from(ordinal)
                .map_err(|_| invalid(LocalFunDeclarationError::LegacyIndexOverflow))?;
            if lambda.old_index != ordinal_u32 {
                return Err(invalid(LocalFunDeclarationError::TablePositionMismatch));
            }
            let callable_arity = lambda
                .arity
                .checked_sub(lambda.num_free)
                .ok_or_else(|| invalid(LocalFunDeclarationError::FreeArityExceedsTotal))?;
            u8::try_from(callable_arity)
                .map_err(|_| invalid(LocalFunDeclarationError::CallableArityOverflow))?;
            let target_function = label_owners
                .get(&lambda.label)
                .copied()
                .ok_or_else(|| invalid(LocalFunDeclarationError::MissingTarget))?;
            if !target_labels.insert(lambda.label) {
                return Err(invalid(LocalFunDeclarationError::DuplicateTarget));
            }
            target_functions.push(target_function);

            if let Some(&projection_index) = canonical_lookup.get(&(lambda.index, callable_arity)) {
                canonical[projection_index].last_ordinal = ordinal;
            } else {
                canonical_lookup.insert((lambda.index, callable_arity), canonical.len());
                canonical.push(CanonicalLocalFunProjection {
                    key: (lambda.index, callable_arity),
                    first_ordinal: ordinal,
                    last_ordinal: ordinal,
                });
            }
        }

        canonical.sort_unstable_by_key(|projection| projection.key);

        Ok(Self {
            source: &module.lambdas,
            target_functions,
            canonical,
            rows,
        })
    }

    pub(super) fn lower(
        self,
        functions: &[erly_beam_disasm::Function],
        portable: &ModuleLoweringContext<'_>,
    ) -> Result<LocalFunDeclarations, IrError> {
        let mut rows = self.rows;
        for (ordinal, lambda) in self.source.iter().enumerate() {
            let target = &functions[self.target_functions[ordinal]];
            rows.push(LocalFunDeclaration {
                declared_function: portable.intern_atom(&lambda.function)?,
                function: portable.intern_atom(&target.name)?,
                total_arity: lambda.arity,
                callable_arity: lambda.arity - lambda.num_free,
                fun_label: lambda.label,
                index: lambda.index,
                old_index: i32::try_from(lambda.old_index)
                    .expect("complete FunT validation proves signed old_index"),
                num_free: lambda.num_free,
                old_uniq: lambda.old_uniq,
            });
        }
        Ok(LocalFunDeclarations {
            rows,
            canonical: self.canonical,
        })
    }
}
