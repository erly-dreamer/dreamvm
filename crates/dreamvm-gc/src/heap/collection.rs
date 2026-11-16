//! Root-inventory collection, root admission and post-collection refresh.

use super::*;
use allocator_api2::vec::Vec as AllocatorVec;
use dreamvm_alloc::OriginAllocator;

/// Reusable collection workspace owned by one scheduler worker.
///
/// Inert root words and unpublished Young staging stay cleared between uses.
/// No borrowed root slot or process authority survives a collection call.
#[doc(hidden)]
#[derive(Default)]
pub struct ProcessGcScratch {
    region: dreamvm_term::RegionSetGcScratch,
    roots: Vec<ExecutionWord>,
}

impl ProcessGcScratch {
    const ROOT_BYTES_LIMIT: usize = 32 * 1024;

    /// Release worker backing without collecting or mutating a process.
    pub fn clear(&mut self) {
        self.region.clear();
        self.roots = Vec::new();
    }

    fn recycle_roots(&mut self, mut roots: Vec<ExecutionWord>) {
        roots.clear();
        if roots.capacity() <= Self::ROOT_BYTES_LIMIT / core::mem::size_of::<ExecutionWord>() {
            self.roots = roots;
        }
    }
}

/// Borrowed custody of one queued incoming Fragment during collection.
///
/// The inventory retains these original carrier seats through preparation and
/// commit. The message ordinal also supplies literal-release scan order.
#[doc(hidden)]
pub struct ProcessRegionQueuedFragment<'roots> {
    /// Root category owned by this carrier before message conversion.
    pub kind: ProcessRegionQueuedFragmentKind,
    /// Exact receipt borrowed from the original queued carrier.
    pub source: Option<&'roots mut dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    /// Original semantic size, including allocations no longer reachable.
    pub fragment_words: usize,
    /// Original message position used before collection for literal scans.
    pub message_ordinal: Option<dreamvm_term::RegionSetLiteralMessageOrdinal>,
    /// Payload category ordinal, rebound to the sealed global root range.
    pub payload_root_ordinal: usize,
    /// Optional label category ordinal, rebound alongside the payload.
    pub label_root_ordinal: Option<usize>,
    /// Storage mode fixed by the message's original publication.
    pub off_heap: bool,
}

/// The original root owner of a queued fragment receipt.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessRegionQueuedFragmentKind {
    /// A published message with an original lane ordinal.
    Message,
    /// A resident alias payload awaiting signal-order validation.
    AliasSignal,
    /// A converted signal whose payload lives in its deferred builder.
    DeferredSignal,
    /// A withdrawn alias signal retained by its receiver's fold holder.
    FoldedAliasSignal,
}

/// Mutable carrier metadata lent only to unread literal-release copying.
///
/// Empty span seats remain present so a literal-only message can acquire its
/// first attached fragment through the original publication owner.
#[doc(hidden)]
pub struct ProcessRegionLiteralMessageCarrier<'roots> {
    /// Payload category ordinal, rebound to the sealed global root range.
    pub payload_root_ordinal: usize,
    /// Original attached-fragment receipt slot in this message carrier.
    pub source: &'roots mut Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    /// Original attached semantic extent in the same carrier.
    pub fragment_words: &'roots mut u32,
    /// Committed carrier mode, independent of later process-flag changes.
    pub off_heap: bool,
}

/// Unique loans of the Inbox's actual committed fragment aggregates.
#[doc(hidden)]
pub struct ProcessRegionLiteralMessageFragmentAccounting<'roots> {
    /// Attached semantic words in every queued message.
    pub queued_words: &'roots mut u32,
    /// Attached semantic words in queued on-heap-mode messages.
    pub queued_on_heap_words: &'roots mut u32,
    /// Number of queued message carriers with an attached Fragment.
    pub queued_span_count: &'roots mut usize,
}

/// Exact process policy supplied at the original collection boundary.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct ProcessRegionMaxHeapPolicy {
    pub limit: Option<usize>,
    pub kill: bool,
    pub include_shared_binaries: bool,
    pub off_heap_mailbox: bool,
    pub check_minor_before_full: bool,
}

/// Original allocation request and collection kind, retained once.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct ProcessRegionCollectionRequest {
    pub kind: RegionSetCollectionKind,
    pub min_heap_size: usize,
    pub capacity: ProcessRegionCollectionCapacity,
    pub max_heap: ProcessRegionMaxHeapPolicy,
}

/// Original pre-copy allocation quantities, including prospective blocks.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct ProcessRegionMaxHeapAdmission {
    pub total_words: usize,
    pub extra_young_words: usize,
    pub extra_old_words: usize,
    pub limit: usize,
    pub kill: bool,
}

#[derive(Clone, Copy)]
struct ProcessRegionCollectionBefore {
    request: ProcessRegionCollectionRequest,
    observation: ProcessHeapObservation,
    words: dreamvm_term::RegionSetHeapWordObservation,
    excluded_roots: Option<RegionSetCollectionRootRange>,
    started: Instant,
    young_cursor_heap_floor: usize,
}

/// Capacity policy selected from the original marked collection, published
/// only after its complete replacement and roots commit.
#[derive(Clone, Copy, Debug)]
struct SelectedCollectionLimits {
    young: usize,
    old: usize,
    grow_after_full: bool,
    adjusted: bool,
    marked: dreamvm_term::RegionSetCollectionMarkedFacts,
}

fn select_collection_limits(
    before: ProcessRegionCollectionBefore,
    facts: dreamvm_term::RegionSetCollectionMarkedFacts,
) -> SelectedCollectionLimits {
    let excluded = facts.excluded;
    let young_before = before
        .words
        .young_words
        .checked_sub(excluded.young_heap_words_before)
        .expect("exclusive young roots are a subset of the original heap");
    let old_before = before
        .words
        .old_words
        .checked_sub(excluded.old_heap_words_before)
        .expect("exclusive old roots are a subset of the original heap");
    let young_after = facts
        .heap_words_after
        .young_words
        .checked_sub(excluded.young_heap_words_after)
        .expect("exclusive young roots are a subset of the marked heap");
    let fragment_after = facts
        .heap_words_after
        .young_fragment_words
        .checked_sub(excluded.young_fragment_words_after)
        .expect("exclusive fragments are a subset of marked fragments");
    let heap_after = young_after
        .checked_sub(fragment_after)
        .expect("fragment occupancy is part of marked young occupancy");
    let mut geometry = MaxHeapSizeLimits {
        young: before.observation.max_heap_young_limit,
        old: before.observation.max_heap_old_limit,
    };
    let mut grow_after_full = before.observation.max_heap_grow_after_full;
    let adjusted = size_max_heap_limits_after_region_collection(
        &mut geometry,
        &mut grow_after_full,
        MaxHeapCollectionSizing {
            kind: before.request.kind,
            young_before,
            young_survivor_before: before
                .words
                .young_survivor_words
                .checked_sub(excluded.young_survivor_words_before)
                .expect("exclusive survivors are a subset of the mature prefix"),
            old_before,
            young_after: heap_after,
            min_heap_size: if before.request.kind != RegionSetCollectionKind::Hibernate
                && before.request.max_heap.limit.is_none_or(|limit| limit == 0)
            {
                before
                    .request
                    .min_heap_size
                    .max(before.young_cursor_heap_floor)
            } else {
                before.request.min_heap_size
            },
            capacity: before.request.capacity,
        },
    );
    SelectedCollectionLimits {
        young: geometry.young,
        old: geometry.old,
        grow_after_full,
        adjusted,
        marked: facts,
    }
}

impl SelectedCollectionLimits {
    fn physical_young_floor(
        self,
        kind: RegionSetCollectionKind,
        facts: dreamvm_term::RegionSetCollectionMarkedFacts,
    ) -> usize {
        if kind == RegionSetCollectionKind::Hibernate {
            return 0;
        }
        let semantic_after = facts
            .heap_words_after
            .young_words
            .checked_sub(facts.excluded.young_heap_words_after)
            .expect("exclusive young roots are a subset of the marked heap");
        let fragments = facts
            .heap_words_after
            .young_fragment_words
            .checked_sub(facts.excluded.young_fragment_words_after)
            .expect("exclusive fragments are a subset of marked fragments");
        let heap_after = semantic_after
            .checked_sub(fragments)
            .expect("fragment occupancy is part of marked young occupancy");
        facts
            .destination_young_words
            .saturating_add(self.young.saturating_sub(heap_after))
    }
}

fn minor_requires_full(
    before: ProcessRegionCollectionBefore,
    excluded: RegionSetCollectionExcludedReachability,
) -> bool {
    let mut words = before.words;
    words.old_words = words
        .old_words
        .checked_sub(excluded.old_heap_words_before)
        .expect("exclusive Old words are a subset of original occupancy");
    words.young_survivor_words = words
        .young_survivor_words
        .checked_sub(excluded.young_survivor_words_before)
        .expect("exclusive mature words are a subset of the original prefix");
    let old_binary = before
        .observation
        .bin_old_vheap
        .checked_sub(excluded.old_binary_credited_words_before)
        .expect("excluded Old credit belongs to the original policy");
    old_binary >= before.observation.bin_old_vheap_size
        || minor_collection_exceeds_old_space(words, before.observation.max_heap_old_limit)
}

/// Original admission ordering when an unsuccessful Minor precedes Full.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessRegionCollectionAdmissionStage {
    MinorBeforeFull,
    Collection,
}

/// One original collection awaiting max-event publication. The original heap
/// and complete roots remain with their process owner throughout this phase.
#[doc(hidden)]
pub struct ProcessRegionDeferredCollection {
    term: dreamvm_term::RegionSetDeferredCollection,
    before: ProcessRegionCollectionBefore,
    pub admission: ProcessRegionMaxHeapAdmission,
    pub stage: ProcessRegionCollectionAdmissionStage,
    excluded: RegionSetCollectionExcludedReachability,
}

impl core::fmt::Debug for ProcessRegionDeferredCollection {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ProcessRegionDeferredCollection")
            .field("term", &self.term)
            .field("admission", &self.admission)
            .finish_non_exhaustive()
    }
}

/// The sole original collection preparation or its one-use deferred phase.
#[doc(hidden)]
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "move the original retained plan without another fallible phase-transfer allocation"
)]
pub enum ProcessRegionCollectionAdmission {
    Prepare(ProcessRegionCollectionRequest),
    Resume(ProcessRegionDeferredCollection),
}

/// An actual completed collection or the same preparation awaiting admission.
#[doc(hidden)]
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "move the original retained plan without another fallible phase-transfer allocation"
)]
pub enum ProcessRegionCollectionOutcome {
    Completed(RegionSetGcCommit),
    Deferred(ProcessRegionDeferredCollection),
}

