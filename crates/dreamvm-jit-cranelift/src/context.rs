//! Portable material plans used by pointer-free object lowering.
//!
//! Values and material ordinals serialize into the artifact. This module owns
//! no runtime context, helper address table, or callable generation binding.

use dreamvm_ir::{BsMatchCommand, DreamModule, ModuleValue};
use dreamvm_term::Term;

use crate::artifact_material::{ArtifactMaterialEncodingError, SerializedArtifactMaterial};

/// Ordinal of one portable material in object emission order.
#[derive(Clone, Copy)]
pub(crate) struct MaterialRef {
    ordinal: usize,
}

impl MaterialRef {
    pub(crate) fn ordinal(self) -> usize {
        self.ordinal
    }
}

pub(crate) const MATERIAL_LITERAL_FLAG: u64 = 1 << 63;

#[derive(Clone, Copy)]
pub(crate) enum MaterialOperand {
    Immediate(u64),
    Literal(MaterialRef),
}

impl MaterialOperand {
    pub(crate) fn immediate(value: u64) -> Self {
        Self::Immediate(value)
    }

    pub(crate) fn literal(material: MaterialRef) -> Self {
        Self::Literal(material)
    }
}

#[derive(Clone, Copy)]
enum MaterialEntry {
    Literal(usize),
    ModuleLiteral(usize),
    Cases(usize),
    ModuleCases(usize),
    Encoding(usize),
    BsCommands(usize),
}

/// Why portable module material could not bind before native publication.
#[derive(Debug, thiserror::Error)]
pub enum MaterialBindingError {
    /// A coordinate does not belong to the exact activated module generation.
    #[error("foreign portable module coordinate reached native material binding")]
    ForeignCoordinate,
    /// The selected execution-word build cannot project a legacy native `Term`.
    #[error("resident lexical authority is unavailable to the legacy native ABI")]
    ResidentAuthorityUnavailable,
    /// Prepublication storage reservation failed.
    #[error("native material binding storage reservation failed")]
    Storage,
}

/// Portable values assembled while lowering one artifact definition.
#[derive(Default)]
#[allow(clippy::vec_box)]
pub(crate) struct MaterializationStore {
    literals: Vec<Box<Term>>,
    module_literals: Vec<Box<ModuleValue>>,
    cases: Vec<Box<Vec<(Term, u32)>>>,
    module_cases: Vec<Box<Vec<(ModuleValue, u32)>>>,
    encodings: Vec<Box<Vec<MaterialOperand>>>,
    bs_commands: Vec<Box<Vec<BsMatchCommand>>>,
    entries: Vec<MaterialEntry>,
}

impl MaterializationStore {
    pub(crate) fn serialize_artifact_materials(
        &self,
        module: &DreamModule,
    ) -> Result<Vec<SerializedArtifactMaterial>, (usize, ArtifactMaterialEncodingError)> {
        self.entries
            .iter()
            .enumerate()
            .map(|(ordinal, entry)| {
                let result = match *entry {
                    MaterialEntry::Literal(index) => {
                        SerializedArtifactMaterial::literal_etf(&self.literals[index])
                    }
                    MaterialEntry::ModuleLiteral(index) => {
                        SerializedArtifactMaterial::module_value_coordinate(
                            module,
                            *self.module_literals[index],
                        )
                    }
                    MaterialEntry::Cases(index) => {
                        SerializedArtifactMaterial::select_cases(&self.cases[index])
                    }
                    MaterialEntry::ModuleCases(index) => {
                        SerializedArtifactMaterial::module_select_cases(
                            module,
                            &self.module_cases[index],
                        )
                    }
                    MaterialEntry::Encoding(index) => {
                        let encoding = &self.encodings[index];
                        for operand in encoding.iter() {
                            if let MaterialOperand::Literal(material) = operand
                                && !matches!(
                                    self.entries.get(material.ordinal()),
                                    Some(
                                        MaterialEntry::Literal(_) | MaterialEntry::ModuleLiteral(_)
                                    )
                                )
                            {
                                return Err((
                                    ordinal,
                                    ArtifactMaterialEncodingError::InvalidLiteralReference {
                                        ordinal: material.ordinal(),
                                    },
                                ));
                            }
                        }
                        SerializedArtifactMaterial::operand_encoding(encoding)
                    }
                    MaterialEntry::BsCommands(index) => {
                        SerializedArtifactMaterial::bit_syntax_commands(&self.bs_commands[index])
                    }
                };
                result.map_err(|error| (ordinal, error))
            })
            .collect()
    }

    pub(crate) fn pin_literal(&mut self, value: Term) -> MaterialRef {
        let value = Box::new(value);
        let index = self.literals.len();
        self.literals.push(value);
        self.push_entry(MaterialEntry::Literal(index))
    }

    pub(crate) fn pin_module_value(&mut self, value: ModuleValue) -> MaterialRef {
        let value = Box::new(value);
        let index = self.module_literals.len();
        self.module_literals.push(value);
        self.push_entry(MaterialEntry::ModuleLiteral(index))
    }

    pub(crate) fn pin_cases(&mut self, value: Vec<(Term, u32)>) -> MaterialRef {
        let value = Box::new(value);
        let index = self.cases.len();
        self.cases.push(value);
        self.push_entry(MaterialEntry::Cases(index))
    }

    pub(crate) fn pin_module_cases(&mut self, value: Vec<(ModuleValue, u32)>) -> MaterialRef {
        let value = Box::new(value);
        let index = self.module_cases.len();
        self.module_cases.push(value);
        self.push_entry(MaterialEntry::ModuleCases(index))
    }

    pub(crate) fn pin_encodings(&mut self, value: Vec<MaterialOperand>) -> MaterialRef {
        let value = Box::new(value);
        let index = self.encodings.len();
        self.encodings.push(value);
        self.push_entry(MaterialEntry::Encoding(index))
    }

    pub(crate) fn pin_bs_commands(&mut self, value: Vec<BsMatchCommand>) -> (MaterialRef, usize) {
        let len = value.len();
        let value = Box::new(value);
        let index = self.bs_commands.len();
        self.bs_commands.push(value);
        (self.push_entry(MaterialEntry::BsCommands(index)), len)
    }

    fn push_entry(&mut self, entry: MaterialEntry) -> MaterialRef {
        let ordinal = self.entries.len();
        self.entries.push(entry);
        MaterialRef { ordinal }
    }

    #[cfg(test)]
    pub(crate) fn allocation_addresses_for_test(&self) -> Vec<usize> {
        let mut addresses = Vec::new();
        addresses.extend(
            self.literals
                .iter()
                .map(|value| std::ptr::from_ref(value.as_ref()) as usize),
        );
        addresses.extend(self.cases.iter().map(|value| value.as_ptr() as usize));
        addresses.extend(self.encodings.iter().map(|value| value.as_ptr() as usize));
        addresses.extend(
            self.projected_encodings
                .iter()
                .map(|value| value.as_ptr() as usize),
        );
        addresses.extend(self.bs_commands.iter().map(|value| value.as_ptr() as usize));
        addresses
    }
}
