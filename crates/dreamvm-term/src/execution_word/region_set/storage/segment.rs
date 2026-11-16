//! One process owner, opened once for one exclusive scope.
//!
//! A scheduler slot holds its process heap exclusively for a whole dispatcher
//! run. The segment qualifies the owner's allocation, descriptor and direct
//! layout once when the scope starts and again whenever the owner could have
//! changed, and every read under it borrows that qualification instead of
//! repeating it per word. Reads borrow the segment. Mutation takes
//! [`RegionSetSegment::owner_mut`], whose guard re-qualifies the geometry when
//! it drops, so the only route to the mutable owner is the one that discards
//! the geometry. A view cannot outlive the borrow that produced it, so none
//! survives a mutation.

#![forbid(unsafe_code)]

use super::*;
use crate::execution_word::term_domain::DomainPin;

const CORE_UNCHECKED: u8 = 0;
const CORE_INVALID: u8 = 1;
const CORE_QUALIFIED: u8 = 2;

/// Outcome of fast immediate-key lookup in a resident FlatMap.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlatMapImmediateLookup {
    Matched,
    Absent { matched_prefix: usize },
    Fallback,
}

/// Single-pass classification and optional child projection for `is_nonempty_list`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NonemptyListFastPath {
    /// Confirmed non-list-cell value; `is_nonempty_list` jumps to its failure label.
    NotListCell,
    /// Confirmed resident `Cons` cell with validated `head` and `tail` ready for
    /// an immediately following `get_list`, `get_hd`, or `get_tl`.
    ConsReady {
        head: ExecutionWord,
        tail: ExecutionWord,
    },
    /// Confirmed `ListCell` for `is_nonempty_list` without pre-validated children.
    ConsOnly,
    /// Requires `owner_lexical_class` or canonical fallback.
    Fallback,
}

/// Storage a segment keeps beside its owner: a cached qualification state and
/// a strong edge to the owner's term domain, each taken at first use.
///
/// The scope that opens a segment owns this, so a reborrowed segment shares it
/// with the segment it was reborrowed from. A scope that never reads its
/// owner never qualifies it, and a run of mutations qualifies it once, at the
/// next read.
#[doc(hidden)]
#[derive(Default)]
pub struct RegionSetSegmentState {
    pub(super) core_qualified: std::cell::Cell<u8>,
    // Held for its strong count: while it lives the owner's term domain cannot
    // terminalize, so no read under the segment proves liveness again.
    domain: std::cell::OnceCell<Option<DomainPin>>,
}

/// One process owner, opened once for one exclusive scope.
///
/// A closed or malformed owner yields a segment without qualified core, whose
/// reads return the rejection the unopened owner returns.
#[doc(hidden)]
pub struct RegionSetSegment<'o> {
    owner: &'o mut RegionSetOwner,
    state: &'o mut RegionSetSegmentState,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Exclusive access to the owner beneath a segment. Dropping it discards the
/// segment's qualification state, which the next read qualifies again.
#[doc(hidden)]
pub struct RegionSetSegmentMut<'s, 'o> {
    segment: &'s mut RegionSetSegment<'o>,
}

impl RegionSetOwner {
    /// Open this owner as one exclusive segment, keeping its qualification in
    /// `state`. Nothing is qualified until the segment is first read.
    #[doc(hidden)]
    pub fn open_segment<'o>(
        &'o mut self,
        state: &'o mut RegionSetSegmentState,
    ) -> RegionSetSegment<'o> {
        *state = RegionSetSegmentState::default();
        RegionSetSegment {
            owner: self,
            state,
            _thread_bound: PhantomData,
        }
    }
}

impl<'o> RegionSetSegment<'o> {
    /// The owner, for operations that qualify their own storage.
    #[doc(hidden)]
    #[inline(always)]
    #[must_use]
    pub fn owner(&self) -> &RegionSetOwner {
        self.owner
    }

    /// Exclusive owner access. The guard re-qualifies this segment on drop.
    #[doc(hidden)]
    pub fn owner_mut(&mut self) -> RegionSetSegmentMut<'_, 'o> {
        RegionSetSegmentMut { segment: self }
    }