fn collection_max_heap_admission(
    before: ProcessRegionCollectionBefore,
    excluded: RegionSetCollectionExcludedReachability,
) -> ProcessRegionMaxHeapAdmission {
    let request = before.request;
    let policy = request.max_heap;
    let subtract = |value: usize, excluded: usize| {
        value
            .checked_sub(excluded)
            .expect("exclusive graph is a subset of original occupancy")
    };
    let young = subtract(before.words.young_words, excluded.young_heap_words_before);
    let fragments = subtract(
        before.words.young_fragment_words,
        excluded.young_fragment_words_before,
    );
    let old = subtract(before.words.old_words, excluded.old_heap_words_before);
    let mature = subtract(
        before.words.young_survivor_words,
        excluded.young_survivor_words_before,
    );
    let capacity = request.capacity;
    let young_capacity = before.observation.max_heap_young_limit;
    let old_capacity = before.observation.max_heap_old_limit;
    let minor_young = sizing::next_heap_size(
        young_capacity
            .saturating_sub(young.saturating_sub(fragments))
            .saturating_add(
                young.max(
                    capacity
                        .additional_words
                        .saturating_add(crate::STACK_HEAP_RESERVED_WORDS),
                ),
            )
            .max(request.min_heap_size),
        0,
    );
    let minor_old = if old_capacity == 0 && mature != 0 {
        sizing::next_heap_size(young, 1)
    } else {
        0
    };
    let (mut total, extra_young, extra_old) = match request.kind {
        RegionSetCollectionKind::Minor => (
            sizing::minor_collection_max_heap_words(
                young,
                fragments,
                mature,
                young_capacity,
                old_capacity,
                request.min_heap_size,
                capacity,
            ),
            minor_young,
            minor_old,
        ),
        RegionSetCollectionKind::Full | RegionSetCollectionKind::Hibernate => {
            let mut extra = sizing::next_heap_size(
                young
                    .saturating_add(old)
                    .saturating_add(capacity.stack_and_guard_words)
                    .max(request.min_heap_size),
                0,
            );
            let original_extra = extra;
            if request.kind == RegionSetCollectionKind::Full
                && extra == young_capacity
                && before.observation.max_heap_grow_after_full
            {
                extra = sizing::next_heap_size(extra, 1);
            }
            (
                young
                    .saturating_add(old)
                    .saturating_add(capacity.stack_and_guard_words)
                    .saturating_add(full_collection_max_heap_extra_words(
                        young,
                        fragments,
                        old,
                        young_capacity,
                        old_capacity,
                        capacity
                            .stack_and_guard_words
                            .saturating_sub(crate::STACK_HEAP_RESERVED_WORDS),
                        request.min_heap_size,
                    ))
                    .saturating_add(extra.saturating_sub(original_extra)),
                extra,
                0,
            )
        }
    };
    if policy.include_shared_binaries {
        let young = before
            .observation
            .bin_vheap
            .checked_sub(excluded.young_binary_credited_words_before)
            .expect("excluded Young credit belongs to the original policy");
        let old = before
            .observation
            .bin_old_vheap
            .checked_sub(excluded.old_binary_credited_words_before)
            .expect("excluded Old credit belongs to the original policy");
        total = total.saturating_add(young).saturating_add(old);
    }
    ProcessRegionMaxHeapAdmission {
        total_words: total,
        extra_young_words: extra_young,
        extra_old_words: extra_old,
        limit: policy.limit.unwrap_or(usize::MAX),
        kill: policy.kill,
    }
}

