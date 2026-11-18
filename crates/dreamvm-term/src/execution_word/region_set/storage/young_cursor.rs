//! Nonmoving construction under one exclusive segment loan.
//!
//! Words returned during the transaction are unpublished until commit. Neither
//! collection nor another owner mutation can occur while the cursor is alive.

use super::*;

mod hamt;
mod maps;
pub(super) mod persistent;
pub use persistent::build::{
    YoungBuildEvent, YoungBuildIdentity, YoungBuildLayout, YoungBuildSource,
};

/// Why a nonmoving construction transaction cannot finish.
#[derive(Debug)]
#[doc(hidden)]
pub enum YoungAllocError {
    /// The current young or cold reserve cannot hold the transaction.
    OutOfSpace {
        /// Direct or semantic words needed by the refused construction.
        needed_words: usize,
    },
    /// An operand or owner fails its existing construction contract.
    Rejected(RegionSetTermBuildRejection),
}

impl From<RegionSetTermBuildRejection> for YoungAllocError {
    fn from(rejection: RegionSetTermBuildRejection) -> Self {
        Self::Rejected(rejection)
    }
}

/// Accounting published by one complete nonmoving construction cohort.
#[doc(hidden)]
pub struct YoungCursorCommit {
    /// Committed BEAM-semantic construction, distinct from physical storage.
    pub allocation_words: usize,
    /// Direct storage and newly built cold-shell pressure.
    pub physical_words: usize,
    /// New lease credit to add to the heap owner's existing young policy.
    pub young_binary_words_added: usize,
    /// New lease credit to add to the heap owner's existing old policy.
    pub old_binary_words_added: usize,
}

/// A rollback-capable writer for the initialized vacant young suffix.
///
/// Only commit makes returned words available to resident root holders. Dropping
/// the cursor restores words, packed starts, cold seats and accounting.
#[doc(hidden)]
pub struct YoungCursor<'seg> {
    owner: &'seg mut RegionSetOwner,
    initial: CanonicalDescriptor,
    initial_young_cold_len: usize,
    young_limit: usize,
    placement: HeapObjectPlacement,
    stock: RegionSetHeapWordObservation,
    allocation_words: usize,
    physical_words: usize,
    binary_credit: B5BinaryVHeapScan,
    committed: bool,
    incomplete: usize,
    compound_incomplete: bool,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

struct CursorBinaryMatchWindow {
    binary: ExecutionWord,
    space: DirectSpace,
    start: usize,
    window: ValidatedBinaryWindow,
    position: u64,
    end: u64,
}

/// Parameters for in-scope `MakeFun3` local closure allocation.
#[doc(hidden)]
pub struct LocalFunAllocationInput<'a> {
    pub module: crate::AtomIndex,
    pub function: crate::AtomIndex,
    pub creator: crate::Pid,
    pub env: &'a [ExecutionWord],
    pub new_uniq: Option<[u8; 16]>,
    pub arity: u32,
    pub fun_label: u32,
    pub index: u32,
    pub old_index: i32,
    pub old_uniq: u32,
}

impl<'seg> YoungCursor<'seg> {
    #[inline]
    pub(super) fn open(
        owner: &'seg mut RegionSetOwner,
        placement: HeapObjectPlacement,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let core = owner
            .core
            .as_ref()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        debug_assert!(core.validate_geometry().is_ok());
        let initial = core.descriptor;
        let young_limit = if initial.old_capacity == 0 {
            initial.young_capacity
        } else {
            initial
                .young_capacity
                .min(initial.old_capacity.saturating_sub(initial.old_len))
        };
        let initial_young_cold_len = core.young_cold_slots.len();
        Ok(Self {
            owner,
            initial,
            initial_young_cold_len,
            young_limit,
            placement,
            stock: RegionSetHeapWordObservation::default(),
            allocation_words: 0,
            physical_words: 0,
            binary_credit: B5BinaryVHeapScan::default(),
            committed: false,
            incomplete: 0,
            compound_incomplete: false,
            _thread_bound: PhantomData,
        })
    }

    fn core(&self) -> &RegionSetCore {
        self.owner
            .core
            .as_ref()
            .expect("the exclusive cursor retains its core")
    }

    fn core_mut(&mut self) -> &mut RegionSetCore {
        self.owner
            .core
            .as_mut()
            .expect("the exclusive cursor retains its core")
    }