    /// Check a measured lower bound against the current vacant direct tail.
    /// This does not reserve storage or open a writing cursor. Extra identity
    /// or map-routing words remain subject to ordinary cursor rollback.
    /// Direct words encode buffer addresses, so growing occupied backing needs
    /// the caller's complete root inventory and the moving rewrite path.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn has_young_cursor_capacity(&self, words: usize) -> bool {
        self.qualified_core().is_some_and(|core| {
            core.descriptor
                .young_len
                .checked_add(words)
                .is_some_and(|end| {
                    end <= core.descriptor.young_capacity
                        && collection::direct_tail_fits_ref(&core.descriptor, end)
                })
        })
    }

    /// Admit measured additional cold records before a cursor opens.
    /// Vacant reusable seats keep their original generations and LIFO order.
    /// An owner without physical storage requires ordinary capacity service.
    /// # Errors
    /// Refuses directory bounds or fallible backing reservation.
    #[doc(hidden)]
    pub fn reserve_cold_slots(
        &mut self,
        slots: usize,
    ) -> Result<bool, RegionSetTermBuildRejection> {
        let Some(core) = self.qualified_core() else {
            return Ok(false);
        };
        let additional = slots.saturating_sub(core.free_cold_slots.len());
        let extent = core
            .cold
            .len()
            .checked_add(additional)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if extent <= core.descriptor.cold_capacity {
            return Ok(true);
        }
        self.owner_mut().reserve_cold_capacity(extent)?;
        Ok(true)
    }

    /// A segment over the same owner and qualification for a nested borrower.
    ///
    /// The nested segment ends before this one is used again, and it shares
    /// this one's state, so a mutation through either re-qualifies both.
    #[doc(hidden)]
    #[inline]
    pub fn reborrow(&mut self) -> RegionSetSegment<'_> {
        RegionSetSegment {
            owner: &mut *self.owner,
            state: &mut *self.state,
            _thread_bound: PhantomData,
        }
    }

    /// Forget the qualification state: the owner may have changed. The next
    /// read qualifies it again.
    #[inline]
    fn invalidate(&mut self) {
        self.state.core_qualified.set(CORE_UNCHECKED);
    }

    /// The qualified core for source construction and direct reads, checked at
    /// first use after opening or after a mutation. `None` when the owner did
    /// not open.
    #[inline(always)]
    pub(super) fn qualified_core(&self) -> Option<&RegionSetCore> {
        if self.state.core_qualified.get() == CORE_QUALIFIED {
            return self.owner.core.as_deref();
        }
        self.qualified_core_slow()
    }

    #[cold]
    #[inline(never)]
    fn qualified_core_slow(&self) -> Option<&RegionSetCore> {
        if self.state.core_qualified.get() == CORE_INVALID {
            return None;
        }
        if self
            .state
            .domain
            .get_or_init(|| {
                self.owner
                    .publication_marker()
                    .ok()
                    .and_then(|marker| marker.pin_domain().ok())
            })
            .is_none()
        {
            self.state.core_qualified.set(CORE_INVALID);
            return None;
        }
        #[cfg(feature = "test-observability")]
        crate::storage_access_observation::note_source_opening();
        if let Ok(core) = self.owner.live_header()
            && core.validate_geometry().is_ok()
        {
            self.state.core_qualified.set(CORE_QUALIFIED);
            Some(core)
        } else {
            self.state.core_qualified.set(CORE_INVALID);
            None
        }
    }

    /// Run several lexical term reads under this segment's qualification.
    ///
    /// Each word is decoded and qualified when it enters the loan; owner-backed
    /// projections reuse the segment's qualification. The callback cannot
    /// retain the loan.
    #[doc(hidden)]
    pub fn with_term_read_loan<R>(
        &self,
        visit: impl for<'loan> FnOnce(&RegionSetTermReadLoan<'loan>) -> R,
    ) -> R {
        self.owner
            .with_owner_term_read_loan_in(self.qualified_core(), visit)
    }

    /// Lend one exact owner-joined term to a lexical read callback.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection before the
    /// callback runs.
    #[doc(hidden)]
    #[inline]
    pub fn with_term_ref<R>(
        &self,
        word: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.owner
            .with_owner_term_ref_in(self.qualified_core(), word, read)
    }

    /// Lend two sibling holder words through one source.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection before the
    /// callback runs.
    #[doc(hidden)]
    #[inline]
    pub fn with_term_ref_pair<R>(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.owner
            .with_owner_term_ref_pair_in(self.qualified_core(), left, right, read)
    }

    /// Compare two resident operand words using BEAM `=:=` directly against
    /// this segment's qualified core without constructing `RegionSetTermRef`
    /// wrappers.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection before comparing, or
    /// the exact projection rejection if storage is malformed or comparison
    /// scratch allocation is refused.
    #[doc(hidden)]
    #[inline]
    pub fn exact_equal_words(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
    ) -> Result<Result<bool, RegionSetTermProjectionRejection>, RegionSetTermRefRejection> {
        let Some(core) = self.qualified_core() else {
            return self.with_term_ref_pair(left, right, |l, r| l.exact_equal(&r));
        };
        exact_equality::equal_resident_in_qualified_core(self.owner, core, left, right)
    }

    /// Project the scalar lexical class of one resident operand.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection.
    #[doc(hidden)]
    #[inline(always)]
    pub fn owner_lexical_class(
        &self,
        word: ExecutionWord,
    ) -> Result<Result<LexicalTermClass, RegionSetTermProjectionRejection>, RegionSetTermRefRejection>
    {
        self.owner
            .owner_lexical_class_in(self.qualified_core(), word)
    }

    /// Single-pass classification and optional child projection for `is_nonempty_list`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn classify_nonempty_list(
        &self,
        word: ExecutionWord,
        domain_qualified: &mut bool,
    ) -> NonemptyListFastPath {
        if word == ExecutionWord::nil() || word.is_valid_small() {
            return NonemptyListFastPath::NotListCell;
        }
        if let Some(reference) = word.try_direct_reference() {
            let Some(core) = self.qualified_core() else {
                return NonemptyListFastPath::Fallback;
            };
            let Ok((space, start, kind)) =
                qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
            else {
                return NonemptyListFastPath::Fallback;
            };
            *domain_qualified = true;
            if kind == DirectKind::Cons {
                if let Some(pair) = owner_read::direct_live_words(core, space)
                    .and_then(|live| live.get(start..start + 2))
                    && core
                        .direct(space)
                        .validate_interior_range(space, start + 1, start + 2)
                        .is_ok()
                    && let (Ok(head), Ok(tail)) = (
                        owner_read::decode_and_validate_child_in_core(core, pair[0]),
                        owner_read::decode_and_validate_child_in_core(core, pair[1]),
                    )
                {
                    return NonemptyListFastPath::ConsReady { head, tail };
                }
                return NonemptyListFastPath::ConsOnly;
            }
            if let Some(ObjectStorageControl::Header(header)) =
                owner_read::direct_live_words(core, space)
                    .and_then(|live| live.get(start))
                    .and_then(|w| w.decode_control().ok())
                && header.kind() == ObjectKind::Tuple
                && usize::try_from(header.payload_words()).is_ok()
            {
                return NonemptyListFastPath::NotListCell;
            }
            return NonemptyListFastPath::Fallback;
        }
        if let Some(index) = word.try_atom_index() {
            if *domain_qualified && crate::atom_registry::resolve(index).is_some() {
                return NonemptyListFastPath::NotListCell;
            }
            if crate::atom_registry::resolve(index).is_some() && self.qualified_core().is_some() {
                *domain_qualified = true;
                return NonemptyListFastPath::NotListCell;
            }
            return NonemptyListFastPath::Fallback;
        }
        if word.is_valid_public_non_atom_immediate() {
            if *domain_qualified {
                return NonemptyListFastPath::NotListCell;
            }
            if self.qualified_core().is_some() {
                *domain_qualified = true;
                return NonemptyListFastPath::NotListCell;
            }
        }
        NonemptyListFastPath::Fallback
    }

    /// Project a resident cons through the segment's current qualification.
    ///
    /// # Errors
    /// Rejects malformed source or child loci before either output changes.
    #[doc(hidden)]
    #[inline(always)]
    pub fn project_list_cell_into(
        &self,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<RegionSetResidentListCell, RegionSetTermProjectionRejection> {
        self.owner
            .project_owner_list_cell_into_in(self.qualified_core(), source_slot, head_slot)
    }

    /// Read a cons pair directly under this segment's current owner loan.
    /// Non-cons values return `None`.
    ///
    /// # Errors
    /// Rejects malformed or foreign storage before returning either child.
    #[doc(hidden)]
    #[inline]
    pub fn cons_fields(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<(ExecutionWord, ExecutionWord)>, RegionSetTermProjectionRejection> {
        if let Some(core) = self.qualified_core() {
            return owner_read::cons_fields_in_core(core, word);
        }
        self.owner
            .with_owner_term_ref(word, |term| term.cons_words())
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
    }

    /// Drain up to `buf.len()` consecutive `[Small(0..=255) | Tail]` direct cons
    /// cells from `source_slot`, updating `source_slot` to the first unconsumed tail.
    ///
    /// # Errors
    /// Rejects malformed cell storage before updating `source_slot`.
    #[doc(hidden)]
    #[inline]
    pub fn drain_byte_list_prefix_into(
        &self,
        source_slot: &mut ExecutionWord,
        buf: &mut [u8],
    ) -> Result<usize, RegionSetTermProjectionRejection> {
        self.owner
            .drain_byte_list_prefix_into_in(self.qualified_core(), source_slot, buf)
    }

    /// Project one tuple child through the segment's current qualification.
    ///
    /// # Errors
    /// Rejects malformed loci or an out-of-bounds ordinal without publication.
    #[doc(hidden)]
    #[inline(always)]
    pub fn project_tuple_element_into(
        &self,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.owner.project_owner_tuple_element_into_in(
            self.qualified_core(),
            tuple,
            index,
            output_slot,
        )
    }

    /// Project the resident Small ordering guard result.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection.
    #[doc(hidden)]
    #[inline]
    pub fn owner_lexical_small(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        self.owner
            .owner_lexical_small_in(self.qualified_core(), word)
    }

    /// Complete the resident exact-equality scalar probe.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection.
    #[doc(hidden)]
    pub fn owner_lexical_exact_probe(
        &self,
        word: ExecutionWord,
    ) -> Result<
        Result<RegionSetExactProbe, RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        self.owner
            .owner_lexical_exact_probe_in(self.qualified_core(), word)
    }

    /// Whether one owner-local control slot holds non-value.
    ///
    /// # Errors
    /// Returns the exact owner-root rejection for any other malformed word.
    #[doc(hidden)]
    #[inline]
    pub fn is_owner_non_value(
        &self,
        word: ExecutionWord,
    ) -> Result<bool, RegionSetTermRefRejection> {
        self.owner
            .is_owner_non_value_in(self.qualified_core(), word)
    }

    /// Build and finalize a nonmoving cohort within one exclusive cursor loan.
    ///
    /// The callback completes all fallible admission before returning. A
    /// capacity miss rolls back and returns `None`; success returns the result
    /// and accounting only after publication. Cursor ownership stays within
    /// this method.
    ///
    /// # Errors
    /// Rejects invalid operands, incomplete construction or an inconsistent owner.
    #[doc(hidden)]
    pub fn with_young_cursor<R>(
        &mut self,
        build: impl FnOnce(&mut YoungCursor<'_>) -> Result<R, YoungAllocError>,
    ) -> Result<Option<(R, YoungCursorCommit)>, RegionSetTermBuildRejection> {
        let Some(mut cursor) = self.open_young_cursor()? else {
            return Ok(None);
        };
        match build(&mut cursor)
            .and_then(|built| cursor.commit_in_place().map(|commit| (built, commit)))
        {
            Ok(committed) => Ok(Some(committed)),
            Err(YoungAllocError::OutOfSpace { .. }) => Ok(None),
            Err(YoungAllocError::Rejected(error)) => Err(error),
        }
    }

    /// Open a transactional nonmoving writer under this exclusive segment.
    ///
    /// # Errors
    /// Rejects an owner whose qualified storage no longer agrees.
    #[doc(hidden)]
    #[inline]
    pub fn open_young_cursor(
        &mut self,
    ) -> Result<Option<YoungCursor<'_>>, RegionSetTermBuildRejection> {
        self.open_young_cursor_in(HeapObjectPlacement::Heap)
    }

    #[inline]
    pub(super) fn open_young_cursor_in(
        &mut self,
        placement: HeapObjectPlacement,
    ) -> Result<Option<YoungCursor<'_>>, RegionSetTermBuildRejection> {
        if self.qualified_core().is_none() {
            return Ok(None);
        }
        YoungCursor::open(self.owner, placement).map(Some)
    }

    /// Qualified semantic occupancy and the original mature prefix.
    #[doc(hidden)]
    #[must_use]
    pub fn heap_word_observation(&self) -> RegionSetHeapWordObservation {
        self.owner.heap_word_observation_in(self.qualified_core())
    }

    /// Occupied cold record storage in machine words.
    #[doc(hidden)]
    #[must_use]
    pub fn occupied_cold_record_words(&self) -> usize {
        self.owner
            .occupied_cold_record_words_in(self.qualified_core())
    }

    /// Borrow a root admission view that starts with this segment's source.
    #[doc(hidden)]
    #[must_use]
    pub fn root_admission_view(&self) -> RegionSetRootAdmissionView<'_> {
        RegionSetRootAdmissionView {
            owner: self.owner,
            source: self.qualified_core().map(LiveB5Source::from_qualified_core),
        }
    }

    /// Return the cold descriptor slot already bound to `area`, if any.
    #[doc(hidden)]
    #[inline(always)]
    #[must_use]
    pub fn bound_literal_area_slot(&self, area: &ResidentLiteralArea) -> Option<u32> {
        self.qualified_core()?
            .lookup_literal_area_slot(area)
            .ok()
            .flatten()
    }

    /// Check whether `word` is a tuple of `arity >= 1` whose first element equals `tag_word`.
    ///
    /// # Errors
    /// Rejects non-values, foreign words, or malformed owner storage.
    #[doc(hidden)]
    #[inline(always)]
    pub fn is_tagged_tuple_word(
        &self,
        word: ExecutionWord,
        arity: usize,
        tag_word: ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        let Some(core) = self.qualified_core() else {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        };
        let decoded = word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        match decoded {
            DecodedExecutionWord::NonValue => {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => return Ok(false),
            DecodedExecutionWord::Direct(reference) => {
                let (space, start, kind) =
                    qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if kind != DirectKind::Boxed {
                    return Ok(false);
                }
                let words = owner_read::direct_live_words(core, space)
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let Some(ObjectStorageControl::Header(header)) = words
                    .get(start)
                    .copied()
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    .decode_control()
                    .ok()
                else {
                    return Ok(false);
                };
                if header.kind() != ObjectKind::Tuple {
                    return Ok(false);
                }
                let found = usize::try_from(header.payload_words())
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if found != arity || arity == 0 {
                    return Ok(false);
                }
                let first = words
                    .get(start + 1)
                    .copied()
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    .decode_execution()
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                return Ok(
                    matches!(tag_word.decode(), Ok(DecodedExecutionWord::Atom(_)))
                        && first == tag_word,
                );
            }
            DecodedExecutionWord::External(_) => {}
        }
        let Ok(DecodedExecutionWord::Atom(tag_idx)) = tag_word.decode() else {
            return self
                .with_term_ref(word, |_| false)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed);
        };
        if let DecodedExecutionWord::External(reference) = decoded {
            let source = LiveB5Source::from_qualified_core(core);
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if let Some(view) =
                crate::execution_word::region_set::storage::term_ref::literal_area_object_view(
                    self.owner,
                    &source,
                    reference,
                    ExternalKind::Boxed,
                )?
            {
                if view.shape() != FragmentObjectShape::Tuple
                    || arity == 0
                    || view.physical_words() != arity + 1
                {
                    return Ok(false);
                }
                return Ok(matches!(
                    view.words()[1].decode(),
                    Ok(DecodedFragmentStorageWord::Atom(index)) if index == tag_idx
                ));
            }
        }
        let Some(entry) = crate::atom_registry::resolve(tag_idx) else {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        };
        self.with_term_ref(word, |term| term.is_tagged_tuple(arity, entry.atom_index()))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
    }

    /// Look up one or more immediate keys in a resident FlatMap without
    /// modifying `values_out` on `Absent` or `Fallback`.
    ///
    /// # Errors
    /// Rejects malformed resident child values inside a matched FlatMap.
    #[doc(hidden)]
    pub fn flat_map_lookup_immediates(
        &self,
        map_word: ExecutionWord,
        keys: &[ExecutionWord],
        values_out: Option<&mut [ExecutionWord]>,
    ) -> Result<FlatMapImmediateLookup, RegionSetTermProjectionRejection> {
        let Some(core) = self.qualified_core() else {
            return Ok(FlatMapImmediateLookup::Fallback);
        };
        if values_out
            .as_deref()
            .is_some_and(|out| out.len() < keys.len())
        {
            return Ok(FlatMapImmediateLookup::Fallback);
        }
        if !keys.iter().all(|&key| is_flat_map_immediate(key)) {
            return Ok(FlatMapImmediateLookup::Fallback);
        }
        let source = LiveB5Source::from_qualified_core(core);
        match map_word.decode() {
            Ok(DecodedExecutionWord::Direct(reference))
                if reference.kind() == DirectKind::Boxed =>
            {
                let Ok((space, start, DirectKind::Boxed)) =
                    source.direct_coordinate(reference, RelocationWordLocation::Root(0))
                else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                let Some(live_words) = owner_read::direct_live_words(core, space) else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                let Some(ObjectStorageControl::Header(header)) = live_words
                    .get(start)
                    .and_then(|word| word.decode_control().ok())
                else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                if header.kind() != ObjectKind::FlatMap {
                    return Ok(FlatMapImmediateLookup::Fallback);
                }
                let Some(pair_count) = usize::try_from(header.payload_words())
                    .ok()
                    .and_then(|payload| payload.checked_sub(2))
                else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                let Some(stored_count) = live_words.get(start + 1).map(|w| w.raw()) else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                if u64::try_from(pair_count).ok() != Some(stored_count) {
                    return Ok(FlatMapImmediateLookup::Fallback);
                }
                let Some(map_end) = start.checked_add(3).and_then(|s| s.checked_add(pair_count))
                else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                let Some(map_words) = live_words.get(start..map_end) else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                if pair_count == 0 {
                    return Ok(if keys.is_empty() {
                        FlatMapImmediateLookup::Matched
                    } else {
                        FlatMapImmediateLookup::Absent { matched_prefix: 0 }
                    });
                }
                let Ok(keys_tuple) = map_words[2].decode_execution() else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                let val_slice = &map_words[3..3 + pair_count];
                match keys_tuple.decode() {
                    Ok(DecodedExecutionWord::Direct(keys_ref))
                        if keys_ref.kind() == DirectKind::Boxed =>
                    {
                        let Ok((k_space, k_start, DirectKind::Boxed)) =
                            source.direct_coordinate(keys_ref, RelocationWordLocation::Root(0))
                        else {
                            return Ok(FlatMapImmediateLookup::Fallback);
                        };
                        let Some(k_live) = owner_read::direct_live_words(core, k_space) else {
                            return Ok(FlatMapImmediateLookup::Fallback);
                        };
                        let Some(ObjectStorageControl::Header(k_header)) = k_live
                            .get(k_start)
                            .and_then(|word| word.decode_control().ok())
                        else {
                            return Ok(FlatMapImmediateLookup::Fallback);
                        };
                        if k_header.kind() != ObjectKind::Tuple
                            || usize::try_from(k_header.payload_words()).ok() != Some(pair_count)
                        {
                            return Ok(FlatMapImmediateLookup::Fallback);
                        }
                        let Some(k_end) = k_start
                            .checked_add(1)
                            .and_then(|s| s.checked_add(pair_count))
                        else {
                            return Ok(FlatMapImmediateLookup::Fallback);
                        };
                        let Some(key_slice) = k_live.get(k_start + 1..k_end) else {
                            return Ok(FlatMapImmediateLookup::Fallback);
                        };
                        match_flat_map_slices(
                            &source,
                            keys,
                            values_out,
                            |i, key| key_slice[i] == ObjectStorageWord::execution(key),
                            pair_count,
                            |i| {
                                val_slice[i].decode_execution().map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })
                            },
                        )
                    }
                    Ok(DecodedExecutionWord::External(keys_ref))
                        if keys_ref.kind() == ExternalKind::Boxed && pair_count <= 32 =>
                    {
                        let Ok(Some(keys_view)) =
                            crate::execution_word::region_set::storage::term_ref::literal_area_object_view(
                                self.owner,
                                &source,
                                keys_ref,
                                ExternalKind::Boxed,
                            )
                        else {
                            return Ok(FlatMapImmediateLookup::Fallback);
                        };
                        if keys_view.shape() != FragmentObjectShape::Tuple
                            || keys_view.physical_words() != pair_count + 1
                        {
                            return Ok(FlatMapImmediateLookup::Fallback);
                        }
                        let mut decoded_keys = [ExecutionWord::nil(); 32];
                        for (idx, slot) in decoded_keys[..pair_count].iter_mut().enumerate() {
                            let Ok(Some(word)) =
                                keys_view.public_value_at(idx + 1, RelocationWordLocation::Root(0))
                            else {
                                return Ok(FlatMapImmediateLookup::Fallback);
                            };
                            *slot = word;
                        }
                        match_flat_map_slices(
                            &source,
                            keys,
                            values_out,
                            |i, key| decoded_keys[i] == key,
                            pair_count,
                            |i| {
                                val_slice[i].decode_execution().map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })
                            },
                        )
                    }
                    _ => Ok(FlatMapImmediateLookup::Fallback),
                }
            }
            Ok(DecodedExecutionWord::External(reference))
                if reference.kind() == ExternalKind::Boxed =>
            {
                let Ok(Some(kind @ DirectMapAllocationKind::FlatMap { pair_count })) =
                    map_allocation::LiteralAreaMapAllocationView::public_value_kind(
                        &source,
                        reference,
                        RelocationWordLocation::Root(0),
                    )
                else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                if pair_count == 0 {
                    return Ok(if keys.is_empty() {
                        FlatMapImmediateLookup::Matched
                    } else {
                        FlatMapImmediateLookup::Absent { matched_prefix: 0 }
                    });
                }
                if pair_count > 32 {
                    return Ok(FlatMapImmediateLookup::Fallback);
                }
                let Ok(view) = map_allocation::LiteralAreaMapAllocationView::at(
                    &source,
                    reference,
                    kind,
                    RelocationWordLocation::Root(0),
                ) else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                let Ok(Some(map_allocation::LiteralAreaMapAllocationField::PublicValue {
                    value: keys_tuple,
                })) = view.field_at(2, RelocationWordLocation::Root(0))
                else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                let Ok(DecodedExecutionWord::External(keys_ref)) = keys_tuple.decode() else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                let Ok(Some(keys_view)) =
                    crate::execution_word::region_set::storage::term_ref::literal_area_object_view(
                        self.owner,
                        &source,
                        keys_ref,
                        ExternalKind::Boxed,
                    )
                else {
                    return Ok(FlatMapImmediateLookup::Fallback);
                };
                if keys_view.shape() != FragmentObjectShape::Tuple
                    || keys_view.physical_words() != pair_count + 1
                {
                    return Ok(FlatMapImmediateLookup::Fallback);
                }
                let mut decoded_keys = [ExecutionWord::nil(); 32];
                for (idx, slot) in decoded_keys[..pair_count].iter_mut().enumerate() {
                    let Ok(Some(word)) =
                        keys_view.public_value_at(idx + 1, RelocationWordLocation::Root(0))
                    else {
                        return Ok(FlatMapImmediateLookup::Fallback);
                    };
                    *slot = word;
                }
                match_flat_map_slices(
                    &source,
                    keys,
                    values_out,
                    |i, key| decoded_keys[i] == key,
                    pair_count,
                    |i| match view.field_at(3 + i, RelocationWordLocation::Root(0)) {
                        Ok(Some(map_allocation::LiteralAreaMapAllocationField::PublicValue {
                            value,
                        })) => Ok(value),
                        _ => Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
                    },
                )
            }
            _ => Ok(FlatMapImmediateLookup::Fallback),
        }
    }

    /// Look up one bounded key (`Resident` or `UnboundLiteral`) in a resident
    /// `FlatMap` or `HamtMap` without heap allocation or creating `ColdSlot`
    /// literal-area admissions.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn exact_map_lookup_bounded(
        &self,
        map_word: ExecutionWord,
        key: DirectMapProbeKey<'_>,
        want_value: bool,
    ) -> DirectMapLookupOutcome {
        let Some(core) = self.qualified_core() else {
            return DirectMapLookupOutcome::Fallback;
        };
        direct_fast_ops::exact_map_lookup_in_owner(self.owner, core, map_word, key, want_value)
    }

    /// Compute 32-bit `make_hash2` (`erlang:phash2`) directly over qualified
    /// storage when `< 128` portable-hash events apply (`0` extra reductions).
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn try_phash2_direct(&self, word: ExecutionWord) -> Option<u32> {
        let core = self.qualified_core()?;
        if qualify_word_in_core(self.owner, core, word).is_err() {
            return None;
        }
        direct_fast_ops::try_phash2_direct_in_core(core, word)
    }

    /// Reverse a proper list up to `max_cells` (`<= 39`) onto `tail_word` in a
    /// single contiguous young-tail reservation without opening a cursor.
    ///
    /// # Errors
    /// Rejects invalid `tail_word`, capacity overflow, or owner invariant failure.
    #[doc(hidden)]
    #[inline]
    pub fn try_alloc_reverse_list_direct(
        &mut self,
        list_word: ExecutionWord,
        tail_word: ExecutionWord,
        max_cells: usize,
    ) -> Result<Option<(ExecutionWord, usize)>, RegionSetTermBuildRejection> {
        if self.qualified_core().is_none() {
            return Ok(None);
        }
        direct_fast_ops::try_alloc_reverse_list_in_owner(
            self.owner, list_word, tail_word, max_cells,
        )
    }

    /// Evaluate binary `+`, `-`, or `*` directly into the vacant young tail
    /// without opening a rollback cursor or constructing `NumBigInt`.
    /// Returns `Ok(Some((word, semantic_words)))` on success, or `Ok(None)` when
    /// operands are non-numeric, non-finite, oversized, or young tail capacity
    /// does not fit.
    ///
    /// # Errors
    /// Rejects capacity overflow or owner storage invariant failures before
    /// publishing.
    #[doc(hidden)]
    #[inline]
    pub fn try_eval_binary_arithmetic_direct(
        &mut self,
        op: DirectBinaryArithOp,
        left: ExecutionWord,
        right: ExecutionWord,
    ) -> Result<Option<(ExecutionWord, usize)>, RegionSetTermBuildRejection> {
        if self.qualified_core().is_none() {
            return Ok(None);
        }
        direct_bigint::try_eval_binary_arithmetic_in_owner(self.owner, op, left, right)
    }

    /// Allocate a cons cell directly into the vacant young tail without
    /// opening a rollback cursor. Returns `Ok(None)` when the segment is
    /// unqualified or young capacity does not fit.
    ///
    /// # Errors
    /// Rejects invalid operands or an owner invariant failure before mutating
    /// the heap.
    #[doc(hidden)]
    #[inline(always)]
    pub fn try_alloc_cons_direct(
        &mut self,
        head: ExecutionWord,
        tail: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        let Some(core) = self.qualified_core() else {
            return Ok(None);
        };
        qualify_word_in_core(self.owner, core, head)?;
        qualify_word_in_core(self.owner, core, tail)?;
        let start = core.descriptor.young_len;
        let end = start
            .checked_add(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > core.descriptor.young_capacity
            || !collection::direct_tail_fits_ref(&core.descriptor, end)
        {
            return Ok(None);
        }
        let core = self
            .owner
            .core
            .as_deref_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.young.words[start] = ObjectStorageWord::execution(head);
        core.young.words[start + 1] = ObjectStorageWord::execution(tail);
        let word =
            finish_young_direct_object(core, start, 2, DirectStartShape::Cons, DirectKind::Cons)?;
        Ok(Some(word))
    }

    /// Allocate a tuple directly into the vacant young tail without opening a
    /// rollback cursor. Returns `(word, physical_words)` on success or
    /// `Ok(None)` when unqualified or out of young capacity.
    ///
    /// # Errors
    /// Rejects invalid element words or an owner invariant failure before
    /// mutating the heap.
    #[doc(hidden)]
    #[inline(always)]
    pub fn try_alloc_tuple_direct(
        &mut self,
        elements: &[ExecutionWord],
    ) -> Result<Option<(ExecutionWord, usize)>, RegionSetTermBuildRejection> {
        let Some(core) = self.qualified_core() else {
            return Ok(None);
        };
        if elements.is_empty() {
            return Ok(Some((ExecutionWord::empty_tuple(), 0)));
        }
        let arity = elements.len();
        let words = arity
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let header = ObjectStorageWord::header(
            ObjectKind::Tuple,
            u64::try_from(arity).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        for &elem in elements {
            qualify_word_in_core(self.owner, core, elem)?;
        }
        let start = core.descriptor.young_len;
        let end = start
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > core.descriptor.young_capacity
            || !collection::direct_tail_fits_ref(&core.descriptor, end)
        {
            return Ok(None);
        }
        let core = self
            .owner
            .core
            .as_deref_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.young.words[start] = header;
        for (slot, &elem) in core.young.words[start + 1..end]
            .iter_mut()
            .zip(elements.iter())
        {
            *slot = ObjectStorageWord::execution(elem);
        }
        let word = finish_young_direct_object(
            core,
            start,
            words,
            DirectStartShape::Boxed,
            DirectKind::Boxed,
        )?;
        Ok(Some((word, words)))
    }

    /// Update selected 0-based tuple fields from a `Direct(Boxed)` or
    /// `LiteralArea` tuple into the vacant young tail in place.
    /// Returns `Ok(None)` for unsupported source shapes, index mismatches, or
    /// insufficient young tail capacity.
    ///
    /// # Errors
    /// Rejects invalid replacement operands or an owner invariant failure
    /// before mutating the heap.
    #[doc(hidden)]
    pub fn try_alloc_tuple_update_direct(
        &mut self,
        source_tuple: ExecutionWord,
        expected_arity: usize,
        updates: &[(usize, ExecutionWord)],
    ) -> Result<Option<(ExecutionWord, usize)>, RegionSetTermBuildRejection> {
        let Some(core) = self.qualified_core() else {
            return Ok(None);
        };
        if expected_arity == 0 {
            return Ok(None);
        }
        let words = expected_arity
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let header = ObjectStorageWord::header(
            ObjectKind::Tuple,
            u64::try_from(expected_arity).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        for &(idx, val) in updates {
            if idx >= expected_arity {
                return Ok(None);
            }
            qualify_word_in_core(self.owner, core, val)?;
        }
        let source = LiveB5Source::from_qualified_core(core);
        enum UpdateSource {
            Direct {
                space: DirectSpace,
                src_start: usize,
            },
            LiteralArea {
                reference: ExternalReference,
            },
        }
        let origin = match source_tuple.decode() {
            Ok(DecodedExecutionWord::Direct(reference))
                if reference.kind() == DirectKind::Boxed =>
            {
                let Ok((space, src_start, DirectKind::Boxed)) =
                    source.direct_coordinate(reference, RelocationWordLocation::Root(0))
                else {
                    return Ok(None);
                };
                let Some(src_live) = owner_read::direct_live_words(core, space) else {
                    return Ok(None);
                };
                let Some(ObjectStorageControl::Header(src_header)) = src_live
                    .get(src_start)
                    .and_then(|word| word.decode_control().ok())
                else {
                    return Ok(None);
                };
                if src_header.kind() != ObjectKind::Tuple
                    || usize::try_from(src_header.payload_words()).ok() != Some(expected_arity)
                    || src_start
                        .checked_add(words)
                        .is_none_or(|src_end| src_end > src_live.len())
                {
                    return Ok(None);
                }
                UpdateSource::Direct { space, src_start }
            }
            Ok(DecodedExecutionWord::External(reference))
                if reference.kind() == ExternalKind::Boxed =>
            {
                if source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .is_err()
                {
                    return Ok(None);
                }
                let Ok(Some(view)) =
                    crate::execution_word::region_set::storage::term_ref::literal_area_object_view(
                        self.owner,
                        &source,
                        reference,
                        ExternalKind::Boxed,
                    )
                else {
                    return Ok(None);
                };
                if view.shape() != FragmentObjectShape::Tuple || view.physical_words() != words {
                    return Ok(None);
                }
                UpdateSource::LiteralArea { reference }
            }
            _ => return Ok(None),
        };
        let start = core.descriptor.young_len;
        let end = start
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > core.descriptor.young_capacity
            || !collection::direct_tail_fits_ref(&core.descriptor, end)
        {
            return Ok(None);
        }
        match origin {
            UpdateSource::Direct { space, src_start } => {
                let core = self
                    .owner
                    .core
                    .as_deref_mut()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                match space {
                    DirectSpace::Young => {
                        core.young
                            .words
                            .copy_within(src_start..src_start + words, start);
                    }
                    DirectSpace::Old => {
                        let (old_words, young_words) = (&core.old.words, &mut core.young.words);
                        young_words[start..end]
                            .copy_from_slice(&old_words[src_start..src_start + words]);
                    }
                }
            }
            UpdateSource::LiteralArea { reference } => {
                // Validate/decode all literal elements before mutating `core.young.words`
                // so a malformed literal never touches the vacant young suffix.
                if expected_arity <= 16 {
                    let mut elems = [ExecutionWord::nil(); 16];
                    {
                        let source = LiveB5Source::from_qualified_core(core);
                        let Ok(Some(view)) =
                            crate::execution_word::region_set::storage::term_ref::literal_area_object_view(
                                self.owner,
                                &source,
                                reference,
                                ExternalKind::Boxed,
                            )
                        else {
                            return Ok(None);
                        };
                        for (idx, dst) in elems[..expected_arity].iter_mut().enumerate() {
                            let Ok(Some(val)) =
                                view.public_value_at(idx + 1, RelocationWordLocation::Root(0))
                            else {
                                return Ok(None);
                            };
                            *dst = val;
                        }
                    }
                    let core = self
                        .owner
                        .core
                        .as_deref_mut()
                        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    for (slot, &elem) in core.young.words[start + 1..end]
                        .iter_mut()
                        .zip(elems[..expected_arity].iter())
                    {
                        *slot = ObjectStorageWord::execution(elem);
                    }
                } else {
                    let copied = {
                        let source = LiveB5Source::from_qualified_core(core);
                        let Ok(Some(view)) =
                            crate::execution_word::region_set::storage::term_ref::literal_area_object_view(
                                self.owner,
                                &source,
                                reference,
                                ExternalKind::Boxed,
                            )
                        else {
                            return Ok(None);
                        };
                        let Ok(vec) = (0..expected_arity)
                            .map(|idx| {
                                view.public_value_at(idx + 1, RelocationWordLocation::Root(0))
                                    .ok()
                                    .flatten()
                                    .ok_or(())
                            })
                            .collect::<Result<Vec<_>, ()>>()
                        else {
                            return Ok(None);
                        };
                        vec
                    };
                    let core = self
                        .owner
                        .core
                        .as_deref_mut()
                        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    for (slot, elem) in core.young.words[start + 1..end].iter_mut().zip(copied) {
                        *slot = ObjectStorageWord::execution(elem);
                    }
                }
            }
        }
        let core = self
            .owner
            .core
            .as_deref_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.young.words[start] = header;
        for &(idx, val) in updates {
            core.young.words[start + 1 + idx] = ObjectStorageWord::execution(val);
        }
        let word = finish_young_direct_object(
            core,
            start,
            words,
            DirectStartShape::Boxed,
            DirectKind::Boxed,
        )?;
        Ok(Some((word, words)))
    }
}

impl core::ops::Deref for RegionSetSegmentMut<'_, '_> {
    type Target = RegionSetOwner;

    fn deref(&self) -> &RegionSetOwner {
        self.segment.owner
    }
}

impl core::ops::DerefMut for RegionSetSegmentMut<'_, '_> {
    fn deref_mut(&mut self) -> &mut RegionSetOwner {
        self.segment.owner
    }
}

impl Drop for RegionSetSegmentMut<'_, '_> {
    fn drop(&mut self) {
        self.segment.invalidate();
    }
}

#[inline]
fn is_flat_map_immediate(word: ExecutionWord) -> bool {
    matches!(
        word.decode(),
        Ok(DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::LocalPid { .. })
    )
}

#[inline]
fn validate_resident_child_word(
    source: &LiveB5Source<'_>,
    word: ExecutionWord,
) -> Result<(), RegionSetTermProjectionRejection> {
    match word
        .decode()
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
    {
        DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::LocalPid { .. }
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Nil => Ok(()),
        DecodedExecutionWord::NonValue => {
            Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
        }
        DecodedExecutionWord::Direct(reference) => source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map(|_| ())
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
        DecodedExecutionWord::External(reference) => source
            .validate_external(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
    }
}

fn match_flat_map_slices(
    source: &LiveB5Source<'_>,
    keys: &[ExecutionWord],
    values_out: Option<&mut [ExecutionWord]>,
    key_eq: impl Fn(usize, ExecutionWord) -> bool,
    pair_count: usize,
    read_value: impl Fn(usize) -> Result<ExecutionWord, RegionSetTermProjectionRejection>,
) -> Result<FlatMapImmediateLookup, RegionSetTermProjectionRejection> {
    let find_key = |key: ExecutionWord| (0..pair_count).find(|&i| key_eq(i, key));
    let Some(out) = values_out else {
        for (idx, &key) in keys.iter().enumerate() {
            if find_key(key).is_none() {
                return Ok(FlatMapImmediateLookup::Absent {
                    matched_prefix: idx,
                });
            }
        }
        return Ok(FlatMapImmediateLookup::Matched);
    };
    if out.len() < keys.len() {
        return Ok(FlatMapImmediateLookup::Fallback);
    }
    for (idx, &key) in keys.iter().enumerate() {
        let Some(pair_idx) = find_key(key) else {
            return Ok(FlatMapImmediateLookup::Absent {
                matched_prefix: idx,
            });
        };
        let value = read_value(pair_idx)?;
        validate_resident_child_word(source, value)?;
        out[idx] = value;
    }
    Ok(FlatMapImmediateLookup::Matched)
}

#[inline(always)]
pub(super) fn qualify_word_in_core(
    owner: &RegionSetOwner,
    core: &RegionSetCore,
    word: ExecutionWord,
) -> Result<(), RegionSetTermBuildRejection> {
    match word.decode() {
        Ok(
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil,
        ) => Ok(()),
        Ok(DecodedExecutionWord::Direct(reference)) => {
            if let Err(rejection) =
                qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
            {
                return Err(RegionSetTermBuildRejection::Root {
                    index: 0,
                    rejection: map_root_storage_rejection(rejection),
                });
            }
            Ok(())
        }
        Ok(DecodedExecutionWord::NonValue) => Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        Ok(DecodedExecutionWord::External(_)) | Err(_) => qualify_word_slow(owner, core, word),
    }
}

#[cold]
#[inline(never)]
fn qualify_word_slow(
    owner: &RegionSetOwner,
    core: &RegionSetCore,
    word: ExecutionWord,
) -> Result<(), RegionSetTermBuildRejection> {
    owner.qualify_holders_in(core, &[word])
}

#[inline(always)]
pub(super) fn finish_young_direct_object(
    core: &mut RegionSetCore,
    start: usize,
    words: usize,
    shape: DirectStartShape,
    kind: DirectKind,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    finish_young_direct_object_with_semantic_words(core, start, words, words, shape, kind)
}

#[inline(always)]
pub(super) fn finish_young_direct_object_with_semantic_words(
    core: &mut RegionSetCore,
    start: usize,
    physical_words: usize,
    semantic_words: usize,
    shape: DirectStartShape,
    kind: DirectKind,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    let pointer = core
        .young
        .pointer(start)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let word = ExecutionWord::direct(pointer, kind)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let end = start + physical_words;
    if end > core.young.words.len() {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let start_bits = DirectStartMetadata::allocated(shape, HeapObjectPlacement::Heap).bits();
    let byte_idx = start / 2;
    if physical_words == 2 {
        if start.is_multiple_of(2) {
            core.young.starts[byte_idx] = 0x10 | start_bits;
        } else {
            core.young.starts[byte_idx] = (core.young.starts[byte_idx] & 0x0f) | (start_bits << 4);
            core.young.starts[byte_idx + 1] = (core.young.starts[byte_idx + 1] & 0xf0) | 0x01;
        }
    } else if physical_words == 3 {
        if start.is_multiple_of(2) {
            core.young.starts[byte_idx] = 0x10 | start_bits;
            core.young.starts[byte_idx + 1] = (core.young.starts[byte_idx + 1] & 0xf0) | 0x01;
        } else {
            core.young.starts[byte_idx] = (core.young.starts[byte_idx] & 0x0f) | (start_bits << 4);
            core.young.starts[byte_idx + 1] = 0x11;
        }
    } else {
        core.young
            .set_start(
                start,
                DirectStartMetadata::allocated(shape, HeapObjectPlacement::Heap),
            )
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.young
            .fill_starts(
                start + 1,
                end,
                DirectStartMetadata::heap(DirectStartShape::Interior),
            )
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    }
    core.descriptor.young_len = end;
    core.add_heap_word_stock(RegionSetHeapWordObservation {
        young_words: semantic_words,
        ..RegionSetHeapWordObservation::default()
    });
    Ok(word)
}