impl ProcessTermScope<'_> {
    /// Prepare the original literal area's prospective OLD block after Major.
    ///
    /// The complete stored key/value area selects capacity, independently of
    /// the subset still reachable in this process. `None` preserves a source
    /// whose internal containers have no qualified unique size yet.
    ///
    /// # Errors
    /// Returns source storage refusal or overflow without changing the heap.
    #[doc(hidden)]
    pub fn prepare_retired_persistent_literal_allocation(
        &self,
        source: &dreamvm_term::ResidentPersistentTermRelease,
        policy: ProcessRegionMaxHeapPolicy,
    ) -> Result<Option<ProcessRegionMaxHeapAdmission>, dreamvm_term::ResidentPersistentTermRejection>
    {
        let Some(area) = source.area() else {
            return Ok(None);
        };
        self.prepare_retired_literal_area_allocation(area, policy)
            .map(Some)
    }

    /// Prepare the original literal area's prospective OLD block after Major.
    ///
    /// The complete published area selects semantic capacity, independent of
    /// the subset still reachable in this process. Its physical source extent
    /// remains a separate copy quantity.
    #[doc(hidden)]
    pub fn prepare_retired_literal_area_allocation(
        &self,
        area: &dreamvm_term::ResidentLiteralArea,
        policy: ProcessRegionMaxHeapPolicy,
    ) -> Result<ProcessRegionMaxHeapAdmission, dreamvm_term::ResidentPersistentTermRejection> {
        let area_words = usize::try_from(area.original_semantic_words())
            .map_err(|_| dreamvm_term::ResidentPersistentTermRejection::SystemLimit)?;
        let young = self.policy.max_heap_limits.young;
        let old = super::sizing::next_heap_size(area_words, 0);
        let binary = if policy.include_shared_binaries {
            self.policy
                .bin_vheap()
                .checked_add(self.policy.bin_old_vheap())
        } else {
            Some(0)
        };
        let total = binary
            .and_then(|binary| young.checked_add(old)?.checked_add(binary))
            .ok_or(dreamvm_term::ResidentPersistentTermRejection::SystemLimit)?;
        Ok(ProcessRegionMaxHeapAdmission {
            total_words: total,
            // erl_gc.c::erts_garbage_collect_literals passes the current young
            // block as an extra in its max event, although it allocates OLD.
            extra_young_words: young,
            extra_old_words: old,
            limit: policy.limit.unwrap_or(usize::MAX),
            kill: policy.kill,
        })
    }

    /// Copy the retired source under the original complete root admission.
    ///
    /// The caller retains its completed ordinary Major and exclusive owner
    /// through retries. This physical copy refreshes roots and cold storage
    /// baseline without recording another GC or crediting binary vheap.
    ///
    /// # Errors
    /// Returns domain, inventory or prepublication storage refusal unchanged.
    #[doc(hidden)]
    pub fn copy_retired_persistent_literals_lexical<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        source: &dreamvm_term::ResidentPersistentTermRelease,
        allocation: ProcessRegionMaxHeapAdmission,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<
        dreamvm_term::RegionSetLiteralReleaseCommit,
        ProcessRegionCollectionFailure<InventoryError>,
    > {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        let Some(area) = source.area() else {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::LiteralSourceNotReady,
            ));
        };
        self.copy_retired_literal_area_inner(lease, Some(capability), area, allocation, build)
    }

    /// Copy retired literals under the original complete native root owner.
    ///
    /// The owner keeps the completed Major heap quiescent through retries.
    /// This relocates literals without another collection or binary credit.
    ///
    /// # Errors
    /// Returns domain, inventory or prepublication storage refusal unchanged.
    #[doc(hidden)]
    pub fn copy_retired_persistent_literals<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::ResidentPersistentTermRelease,
        allocation: ProcessRegionMaxHeapAdmission,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<
        dreamvm_term::RegionSetLiteralReleaseCommit,
        ProcessRegionCollectionFailure<InventoryError>,
    > {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        let Some(area) = source.area() else {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::LiteralSourceNotReady,
            ));
        };
        self.copy_retired_literal_area_inner(lease, None, area, allocation, build)
    }

    /// Copy one retired module or persistent literal area under complete roots.
    #[doc(hidden)]
    pub fn copy_retired_literal_area_lexical<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        area: &dreamvm_term::ResidentLiteralArea,
        allocation: ProcessRegionMaxHeapAdmission,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<
        dreamvm_term::RegionSetLiteralReleaseCommit,
        ProcessRegionCollectionFailure<InventoryError>,
    > {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.copy_retired_literal_area_inner(lease, Some(capability), area, allocation, build)
    }

    /// Copy one retired module or persistent literal area under native roots.
    #[doc(hidden)]
    pub fn copy_retired_literal_area<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        area: &dreamvm_term::ResidentLiteralArea,
        allocation: ProcessRegionMaxHeapAdmission,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<
        dreamvm_term::RegionSetLiteralReleaseCommit,
        ProcessRegionCollectionFailure<InventoryError>,
    > {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.copy_retired_literal_area_inner(lease, None, area, allocation, build)
    }

    fn copy_retired_literal_area_inner<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        area: &dreamvm_term::ResidentLiteralArea,
        allocation: ProcessRegionMaxHeapAdmission,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<
        dreamvm_term::RegionSetLiteralReleaseCommit,
        ProcessRegionCollectionFailure<InventoryError>,
    > {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionCollectionFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, mut post) =
            build(&mut admission).map_err(ProcessRegionCollectionFailure::Inventory)?;
        drop(admission);
        let mut words = Vec::new();
        words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::AllocationFailure,
            )
        })?;
        words.extend(roots.iter().copied());
        let flat_merge = post.take_flat_merge_refresh();
        self.with_parts(|heap| {
            let mut commit = heap
                .region_set
                .copy_retired_literal_area_with_flat_merge_refresh(
                    lease, &mut words, area, &post, flat_merge,
                )
                .map_err(ProcessRegionCollectionFailure::Collection)?;
            post.publish_retained_fragment_spans(core::mem::take(
                &mut commit.retained_fragment_spans,
            ));
            heap.policy.max_heap_limits.old = allocation.extra_old_words;
            heap.policy.cold_collection_baseline_words =
                heap.region_set.occupied_cold_record_words();
            roots.publish_rewritten(heap.region_set, lease, &words);
            post.run(heap.region_set, lease, capability, &words);
            Ok(commit)
        })
    }

    /// Remove unused bindings to one retired literal area after its semantic
    /// GC check found no live references.
    ///
    /// This performs the separate physical residual scan over all published
    /// roots and allocated fields. If no value refers to the area, it drops
    /// origin metadata without collecting or changing heap words. A cold
    /// binding by itself therefore does not select Major collection.
    #[doc(hidden)]
    pub fn retire_unreferenced_literal_area_bindings_lexical<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        area: &dreamvm_term::ResidentLiteralArea,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<bool, ProcessRegionCollectionFailure<InventoryError>> {
        self.retire_unreferenced_literal_area_bindings_inner(lease, Some(capability), area, build)
    }

    /// Remove unused bindings to one retired literal area after its semantic
    /// GC check found no live references, using the native process inventory.
    #[doc(hidden)]
    pub fn retire_unreferenced_literal_area_bindings<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        area: &dreamvm_term::ResidentLiteralArea,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<bool, ProcessRegionCollectionFailure<InventoryError>> {
        self.retire_unreferenced_literal_area_bindings_inner(lease, None, area, build)
    }

    fn retire_unreferenced_literal_area_bindings_inner<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        area: &dreamvm_term::ResidentLiteralArea,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<bool, ProcessRegionCollectionFailure<InventoryError>> {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionCollectionFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, post) =
            build(&mut admission).map_err(ProcessRegionCollectionFailure::Inventory)?;
        drop(admission);
        let mut words = Vec::new();
        words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::AllocationFailure,
            )
        })?;
        words.extend(roots.iter().copied());
        self.with_parts(|heap| {
            let retired = heap
                .region_set
                .retire_unreferenced_literal_area_bindings(lease, &words, area)
                .map_err(ProcessRegionCollectionFailure::Collection);
            roots.publish_rewritten(heap.region_set, lease, &words);
            post.run(heap.region_set, lease, capability, &words);
            retired
        })
    }

    /// Copy literal edges in a frozen unread-message prefix.
    ///
    /// `already_scanned` identifies a scan-only first descriptor whose copy
    /// refused earlier. The term owner rederives its current graft locations
    /// after any heap movement, while the original semantic scan receipt stays
    /// attached to the same lane-local message ordinal.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the existing complete root inventory carries stable inbox descriptors"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "the release transaction keeps its exact lease, area, cursor, budget, carrier reservation and root builder explicit"
    )]
    pub fn copy_retired_literal_area_messages_lexical<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        area: &dreamvm_term::ResidentLiteralArea,
        already_scanned: Option<dreamvm_term::RegionSetLiteralMessageProgress>,
        budget: Option<dreamvm_term::RegionSetLiteralMessageBudget>,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), RegionSetTermBuildRejection>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Vec<dreamvm_term::RegionSetLiteralMessageRoots>,
            ),
            InventoryError,
        >,
    ) -> Result<
        (dreamvm_term::RegionSetLiteralReleaseCommit, bool),
        ProcessRegionCollectionFailure<InventoryError>,
    > {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.copy_retired_literal_area_messages_inner(
            lease,
            Some(capability),
            area,
            already_scanned,
            budget,
            &mut reserve_fragment_slot,
            build,
        )
    }

    /// Copy literal edges in a frozen unread-message prefix under native roots.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the existing complete root inventory carries stable inbox descriptors"
    )]
    pub fn copy_retired_literal_area_messages<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        area: &dreamvm_term::ResidentLiteralArea,
        already_scanned: Option<dreamvm_term::RegionSetLiteralMessageProgress>,
        budget: Option<dreamvm_term::RegionSetLiteralMessageBudget>,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), RegionSetTermBuildRejection>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Vec<dreamvm_term::RegionSetLiteralMessageRoots>,
            ),
            InventoryError,
        >,
    ) -> Result<
        (dreamvm_term::RegionSetLiteralReleaseCommit, bool),
        ProcessRegionCollectionFailure<InventoryError>,
    > {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.copy_retired_literal_area_messages_inner(
            lease,
            None,
            area,
            already_scanned,
            budget,
            &mut reserve_fragment_slot,
            build,
        )
    }

    #[allow(
        clippy::type_complexity,
        reason = "one implementation joins lexical and native owners to exact message work"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "the release transaction keeps its exact lease, area, cursor, budget, carrier reservation and root builder explicit"
    )]
    fn copy_retired_literal_area_messages_inner<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        area: &dreamvm_term::ResidentLiteralArea,
        already_scanned: Option<dreamvm_term::RegionSetLiteralMessageProgress>,
        budget: Option<dreamvm_term::RegionSetLiteralMessageBudget>,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), RegionSetTermBuildRejection>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Vec<dreamvm_term::RegionSetLiteralMessageRoots>,
            ),
            InventoryError,
        >,
    ) -> Result<
        (dreamvm_term::RegionSetLiteralReleaseCommit, bool),
        ProcessRegionCollectionFailure<InventoryError>,
    > {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionCollectionFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, mut post, messages) =
            build(&mut admission).map_err(ProcessRegionCollectionFailure::Inventory)?;
        drop(admission);
        let mut words = Vec::new();
        words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::AllocationFailure,
            )
        })?;
        words.extend(roots.iter().copied());
        self.with_parts(|heap| {
            let mut binary_base = heap.policy.region_set_binary_vheap_base();
            let copied = heap.region_set.copy_retired_literal_area_messages(
                lease,
                &mut words,
                &messages,
                &mut post,
                &mut reserve_fragment_slot,
                already_scanned,
                budget,
                &mut binary_base,
                area,
            );
            heap.policy.settle_region_set_binary_usage(
                binary_base.young_binary_words,
                binary_base.old_binary_words,
            );
            let result = match copied {
                Ok(commit) if commit.budget_yield => Ok((commit, true)),
                Ok(commit) => match heap
                    .region_set
                    .contains_retired_literal_area_references(lease, &words, area)
                {
                    Ok(resident) => Ok((commit, resident)),
                    Err(rejection) => {
                        Err(ProcessRegionCollectionFailure::LiteralMessageReferences {
                            rejection,
                            retirement_incident: commit.retirement_incident,
                            message_progress: commit.message_progress,
                        })
                    }
                },
                Err(failure) => Err(ProcessRegionCollectionFailure::LiteralMessageCopy(failure)),
            };
            roots.publish_rewritten(heap.region_set, lease, &words);
            post.run(heap.region_set, lease, capability, &words);
            result
        })
    }

    /// Observe process-info heap quantities under the complete root owner.
    ///
    /// The admitted per-root placements select unread visibility.
    /// Off-heap words and binary credit stay excluded across placements;
    /// on-heap words remain visible while exclusive Fragment binary credit
    /// stays hidden. All Fragment storage remains included in process memory.
    /// Binary exclusions subtract from the existing process policy credit,
    /// preserving the deferred credit of OLD literal relocation. This reads
    /// the same source descriptors without collecting or rewriting roots.
    ///
    /// # Errors
    /// Returns domain, complete-inventory, allocation or storage refusal
    /// without changing roots, policy counters or published heap ownership.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the existing inventory supplies its original post holder and mailbox range"
    )]
    pub fn observe_heap_with_root_inventory<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<(dreamvm_term::RegionSetCollectionRootRange, bool)>,
            ),
            InventoryError,
        >,
    ) -> Result<ProcessHeapObservation, ProcessRegionCollectionFailure<InventoryError>> {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionCollectionFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (roots, post, excluded) =
            build(&mut admission).map_err(ProcessRegionCollectionFailure::Inventory)?;
        drop(admission);
        let mut words = Vec::new();
        words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::AllocationFailure,
            )
        })?;
        words.extend(roots.iter().copied());
        let observed = if post.heap_root_placements.is_some() {
            self.region
                .owner()
                .heap_word_observation_for_roots_with_placements(
                    lease,
                    &words,
                    post.heap_root_placements.as_deref(),
                    &post,
                )
        } else {
            self.region
                .owner()
                .heap_word_observation_for_roots(lease, &words, excluded)
        };
        let (visible, fragment_words, excluded_binary) =
            observed.map_err(ProcessRegionCollectionFailure::Collection)?;
        let mut observation = self.observation().with_heap_words(visible);
        observation.fragment_words = fragment_words;
        observation.bin_vheap = observation.bin_vheap.saturating_sub(excluded_binary[0]);
        observation.bin_old_vheap = observation.bin_old_vheap.saturating_sub(excluded_binary[1]);
        // No words moved, so the original post holder only retains its
        // existing borrows through observation. It needs no refresh callback.
        drop(post);
        Ok(observation)
    }

    /// Prepare or resume the original max-heap-admitted collection.
    ///
    /// # Errors
    /// Returns the same phase with domain, inventory or storage refusal. A
    /// deferred plan remains bound to its unchanged original process roots.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "the original move-only collection phase returns unchanged on refusal"
    )]
    pub fn collect_region_roots_with_admission_lexical<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        phase: ProcessRegionCollectionAdmission,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<
        ProcessRegionCollectionOutcome,
        (
            ProcessRegionCollectionAdmission,
            ProcessRegionCollectionFailure<InventoryError>,
        ),
    > {
        self.collect_region_roots_with_admission_inner(
            lease,
            Some(capability),
            phase,
            &mut ProcessGcScratch::default(),
            build,
        )
    }

    /// Prepare or resume a collection for a taskless root inventory.
    ///
    /// # Errors
    /// Returns the unchanged phase with its inventory or collection refusal.
    #[doc(hidden)]
    #[allow(clippy::type_complexity, clippy::result_large_err)]
    pub fn collect_region_roots_with_admission<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        phase: ProcessRegionCollectionAdmission,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<
        ProcessRegionCollectionOutcome,
        (
            ProcessRegionCollectionAdmission,
            ProcessRegionCollectionFailure<InventoryError>,
        ),
    > {
        self.collect_region_roots_with_admission_inner(
            lease,
            None,
            phase,
            &mut ProcessGcScratch::default(),
            build,
        )
    }

    /// Collect through the original complete inventory with worker workspace.
    ///
    /// The optional capability remains the actual current dispatch authority.
    /// The scratch loan ends before the worker may service another process.
    ///
    /// # Errors
    /// Returns the same unchanged phase and inventory or collection rejection
    /// as the ordinary admitted collector.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        clippy::too_many_arguments
    )]
    pub fn collect_region_roots_with_scratch<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        phase: ProcessRegionCollectionAdmission,
        scratch: &mut ProcessGcScratch,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<
        ProcessRegionCollectionOutcome,
        (
            ProcessRegionCollectionAdmission,
            ProcessRegionCollectionFailure<InventoryError>,
        ),
    > {
        self.collect_region_roots_with_admission_inner(lease, capability, phase, scratch, build)
    }

    #[allow(clippy::type_complexity, clippy::result_large_err)]
    fn collect_region_roots_with_admission_inner<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        phase: ProcessRegionCollectionAdmission,
        scratch: &mut ProcessGcScratch,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<
        ProcessRegionCollectionOutcome,
        (
            ProcessRegionCollectionAdmission,
            ProcessRegionCollectionFailure<InventoryError>,
        ),
    > {
        if self.is_encode_fenced() {
            return Err((
                phase,
                ProcessRegionCollectionFailure::Collection(
                    RegionSetCollectionRejection::EncodeFenced,
                ),
            ));
        }
        let identity = match self.region.owner().root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(error) => return Err((phase, ProcessRegionCollectionFailure::TermDomain(error))),
        };
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, post_collection, excluded_roots) = match build(&mut admission) {
            Ok(parts) => parts,
            Err(error) => return Err((phase, ProcessRegionCollectionFailure::Inventory(error))),
        };
        drop(admission);
        self.with_parts(|heap| {
            heap.collect_region_set_roots_admitted(
                lease,
                phase,
                &mut roots,
                post_collection,
                excluded_roots,
                capability,
                scratch,
            )
        })
        .map_err(|(phase, error)| (phase, ProcessRegionCollectionFailure::Collection(error)))
    }

    /// Collect this process through one complete scheduler-admitted root set.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.with_parts(|heap| {
            heap.collect_with_region_root_inventory_and_min_heap_size(
                lease,
                kind,
                INITIAL_HEAP_SIZE,
                build,
            )
        })
    }

    /// Collect with the current process-local ordinary-GC heap floor.
    ///
    /// The process flag owner supplies the already OTP-rounded floor. It is an
    /// input to ordinary collection sizing, not an immediate heap growth when
    /// the flag changes. Hibernate deliberately uses the floorless entry point
    /// above because OTP may compact below `min_heap_size` there.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_min_heap_size<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.with_parts(|heap| {
            heap.collect_with_region_root_inventory_and_min_heap_size(
                lease,
                kind,
                min_heap_size,
                build,
            )
        })
    }

    /// Collect while preserving the BEAM-semantic capacity history that
    /// excludes graph reachability private to one selected root range.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_max_heap_semantics<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        capacity: ProcessRegionCollectionCapacity,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.with_parts(|heap| {
            heap.collect_with_region_root_inventory_and_max_heap_semantics(
                lease,
                kind,
                min_heap_size,
                capacity,
                build,
            )
        })
    }

    /// Collect a running process while retaining current lexical authority
    /// through yielding-map postcollection refresh.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_max_heap_semantics_lexical<
        'roots,
        InventoryError,
    >(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        capacity: ProcessRegionCollectionCapacity,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.with_parts(|heap| {
            heap.collect_with_region_root_inventory_and_max_heap_semantics_lexical(
                lease,
                capability,
                kind,
                min_heap_size,
                capacity,
                build,
            )
        })
    }
}