    /// Lend the current physical source for source-specific preparation. No
    /// view can outlive the callback or overlap a subsequent cursor write.
    pub(super) fn with_source<R>(
        &self,
        read: impl FnOnce(&LiveB5Source<'_>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        let source = LiveB5Source::from_qualified_core(self.core());
        Ok(read(&source))
    }

    pub(super) fn validate_publication(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetTermBuildRejection> {
        self.owner
            .validate_term_publication(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)
    }

    /// Admit the exact Fragment custody before its publication callback. The
    /// actual cold suffix supplies reused generations without another plan.
    pub(super) fn prepare_fragment_span(
        &self,
    ) -> Result<Option<RegionSetLiteralAreaFragmentSpan>, RegionSetTermBuildRejection> {
        if self.placement != HeapObjectPlacement::Fragment {
            return Ok(None);
        }
        let core = self.core();
        let slots = &core.young_cold_slots[self.initial_young_cold_len..];
        if slots.is_empty() && core.descriptor.young_len == self.initial.young_len {
            return Ok(None);
        }
        let mut loci = BuildVec::new_in(capture_allocator());
        loci.try_reserve_exact(slots.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&loci, slots.len()) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for &index in slots {
            loci.push((index as usize, core.cold[index as usize].generation))
        }
        let loci = finish_exact_build_box(loci, slots.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        RegionSetLiteralAreaFragmentSpan::from_committed_tail(
            core.marker.generation(),
            core.layout_generation,
            self.initial.young_len,
            core.descriptor.young_len,
            loci,
        )
        .map(Some)
    }

    #[doc(hidden)]
    pub fn alloc_pid(&mut self, identity: &Pid) -> Result<ExecutionWord, YoungAllocError> {
        if let Some((id, serial)) = identity.internal_parts_in_vm(&self.core().vm) {
            return ExecutionWord::local_pid(id, serial)
                .map_err(|_| RegionSetTermBuildRejection::PidIdentity.into());
        }
        if identity.is_internal() {
            return Err(RegionSetTermBuildRejection::PidIdentity.into());
        }
        let identity = identity
            .retained_in(&self.core().vm)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.alloc_cold_record(ColdRecord::ExternalPid(ResidentPidDescriptor { identity }))
    }

    /// Construct a builtin resource's canonical same-VM magic reference.
    ///
    /// Identity comes directly from the owning VM's existing resource registry.
    /// The borrowed resource remains available if destination admission fails.
    ///
    /// # Errors
    /// Rejects exhausted cold capacity, identity admission or allocation before
    /// publishing the cursor's suffix.
    #[doc(hidden)]
    pub fn alloc_resource_magic_reference(
        &mut self,
        resource: &ResourceRef,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.next_cold_slot()?;
        let candidate =
            crate::identity::magic_ref_counter_words(crate::identity::next_ref_counter());
        let identity = self
            .core()
            .vm
            .mint_or_reuse_builtin_resource_magic_ref(candidate, resource)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let payload = MagicPayload::new(Arc::new(resource.clone()));
        let descriptor = ContainedMagicRefDescriptor::settled(identity, payload);
        let record = ControlBox::try_new_in(descriptor, self.core().cold.allocator().clone())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.alloc_cold_record(ColdRecord::MagicRef(record))
    }

    #[doc(hidden)]
    pub fn alloc_reference(&mut self, identity: &Ref) -> Result<ExecutionWord, YoungAllocError> {
        if let Some(payload) = LocalRefPayload::for_owner(identity, &self.core().vm)? {
            return self.alloc_local_ref(payload);
        }
        let identity = identity
            .retained_in(&self.core().vm)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let record = ColdRecord::prepare(
            ResidentDescriptorInput::Ref(ResidentRefDescriptor { identity }),
            &capture_allocator(),
        )
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.alloc_cold_record(record)
    }

    fn alloc_local_ref(
        &mut self,
        payload: LocalRefPayload,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let physical_words = payload.physical_words();
        let (start, word) = self.reserve(physical_words, DirectStartShape::Boxed)?;
        for (offset, stored) in payload.object_words()?[..physical_words]
            .iter()
            .copied()
            .enumerate()
        {
            self.core_mut().young.words[start + offset] = stored;
        }
        self.account(payload.semantic_words())?;
        self.incomplete -= 1;
        Ok(word)
    }

    #[inline]
    pub(super) fn qualify_words_in(
        owner: &RegionSetOwner,
        core: &RegionSetCore,
        words: &[ExecutionWord],
    ) -> Result<(), YoungAllocError> {
        for (index, word) in words.iter().enumerate() {
            if matches!(
                word.decode(),
                Ok(DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::LocalPid { .. }
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::EmptyTuple
                    | DecodedExecutionWord::Nil)
            ) {
                continue;
            }
            // Retain the original reference and invalid-word checks from the
            // first value that needs more than canonical immediate decoding.
            return owner
                .qualify_holders_in(core, &words[index..])
                .map_err(Into::into);
        }
        Ok(())
    }

    #[inline]
    fn qualify(&self, words: &[ExecutionWord]) -> Result<(), YoungAllocError> {
        Self::qualify_words_in(self.owner, self.core(), words)
    }

    fn reserve(
        &mut self,
        words: usize,
        shape: DirectStartShape,
    ) -> Result<(usize, ExecutionWord), YoungAllocError> {
        let start = self.core().descriptor.young_len;
        let end = start
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > self.young_limit {
            return Err(YoungAllocError::OutOfSpace {
                needed_words: end - self.initial.young_len,
            });
        }
        let fragment_words = self
            .core()
            .descriptor
            .young_fragment_words
            .checked_add(if self.placement == HeapObjectPlacement::Fragment {
                words
            } else {
                0
            })
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let incomplete = self
            .incomplete
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        self.physical_words = self
            .physical_words
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        self.incomplete = incomplete;
        let placement = self.placement;
        let core = self.core_mut();
        let pointer = core
            .young
            .pointer(start)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let kind = if shape == DirectStartShape::Cons {
            DirectKind::Cons
        } else {
            DirectKind::Boxed
        };
        let word = ExecutionWord::direct(pointer, kind)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        // Advance before writes, so panic in a fill callback rolls back the
        // entire reserved extent, including its not-yet-written suffix.
        core.descriptor.young_len = end;
        core.descriptor.young_fragment_words = fragment_words;
        core.young
            .set_start(start, DirectStartMetadata::allocated(shape, placement))
            .expect("the cursor writes only its admitted head");
        core.young
            .fill_starts(
                start + 1,
                end,
                DirectStartMetadata::heap(DirectStartShape::Interior),
            )
            .expect("the cursor writes only its admitted suffix");
        Ok((start, word))
    }

    fn account(&mut self, words: usize) -> Result<(), YoungAllocError> {
        self.account_as(words, words)
    }

    fn account_as(
        &mut self,
        stock_words: usize,
        allocation_words: usize,
    ) -> Result<(), YoungAllocError> {
        self.stock
            .include_cold(HeapObjectAge::Fresh, self.placement, stock_words)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.allocation_words = self
            .allocation_words
            .checked_add(allocation_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        Ok(())
    }

    /// Construct an immediate integer under the current owner domain.
    ///
    /// # Errors
    /// Rejects integers outside the canonical Small range.
    pub fn small(&self, value: i64) -> Result<ExecutionWord, YoungAllocError> {
        self.owner
            .small_word(value)
            .map_err(|_| RegionSetTermBuildRejection::Capacity.into())
    }

    /// Read an original or completed transaction value without escaping a view.
    ///
    /// # Errors
    /// Rejects a word outside this owner or a malformed projection.
    pub fn with_term_ref<R>(
        &self,
        word: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, YoungAllocError> {
        self.owner
            .with_owner_term_ref_in(Some(self.core()), word, read)
            .map_err(|error| RegionSetTermBuildRejection::ExistingValue(error).into())
    }

    /// Project the qualified words of one cons, retaining their original owner.
    ///
    /// # Errors
    /// Rejects malformed storage; non-cons values return `None`.
    pub fn cons_fields(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<(ExecutionWord, ExecutionWord)>, YoungAllocError> {
        owner_read::cons_fields_in_core(self.core(), word)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant.into())
    }

    /// Project one tuple field for a subsequent write in this transaction.
    ///
    /// # Errors
    /// Rejects malformed storage; an absent field returns `None`.
    pub fn tuple_field(
        &self,
        word: ExecutionWord,
        index: usize,
    ) -> Result<Option<ExecutionWord>, YoungAllocError> {
        self.with_term_ref(word, |term| term.tuple_element_word(index))?
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant.into())
    }

    /// Append a cons from qualified resident or earlier transaction words.
    ///
    /// # Errors
    /// Rejects invalid operands or insufficient vacant capacity.
    pub fn alloc_cons(
        &mut self,
        head: ExecutionWord,
        tail: ExecutionWord,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.qualify(&[head, tail])?;
        let (start, word) = self.reserve(2, DirectStartShape::Cons)?;
        let core = self.core_mut();
        core.young.words[start] = ObjectStorageWord::execution(head);
        core.young.words[start + 1] = ObjectStorageWord::execution(tail);
        self.account(2)?;
        self.incomplete -= 1;
        Ok(word)
    }

    /// Append a proper list from one qualified field cohort.
    ///
    /// # Errors
    /// Rejects invalid fields or insufficient vacant capacity.
    pub fn alloc_list_from_slice(
        &mut self,
        fields: &[ExecutionWord],
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.qualify(fields)?;
        let (word, first) = self.reserve_list_spine(fields.len())?;
        for (index, field) in fields.iter().copied().enumerate() {
            self.core_mut().young.words[first + 2 * index] = ObjectStorageWord::execution(field);
        }
        Ok(word)
    }

    /// Append a proper list of equal-arity tuples from one flat field cohort.
    ///
    /// Each consecutive group supplies one tuple's fields in their original
    /// order. The entire cohort is qualified once, then its spine and tuple payloads
    /// are admitted together without changing their spine-first layout.
    ///
    /// # Errors
    /// Rejects zero arity, incomplete groups, invalid fields or insufficient
    /// vacant capacity. A partial construction cannot be committed.
    ///
    /// # Panics
    /// Panics if the cursor's admitted extent violates an internal storage
    /// invariant while writing its list spine or tuple heads.
    pub fn alloc_tuple_list_from_fields(
        &mut self,
        arity: usize,
        fields: &[ExecutionWord],
    ) -> Result<ExecutionWord, YoungAllocError> {
        if arity == 0 || !fields.len().is_multiple_of(arity) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        self.qualify(fields)?;
        let count = fields.len() / arity;
        if count == 0 {
            return Ok(ExecutionWord::nil());
        }
        let tuple_words = arity
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let spine_words = count
            .checked_mul(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let total_words = fields
            .len()
            .checked_add(count)
            .and_then(|words| words.checked_add(spine_words))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let header = ObjectStorageWord::header(
            ObjectKind::Tuple,
            u64::try_from(arity).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        // Keep the logical cohort debt even when the complete reservation
        // misses. A caller catching that failure still cannot publish it.
        self.incomplete = self
            .incomplete
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let (first, word) = self.reserve(total_words, DirectStartShape::Cons)?;
        let placement = self.placement;
        let young = &mut self.core_mut().young;
        young
            .fill_cons_pairs(first, count, placement)
            .expect("the cursor writes only its admitted list spine");
        for (index, fields) in fields.chunks_exact(arity).enumerate() {
            let start = first + spine_words + index * tuple_words;
            let tuple = ExecutionWord::direct(
                young
                    .pointer(start)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
                DirectKind::Boxed,
            )
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            young
                .set_start(
                    start,
                    DirectStartMetadata::allocated(DirectStartShape::Boxed, placement),
                )
                .expect("the cursor writes only its admitted tuple heads");
            young.words[start] = header;
            for (slot, field) in young.words[start + 1..start + tuple_words]
                .iter_mut()
                .zip(fields)
            {
                *slot = ObjectStorageWord::execution(*field);
            }
            let cell = first + 2 * index;
            young.words[cell] = ObjectStorageWord::execution(tuple);
            let tail = if index + 1 == count {
                ExecutionWord::nil()
            } else {
                ExecutionWord::direct(
                    young
                        .pointer(cell + 2)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
                    DirectKind::Cons,
                )
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            };
            young.words[cell + 1] = ObjectStorageWord::execution(tail);
        }
        self.account(total_words)?;
        self.incomplete -= 2;
        Ok(word)
    }

    /// Append a tuple without an arity-specific staging buffer.
    ///
    /// # Errors
    /// Rejects invalid fields or insufficient vacant capacity.
    pub fn alloc_tuple_from_slice(
        &mut self,
        fields: &[ExecutionWord],
    ) -> Result<ExecutionWord, YoungAllocError> {
        if fields.is_empty() {
            return Ok(ExecutionWord::empty_tuple());
        }
        let arity = fields.len();
        let words = arity
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let header = ObjectStorageWord::header(
            ObjectKind::Tuple,
            u64::try_from(arity).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (start, word) = self.reserve(words, DirectStartShape::Boxed)?;
        self.core_mut().young.words[start] = header;
        self.qualify(fields)?;
        for (slot, field) in self.core_mut().young.words[start + 1..start + words]
            .iter_mut()
            .zip(fields)
        {
            *slot = ObjectStorageWord::execution(*field);
        }
        self.account(words)?;
        self.incomplete -= 1;
        Ok(word)
    }

    /// Fill tuple fields in order under the original exclusive owner loan.
    /// The callback may construct completed children through the same cursor.
    /// A failure after reservation keeps the whole cohort uncommittable.
    ///
    /// # Errors
    /// A fill rejection or capacity miss rolls back when the cursor is dropped.
    pub fn alloc_tuple_with(
        &mut self,
        arity: usize,
        mut fill: impl FnMut(&mut Self, usize) -> Result<ExecutionWord, YoungAllocError>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if arity == 0 {
            return Ok(ExecutionWord::empty_tuple());
        }
        let words = arity
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let header = ObjectStorageWord::header(
            ObjectKind::Tuple,
            u64::try_from(arity).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (start, word) = self.reserve(words, DirectStartShape::Boxed)?;
        self.core_mut().young.words[start] = header;
        for index in 0..arity {
            let field = fill(self, index)?;
            self.qualify(&[field])?;
            self.core_mut().young.words[start + 1 + index] = ObjectStorageWord::execution(field);
        }
        self.account(words)?;
        self.incomplete -= 1;
        Ok(word)
    }

    fn reserve_nil_tuple(
        &mut self,
        arity: usize,
    ) -> Result<(ExecutionWord, usize), YoungAllocError> {
        if arity == 0 {
            return Ok((ExecutionWord::empty_tuple(), 0));
        }
        let words = arity
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let header = ObjectStorageWord::header(
            ObjectKind::Tuple,
            u64::try_from(arity).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (start, word) = self.reserve(words, DirectStartShape::Boxed)?;
        let young = &mut self.core_mut().young;
        young.words[start] = header;
        young.words[start + 1..start + words]
            .fill(ObjectStorageWord::execution(ExecutionWord::nil()));
        self.account(words)?;
        self.incomplete -= 1;
        Ok((word, start))
    }

    fn reserve_list_spine(
        &mut self,
        length: usize,
    ) -> Result<(ExecutionWord, usize), YoungAllocError> {
        if length == 0 {
            return Ok((ExecutionWord::nil(), 0));
        }
        let total_words = length
            .checked_mul(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let start = self.core().descriptor.young_len;
        let end = start
            .checked_add(total_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > self.young_limit {
            return Err(YoungAllocError::OutOfSpace {
                needed_words: end - self.initial.young_len,
            });
        }
        let fragment_words = self
            .core()
            .descriptor
            .young_fragment_words
            .checked_add(if self.placement == HeapObjectPlacement::Fragment {
                total_words
            } else {
                0
            })
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let next_physical_words = self
            .physical_words
            .checked_add(total_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let first_pointer = self
            .core()
            .young
            .pointer(start)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let root = ExecutionWord::direct(first_pointer, DirectKind::Cons)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let base_addr = u64::try_from(first_pointer.as_ptr().addr())
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let cell_stride = u64::try_from(size_of::<ObjectStorageWord>() * 2)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let last_addr = u64::try_from(length - 1)
            .ok()
            .and_then(|count| count.checked_mul(cell_stride))
            .and_then(|delta| base_addr.checked_add(delta))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        ExecutionWord::direct_address(last_addr, DirectKind::Cons)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        self.account(total_words)?;
        self.physical_words = next_physical_words;
        let placement = self.placement;
        let core = self.core_mut();
        core.descriptor.young_len = end;
        core.descriptor.young_fragment_words = fragment_words;
        core.young
            .fill_cons_pairs(start, length, placement)
            .expect("the cursor writes only its admitted list spine");
        let nil_storage = ObjectStorageWord::execution(ExecutionWord::nil());
        let mut next_raw = root.raw();
        let last_index = length - 1;
        for (index, cell) in core.young.words[start..end]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .enumerate()
        {
            next_raw += cell_stride;
            cell[0] = nil_storage;
            cell[1] = if index < last_index {
                ObjectStorageWord::execution(ExecutionWord::from_bits(next_raw))
            } else {
                nil_storage
            };
        }
        Ok((root, start))
    }

    /// Allocate a proper or improper list of byte small integers chained onto `tail`.
    ///
    /// # Errors
    /// Rejects an invalid tail or insufficient vacant capacity.
    pub fn alloc_byte_list(
        &mut self,
        bytes: &[u8],
        tail: ExecutionWord,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.qualify(&[tail])?;
        if bytes.is_empty() {
            return Ok(tail);
        }
        let (root, start) = self.reserve_list_spine(bytes.len())?;
        let end = start + bytes.len() * 2;
        let words = &mut self.core_mut().young.words[start..end];
        for (pair, &byte) in words.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
            let small = ExecutionWord::small(i64::from(byte))
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            pair[0] = ObjectStorageWord::execution(small);
        }
        if tail != ExecutionWord::nil() {
            words[words.len() - 1] = ObjectStorageWord::execution(tail);
        }
        Ok(root)
    }

    /// Allocate one port identity record in cold storage.
    ///
    /// # Errors
    /// Rejects foreign-VM ports, allocation failure, or insufficient cold slots.
    pub fn alloc_port(&mut self, identity: &crate::Port) -> Result<ExecutionWord, YoungAllocError> {
        if identity
            .internal_domain()
            .is_some_and(|vm| !self.core().marker.belongs_to_vm(vm))
        {
            return Err(RegionSetTermBuildRejection::PortIdentity.into());
        }
        let vm = self
            .core()
            .marker
            .current_encode_identity_domain()
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        let identity = identity
            .retained_in(&vm)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.alloc_cold_record(ColdRecord::Port(ResidentPortDescriptor { identity }))
    }

    /// Append a finite float as a header and one raw payload word.
    ///
    /// # Errors
    /// Rejects non-finite values or insufficient direct capacity.
    pub fn alloc_float(&mut self, value: f64) -> Result<ExecutionWord, YoungAllocError> {
        if !value.is_finite() {
            return Err(RegionSetTermBuildRejection::Capacity.into());
        }
        let header = ObjectStorageWord::header(ObjectKind::Float, 1)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (start, word) = self.reserve(2, DirectStartShape::Boxed)?;
        self.core_mut().young.words[start] = header;
        self.core_mut().young.words[start + 1] = ObjectStorageWord::from_raw(value.to_bits());
        self.account(FLOAT_HEAP_WORDS)?;
        self.incomplete -= 1;
        Ok(word)
    }

    /// Normalize signed little-endian `u64` magnitude limbs to a canonical
    /// `Small` immediate or allocate an inline `ObjectKind::BigInt` in young space.
    ///
    /// # Errors
    /// Returns [`YoungAllocError::OutOfSpace`] when young capacity is exhausted
    /// or [`YoungAllocError::Rejected`] on invalid capacity/build invariants.
    #[doc(hidden)]
    pub fn alloc_integer_from_magnitude(
        &mut self,
        negative: bool,
        limbs: &[u64],
    ) -> Result<ExecutionWord, YoungAllocError> {
        if self.compound_incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let mut len = limbs.len();
        while len > 0 && limbs[len - 1] == 0 {
            len -= 1;
        }
        if len == 0 {
            return ExecutionWord::small(0)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant.into());
        }
        if len == 1 {
            let lo = limbs[0];
            if !negative && lo <= crate::execution_word::SMALL_MAX as u64 {
                return ExecutionWord::small(lo as i64)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant.into());
            }
            if negative && lo <= crate::execution_word::SMALL_MIN.unsigned_abs() {
                return ExecutionWord::small(-(lo as i64))
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant.into());
            }
        }
        let sign = if negative {
            crate::execution_word::FragmentBigIntSign::Negative
        } else {
            crate::execution_word::FragmentBigIntSign::Positive
        };
        self.alloc_bigint_limbs(sign, &limbs[..len])
    }

    pub(super) fn alloc_bigint_limbs(
        &mut self,
        sign: crate::execution_word::FragmentBigIntSign,
        limbs: &[u64],
    ) -> Result<ExecutionWord, YoungAllocError> {
        validate_canonical_bigint_slice(sign, limbs)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.alloc_validated_bigint_iter(sign, limbs.len(), limbs.iter().copied())
    }

    pub(super) fn alloc_validated_bigint_iter(
        &mut self,
        sign: crate::execution_word::FragmentBigIntSign,
        limb_count: usize,
        limbs: impl Iterator<Item = u64>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let payload_words = limb_count
            .checked_add(1)
            .and_then(|words| u64::try_from(words).ok())
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let physical_words = limb_count
            .checked_add(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let semantic_words = normalized_bigint_heap_words(limb_count)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let header = ObjectStorageWord::header(ObjectKind::BigInt, payload_words)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (start, word) = self.reserve(physical_words, DirectStartShape::Boxed)?;
        let dst = &mut self.core_mut().young.words[start..start + physical_words];
        dst[0] = header;
        dst[1] = ObjectStorageWord::from_raw(sign as u64);
        let mut written = 0usize;
        for limb in limbs {
            if written >= limb_count {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
            }
            dst[2 + written] = ObjectStorageWord::from_raw(limb);
            written += 1;
        }
        if written != limb_count {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        self.account(semantic_words)?;
        self.incomplete -= 1;
        Ok(word)
    }

    /// Allocate one local `MakeFun3` closure directly into a reserved cold slot.
    ///
    /// # Errors
    /// Returns [`YoungAllocError::OutOfSpace`] when cold or young capacity is
    /// exhausted, or [`YoungAllocError::Rejected`] if any captured environment
    /// word or descriptor metadata is invalid.
    #[doc(hidden)]
    pub fn alloc_local_fun(
        &mut self,
        input: LocalFunAllocationInput<'_>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if self.compound_incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        if input.arity > u32::from(u8::MAX) || input.env.len() > usize::from(u8::MAX) {
            return Err(RegionSetTermBuildRejection::Capacity.into());
        }
        self.owner.qualify_holders_in(self.core(), input.env)?;
        self.next_cold_slot()?;
        let mut children = Vec::new();
        children
            .try_reserve_exact(input.env.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for &word in input.env {
            children.push(word);
        }
        let children = finish_exact_box(children, input.env.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let fun = ResidentFunDescriptor {
            module: input.module,
            function: input.function,
            creator: Some(input.creator),
            children: ResidentChildren::new(children),
            new_uniq: input.new_uniq,
            arity: input.arity,
            fun_label: input.fun_label,
            index: input.index,
            old_index: input.old_index,
            old_uniq: input.old_uniq,
            carrier: FunCarrier::Local,
        };
        fun.validate_marker(&self.core().marker)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let record = ColdRecord::prepare(
            ResidentDescriptorInput::Fun(fun),
            self.core().cold.allocator(),
        )
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.alloc_cold_record(record)
    }

    fn alloc_binary_lease(
        &mut self,
        descriptor: ResidentBinaryLeaseDescriptor,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let record = ColdRecord::prepare(
            ResidentDescriptorInput::BinaryLease(descriptor),
            &capture_allocator(),
        )
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.alloc_cold_record(record)
    }

    pub(super) fn alloc_cold_record(
        &mut self,
        record: ColdRecord,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let credit = match &record {
            binary @ (ColdRecord::BinaryLease(_) | ColdRecord::WritableBinaryLease(_))
                if !binary.binary_lease().borrowed_immutable() =>
            {
                let record = binary.binary_lease();
                let mut credit = B5BinaryVHeapScan::default();
                fold_binary_lease_charge(
                    record.generation(),
                    record.policy_credited_words(),
                    1,
                    &mut credit,
                )
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                credit
            }
            ColdRecord::MagicRef(record) => B5BinaryVHeapScan {
                young_words: record.get().policy_credited_words(),
                ..B5BinaryVHeapScan::default()
            },
            _ => B5BinaryVHeapScan::default(),
        };
        let words = record
            .ordinary_heap_words()
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.alloc_cold_with(words, credit, || record)
    }

    /// Observe the next admitted directory seat without withdrawing it. This
    /// lets a prepared source admit its Fragment receipt before moving payload.
    pub(super) fn next_cold_slot(
        &self,
    ) -> Result<(usize, DescriptorSlotGeneration), YoungAllocError> {
        if self.core().descriptor.young_len > self.young_limit {
            return Err(YoungAllocError::OutOfSpace { needed_words: 0 });
        }
        Self::available_cold_slot(self.core())
            .ok_or(YoungAllocError::OutOfSpace { needed_words: 0 })
    }

    /// Observe the next cold seat while an immutable source loan still lives.
    pub(super) fn available_cold_slot(
        core: &RegionSetCore,
    ) -> Option<(usize, DescriptorSlotGeneration)> {
        let index = if let Some(&index) = core.free_cold_slots.last() {
            index as usize
        } else if core.cold.len() < core.descriptor.cold_capacity {
            core.cold.len()
        } else {
            return None;
        };
        Some((
            index,
            core.cold
                .get(index)
                .map_or(DescriptorSlotGeneration::INITIAL, |slot| slot.generation),
        ))
    }

    /// Preflight every scalar admission before invoking the payload move.
    /// No fallible work remains after `build`, so prepared recipes retain large
    /// integer and magic payloads on capacity or accounting refusal.
    pub(super) fn alloc_cold_with(
        &mut self,
        words: usize,
        credit: B5BinaryVHeapScan,
        build: impl FnOnce() -> ColdRecord,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let (index, _) = self.next_cold_slot().map_err(|error| match error {
            YoungAllocError::OutOfSpace { .. } => YoungAllocError::OutOfSpace {
                needed_words: words,
            },
            error => error,
        })?;
        let one_based =
            u32::try_from(index + 1).map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let word = ExecutionWord::external(ExternalKind::Boxed, one_based, 0)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let next_credit = self
            .binary_credit
            .checked_add(credit)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let mut next_stock = self.stock;
        next_stock
            .include_cold(HeapObjectAge::Fresh, self.placement, words)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.core()
            .heap_word_stock
            .checked_add(next_stock)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let next_allocation = self
            .allocation_words
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let next_physical = self
            .physical_words
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let placement = self.placement;
        let record = build();
        debug_assert_eq!(record.ordinary_heap_words().ok(), Some(words));
        let core = self.core_mut();
        if index < core.cold.len() {
            assert!(core.reuse_vacant_record(index, record));
            core.cold[index].placement = placement;
        } else {
            core.append_record(physical::ColdSlot {
                generation: DescriptorSlotGeneration::INITIAL,
                age: HeapObjectAge::Fresh,
                placement,
                record,
            });
        }
        core.descriptor.cold_len = core.cold.len();
        self.stock = next_stock;
        self.allocation_words = next_allocation;
        self.physical_words = next_physical;
        self.binary_credit = next_credit;
        Ok(word)
    }

    /// Bind an unbound borrowable `ResidentLiteralArea` into one cold slot and
    /// return its qualified external execution word, or reuse an already-bound
    /// or inline literal word without writing.
    ///
    /// # Errors
    /// Returns [`YoungAllocError::OutOfSpace`] when cold capacity is exhausted,
    /// or [`YoungAllocError::Rejected`] for copy-only, unpublished, retiring,
    /// allocation-refused, or foreign-VM selections.
    #[doc(hidden)]
    pub fn bind_or_reuse_module_literal_word(
        &mut self,
        selection: &crate::ActivatedModuleLiteralSelection<'_>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if !selection.belongs_to_vm(&self.core().vm) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        if let Some(word) = self.owner.reused_module_literal_word(selection) {
            return Ok(word);
        }
        if self.compound_incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let mut area_and_root: Option<(
            ResidentLiteralArea,
            crate::execution_word::structural_fragment::ResolvedFragmentRoot,
        )> = None;
        let mut lookup_failure = false;
        let mut qualification_work = 0_usize;
        let qualified = {
            let vm = &self.core().vm;
            selection.qualify_reused_roots_in_vm(
                true,
                |qualification, selection_vm, fragment, root| {
                    if let Some(area) = qualification.resident_area()
                        && area.belongs_to_vm(selection_vm)
                        && area.belongs_to_vm(vm)
                        && area.fragment_identity() == fragment
                        && area.contains_public_root(root)
                    {
                        area_and_root = Some((area, root));
                        Ok(true)
                    } else {
                        lookup_failure = true;
                        Ok(false)
                    }
                },
                |work| qualification_work = qualification_work.saturating_add(work),
            )
        };
        if lookup_failure || !qualified.unwrap_or(false) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let Some((area, root)) = area_and_root else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        };
        let admission = area
            .try_admit()
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        self.next_cold_slot().map_err(|error| match error {
            YoungAllocError::OutOfSpace { .. } => YoungAllocError::OutOfSpace { needed_words: 1 },
            other => other,
        })?;
        if let Some(slots) = self
            .core()
            .prepare_literal_area_slot_capacity(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?
        {
            self.core_mut().literal_area_slots = slots;
        }
        self.alloc_cold_with(0, B5BinaryVHeapScan::default(), || {
            ColdRecord::LiteralArea(admission.area().clone())
        })?;
        drop(admission);
        let slot = self
            .core()
            .lookup_literal_area_slot(&area)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        area.external_word_for_root(slot, root)
            .ok_or_else(|| RegionSetTermBuildRejection::InvalidBuiltTerm.into())
    }

    /// Copy a heap binary, admitting its payload backing only when needed.
    ///
    /// # Errors
    /// Rejects unsupported extents, backing refusal or insufficient tail seats.
    #[inline]
    pub fn alloc_heap_binary(&mut self, bytes: &[u8]) -> Result<ExecutionWord, YoungAllocError> {
        if bytes.len() <= 64 {
            if self.compound_incomplete {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
            }
            return self.alloc_inline_binary(bytes, 2 + bytes.len().div_ceil(8));
        }
        let bit_len = u64::try_from(bytes.len())
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        self.alloc_heap_bitstring(bytes, bit_len)
    }

    /// Check the complete direct and cold extent before withdrawing host input.
    /// No capacity is consumed; the exclusive cursor prevents intervening writes.
    /// # Errors
    /// Rejects an incomplete compound or insufficient current tail capacity.
    pub fn ensure_capacity(
        &self,
        young_words: usize,
        cold_seats: usize,
    ) -> Result<(), YoungAllocError> {
        if self.compound_incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let core = self.core();
        let end = core
            .descriptor
            .young_len
            .checked_add(young_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let available =
            core.free_cold_slots.len() + (core.descriptor.cold_capacity - core.cold.len());
        if end > self.young_limit || cold_seats > available {
            return Err(YoungAllocError::OutOfSpace {
                needed_words: end - self.initial.young_len,
            });
        }
        Ok(())
    }

    /// Install immutable retained bytes without copying the payload allocation.
    /// The caller retains the range for fallback if this transaction rolls back.
    /// Small ranges follow the ordinary inline copy rule.
    /// # Errors
    /// Rejects capacity, backing admission or accounting overflow.
    pub fn alloc_retained_heap_binary(
        &mut self,
        range: &RetainedBinaryRange,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if range.bit_len <= BINARY_INLINE_BITS_LIMIT {
            return self.alloc_heap_bitstring(range.bytes(), range.bit_len);
        }
        self.ensure_capacity(6, 1)?;
        let PreparedResidentBinaryMatchBacking::Leased {
            descriptor,
            bit_start,
        } = &range.source.backing
        else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        };
        let start = bit_start
            .checked_add(range.bit_start)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        self.alloc_heap_binary_lease(range.bit_len, start, descriptor.owner().clone_exact())
    }

    /// Append coordinates for a cohort of byte-aligned inline binaries.
    ///
    /// Each input is at most 64 bytes. The producer supplies its measured count
    /// and physical extent; emitted spans must match before accounting or
    /// publication. Coordinates stay unpublished until cursor commit.
    ///
    /// # Errors
    /// Rejects unsupported extents, inconsistent plans, incomplete compound
    /// construction, allocation refusal or insufficient tail capacity. Errors
    /// preserve the output prefix. A caught reservation or write failure
    /// leaves the cohort uncommittable.
    ///
    /// # Panics
    /// Panics if the cursor's admitted extent cannot hold its binary heads.
    #[doc(hidden)]
    pub fn alloc_inline_binaries_into<'a, I>(
        &mut self,
        count: usize,
        physical_words: usize,
        mut inputs: I,
        output: &mut Vec<ExecutionWord>,
    ) -> Result<(), YoungAllocError>
    where
        I: Iterator<Item = &'a [u8]>,
    {
        if self.compound_incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let minimum_words = count
            .checked_mul(3)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if physical_words < minimum_words || (count == 0 && physical_words != 0) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        if count == 0 {
            return if inputs.next().is_none() {
                Ok(())
            } else {
                Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into())
            };
        }
        // Each inline binary has one physical metadata word beyond its exact
        // BEAM-semantic header and data stock.
        let semantic_words = physical_words - count;
        self.incomplete = self
            .incomplete
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let (first, _) = self.reserve(physical_words, DirectStartShape::Boxed)?;
        let end = first + physical_words;
        let output_start = output.len();
        let result: Result<(), YoungAllocError> = (|| {
            output
                .try_reserve_exact(count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            let placement = self.placement;
            let young = &mut self.core_mut().young;
            let mut start = first;
            for bytes in inputs {
                if bytes.len() > 64 || output.len() - output_start == count {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                }
                let data_words = bytes.len().div_ceil(8);
                let next = start
                    .checked_add(3 + data_words)
                    .filter(|&next| next <= end)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let word = ExecutionWord::direct(
                    young
                        .pointer(start)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
                    DirectKind::Boxed,
                )
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                young
                    .set_start(
                        start,
                        DirectStartMetadata::allocated(DirectStartShape::Boxed, placement),
                    )
                    .expect("the cursor writes only its admitted binary heads");
                let header = ObjectStorageWord::header(ObjectKind::Binary, (2 + data_words) as u64)
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                Self::write_inline_binary_header(young, start, header, (bytes.len() * 8) as u64);
                for index in 0..data_words {
                    young.words[start + 3 + index] =
                        ObjectStorageWord::from_raw(Self::inline_binary_data_word(bytes, index));
                }
                output.push(word);
                start = next;
            }
            if start != end || output.len() - output_start != count {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
            }
            self.account_as(semantic_words, semantic_words)?;
            self.incomplete -= 2;
            Ok(())
        })();
        if result.is_err() {
            output.truncate(output_start);
        }
        result
    }

    /// Copy an exact bit extent, normalizing unused trailing payload bits.
    /// # Errors
    /// Rejects a mismatched byte extent, capacity or backing admission.
    pub fn alloc_heap_bitstring(
        &mut self,
        bytes: &[u8],
        bit_len: u64,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if usize::try_from(bit_len.div_ceil(8)).ok() != Some(bytes.len())
            || !crate::resident_binary_bit_extent_supported(bit_len)
        {
            return Err(RegionSetTermBuildRejection::Capacity.into());
        }
        if self.compound_incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        if bytes.len() <= 64 {
            let kind = if bit_len.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            };
            return self.alloc_inline_binary_words(
                kind,
                bit_len,
                2 + bytes.len().div_ceil(8),
                |index| {
                    let start = index * 8;
                    let mut chunk = [0; 8];
                    let data = &bytes[start..bytes.len().min(start + 8)];
                    chunk[..data.len()].copy_from_slice(data);
                    let mut value = u64::from_be_bytes(chunk);
                    let remaining = bit_len - (index as u64) * 64;
                    if remaining < 64 {
                        value &= u64::MAX << (64 - remaining);
                    }
                    value
                },
            );
        }
        let end = self
            .core()
            .descriptor
            .young_len
            .checked_add(6)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > self.young_limit
            || (self.core().free_cold_slots.is_empty()
                && self.core().cold.len() == self.core().descriptor.cold_capacity)
        {
            return Err(YoungAllocError::OutOfSpace {
                needed_words: end - self.initial.young_len,
            });
        }
        let mut owned = Vec::new();
        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || {
            owned.try_reserve_exact(bytes.len())
        })
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        owned.extend_from_slice(bytes);
        self.alloc_owned_heap_bitstring(owned, bit_len)
    }

    /// Move one prepared binary buffer into the ordinary lease/window writer.
    /// Small results still use inline words; larger results retain this exact
    /// allocation instead of copying it into another byte vector.
    /// # Errors
    /// Rejects invalid extent, backing refusal or insufficient tail seats.
    pub fn alloc_owned_heap_bitstring(
        &mut self,
        mut owned: Vec<u8>,
        bit_len: u64,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if owned.len() <= 64 {
            return if bit_len == (owned.len() * 8) as u64 {
                self.alloc_heap_binary(&owned)
            } else {
                self.alloc_heap_bitstring(&owned, bit_len)
            };
        }
        if usize::try_from(bit_len.div_ceil(8)).ok() != Some(owned.len())
            || !crate::resident_binary_bit_extent_supported(bit_len)
        {
            return Err(RegionSetTermBuildRejection::Capacity.into());
        }
        if self.compound_incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let end = self
            .core()
            .descriptor
            .young_len
            .checked_add(6)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > self.young_limit
            || (self.core().free_cold_slots.is_empty()
                && self.core().cold.len() == self.core().descriptor.cold_capacity)
        {
            return Err(YoungAllocError::OutOfSpace {
                needed_words: end - self.initial.young_len,
            });
        }
        if !bit_len.is_multiple_of(8) {
            let mask = u8::MAX << (8 - bit_len % 8);
            *owned
                .last_mut()
                .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)? &= mask;
        }
        let lease = BinaryOwnerLease::try_from_prepared_bytes(owned)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.alloc_heap_binary_lease(bit_len, 0, lease)
    }

    fn alloc_heap_binary_lease(
        &mut self,
        bit_len: u64,
        bit_start: u64,
        lease: BinaryOwnerLease,
    ) -> Result<ExecutionWord, YoungAllocError> {
        // From the first cold mutation through its complete public window,
        // a caught error must not authorize publication of a private BinRef.
        self.compound_incomplete = true;
        let word = self.alloc_binary_lease(ResidentBinaryLeaseDescriptor::from_validated_owner(
            BinaryLeaseGeneration::Young,
            lease,
        ))?;
        let generation = match word
            .decode()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
        {
            DecodedExecutionWord::External(reference) => self.core().cold
                [reference.owner_slot() as usize - 1]
                .generation
                .get(),
            _ => unreachable!("the new lease has a cold seat"),
        };
        let result = self.alloc_leased_binary_window(bit_len, bit_start, word, generation)?;
        self.compound_incomplete = false;
        Ok(result)
    }

    fn alloc_inline_binary(
        &mut self,
        bytes: &[u8],
        allocation_words: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.alloc_inline_binary_words(
            ObjectKind::Binary,
            (bytes.len() * 8) as u64,
            allocation_words,
            |index| Self::inline_binary_data_word(bytes, index),
        )
    }

    #[inline]
    fn inline_binary_data_word(bytes: &[u8], index: usize) -> u64 {
        let start = index * 8;
        let source = &bytes[start..bytes.len().min(start + 8)];
        let mut chunk = [0; 8];
        chunk[..source.len()].copy_from_slice(source);
        u64::from_be_bytes(chunk)
    }

    fn write_inline_binary_header(
        young: &mut physical::DirectBuffer,
        start: usize,
        header: ObjectStorageWord,
        bit_len: u64,
    ) {
        young.words[start] = header;
        young.words[start + 1] = ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE);
        young.words[start + 2] = ObjectStorageWord::from_raw(bit_len);
    }

    fn alloc_inline_binary_words(
        &mut self,
        kind: ObjectKind,
        bit_len: u64,
        allocation_words: usize,
        mut data: impl FnMut(usize) -> u64,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.alloc_inline_binary_from(kind, bit_len, allocation_words, |_, index| Ok(data(index)))
    }

    fn alloc_inline_binary_from(
        &mut self,
        kind: ObjectKind,
        bit_len: u64,
        allocation_words: usize,
        mut data: impl FnMut(&Self, usize) -> Result<u64, YoungAllocError>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let data_words = usize::try_from(bit_len.div_ceil(64))
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let header = ObjectStorageWord::header(kind, (2 + data_words) as u64)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (start, word) = self.reserve(3 + data_words, DirectStartShape::Boxed)?;
        Self::write_inline_binary_header(&mut self.core_mut().young, start, header, bit_len);
        for index in 0..data_words {
            let value = data(self, index)?;
            self.core_mut().young.words[start + 3 + index] = ObjectStorageWord::from_raw(value);
        }
        self.account_as(2 + data_words, allocation_words)?;
        self.incomplete -= 1;
        Ok(word)
    }

    fn alloc_leased_binary_window(
        &mut self,
        bit_len: u64,
        bit_start: u64,
        lease_word: ExecutionWord,
        generation: u64,
    ) -> Result<ExecutionWord, YoungAllocError> {
        // A BinRef is a private support word, never an ordinary BEAM root.
        // Qualify its exact seat and incarnation at this internal seam.
        let DecodedExecutionWord::External(reference) = lease_word
            .decode()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
        else {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant.into());
        };
        let slot = reference
            .owner_slot()
            .checked_sub(1)
            .and_then(|index| self.core().cold.get(index as usize))
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        if reference.kind() != ExternalKind::Boxed
            || reference.word_offset() != 0
            || slot.generation.get() != generation
            || slot.record.kind() != DescriptorRecordKind::ResidentBinaryLease
        {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant.into());
        }
        let kind = if bit_len.is_multiple_of(8) {
            ObjectKind::Binary
        } else {
            ObjectKind::BitBinary
        };
        let header = ObjectStorageWord::header(kind, 5)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (start, word) = self.reserve(6, DirectStartShape::Boxed)?;
        self.core_mut().young.words[start..start + 6].copy_from_slice(&[
            header,
            ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED),
            ObjectStorageWord::from_raw(bit_len),
            ObjectStorageWord::from_raw(bit_start),
            ObjectStorageWord::execution(lease_word),
            ObjectStorageWord::from_raw(generation),
        ]);
        self.account(ERL_SUB_BITS_WORDS)?;
        self.incomplete -= 1;
        Ok(word)
    }

    // Coordinates remain inside this exclusive transaction. Writable and literal
    // backing keep their existing pin/admission path.
    fn binary_match_window(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<CursorBinaryMatchWindow>, YoungAllocError> {
        self.qualify(&[word])?;
        self.with_source(|source| {
            let malformed =
                || YoungAllocError::from(RegionSetTermBuildRejection::OwnerStorageInvariant);
            let (binary, cursor) = match word.decode().map_err(|_| malformed())? {
                DecodedExecutionWord::Direct(_) => (word, None),
                DecodedExecutionWord::External(reference) => {
                    let index = reference.owner_slot() as usize - 1;
                    let (_, plan, _) = source.record_pointer(index).map_err(|_| malformed())?;
                    if plan.kind != DescriptorRecordKind::ResidentMatchContext {
                        return Ok(None);
                    }
                    let context = source
                        .project_match_context(index)
                        .map_err(|_| malformed())?;
                    if !matches!(context.source.decode(), Ok(DecodedExecutionWord::Direct(_))) {
                        return Ok(None);
                    }
                    (
                        context.source,
                        Some((context.bit_position.get(), context.bit_end)),
                    )
                }
                _ => return Ok(None),
            };
            let DecodedExecutionWord::Direct(reference) =
                binary.decode().map_err(|_| malformed())?
            else {
                return Ok(None);
            };
            let (space, start, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| malformed())?;
            if kind != DirectKind::Boxed {
                return Ok(None);
            }
            let ObjectStorageControl::Header(header) = source
                .word(space, start)
                .map_err(|_| malformed())?
                .decode_control()
                .map_err(|_| malformed())?
            else {
                return Err(malformed());
            };
            if !matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) {
                return Ok(None);
            }
            let window = source
                .validate_binary_window(space, start, header)
                .map_err(|_| malformed())?;
            if window.active_writable_epoch.is_some()
                || window.lease.is_some_and(|lease| lease.writable_active)
            {
                return Ok(None);
            }
            if let Some(lease) = window.lease {
                let (_, _, record) = source
                    .record_pointer(lease.slot_index)
                    .map_err(|_| malformed())?;
                if record.binary_lease().purpose() != BinaryLeasePurpose::Ordinary {
                    return Ok(None);
                }
            }
            let (position, end) = cursor.unwrap_or((0, window.bit_len));
            if end > window.bit_len || position > end {
                return Err(malformed());
            }
            Ok(Some(CursorBinaryMatchWindow {
                binary,
                space,
                start,
                window,
                position,
                end,
            }))
        })?
    }

    /// Construct a fitting context over an immutable direct binary.
    /// Unsupported backing leaves the original match-start authority in charge.
    /// # Errors
    /// Rejects malformed source storage or insufficient cold capacity.
    pub fn try_alloc_binary_match_context(
        &mut self,
        source: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, YoungAllocError> {
        let Some(CursorBinaryMatchWindow {
            binary,
            position,
            end,
            ..
        }) = self.binary_match_window(source)?
        else {
            return Ok(None);
        };
        let context = ResidentMatchContextDescriptor::new(binary, position, end)
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        self.alloc_cold_with(ERL_SUB_BITS_WORDS, B5BinaryVHeapScan::default(), || {
            ColdRecord::MatchContext(context)
        })
        .map(Some)
    }

    /// Extract the remaining bits without changing the original match cursor.
    /// Small tails copy into the common inline writer; larger tails reuse the
    /// exact immutable lease and generation under this exclusive transaction.
    /// # Errors
    /// Rejects malformed source storage or insufficient direct capacity.
    pub fn try_alloc_binary_match_tail(
        &mut self,
        context: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, YoungAllocError> {
        self.alloc_binary_match_tail_at(context, None)
    }

    /// Extract a tail prepared at a later position in the current context.
    /// This does not publish that position; the caller commits the original
    /// cursor only after its complete output cohort succeeds.
    /// # Errors
    /// Rejects a position before the current cursor, malformed storage or capacity.
    pub fn try_alloc_binary_match_tail_from_position(
        &mut self,
        context: ExecutionWord,
        position: u64,
    ) -> Result<Option<ExecutionWord>, YoungAllocError> {
        self.alloc_binary_match_tail_at(context, Some(position))
    }

    fn alloc_binary_match_tail_at(
        &mut self,
        context: ExecutionWord,
        prepared_position: Option<u64>,
    ) -> Result<Option<ExecutionWord>, YoungAllocError> {
        let Some(CursorBinaryMatchWindow {
            space,
            start,
            window,
            position,
            end,
            ..
        }) = self.binary_match_window(context)?
        else {
            return Ok(None);
        };
        let next_position = prepared_position.unwrap_or(position);
        if next_position < position || next_position > end {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        self.alloc_binary_match_window(space, start, window, next_position, end - next_position)
            .map(Some)
    }

    // The unchanged owner has already qualified the backing and range.
    pub(super) fn alloc_binary_match_window(
        &mut self,
        space: DirectSpace,
        start: usize,
        window: ValidatedBinaryWindow,
        position: u64,
        bits: u64,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if bits <= BINARY_INLINE_BITS_LIMIT {
            let mut bytes = [0u8; 64];
            self.with_source(|source| -> Result<(), YoungAllocError> {
                if let Some(lease) = window.lease {
                    let (_, _, record) = source
                        .record_pointer(lease.slot_index)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    let absolute = window
                        .bit_start
                        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?
                        .checked_add(position)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    copy_bits(
                        &mut bytes,
                        0,
                        record.binary_lease().owner().accessible_bytes(),
                        absolute,
                        bits,
                    );
                } else {
                    let mut original = [0u8; 64];
                    for index in 0..window.bit_len.div_ceil(64) as usize {
                        original[index * 8..index * 8 + 8].copy_from_slice(
                            &source
                                .word(space, start + 3 + index)
                                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                                .raw()
                                .to_be_bytes(),
                        );
                    }
                    copy_bits(&mut bytes, 0, &original, position, bits);
                }
                Ok(())
            })??;
            let kind = if bits.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            };
            return self.alloc_inline_binary_words(kind, bits, ERL_SUB_BITS_WORDS, |index| {
                u64::from_be_bytes(
                    bytes[index * 8..index * 8 + 8]
                        .try_into()
                        .expect("fixed inline word"),
                )
            });
        }
        let (Some(lease), Some(base)) = (window.lease, window.bit_start) else {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant.into());
        };
        let lease_word = ExecutionWord::external(
            ExternalKind::Boxed,
            u32::try_from(lease.slot_index + 1)
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
            0,
        )
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        self.alloc_leased_binary_window(
            bits,
            base.checked_add(position)
                .ok_or(RegionSetTermBuildRejection::Capacity)?,
            lease_word,
            lease.slot_generation.get(),
        )
    }

    /// Build a byte-aligned subbinary under its original qualified backing.
    ///
    /// # Errors
    /// Rejects invalid slices, unsupported writable/literal backing or capacity.
    pub fn alloc_sub_binary(
        &mut self,
        subject_word: ExecutionWord,
        byte_start: usize,
        byte_len: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        enum PreparedPart {
            Inline {
                bytes: [u8; 64],
                byte_len: usize,
            },
            Leased {
                bit_len: u64,
                absolute_bit_start: u64,
                lease_word: ExecutionWord,
                slot_generation: u64,
            },
        }

        let Some(byte_end) = byte_start.checked_add(byte_len) else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        };
        let prepared = {
            let source = LiveB5Source::from_qualified_core(self.core());
            match subject_word
                .decode()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
            {
                DecodedExecutionWord::Direct(reference)
                    if reference.kind() == DirectKind::Boxed =>
                {
                    let (space, start, kind) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    if kind != DirectKind::Boxed {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    let ObjectStorageControl::Header(header) = source
                        .word(space, start)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                        .decode_control()
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant.into());
                    };
                    if header.kind() != ObjectKind::Binary {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    let window = source
                        .validate_binary_window(space, start, header)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    if window.active_writable_epoch.is_some() || !window.bit_len.is_multiple_of(8) {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    let total_bytes = usize::try_from(window.bit_len / 8)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    if byte_end > total_bytes {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    if byte_len <= 64 {
                        let mut bytes = [0_u8; 64];
                        if let Some(lease) = window.lease {
                            let Some(bit_start) = window.bit_start else {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                            };
                            if !bit_start.is_multiple_of(8) {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                            }
                            let (_, _, record) = source
                                .record_pointer(lease.slot_index)
                                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                            if record.binary_lease().writable_epoch() != 0 {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                            }
                            let backing = record.binary_lease().owner().accessible_bytes();
                            let base = usize::try_from(bit_start / 8)
                                .ok()
                                .and_then(|b| b.checked_add(byte_start))
                                .ok_or(RegionSetTermBuildRejection::Capacity)?;
                            let slice = backing
                                .get(base..base + byte_len)
                                .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                            bytes[..byte_len].copy_from_slice(slice);
                        } else {
                            let mut all = [0_u8; 64];
                            let src_words = total_bytes.div_ceil(8);
                            for w in 0..src_words {
                                let raw = source
                                    .word(space, start + 3 + w)
                                    .map_err(|_| {
                                        RegionSetTermBuildRejection::OwnerStorageInvariant
                                    })?
                                    .raw()
                                    .to_be_bytes();
                                let dst_off = w * 8;
                                let copy_n = (total_bytes - dst_off).min(8);
                                all[dst_off..dst_off + copy_n].copy_from_slice(&raw[..copy_n]);
                            }
                            bytes[..byte_len].copy_from_slice(&all[byte_start..byte_end]);
                        }
                        PreparedPart::Inline { bytes, byte_len }
                    } else {
                        let (Some(lease), Some(window_bit_start)) =
                            (window.lease, window.bit_start)
                        else {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                        };
                        let (_, _, record) = source
                            .record_pointer(lease.slot_index)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        if record.binary_lease().writable_epoch() != 0 {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                        }
                        let bit_offset = (byte_start as u64)
                            .checked_mul(8)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let absolute_bit_start = window_bit_start
                            .checked_add(bit_offset)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let bit_len = (byte_len as u64)
                            .checked_mul(8)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let one_based_slot = u32::try_from(lease.slot_index)
                            .ok()
                            .and_then(|s| s.checked_add(1))
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let lease_word =
                            ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0)
                                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        PreparedPart::Leased {
                            bit_len,
                            absolute_bit_start,
                            lease_word,
                            slot_generation: lease.slot_generation.get(),
                        }
                    }
                }
                DecodedExecutionWord::External(reference)
                    if reference.kind() == ExternalKind::Boxed && byte_len <= 64 =>
                {
                    let Some(view) = term_ref::literal_area_object_view(
                        self.owner,
                        &source,
                        reference,
                        ExternalKind::Boxed,
                    )
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    else {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    };
                    if view.shape() != FragmentObjectShape::Binary {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    let binary = view
                        .area()
                        .joined_binary_semantic_view(view.root())
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    if binary.kind() != ObjectKind::Binary || !binary.bit_len().is_multiple_of(8) {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    let total_bytes = usize::try_from(binary.bit_len() / 8)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    if byte_end > total_bytes {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    let mut bytes = [0_u8; 64];
                    let mut copied = 0_usize;
                    while copied < byte_len {
                        let bit_start = ((byte_start + copied) as u64) * 8;
                        let (chunk, _) = binary
                            .chunk_bits(bit_start)
                            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        let raw = chunk.to_be_bytes();
                        let copy_n = (byte_len - copied).min(8);
                        bytes[copied..copied + copy_n].copy_from_slice(&raw[..copy_n]);
                        copied += copy_n;
                    }
                    PreparedPart::Inline { bytes, byte_len }
                }
                _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into()),
            }
        };

        match prepared {
            PreparedPart::Inline { bytes, byte_len } => {
                self.alloc_inline_binary(&bytes[..byte_len], ERL_SUB_BITS_WORDS)
            }
            PreparedPart::Leased {
                bit_len,
                absolute_bit_start,
                lease_word,
                slot_generation,
            } => self.alloc_leased_binary_window(
                bit_len,
                absolute_bit_start,
                lease_word,
                slot_generation,
            ),
        }
    }

    /// Inspect pending scalar accounting before admitting final publication.
    #[must_use]
    pub fn allocation_report(&self) -> YoungCursorCommit {
        YoungCursorCommit {
            allocation_words: self.allocation_words,
            physical_words: self.physical_words,
            young_binary_words_added: self.binary_credit.young_words,
            old_binary_words_added: self.binary_credit.old_words,
        }
    }

    pub(super) fn direct_words_written(&self) -> usize {
        self.core().descriptor.young_len - self.initial.young_len
    }

    /// Publish the complete suffix and return committed semantic allocation.
    ///
    /// # Errors
    /// Rejects an incomplete construction, including a caught fill failure.
    #[inline]
    pub fn commit(mut self) -> Result<YoungCursorCommit, YoungAllocError> {
        self.commit_in_place()
    }

    // Only consuming commit and the segment's scoped callback finalize the
    // writer. Both drop it immediately afterward, without exposing reuse.
    pub(super) fn commit_in_place(&mut self) -> Result<YoungCursorCommit, YoungAllocError> {
        if self.incomplete != 0 || self.compound_incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let stock = self.stock;
        self.core_mut().add_heap_word_stock(stock);
        self.committed = true;
        Ok(self.allocation_report())
    }
}

impl Drop for YoungCursor<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let initial = self.initial;
        let initial_young_cold_len = self.initial_young_cold_len;
        let core = self.core_mut();
        core.young.words[initial.young_len..core.descriptor.young_len]
            .fill(ObjectStorageWord::uninitialized());
        core.young
            .fill_starts(
                initial.young_len,
                core.descriptor.young_len,
                DirectStartMetadata::heap(DirectStartShape::Vacant),
            )
            .expect("rollback retains the admitted packed starts");
        core.descriptor = initial;
        core.rollback_young_cold(initial.cold_len, initial_young_cold_len);
    }
}
