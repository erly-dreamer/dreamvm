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

/// Private: committed scalar geometry qualified under the original owner.
#[derive(Clone, Copy)]
pub(super) struct SegmentGeometry {
    pub(super) descriptor: CanonicalDescriptor,
}

/// Storage a segment keeps beside its owner: the qualified geometry and a
/// strong edge to the owner's term domain, each taken at first use.
///
/// The scope that opens a segment owns this, so a reborrowed segment shares it
/// with the segment it was reborrowed from. A scope that never reads its
/// owner never qualifies it, and a run of mutations qualifies it once, at the
/// next read.
#[doc(hidden)]
#[derive(Default)]
pub struct RegionSetSegmentState {
    geometry: std::cell::OnceCell<Option<SegmentGeometry>>,
    // Held for its strong count: while it lives the owner's term domain cannot
    // terminalize, so no read under the segment proves liveness again.
    domain: std::cell::OnceCell<Option<DomainPin>>,
}

/// One process owner, opened once for one exclusive scope.
///
/// A closed or malformed owner yields a segment without geometry, whose reads
/// return the rejection the unopened owner returns.
#[doc(hidden)]
pub struct RegionSetSegment<'o> {
    owner: &'o mut RegionSetOwner,
    state: &'o mut RegionSetSegmentState,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Exclusive access to the owner beneath a segment. Dropping it discards the
/// segment's geometry, which the next read qualifies again.
#[doc(hidden)]
pub struct RegionSetSegmentMut<'s, 'o> {
    segment: &'s mut RegionSetSegment<'o>,
}

