//! Sole bucket-root owner for a resident process dictionary.

#![forbid(unsafe_code)]

use super::*;

/// The process dictionary's actual bucket array and live entry cardinality.
///
/// The array is absent until the first insertion or native startup metadata
/// install. An `erase/1` of the last entry retains its allocated bucket array;
/// `erase/0` resets it. Its length is the linear-hash `usedSlots` extent charged
/// by the process scan, without a second history counter.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct ResidentProcessDictionary {
    buckets: Vec<ExecutionWord>,
    entries: usize,
}

/// Failure while reading the dictionary's private tuple and collision cells.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentProcessDictionaryReadError<E> {
    /// A bucket was not a private dictionary tuple or proper collision list.
    Malformed,
    /// The caller rejected an otherwise valid entry.
    Visit(E),
}

/// One checked lexical entry in the dictionary's private bucket chain.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ResidentProcessDictionaryEntry {
    /// Presentation ordinal for this read only.
    pub ordinal: usize,
    /// Position inside this one bucket's private chain.
    pub position: usize,
    /// Actual bucket containing this tuple.
    pub bucket: usize,
    /// Private collision cell, absent when the bucket directly holds a tuple.
    pub cell: Option<ExecutionWord>,
    /// Proper collision suffix after this cell, absent for a direct tuple.
    pub tail: Option<ExecutionWord>,
    /// Private key/value tuple.
    pub tuple: ExecutionWord,
    /// Checked key field.
    pub key: ExecutionWord,
    /// Checked value field.
    pub value: ExecutionWord,
}

/// Refusal while preparing or publishing a dictionary bucket-root candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentProcessDictionaryCandidateRejection {
    /// Host scratch allocation failed before the heap build.
    Allocation,
    /// The requested bucket extent or output coordinate was invalid.
    Shape,
    /// The original dictionary changed before this candidate published.
    Stale,
    /// A selected heap output was never supplied.
    MissingOutput,
}

/// Reserved changed roots and any bucket growth for one term-build cohort.
///
/// The dictionary remains the sole bucket array throughout a moving build.
/// Changed roots arrive as ordered outputs of that same transaction. Any
/// required host capacity is reserved before the build begins.
#[doc(hidden)]
#[must_use = "a dictionary candidate must publish or retire"]
pub struct ResidentProcessDictionaryCandidate {
    original_slots: usize,
    original_entries: usize,
    next_slots: usize,
    next_entries: usize,
    nil: ExecutionWord,
    changes: Vec<(usize, Option<ExecutionWord>)>,
}

impl ResidentProcessDictionary {
    /// Pinned OTP dictionary's maximum linear-hash extent.
    pub const MAX_USED_SLOTS: usize = 1_342_177_280;