/// Narrow owner-bound validator for one process root enumeration.
///
/// The admission carries no projection, construction, collection, import,
/// retirement, or raw owner access. It exists only while preparing one exact
/// collection or Fragment-import root inventory.
#[doc(hidden)]
pub struct ProcessRegionRootAdmission<'scan> {
    view: dreamvm_term::RegionSetBoundRootAdmissionView<'scan>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl<'scan> ProcessRegionRootAdmission<'scan> {
    pub(super) fn new(
        view: dreamvm_term::RegionSetRootAdmissionView<'scan>,
        identity: RegionRootScanIdentity,
    ) -> Self {
        Self {
            view: view.bind(identity),
            _thread_bound: core::marker::PhantomData,
        }
    }
}

/// One collection-only post-rewrite operation over verified root geometry.
///
/// The scheduler constructs this value from its sealed category ranges. It
/// retains no root slot or RegionSet owner. The collector consumes it against
/// the already rewritten word buffer before finalizing the pass accounting.
#[doc(hidden)]
pub struct ProcessRegionPostCollection<'roots> {
    map_update: Option<ProcessRegionSemanticRefresh<'roots>>,
    map_query: Option<ProcessRegionSemanticRefresh<'roots>>,
    lexical_semantic: Option<ProcessRegionSemanticRefresh<'roots>>,
    yielding_map_snapshots: Vec<ProcessRegionYieldingMapSnapshotPostCollection<'roots>>,
    yielding_semantic_pair: Option<ProcessRegionYieldingSemanticPairPostCollection<'roots>>,
    message_send_semantic_pair: Option<ProcessRegionYieldingSemanticPairPostCollection<'roots>>,
    message_receive_semantic_pair: Option<ProcessRegionYieldingSemanticPairPostCollection<'roots>>,
    queued_fragments: Option<AllocatorVec<ProcessRegionQueuedFragment<'roots>, OriginAllocator>>,
    retained_fragment_count: usize,
    attached_fragment_count: usize,
    retained_attached_count: usize,
    heap_root_placements:
        Option<AllocatorVec<dreamvm_term::RegionSetHeapRootPlacement, OriginAllocator>>,
    literal_message_carriers:
        Option<AllocatorVec<ProcessRegionLiteralMessageCarrier<'roots>, OriginAllocator>>,
    literal_message_fragment_accounting:
        Option<ProcessRegionLiteralMessageFragmentAccounting<'roots>>,
}

impl dreamvm_term::RegionSetRetainedFragmentSource for ProcessRegionPostCollection<'_> {
    fn retained_fragment_count(&self) -> usize {
        self.retained_fragment_count
    }

    fn retained_fragment_span(
        &self,
        index: usize,
    ) -> Option<&dreamvm_term::RegionSetLiteralAreaFragmentSpan> {
        self.queued_fragments
            .as_ref()?
            .get(index)?
            .source
            .as_deref()
    }

    fn attached_fragment_count(&self) -> Option<usize> {
        self.queued_fragments
            .as_ref()
            .map(|_| self.attached_fragment_count)
    }

    fn attached_fragment_span(
        &self,
        index: usize,
    ) -> Option<&dreamvm_term::RegionSetLiteralAreaFragmentSpan> {
        let fragments = self.queued_fragments.as_ref()?;
        let position = if index < self.retained_attached_count {
            index
        } else {
            self.retained_fragment_count
                .checked_add(index.checked_sub(self.retained_attached_count)?)?
        };
        fragments.get(position)?.source.as_deref()
    }
}

impl dreamvm_term::RegionSetLiteralMessageCarrierSource for ProcessRegionPostCollection<'_> {
    fn carrier(
        &self,
        payload_root: usize,
    ) -> Option<(
        Option<&dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        usize,
    )> {
        let carriers = self.literal_message_carriers.as_ref()?;
        let index = carriers
            .binary_search_by_key(&payload_root, |carrier| carrier.payload_root_ordinal)
            .ok()?;
        let carrier = &carriers[index];
        Some((carrier.source.as_ref(), *carrier.fragment_words as usize))
    }

    fn prepare_copy_words(
        &mut self,
        payload_root: usize,
        added_words: usize,
    ) -> Result<usize, RegionSetTermBuildRejection> {
        let carriers = self
            .literal_message_carriers
            .as_ref()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let index = carriers
            .binary_search_by_key(&payload_root, |carrier| carrier.payload_root_ordinal)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let carrier = &carriers[index];
        let accounting = self
            .literal_message_fragment_accounting
            .as_ref()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let added =
            u32::try_from(added_words).map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let total = carrier
            .fragment_words
            .checked_add(added)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        accounting
            .queued_words
            .checked_add(added)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let already_attached = *carrier.fragment_words != 0 || carrier.source.is_some();
        if !already_attached {
            accounting
                .queued_span_count
                .checked_add(1)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
        }
        if !carrier.off_heap {
            accounting
                .queued_on_heap_words
                .checked_add(added)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
        }
        Ok(total as usize)
    }

    fn publish_copy(
        &mut self,
        payload_root: usize,
        combined: dreamvm_term::RegionSetLiteralAreaFragmentSpan,
        total_words: usize,
    ) {
        let carriers = self
            .literal_message_carriers
            .as_mut()
            .expect("CLA retains its original message-carrier loans");
        let index = carriers
            .binary_search_by_key(&payload_root, |carrier| carrier.payload_root_ordinal)
            .expect("a committed copy retains its original payload root");
        let carrier = &mut carriers[index];
        let total = u32::try_from(total_words).expect("copy preparation checked its carrier bound");
        let added = total
            .checked_sub(*carrier.fragment_words)
            .expect("an appended fragment extends its original carrier");
        let already_attached = *carrier.fragment_words != 0 || carrier.source.is_some();
        let accounting = self
            .literal_message_fragment_accounting
            .as_mut()
            .expect("CLA retains its original Inbox fragment accounting");
        *accounting.queued_words = accounting
            .queued_words
            .checked_add(added)
            .expect("copy preparation checked the queued-fragment bound");
        if !carrier.off_heap {
            *accounting.queued_on_heap_words = accounting
                .queued_on_heap_words
                .checked_add(added)
                .expect("copy preparation checked the on-heap fragment bound");
        }
        if !already_attached {
            *accounting.queued_span_count = accounting
                .queued_span_count
                .checked_add(1)
                .expect("copy preparation checked the queued carrier-count bound");
        }
        *carrier.source = Some(combined);
        *carrier.fragment_words = total;
    }
}

/// One running semantic workspace and the verified category it refreshes: the
/// holder roots, then the semantic roots, then `trailing_roots_len` roots (a
/// separate result slot and any pending point) which the refresh does not read.
pub(super) struct ProcessRegionSemanticRefresh<'roots> {
    update_generation: u64,
    category_start: usize,
    roots_len: usize,
    semantic_roots_len: usize,
    trailing_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

impl ProcessRegionSemanticRefresh<'_> {
    fn run(
        self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
        rewritten: &[ExecutionWord],
        what: &str,
    ) {
        let category_len = self
            .roots_len
            .checked_add(self.semantic_roots_len)
            .and_then(|count| count.checked_add(self.trailing_roots_len))
            .unwrap_or_else(|| panic!("{what} collection category length fits usize"));
        let category_end = self
            .category_start
            .checked_add(category_len)
            .unwrap_or_else(|| panic!("{what} collection range end fits usize"));
        let category = rewritten
            .get(self.category_start..category_end)
            .unwrap_or_else(|| panic!("verified {what} category remains in rewritten roots"));
        let (roots, tail) = category.split_at(self.roots_len);
        let (semantic_roots, _trailing) = tail.split_at(self.semantic_roots_len);
        owner
            .refresh_map_update_candidate_semantics_after_collection(
                lease,
                self.update_generation,
                self.workspace,
                roots,
                semantic_roots,
            )
            .unwrap_or_else(|_| {
                panic!("postcollection {what} identity refresh is allocation-free")
            });
    }
}

/// One yielding snapshot workspace bound to exact `YieldingBif` category
/// coordinates for allocation-free postcollection refresh.
#[doc(hidden)]
pub struct ProcessRegionYieldingMapSnapshotPostCollection<'roots> {
    snapshot_generation: u64,
    source_category_ordinal: usize,
    semantic_category_start: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

/// One yielding semantic-pair workspace bound to `YieldingBif` coordinates.
#[doc(hidden)]
pub struct ProcessRegionYieldingSemanticPairPostCollection<'roots> {
    generation: u64,
    left_category_ordinal: usize,
    right_category_ordinal: usize,
    semantic_category_start: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

