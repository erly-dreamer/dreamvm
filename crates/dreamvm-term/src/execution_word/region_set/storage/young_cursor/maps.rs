//! Nonmoving map construction under the original cursor loan.

use super::*;
use crate::execution_word::persistent_map_store::{INLINE_EXACT_WORK, InlineWork};

struct FlatInput {
    count: usize,
    keys_tuple: ExecutionWord,
    keys: [ExecutionWord; 32],
    values: [ExecutionWord; 32],
}

fn immediate_rank(word: ExecutionWord) -> Option<(u8, i64)> {
    match word.decode().ok()? {
        DecodedExecutionWord::Small(value) => Some((0, value)),
        DecodedExecutionWord::Atom(index) => Some((2, i64::from(index))),
        DecodedExecutionWord::EmptyTuple => Some((7, 0)),
        DecodedExecutionWord::Nil => Some((10, 0)),
        _ => None,
    }
}

pub(super) struct LazyFlatKeySource<'owner> {
    owner: &'owner RegionSetOwner,
    descriptor: CanonicalDescriptor,
    live: Option<LiveRegionSemanticSource<'owner>>,
}

impl<'owner> LazyFlatKeySource<'owner> {
    pub(super) fn new(owner: &'owner RegionSetOwner, descriptor: CanonicalDescriptor) -> Self {
        Self {
            owner,
            descriptor,
            live: None,
        }
    }

    pub(super) fn owner(&self) -> &'owner RegionSetOwner {
        self.owner
    }

    fn get_or_open(
        &mut self,
    ) -> Result<&LiveRegionSemanticSource<'owner>, RegionSetTermBuildRejection> {
        if self.live.is_none() {
            let source = LiveB5Source::from_geometry(
                self.owner,
                &SegmentGeometry {
                    descriptor: self.descriptor,
                },
            )
            .map_err(map_term_build_relocation_rejection)?;
            self.live = Some(LiveRegionSemanticSource::from_owned_source(
                self.owner,
                source,
                ExecutionWord::nil(),
            ));
        }
        Ok(self.live.as_ref().expect("live source just opened"))
    }
}

// Flat storage orders only top-level atoms by registry index. Tuple
// descendants retain ordinary exact order under the existing bounded
// reader; binary comparison charges every possible machine-word chunk.
pub(super) fn flat_key_order_with_source(
    lazy: &mut LazyFlatKeySource<'_>,
    left: ExecutionWord,
    right: ExecutionWord,
    work: &mut InlineWork,
) -> Result<core::cmp::Ordering, YoungAllocError> {
    let undecided = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    if !work.charge(1) {
        return Err(undecided().into());
    }
    if left == right {
        return Ok(core::cmp::Ordering::Equal);
    }
    if let (Some(left), Some(right)) = (immediate_rank(left), immediate_rank(right)) {
        return Ok(left.cmp(&right));
    }
    let owner = lazy.owner();
    let live = lazy.get_or_open()?;
    let left_value = live
        .word_value(left)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let right_value = live
        .word_value(right)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let rank = |value: &SemanticValue<'_, LiveSemanticObject>| match value {
        SemanticValue::Scalar(scalar) => match scalar {
            SemanticScalar::Small(_)
            | SemanticScalar::Atom(_)
            | SemanticScalar::EmptyTuple
            | SemanticScalar::Nil
            | SemanticScalar::Binary(_) => Ok(scalar_rank(scalar)),
            _ => Err(undecided()),
        },
        SemanticValue::Object(object) => match live
            .object_header(*object)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
        {
            SemanticObjectHeader::Tuple { .. } => Ok(7),
            _ => Err(undecided()),
        },
    };
    let order = rank(&left_value)?.cmp(&rank(&right_value)?);
    if !order.is_eq() {
        return Ok(order);
    }
    match (&left_value, &right_value) {
        (
            SemanticValue::Scalar(left @ SemanticScalar::Binary(left_binary)),
            SemanticValue::Scalar(right @ SemanticScalar::Binary(right_binary)),
        ) => {
            let chunks = usize::try_from(
                left_binary
                    .bit_len()
                    .min(right_binary.bit_len())
                    .div_ceil(64),
            )
            .map_err(|_| undecided())?;
            if !work.charge(chunks) {
                return Err(undecided().into());
            }
            Ok(compare_scalars(left, right))
        }
        (SemanticValue::Object(_), SemanticValue::Object(_)) => {
            let mut used = 0;
            let order = compare_flat_point_immediate_tuple_order(
                owner,
                live.b5_source(),
                left,
                right,
                work.remaining(),
                &mut used,
            )
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            if !work.charge(used) {
                return Err(undecided().into());
            }
            order.ok_or_else(|| undecided().into())
        }
        (SemanticValue::Scalar(SemanticScalar::EmptyTuple), SemanticValue::Object(object)) => {
            match live
                .object_header(*object)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            {
                SemanticObjectHeader::Tuple { arity } => Ok(0.cmp(&arity)),
                _ => Err(undecided().into()),
            }
        }
        (SemanticValue::Object(object), SemanticValue::Scalar(SemanticScalar::EmptyTuple)) => {
            match live
                .object_header(*object)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            {
                SemanticObjectHeader::Tuple { arity } => Ok(arity.cmp(&0)),
                _ => Err(undecided().into()),
            }
        }
        _ => Err(undecided().into()),
    }
}

