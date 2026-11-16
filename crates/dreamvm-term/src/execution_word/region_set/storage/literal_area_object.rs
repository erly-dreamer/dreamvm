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
        Self::in_core(source.core, reference, location)
    }

    #[inline]
    pub(super) fn in_core(
        core: &'area RegionSetCore,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<Self, B5RelocationRejection> {
        let (slot, area) = Self::binding_in_core(core, reference, location)?;
        Self::from_binding(slot, area, reference, location)
    }

    #[inline]
    pub(super) fn binding_in_core(
        core: &'area RegionSetCore,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<(ColdDescriptorSlot, &'area ResidentLiteralArea), B5RelocationRejection> {
        let index = reference
            .owner_slot()
            .checked_sub(1)
            .ok_or(B5RelocationRejection::ExternalSlotOutOfBounds { location })?
            as usize;
        let slot = core
            .cold
            .get(index)
            .filter(|_| index < core.descriptor.cold_len)
            .ok_or(B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
        let ColdRecord::LiteralArea(area) = &slot.record else {
            return Err(B5RelocationRejection::ExternalShapeMismatch { location });
        };
        Ok((
            ColdDescriptorSlot {
                generation: slot.generation,
                age: slot.age,
                placement: slot.placement,
            },
            area,
        ))
    }

    pub(super) fn at_draft(
        draft: &'area B5Draft,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<Self, B5RelocationRejection> {
        let (slot, area) = draft.literal_area_binding(reference, location)?;
        Self::from_binding(slot, area, reference, location)
    }

    pub(super) fn from_binding(
        slot: ColdDescriptorSlot,
        area: &'area ResidentLiteralArea,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<Self, B5RelocationRejection> {
        let (root, words) = area
            .resolve_public_external_root_and_words(reference)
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

    #[inline]
    pub(super) fn cons_fields(
        &self,
        location: RelocationWordLocation,
    ) -> Result<Option<(ExecutionWord, ExecutionWord)>, B5RelocationRejection> {
        if self.shape() != FragmentObjectShape::Cons || self.words.len() != 2 {
            return Ok(None);
        }
        Ok(Some((
            self.execution_value(self.words[0], location)?,
            self.execution_value(self.words[1], location)?,
        )))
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
                if !self.area.contains_public_reference(reference) {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                let kind = match reference.kind() {
                    FragmentReferenceKind::Boxed => ExternalKind::Boxed,
                    FragmentReferenceKind::Cons => ExternalKind::Cons,
                };
                ExecutionWord::external(kind, self.binding_slot, reference.word_offset().get())
            }
            DecodedFragmentStorageWord::Header(_) => {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
        };
        value.map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })
    }
}
