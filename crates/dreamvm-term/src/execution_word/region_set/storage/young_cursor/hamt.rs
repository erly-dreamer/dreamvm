//! Bounded key decisions followed by the shared direct point writer.

use super::super::map_allocation::{
    DirectHamtPointChange, DirectHamtPointRoute, DirectHamtPointTerminal,
};
use super::*;
use crate::execution_word::persistent_map_store::{
    ExactMapKeySemanticSource, InlineWork, semantic_values_equal_bounded,
};

struct Selection {
    count: usize,
    hash: MapKeyHash64,
    route: DirectHamtPointRoute,
    candidate: Option<usize>,
}

impl YoungCursor<'_> {
    fn bounded_key_hash(
        &self,
        key: ExecutionWord,
        work: &mut InlineWork,
    ) -> Result<MapKeyHash64, YoungAllocError> {
        let (hash, used) = self
            .with_term_ref(key, |key| {
                key.try_exact_hash_bounded(work.remaining().min(64))
            })?
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        if !work.charge(used) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        Ok(MapKeyHash64::from_raw(hash))
    }

    fn bounded_key_equal(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        work: &mut InlineWork,
    ) -> Result<bool, YoungAllocError> {
        if left == right {
            return Ok(true);
        }
        let geometry = SegmentGeometry {
            descriptor: self.core().descriptor,
        };
        self.owner
            .with_owner_term_ref_pair_in(Some(&geometry), left, right, |left, right| {
                let left = left.semantic_source()?;
                let right = right.semantic_source()?;
                semantic_values_equal_bounded(
                    &left,
                    left.root_value()?,
                    &right,
                    right.root_value()?,
                    SemanticEquality::Exact,
                    work,
                )
            })
            .map_err(RegionSetTermBuildRejection::ExistingValue)?
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm.into())
    }

    fn hamt_selection(
        &self,
        map: ExecutionWord,
        key: ExecutionWord,
        work: &mut InlineWork,
    ) -> Result<Selection, YoungAllocError> {
        let geometry = SegmentGeometry {
            descriptor: self.core().descriptor,
        };
        let (root, count) = self
            .owner
            .map_update_direct_hamt_shape_in(Some(&geometry), map)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let hash = self.bounded_key_hash(key, work)?;
        let route = {
            let source = LiveB5Source::from_geometry(self.owner, &geometry)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            map_allocation::direct_hamt_point_route_from_node(&source, root, hash)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
        };
        let mut selected = None;
        for candidate in 0..route.candidate_count() {
            if !work.charge(1) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
            }
            let stored = self.hamt_candidate_key(&route, candidate)?;
            if self.bounded_key_equal(stored, key, work)? {
                selected = Some(candidate);
                break;
            }
        }
        Ok(Selection {
            count,
            hash,
            route,
            candidate: selected,
        })
    }

    fn hamt_candidate_key(
        &self,
        route: &DirectHamtPointRoute,
        candidate: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let source = LiveB5Source::from_geometry(
            self.owner,
            &SegmentGeometry {
                descriptor: self.core().descriptor,
            },
        )
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        route
            .candidate_key(&source, candidate)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant.into())
    }

    // Collision insertion requires canonical exact key order. Immediate keys
    // are decided without a workspace; other collisions keep the existing
    // semantic comparator and complete-root fallback.
    fn immediate_key_order(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
    ) -> Option<std::cmp::Ordering> {
        fn rank(word: DecodedExecutionWord) -> Option<u8> {
            match word {
                DecodedExecutionWord::Small(_) => Some(0),
                DecodedExecutionWord::Atom(_) => Some(1),
                DecodedExecutionWord::EmptyTuple => Some(2),
                DecodedExecutionWord::Nil => Some(3),
                _ => None,
            }
        }
        let left = left.decode().ok()?;
        let right = right.decode().ok()?;
        Some(match (left, right) {
            (DecodedExecutionWord::Small(left), DecodedExecutionWord::Small(right)) => {
                left.cmp(&right)
            }
            (DecodedExecutionWord::Atom(left), DecodedExecutionWord::Atom(right)) => {
                crate::atom_registry::resolve(left)?
                    .name()
                    .cmp(crate::atom_registry::resolve(right)?.name())
            }
            _ => rank(left)?.cmp(&rank(right)?),
        })
    }

    fn hamt_insert_route(
        &self,
        selection: &Selection,
        key: ExecutionWord,
        work: &mut InlineWork,
    ) -> Result<PreparedDirectHamtInsertRoute, YoungAllocError> {
        match selection.route.terminal {
            DirectHamtPointTerminal::EmptySlot => Ok(PreparedDirectHamtInsertRoute::EmptySlot),
            DirectHamtPointTerminal::Leaf(_) => {
                let stored = self.hamt_candidate_key(&selection.route, 0)?;
                let existing_hash = self.bounded_key_hash(stored, work)?.get();
                if existing_hash != selection.hash.get() {
                    Ok(PreparedDirectHamtInsertRoute::SplitLeaf { existing_hash })
                } else {
                    let order = self
                        .immediate_key_order(key, stored)
                        .filter(|order| *order != std::cmp::Ordering::Equal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    Ok(PreparedDirectHamtInsertRoute::LeafCollision {
                        existing_hash,
                        insertion: usize::from(order == std::cmp::Ordering::Greater),
                    })
                }
            }
            DirectHamtPointTerminal::Collision { entry_count, .. } => {
                let mut insertion = entry_count;
                for candidate in 0..entry_count {
                    if !work.charge(1) {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    let stored = self.hamt_candidate_key(&selection.route, candidate)?;
                    let order = self
                        .immediate_key_order(key, stored)
                        .filter(|order| *order != std::cmp::Ordering::Equal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    if order == std::cmp::Ordering::Less {
                        insertion = candidate;
                        break;
                    }
                }
                Ok(PreparedDirectHamtInsertRoute::Collision { insertion })
            }
        }
    }

    fn bounded_promotion_key_order(
        lazy: &mut super::maps::LazyFlatKeySource<'_>,
        left: ExecutionWord,
        right: ExecutionWord,
        work: &mut InlineWork,
    ) -> Result<std::cmp::Ordering, YoungAllocError> {
        if let (
            Ok(DecodedExecutionWord::Atom(left_index)),
            Ok(DecodedExecutionWord::Atom(right_index)),
        ) = (left.decode(), right.decode())
        {
            let left_name = crate::atom_registry::resolve(left_index)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let right_name = crate::atom_registry::resolve(right_index)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let chunks = left_name.name().len().min(right_name.name().len()) / 32 + 1;
            if !work.charge(chunks) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
            }
            return Ok(left_name.name().cmp(right_name.name()));
        }
        super::maps::flat_key_order_with_source(lazy, left, right, work)
    }

    pub(super) fn promote_small_map(
        &mut self,
        keys: &[ExecutionWord; 32],
        values: &[ExecutionWord; 32],
        key: ExecutionWord,
        value: ExecutionWord,
        work: &mut InlineWork,
    ) -> Result<ExecutionWord, YoungAllocError> {
        use map_allocation::DirectHamtBuildEntry;
        let mut entries = [DirectHamtBuildEntry {
            hash: MapKeyHash64::from_raw(0),
            key: ExecutionWord::nil(),
            value: ExecutionWord::nil(),
        }; 33];
        for (index, entry) in entries.iter_mut().enumerate() {
            let (key, value) = if index == 32 {
                (key, value)
            } else {
                (keys[index], values[index])
            };
            self.qualify(&[key, value])?;
            *entry = DirectHamtBuildEntry {
                hash: self.bounded_key_hash(key, work)?,
                key,
                value,
            };
        }
        // Full-hash collisions retain canonical key order, which differs from
        // the FlatMap loader's root-atom registry order.
        let mut order = std::array::from_fn::<_, 33, _>(|index| index);
        let mut lazy = super::maps::LazyFlatKeySource::new(self.owner, self.core().descriptor);
        for index in 1..order.len() {
            let mut at = index;
            while at != 0 {
                let comparison = Self::bounded_promotion_key_order(
                    &mut lazy,
                    entries[order[at - 1]].key,
                    entries[order[at]].key,
                    work,
                )?;
                if comparison != std::cmp::Ordering::Greater {
                    break;
                }
                order.swap(at - 1, at);
                at -= 1;
            }
        }
        drop(lazy);
        let words = map_allocation::small_hamt_promotion_words(&entries);
        let start = self.core().descriptor.young_len;
        self.reserve(words, DirectStartShape::Boxed)?;
        let build = map_allocation::build_small_hamt_promotion(&mut *self, &entries, &order, start)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        if build.word_count != words {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant.into());
        }
        self.account(
            usize::try_from(build.semantic_words)
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )?;
        self.incomplete -= 1;
        Ok(build.root)
    }

    pub(super) fn update_hamt_cohort(
        &mut self,
        exact: bool,
        source_word: ExecutionWord,
        pairs: &[(ExecutionWord, ExecutionWord)],
        work: &mut InlineWork,
    ) -> Result<RegionSetInlineMapUpdate, YoungAllocError> {
        // Exact cohorts prove every key against the original map before the
        // first physical write. A missing later key cannot commit earlier work.
        if exact {
            for &(key, _) in pairs {
                if self
                    .hamt_selection(source_word, key, work)?
                    .candidate
                    .is_none()
                {
                    return Ok(RegionSetInlineMapUpdate::ExactKeyAbsent);
                }
            }
        }
        if pairs.is_empty() {
            self.owner
                .map_update_direct_hamt_shape_in(
                    Some(&SegmentGeometry {
                        descriptor: self.core().descriptor,
                    }),
                    source_word,
                )
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        }
        let mut map = source_word;
        for &(key, value) in pairs {
            self.qualify(&[key, value])?;
            let selection = self.hamt_selection(map, key, work)?;
            let (count, change) = if let Some(candidate) = selection.candidate {
                let stored = {
                    let source = LiveB5Source::from_geometry(
                        self.owner,
                        &SegmentGeometry {
                            descriptor: self.core().descriptor,
                        },
                    )
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    selection
                        .route
                        .candidate_value(&source, candidate)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                };
                if stored == value {
                    continue;
                }
                (
                    selection.count,
                    DirectHamtPointChange::Replace {
                        candidate,
                        key,
                        value,
                    },
                )
            } else {
                if exact {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant.into());
                }
                let count = selection
                    .count
                    .checked_add(1)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let route = self.hamt_insert_route(&selection, key, work)?;
                (count, DirectHamtPointChange::Insert { key, value, route })
            };
            let words = map_allocation::direct_hamt_point_change_words(
                &selection.route,
                selection.hash,
                count,
                change,
            )
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            map = self
                .build_hamt_point(&selection.route, selection.hash, count, change, words)?
                .root;
        }
        Ok(RegionSetInlineMapUpdate::Updated { word: map })
    }
}