impl<'roots> ProcessRegionYieldingSemanticPairPostCollection<'roots> {
    #[must_use]
    pub fn new(
        generation: u64,
        left_category_ordinal: usize,
        right_category_ordinal: usize,
        semantic_category_start: usize,
        semantic_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        Self {
            generation,
            left_category_ordinal,
            right_category_ordinal,
            semantic_category_start,
            semantic_roots_len,
            workspace,
        }
    }

    fn bind_category(&mut self, category_start: usize, category_len: usize) {
        assert!(self.left_category_ordinal < category_len);
        assert!(self.right_category_ordinal < category_len);
        assert!(
            self.semantic_category_start
                .checked_add(self.semantic_roots_len)
                .is_some_and(|end| end <= category_len)
        );
        self.left_category_ordinal = category_start
            .checked_add(self.left_category_ordinal)
            .expect("yielding semantic left ordinal fits usize");
        self.right_category_ordinal = category_start
            .checked_add(self.right_category_ordinal)
            .expect("yielding semantic right ordinal fits usize");
        self.semantic_category_start = category_start
            .checked_add(self.semantic_category_start)
            .expect("yielding semantic root start fits usize");
    }
}

impl<'roots> ProcessRegionYieldingMapSnapshotPostCollection<'roots> {
    #[must_use]
    pub fn new(
        snapshot_generation: u64,
        source_category_ordinal: usize,
        semantic_category_start: usize,
        semantic_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        Self {
            snapshot_generation,
            source_category_ordinal,
            semantic_category_start,
            semantic_roots_len,
            workspace,
        }
    }
}

impl<'roots> ProcessRegionPostCollection<'roots> {
    /// Construct an empty post-rewrite operation for a taskless or hibernate
    /// inventory.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            map_update: None,
            map_query: None,
            lexical_semantic: None,
            yielding_map_snapshots: Vec::new(),
            yielding_semantic_pair: None,
            message_send_semantic_pair: None,
            message_receive_semantic_pair: None,
            queued_fragments: None,
            retained_fragment_count: 0,
            attached_fragment_count: 0,
            retained_attached_count: 0,
            heap_root_placements: None,
            literal_message_carriers: None,
            literal_message_fragment_accounting: None,
        }
    }

    /// Retain the inventory's existing Fragment loans without allocating
    /// another list. The scheduler supplies all attached carriers with their
    /// ordinals bound to its root categories; placements select those that
    /// remain outside the process heap after collection.
    ///
    /// # Panics
    /// Panics on duplicate admission.
    #[doc(hidden)]
    #[must_use]
    pub fn with_queued_fragments(
        mut self,
        mut fragments: AllocatorVec<ProcessRegionQueuedFragment<'roots>, OriginAllocator>,
        placements: Option<AllocatorVec<dreamvm_term::RegionSetHeapRootPlacement, OriginAllocator>>,
    ) -> Self {
        assert!(self.queued_fragments.is_none());
        assert!(self.heap_root_placements.is_none());
        // Keep the original carrier loans in one vector. The retained prefix
        // alone is remapped after collection; attached on-heap carriers remain
        // available for the pre-collection binary-credit attribution.
        let retained = |fragment: &ProcessRegionQueuedFragment<'_>| {
            placements.as_ref().is_none_or(|placements| {
                placements
                    .get(fragment.payload_root_ordinal)
                    .is_none_or(|placement| {
                        *placement == dreamvm_term::RegionSetHeapRootPlacement::OffHeap
                    })
            })
        };
        fragments.sort_unstable_by_key(|fragment| {
            (
                !retained(fragment),
                fragment.source.is_none(),
                fragment.payload_root_ordinal,
            )
        });
        self.retained_fragment_count = fragments
            .iter()
            .take_while(|fragment| retained(fragment))
            .count();
        self.attached_fragment_count = fragments
            .iter()
            .filter(|fragment| fragment.source.is_some())
            .count();
        self.retained_attached_count = fragments
            .iter()
            .take(self.retained_fragment_count)
            .filter(|fragment| fragment.source.is_some())
            .count();
        self.heap_root_placements = placements;
        self.queued_fragments = Some(fragments);
        self
    }

    /// Move the already admitted CLA carrier loans and aggregate counters
    /// into their original copy operation without allocating another list.
    ///
    /// # Panics
    /// Panics on duplicate custody or a payload outside the sealed category.
    #[doc(hidden)]
    #[must_use]
    pub fn with_literal_message_carriers(
        mut self,
        mut carriers: AllocatorVec<ProcessRegionLiteralMessageCarrier<'roots>, OriginAllocator>,
        accounting: ProcessRegionLiteralMessageFragmentAccounting<'roots>,
        payload_roots: core::ops::Range<usize>,
    ) -> Self {
        assert!(self.literal_message_carriers.is_none());
        assert!(self.literal_message_fragment_accounting.is_none());
        for carrier in &mut carriers {
            assert!(carrier.payload_root_ordinal < payload_roots.len());
            carrier.payload_root_ordinal += payload_roots.start;
        }
        carriers.sort_unstable_by_key(|carrier| carrier.payload_root_ordinal);
        self.literal_message_carriers = Some(carriers);
        self.literal_message_fragment_accounting = Some(accounting);
        self
    }

    fn collection_root_selection(
        &self,
        direct_range: Option<RegionSetCollectionRootRange>,
    ) -> Option<dreamvm_term::RegionSetCollectionRootSelection<'_>> {
        if let Some(placements) = &self.heap_root_placements {
            Some(dreamvm_term::RegionSetCollectionRootSelection::Placements(
                placements.as_slice(),
            ))
        } else {
            direct_range.map(dreamvm_term::RegionSetCollectionRootSelection::Range)
        }
    }

    fn publish_retained_fragment_spans(
        &mut self,
        spans: Box<[dreamvm_term::RegionSetLiteralAreaFragmentSpan]>,
    ) {
        let expected = self.retained_fragment_count;
        assert_eq!(spans.len(), expected);
        if expected == 0 {
            return;
        }
        for (fragment, replacement) in self
            .queued_fragments
            .as_mut()
            .expect("retained fragments keep their original carrier loans")
            .iter_mut()
            .take(expected)
            .zip(spans)
        {
            *fragment
                .source
                .as_deref_mut()
                .expect("every retained Fragment has an exact source span") = replacement;
        }
    }

    /// Bind the original map workspace and its unpublished point-root suffix.
    ///
    /// The suffix contains only the original local current-map, key and value
    /// slots; semantic workspace ordinals still name the unchanged prefix.
    ///
    /// # Panics
    /// Panics if the suffix is neither empty nor one complete point, or if
    /// checked category geometry disagrees with the original holder inventory.
    #[must_use]
    pub fn map_update_with_pending_point_roots(
        update_generation: u64,
        category_start: usize,
        category_len: usize,
        roots_len: usize,
        semantic_roots_len: usize,
        pending_point_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        assert!(
            matches!(pending_point_roots_len, 0 | 3),
            "one pending point retains exactly its original local root cohort"
        );
        let expected = roots_len
            .checked_add(semantic_roots_len)
            .and_then(|count| count.checked_add(1))
            .and_then(|count| count.checked_add(pending_point_roots_len))
            .expect("map-update collection category length fits usize");
        assert_eq!(
            category_len, expected,
            "map-update collection category matches holder root geometry"
        );
        Self {
            map_update: Some(ProcessRegionSemanticRefresh {
                update_generation,
                category_start,
                roots_len,
                semantic_roots_len,
                trailing_roots_len: 1 + pending_point_roots_len,
                workspace,
            }),
            map_query: None,
            lexical_semantic: None,
            yielding_map_snapshots: Vec::new(),
            yielding_semantic_pair: None,
            message_send_semantic_pair: None,
            message_receive_semantic_pair: None,
            queued_fragments: None,
            retained_fragment_count: 0,
            attached_fragment_count: 0,
            retained_attached_count: 0,
            heap_root_placements: None,
            literal_message_carriers: None,
            literal_message_fragment_accounting: None,
        }
    }

    /// Add one running resident map-query workspace to the collection hook.
    ///
    /// # Panics
    ///
    /// Panics if root counts overflow, category geometry disagrees, or a
    /// map-query workspace is already bound.
    #[must_use]
    pub fn with_map_query(
        mut self,
        update_generation: u64,
        category_start: usize,
        category_len: usize,
        roots_len: usize,
        semantic_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        let expected = roots_len
            .checked_add(semantic_roots_len)
            .and_then(|count| count.checked_add(1))
            .expect("map-query collection category length fits usize");
        assert_eq!(
            category_len, expected,
            "map-query collection category matches holder root geometry"
        );
        assert!(
            self.map_query.is_none(),
            "one process owns at most one resident map-query workspace"
        );
        self.map_query = Some(ProcessRegionSemanticRefresh {
            update_generation,
            category_start,
            roots_len,
            semantic_roots_len,
            trailing_roots_len: 1,
            workspace,
        });
        self
    }

    /// Add one running lexical semantic workspace to the collection hook.
    ///
    /// # Panics
    ///
    /// Panics if root counts overflow, category geometry disagrees, or a
    /// lexical semantic workspace is already bound.
    #[must_use]
    pub fn with_lexical_semantic(
        mut self,
        update_generation: u64,
        category_start: usize,
        category_len: usize,
        roots_len: usize,
        semantic_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        let expected = roots_len
            .checked_add(semantic_roots_len)
            .expect("lexical semantic collection category length fits usize");
        assert_eq!(
            category_len, expected,
            "lexical semantic collection category matches holder root geometry"
        );
        assert!(
            self.lexical_semantic.is_none(),
            "one process owns at most one lexical semantic workspace"
        );
        self.lexical_semantic = Some(ProcessRegionSemanticRefresh {
            update_generation,
            category_start,
            roots_len,
            semantic_roots_len,
            trailing_roots_len: 0,
            workspace,
        });
        self
    }

    /// Add every active yielding snapshot workspace under the verified
    /// `YieldingBif` category geometry.
    ///
    /// # Panics
    ///
    /// Panics if a snapshot lies outside its category, global ordinals overflow,
    /// or snapshot workspaces are already bound.
    #[must_use]
    pub fn with_yielding_map_snapshots(
        mut self,
        category_start: usize,
        category_len: usize,
        mut snapshots: Vec<ProcessRegionYieldingMapSnapshotPostCollection<'roots>>,
    ) -> Self {
        for snapshot in &mut snapshots {
            assert!(
                snapshot.source_category_ordinal < category_len,
                "yielding snapshot source belongs to its category"
            );
            assert!(
                snapshot
                    .semantic_category_start
                    .checked_add(snapshot.semantic_roots_len)
                    .is_some_and(|end| end <= category_len),
                "yielding snapshot semantic roots belong to its category"
            );
            snapshot.source_category_ordinal = category_start
                .checked_add(snapshot.source_category_ordinal)
                .expect("yielding snapshot source global ordinal fits usize");
            snapshot.semantic_category_start = category_start
                .checked_add(snapshot.semantic_category_start)
                .expect("yielding snapshot semantic global ordinal fits usize");
        }
        assert!(
            self.yielding_map_snapshots.is_empty(),
            "yielding snapshot postcollection authority installs once"
        );
        self.yielding_map_snapshots = snapshots;
        self
    }

    /// Add the active yielding semantic pair under verified category geometry.
    ///
    /// # Panics
    ///
    /// Panics if pair roots lie outside the category, global ordinals overflow,
    /// or a semantic pair is already bound.
    #[must_use]
    pub fn with_yielding_semantic_pair(
        mut self,
        category_start: usize,
        category_len: usize,
        mut pair: Option<ProcessRegionYieldingSemanticPairPostCollection<'roots>>,
    ) -> Self {
        if let Some(pair) = pair.as_mut() {
            pair.bind_category(category_start, category_len);
        }
        assert!(self.yielding_semantic_pair.is_none());
        self.yielding_semantic_pair = pair;
        self
    }

    /// Bind the independent original send and receive trace comparisons.
    /// Each tuple carries its own sealed root-category start and length.
    /// These holders can coexist with a parked interpreter primitive.
    ///
    /// # Panics
    /// Panics on duplicate bank custody, invalid category geometry or overflow.
    #[must_use]
    pub fn with_message_trace_semantic_pairs(
        mut self,
        send: Option<(
            usize,
            usize,
            ProcessRegionYieldingSemanticPairPostCollection<'roots>,
        )>,
        receive: Option<(
            usize,
            usize,
            ProcessRegionYieldingSemanticPairPostCollection<'roots>,
        )>,
    ) -> Self {
        assert!(self.message_send_semantic_pair.is_none());
        assert!(self.message_receive_semantic_pair.is_none());
        self.message_send_semantic_pair = send.map(|(start, len, mut pair)| {
            pair.bind_category(start, len);
            pair
        });
        self.message_receive_semantic_pair = receive.map(|(start, len, mut pair)| {
            pair.bind_category(start, len);
            pair
        });
        self
    }

    pub(crate) fn take_flat_merge_refresh(
        &mut self,
    ) -> Option<dreamvm_term::RegionSetFlatMergeCollectionRefresh<'roots>> {
        if !self
            .yielding_semantic_pair
            .as_ref()
            .is_some_and(|pair| pair.workspace.flat_map_merge_in_progress())
        {
            return None;
        }
        let pair = self
            .yielding_semantic_pair
            .take()
            .expect("active Flat merge pair");
        Some(dreamvm_term::RegionSetFlatMergeCollectionRefresh::new(
            pair.generation,
            pair.workspace,
            [pair.left_category_ordinal, pair.right_category_ordinal],
            pair.semantic_category_start..pair.semantic_category_start + pair.semantic_roots_len,
        ))
    }

    pub(crate) fn run(
        self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
        yielding_map_capability: Option<
            &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        >,
        rewritten: &[ExecutionWord],
    ) {
        if let Some(map_update) = self.map_update {
            map_update.run(owner, lease, rewritten, "map-update");
        }
        if let Some(map_query) = self.map_query {
            map_query.run(owner, lease, rewritten, "map-query");
        }
        if let Some(lexical_semantic) = self.lexical_semantic {
            lexical_semantic.run(owner, lease, rewritten, "lexical semantic");
        }
        for snapshot in self.yielding_map_snapshots {
            let source = rewritten
                .get(snapshot.source_category_ordinal)
                .copied()
                .expect("verified yielding snapshot source remains in rewritten roots");
            let semantic_end = snapshot
                .semantic_category_start
                .checked_add(snapshot.semantic_roots_len)
                .expect("yielding snapshot semantic range fits usize");
            let semantic_roots = rewritten
                .get(snapshot.semantic_category_start..semantic_end)
                .expect("verified yielding snapshot semantics remain in rewritten roots");
            let refreshed = match yielding_map_capability {
                Some(capability) => owner
                    .refresh_lexical_map_update_candidate_semantics_after_collection(
                        lease,
                        capability,
                        snapshot.snapshot_generation,
                        snapshot.workspace,
                        core::slice::from_ref(&source),
                        semantic_roots,
                    ),
                None => owner.refresh_map_update_candidate_semantics_after_collection(
                    lease,
                    snapshot.snapshot_generation,
                    snapshot.workspace,
                    core::slice::from_ref(&source),
                    semantic_roots,
                ),
            };
            refreshed.expect("post-rewrite yielding snapshot refresh is allocation-free");
        }
        for pair in self
            .yielding_semantic_pair
            .into_iter()
            .chain(self.message_send_semantic_pair)
            .chain(self.message_receive_semantic_pair)
        {
            let left = rewritten
                .get(pair.left_category_ordinal)
                .copied()
                .expect("verified yielding semantic left root remains rewritten");
            let right = rewritten
                .get(pair.right_category_ordinal)
                .copied()
                .expect("verified yielding semantic right root remains rewritten");
            let semantic_end = pair
                .semantic_category_start
                .checked_add(pair.semantic_roots_len)
                .expect("yielding semantic range fits usize");
            let semantic_roots = rewritten
                .get(pair.semantic_category_start..semantic_end)
                .expect("verified yielding semantic roots remain rewritten");
            owner
                .refresh_map_update_candidate_semantics_after_collection(
                    lease,
                    pair.generation,
                    pair.workspace,
                    &[left, right],
                    semantic_roots,
                )
                .expect("postcollection yielding semantic refresh is allocation-free");
        }
    }
}

