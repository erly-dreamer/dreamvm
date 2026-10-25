//! Checked ordinary object fields in one retained literal area.
//!
//! Fragment-local words are not process words. Only a field classified as a
//! value is normalized through the selected area's current process binding.

use super::*;

pub(super) struct LiteralAreaObjectView<'area> {
    area: &'area ResidentLiteralArea,
    binding_slot: u32,
    generation: DescriptorSlotGeneration,
    root: ResolvedFragmentRoot,
    words: &'area [FragmentStorageWord],
}

impl<'area> LiteralAreaObjectView<'area> {
    pub(super) fn at(
        source: &'area LiveB5Source<'_>,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<Self, B5RelocationRejection> {
        let (slot, area) = source.literal_area_binding(reference, location)?;
        Self::from_binding(slot, area, reference, location)
    }

    pub(super) fn at_draft(
        draft: &'area B5Draft,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<Self, B5RelocationRejection> {
        let (slot, area) = draft.literal_area_binding(reference, location)?;
        Self::from_binding(slot, area, reference, location)
    }

    fn from_binding(
        slot: ColdDescriptorSlot,
        area: &'area ResidentLiteralArea,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<Self, B5RelocationRejection> {
        let root = area
            .resolve_external_root(reference)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        if area
            .fragment_storage()
            .is_private_map_allocation(root)
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
        {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        let words = area
            .object_words(root)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        Ok(Self {
            area,
            binding_slot: reference.owner_slot(),
            generation: slot.generation,
            root,
            words,
        })
    }

    pub(super) const fn shape(&self) -> FragmentObjectShape {
        self.root.shape()
    }

    pub(super) const fn generation(&self) -> DescriptorSlotGeneration {
        self.generation
    }

    pub(super) const fn root(&self) -> ResolvedFragmentRoot {
        self.root
    }

    pub(super) const fn area(&self) -> &'area ResidentLiteralArea {
        self.area
    }

    pub(super) const fn physical_words(&self) -> usize {
        self.words.len()
    }

    pub(super) fn words(&self) -> &'area [FragmentStorageWord] {
        self.words
    }

    pub(super) fn visit_public_values(
        &self,
        location: RelocationWordLocation,
        mut visit: impl FnMut(ExecutionWord) -> Result<(), B5RelocationRejection>,
    ) -> Result<(), B5RelocationRejection> {
        for index in 0..self.words.len() {
            if let Some(value) = self.public_value_at(index, location)? {
                visit(value)?;
            }
        }
        Ok(())
    }

    pub(super) fn public_value_at(
        &self,
        index: usize,
        location: RelocationWordLocation,
    ) -> Result<Option<ExecutionWord>, B5RelocationRejection> {
        if index >= self.words.len() {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let first = match self.shape() {
            FragmentObjectShape::Cons => 0,
            FragmentObjectShape::Tuple | FragmentObjectShape::NativeRecord => 1,
            FragmentObjectShape::Fun => 1 + FRAGMENT_FUN_METADATA_WORDS,
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            FragmentObjectShape::Float
            | FragmentObjectShape::BigInt
            | FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef => return Ok(None),
        };
        if first > self.words.len() {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        (index >= first)
            .then(|| self.execution_value(self.words[index], location))
            .transpose()
    }

    pub(super) fn execution_value(
        &self,
        word: FragmentStorageWord,
        location: RelocationWordLocation,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let value = match word
            .decode()
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
        {
            DecodedFragmentStorageWord::Small(value) => ExecutionWord::small(value),
            DecodedFragmentStorageWord::Atom(index) => ExecutionWord::atom(index),
            DecodedFragmentStorageWord::Nil => Ok(ExecutionWord::nil()),
            DecodedFragmentStorageWord::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
            DecodedFragmentStorageWord::Local(reference) => {
                if reference.segment() != self.area.segment() {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                let root = self
                    .area
                    .fragment_storage()
                    .resolve_reference(reference)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                return self
                    .area
                    .external_word_for_root(self.binding_slot, root)
                    .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            DecodedFragmentStorageWord::Header(_) => {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
        };
        value.map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })
    }
}