    /// Number of live key/value tuples.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries
    }

    /// Whether no live key/value tuple is retained.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries == 0
    }

    /// Actual linear-hash bucket extent, including empty history slots.
    #[must_use]
    pub fn used_slots(&self) -> usize {
        self.buckets.len()
    }

    /// Copy one current bucket root for an owner-qualified pin or probe.
    #[must_use]
    pub fn bucket_root(&self, index: usize) -> Option<ExecutionWord> {
        self.buckets.get(index).copied()
    }

    /// Map one stable semantic key hash into the current linear-hash extent.
    #[must_use]
    pub fn bucket_index(&self, hash: u64) -> Option<usize> {
        Self::index_for_slots(self.buckets.len(), hash)
    }

    /// Map a key hash into any valid future extent of this owner.
    #[must_use]
    pub fn index_for_slots(slots: usize, hash: u64) -> Option<usize> {
        if !(8..=Self::MAX_USED_SLOTS).contains(&slots) {
            return None;
        }
        let base = 1usize << (usize::BITS - 1 - slots.leading_zeros());
        let high_mask = base.checked_mul(2)?.checked_sub(1)?;
        let high = (hash as usize) & high_mask;
        Some(if high < slots {
            high
        } else {
            (hash as usize) & (base - 1)
        })
    }

    /// Reserve capacity for growth and the changed output seats. Refusal may
    /// leave extra unused Vec capacity, but no bucket root or count changes.
    ///
    /// # Errors
    ///
    /// Returns `Shape` for an invalid extent, entry count, or changed-bucket
    /// list. Returns `Allocation` if reserving candidate or bucket storage
    /// fails.
    pub fn prepare_candidate(
        &mut self,
        nil: ExecutionWord,
        next_slots: usize,
        next_entries: usize,
        changed_buckets: &[usize],
    ) -> Result<ResidentProcessDictionaryCandidate, ResidentProcessDictionaryCandidateRejection>
    {
        use ResidentProcessDictionaryCandidateRejection as Rejection;
        if next_slots == 0 && next_entries != 0
            || next_slots != 0 && next_slots < 8
            || next_slots > Self::MAX_USED_SLOTS
            || next_entries > usize::MAX / 2
        {
            return Err(Rejection::Shape);
        }
        let mut changes = Vec::new();
        changes
            .try_reserve_exact(changed_buckets.len())
            .map_err(|_| Rejection::Allocation)?;
        for &index in changed_buckets {
            if index >= next_slots || changes.iter().any(|(other, _)| *other == index) {
                return Err(Rejection::Shape);
            }
            changes.push((index, None));
        }
        if next_slots > self.buckets.len() {
            self.buckets
                .try_reserve_exact(next_slots - self.buckets.len())
                .map_err(|_| Rejection::Allocation)?;
        }
        Ok(ResidentProcessDictionaryCandidate {
            original_slots: self.buckets.len(),
            original_entries: self.entries,
            next_slots,
            next_entries,
            nil,
            changes,
        })
    }

    /// Visit only the actual bucket roots under the original heap's exclusive
    /// root-inventory loan. Tuple fields and collision cells remain ordinary
    /// heap children and are traversed by RegionSet collection.
    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ExecutionWord),
    ) {
        for root in self.buckets.iter_mut() {
            visit(root);
        }
    }

    /// Visit each private key/value tuple under its original owner.
    ///
    /// The callback receives borrowed-value words solely inside this checked
    /// source loan. The running entry ordinal is a presentation coordinate,
    /// never a stable bucket or mutation coordinate.
    ///
    /// # Errors
    ///
    /// Returns `Malformed` if the owner, a bucket chain, a tuple, or the
    /// recorded entry count is invalid. Returns `Visit` with the callback's
    /// error if it refuses an entry.
    pub fn try_visit_pairs<E>(
        &self,
        owner: &RegionSetOwner,
        mut visit: impl FnMut(usize, ExecutionWord, ExecutionWord) -> Result<(), E>,
    ) -> Result<(), ResidentProcessDictionaryReadError<E>> {
        self.try_visit_entries(owner, |entry| visit(entry.ordinal, entry.key, entry.value))
    }

    /// Visit the actual bucket and private cell coordinates of each entry.
    /// These words must be pinned before any operation that may move the heap.
    ///
    /// # Errors
    ///
    /// Returns `Malformed` if the owner, a bucket chain, a tuple, or the
    /// recorded entry count is invalid. Returns `Visit` with the callback's
    /// error if it refuses an entry.
    pub fn try_visit_entries<E>(
        &self,
        owner: &RegionSetOwner,
        mut visit: impl FnMut(ResidentProcessDictionaryEntry) -> Result<(), E>,
    ) -> Result<(), ResidentProcessDictionaryReadError<E>> {
        let source = LiveB5Source::open_region_set_detach(owner)
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
        let mut seen = 0usize;
        for (bucket_index, &bucket) in self.buckets.iter().enumerate() {
            seen = self.visit_bucket_in_source(
                owner,
                &source,
                bucket_index,
                bucket,
                seen,
                &mut visit,
            )?;
        }
        if seen != self.entries {
            return Err(ResidentProcessDictionaryReadError::Malformed);
        }
        Ok(())
    }

    /// Visit only the selected hash bucket. Point operations use this bounded
    /// chain instead of allocating an all-entry presentation snapshot.
    ///
    /// # Errors
    ///
    /// Returns `Malformed` if the bucket is outside the current extent or its
    /// owner, chain, or tuple storage is invalid. Returns `Visit` with the
    /// callback's error if it refuses an entry.
    pub fn try_visit_bucket_entries<E>(
        &self,
        owner: &RegionSetOwner,
        bucket: usize,
        mut visit: impl FnMut(ResidentProcessDictionaryEntry) -> Result<(), E>,
    ) -> Result<(), ResidentProcessDictionaryReadError<E>> {
        let root = *self
            .buckets
            .get(bucket)
            .ok_or(ResidentProcessDictionaryReadError::Malformed)?;
        let source = LiveB5Source::open_region_set_detach(owner)
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
        self.visit_bucket_in_source(owner, &source, bucket, root, 0, &mut visit)?;
        Ok(())
    }

    /// Look up one qualified immediate key (`Small`, `Atom`, `Nil`, or `LocalPid`)
    /// directly inside an open [`RegionSetSegment`] without heap allocations.
    ///
    /// # Errors
    ///
    /// Returns `Malformed` if key hashing or bucket storage validation fails.
    #[doc(hidden)]
    #[inline]
    pub fn lookup_immediate_in_segment(
        &self,
        segment: &RegionSetSegment<'_>,
        key: ExecutionWord,
        undefined_word: ExecutionWord,
    ) -> Result<ExecutionWord, ResidentProcessDictionaryReadError<core::convert::Infallible>> {
        if self.used_slots() == 0 {
            return Ok(undefined_word);
        }
        let owner = segment.owner();
        let hash = owner.process_dictionary_key_hash(key)?;
        let Some(bucket) = self.bucket_index(hash) else {
            return Ok(undefined_word);
        };
        let root = *self
            .buckets
            .get(bucket)
            .ok_or(ResidentProcessDictionaryReadError::Malformed)?;
        if root == owner.nil_word() {
            return Ok(undefined_word);
        }
        let source = LiveB5Source::open_detach_in(owner, segment.qualified_core())
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
        let mut found = None;
        self.visit_bucket_in_source(owner, &source, bucket, root, 0, &mut |entry| {
            if found.is_none() && entry.key == key {
                found = Some(entry.value);
            }
            Ok(())
        })?;
        Ok(found.unwrap_or(undefined_word))
    }

    fn visit_bucket_in_source<E>(
        &self,
        owner: &RegionSetOwner,
        source: &LiveB5Source<'_>,
        bucket: usize,
        root: ExecutionWord,
        base: usize,
        visit: &mut impl FnMut(ResidentProcessDictionaryEntry) -> Result<(), E>,
    ) -> Result<usize, ResidentProcessDictionaryReadError<E>> {
        let mut cursor = root;
        let mut position = 0usize;
        let mut in_list = false;
        loop {
            let cell = cursor;
            let mut head = owner.nil_word();
            let (tuple, collision_cell, tail) = match owner
                .project_owner_list_cell_into(&mut cursor, &mut head)
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
            {
                RegionSetResidentListCell::Nil => break,
                RegionSetResidentListCell::Cons => {
                    in_list = true;
                    (head, Some(cell), Some(cursor))
                }
                RegionSetResidentListCell::Improper if !in_list => (cursor, None, None),
                RegionSetResidentListCell::Improper => {
                    return Err(ResidentProcessDictionaryReadError::Malformed);
                }
            };
            let (key, value) = Self::tuple_fields(owner, source, tuple)?;
            visit(ResidentProcessDictionaryEntry {
                ordinal: base
                    .checked_add(position)
                    .ok_or(ResidentProcessDictionaryReadError::Malformed)?,
                position,
                bucket,
                cell: collision_cell,
                tail,
                tuple,
                key,
                value,
            })
            .map_err(ResidentProcessDictionaryReadError::Visit)?;
            position = position
                .checked_add(1)
                .filter(|count| *count <= self.entries)
                .ok_or(ResidentProcessDictionaryReadError::Malformed)?;
            if collision_cell.is_none() {
                break;
            }
        }
        base.checked_add(position)
            .ok_or(ResidentProcessDictionaryReadError::Malformed)
    }

    fn tuple_fields<E>(
        owner: &RegionSetOwner,
        source: &LiveB5Source<'_>,
        word: ExecutionWord,
    ) -> Result<(ExecutionWord, ExecutionWord), ResidentProcessDictionaryReadError<E>> {
        let DecodedExecutionWord::Direct(reference) = word
            .decode()
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
        else {
            return Err(ResidentProcessDictionaryReadError::Malformed);
        };
        let (space, start, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
        if kind != DirectKind::Boxed {
            return Err(ResidentProcessDictionaryReadError::Malformed);
        }
        let ObjectStorageControl::Header(header) = source
            .word(space, start)
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
            .decode_control()
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
        else {
            return Err(ResidentProcessDictionaryReadError::Malformed);
        };
        if header.kind() != ObjectKind::Tuple || header.payload_words() != 2 {
            return Err(ResidentProcessDictionaryReadError::Malformed);
        }
        let mut key = owner.nil_word();
        let mut value = owner.nil_word();
        if !owner
            .project_owner_tuple_element_into(word, 0, &mut key)
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
            || !owner
                .project_owner_tuple_element_into(word, 1, &mut value)
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
        {
            return Err(ResidentProcessDictionaryReadError::Malformed);
        }
        Ok((key, value))
    }
}