impl YoungCursor<'_> {
    fn read_flat_map(&self, source_word: ExecutionWord, input: &mut FlatInput) -> Option<()> {
        let geometry = SegmentGeometry {
            descriptor: self.core().descriptor,
        };
        let (pair_count, keys_tuple) = {
            let source = LiveB5Source::from_geometry(self.owner, &geometry).ok()?;
            let keys = &mut input.keys;
            let values = &mut input.values;
            let (pair_count, keys_tuple, keys_decoded) = match source_word.decode().ok()? {
                DecodedExecutionWord::Direct(reference)
                    if reference.kind() == DirectKind::Boxed =>
                {
                    let (space, start, kind) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .ok()?;
                    if kind != DirectKind::Boxed
                        || source.start(space, start).ok() != Some(DirectStartShape::Boxed)
                    {
                        return None;
                    }
                    let view = DirectMapAllocationView::at(&source, space, start).ok()??;
                    if view.is_private() {
                        return None;
                    }
                    let DirectMapAllocationKind::FlatMap { pair_count } = view.kind() else {
                        return None;
                    };
                    if pair_count > 32 {
                        return None;
                    }
                    if source.word(space, start + 1).ok()?.raw() != pair_count as u64 {
                        return None;
                    }
                    let keys_tuple = source
                        .word(space, start + 2)
                        .ok()?
                        .decode_execution()
                        .ok()?;
                    for (slot, offset) in values[..pair_count].iter_mut().zip(0..pair_count) {
                        *slot = source
                            .word(space, start + 3 + offset)
                            .ok()?
                            .decode_execution()
                            .ok()?;
                    }
                    (pair_count, keys_tuple, false)
                }
                DecodedExecutionWord::External(reference)
                    if reference.kind() == ExternalKind::Boxed =>
                {
                    let slot_idx = usize::try_from(reference.owner_slot().checked_sub(1)?).ok()?;
                    let (_, plan, record) = source.record_pointer(slot_idx).ok()?;
                    if plan.kind != DescriptorRecordKind::ResidentLiteralArea {
                        return None;
                    }
                    let area = record.literal_area();
                    let (root, map_words) =
                        area.resolve_public_external_root_and_words(reference)?;
                    if root.shape() != FragmentObjectShape::FlatMap {
                        return None;
                    }
                    let Some(DecodedFragmentStorageWord::Header(header)) =
                        map_words.first().and_then(|w| w.decode().ok())
                    else {
                        return None;
                    };
                    if header.kind() != ObjectKind::FlatMap {
                        return None;
                    }
                    let pair_count =
                        usize::try_from(map_words.get(1)?.scalar_payload_bits()).ok()?;
                    if pair_count > 32
                        || usize::try_from(header.payload_words()).ok() != Some(pair_count + 2)
                        || map_words.len() != pair_count + 3
                    {
                        return None;
                    }
                    let binding_slot = reference.owner_slot();
                    let keys_tuple = match map_words[2].decode().ok()? {
                        DecodedFragmentStorageWord::EmptyTuple if pair_count == 0 => {
                            ExecutionWord::empty_tuple()
                        }
                        DecodedFragmentStorageWord::Local(keys_ref)
                            if pair_count > 0 && keys_ref.segment() == area.segment() =>
                        {
                            let (keys_root, keys_words) = area
                                .fragment_storage()
                                .resolve_public_reference_and_words(keys_ref)
                                .ok()?;
                            if keys_root.shape() != FragmentObjectShape::Tuple
                                || keys_words.len() != pair_count + 1
                            {
                                return None;
                            }
                            let Some(DecodedFragmentStorageWord::Header(keys_header)) =
                                keys_words.first().and_then(|w| w.decode().ok())
                            else {
                                return None;
                            };
                            if keys_header.kind() != ObjectKind::Tuple
                                || usize::try_from(keys_header.payload_words()).ok()
                                    != Some(pair_count)
                            {
                                return None;
                            }
                            for (slot, word) in keys[..pair_count].iter_mut().zip(&keys_words[1..])
                            {
                                *slot = match word.decode().ok()? {
                                    DecodedFragmentStorageWord::Small(v) => {
                                        ExecutionWord::small(v).ok()?
                                    }
                                    DecodedFragmentStorageWord::Atom(idx) => {
                                        ExecutionWord::atom(idx).ok()?
                                    }
                                    DecodedFragmentStorageWord::Nil => ExecutionWord::nil(),
                                    DecodedFragmentStorageWord::EmptyTuple => {
                                        ExecutionWord::empty_tuple()
                                    }
                                    DecodedFragmentStorageWord::Local(key_ref)
                                        if key_ref.segment() == area.segment() =>
                                    {
                                        let key_root = area
                                            .fragment_storage()
                                            .resolve_public_reference(key_ref)
                                            .ok()?;
                                        area.external_word_for_root(binding_slot, key_root)?
                                    }
                                    _ => return None,
                                };
                            }
                            area.external_word_for_root(binding_slot, keys_root)?
                        }
                        _ => return None,
                    };
                    for (slot, word) in values[..pair_count].iter_mut().zip(&map_words[3..]) {
                        *slot = match word.decode().ok()? {
                            DecodedFragmentStorageWord::Small(v) => ExecutionWord::small(v).ok()?,
                            DecodedFragmentStorageWord::Atom(idx) => {
                                ExecutionWord::atom(idx).ok()?
                            }
                            DecodedFragmentStorageWord::Nil => ExecutionWord::nil(),
                            DecodedFragmentStorageWord::EmptyTuple => ExecutionWord::empty_tuple(),
                            DecodedFragmentStorageWord::Local(val_ref)
                                if val_ref.segment() == area.segment() =>
                            {
                                let val_root = area
                                    .fragment_storage()
                                    .resolve_public_reference(val_ref)
                                    .ok()?;
                                area.external_word_for_root(binding_slot, val_root)?
                            }
                            _ => return None,
                        };
                    }
                    (pair_count, keys_tuple, true)
                }
                _ => return None,
            };
            if !keys_decoded {
                match keys_tuple.decode().ok()? {
                    DecodedExecutionWord::EmptyTuple if pair_count == 0 => {}
                    DecodedExecutionWord::Direct(keys_ref)
                        if pair_count > 0 && keys_ref.kind() == DirectKind::Boxed =>
                    {
                        let (keys_space, keys_start, keys_kind) = source
                            .direct_coordinate(keys_ref, RelocationWordLocation::Root(0))
                            .ok()?;
                        if keys_kind != DirectKind::Boxed
                            || source.start(keys_space, keys_start).ok()
                                != Some(DirectStartShape::Boxed)
                        {
                            return None;
                        }
                        let Ok(ObjectStorageControl::Header(keys_header)) =
                            source.word(keys_space, keys_start).ok()?.decode_control()
                        else {
                            return None;
                        };
                        if keys_header.kind() != ObjectKind::Tuple
                            || usize::try_from(keys_header.payload_words()).ok() != Some(pair_count)
                        {
                            return None;
                        }
                        for (slot, offset) in keys[..pair_count].iter_mut().zip(0..pair_count) {
                            *slot = source
                                .word(keys_space, keys_start + 1 + offset)
                                .ok()?
                                .decode_execution()
                                .ok()?;
                        }
                    }
                    DecodedExecutionWord::External(keys_ref)
                        if pair_count > 0 && keys_ref.kind() == ExternalKind::Boxed =>
                    {
                        let location =
                            RelocationWordLocation::Root(keys_ref.word_offset() as usize);
                        let view = LiteralAreaObjectView::at(&source, keys_ref, location).ok()?;
                        if view.root().shape() != FragmentObjectShape::Tuple
                            || view.physical_words() != pair_count + 1
                        {
                            return None;
                        }
                        for (slot, offset) in keys[..pair_count].iter_mut().zip(0..pair_count) {
                            *slot = view.public_value_at(1 + offset, location).ok()??;
                        }
                    }
                    _ => return None,
                }
            }
            (pair_count, keys_tuple)
        };
        input.count = pair_count;
        input.keys_tuple = keys_tuple;
        Some(())
    }

    /// Apply one complete map-update cohort without moving existing roots.
    ///
    /// # Errors
    /// Unsupported key or map shapes retain the ordinary semantic fallback.
    /// Capacity refusal leaves the cohort unpublished until the cursor drops.
    pub fn update_map(
        &mut self,
        exact: bool,
        source_word: ExecutionWord,
        pairs: &[(ExecutionWord, ExecutionWord)],
    ) -> Result<RegionSetInlineMapUpdate, YoungAllocError> {
        let mut work = InlineWork::without_nested_maps(INLINE_EXACT_WORK);
        let mut input = FlatInput {
            count: 0,
            keys_tuple: ExecutionWord::empty_tuple(),
            keys: [ExecutionWord::nil(); 32],
            values: [ExecutionWord::nil(); 32],
        };
        if self.read_flat_map(source_word, &mut input).is_none() {
            return self.update_hamt_cohort(exact, source_word, pairs, &mut work);
        }
        let mut key_ranks = [(0_u8, 0_i64); 32];
        let mut all_immediate = true;
        for (slot, &key) in key_ranks[..input.count]
            .iter_mut()
            .zip(&input.keys[..input.count])
        {
            if let Some(rank) = immediate_rank(key) {
                *slot = rank;
            } else {
                all_immediate = false;
                break;
            }
        }
        let owner = &*self.owner;
        let descriptor = self.core().descriptor;
        let mut lazy = LazyFlatKeySource::new(owner, descriptor);
        if all_immediate {
            if input.count > 1 && !work.charge(input.count - 1) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
            }
            for ranks in key_ranks[..input.count].windows(2) {
                if ranks[0] >= ranks[1] {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                }
            }
        } else {
            for keys in input.keys[..input.count].windows(2) {
                if !flat_key_order_with_source(&mut lazy, keys[0], keys[1], &mut work)?.is_lt() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                }
            }
        }
        let mut keys_changed = false;
        let mut values_changed = false;
        for (pair_index, &(key, value)) in pairs.iter().enumerate() {
            Self::qualify_words_in(owner, descriptor, &[key, value])?;
            let key_rank = if all_immediate {
                immediate_rank(key)
            } else {
                None
            };
            let (at, present) = if let Some(key_rank) = key_rank {
                let mut low = 0usize;
                let mut high = input.count;
                let mut present = false;
                while low < high {
                    if !work.charge(1) {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    let mid = low + (high - low) / 2;
                    match key_ranks[mid].cmp(&key_rank) {
                        core::cmp::Ordering::Less => low = mid + 1,
                        core::cmp::Ordering::Equal => {
                            low = mid;
                            present = true;
                            break;
                        }
                        core::cmp::Ordering::Greater => high = mid,
                    }
                }
                (low, present)
            } else {
                let mut low = 0usize;
                let mut high = input.count;
                let mut present = false;
                while low < high {
                    let mid = low + (high - low) / 2;
                    match flat_key_order_with_source(&mut lazy, input.keys[mid], key, &mut work)? {
                        core::cmp::Ordering::Less => low = mid + 1,
                        core::cmp::Ordering::Equal => {
                            low = mid;
                            present = true;
                            break;
                        }
                        core::cmp::Ordering::Greater => high = mid,
                    }
                }
                (low, present)
            };
            if present {
                values_changed |= input.values[at] != value;
                input.values[at] = value;
                continue;
            }
            if exact {
                return Ok(RegionSetInlineMapUpdate::ExactKeyAbsent);
            }
            if input.count == 32 {
                drop(lazy);
                let map =
                    self.promote_small_map(&input.keys, &input.values, key, value, &mut work)?;
                return self.update_hamt_cohort(false, map, &pairs[pair_index + 1..], &mut work);
            }
            input.keys.copy_within(at..input.count, at + 1);
            input.values.copy_within(at..input.count, at + 1);
            input.keys[at] = key;
            input.values[at] = value;
            if let Some(key_rank) = key_rank {
                key_ranks.copy_within(at..input.count, at + 1);
                key_ranks[at] = key_rank;
            } else {
                all_immediate = false;
            }
            input.count += 1;
            keys_changed = true;
        }
        drop(lazy);
        if !keys_changed && !values_changed {
            return Ok(RegionSetInlineMapUpdate::Updated { word: source_word });
        }
        let keys = if keys_changed {
            self.alloc_tuple_from_slice(&input.keys[..input.count])?
        } else {
            input.keys_tuple
        };
        self.qualify(&input.values[..input.count])?;
        let word =
            self.write_verified_flat_map(keys, input.count, |_, index| Ok(input.values[index]))?;
        Ok(RegionSetInlineMapUpdate::Updated { word })
    }

    pub(super) fn reserve_flat_map(
        &mut self,
        values_len: usize,
    ) -> Result<(usize, ExecutionWord), YoungAllocError> {
        if values_len > 32 {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let header = ObjectStorageWord::header(ObjectKind::FlatMap, (values_len + 2) as u64)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (start, word) = self.reserve(values_len + 3, DirectStartShape::Boxed)?;
        self.core_mut().young.words[start] = header;
        self.core_mut().young.words[start + 1] = ObjectStorageWord::from_raw(values_len as u64);
        Ok((start, word))
    }

    /// Append a FlatMap using an already ordered, qualified keys tuple.
    ///
    /// # Errors
    /// Rejects a mismatched tuple extent, invalid value or insufficient tail.
    pub fn alloc_flat_map(
        &mut self,
        keys: ExecutionWord,
        values_len: usize,
        mut fill: impl FnMut(&mut Self, usize) -> Result<ExecutionWord, YoungAllocError>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let arity = self
            .with_term_ref(keys, |term| term.tuple_arity())?
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        if values_len > 32 || arity != Some(values_len) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        self.write_verified_flat_map(keys, values_len, |cursor, index| {
            let value = fill(cursor, index)?;
            cursor.qualify(&[value])?;
            Ok(value)
        })
    }

    // The caller proves the keys tuple extent and qualifies every supplied
    // value. Public callbacks do so before their next invocation; map updates
    // qualify their complete existing value slice before reserving this map.
    fn write_verified_flat_map(
        &mut self,
        keys: ExecutionWord,
        values_len: usize,
        mut fill: impl FnMut(&mut Self, usize) -> Result<ExecutionWord, YoungAllocError>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let (start, word) = self.reserve_flat_map(values_len)?;
        self.core_mut().young.words[start + 2] = ObjectStorageWord::execution(keys);
        for index in 0..values_len {
            let value = fill(self, index)?;
            self.core_mut().young.words[start + 3 + index] = ObjectStorageWord::execution(value);
        }
        self.account(values_len + 3)?;
        self.incomplete -= 1;
        Ok(word)
    }
}

