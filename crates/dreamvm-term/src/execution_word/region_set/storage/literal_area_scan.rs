//! First-hit semantic scan for one retiring literal area.

use super::*;

/// One source span in OTP's copy-literals GC-need scan order.
///
/// Fragment variants identify one fragment each. The ordinal preserves the
/// original queue order and permits the scan to stop between fragments.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetLiteralAreaGcNeedRootSpan {
    /// The current exception value (`fvalue(1)`).
    Fvalue,
    /// The stopped interpreter stack.
    Stack,
    /// The abandoned heap capacity, if the selected process owns one.
    AbandonedHeap,
    /// The actual process dictionary bucket array, in storage order.
    Dictionary,
    /// One process message fragment.
    MbufFragment,
    /// One matched-message fragment.
    MatchedMessageFragment,
    /// The exact live argument-register prefix.
    ArgumentRegisters,
}

/// Source-qualified allocation coordinates for one attached message fragment.
///
/// The receipt is minted with the incoming message's atomic term-tail commit.
/// Each original or appended hfrag retains one ordered component boundary.
/// A literal copy can append after other messages have appended their own
/// cohorts. Cold objects retain exact generation-qualified slots because
/// those slots can be reused independently and need not increase numerically.
/// The owner layout generation makes the coordinates stale after relocation.
struct RegionSetLiteralAreaFragmentSpanData {
    owner_generation: RegionOwnerGeneration,
    layout_generation: u64,
    direct_start: usize,
    direct_end: usize,
    first_cold_end: usize,
    additional_components: BuildBox<FragmentSpanComponent>,
    cold_loci: BuildBox<(usize, DescriptorSlotGeneration)>,
}

#[derive(Clone, Copy)]
struct FragmentSpanComponent {
    direct_start: usize,
    direct_end: usize,
    cold_start: usize,
    cold_end: usize,
}

/// Opaque, move-only custody for one message carrier's attached fragments.
///
/// The payload is allocated during incoming term-copy preparation. Keeping the
/// public receipt to one pointer lets Inbox retain it without copying the
/// range metadata or cold-slot list.
#[doc(hidden)]
pub struct RegionSetLiteralAreaFragmentSpan(ControlBox<RegionSetLiteralAreaFragmentSpanData>);

const _: () = assert!(
    core::mem::size_of::<RegionSetLiteralAreaFragmentSpan>() == core::mem::size_of::<usize>()
);

impl core::fmt::Debug for RegionSetLiteralAreaFragmentSpan {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("RegionSetLiteralAreaFragmentSpan")
            .finish_non_exhaustive()
    }
}

impl RegionSetLiteralAreaFragmentSpan {
    /// Mint the immutable source coordinates from one prepared incoming tail.
    pub(super) fn from_committed_tail(
        owner_generation: RegionOwnerGeneration,
        layout_generation: u64,
        direct_start: usize,
        direct_end: usize,
        cold_loci: BuildBox<(usize, DescriptorSlotGeneration)>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        if direct_start > direct_end {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let first_cold_end = cold_loci.len();
        let additional_components = BuildVec::new_in(capture_allocator()).into_boxed_slice();
        let data = RegionSetLiteralAreaFragmentSpanData {
            owner_generation,
            layout_generation,
            direct_start,
            direct_end,
            first_cold_end,
            additional_components,
            cold_loci,
        };
        let handle = ControlBox::try_new_in(data, allocator_api2::alloc::Global)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        Ok(Self(handle))
    }

    pub(super) fn owner_generation(&self) -> RegionOwnerGeneration {
        self.0.owner_generation
    }

    pub(super) fn layout_generation(&self) -> u64 {
        self.0.layout_generation
    }

    #[cfg(test)]
    pub(super) fn direct_range(&self) -> (usize, usize) {
        (self.0.direct_start, self.0.direct_end)
    }

    pub(super) fn direct_ranges(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.components()
            .map(|component| (component.direct_start, component.direct_end))
            .filter(|(start, end)| start < end)
    }

    fn components(&self) -> impl Iterator<Item = FragmentSpanComponent> + '_ {
        core::iter::once(FragmentSpanComponent {
            direct_start: self.0.direct_start,
            direct_end: self.0.direct_end,
            cold_start: 0,
            cold_end: self.0.first_cold_end,
        })
        .chain(self.0.additional_components.iter().copied())
    }

    pub(super) fn component_count(&self) -> usize {
        1 + self.0.additional_components.len()
    }

    fn component(&self, index: usize) -> Option<FragmentSpanComponent> {
        if index == 0 {
            Some(FragmentSpanComponent {
                direct_start: self.0.direct_start,
                direct_end: self.0.direct_end,
                cold_start: 0,
                cold_end: self.0.first_cold_end,
            })
        } else {
            self.0.additional_components.get(index - 1).copied()
        }
    }

    pub(super) fn cold_loci(&self) -> &[(usize, DescriptorSlotGeneration)] {
        &self.0.cold_loci
    }

