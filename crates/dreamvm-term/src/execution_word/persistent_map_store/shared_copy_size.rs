//! Source-qualified sharing-preserving size of one persistent literal area.

use super::*;

#[derive(Clone, Copy)]
enum Visit {
    Active,
    Complete,
}

enum Work<'root> {
    Root(&'root PersistentRoot),
    Object(&'root PersistentRoot, ResolvedFragmentRoot),
    Complete(UniqueFragmentIdentity, ResolvedFragmentRoot),
}

/// The graph families with both complete area and literal-copy support.
/// Empty tuple imports publish the canonical zero-word intrinsic.
pub(in crate::execution_word) fn persistent_literal_copy_shape_supported(
    shape: FragmentObjectShape,
    _fields: usize,
) -> bool {
    matches!(
        shape,
        FragmentObjectShape::Tuple
            | FragmentObjectShape::Cons
            | FragmentObjectShape::BigInt
            | FragmentObjectShape::Float
            | FragmentObjectShape::Ref
            | FragmentObjectShape::Pid
            | FragmentObjectShape::Port
            | FragmentObjectShape::Fun
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::FlatMap
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef
            | FragmentObjectShape::HamtMap
    )
}

/// Include the actual enclosing key/value pair and each original boxed locus
/// once. In particular, a scalar projection must not erase a binary or numeric
/// object's identity before the sharing decision.
///
/// The result also selects the binding's complete literal-copy capability.
/// Other graph families retain ordinary copied imports for the whole binding;
/// no partial quantity can admit literal OLD storage.
pub(in crate::execution_word) fn persistent_literal_area_words(
    forest: &PersistentSemanticForest,
) -> Result<Option<u64>, PersistentMapRejection> {
    if forest.roots.len() != 2 {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    literal_area_words(forest, 3, 0, forest.roots.len())
}

/// Count the complete public root image of one module literal area.
///
/// The root image has no enclosing pair object, but otherwise uses the same
/// source-qualified traversal and shared-allocation accounting as a persistent
/// binding. A `None` result means at least one graph family cannot be copied by
/// the current complete literal-release path.
pub(in crate::execution_word) fn module_literal_area_words(
    forest: &PersistentSemanticForest,
) -> Result<Option<u64>, PersistentMapRejection> {
    literal_area_words(forest, 0, 0, forest.roots.len())
}

/// Count one original root independently, preserving source-qualified map
/// lineage while matching the semantic size of a repeated literal occurrence.
pub(in crate::execution_word) fn module_literal_root_words(
    forest: &PersistentSemanticForest,
    root_index: usize,
) -> Result<Option<u64>, PersistentMapRejection> {
    let end = root_index
        .checked_add(1)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    if end > forest.roots.len() {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    literal_area_words(forest, 0, root_index, end)
}

fn literal_area_words(
    forest: &PersistentSemanticForest,
    enclosing_words: u64,
    root_start: usize,
    root_end: usize,
) -> Result<Option<u64>, PersistentMapRejection> {
    if root_start > root_end || root_end > forest.roots.len() {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    let mut words = enclosing_words;
    let mut pending = Vec::new();
    pending
        .try_reserve_exact(root_end - root_start)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "persistent literal size roots",
        })?;
    pending.extend(
        forest.roots[root_start..root_end]
            .iter()
            .rev()
            .map(Work::Root),
    );
    let mut visits = HashMap::new();
    let mut binary_carriers = HashSet::new();
    let mut visited_hamt_stores = HashSet::new();
    while let Some(work) = pending.pop() {
        let (root, resolved) = match work {
            Work::Complete(identity, resolved) => {
                *visits
                    .get_mut(&(identity, resolved))
                    .expect("the original active object is present") = Visit::Complete;
                continue;
            }
            Work::Root(root) => match root.project()? {
                PersistentRootProjection::Inline(_) => continue,
                PersistentRootProjection::NestedMap => {
                    let edge = root
                        .nested_store_edge()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    let store = edge.store();
                    visited_hamt_stores.try_reserve(1).map_err(|_| {
                        PersistentMapRejection::Storage {
                            stage: "persistent literal store identities",
                        }
                    })?;
                    if visited_hamt_stores.insert(edge.identity()) {
                        let store_words = store.flat_copy_hamt_words(std::iter::empty())?;
                        words = words
                            .checked_add(store_words)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        pending
                            .try_reserve(
                                store
                                    .map
                                    .len()
                                    .checked_mul(2)
                                    .ok_or(PersistentMapRejection::CounterOverflow)?,
                            )
                            .map_err(|_| PersistentMapRejection::Storage {
                                stage: "persistent literal store children",
                            })?;
                        for entry in store.map.iter() {
                            pending.push(Work::Root(entry.value()));
                            pending.push(Work::Root(entry.key()));
                        }
                    }
                    continue;
                }
                PersistentRootProjection::Fragment { resolved, .. } => (root, resolved),
            },
            Work::Object(root, resolved) => (root, resolved),
        };
        let identity = root
            .fragment_storage_identity()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        match visits.get(&(identity, resolved)) {
            Some(Visit::Complete) => continue,
            Some(Visit::Active) => return Err(PersistentMapRejection::CyclicFragmentGraph),
            None => {}
        }
        let source = PersistentRootSemanticSource::new(root)?;
        let backing = source.backing()?;
        let tuple_fields = if resolved.shape() == FragmentObjectShape::Tuple {
            backing.object_fields(resolved)?.len()
        } else {
            0
        };
        if !super::persistent_literal_copy_shape_supported(resolved.shape(), tuple_fields) {
            return Ok(None);
        }
        let mut hamt_entries_to_push = None;
        let mut flat_map_children = None;
        let mut native_children = None;
        let (own_words, fields) = if matches!(
            resolved.shape(),
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
        ) {
            use super::super::structural_fragment::FragmentBinaryProjection;
            match backing.binary_projection(resolved)? {
                FragmentBinaryProjection::Inline { bit_len, .. } => (2 + bit_len.div_ceil(64), 0),
                projection => {
                    let carrier = match projection {
                        FragmentBinaryProjection::Leased { .. } => resolved,
                        FragmentBinaryProjection::Alias { carrier, .. } => {
                            backing.resolve_reference(carrier)?
                        }
                        FragmentBinaryProjection::Inline { .. } => unreachable!(),
                    };
                    binary_carriers.try_reserve(1).map_err(|_| {
                        PersistentMapRejection::Storage {
                            stage: "persistent literal binary identities",
                        }
                    })?;
                    // copy.c shared calculation visits each original BinRef
                    // once, independently of payload backing identity.
                    let first = binary_carriers.insert((identity, carrier));
                    (5 + if first { 3 } else { 0 }, 0)
                }
            }
        } else if matches!(
            resolved.shape(),
            FragmentObjectShape::Resource | FragmentObjectShape::MagicRef
        ) {
            // OTP erl_nif.c constructs Resource terms as magic references.
            // The joined shell is ErtsMRefThing, three words on the pinned
            // 64-bit target. Numeric reference identity cannot recover that
            // shell geometry after scalarization. Validate the original join
            // and keep (Fragment identity, original locus) as the visit key.
            match (resolved.shape(), source.fragment_value(resolved)?) {
                (
                    FragmentObjectShape::Resource,
                    SemanticValue::Scalar(SemanticScalar::Resource(_)),
                )
                | (
                    FragmentObjectShape::MagicRef,
                    SemanticValue::Scalar(SemanticScalar::LocalIdentity(_)),
                ) => (3, 0),
                _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
            }
        } else if resolved.shape() == FragmentObjectShape::NativeRecord {
            let record = backing.native_record_projection(resolved)?;
            native_children = Some(record.physical_children);
            (
                u64::try_from(record.field_count())
                    .ok()
                    .and_then(|fields| fields.checked_add(2))
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
                record.physical_children.len(),
            )
        } else if resolved.shape() == FragmentObjectShape::FlatMap {
            let map = backing.structural_map_projection(resolved)?;
            let pair_count = map.pair_count();
            let values = map
                .flat_values()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if values.len() != pair_count {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            flat_map_children = Some((map.flat_keys_tuple(), values));
            let head_words = u64::try_from(pair_count)
                .ok()
                .and_then(|count| count.checked_add(3))
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            (head_words, 0)
        } else if resolved.shape() == FragmentObjectShape::HamtMap {
            let store = forest
                .borrowed_fragment_map_store(root, resolved)?
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            visited_hamt_stores
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "persistent literal store identities",
                })?;
            let store_words =
                if visited_hamt_stores.insert(PersistentNestedStoreIdentity::from_store(store)) {
                    let w = store.flat_copy_hamt_words(std::iter::empty())?;
                    hamt_entries_to_push = Some(store);
                    w
                } else {
                    0
                };
            (store_words, 0)
        } else {
            match source.fragment_value(resolved)? {
                SemanticValue::Scalar(scalar) => (semantic_scalar_flat_copy_words(scalar)?, 0),
                SemanticValue::Object(_) => {
                    let header = source.fragment_header(resolved)?;
                    (
                        semantic_container_copy_words(header)?
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                        header.value_count(),
                    )
                }
            }
        };
        words = words
            .checked_add(own_words)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        visits
            .try_reserve(1)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "persistent literal size identities",
            })?;
        visits.insert((identity, resolved), Visit::Active);
        let flat_children = if let Some((keys_tuple, values)) = flat_map_children {
            values
                .len()
                .checked_add(usize::from(keys_tuple.is_some()))
                .ok_or(PersistentMapRejection::CounterOverflow)?
        } else {
            0
        };
        pending
            .try_reserve(
                fields
                    .checked_add(flat_children)
                    .and_then(|children| children.checked_add(1))
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "persistent literal size children",
            })?;
        pending.push(Work::Complete(identity, resolved));
        if let Some(store) = hamt_entries_to_push {
            pending
                .try_reserve(
                    store
                        .map
                        .len()
                        .checked_mul(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "persistent literal store children",
                })?;
            for entry in store.map.iter() {
                pending.push(Work::Root(entry.value()));
                pending.push(Work::Root(entry.key()));
            }
        }
        let backing = source.backing()?;
        if let Some((keys_tuple, values)) = flat_map_children {
            for field in values.iter().rev().copied() {
                match field.decode()? {
                    DecodedFragmentStorageWord::Local(reference) => {
                        pending.push(Work::Object(root, backing.resolve_reference(reference)?));
                    }
                    DecodedFragmentStorageWord::Small(_)
                    | DecodedFragmentStorageWord::Atom(_)
                    | DecodedFragmentStorageWord::EmptyTuple
                    | DecodedFragmentStorageWord::Nil => {}
                    DecodedFragmentStorageWord::Header(_) => {
                        return Err(PersistentMapRejection::InvalidFragmentWord);
                    }
                }
            }
            if let Some(keys_tuple) = keys_tuple {
                pending.push(Work::Object(root, keys_tuple));
            }
        } else {
            let children = match native_children {
                Some(children) => children,
                None if fields != 0 => backing.object_fields(resolved)?,
                None => &[],
            };
            for index in (0..fields).rev() {
                let field = *children
                    .get(index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                match field.decode()? {
                    DecodedFragmentStorageWord::Local(reference) => {
                        pending.push(Work::Object(root, backing.resolve_reference(reference)?));
                    }
                    DecodedFragmentStorageWord::Small(_)
                    | DecodedFragmentStorageWord::Atom(_)
                    | DecodedFragmentStorageWord::EmptyTuple
                    | DecodedFragmentStorageWord::Nil => {}
                    DecodedFragmentStorageWord::Header(_) => {
                        return Err(PersistentMapRejection::InvalidFragmentWord);
                    }
                }
            }
        }
    }
    Ok(Some(words))
}
