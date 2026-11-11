//! Decoded map children fill their final leaves before routing is known.

use super::*;
use crate::execution_word::otp_internal_hash::otp_internal_hash_source;
use crate::execution_word::persistent_map_store::{
    ExactMapKeySemanticSource, PersistentMapRejection,
};

fn semantic_rejection(error: PersistentMapRejection) -> YoungAllocError {
    match error {
        PersistentMapRejection::Storage { .. } => RegionSetTermBuildRejection::Allocation,
        PersistentMapRejection::SemanticWorkspaceLimit { .. }
        | PersistentMapRejection::CounterOverflow => RegionSetTermBuildRejection::Capacity,
        _ => RegionSetTermBuildRejection::OwnerStorageInvariant,
    }
    .into()
}

fn projection_rejection(error: RegionSetTermProjectionRejection) -> YoungAllocError {
    match error {
        RegionSetTermProjectionRejection::Allocation => RegionSetTermBuildRejection::Allocation,
        _ => RegionSetTermBuildRejection::OwnerStorageInvariant,
    }
    .into()
}

impl YoungCursor<'_> {
    pub(super) fn begin_decoded_map_leaves(
        &mut self,
        pairs: usize,
    ) -> Result<CopyDestination, YoungAllocError> {
        let words = pairs
            .checked_mul(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let (first, _) = self.reserve(words, DirectStartShape::Cons)?;
        let placement = self.placement;
        for pair in 0..pairs {
            let index = first + pair * 2;
            self.core_mut()
                .young
                .set_start(
                    index,
                    DirectStartMetadata::private_map_allocation(DirectStartShape::Cons, placement),
                )
                .map_err(invalid)?;
            self.core_mut().young.words[index] = ObjectStorageWord::execution(ExecutionWord::nil());
            self.core_mut().young.words[index + 1] =
                ObjectStorageWord::execution(ExecutionWord::nil());
        }
        self.account(words)?;
        self.incomplete -= 1;
        Ok(CopyDestination::DecodedMap { first, pairs })
    }

    fn decoded_leaf_key(
        &self,
        first: usize,
        pair: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.core().young.words[first + pair * 2]
            .decode_execution()
            .map_err(invalid)
    }

    fn decoded_leaf_word(
        &self,
        first: usize,
        pair: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        ExecutionWord::direct(
            self.core()
                .young
                .pointer(first + pair * 2)
                .map_err(invalid)?,
            DirectKind::Cons,
        )
        .map_err(invalid)
    }

    fn decoded_key_hash(&self, key: ExecutionWord) -> Result<u64, YoungAllocError> {
        self.with_term_ref(key, |key| {
            if let Some((hash, _)) = key
                .try_exact_hash_bounded(64)
                .map_err(projection_rejection)?
            {
                return Ok(hash);
            }
            let source = key.semantic_source().map_err(semantic_rejection)?;
            let root = source.root_value().map_err(semantic_rejection)?;
            otp_internal_hash_source(&source, root).map_err(semantic_rejection)
        })?
    }

    fn swap_decoded_leaves(&mut self, first: usize, left: usize, right: usize) {
        self.core_mut()
            .young
            .words
            .swap(first + 2 * left, first + 2 * right);
        self.core_mut()
            .young
            .words
            .swap(first + 2 * left + 1, first + 2 * right + 1);
    }

    pub(super) fn decoded_key_order(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
    ) -> Result<core::cmp::Ordering, YoungAllocError> {
        if left == right {
            return Ok(core::cmp::Ordering::Equal);
        }
        self.owner
            .with_owner_term_ref_pair_in(
                Some(&SegmentGeometry {
                    descriptor: self.core().descriptor,
                }),
                left,
                right,
                |left, right| {
                    left.compare_map_build_key(&right)
                        .map_err(semantic_rejection)
                },
            )
            .map_err(invalid)?
    }

    pub(super) fn finish_decoded_map(
        &mut self,
        first: usize,
        pairs: usize,
        source: BuildSource<'_>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.decoded_map_branch(first, 0, pairs, 0, Some(pairs), source)
    }

    // Only routing depth recurses, bounded by the nibbles in one u64 hash.
    // Nested semantic keys already finished under the iterative event writer.
    fn decoded_map_branch(
        &mut self,
        first: usize,
        start: usize,
        count: usize,
        depth: u32,
        root_pairs: Option<usize>,
        source: BuildSource<'_>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if count == 1 && root_pairs.is_none() {
            return self.decoded_leaf_word(first, start);
        }
        if depth == 16 {
            // Full-hash collisions retain exact key order, including atom names.
            for index in start + 1..start + count {
                let mut slot = index;
                while slot > start {
                    let left = self.decoded_leaf_key(first, slot - 1)?;
                    let right = self.decoded_leaf_key(first, slot)?;
                    match self.decoded_key_order(left, right)? {
                        core::cmp::Ordering::Equal => {
                            return Err(source.borrow_mut().duplicate_map_key());
                        }
                        core::cmp::Ordering::Less => break,
                        core::cmp::Ordering::Greater => {
                            self.swap_decoded_leaves(first, slot - 1, slot);
                            slot -= 1;
                        }
                    }
                }
            }
            let destination = self.begin_copied_hamt_node(DirectMapAllocationKind::Collision {
                entry_count: count,
            })?;
            let CopyDestination::Hamt {
                word,
                first: fields,
                semantic_words,
                ..
            } = destination
            else {
                return Err(invalid(()));
            };
            for index in 0..count {
                let child = self.decoded_leaf_word(first, start + index)?;
                self.core_mut().young.words[fields + index] = ObjectStorageWord::execution(child);
            }
            self.account(semantic_words)?;
            self.incomplete -= 1;
            return Ok(word);
        }

        let nibble = |cursor: &Self, pair| -> Result<usize, YoungAllocError> {
            let key = cursor.decoded_leaf_key(first, pair)?;
            Ok(((cursor.decoded_key_hash(key)? >> (depth * 4)) & 15) as usize)
        };
        let mut counts = [0usize; 16];
        for pair in start..start + count {
            counts[nibble(self, pair)?] += 1;
        }
        let mut starts = [0usize; 16];
        let mut ends = [0usize; 16];
        let mut end = start;
        let mut bitmap = 0u16;
        for bucket in 0..16 {
            starts[bucket] = end;
            end += counts[bucket];
            ends[bucket] = end;
            if counts[bucket] != 0 {
                bitmap |= 1 << bucket;
            }
        }
        let mut next = starts;
        for bucket in 0..16 {
            while next[bucket] < ends[bucket] {
                let actual = nibble(self, next[bucket])?;
                if actual == bucket {
                    next[bucket] += 1;
                } else {
                    if next[actual] >= ends[actual] {
                        return Err(invalid(()));
                    }
                    self.swap_decoded_leaves(first, next[bucket], next[actual]);
                    next[actual] += 1;
                }
            }
        }
        let mut children = [ExecutionWord::nil(); 16];
        let mut child_count = 0;
        for bucket in 0..16 {
            if counts[bucket] != 0 {
                children[child_count] = self.decoded_map_branch(
                    first,
                    starts[bucket],
                    counts[bucket],
                    depth + 1,
                    None,
                    source,
                )?;
                child_count += 1;
            }
        }
        let kind = match root_pairs {
            Some(map_size) => DirectMapAllocationKind::HamtHead { bitmap, map_size },
            None => DirectMapAllocationKind::Bitmap { bitmap },
        };
        let destination = self.begin_copied_hamt_node(kind)?;
        let CopyDestination::Hamt {
            word,
            first: fields,
            semantic_words,
            ..
        } = destination
        else {
            return Err(invalid(()));
        };
        for (index, child) in children[..child_count].iter().copied().enumerate() {
            self.core_mut().young.words[fields + index] = ObjectStorageWord::execution(child);
        }
        self.account(semantic_words)?;
        self.incomplete -= 1;
        Ok(word)
    }
}
