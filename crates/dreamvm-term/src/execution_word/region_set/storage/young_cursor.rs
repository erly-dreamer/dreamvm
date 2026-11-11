//! Nonmoving construction under one exclusive segment loan.
//!
//! Words returned during the transaction are unpublished until commit. Neither
//! collection nor another owner mutation can occur while the cursor is alive.

use super::*;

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

/// A rollback-capable writer for the initialized vacant young suffix.
///
/// Only commit makes returned words available to resident root holders. Dropping
/// the cursor restores words, packed starts, cold seats and accounting.
#[doc(hidden)]
pub struct YoungCursor<'seg> {
    owner: &'seg mut RegionSetOwner,
    state: &'seg mut RegionSetSegmentState,
    initial: CanonicalDescriptor,
    initial_young_cold_len: usize,
    young_limit: usize,
    placement: HeapObjectPlacement,
    stock: RegionSetHeapWordObservation,
    allocation_words: usize,
    committed: bool,
    incomplete: bool,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

impl<'seg> YoungCursor<'seg> {
    pub(super) fn open(
        owner: &'seg mut RegionSetOwner,
        state: &'seg mut RegionSetSegmentState,
        geometry: SegmentGeometry,
        placement: HeapObjectPlacement,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let core = owner
            .core
            .as_ref()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        if core.descriptor != geometry.descriptor {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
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
            state,
            initial,
            initial_young_cold_len,
            young_limit,
            placement,
            stock: RegionSetHeapWordObservation::default(),
            allocation_words: 0,
            committed: false,
            incomplete: false,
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

    fn qualify(&self, words: &[ExecutionWord]) -> Result<(), YoungAllocError> {
        self.owner.qualify_holders_in(
            &SegmentGeometry {
                descriptor: self.core().descriptor,
            },
            words,
        )?;
        Ok(())
    }

    fn reserve(
        &mut self,
        words: usize,
        shape: DirectStartShape,
    ) -> Result<(usize, ExecutionWord), YoungAllocError> {
        if self.incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let start = self.core().descriptor.young_len;
        let end = start
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > self.young_limit {
            return Err(YoungAllocError::OutOfSpace {
                needed_words: end - self.initial.young_len,
            });
        }
        self.incomplete = true;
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
        for index in start..end {
            core.young
                .set_start(
                    index,
                    DirectStartMetadata::allocated(
                        if index == start {
                            shape
                        } else {
                            DirectStartShape::Interior
                        },
                        placement,
                    ),
                )
                .expect("the cursor writes only its admitted suffix");
        }
        Ok((start, word))
    }

    fn account(&mut self, words: usize) -> Result<(), YoungAllocError> {
        self.stock
            .include_cold(HeapObjectAge::Fresh, self.placement, words)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.allocation_words = self
            .allocation_words
            .checked_add(words)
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
            .with_owner_term_ref_in(
                Some(&SegmentGeometry {
                    descriptor: self.core().descriptor,
                }),
                word,
                read,
            )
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
        self.with_term_ref(word, |term| term.cons_words())?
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
        self.incomplete = false;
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
        self.alloc_tuple_with(fields.len(), |_, index| Ok(fields[index]))
    }

    /// Fill tuple fields in order under the original exclusive owner loan.
    ///
    /// # Errors
    /// A fill rejection or capacity miss rolls back when the cursor is dropped.
    pub fn alloc_tuple_with(
        &mut self,
        arity: usize,
        mut fill: impl FnMut(&Self, usize) -> Result<ExecutionWord, YoungAllocError>,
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
        self.incomplete = false;
        Ok(word)
    }

    /// Append a finite float using the current typed cold representation.
    ///
    /// # Errors
    /// Rejects non-finite values or insufficient cold capacity.
    pub fn alloc_float(&mut self, value: f64) -> Result<ExecutionWord, YoungAllocError> {
        let value = ResidentFloatDescriptor::new(value)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.alloc_cold_record(ColdRecord::Float(value))
    }

    pub(super) fn alloc_cold_record(
        &mut self,
        record: ColdRecord,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let words = record
            .ordinary_heap_words()
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        if self.core().descriptor.young_len > self.young_limit {
            return Err(YoungAllocError::OutOfSpace {
                needed_words: words,
            });
        }
        let index = if let Some(&index) = self.core().free_cold_slots.last() {
            index as usize
        } else {
            let core = self.core();
            if core.cold.len() == core.descriptor.cold_capacity {
                return Err(YoungAllocError::OutOfSpace {
                    needed_words: words,
                });
            }
            core.cold.len()
        };
        let one_based =
            u32::try_from(index + 1).map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let word = ExecutionWord::external(ExternalKind::Boxed, one_based, 0)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let placement = self.placement;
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
        self.account(words)?;
        Ok(word)
    }

    /// Publish the complete suffix and return committed semantic allocation.
    #[must_use]
    pub fn commit(mut self) -> Result<usize, YoungAllocError> {
        if self.incomplete {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let stock = self.stock;
        self.core_mut().add_heap_word_stock(stock);
        if let Some(Some(geometry)) = self.state.geometry.get_mut() {
            geometry.descriptor = self
                .owner
                .core
                .as_ref()
                .expect("the cursor retains its core")
                .descriptor;
        }
        self.committed = true;
        Ok(self.allocation_words)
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
        for index in initial.young_len..core.descriptor.young_len {
            core.young
                .set_start(index, DirectStartMetadata::heap(DirectStartShape::Vacant))
                .expect("rollback retains the admitted packed starts");
        }
        core.descriptor = initial;
        core.rollback_young_cold(initial.cold_len, initial_young_cold_len);
    }
}