#[allow(
    dead_code,
    reason = "the body is a compile-time negative capability proof"
)]
pub(super) fn assert_process_region_capabilities_are_move_only_and_thread_bound() {
    struct InvalidClone;
    trait AmbiguousIfClone<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfClone<()> for T {}
    impl<T: Clone> AmbiguousIfClone<InvalidClone> for T {}
    let _ = <ProcessTermScope<'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessDetachedMessageRootBatch as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionRootAdmission<'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionFragmentInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionTermBuilder<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionWritableAppendInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionModuleLiteralTermBuildInstaller<'static, 'static> as AmbiguousIfClone<
        _,
    >>::check;
    let _ =
        <ProcessRegionOwnedTermTermBuildInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessBuiltTerm as AmbiguousIfClone<_>>::check;
    let _ = <ProcessBuiltTermCohort as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionOwnedTermInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ =
        <ProcessRegionModuleLiteralBatchInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionOwnedTermCohortInstaller<'static, 'static, 'static> as AmbiguousIfClone<
        _,
    >>::check;
    let _ = <ProcessRegionOwnedTermImportBatchInstaller<
        'static,
        'static,
        'static,
    > as AmbiguousIfClone<_>>::check;

    struct InvalidSend;
    trait AmbiguousIfSend<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<InvalidSend> for T {}
    let _ = <ProcessTermScope<'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionRootAdmission<'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionFragmentInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionTermBuilder<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionWritableAppendInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionModuleLiteralTermBuildInstaller<'static, 'static> as AmbiguousIfSend<
        _,
    >>::check;
    let _ =
        <ProcessRegionOwnedTermTermBuildInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessBuiltTerm as AmbiguousIfSend<_>>::check;
    let _ = <ProcessBuiltTermCohort as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionOwnedTermInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ =
        <ProcessRegionModuleLiteralBatchInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionOwnedTermCohortInstaller<'static, 'static, 'static> as AmbiguousIfSend<
        _,
    >>::check;
    let _ = <ProcessRegionOwnedTermImportBatchInstaller<
        'static,
        'static,
        'static,
    > as AmbiguousIfSend<_>>::check;

    struct InvalidSync;
    trait AmbiguousIfSync<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    impl<T: ?Sized + Sync> AmbiguousIfSync<InvalidSync> for T {}
    let _ = <ProcessTermScope<'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionRootAdmission<'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionFragmentInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionTermBuilder<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionWritableAppendInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionModuleLiteralTermBuildInstaller<'static, 'static> as AmbiguousIfSync<
        _,
    >>::check;
    let _ =
        <ProcessRegionOwnedTermTermBuildInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessBuiltTerm as AmbiguousIfSync<_>>::check;
    let _ = <ProcessBuiltTermCohort as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionOwnedTermInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ =
        <ProcessRegionModuleLiteralBatchInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionOwnedTermCohortInstaller<'static, 'static, 'static> as AmbiguousIfSync<
        _,
    >>::check;
    let _ = <ProcessRegionOwnedTermImportBatchInstaller<
        'static,
        'static,
        'static,
    > as AmbiguousIfSync<_>>::check;
}

impl ProcessRegionRootAdmission<'_> {
    /// Validate one root word against the exact process owner.
    ///
    /// # Errors
    ///
    /// Returns the exact malformed, stale, foreign, or missing-locus
    /// rejection before the root inventory can seal.
    #[inline]
    pub fn admit(
        &mut self,
        word: ExecutionWord,
    ) -> Result<RegionRootLocus, RegionRootValidationRejection> {
        self.view.admit(word)
    }
}

/// Terminal of one process root-inventory collection operation.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionCollectionFailure<InventoryError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// The exact holder inventory rejected before collection.
    Inventory(InventoryError),
    /// The RegionSet collector rejected before publication.
    Collection(RegionSetCollectionRejection),
    /// An unread message copy refused after publishing its safe prefix.
    LiteralMessageCopy(dreamvm_term::RegionSetLiteralMessageCopyFailure),
    /// Message copying committed, but the remaining-reference query refused.
    LiteralMessageReferences {
        /// Exact source/root query rejection.
        rejection: RegionSetCollectionRejection,
        /// Contained retirement incident from the completed copy prefix.
        retirement_incident: bool,
        /// Copy receipts remain available even when residual inspection refuses.
        message_progress: Box<[dreamvm_term::RegionSetLiteralMessageProgress]>,
    },
}