impl ResidentProcessDictionaryCandidate {
    /// Number of changed buckets supplied by the ordered build cohort.
    #[must_use]
    pub fn changed_bucket_count(&self) -> usize {
        self.changes.len()
    }

    /// Fill one reserved changed-bucket seat after its term-build output has
    /// been published into a local word. No allocation occurs here.
    ///
    /// # Errors
    ///
    /// Returns `Shape` if `ordinal` is not a reserved seat or that seat was
    /// already filled.
    pub fn publish_changed_root(
        &mut self,
        ordinal: usize,
        root: ExecutionWord,
    ) -> Result<(), ResidentProcessDictionaryCandidateRejection> {
        let (_, slot) = self
            .changes
            .get_mut(ordinal)
            .ok_or(ResidentProcessDictionaryCandidateRejection::Shape)?;
        if slot.replace(root).is_some() {
            return Err(ResidentProcessDictionaryCandidateRejection::Shape);
        }
        Ok(())
    }

    /// Validate every commit precondition before an enclosing private cell
    /// edit begins. A moving build has already rewritten live bucket roots.
    ///
    /// # Errors
    ///
    /// Returns `Stale` if the dictionary's extent, entry count, or reserved
    /// capacity changed. Returns `MissingOutput` if a changed root is absent.
    pub fn ready_for(
        &self,
        dictionary: &ResidentProcessDictionary,
    ) -> Result<(), ResidentProcessDictionaryCandidateRejection> {
        use ResidentProcessDictionaryCandidateRejection as Rejection;
        if dictionary.buckets.len() != self.original_slots
            || dictionary.entries != self.original_entries
            || self.next_slots > dictionary.buckets.capacity()
        {
            return Err(Rejection::Stale);
        }
        if self.changes.iter().any(|(_, value)| value.is_none()) {
            return Err(Rejection::MissingOutput);
        }
        Ok(())
    }