fn qualify(owner: &RegionSetOwner) -> Option<SegmentGeometry> {
    LiveB5Source::open_region_set_detach(owner)
        .ok()
        .map(|source| source.geometry())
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
    #[must_use]
    pub fn owner(&self) -> &RegionSetOwner {
        self.owner
    }

    /// Exclusive owner access. The guard re-qualifies this segment on drop.
    #[doc(hidden)]
    pub fn owner_mut(&mut self) -> RegionSetSegmentMut<'_, 'o> {
        RegionSetSegmentMut { segment: self }
    }

    /// A segment over the same owner and qualification for a nested borrower.
    ///
    /// The nested segment ends before this one is used again, and it shares
    /// this one's state, so a mutation through either re-qualifies both.
    #[doc(hidden)]
    pub fn reborrow(&mut self) -> RegionSetSegment<'_> {
        RegionSetSegment {
            owner: &mut *self.owner,
            state: &mut *self.state,
            _thread_bound: PhantomData,
        }
    }

    /// Forget the geometry: the owner may have changed. The next read
    /// qualifies it again.
    fn invalidate(&mut self) {
        self.state.geometry = std::cell::OnceCell::new();
    }

    /// The geometry for source construction, qualified at first use after
    /// opening or after a mutation. `None` when the owner did not open.
    pub(super) fn geometry(&self) -> Option<&SegmentGeometry> {
        self.state.domain.get_or_init(|| {
            self.owner
                .publication_marker()
                .ok()
                .and_then(|marker| marker.pin_domain().ok())
        });
        self.state
            .geometry
            .get_or_init(|| qualify(self.owner))
            .as_ref()
    }

    /// Run several lexical term reads under this segment's qualification.
    ///
    /// Each word is decoded and qualified when it enters the loan; owner-backed
    /// projections reuse the segment's geometry. The callback cannot retain
    /// the loan.
    #[doc(hidden)]
    pub fn with_term_read_loan<R>(
        &self,
        visit: impl for<'loan> FnOnce(&RegionSetTermReadLoan<'loan>) -> R,
    ) -> R {
        self.owner
            .with_owner_term_read_loan_in(self.geometry(), visit)
    }

    /// Lend one exact owner-joined term to a lexical read callback.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection before the
    /// callback runs.
    #[doc(hidden)]
    pub fn with_term_ref<R>(
        &self,
        word: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.owner
            .with_owner_term_ref_in(self.geometry(), word, read)
    }

    /// Lend two sibling holder words through one source.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection before the
    /// callback runs.
    #[doc(hidden)]
    pub fn with_term_ref_pair<R>(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.owner
            .with_owner_term_ref_pair_in(self.geometry(), left, right, read)
    }

    /// Project the scalar lexical class of one resident operand.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection.
    #[doc(hidden)]
    pub fn owner_lexical_class(
        &self,
        word: ExecutionWord,
    ) -> Result<Result<LexicalTermClass, RegionSetTermProjectionRejection>, RegionSetTermRefRejection>
    {
        self.owner.owner_lexical_class_in(self.geometry(), word)
    }

    /// Project the resident Small ordering guard result.
    ///
    /// # Errors
    /// Returns the exact owner-root or non-value rejection.
    #[doc(hidden)]
    pub fn owner_lexical_small(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        self.owner.owner_lexical_small_in(self.geometry(), word)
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
            .owner_lexical_exact_probe_in(self.geometry(), word)
    }

    /// Whether one owner-local control slot holds non-value.
    ///
    /// # Errors
    /// Returns the exact owner-root rejection for any other malformed word.
    #[doc(hidden)]
    pub fn is_owner_non_value(
        &self,
        word: ExecutionWord,
    ) -> Result<bool, RegionSetTermRefRejection> {
        self.owner.is_owner_non_value_in(self.geometry(), word)
    }

    /// Append one cons into vacant young capacity, if it fits.
    ///
    /// The cell is written and the young length published once; no root is
    /// admitted for the operands, because a holder word is qualified when it
    /// is read. `Ok(None)` is a capacity miss and changes nothing.
    ///
    /// # Errors
    /// Rejects the interpreter-private non-value sentinel as an element.
    #[doc(hidden)]
    pub fn try_append_cons(
        &mut self,
        head: ExecutionWord,
        tail: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        if head == ExecutionWord::non_value() || tail == ExecutionWord::non_value() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let Some(geometry) = self.geometry().copied() else {
            return Ok(None);
        };
        self.owner.qualify_holders_in(&geometry, &[head, tail])?;
        let Some((word, descriptor)) = self.owner.append_cons_in_geometry(&geometry, head, tail)
        else {
            return Ok(None);
        };
        self.published(descriptor);
        Ok(Some(word))
    }

    /// Append one tuple into vacant young capacity, if it fits.
    ///
    /// # Errors
    /// Rejects the interpreter-private non-value sentinel as an element.
    #[doc(hidden)]
    pub fn try_append_tuple(
        &mut self,
        fields: &[ExecutionWord],
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        if fields.contains(&ExecutionWord::non_value()) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let Some(geometry) = self.geometry().copied() else {
            return Ok(None);
        };
        self.owner.qualify_holders_in(&geometry, fields)?;
        let Some((word, descriptor)) = self.owner.append_tuple_in_geometry(&geometry, fields)?
        else {
            return Ok(None);
        };
        self.published(descriptor);
        Ok(Some(word))
    }

    /// Append one finite float into a vacant cold descriptor slot, if it fits.
    ///
    /// # Errors
    /// Rejects non-finite floats or owner storage mismatches before mutation.
    #[doc(hidden)]
    pub fn try_append_float(
        &mut self,
        value: f64,
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        let Some(geometry) = self.geometry().copied() else {
            return Ok(None);
        };
        let Some((word, descriptor)) = self.owner.append_float_in_geometry(&geometry, value)?
        else {
            return Ok(None);
        };
        self.published(descriptor);
        Ok(Some(word))
    }

    /// Append one single-pair FlatMap update into vacant young capacity, if it
    /// is decided by immediate keys and fits in the young tail.
    #[doc(hidden)]
    pub fn try_append_flat_map_update(
        &mut self,
        exact: bool,
        source: ExecutionWord,
        key: ExecutionWord,
        value: ExecutionWord,
    ) -> Option<RegionSetInlineFlatMapUpdate> {
        let geometry = *self.geometry()?;
        let (update, descriptor) = self
            .owner
            .append_flat_map_update_in_geometry(&geometry, exact, source, key, value)?;
        self.published(descriptor);
        Some(update)
    }

    /// Append a reversed proper list (`<= max_cells`) onto `tail` in vacant
    /// young capacity, returning `(result_word, allocated_words)`.
    #[doc(hidden)]
    pub fn try_append_reversed_proper_list(
        &mut self,
        list: ExecutionWord,
        tail: ExecutionWord,
        max_cells: usize,
    ) -> Result<Option<(ExecutionWord, usize)>, RegionSetTermBuildRejection> {
        if list == ExecutionWord::non_value() || tail == ExecutionWord::non_value() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let Some(geometry) = self.geometry().copied() else {
            return Ok(None);
        };
        self.owner.qualify_holders_in(&geometry, &[list, tail])?;
        let Some((word, published_descriptor, allocated_words)) = self
            .owner
            .append_reversed_proper_list_in_geometry(&geometry, list, tail, max_cells)?
        else {
            return Ok(None);
        };
        self.published(published_descriptor);
        Ok(Some((word, allocated_words)))
    }

    /// Append the UTF-8 codepoint list of `atom` into vacant young capacity,
    /// returning `(result_word, allocated_words)`.
    #[doc(hidden)]
    pub fn try_append_atom_codepoints(
        &mut self,
        atom: ExecutionWord,
    ) -> Result<Option<(ExecutionWord, usize)>, RegionSetTermBuildRejection> {
        if atom == ExecutionWord::non_value() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let Some(geometry) = self.geometry().copied() else {
            return Ok(None);
        };
        self.owner.qualify_holders_in(&geometry, &[atom])?;
        let Some((word, descriptor, allocated_words)) = self
            .owner
            .append_atom_codepoints_in_geometry(&geometry, atom)?
        else {
            return Ok(None);
        };
        self.published(descriptor);
        Ok(Some((word, allocated_words)))
    }

    /// Append a replaced-element tuple (`arity <= 16`) into vacant young
    /// capacity, returning `(result_word, allocated_words)`.
    #[doc(hidden)]
    pub fn try_append_setelement(
        &mut self,
        index_one_based: i64,
        tuple: ExecutionWord,
        value: ExecutionWord,
    ) -> Result<Option<(ExecutionWord, usize)>, RegionSetTermBuildRejection> {
        if tuple == ExecutionWord::non_value() || value == ExecutionWord::non_value() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let Some(geometry) = self.geometry().copied() else {
            return Ok(None);
        };
        self.owner.qualify_holders_in(&geometry, &[tuple, value])?;
        let Some((word, descriptor, allocated_words)) =
            self.owner
                .append_setelement_in_geometry(&geometry, index_one_based, tuple, value)?
        else {
            return Ok(None);
        };
        self.published(descriptor);
        Ok(Some((word, allocated_words)))
    }

    /// Append a byte-aligned `binary:part` slice into vacant young capacity,
    /// returning `(result_word, physical_words, policy_words)`.
    #[doc(hidden)]
    pub fn try_append_binary_part(
        &mut self,
        subject: ExecutionWord,
        byte_start: usize,
        byte_len: usize,
    ) -> Result<Option<(ExecutionWord, usize, usize)>, RegionSetTermBuildRejection> {
        if subject == ExecutionWord::non_value() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let Some(geometry) = self.geometry().copied() else {
            return Ok(None);
        };
        self.owner.qualify_holders_in(&geometry, &[subject])?;
        let Some((word, descriptor, physical_words, policy_words)) = self
            .owner
            .append_binary_part_in_geometry(&geometry, subject, byte_start, byte_len)?
        else {
            return Ok(None);
        };
        self.published(descriptor);
        Ok(Some((word, physical_words, policy_words)))
    }

    pub(in crate::execution_word) fn try_append_ets_roots_list(
        &mut self,
        roots: &[crate::execution_word::persistent_map::PersistentRoot],
    ) -> Result<Option<(ExecutionWord, usize, usize)>, RegionSetTermBuildRejection> {
        let Some(geometry) = self.geometry().copied() else {
            return Ok(None);
        };
        let Some((word, published_descriptor, physical_words, policy_words)) = self
            .owner
            .append_ets_roots_list_in_geometry(&geometry, roots)?
        else {
            return Ok(None);
        };
        self.published(published_descriptor);
        Ok(Some((word, physical_words, policy_words)))
    }

    /// Record the descriptor an append published, so the next read need not
    /// qualify the owner again.
    fn published(&mut self, descriptor: CanonicalDescriptor) {
        if let Some(Some(geometry)) = self.state.geometry.get_mut() {
            geometry.descriptor = descriptor;
        }
        debug_assert_eq!(
            self.state
                .geometry
                .get()
                .and_then(|geometry| geometry.as_ref())
                .map(|geometry| geometry.descriptor),
            self.owner.current_descriptor().ok(),
            "an append publishes the descriptor the segment now holds"
        );
    }

    /// Qualified semantic occupancy and the original mature prefix.
    #[doc(hidden)]
    #[must_use]
    pub fn heap_word_observation(&self) -> RegionSetHeapWordObservation {
        self.owner.heap_word_observation_in(self.geometry())
    }

    /// Occupied cold record storage in machine words.
    #[doc(hidden)]
    #[must_use]
    pub fn occupied_cold_record_words(&self) -> usize {
        self.owner.occupied_cold_record_words_in(self.geometry())
    }

    /// Borrow a root admission view that starts with this segment's source.
    #[doc(hidden)]
    #[must_use]
    pub fn root_admission_view(&self) -> RegionSetRootAdmissionView<'_> {
        RegionSetRootAdmissionView {
            owner: self.owner,
            source: self
                .geometry()
                .and_then(|geometry| LiveB5Source::from_geometry(self.owner, geometry).ok()),
        }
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