impl HeapParts<'_> {
    /// Compact the selected RegionSet from one complete mutable root view.
    ///
    /// This is the stopped collector boundary used while the holder inventory
    /// moves to execution words. It rewrites the caller's exact slots only
    /// after the replacement RegionSet publishes.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication RegionSet domain, root, allocation,
    /// or storage rejection with the original heap authority restored.
    #[doc(hidden)]
    fn collect_region_set_roots(
        &mut self,
        lease: &SchedulerTermLease,
        policy: RegionSetCollectionPolicy,
        roots: &mut Rootset<'_>,
        mut post_collection: ProcessRegionPostCollection<'_>,
        yielding_map_capability: Option<
            &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        >,
    ) -> Result<RegionSetGcCommit, RegionSetCollectionRejection> {
        if self.policy.encode_fence.is_some() {
            return Err(RegionSetCollectionRejection::EncodeFenced);
        }
        let RegionSetCollectionPolicy {
            kind,
            min_heap_size,
            capacity,
            excluded_roots,
        } = policy;
        #[cfg(feature = "test-observability")]
        self.region_set.record_collection_allocation_phase(
            kind,
            dreamvm_term::collection_allocation_observation::CollectionAllocationPhase::Begin,
        );
        let started = Instant::now();
        let heap_before = self.region_set.heap_word_observation();
        let before_observation = self.policy.observation(
            self.region_set,
            heap_before,
            self.region_set.occupied_cold_record_words(),
        );
        let (young_before, old_before) = self.region_set.generation_word_lens();
        let binary_young_before = self.policy.binary_vheap_policy.bin_vheap;
        let mut words = Vec::<ExecutionWord>::new();
        words
            .try_reserve_exact(roots.len())
            .map_err(|_| RegionSetCollectionRejection::AllocationFailure)?;
        words.extend(roots.iter().copied());
        let before = ProcessRegionCollectionBefore {
            request: ProcessRegionCollectionRequest {
                kind,
                min_heap_size,
                capacity,
                max_heap: ProcessRegionMaxHeapPolicy {
                    limit: None,
                    kill: false,
                    include_shared_binaries: false,
                    off_heap_mailbox: false,
                    check_minor_before_full: false,
                },
            },
            observation: before_observation,
            words: heap_before,
            excluded_roots,
            started,
            young_cursor_heap_floor: self.policy.young_cursor_heap_floor(),
        };
        let mut selected_limits = None;
        let flat_merge = post_collection.take_flat_merge_refresh();
        let commit = self
            .region_set
            .compact_stopped_roots_with_flat_merge_refresh(
                lease,
                kind,
                &mut words,
                post_collection.collection_root_selection(excluded_roots),
                &post_collection,
                flat_merge,
                |_| true,
                |facts| {
                    let limits = select_collection_limits(before, facts);
                    selected_limits = Some(limits);
                    limits.physical_young_floor(kind, facts)
                },
            )?
            .expect("unconditional original collection admission cannot defer");
        let limits = selected_limits.expect("the original marks select collection geometry once");
        let committed_excluded = commit.report.excluded;
        self.finish_region_set_collection(
            lease,
            kind,
            roots,
            post_collection,
            yielding_map_capability,
            &words,
            started,
            young_before,
            old_before,
            heap_before,
            binary_young_before,
            commit,
            limits,
            collection_max_heap_admission(
                ProcessRegionCollectionBefore {
                    request: ProcessRegionCollectionRequest {
                        kind,
                        min_heap_size,
                        capacity,
                        max_heap: ProcessRegionMaxHeapPolicy {
                            limit: None,
                            kill: false,
                            include_shared_binaries: false,
                            off_heap_mailbox: false,
                            check_minor_before_full: false,
                        },
                    },
                    observation: before_observation,
                    words: heap_before,
                    excluded_roots,
                    started,
                    young_cursor_heap_floor: self.policy.young_cursor_heap_floor(),
                },
                committed_excluded,
            ),
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one original commit settles source observations and complete root publication"
    )]
    fn finish_region_set_collection(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut Rootset<'_>,
        mut post_collection: ProcessRegionPostCollection<'_>,
        yielding_map_capability: Option<
            &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        >,
        words: &[ExecutionWord],
        started: Instant,
        young_before: usize,
        old_before: usize,
        heap_before: dreamvm_term::RegionSetHeapWordObservation,
        binary_young_before: usize,
        mut commit: dreamvm_term::RegionSetCollectionCommit,
        limits: SelectedCollectionLimits,
        admission: ProcessRegionMaxHeapAdmission,
    ) -> Result<RegionSetGcCommit, RegionSetCollectionRejection> {
        post_collection
            .publish_retained_fragment_spans(core::mem::take(&mut commit.retained_fragment_spans));
        self.policy.cold_collection_baseline_words = self.region_set.occupied_cold_record_words();
        self.policy.has_collected = true;
        roots.publish_rewritten(self.region_set, lease, words);
        post_collection.run(self.region_set, lease, yielding_map_capability, words);
        self.policy.young_cursor_heap_floor_shift = 0;
        let report = commit.report;
        let heap_after = self.region_set.heap_word_observation();
        self.policy.max_heap_limits = MaxHeapSizeLimits {
            young: limits.young,
            old: limits.old,
        };
        self.policy.grow_after_full = limits.grow_after_full;
        match kind {
            RegionSetCollectionKind::Minor => {
                self.policy.binary_vheap_policy = self.policy.binary_vheap_policy.after_minor(
                    report.young_binary_policy_words,
                    report.promoted_binary_policy_words,
                );
                self.policy.minor_gc_count = self.policy.minor_gc_count.saturating_add(1);
            }
            RegionSetCollectionKind::Full | RegionSetCollectionKind::Hibernate => {
                self.policy.binary_vheap_policy = self
                    .policy
                    .binary_vheap_policy
                    .after_full_sweep(binary_young_before, report.young_binary_policy_words);
                self.policy.minor_gc_count = 0;
            }
        }
        let marked_young = limits
            .marked
            .heap_words_after
            .young_words
            .checked_sub(report.excluded.young_heap_words_after)
            .expect("exclusive roots are a subset of marked young occupancy");
        let marked_fragment = limits
            .marked
            .heap_words_after
            .young_fragment_words
            .checked_sub(report.excluded.young_fragment_words_after)
            .expect("exclusive roots are a subset of marked fragment occupancy");
        let marked_heap = marked_young
            .checked_sub(marked_fragment)
            .expect("fragment occupancy is part of young occupancy");
        let moved = match kind {
            RegionSetCollectionKind::Minor => marked_young
                .checked_add(
                    report
                        .promoted_heap_words
                        .checked_sub(report.excluded.promoted_heap_words)
                        .expect("exclusive promotions are a subset of promotions"),
                )
                .expect("semantic moved words fit usize"),
            RegionSetCollectionKind::Full => marked_young,
            RegionSetCollectionKind::Hibernate => 0,
        };
        let resized = if limits.adjusted {
            match kind {
                RegionSetCollectionKind::Minor => marked_heap,
                RegionSetCollectionKind::Full => marked_young,
                RegionSetCollectionKind::Hibernate => 0,
            }
        } else {
            0
        };
        let (old_kept, old_dropped) = if kind == RegionSetCollectionKind::Minor {
            (0, 0)
        } else {
            (
                report.reachable_old_words,
                old_before.saturating_sub(report.reachable_old_words),
            )
        };
        let original_young = heap_before
            .young_words
            .checked_sub(report.excluded.young_heap_words_before)
            .expect("exclusive young roots are a subset of original occupancy");
        let reclaimed_words = match kind {
            RegionSetCollectionKind::Minor => original_young.saturating_sub(moved),
            RegionSetCollectionKind::Full => original_young
                .saturating_add(
                    heap_before
                        .old_words
                        .checked_sub(report.excluded.old_heap_words_before)
                        .expect("exclusive old roots are a subset of original occupancy"),
                )
                .saturating_sub(marked_young),
            RegionSetCollectionKind::Hibernate => 0,
        };
        let result = RegionSetGcCommit {
            stats: GcStats {
                young_kept: report.reachable_young_words,
                young_dropped: young_before.saturating_sub(report.reachable_young_words),
                old_kept,
                old_dropped,
                elapsed: started.elapsed(),
            },
            reduction_cost: crate::gc_cost(moved, resized),
            reclaimed_words,
            retirement_incident: commit.retirement_incident,
            excluded: report.excluded,
            heap_before,
            heap_after,
            max_heap_words: admission.total_words,
        };
        #[cfg(feature = "test-observability")]
        crate::observability::record_completed_collection(
            kind,
            roots.len(),
            &result.stats,
            result.reduction_cost,
        );
        #[cfg(feature = "test-observability")]
        self.region_set.record_collection_allocation_phase(
            kind,
            dreamvm_term::collection_allocation_observation::CollectionAllocationPhase::Settled,
        );
        Ok(result)
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "the original admission and complete inventory return unchanged on refusal"
    )]
    pub(super) fn collect_region_set_roots_admitted(
        &mut self,
        lease: &SchedulerTermLease,
        phase: ProcessRegionCollectionAdmission,
        roots: &mut Rootset<'_>,
        post_collection: ProcessRegionPostCollection<'_>,
        excluded_roots: Option<RegionSetCollectionRootRange>,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        scratch: &mut ProcessGcScratch,
    ) -> Result<
        ProcessRegionCollectionOutcome,
        (
            ProcessRegionCollectionAdmission,
            RegionSetCollectionRejection,
        ),
    > {
        let mut words = core::mem::take(&mut scratch.roots);
        let result = self.collect_region_set_roots_admitted_with_workspace(
            lease,
            phase,
            roots,
            post_collection,
            excluded_roots,
            capability,
            &mut words,
            &mut scratch.region,
        );
        scratch.recycle_roots(words);
        result
    }

    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    pub(super) fn collect_region_set_roots_admitted_with_workspace(
        &mut self,
        lease: &SchedulerTermLease,
        phase: ProcessRegionCollectionAdmission,
        roots: &mut Rootset<'_>,
        mut post_collection: ProcessRegionPostCollection<'_>,
        excluded_roots: Option<RegionSetCollectionRootRange>,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        words: &mut Vec<ExecutionWord>,
        region_scratch: &mut dreamvm_term::RegionSetGcScratch,
    ) -> Result<
        ProcessRegionCollectionOutcome,
        (
            ProcessRegionCollectionAdmission,
            RegionSetCollectionRejection,
        ),
    > {
        if self.policy.encode_fence.is_some() {
            return Err((phase, RegionSetCollectionRejection::EncodeFenced));
        }
        #[cfg(feature = "test-observability")]
        if let ProcessRegionCollectionAdmission::Prepare(request) = &phase {
            self.region_set.record_collection_allocation_phase(
                request.kind,
                dreamvm_term::collection_allocation_observation::CollectionAllocationPhase::Begin,
            );
        }
        let heap_words = self.region_set.heap_word_observation();
        let before = match &phase {
            ProcessRegionCollectionAdmission::Prepare(request) => ProcessRegionCollectionBefore {
                request: *request,
                observation: self.policy.observation(
                    self.region_set,
                    heap_words,
                    self.region_set.occupied_cold_record_words(),
                ),
                words: heap_words,
                excluded_roots,
                started: Instant::now(),
                young_cursor_heap_floor: self.policy.young_cursor_heap_floor(),
            },
            ProcessRegionCollectionAdmission::Resume(deferred) => deferred.before,
        };
        if matches!(&phase, ProcessRegionCollectionAdmission::Resume(_))
            && (before.observation
                != self.policy.observation(
                    self.region_set,
                    heap_words,
                    self.region_set.occupied_cold_record_words(),
                )
                || before.words != heap_words
                || before.excluded_roots != excluded_roots)
        {
            return Err((phase, RegionSetCollectionRejection::DeferredSourceChanged));
        }
        words.clear();
        if words.capacity() < roots.len() {
            let reserved = dreamvm_alloc::with_current_category(
                dreamvm_alloc::AllocationCategory::Other,
                || words.try_reserve_exact(roots.len()),
            );
            if reserved.is_err() {
                return Err((phase, RegionSetCollectionRejection::AllocationFailure));
            }
        }
        words.extend(roots.iter().copied());
        let request = before.request;
        let flat_merge = post_collection.take_flat_merge_refresh();
        let (commit, limits, admission) = match phase {
            ProcessRegionCollectionAdmission::Prepare(request) => {
                let mut admission = None;
                let mut original_excluded = None;
                let mut selected_limits = None;
                let mut preliminary = request.max_heap.check_minor_before_full;
                match self.region_set.compact_stopped_roots_with_scratch(
                    lease,
                    request.kind,
                    words,
                    post_collection.collection_root_selection(excluded_roots),
                    &post_collection,
                    flat_merge,
                    |excluded| {
                        if request.kind == RegionSetCollectionKind::Minor
                            && minor_requires_full(before, excluded)
                        {
                            preliminary = true;
                        }
                        let mut phase_before = before;
                        if preliminary {
                            phase_before.request.kind = RegionSetCollectionKind::Minor;
                        }
                        let selected = collection_max_heap_admission(phase_before, excluded);
                        let allow = !preliminary
                            && request
                                .max_heap
                                .limit
                                .is_none_or(|limit| selected.total_words <= limit);
                        admission = Some(selected);
                        original_excluded = Some(excluded);
                        allow
                    },
                    |facts| {
                        let limits = select_collection_limits(before, facts);
                        selected_limits = Some(limits);
                        limits.physical_young_floor(request.kind, facts)
                    },
                    region_scratch,
                ) {
                    Ok(Ok(commit)) => (
                        commit,
                        selected_limits
                            .expect("the original marks select collection geometry once"),
                        admission.expect("the original trace selects admission once"),
                    ),
                    Ok(Err(term)) => {
                        let mut deferred_before = before;
                        if preliminary {
                            deferred_before.request.kind = RegionSetCollectionKind::Full;
                            deferred_before.request.max_heap.check_minor_before_full = true;
                        }
                        return Ok(ProcessRegionCollectionOutcome::Deferred(
                            ProcessRegionDeferredCollection {
                                term,
                                before: deferred_before,
                                admission: admission
                                    .expect("the deferred trace selects admission once"),
                                stage: if preliminary {
                                    ProcessRegionCollectionAdmissionStage::MinorBeforeFull
                                } else {
                                    ProcessRegionCollectionAdmissionStage::Collection
                                },
                                excluded: original_excluded
                                    .expect("the original marked exclusion is retained"),
                            },
                        ));
                    }
                    Err(error) => {
                        return Err((ProcessRegionCollectionAdmission::Prepare(request), error));
                    }
                }
            }
            ProcessRegionCollectionAdmission::Resume(deferred) => {
                let ProcessRegionDeferredCollection {
                    term,
                    before,
                    admission,
                    stage,
                    excluded,
                } = deferred;
                if stage == ProcessRegionCollectionAdmissionStage::MinorBeforeFull {
                    // The same marks belong to the eventual Full collection.
                    // Its original caller publishes Minor-end and Major-start
                    // before requesting this next admission phase.
                    let mut full_admission = collection_max_heap_admission(before, excluded);
                    full_admission.total_words = full_admission
                        .total_words
                        .saturating_add(admission.extra_old_words);
                    full_admission.extra_old_words = admission.extra_old_words;
                    return Ok(ProcessRegionCollectionOutcome::Deferred(
                        ProcessRegionDeferredCollection {
                            term,
                            before,
                            admission: full_admission,
                            stage: ProcessRegionCollectionAdmissionStage::Collection,
                            excluded,
                        },
                    ));
                }
                let mut selected_limits = None;
                match self.region_set.resume_deferred_collection_as(
                    lease,
                    words,
                    term,
                    request.kind,
                    &post_collection,
                    flat_merge,
                    |facts| {
                        let limits = select_collection_limits(before, facts);
                        selected_limits = Some(limits);
                        limits.physical_young_floor(request.kind, facts)
                    },
                ) {
                    Ok(commit) => (
                        commit,
                        selected_limits.expect("admitted deferred marks select geometry once"),
                        admission,
                    ),
                    Err((term, error)) => {
                        return Err((
                            ProcessRegionCollectionAdmission::Resume(
                                ProcessRegionDeferredCollection {
                                    term,
                                    before,
                                    admission,
                                    stage,
                                    excluded,
                                },
                            ),
                            error,
                        ));
                    }
                }
            }
        };
        // From publication onward every operation is the same original commit.
        let completed = self
            .finish_region_set_collection(
                lease,
                request.kind,
                roots,
                post_collection,
                capability,
                words,
                before.started,
                before.observation.young_len,
                before.observation.old_len,
                before.words,
                before.observation.bin_vheap,
                commit,
                limits,
                admission,
            )
            .expect("committed collection settlement is infallible");
        Ok(ProcessRegionCollectionOutcome::Completed(completed))
    }

    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_min_heap_size<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        if self.policy.encode_fence.is_some() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        let identity = self
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionCollectionFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region_set.root_admission_view(), identity);
        let (mut roots, post_collection) =
            build(&mut admission).map_err(ProcessRegionCollectionFailure::Inventory)?;
        drop(admission);
        self.collect_region_set_roots(
            lease,
            RegionSetCollectionPolicy {
                kind,
                min_heap_size,
                capacity: ProcessRegionCollectionCapacity::default(),
                excluded_roots: None,
            },
            &mut roots,
            post_collection,
            None,
        )
        .map_err(ProcessRegionCollectionFailure::Collection)
    }

    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_max_heap_semantics<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        capacity: ProcessRegionCollectionCapacity,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        if self.policy.encode_fence.is_some() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.collect_with_region_root_inventory_and_max_heap_semantics_inner(
            lease,
            kind,
            min_heap_size,
            capacity,
            None,
            build,
        )
    }

    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_max_heap_semantics_lexical<
        'roots,
        InventoryError,
    >(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        capacity: ProcessRegionCollectionCapacity,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        if self.policy.encode_fence.is_some() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.collect_with_region_root_inventory_and_max_heap_semantics_inner(
            lease,
            kind,
            min_heap_size,
            capacity,
            Some(capability),
            build,
        )
    }

    fn collect_with_region_root_inventory_and_max_heap_semantics_inner<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        capacity: ProcessRegionCollectionCapacity,
        yielding_map_capability: Option<
            &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        >,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        if self.policy.encode_fence.is_some() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        let identity = self
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionCollectionFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region_set.root_admission_view(), identity);
        let (mut roots, post_collection, excluded_roots) =
            build(&mut admission).map_err(ProcessRegionCollectionFailure::Inventory)?;
        drop(admission);
        self.collect_region_set_roots(
            lease,
            RegionSetCollectionPolicy {
                kind,
                min_heap_size,
                capacity,
                excluded_roots,
            },
            &mut roots,
            post_collection,
            yielding_map_capability,
        )
        .map_err(ProcessRegionCollectionFailure::Collection)
    }
}

