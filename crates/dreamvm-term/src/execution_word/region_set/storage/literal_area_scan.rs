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
/// Direct objects use their contiguous Young range. Cold objects retain exact
/// generation-qualified slots because those slots can be reused independently.
/// The owner layout generation makes the coordinates stale after relocation.
struct RegionSetLiteralAreaFragmentSpanData {
    owner_generation: RegionOwnerGeneration,
    layout_generation: u64,
    direct_start: usize,
    direct_end: usize,
    cold_loci: BuildBox<(usize, DescriptorSlotGeneration)>,
}

/// Opaque, move-only custody for one attached fragment's source coordinates.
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
        let data = RegionSetLiteralAreaFragmentSpanData {
            owner_generation,
            layout_generation,
            direct_start,
            direct_end,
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

    pub(super) fn direct_range(&self) -> (usize, usize) {
        (self.0.direct_start, self.0.direct_end)
    }

    pub(super) fn cold_loci(&self) -> &[(usize, DescriptorSlotGeneration)] {
        &self.0.cold_loci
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

    /// Borrow one source-owned fragment receipt and its original attached size.
    ///
    /// `MbufFragment` and `MatchedMessageFragment` must retain one receipt per
    /// actual owner fragment. A missing receipt is not an empty fragment.
    fn fragment_span(
        &self,
        _span: RegionSetLiteralAreaGcNeedRootSpan,
        _ordinal: usize,
    ) -> Option<(&RegionSetLiteralAreaFragmentSpan, usize)> {
        None
    }
}

impl RegionSetOwner {
    /// Inspect every allocation retained by one original attached fragment.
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
        let (direct_start, direct_end) = fragment.direct_range();
        if direct_start > direct_end || direct_end > source.descriptor.young_len {
            return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
        }
        let is_area_reference = |word| word_refers_to_literal_area(&source, word, area);
        let mut result = RegionSetLiteralAreaFragmentScan::default();

        let mut index = direct_start;
        while index < direct_end {
            let metadata = source
                .start_metadata(DirectSpace::Young, index)
                .map_err(map_production_collection_rejection)?;
            if metadata.placement != HeapObjectPlacement::Fragment {
                return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
            }
            let object_end = super::direct_object_end(&source, DirectSpace::Young, index)
                .map_err(map_production_collection_rejection)?;
            if object_end > direct_end {
                return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
            }
            let root_is_literal = if metadata.private_map_allocation {
                false
            } else {
                let root = source
                    .direct_root_word(DirectSpace::Young, index)
                    .map_err(map_production_collection_rejection)?;
                source
                    .literal_origins
                    .iter()
                    .any(|entry| entry.word == root)
            };
            if !root_is_literal {
                let (words, contains_reference) = direct_allocation_semantic_words_and_reference(
                    &source,
                    DirectSpace::Young,
                    index,
                    object_end,
                    area,
                    &is_area_reference,
                    check_references && !result.references_area,
                )?;
                result.semantic_words = result
                    .semantic_words
                    .checked_add(
                        u64::try_from(words)
                            .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?,
                    )
                    .ok_or(RegionSetCollectionRejection::OwnerStorageInvariant)?;
                result.references_area |= contains_reference;
            }
            index = object_end;
        }

        for &(index, generation) in fragment.cold_loci() {
            let (slot, plan, record) = source
                .record_pointer(index)
                .map_err(map_production_collection_rejection)?;
            if slot.generation != generation
                || slot.placement != HeapObjectPlacement::Fragment
                || plan.kind == DescriptorRecordKind::Vacant
            {
                return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
            }
            if cold_literal_origin(&source, index) {
                continue;
            }
            let words = cold_allocation_semantic_words(record)
                .map_err(map_production_collection_rejection)?;
            result.semantic_words = result
                .semantic_words
                .checked_add(
                    u64::try_from(words)
                        .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?,
                )
                .ok_or(RegionSetCollectionRejection::OwnerStorageInvariant)?;
            if check_references && !result.references_area {
                result.references_area =
                    cold_allocation_contains_area_reference(&source, index, &is_area_reference)?;
            }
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

fn word_refers_to_literal_area(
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
        let observed =
            owner.inspect_literal_area_fragment_span(lease, fragment, area, check_references)?;
        if observed.semantic_words
            != u64::try_from(retained_words)
                .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?
        {
            return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
        }
        if !scan.span(
            observed.semantic_words,
            check_references && observed.references_area,
            false,
        )? {
            return Ok(false);
        }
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

fn direct_allocation_semantic_words_and_reference(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
    end: usize,
    area: &crate::ResidentLiteralArea,
    is_area_reference: &impl Fn(crate::ExecutionWord) -> bool,
    inspect_fields: bool,
) -> Result<(usize, bool), RegionSetCollectionRejection> {
    if let Some(view) = super::DirectMapAllocationView::at(source, space, index)
        .map_err(map_production_collection_rejection)?
    {
        let mut found = false;
        if inspect_fields {
            view.visit_fields(|field| {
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
                                    ..
                                },
                        } => {
                            let (slot, binding) =
                                source.literal_area_binding(reference, location)?;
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
        }
        return Ok((
            usize::try_from(view.semantic_words())
                .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?,
            found,
        ));
    }

    let start = source
        .start(space, index)
        .map_err(map_production_collection_rejection)?;
    let first = match start {
        DirectStartShape::Cons => Some(index),
        DirectStartShape::Boxed => {
            let header = match source
                .word(space, index)
                .map_err(map_production_collection_rejection)?
                .decode_control()
                .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?
            {
                ObjectStorageControl::Header(header) => header,
                _ => return Err(RegionSetCollectionRejection::OwnerStorageInvariant),
            };
            match header.kind() {
                ObjectKind::Tuple => Some(index + 1),
                ObjectKind::FlatMap => {
                    super::detach::direct_flat_map_shape(source, space, index)
                        .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?;
                    Some(index + 2)
                }
                _ => None,
            }
        }
        _ => return Err(RegionSetCollectionRejection::OwnerStorageInvariant),
    };
    let mut found = false;
    if let Some(first) = first.filter(|_| inspect_fields) {
        for index in first..end {
            let word = source
                .word(space, index)
                .map_err(map_production_collection_rejection)?
                .decode_execution()
                .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?;
            if is_area_reference(word) {
                found = true;
                break;
            }
        }
    }
    let words = super::collection::direct_object_heap_words(source, space, index, end)
        .map_err(map_production_collection_rejection)?;
    Ok((words, found))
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
        DescriptorRecordKind::ResidentMapOrigin | DescriptorRecordKind::HamtMap => Err(
            B5RelocationRejection::Source(B5ProjectionRejection::AllocationExtentMismatch),
        ),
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
    if matches!(
        plan.kind,
        DescriptorRecordKind::ResidentMapOrigin | DescriptorRecordKind::HamtMap
    ) {
        return Err(RegionSetCollectionRejection::OwnerStorageInvariant);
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
        LiteralAreaGcNeedScan, RegionSetLiteralAreaGcNeed, RegionSetLiteralAreaGcNeedRootSource,
        RegionSetLiteralAreaGcNeedRootSpan, inspect_root_phase,
    };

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