    /// Prepare a flat receipt for an append to this same message carrier.
    ///
    /// The caller prepares this before publishing the owner replacement. The
    /// two inputs may describe non-adjacent allocations, but both must name
    /// the same unchanged owner layout. Their cold slots remain in original
    /// hfrag order even when the allocator reuses a lower vacant index.
    pub(super) fn prepare_append(
        &self,
        appended: &Self,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        if self.owner_generation() != appended.owner_generation()
            || self.layout_generation() != appended.layout_generation()
        {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let component_count = self
            .component_count()
            .checked_add(appended.component_count())
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let additional_count = component_count - 1;
        let mut additional = BuildVec::new_in(capture_allocator());
        additional
            .try_reserve_exact(additional_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&additional, additional_count) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        let mut previous_end = None;
        for (start, end) in self.direct_ranges().chain(appended.direct_ranges()) {
            if previous_end.is_some_and(|previous| previous > start) {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            previous_end = Some(end);
        }
        let cold_count = self
            .cold_loci()
            .len()
            .checked_add(appended.cold_loci().len())
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let mut cold_loci = BuildVec::new_in(capture_allocator());
        cold_loci
            .try_reserve_exact(cold_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&cold_loci, cold_count) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        additional.extend(self.0.additional_components.iter().copied());
        let old_cold_count = self.cold_loci().len();
        for component in appended.components() {
            additional.push(FragmentSpanComponent {
                direct_start: component.direct_start,
                direct_end: component.direct_end,
                cold_start: old_cold_count
                    .checked_add(component.cold_start)
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?,
                cold_end: old_cold_count
                    .checked_add(component.cold_end)
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?,
            });
        }
        let additional_components = finish_exact_build_box(additional, additional_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        cold_loci.extend(self.cold_loci().iter().copied());
        cold_loci.extend(appended.cold_loci().iter().copied());
        let cold_loci = finish_exact_build_box(cold_loci, cold_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let data = RegionSetLiteralAreaFragmentSpanData {
            owner_generation: self.owner_generation(),
            layout_generation: appended.layout_generation(),
            direct_start: self.0.direct_start,
            direct_end: self.0.direct_end,
            first_cold_end: self.0.first_cold_end,
            additional_components,
            cold_loci,
        };
        ControlBox::try_new_in(data, allocator_api2::alloc::Global)
            .map(Self)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)
    }

    /// Prepare this carrier's replacement coordinates from the same physical
    /// collection plan that writes the candidate. Each original component
    /// remains a separate hfrag boundary. Cold slots may move in any order.
    pub(super) fn prepare_collection_remap(
        &self,
        source: &LiveB5Source<'_>,
        destination: &RegionSetCore,
        collection: &B5CollectionPlan,
    ) -> Result<Self, B5RelocationRejection> {
        if source.marker().generation() != self.owner_generation()
            || source.core.layout_generation != self.layout_generation()
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        visit_fragment_allocations(source, self, |error| error, |_| Ok(()))?;
        let retained = collection.retained_fragments.as_ref();
        let mut additional = BuildVec::new_in(capture_allocator());
        additional
            .try_reserve_exact(self.component_count() - 1)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        let cold_count = self
            .cold_loci()
            .iter()
            .filter(|(slot, _)| {
                collection
                    .cold
                    .destination_by_source_slot
                    .get(*slot)
                    .is_some_and(|destination| *destination != COLLECTION_UNMAPPED)
            })
            .count();
        let mut cold_loci = BuildVec::new_in(capture_allocator());
        cold_loci
            .try_reserve_exact(cold_count)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        let mut first = None;
        for component in self.components() {
            let mut source_index = component.direct_start;
            let mut direct_start = None;
            let mut direct_end = 0;
            while source_index < component.direct_end {
                let retained =
                    retained.ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                let end = super::direct_object_end(source, DirectSpace::Young, source_index)?;
                if end > component.direct_end
                    || source_index < retained.source_start
                    || source_index >= retained.source_end
                {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                let mapped =
                    retained.destination_by_source_start[source_index - retained.source_start];
                if mapped == COLLECTION_UNMAPPED
                    || direct_start.is_some_and(|_| mapped != direct_end)
                {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                direct_start.get_or_insert(mapped);
                direct_end = mapped
                    .checked_add(end - source_index)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                source_index = end;
            }
            let cold_start = cold_loci.len();
            for &(source_slot, generation) in self
                .cold_loci()
                .get(component.cold_start..component.cold_end)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?
            {
                if source.slot(source_slot)?.generation != generation
                    || collection
                        .retained_fragment_cold
                        .get(source_slot)
                        .is_none_or(|mark| *mark == 0)
                {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                let destination_slot = *collection
                    .cold
                    .destination_by_source_slot
                    .get(source_slot)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                if destination_slot == COLLECTION_UNMAPPED {
                    let (_, plan, record) = source.record_pointer(source_slot)?;
                    let released_binding =
                        collection.literal_release.as_ref().is_some_and(|release| {
                            plan.kind == DescriptorRecordKind::ResidentLiteralArea
                                && release.cold.get(source_slot).copied() == Some(1)
                                && record.literal_area().same_source(&release.area)
                        });
                    if !released_binding {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                    // The exact selected Area binding retires after every
                    // reference is rewritten by this same release plan. It
                    // contributes no ordinary allocation to the original
                    // component. Keep all other loci and component boundaries.
                    continue;
                }
                cold_loci.push((
                    destination_slot,
                    *collection
                        .cold
                        .destination_generations
                        .get(destination_slot)
                        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                ));
            }
            let mapped = FragmentSpanComponent {
                direct_start: direct_start.unwrap_or(0),
                direct_end: if direct_start.is_some() {
                    direct_end
                } else {
                    0
                },
                cold_start,
                cold_end: cold_loci.len(),
            };
            if first.is_none() {
                first = Some(mapped);
            } else {
                additional.push(mapped);
            }
        }
        let first = first.ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        let additional_components = finish_exact_build_box(additional, self.component_count() - 1)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        let cold_loci = finish_exact_build_box(cold_loci, cold_count)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        let data = RegionSetLiteralAreaFragmentSpanData {
            owner_generation: destination.marker.generation(),
            layout_generation: destination.layout_generation,
            direct_start: first.direct_start,
            direct_end: first.direct_end,
            first_cold_end: first.cold_end,
            additional_components,
            cold_loci,
        };
        ControlBox::try_new_in(data, allocator_api2::alloc::Global)
            .map(Self)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)
    }
}

/// Exact semantic extent and area-reference result for one attached fragment.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegionSetLiteralAreaFragmentScan {
    /// Full semantic words in this fragment's original allocation cohort.
    pub semantic_words: u64,
    /// Whether any term-bearing field refers to the retiring literal area.
    pub references_area: bool,
}

/// Read-only view of named spans from the existing complete root inventory.
///
/// `span_count` returns `None` when the exact span is unavailable, and
/// `Some(0)` only when a source proves that the phase is empty. Each
/// `inspect_span` call returns the full semantic length even when
/// `is_area_reference` returns true before the end of the span. The inventory
/// visitor may stop checking terms at that first match. It must preserve the
/// original bucket ordering for dictionaries and expose each fragment as its
/// own span.
#[doc(hidden)]
pub trait RegionSetLiteralAreaGcNeedRootSource {
    /// Number of source spans in this phase, or `None` if its exact extent is
    /// unavailable.
    fn span_count(&self, span: RegionSetLiteralAreaGcNeedRootSpan) -> Option<usize>;

    /// Check one source span and return its complete semantic length.
    fn inspect_span(
        &self,
        span: RegionSetLiteralAreaGcNeedRootSpan,
        ordinal: usize,
        is_area_reference: &mut dyn FnMut(crate::ExecutionWord) -> bool,
    ) -> Option<u64>;

    /// Borrow one source-owned carrier receipt and its total attached size.
    ///
    /// The receipt retains ordered original and appended hfrag components.
    /// `MbufFragment` and `MatchedMessageFragment` enumerate carriers in OTP
    /// order; the term inspector charges and may stop at each component. A
    /// missing receipt is not an empty carrier.
    fn fragment_span(
        &self,
        _span: RegionSetLiteralAreaGcNeedRootSpan,
        _ordinal: usize,
    ) -> Option<(&RegionSetLiteralAreaFragmentSpan, usize)> {
        None
    }
}

/// Exact attached Fragment allocations that remain outside the process heap
/// through this collection. The caller selects carriers from their committed
/// placement and mailbox policy before lending the existing receipt vector.
/// This physical source is independent of the semantic GC-need scan.
#[doc(hidden)]
pub trait RegionSetRetainedFragmentSource {
    /// Number of selected attached carrier receipts in publication order.
    fn retained_fragment_count(&self) -> usize;

    /// Borrow the exact receipt at one selected carrier position.
    fn retained_fragment_span(&self, index: usize) -> Option<&RegionSetLiteralAreaFragmentSpan>;
}

pub(super) struct NoRetainedFragments;

impl RegionSetRetainedFragmentSource for NoRetainedFragments {
    fn retained_fragment_count(&self) -> usize {
        0
    }

    fn retained_fragment_span(&self, _index: usize) -> Option<&RegionSetLiteralAreaFragmentSpan> {
        None
    }
}

impl RegionSetRetainedFragmentSource for Box<[RegionSetLiteralAreaFragmentSpan]> {
    fn retained_fragment_count(&self) -> usize {
        self.len()
    }

    fn retained_fragment_span(&self, index: usize) -> Option<&RegionSetLiteralAreaFragmentSpan> {
        self.as_ref().get(index)
    }
}

/// Mutable custody of the original unread message carrier during CLA copying.
///
/// The payload ordinal comes from the sealed complete-root inventory. A
/// carrier exists even when its original payload reused a literal and attached
/// no allocations. This purpose-specific loan is separate from GC-need Mbuf
/// spans, which enumerate only actual attached fragments.
#[doc(hidden)]
pub trait RegionSetLiteralMessageCarrierSource {
    /// Return the original or already extended receipt and semantic extent.
    /// An absent outer `Option` means the payload ordinal names no carrier.
    fn carrier(
        &self,
        payload_root: usize,
    ) -> Option<(Option<&RegionSetLiteralAreaFragmentSpan>, usize)>;

    /// Check the carrier and aggregate word bounds before an owner swap.
    fn prepare_copy_words(
        &mut self,
        payload_root: usize,
        added_words: usize,
    ) -> Result<usize, RegionSetTermBuildRejection>;

    /// Replace the carrier's receipt after the prepared copy commits.
    ///
    /// All storage and arithmetic are admitted by `prepare_copy_words` and
    /// the term owner's precommit flat receipt preparation.
    fn publish_copy(
        &mut self,
        payload_root: usize,
        combined: RegionSetLiteralAreaFragmentSpan,
        total_words: usize,
    );
}

/// Walk every allocation retained by one original message carrier. This
/// ordered component walk is shared by GC-need accounting and CLA field copying;
/// neither may infer the cohort from its current payload root reachability.
pub(super) enum FragmentAllocation<'source> {
    Direct {
        start: usize,
        end: usize,
        metadata: DirectStartMetadata,
    },
    Cold {
        index: usize,
        record: &'source ColdRecord,
    },
}

pub(super) fn visit_fragment_allocations<'source, E>(
    source: &'source LiveB5Source<'_>,
    fragment: &RegionSetLiteralAreaFragmentSpan,
    map_error: impl Fn(B5RelocationRejection) -> E,
    mut visit: impl FnMut(FragmentAllocation<'source>) -> Result<(), E>,
) -> Result<(), E> {
    if source.marker().generation() != fragment.owner_generation()
        || source.core.layout_generation != fragment.layout_generation()
    {
        return Err(map_error(
            B5RelocationRejection::CandidateReachabilityMismatch,
        ));
    }
    let mut previous_direct_end = None;
    let mut previous_cold_end = 0;
    for component in fragment.components() {
        if component.cold_start != previous_cold_end
            || (component.direct_start < component.direct_end
                && previous_direct_end.is_some_and(|end| end > component.direct_start))
        {
            return Err(map_error(
                B5RelocationRejection::CandidateReachabilityMismatch,
            ));
        }
        if component.direct_start < component.direct_end {
            previous_direct_end = Some(component.direct_end);
        }
        previous_cold_end = component.cold_end;
        visit_fragment_component_allocations(source, fragment, component, &map_error, &mut visit)?;
    }
    if previous_cold_end != fragment.cold_loci().len() {
        return Err(map_error(
            B5RelocationRejection::CandidateReachabilityMismatch,
        ));
    }
    Ok(())
}

fn visit_fragment_component_allocations<'source, E>(
    source: &'source LiveB5Source<'_>,
    fragment: &RegionSetLiteralAreaFragmentSpan,
    component: FragmentSpanComponent,
    map_error: &impl Fn(B5RelocationRejection) -> E,
    visit: &mut impl FnMut(FragmentAllocation<'source>) -> Result<(), E>,
) -> Result<(), E> {
    if component.direct_start > component.direct_end
        || component.direct_end > source.descriptor.young_len
    {
        return Err(map_error(
            B5RelocationRejection::CandidateReachabilityMismatch,
        ));
    }
    let mut index = component.direct_start;
    while index < component.direct_end {
        let metadata = source
            .start_metadata(DirectSpace::Young, index)
            .map_err(map_error)?;
        if metadata.placement != HeapObjectPlacement::Fragment {
            return Err(map_error(
                B5RelocationRejection::CandidateReachabilityMismatch,
            ));
        }
        let end = super::direct_object_end(source, DirectSpace::Young, index).map_err(map_error)?;
        if end > component.direct_end {
            return Err(map_error(
                B5RelocationRejection::CandidateReachabilityMismatch,
            ));
        }
        visit(FragmentAllocation::Direct {
            start: index,
            end,
            metadata,
        })?;
        index = end;
    }
    let cold = fragment
        .cold_loci()
        .get(component.cold_start..component.cold_end)
        .ok_or_else(|| map_error(B5RelocationRejection::CandidateReachabilityMismatch))?;
    for &(index, generation) in cold {
        let (slot, plan, record) = source.record_pointer(index).map_err(&map_error)?;
        if slot.generation != generation
            || slot.placement != HeapObjectPlacement::Fragment
            || plan.kind == DescriptorRecordKind::Vacant
        {
            return Err(map_error(
                B5RelocationRejection::CandidateReachabilityMismatch,
            ));
        }
        visit(FragmentAllocation::Cold { index, record })?;
    }
    Ok(())
}

impl RegionSetOwner {
    /// Inspect every allocation retained by one original message carrier.
    ///
    /// The receipt is source-qualified and survives fitting appends. Relocation
    /// advances the owner layout generation, making an old receipt stale.
    /// The maximum-work pass counts checked extents without inspecting their
    /// area references; the ordered first-hit pass enables that inspection.
    #[doc(hidden)]
    pub fn inspect_literal_area_fragment_span(
        &self,
        lease: &crate::SchedulerTermLease,
        fragment: &RegionSetLiteralAreaFragmentSpan,
        area: &crate::ResidentLiteralArea,
        check_references: bool,
    ) -> Result<RegionSetLiteralAreaFragmentScan, RegionSetCollectionRejection> {
        self.inspect_literal_area_fragment_span_component(
            lease,
            fragment,
            area,
            check_references,
            None,
        )
    }

    fn inspect_literal_area_fragment_span_component(
        &self,
        lease: &crate::SchedulerTermLease,
        fragment: &RegionSetLiteralAreaFragmentSpan,
        area: &crate::ResidentLiteralArea,
        check_references: bool,
        component_index: Option<usize>,
    ) -> Result<RegionSetLiteralAreaFragmentScan, RegionSetCollectionRejection> {
        self.root_scan_identity(lease)
            .map_err(RegionSetCollectionRejection::TermDomain)?;
        let (owner_generation, _) = self
            .owner_identity()
            .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?;
        if owner_generation != fragment.owner_generation() {
            return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
        }
        if !area.is_retiring()
            || area.outstanding_admissions() != 0
            || !area.belongs_to_vm(&lease.vm_identity_domain())
        {
            return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
        }

        let source = LiveB5Source::open(self).map_err(map_production_collection_rejection)?;
        if source.core.layout_generation != fragment.layout_generation() {
            return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
        }
        let is_area_reference = |word| word_refers_to_literal_area(&source, word, area);
        let mut result = RegionSetLiteralAreaFragmentScan::default();

        let mut inspect = |allocation: FragmentAllocation<'_>| {
            let (words, contains_reference) = match allocation {
                FragmentAllocation::Direct {
                    start,
                    end,
                    metadata,
                } => {
                    let root_is_literal = if metadata.private_map_allocation {
                        false
                    } else {
                        let root = source
                            .direct_root_word(DirectSpace::Young, start)
                            .map_err(map_production_collection_rejection)?;
                        source
                            .literal_origins
                            .iter()
                            .any(|entry| entry.word == root)
                    };
                    if root_is_literal {
                        return Ok(());
                    }
                    direct_allocation_semantic_words_and_reference(
                        &source,
                        DirectSpace::Young,
                        start,
                        end,
                        area,
                        &is_area_reference,
                        check_references && !result.references_area,
                    )?
                }
                FragmentAllocation::Cold { index, record } => {
                    if cold_literal_origin(&source, index) {
                        return Ok(());
                    }
                    let words = cold_allocation_semantic_words(record)
                        .map_err(map_production_collection_rejection)?;
                    let contains_reference = check_references
                        && !result.references_area
                        && cold_allocation_contains_area_reference(
                            &source,
                            index,
                            &is_area_reference,
                        )?;
                    (words, contains_reference)
                }
            };
            result.semantic_words = result
                .semantic_words
                .checked_add(
                    u64::try_from(words)
                        .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?,
                )
                .ok_or(RegionSetCollectionRejection::OwnerStorageInvariant)?;
            result.references_area |= contains_reference;
            Ok(())
        };
        if let Some(index) = component_index {
            let component = fragment
                .component(index)
                .ok_or(RegionSetCollectionRejection::OwnerStorageInvariant)?;
            visit_fragment_component_allocations(
                &source,
                fragment,
                component,
                &map_production_collection_rejection,
                &mut inspect,
            )?;
        } else {
            visit_fragment_allocations(
                &source,
                fragment,
                map_production_collection_rejection,
                &mut inspect,
            )?;
        }

        Ok(result)
    }
}

/// Semantic result of OTP's ordered retired-literal check.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegionSetLiteralAreaGcNeed {
    /// Whether a non-exception span contains a reference to the retiring area.
    pub needs_gc: bool,
    /// Complete semantic words charged through the first matching span.
    pub semantic_words_scanned: u64,
    /// OTP's precheck bound over every eligible semantic span, before the
    /// first-hit scan stops. More than CONTEXT_REDS scan units selects the
    /// check-GC reply without running the reference check.
    pub maximum_semantic_words: u64,
    /// Whether the matching `fvalue(1)` should be cleared before continuing.
    pub clear_fvalue: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct LiteralAreaGcNeedScan {
    receipt: RegionSetLiteralAreaGcNeed,
}

impl LiteralAreaGcNeedScan {
    pub(super) const fn gc_disabled() -> Self {
        Self {
            receipt: RegionSetLiteralAreaGcNeed {
                needs_gc: true,
                semantic_words_scanned: 0,
                maximum_semantic_words: 0,
                clear_fvalue: false,
            },
        }
    }

    /// Add one complete span, returning false after a non-fvalue first hit.
    pub(super) fn span(
        &mut self,
        semantic_words: u64,
        contains_area_reference: bool,
        fvalue: bool,
    ) -> Result<bool, super::RegionSetCollectionRejection> {
        self.receipt.semantic_words_scanned = self
            .receipt
            .semantic_words_scanned
            .checked_add(semantic_words)
            .ok_or(super::RegionSetCollectionRejection::OwnerStorageInvariant)?;
        if fvalue {
            self.receipt.clear_fvalue |= contains_area_reference;
            Ok(true)
        } else {
            self.receipt.needs_gc = contains_area_reference;
            Ok(!contains_area_reference)
        }
    }

    pub(super) const fn finish(self) -> RegionSetLiteralAreaGcNeed {
        self.receipt
    }
}

impl RegionSetOwner {
    /// Inspect OTP's ordered semantic spans for a reference to one retiring
    /// literal area.
    ///
    /// `roots` is a view over the already sealed complete root inventory. It
    /// supplies the non-heap spans in OTP order without creating another root
    /// list. The owner scans its non-fragment Young and Old allocations
    /// between those phases. Fragment phases remain separate so the scan can
    /// stop between exact original fragment boundaries. The returned word
    /// count charges each complete span before using its any-reference result.
    ///
    /// # Errors
    /// Returns a stale or foreign area, malformed owner storage, an unsupported
    /// legacy cold-map family, or a missing exact root span without changing
    /// roots or owner state.
    #[doc(hidden)]
    pub fn inspect_retired_literal_area_gc_need(
        &self,
        lease: &crate::SchedulerTermLease,
        roots: &impl RegionSetLiteralAreaGcNeedRootSource,
        area: &crate::ResidentLiteralArea,
        gc_disabled: bool,
    ) -> Result<RegionSetLiteralAreaGcNeed, RegionSetCollectionRejection> {
        self.root_scan_identity(lease)
            .map_err(RegionSetCollectionRejection::TermDomain)?;
        if !area.is_retiring()
            || area.outstanding_admissions() != 0
            || !area.belongs_to_vm(&lease.vm_identity_domain())
        {
            return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
        }
        if gc_disabled {
            return Ok(LiteralAreaGcNeedScan::gc_disabled().finish());
        }

        let source = LiveB5Source::open(self).map_err(map_production_collection_rejection)?;
        let is_area_reference = |word| word_refers_to_literal_area(&source, word, area);
        let mut scan = LiteralAreaGcNeedScan::default();
        scan.receipt.maximum_semantic_words =
            inspect_literal_area_maximum_words(self, lease, roots, &source, area)?;
        // OTP selects check_gc from the maximum-work estimate before touching
        // fvalue or running the first-hit area-reference scan.
        if scan.receipt.maximum_semantic_words > 4_000 * 512 {
            scan.receipt.needs_gc = true;
            return Ok(scan.finish());
        }

        if !inspect_root_phase(
            roots,
            RegionSetLiteralAreaGcNeedRootSpan::Fvalue,
            &is_area_reference,
            &mut scan,
            true,
            true,
        )? {
            return Ok(scan.finish());
        }
        if !inspect_root_phase(
            roots,
            RegionSetLiteralAreaGcNeedRootSpan::Stack,
            &is_area_reference,
            &mut scan,
            true,
            false,
        )? {
            return Ok(scan.finish());
        }
        if !inspect_owner_heap_span(
            &source,
            HeapSpan::Young,
            area,
            &is_area_reference,
            &mut scan,
            true,
        )? {
            return Ok(scan.finish());
        }
        if !inspect_root_phase(
            roots,
            RegionSetLiteralAreaGcNeedRootSpan::AbandonedHeap,
            &is_area_reference,
            &mut scan,
            false,
            false,
        )? {
            return Ok(scan.finish());
        }
        if !inspect_owner_heap_span(
            &source,
            HeapSpan::Old,
            area,
            &is_area_reference,
            &mut scan,
            true,
        )? {
            return Ok(scan.finish());
        }
        if !inspect_root_phase(
            roots,
            RegionSetLiteralAreaGcNeedRootSpan::Dictionary,
            &is_area_reference,
            &mut scan,
            true,
            false,
        )? {
            return Ok(scan.finish());
        }
        for span in [
            RegionSetLiteralAreaGcNeedRootSpan::MbufFragment,
            RegionSetLiteralAreaGcNeedRootSpan::MatchedMessageFragment,
        ] {
            if !inspect_fragment_phase(self, lease, roots, span, area, &mut scan, true)? {
                return Ok(scan.finish());
            }
        }
        if !inspect_root_phase(
            roots,
            RegionSetLiteralAreaGcNeedRootSpan::ArgumentRegisters,
            &is_area_reference,
            &mut scan,
            true,
            false,
        )? {
            return Ok(scan.finish());
        }
        Ok(scan.finish())
    }
}

fn inspect_literal_area_maximum_words(
    owner: &RegionSetOwner,
    lease: &crate::SchedulerTermLease,
    roots: &impl RegionSetLiteralAreaGcNeedRootSource,
    source: &LiveB5Source<'_>,
    area: &crate::ResidentLiteralArea,
) -> Result<u64, RegionSetCollectionRejection> {
    let no_reference = |_| false;
    let mut scan = LiteralAreaGcNeedScan::default();
    for span in [
        RegionSetLiteralAreaGcNeedRootSpan::Fvalue,
        RegionSetLiteralAreaGcNeedRootSpan::Stack,
    ] {
        inspect_root_phase(
            roots,
            span,
            &no_reference,
            &mut scan,
            true,
            span == RegionSetLiteralAreaGcNeedRootSpan::Fvalue,
        )?;
    }
    inspect_owner_heap_span(
        source,
        HeapSpan::Young,
        area,
        &no_reference,
        &mut scan,
        false,
    )?;
    inspect_root_phase(
        roots,
        RegionSetLiteralAreaGcNeedRootSpan::AbandonedHeap,
        &no_reference,
        &mut scan,
        false,
        false,
    )?;
    inspect_owner_heap_span(source, HeapSpan::Old, area, &no_reference, &mut scan, false)?;
    inspect_root_phase(
        roots,
        RegionSetLiteralAreaGcNeedRootSpan::Dictionary,
        &no_reference,
        &mut scan,
        true,
        false,
    )?;
    for span in [
        RegionSetLiteralAreaGcNeedRootSpan::MbufFragment,
        RegionSetLiteralAreaGcNeedRootSpan::MatchedMessageFragment,
    ] {
        inspect_fragment_phase(owner, lease, roots, span, area, &mut scan, false)?;
    }
    Ok(scan.finish().semantic_words_scanned)
}

pub(super) fn word_refers_to_literal_area(
    source: &LiveB5Source<'_>,
    word: crate::ExecutionWord,
    area: &crate::ResidentLiteralArea,
) -> bool {
    if source
        .literal_origins
        .iter()
        .any(|entry| entry.word == word && entry.origin.matches_literal_area(area))
    {
        return true;
    }
    let Ok(DecodedExecutionWord::External(reference)) = word.decode() else {
        return false;
    };
    source
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .is_ok_and(|(_, binding)| binding.same_source(area))
}

#[derive(Clone, Copy)]
enum HeapSpan {
    Young,
    Old,
}

fn inspect_root_phase(
    roots: &impl RegionSetLiteralAreaGcNeedRootSource,
    span: RegionSetLiteralAreaGcNeedRootSpan,
    is_area_reference: &impl Fn(crate::ExecutionWord) -> bool,
    scan: &mut LiteralAreaGcNeedScan,
    exactly_one: bool,
    fvalue: bool,
) -> Result<bool, RegionSetCollectionRejection> {
    let count = roots
        .span_count(span)
        .ok_or(RegionSetCollectionRejection::LiteralRootSpanUnavailable { span, ordinal: 0 })?;
    if exactly_one && count != 1 {
        return Err(RegionSetCollectionRejection::LiteralRootSpanUnavailable { span, ordinal: 0 });
    }

    for ordinal in 0..count {
        let mut found = false;
        let mut check = |word| {
            if !found {
                found = is_area_reference(word);
            }
            found
        };
        let semantic_words = roots
            .inspect_span(span, ordinal, &mut check)
            .ok_or(RegionSetCollectionRejection::LiteralRootSpanUnavailable { span, ordinal })?;
        if fvalue && semantic_words != 1 {
            return Err(RegionSetCollectionRejection::LiteralRootSpanUnavailable { span, ordinal });
        }
        if !scan.span(semantic_words, found, fvalue)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn inspect_fragment_phase(
    owner: &RegionSetOwner,
    lease: &crate::SchedulerTermLease,
    roots: &impl RegionSetLiteralAreaGcNeedRootSource,
    span: RegionSetLiteralAreaGcNeedRootSpan,
    area: &crate::ResidentLiteralArea,
    scan: &mut LiteralAreaGcNeedScan,
    check_references: bool,
) -> Result<bool, RegionSetCollectionRejection> {
    let count = roots
        .span_count(span)
        .ok_or(RegionSetCollectionRejection::LiteralRootSpanUnavailable { span, ordinal: 0 })?;
    for ordinal in 0..count {
        let (fragment, retained_words) = roots
            .fragment_span(span, ordinal)
            .ok_or(RegionSetCollectionRejection::LiteralRootSpanUnavailable { span, ordinal })?;
        if !scan_fragment_components(
            fragment.component_count(),
            retained_words,
            scan,
            check_references,
            |component| {
                owner.inspect_literal_area_fragment_span_component(
                    lease,
                    fragment,
                    area,
                    check_references,
                    Some(component),
                )
            },
        )? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn scan_fragment_components(
    component_count: usize,
    retained_words: usize,
    scan: &mut LiteralAreaGcNeedScan,
    check_references: bool,
    mut inspect: impl FnMut(
        usize,
    )
        -> Result<RegionSetLiteralAreaFragmentScan, RegionSetCollectionRejection>,
) -> Result<bool, RegionSetCollectionRejection> {
    let mut carrier_words = 0_u64;
    for component in 0..component_count {
        let observed = inspect(component)?;
        carrier_words = carrier_words
            .checked_add(observed.semantic_words)
            .ok_or(RegionSetCollectionRejection::OwnerStorageInvariant)?;
        if !scan.span(
            observed.semantic_words,
            check_references && observed.references_area,
            false,
        )? {
            // The complete maximum-work pass already validated this carrier.
            // OTP's first-hit pass stops at this hfrag boundary.
            return Ok(false);
        }
    }
    if carrier_words
        != u64::try_from(retained_words)
            .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?
    {
        return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
    }
    Ok(true)
}

fn inspect_owner_heap_span(
    source: &LiveB5Source<'_>,
    span: HeapSpan,
    area: &crate::ResidentLiteralArea,
    is_area_reference: &impl Fn(crate::ExecutionWord) -> bool,
    scan: &mut LiteralAreaGcNeedScan,
    check_references: bool,
) -> Result<bool, RegionSetCollectionRejection> {
    let mut semantic_words = 0u64;
    let mut found = false;
    let (space, end) = match span {
        HeapSpan::Young => (DirectSpace::Young, source.descriptor.young_len),
        HeapSpan::Old => (DirectSpace::Old, source.descriptor.old_len),
    };

    let mut index = 0;
    while index < end {
        let metadata = source
            .start_metadata(space, index)
            .map_err(map_production_collection_rejection)?;
        let root_is_literal = if metadata.private_map_allocation {
            false
        } else {
            let root = source
                .direct_root_word(space, index)
                .map_err(map_production_collection_rejection)?;
            source
                .literal_origins
                .iter()
                .any(|entry| entry.word == root)
        };
        let object_end = super::direct_object_end(source, space, index)
            .map_err(map_production_collection_rejection)?;
        if metadata.placement == HeapObjectPlacement::Fragment {
            if matches!(span, HeapSpan::Old) {
                return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
            }
            index = object_end;
            continue;
        }
        if !root_is_literal {
            let (words, contains_reference) = direct_allocation_semantic_words_and_reference(
                source,
                space,
                index,
                object_end,
                area,
                is_area_reference,
                check_references && !found,
            )?;
            semantic_words = semantic_words
                .checked_add(
                    u64::try_from(words)
                        .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?,
                )
                .ok_or(RegionSetCollectionRejection::OwnerStorageInvariant)?;
            found |= contains_reference;
        }
        index = object_end;
    }

    for index in 0..source.descriptor.cold_len {
        let (slot, plan, record) = source
            .record_pointer(index)
            .map_err(map_production_collection_rejection)?;
        if plan.kind == DescriptorRecordKind::Vacant
            || (slot.age == HeapObjectAge::Old) != matches!(span, HeapSpan::Old)
        {
            continue;
        }
        if slot.placement == HeapObjectPlacement::Fragment {
            if matches!(span, HeapSpan::Old) {
                return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
            }
            continue;
        }
        if cold_literal_origin(source, index) {
            continue;
        }
        let words =
            cold_allocation_semantic_words(record).map_err(map_production_collection_rejection)?;
        semantic_words = semantic_words
            .checked_add(
                u64::try_from(words)
                    .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?,
            )
            .ok_or(RegionSetCollectionRejection::OwnerStorageInvariant)?;
        if check_references && !found {
            found = cold_allocation_contains_area_reference(source, index, is_area_reference)?;
        }
    }

    scan.span(semantic_words, found, false)
}

/// Visit only checked term fields of one exact direct allocation. Map private
/// links retain their role and source coordinates; ordinary fields are public
/// values. This is shared by the GC-need span scan and the unread CLA copier.
pub(super) fn visit_direct_allocation_fields(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    start: usize,
    end: usize,
    mut visit: impl FnMut(super::DirectMapAllocationField) -> Result<(), B5RelocationRejection>,
) -> Result<(), B5RelocationRejection> {
    if let Some(map) = super::DirectMapAllocationView::at(source, space, start)? {
        if map.end() != end {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        return map.visit_fields(visit);
    }
    super::collection::visit_direct_public_values(source, space, start, end, |location, value| {
        visit(super::DirectMapAllocationField::PublicValue { location, value })
    })
}

fn direct_allocation_semantic_words_and_reference(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
    end: usize,
    area: &crate::ResidentLiteralArea,
    is_area_reference: &impl Fn(crate::ExecutionWord) -> bool,
    inspect_fields: bool,
) -> Result<(usize, bool), RegionSetCollectionRejection> {
    let found = if inspect_fields {
        direct_allocation_contains_area_reference(
            source,
            space,
            index,
            end,
            area,
            is_area_reference,
        )?
    } else {
        false
    };
    let words = super::collection::direct_object_heap_words(source, space, index, end)
        .map_err(map_production_collection_rejection)?;
    Ok((words, found))
}

pub(super) fn direct_allocation_contains_area_reference(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    start: usize,
    end: usize,
    area: &crate::ResidentLiteralArea,
    is_area_reference: &impl Fn(crate::ExecutionWord) -> bool,
) -> Result<bool, RegionSetCollectionRejection> {
    let mut found = false;
    visit_direct_allocation_fields(source, space, start, end, |field| {
        if !found {
            found = match field {
                super::DirectMapAllocationField::PublicValue { value, .. } => {
                    is_area_reference(value)
                }
                super::DirectMapAllocationField::PrivateMapLink {
                    location,
                    target:
                        super::DirectMapAllocationLink::LiteralArea {
                            reference,
                            generation,
                            kind,
                        },
                } => {
                    let (slot, binding) =
                        source.literal_area_map_binding(reference, kind, location)?;
                    if slot.generation != generation {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                    binding.same_source(area)
                }
                super::DirectMapAllocationField::PrivateMapLink { .. } => false,
            };
        }
        Ok(())
    })
    .map_err(map_production_collection_rejection)?;
    Ok(found)
}

fn cold_literal_origin(source: &LiveB5Source<'_>, index: usize) -> bool {
    source.literal_origins.iter().any(|entry| {
        matches!(entry.word.decode(), Ok(DecodedExecutionWord::External(reference))
            if reference.owner_slot() as usize == index + 1)
    })
}

fn cold_allocation_semantic_words(record: &ColdRecord) -> Result<usize, B5RelocationRejection> {
    match record.kind() {
        DescriptorRecordKind::ResidentLiteralArea => Ok(0),
        DescriptorRecordKind::ResidentMagicRef | DescriptorRecordKind::ResidentResource => {
            Ok(ERTS_MAGIC_REF_WORDS)
        }
        DescriptorRecordKind::ResidentMatchContext => Ok(ERL_SUB_BITS_WORDS),
        DescriptorRecordKind::ResidentNativeRecord => record
            .native_record()
            .children
            .len()
            .checked_add(RECORD_INST_HEADER_WORDS - 1)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded),
        _ => record.ordinary_heap_words(),
    }
}

fn cold_allocation_contains_area_reference(
    source: &LiveB5Source<'_>,
    index: usize,
    is_area_reference: &impl Fn(crate::ExecutionWord) -> bool,
) -> Result<bool, RegionSetCollectionRejection> {
    let (_, plan, _) = source
        .record_pointer(index)
        .map_err(map_production_collection_rejection)?;
    if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
        return Ok(false);
    }
    let mut found = false;
    RegionSetOwner::visit_unread_descriptor_fields(source, index, |_, fields| {
        if !found {
            found = fields.iter().copied().any(is_area_reference);
        }
        Ok(())
    })
    .map_err(|rejection| match rejection {
        FragmentHeapCopyRejection::Allocation => RegionSetCollectionRejection::AllocationFailure,
        _ => RegionSetCollectionRejection::OwnerStorageInvariant,
    })?;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::{
        LiteralAreaGcNeedScan, RegionSetLiteralAreaFragmentScan, RegionSetLiteralAreaGcNeed,
        RegionSetLiteralAreaGcNeedRootSource, RegionSetLiteralAreaGcNeedRootSpan,
        inspect_root_phase, scan_fragment_components,
    };

    #[test]
    fn attached_component_hit_stops_before_later_hfrag_charge() {
        let mut maximum = LiteralAreaGcNeedScan::default();
        assert!(
            scan_fragment_components(2, 30, &mut maximum, false, |index| {
                Ok(RegionSetLiteralAreaFragmentScan {
                    semantic_words: [13, 17][index],
                    references_area: index == 0,
                })
            })
            .unwrap()
        );
        assert_eq!(maximum.finish().semantic_words_scanned, 30);

        let mut first_hit = LiteralAreaGcNeedScan::default();
        let mut inspected = Vec::new();
        assert!(
            !scan_fragment_components(2, 30, &mut first_hit, true, |index| {
                inspected.push(index);
                Ok(RegionSetLiteralAreaFragmentScan {
                    semantic_words: [13, 17][index],
                    references_area: index == 0,
                })
            })
            .unwrap()
        );
        assert_eq!(inspected, [0]);
        let receipt = first_hit.finish();
        assert!(receipt.needs_gc);
        assert_eq!(receipt.semantic_words_scanned, 13);
    }

    struct RootsWithoutException;

    impl RegionSetLiteralAreaGcNeedRootSource for RootsWithoutException {
        fn span_count(&self, span: RegionSetLiteralAreaGcNeedRootSpan) -> Option<usize> {
            Some(if span == RegionSetLiteralAreaGcNeedRootSpan::Fvalue {
                1
            } else {
                0
            })
        }

        fn inspect_span(
            &self,
            span: RegionSetLiteralAreaGcNeedRootSpan,
            ordinal: usize,
            is_area_reference: &mut dyn FnMut(crate::ExecutionWord) -> bool,
        ) -> Option<u64> {
            if span != RegionSetLiteralAreaGcNeedRootSpan::Fvalue || ordinal != 0 {
                return None;
            }
            let non_value = crate::ExecutionWord::non_value();
            let _ = is_area_reference(non_value);
            Some(1)
        }
    }

    #[test]
    fn absent_exception_still_scans_the_single_non_value_slot() {
        let mut scan = LiteralAreaGcNeedScan::default();
        assert!(
            inspect_root_phase(
                &RootsWithoutException,
                RegionSetLiteralAreaGcNeedRootSpan::Fvalue,
                &|_| false,
                &mut scan,
                true,
                true,
            )
            .unwrap()
        );
        assert_eq!(
            scan.finish(),
            RegionSetLiteralAreaGcNeed {
                needs_gc: false,
                semantic_words_scanned: 1,
                maximum_semantic_words: 0,
                clear_fvalue: false,
            }
        );
    }

    #[test]
    fn fvalue_hit_clears_and_continues_before_a_full_span_hit() {
        let mut scan = LiteralAreaGcNeedScan::default();
        assert!(scan.span(1, true, true).unwrap());
        assert!(scan.span(19, false, false).unwrap());
        assert!(!scan.span(33, true, false).unwrap());
        assert_eq!(
            scan.finish(),
            RegionSetLiteralAreaGcNeed {
                needs_gc: true,
                semantic_words_scanned: 53,
                maximum_semantic_words: 0,
                clear_fvalue: true,
            }
        );
    }

    #[test]
    fn first_nonexception_hit_charges_the_whole_span_and_stops() {
        let mut scan = LiteralAreaGcNeedScan::default();
        assert!(scan.span(1, false, true).unwrap());
        assert!(scan.span(512, false, false).unwrap());
        assert!(!scan.span(513, true, false).unwrap());

        assert_eq!(
            scan.finish(),
            RegionSetLiteralAreaGcNeed {
                needs_gc: true,
                semantic_words_scanned: 1 + 512 + 513,
                maximum_semantic_words: 0,
                clear_fvalue: false,
            }
        );
    }

    #[test]
    fn gc_disabled_preserves_the_unsigned_zero_scan_result() {
        assert_eq!(
            LiteralAreaGcNeedScan::gc_disabled().finish(),
            RegionSetLiteralAreaGcNeed {
                needs_gc: true,
                semantic_words_scanned: 0,
                maximum_semantic_words: 0,
                clear_fvalue: false,
            }
        );
    }
}
