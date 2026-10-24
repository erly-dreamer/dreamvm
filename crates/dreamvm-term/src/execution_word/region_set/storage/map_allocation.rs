//! Checked direct map-allocation views shared by semantic readers and GC.

use super::*;

/// One exact role carried by a direct map allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectMapAllocationField {
    /// A BEAM value stored in a FlatMap, leaf, or public keys tuple.
    PublicValue(ExecutionWord),
    /// A private HAMT node, leaf, or collision-tuple edge.
    PrivateMapLink(DirectReference),
}

/// Typed direct map allocation shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectMapAllocationKind {
    /// Public FlatMap head, including its actual keys-tuple edge.
    FlatMap { pair_count: usize },
    /// Public HAMT head. `bitmap` selects private node links.
    HamtHead { bitmap: u16, map_size: usize },
    /// Private bitmap node.
    Bitmap { bitmap: u16 },
    /// Private key/value leaf cons.
    Leaf,
    /// Private ordered collision tuple.
    Collision { entry_count: usize },
}

/// A source-qualified view over one exact direct map allocation.
pub(super) struct DirectMapAllocationView<'source, 'owner> {
    source: &'source LiveB5Source<'owner>,
    space: DirectSpace,
    start: usize,
    end: usize,
    kind: DirectMapAllocationKind,
}