impl ProcessHeap {
    /// Collect this process through one complete scheduler-admitted root set.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        if self.is_encode_fenced() {
            return Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced,
            ));
        }
        self.with_term_scope(|mut scope| {
            scope.collect_with_region_root_inventory(lease, kind, build)
        })
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    fn minor_selection_uses_original_exclusive_old_and_mature_words() {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut observation = heap.observation();
        observation.max_heap_old_limit = 210;
        let before = ProcessRegionCollectionBefore {
            request: ProcessRegionCollectionRequest {
                kind: RegionSetCollectionKind::Minor,
                min_heap_size: INITIAL_HEAP_SIZE,
                capacity: ProcessRegionCollectionCapacity::default(),
                max_heap: ProcessRegionMaxHeapPolicy {
                    limit: None,
                    kill: false,
                    include_shared_binaries: false,
                    off_heap_mailbox: true,
                    check_minor_before_full: false,
                },
            },
            observation,
            words: dreamvm_term::RegionSetHeapWordObservation {
                young_words: 20,
                old_words: 200,
                young_survivor_words: 20,
                ..Default::default()
            },
            excluded_roots: None,
            started: Instant::now(),
            young_cursor_heap_floor: 0,
        };
        assert!(minor_requires_full(before, Default::default()));
        let excluded = RegionSetCollectionExcludedReachability {
            old_heap_words_before: 20,
            ..Default::default()
        };
        assert!(!minor_requires_full(before, excluded));
        let mut binary_full = before;
        binary_full.observation.bin_old_vheap = binary_full.observation.bin_old_vheap_size;
        assert!(minor_requires_full(binary_full, excluded));
    }
    #[test]
    fn young_cursor_floor_is_ignored_by_max_heap_and_hibernate() {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let before = ProcessRegionCollectionBefore {
            request: ProcessRegionCollectionRequest {
                kind: RegionSetCollectionKind::Full,
                min_heap_size: INITIAL_HEAP_SIZE,
                capacity: ProcessRegionCollectionCapacity::default(),
                max_heap: ProcessRegionMaxHeapPolicy {
                    limit: None,
                    kill: false,
                    include_shared_binaries: false,
                    off_heap_mailbox: false,
                    check_minor_before_full: false,
                },
            },
            observation: heap.observation(),
            words: Default::default(),
            excluded_roots: None,
            started: Instant::now(),
            young_cursor_heap_floor: 131_072,
        };
        let selected = select_collection_limits(before, Default::default());
        assert!(selected.young >= 131_072);
        let mut limited = before;
        limited.request.max_heap.limit = Some(4096);
        let constrained = select_collection_limits(limited, Default::default());
        limited.young_cursor_heap_floor = 0;
        assert_eq!(
            constrained.young,
            select_collection_limits(limited, Default::default()).young
        );
        assert!(constrained.young < 4096);
        limited.request.kind = RegionSetCollectionKind::Hibernate;
        limited.request.max_heap.limit = None;
        limited.young_cursor_heap_floor = 131_072;
        assert!(select_collection_limits(limited, Default::default()).young < INITIAL_HEAP_SIZE);
    }
}