    /// Publish changed roots after the moving build has rewritten the live
    /// unchanged roots. This consumes the candidate without allocating.
    ///
    /// # Errors
    ///
    /// Returns `Stale` if the dictionary's extent, entry count, or reserved
    /// capacity changed. Returns `MissingOutput` if any changed root has not
    /// been supplied.
    ///
    /// # Panics
    ///
    /// Panics only if a changed root becomes absent after readiness validation,
    /// which violates the candidate's internal invariant.
    pub fn commit(
        self,
        dictionary: &mut ResidentProcessDictionary,
    ) -> Result<(), ResidentProcessDictionaryCandidateRejection> {
        self.ready_for(dictionary)?;
        if self.next_slots == 0 {
            dictionary.buckets = Vec::new();
        } else if self.next_slots > dictionary.buckets.len() {
            dictionary.buckets.resize(self.next_slots, self.nil);
        } else {
            dictionary.buckets.truncate(self.next_slots);
        }
        for (index, value) in self.changes {
            dictionary.buckets[index] = value.expect("all candidate outputs were checked");
        }
        dictionary.entries = self.next_entries;
        Ok(())
    }
}

impl RegionSetOwner {
    /// Hash a dictionary key through the existing exact map-key semantic
    /// stream. Equal keys take the same route across relocation and home
    /// handoff; the bucket array owns only its current physical roots.
    ///
    /// # Errors
    ///
    /// Returns `Malformed` if the key or its source storage cannot be read by
    /// the semantic hash traversal.
    pub fn process_dictionary_key_hash(
        &self,
        key: ExecutionWord,
    ) -> Result<u64, ResidentProcessDictionaryReadError<core::convert::Infallible>> {
        let source = LiveRegionSemanticSource::new(self, key)
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
        let root = source
            .root_value()
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
        otp_internal_hash_source(&source, root)
            .map_err(|_| ResidentProcessDictionaryReadError::Malformed)
    }