impl<'source, 'owner> DirectMapAllocationView<'source, 'owner> {
    /// Classify one exact direct allocation, including private map nodes.
    ///
    /// Ordinary direct objects return `Ok(None)`. A marked private start with
    /// an unsupported header or malformed map shape fails closed.
    pub(super) fn at(
        source: &'source LiveB5Source<'owner>,
        space: DirectSpace,
        start: usize,
    ) -> Result<Option<Self>, B5RelocationRejection> {
        let location = RelocationWordLocation::Direct { space, index: start };
        let metadata = source.start_metadata(space, start)?;
        if !matches!(metadata.shape, DirectStartShape::Boxed | DirectStartShape::Cons) {
            return Ok(None);
        }

        if metadata.shape == DirectStartShape::Cons {
            if !metadata.private_map_allocation {
                return Ok(None);
            }
            let end = start
                .checked_add(2)
                .filter(|end| *end <= direct_live_len(source, space))
                .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index: start })?;
            return Ok(Some(Self {
                source,
                space,
                start,
                end,
                kind: DirectMapAllocationKind::Leaf,
            }));
        }

        let header = match source
            .word(space, start)?
            .decode_control()
            .map_err(|error| B5RelocationRejection::InvalidObjectStorage {
                space,
                index: start,
                error,
            })? {
            ObjectStorageControl::Header(header) => header,
            _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
        };
        let kind = header.kind();
        if !metadata.private_map_allocation && kind != ObjectKind::FlatMap && kind != ObjectKind::HamtMap {
            return Ok(None);
        }
        if metadata.private_map_allocation && kind != ObjectKind::HamtMap && kind != ObjectKind::Tuple {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }

        let live_len = direct_live_len(source, space);
        let end = usize::try_from(
            header
                .checked_end_word(
                    u64::try_from(start).map_err(|_| {
                        B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index: start }
                    })?,
                    u64::try_from(live_len).map_err(|_| {
                        B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index: start }
                    })?,
                )
                .map_err(|_| B5RelocationRejection::DirectObjectOutsideLiveExtent {
                    space,
                    index: start,
                })?,
        )
        .map_err(|_| B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index: start })?;
        let payload = usize::try_from(header.payload_words()).map_err(|_| {
            B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index: start }
        })?;
        let allocation_kind = match (metadata.private_map_allocation, kind) {
            (false, ObjectKind::FlatMap) => {
                let pair_count = payload
                    .checked_sub(2)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                let count = source.word(space, start + 1)?.raw();
                if count
                    != u64::try_from(pair_count)
                        .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?
                {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                DirectMapAllocationKind::FlatMap { pair_count }
            }
            (false, ObjectKind::HamtMap) => {
                if payload < 2 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                let bitmap = checked_bitmap(source.word(space, start + 1)?.raw(), location)?;
                let map_size = usize::try_from(source.word(space, start + 2)?.raw())
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
                if map_size == 0 || bitmap.count_ones() as usize != payload - 2 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                DirectMapAllocationKind::HamtHead { bitmap, map_size }
            }
            (true, ObjectKind::HamtMap) => {
                if payload < 1 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                let bitmap = checked_bitmap(source.word(space, start + 1)?.raw(), location)?;
                if bitmap.count_ones() as usize != payload - 1 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                DirectMapAllocationKind::Bitmap { bitmap }
            }
            (true, ObjectKind::Tuple) => {
                if payload < 2 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                DirectMapAllocationKind::Collision { entry_count: payload }
            }
            (true, _) => return Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
            (false, _) => return Ok(None),
        };
        if end <= start {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        Ok(Some(Self {
            source,
            space,
            start,
            end,
            kind: allocation_kind,
        }))
    }

    /// Exact allocation kind after shape and extent validation.
    pub(super) const fn kind(&self) -> DirectMapAllocationKind {
        self.kind
    }

    /// Whole semantic span in direct heap words.
    pub(super) fn semantic_words(&self) -> u64 {
        let physical_words = self.end - self.start;
        let semantic_words = match self.kind {
            DirectMapAllocationKind::FlatMap { .. }
            | DirectMapAllocationKind::Leaf
            | DirectMapAllocationKind::Collision { .. } => physical_words,
            DirectMapAllocationKind::HamtHead { bitmap, .. } => {
                2 + bitmap.count_ones() as usize
            }
            DirectMapAllocationKind::Bitmap { bitmap } => {
                1 + bitmap.count_ones() as usize
            }
        };
        u64::try_from(semantic_words).expect("a direct allocation span fits u64")
    }

    /// Visit value-bearing fields and private links in physical order.
    pub(super) fn visit_fields(
        &self,
        mut visit: impl FnMut(DirectMapAllocationField) -> Result<(), B5RelocationRejection>,
    ) -> Result<(), B5RelocationRejection> {
        let (first, private_links) = match self.kind {
            DirectMapAllocationKind::FlatMap { .. } => (self.start + 2, false),
            DirectMapAllocationKind::HamtHead { .. } => (self.start + 3, true),
            DirectMapAllocationKind::Bitmap { .. } => (self.start + 2, true),
            DirectMapAllocationKind::Leaf => (self.start, false),
            DirectMapAllocationKind::Collision { .. } => (self.start + 1, true),
        };
        for index in first..self.end {
            let location = RelocationWordLocation::Direct {
                space: self.space,
                index,
            };
            let word = self
                .source
                .word(self.space, index)?
                .decode_execution()
                .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                    location,
                    error,
                })?;
            if private_links {
                let DecodedExecutionWord::Direct(reference) = word.decode().map_err(|error| {
                    B5RelocationRejection::InvalidExecutionWord { location, error }
                })? else {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                };
                let target = self.source.direct_allocation_coordinate(reference, location)?;
                if !target.metadata.private_map_allocation {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                let target_view = Self::at(self.source, target.space, target.index)?
                    .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                if matches!(self.kind, DirectMapAllocationKind::Collision { .. })
                    && target_view.kind != DirectMapAllocationKind::Leaf
                {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                visit(DirectMapAllocationField::PrivateMapLink(reference))?;
            } else {
                validate_public_map_value(self.source, word, location)?;
                visit(DirectMapAllocationField::PublicValue(word))?;
            }
        }
        Ok(())
    }
}

fn direct_live_len(source: &LiveB5Source<'_>, space: DirectSpace) -> usize {
    match space {
        DirectSpace::Young => source.descriptor.young_len,
        DirectSpace::Old => source.descriptor.old_len,
    }
}

fn checked_bitmap(
    raw: u64,
    _location: RelocationWordLocation,
) -> Result<u16, B5RelocationRejection> {
    u16::try_from(raw).map_err(|_| B5RelocationRejection::TraversalBoundExceeded)
}

fn validate_public_map_value(
    source: &LiveB5Source<'_>,
    word: ExecutionWord,
    location: RelocationWordLocation,
) -> Result<(), B5RelocationRejection> {
    match word
        .decode()
        .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
    {
        DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Nil => Ok(()),
        DecodedExecutionWord::NonValue => {
            Err(B5RelocationRejection::PrivateDescriptorEscaped { location })
        }
        DecodedExecutionWord::Direct(reference) => {
            source.direct_coordinate(reference, location)?;
            Ok(())
        }
        DecodedExecutionWord::External(reference) => source.validate_external(reference, location),
    }
}