impl map_allocation::DirectHamtPointSink for &mut YoungCursor<'_> {
    fn with_source<R>(
        &self,
        read: impl FnOnce(&LiveB5Source<'_>, &RegionSetCore) -> Result<R, B5RelocationRejection>,
    ) -> Result<R, B5RelocationRejection> {
        let source = LiveB5Source::from_geometry(
            self.owner,
            &SegmentGeometry {
                descriptor: self.core().descriptor,
            },
        )?;
        read(&source, source.core)
    }

    fn pointer(&self, index: usize) -> Result<NonNull<ObjectStorageWord>, B5RelocationRejection> {
        destination_direct_pointer(self.core(), DirectSpace::Young, index)
            .map_err(B5RelocationRejection::Source)
    }

    fn write_word(
        &mut self,
        index: usize,
        word: ObjectStorageWord,
        metadata: DirectStartMetadata,
    ) -> Result<(), B5RelocationRejection> {
        if index < self.initial.young_len || index >= self.core().descriptor.young_len {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        self.core_mut().young.words[index] = word;
        self.core_mut().young.set_start(index, metadata)?;
        Ok(())
    }
}

impl YoungCursor<'_> {
    pub(in crate::execution_word::region_set::storage) fn build_hamt_point(
        &mut self,
        route: &map_allocation::DirectHamtPointRoute,
        hash: MapKeyHash64,
        new_pair_count: usize,
        change: map_allocation::DirectHamtPointChange,
        physical_words: usize,
    ) -> Result<map_allocation::DirectHamtPointBuild, YoungAllocError> {
        let start = self.core().descriptor.young_len;
        self.reserve(physical_words, DirectStartShape::Boxed)?;
        let build = map_allocation::build_direct_hamt_point_change(
            &mut *self,
            route,
            hash,
            new_pair_count,
            start,
            change,
        )
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        if build.word_count != physical_words {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant.into());
        }
        let semantic_words = usize::try_from(build.semantic_words)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.account(semantic_words)?;
        self.incomplete -= 1;
        Ok(build)
    }
}