    /// Replace only an immediate value in a tuple still exclusively owned by
    /// this dictionary. The tuple's key and ordinary child graph stay fixed;
    /// an Old tuple cannot gain a Young edge through this write.
    ///
    /// # Errors
    ///
    /// Returns `Malformed` if `value` is not a supported immediate, the
    /// bucket position does not name a live tuple, or the tuple storage cannot
    /// be validated.
    pub fn replace_process_dictionary_immediate(
        &mut self,
        dictionary: &mut ResidentProcessDictionary,
        bucket: usize,
        position: usize,
        value: ExecutionWord,
    ) -> Result<(), ResidentProcessDictionaryReadError<core::convert::Infallible>> {
        let immediate = matches!(
            value
                .decode()
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?,
            DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::EmptyTuple
                | DecodedExecutionWord::Nil
        );
        if !immediate {
            return Err(ResidentProcessDictionaryReadError::Malformed);
        }
        let mut tuple = None;
        dictionary.try_visit_bucket_entries(self, bucket, |entry| {
            if entry.position == position {
                tuple = Some(entry.tuple);
            }
            Ok(())
        })?;
        let tuple = tuple.ok_or(ResidentProcessDictionaryReadError::Malformed)?;
        let (space, start) = {
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
            let DecodedExecutionWord::Direct(reference) = tuple
                .decode()
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
            else {
                return Err(ResidentProcessDictionaryReadError::Malformed);
            };
            let (space, start, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
            if kind != DirectKind::Boxed {
                return Err(ResidentProcessDictionaryReadError::Malformed);
            }
            (space, start)
        };
        let core = self
            .core
            .as_deref_mut()
            .ok_or(ResidentProcessDictionaryReadError::Malformed)?;
        core.direct_mut(space).words[start + 2] = ObjectStorageWord::execution(value);
        Ok(())
    }

    /// Unlink one interior private collision cell after its replacement or
    /// erase result has been built. The predecessor already points to the
    /// target, and the successor was its older tail, so this does not create
    /// an Old-to-Young edge.
    ///
    /// # Errors
    ///
    /// Returns `Malformed` if the selected cell, predecessor, or successor is
    /// invalid, or if the unlink would create an Old-to-Young edge.
    pub fn unlink_process_dictionary_cell(
        &mut self,
        dictionary: &mut ResidentProcessDictionary,
        bucket: usize,
        position: usize,
    ) -> Result<(), ResidentProcessDictionaryReadError<core::convert::Infallible>> {
        let mut previous = None;
        let mut selected = None;
        dictionary.try_visit_bucket_entries(self, bucket, |entry| {
            if entry.position == position {
                selected = Some((previous, entry.cell, entry.tail));
            }
            previous = entry.cell;
            Ok(())
        })?;
        let (Some(predecessor), Some(target), Some(successor)) =
            selected.ok_or(ResidentProcessDictionaryReadError::Malformed)?
        else {
            return Err(ResidentProcessDictionaryReadError::Malformed);
        };
        let (space, start) = {
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
            let DecodedExecutionWord::Direct(reference) = predecessor
                .decode()
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
            else {
                return Err(ResidentProcessDictionaryReadError::Malformed);
            };
            let (space, start, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
            if kind != DirectKind::Cons {
                return Err(ResidentProcessDictionaryReadError::Malformed);
            }
            let observed = source
                .word(space, start + 1)
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
                .decode_execution()
                .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?;
            if observed != target {
                return Err(ResidentProcessDictionaryReadError::Malformed);
            }
            if space == DirectSpace::Old
                && let DecodedExecutionWord::Direct(next) = successor
                    .decode()
                    .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
                && source
                    .direct_coordinate(next, RelocationWordLocation::Root(0))
                    .map_err(|_| ResidentProcessDictionaryReadError::Malformed)?
                    .0
                    == DirectSpace::Young
            {
                return Err(ResidentProcessDictionaryReadError::Malformed);
            }
            (space, start)
        };
        let core = self
            .core
            .as_deref_mut()
            .ok_or(ResidentProcessDictionaryReadError::Malformed)?;
        core.direct_mut(space).words[start + 1] = ObjectStorageWord::execution(successor);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_hash_growth_moves_only_the_next_split_bucket() {
        for slots in 8_usize..128 {
            let base = 1usize << (usize::BITS - 1 - slots.leading_zeros());
            let split = slots - base;
            for hash in 0..2048 {
                let before = ResidentProcessDictionary::index_for_slots(slots, hash).unwrap();
                let after = ResidentProcessDictionary::index_for_slots(slots + 1, hash).unwrap();
                assert!(before < slots);
                assert!(after < slots + 1);
                if before != after {
                    assert_eq!(before, split);
                    assert_eq!(after, slots);
                }
            }
        }
    }

    #[test]
    fn empty_history_retains_slots_until_erase_all_and_stale_candidates_refuse() {
        let nil = ExecutionWord::nil();
        let mut dictionary = ResidentProcessDictionary::default();
        let initial = dictionary.prepare_candidate(nil, 8, 0, &[]).unwrap();
        initial.commit(&mut dictionary).unwrap();
        let stale = dictionary.prepare_candidate(nil, 8, 0, &[]).unwrap();
        let grown = dictionary.prepare_candidate(nil, 9, 0, &[]).unwrap();
        grown.commit(&mut dictionary).unwrap();
        assert_eq!(dictionary.used_slots(), 9);
        assert!(dictionary.is_empty());
        assert_eq!(
            stale.ready_for(&dictionary),
            Err(ResidentProcessDictionaryCandidateRejection::Stale)
        );

        let retained = dictionary.prepare_candidate(nil, 8, 0, &[]).unwrap();
        retained.commit(&mut dictionary).unwrap();
        assert_eq!(dictionary.used_slots(), 8);
        let cleared = dictionary.prepare_candidate(nil, 0, 0, &[]).unwrap();
        cleared.commit(&mut dictionary).unwrap();
        assert_eq!(dictionary.used_slots(), 0);
    }
}
