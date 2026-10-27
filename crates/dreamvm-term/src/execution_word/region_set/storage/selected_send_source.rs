//! Actual immutable owners admitted by bounded selected-send preparation.
//!
//! This supplies the original detach reader without preparing semantic map
//! orders or a topology census. The ordinary detach traversal remains the
//! allocation and output authority.

use super::*;
use crate::execution_word::persistent_map::PersistentFragmentSemanticEdge;
use crate::execution_word::persistent_map_store::PersistentNestedStoreEdge;

#[allow(
    clippy::large_enum_variant,
    reason = "selected tables live in the existing cold detach core and are always borrowed; another box adds no custody boundary"
)]
pub(super) enum OriginalDetachOwners<'forest> {
    Forest(&'forest PersistentSemanticForest),
    Selected(SelectedOriginalOwners),
}

pub(super) struct SelectedOriginalOwners {
    fragments: Vec<PersistentFragmentSemanticEdge>,
    fragment_indices: DetachMap<UniqueFragmentIdentity, usize>,
    stores: Vec<PersistentNestedStoreEdge>,
    store_indices: DetachMap<PersistentNestedStoreIdentity, usize>,
    origins: DetachMap<(UniqueFragmentIdentity, ResolvedFragmentRoot), SelectedOriginalOrigin>,
    store_origins: DetachMap<PersistentNestedStoreIdentity, SelectedOriginalOrigin>,
    opaque_maps:
        DetachMap<(UniqueFragmentIdentity, ResolvedFragmentRoot), PersistentNestedStoreIdentity>,
}

#[derive(Clone)]
pub(in crate::execution_word::region_set::storage) struct SelectedOriginalOrigin {
    pub(in crate::execution_word::region_set::storage) origin: ImmutableLiteralSourceOrigin,
    pub(in crate::execution_word::region_set::storage) source_root: ResolvedFragmentRoot,
    pub(in crate::execution_word::region_set::storage) borrowable: bool,
}

impl SelectedOriginalOrigin {
    fn new(origin: ImmutableLiteralSourceOrigin, source_root: ResolvedFragmentRoot) -> Self {
        let borrowable = origin.resident_area().is_some_and(|area| area.is_live());
        Self {
            origin,
            source_root,
            borrowable,
        }
    }
}

impl SelectedOriginalOwners {
    fn new() -> Self {
        let allocator = capture_allocator();
        Self {
            fragments: Vec::new(),
            fragment_indices: DetachMap::with_hasher_in(Default::default(), allocator.clone()),
            stores: Vec::new(),
            store_indices: DetachMap::with_hasher_in(Default::default(), allocator.clone()),
            origins: DetachMap::with_hasher_in(Default::default(), allocator.clone()),
            store_origins: DetachMap::with_hasher_in(Default::default(), allocator.clone()),
            opaque_maps: DetachMap::with_hasher_in(Default::default(), allocator),
        }
    }

    fn fragment(
        &self,
        identity: UniqueFragmentIdentity,
    ) -> Result<&PersistentFragmentSemanticEdge, PersistentMapRejection> {
        self.fragment_indices
            .get(&identity)
            .and_then(|index| self.fragments.get(*index))
            .filter(|edge| edge.identity() == identity)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn projection<'source>(
        &'source self,
        root: &'source PersistentRoot,
    ) -> Result<PersistentLiteralProjection<'source>, PersistentMapRejection> {
        if let Some(value) = root.as_inline() {
            return Ok(PersistentLiteralProjection::Inline(value));
        }
        if let Some(edge) = root.fragment_root() {
            let owner = *self
                .fragment_indices
                .get(&edge.fragment_identity())
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let object = edge
                .resolve()
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            return Ok(PersistentLiteralProjection::Fragment {
                owner,
                object,
                inherited_literal: root.persistent_term_source().is_some(),
            });
        }
        let edge = root
            .nested_store_edge()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let store = *self
            .store_indices
            .get(&edge.identity())
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        Ok(PersistentLiteralProjection::Store { store })
    }

    fn field<'source>(
        &'source self,
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
        index: usize,
    ) -> Result<PersistentLiteralProjection<'source>, PersistentMapRejection> {
        let owner = *self
            .fragment_indices
            .get(&identity)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let backing = self
            .fragment(identity)?
            .semantic_backing()
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        let word = physical_field(backing, object, index)?;
        match word.decode()? {
            DecodedFragmentStorageWord::Local(reference) => {
                Ok(PersistentLiteralProjection::Fragment {
                    owner,
                    object: backing.resolve_reference(reference)?,
                    inherited_literal: false,
                })
            }
            DecodedFragmentStorageWord::Small(_)
            | DecodedFragmentStorageWord::Atom(_)
            | DecodedFragmentStorageWord::Nil
            | DecodedFragmentStorageWord::EmptyTuple => {
                Ok(PersistentLiteralProjection::Immediate(word))
            }
            DecodedFragmentStorageWord::Header(_) => {
                Err(PersistentMapRejection::InvalidFragmentWord)
            }
        }
    }
}

impl RegionSetOriginalDetachSource<'_> {
    pub(super) fn original_copy_fragment(
        &self,
        identity: UniqueFragmentIdentity,
    ) -> Result<&PersistentFragmentSemanticEdge, PersistentMapRejection> {
        match &self.owners {
            OriginalDetachOwners::Forest(forest) => forest.original_copy_fragment(identity),
            OriginalDetachOwners::Selected(owners) => owners.fragment(identity),
        }
    }

    pub(super) fn original_copy_fragment_identity(
        &self,
        owner: usize,
    ) -> Result<UniqueFragmentIdentity, PersistentMapRejection> {
        match &self.owners {
            OriginalDetachOwners::Forest(forest) => forest.original_copy_fragment_identity(owner),
            OriginalDetachOwners::Selected(owners) => owners
                .fragments
                .get(owner)
                .map(PersistentFragmentSemanticEdge::identity)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    pub(super) fn original_copy_store_identity(
        &self,
        index: usize,
    ) -> Result<PersistentNestedStoreIdentity, PersistentMapRejection> {
        match &self.owners {
            OriginalDetachOwners::Forest(forest) => forest.original_copy_store_identity(index),
            OriginalDetachOwners::Selected(owners) => owners
                .stores
                .get(index)
                .map(PersistentNestedStoreEdge::identity)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    pub(super) fn original_copy_opaque_map_identity(
        &self,
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
    ) -> Result<Option<PersistentNestedStoreIdentity>, PersistentMapRejection> {
        match &self.owners {
            OriginalDetachOwners::Forest(forest) => {
                forest.original_copy_opaque_map_identity(identity, object)
            }
            OriginalDetachOwners::Selected(owners) => {
                Ok(owners.opaque_maps.get(&(identity, object)).copied())
            }
        }
    }

    pub(super) fn original_copy_fragment_field_count(
        &self,
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
    ) -> Result<usize, PersistentMapRejection> {
        match &self.owners {
            OriginalDetachOwners::Forest(forest) => {
                forest.original_copy_fragment_field_count(identity, object)
            }
            OriginalDetachOwners::Selected(owners) => {
                let backing = owners
                    .fragment(identity)?
                    .semantic_backing()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                physical_field_count(backing, object)
            }
        }
    }

    pub(super) fn original_copy_fragment_field(
        &self,
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
        index: usize,
    ) -> Result<PersistentLiteralProjection<'_>, PersistentMapRejection> {
        match &self.owners {
            OriginalDetachOwners::Forest(forest) => {
                forest.original_copy_fragment_field(identity, object, index)
            }
            OriginalDetachOwners::Selected(owners) => owners.field(identity, object, index),
        }
    }

    pub(super) fn literal_persistent_root_projection<'source>(
        &'source self,
        root: &'source PersistentRoot,
    ) -> Result<PersistentLiteralProjection<'source>, PersistentMapRejection> {
        match &self.owners {
            OriginalDetachOwners::Forest(forest) => forest.literal_persistent_root_projection(root),
            OriginalDetachOwners::Selected(owners) => owners.projection(root),
        }
    }
}

#[derive(Clone)]
enum SourceWork {
    Root(PersistentRoot),
    Fields {
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
        next: usize,
        count: usize,
    },
    Origin {
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
        next: usize,
    },
    Flat {
        store: usize,
        checkpoint: PersistentMapSnapshotCheckpoint,
    },
    Hamt {
        store: usize,
        path: u64,
        depth: u8,
        next: Option<usize>,
    },
}

/// Bounded admission of the actual immutable owners and original map fields.
/// The resulting source lends the same detach traversal and output writer.
pub(super) struct SelectedOriginalPreparation {
    pub(super) source: RegionSetOriginalDetachSource<'static>,
    work: Vec<SourceWork>,
    visited: DetachMap<(UniqueFragmentIdentity, ResolvedFragmentRoot), ()>,
    pub(super) requires_copy: bool,
}

impl SelectedOriginalPreparation {
    pub(super) fn new() -> Self {
        let allocator = capture_allocator();
        Self {
            source: RegionSetOriginalDetachSource {
                owners: OriginalDetachOwners::Selected(SelectedOriginalOwners::new()),
                map_roots: DetachMap::with_hasher_in(Default::default(), allocator.clone()),
                maps: DetachMap::with_hasher_in(Default::default(), allocator.clone()),
            },
            work: Vec::new(),
            requires_copy: false,
            visited: DetachMap::with_hasher_in(Default::default(), allocator),
        }
    }

    /// Enqueue one original input without traversing it.
    pub(super) fn push_root(
        &mut self,
        root: PersistentRoot,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        self.work
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        self.work.push(SourceWork::Root(root));
        Ok(())
    }

    fn owners(&self) -> &SelectedOriginalOwners {
        let OriginalDetachOwners::Selected(owners) = &self.source.owners else {
            unreachable!()
        };
        owners
    }

    fn owners_mut(&mut self) -> &mut SelectedOriginalOwners {
        let OriginalDetachOwners::Selected(owners) = &mut self.source.owners else {
            unreachable!()
        };
        owners
    }

    fn admit_store(
        &mut self,
        edge: PersistentNestedStoreEdge,
    ) -> Result<usize, RegionSetFragmentDetachRejection> {
        let identity = edge.identity();
        if let Some(index) = self.owners().store_indices.get(&identity) {
            return Ok(*index);
        }
        self.work
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        let owners = self.owners_mut();
        owners
            .store_indices
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        owners
            .stores
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        let index = owners.stores.len();
        let flat = edge.store().len() <= 32;
        owners.stores.push(edge);
        owners.store_indices.insert(identity, index);
        self.work.push(if flat {
            SourceWork::Flat {
                store: index,
                checkpoint: PersistentMapSnapshotCheckpoint::Initial,
            }
        } else {
            SourceWork::Hamt {
                store: index,
                path: 0,
                depth: 0,
                next: None,
            }
        });
        Ok(index)
    }

    fn admit_root(
        &mut self,
        root: &PersistentRoot,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        if root.as_inline().is_some() {
            return Ok(());
        }
        if let Some(fragment) = root.fragment_root() {
            let identity = fragment.fragment_identity();
            if !self.owners().fragment_indices.contains_key(&identity) {
                let owners = self.owners_mut();
                owners
                    .fragments
                    .try_reserve(1)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                owners
                    .fragment_indices
                    .try_reserve(1)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                let index = owners.fragments.len();
                owners.fragments.push(
                    root.clone_fragment_for_semantic_operation()
                        .ok_or_else(invalid)?,
                );
                owners.fragment_indices.insert(identity, index);
            }
            let object = fragment.resolve().map_err(|_| invalid())?;
            if let Some(source) = root.persistent_term_source() {
                self.owners_mut()
                    .origins
                    .try_reserve(1)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                self.owners_mut().origins.insert(
                    (identity, object),
                    SelectedOriginalOrigin::new(
                        ImmutableLiteralSourceOrigin::persistent_value(source, identity),
                        object,
                    ),
                );
            }
            self.admit_object(identity, object)
        } else {
            self.admit_store(
                root.nested_store_edge()
                    .ok_or_else(invalid)?
                    .clone_for_root(),
            )?;
            Ok(())
        }
    }

    fn admit_object(
        &mut self,
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        if self.visited.contains_key(&(identity, object)) {
            return Ok(());
        }
        let edge = self.owners().fragment(identity).map_err(|_| invalid())?;
        let store = if object.shape() == FragmentObjectShape::HamtMap {
            edge.clone_joined_persistent_map_for_semantic_operation(object)
                .map_err(|_| invalid())?
        } else {
            None
        };
        if let Some(store) = store {
            let store = PersistentNestedStoreEdge::from_shared(store);
            let store_identity = store.identity();
            self.owners_mut()
                .opaque_maps
                .try_reserve(1)
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            self.admit_store(store)?;
            self.owners_mut()
                .opaque_maps
                .insert((identity, object), store_identity);
            self.visited
                .try_reserve(1)
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            self.work
                .try_reserve(1)
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            self.visited.insert((identity, object), ());
            self.work.push(SourceWork::Origin {
                identity,
                object,
                next: 0,
            });
            return Ok(());
        }
        let backing = edge.semantic_backing().map_err(|_| invalid())?;
        let count = physical_field_count(backing, object).map_err(|_| invalid())?;
        self.work
            .try_reserve(2)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        self.visited
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        self.visited.insert((identity, object), ());
        self.work.push(SourceWork::Fields {
            identity,
            object,
            next: 0,
            count,
        });
        self.work.push(SourceWork::Origin {
            identity,
            object,
            next: 0,
        });
        Ok(())
    }

    /// One field, origin entry, map node or map pair. Failure retains the task.
    pub(super) fn advance_one(&mut self) -> Result<bool, RegionSetFragmentDetachRejection> {
        let Some(task) = self.work.last().cloned() else {
            return Ok(true);
        };
        // Keep the admitting task in place until every fallible preparation
        // for its source edge has completed. Newly admitted tasks append after it.
        let index = self.work.len() - 1;
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        match task {
            SourceWork::Root(root) => {
                self.admit_root(&root)?;
            }
            SourceWork::Fields {
                identity,
                object,
                next,
                count,
            } => {
                if next < count {
                    let edge = self.owners().fragment(identity).map_err(|_| invalid())?;
                    let backing = edge.semantic_backing().map_err(|_| invalid())?;
                    let word = physical_field(backing, object, next).map_err(|_| invalid())?;
                    if let DecodedFragmentStorageWord::Local(reference) =
                        word.decode().map_err(|_| invalid())?
                    {
                        let child = backing
                            .resolve_reference(reference)
                            .map_err(|_| invalid())?;
                        self.admit_object(identity, child)?;
                    } else if matches!(
                        word.decode().map_err(|_| invalid())?,
                        DecodedFragmentStorageWord::Header(_)
                    ) {
                        return Err(invalid());
                    }
                    self.work[index] = SourceWork::Fields {
                        identity,
                        object,
                        next: next + 1,
                        count,
                    };
                    return Ok(false);
                }
            }
            SourceWork::Origin {
                identity,
                object,
                next,
            } => {
                let result = if let Some(origin) = self.owners().origins.get(&(identity, object)) {
                    Some(Some(origin.clone()))
                } else {
                    self.owners()
                        .fragment(identity)
                        .map_err(|_| invalid())?
                        .literal_copy_origin_step(object, next)
                        .map(|origin| {
                            origin.map(|(origin, root)| SelectedOriginalOrigin::new(origin, root))
                        })
                };
                match result {
                    None => {
                        self.work[index] = SourceWork::Origin {
                            identity,
                            object,
                            next: next + 1,
                        };
                        return Ok(false);
                    }
                    Some(Some(origin)) => {
                        self.owners_mut()
                            .origins
                            .try_reserve(1)
                            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                        self.requires_copy |= !origin.borrowable;
                        if let Some(store) =
                            self.owners().opaque_maps.get(&(identity, object)).copied()
                        {
                            self.owners_mut()
                                .store_origins
                                .try_reserve(1)
                                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                            self.owners_mut()
                                .store_origins
                                .insert(store, origin.clone());
                        }
                        self.owners_mut().origins.insert((identity, object), origin);
                    }
                    Some(None) => {}
                }
            }
            SourceWork::Flat { store, checkpoint } => {
                self.advance_flat(store, checkpoint, index)?;
                return Ok(false);
            }
            SourceWork::Hamt {
                store,
                path,
                depth,
                next,
            } => {
                self.advance_hamt(store, path, depth, next, index)?;
                return Ok(false);
            }
        }
        // swap_remove would reorder a newly admitted child before its parent.
        // A bounded rotation removes only this task, with at most two children.
        self.work.remove(index);
        Ok(self.work.is_empty())
    }
}

fn physical_field_count(
    backing: &crate::execution_word::structural_fragment::FragmentBackingV1,
    object: ResolvedFragmentRoot,
) -> Result<usize, PersistentMapRejection> {
    Ok(match object.shape() {
        FragmentObjectShape::Cons
        | FragmentObjectShape::Tuple
        | FragmentObjectShape::FlatMap
        | FragmentObjectShape::HamtMap
        | FragmentObjectShape::Fun => backing.object_fields(object)?.len(),
        FragmentObjectShape::NativeRecord => backing
            .native_record_projection(object)?
            .physical_children
            .len(),
        _ => 0,
    })
}

fn physical_field(
    backing: &crate::execution_word::structural_fragment::FragmentBackingV1,
    object: ResolvedFragmentRoot,
    index: usize,
) -> Result<FragmentStorageWord, PersistentMapRejection> {
    let fields = match object.shape() {
        FragmentObjectShape::NativeRecord => {
            backing.native_record_projection(object)?.physical_children
        }
        _ => backing.object_fields(object)?,
    };
    fields
        .get(index)
        .copied()
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)
}

impl SelectedOriginalPreparation {
    fn advance_flat(
        &mut self,
        store: usize,
        checkpoint: PersistentMapSnapshotCheckpoint,
        task: usize,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        let edge = self.owners().stores.get(store).ok_or_else(invalid)?;
        let identity = edge.identity();
        let count = edge.store().len();
        let head = OriginalMapAllocation::Flat(identity);
        let keys = OriginalMapAllocation::FlatKeys(identity);
        if !self.source.map_roots.contains_key(&identity) {
            let header = |kind, fields| {
                FragmentStorageWord::from_region_set_header(kind, fields)
                    .map_err(RegionSetFragmentDetachRejection::Word)
            };
            let mut node = OriginalMapNode::new(
                FragmentObjectShape::FlatMap,
                false,
                &[
                    header(ObjectKind::FlatMap, (count + 2) as u64)?,
                    FragmentStorageWord::from_region_set_scalar(count as u64),
                ],
                count + 1,
            )?;
            node.fields.push(if count == 0 {
                OriginalMapField::Inline(FragmentStorageWord::empty_tuple())
            } else {
                OriginalMapField::Link(keys)
            });
            let key_node = if count == 0 {
                None
            } else {
                Some(OriginalMapNode::new(
                    FragmentObjectShape::Tuple,
                    false,
                    &[header(ObjectKind::Tuple, count as u64)?],
                    count,
                )?)
            };
            self.source
                .maps
                .try_reserve(2)
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            self.source
                .map_roots
                .try_reserve(1)
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            self.source.maps.insert(head, node);
            if let Some(node) = key_node {
                self.source.maps.insert(keys, node);
            }
            self.source.map_roots.insert(identity, head);
            return Ok(());
        }
        let pair = self.owners().stores[store]
            .store()
            .representation_snapshot_borrowed_entry(
                checkpoint,
                PersistentMapSnapshotDirection::Forward,
            )
            .map_err(map_original_semantic_rejection)?;
        match pair {
            PersistentMapSnapshotBorrowedSelection::End { .. } => {
                if self
                    .source
                    .maps
                    .get(&head)
                    .ok_or_else(invalid)?
                    .fields
                    .len()
                    != count + 1
                    || (count != 0
                        && self
                            .source
                            .maps
                            .get(&keys)
                            .ok_or_else(invalid)?
                            .fields
                            .len()
                            != count)
                {
                    return Err(invalid());
                }
                self.work.remove(task);
            }
            PersistentMapSnapshotBorrowedSelection::Selected {
                key,
                value,
                next_checkpoint,
                ..
            } => {
                let (key, value) = (key.clone(), value.clone());
                self.work
                    .try_reserve(2)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                self.source
                    .maps
                    .get_mut(&keys)
                    .ok_or_else(invalid)?
                    .fields
                    .push(OriginalMapField::Owned(key.clone()));
                self.source
                    .maps
                    .get_mut(&head)
                    .ok_or_else(invalid)?
                    .fields
                    .push(OriginalMapField::Owned(value.clone()));
                self.work[task] = SourceWork::Flat {
                    store,
                    checkpoint: next_checkpoint,
                };
                self.work.push(SourceWork::Root(key));
                self.work.push(SourceWork::Root(value));
            }
        }
        Ok(())
    }

    fn hamt_node(
        &self,
        store: usize,
        path: u64,
        depth: u8,
    ) -> Result<
        crate::otp_hamt::OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>,
        RegionSetFragmentDetachRejection,
    > {
        use crate::otp_hamt::OtpHamtHashChild;
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        let mut node = self
            .owners()
            .stores
            .get(store)
            .ok_or_else(invalid)?
            .store()
            .semantic_hash_root_node()
            .ok_or_else(invalid)?;
        if depth > 16 {
            return Err(invalid());
        }
        for level in 0..depth {
            let child = ((path >> (u32::from(level) * 4)) & 15) as usize;
            let OtpHamtHashChild::Node(next) = node.child(child).ok_or_else(invalid)? else {
                return Err(invalid());
            };
            node = next;
        }
        Ok(node)
    }

    fn advance_hamt(
        &mut self,
        store: usize,
        path: u64,
        depth: u8,
        next: Option<usize>,
        task: usize,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        use crate::otp_hamt::{OtpHamtHashChild, OtpHamtHashNodeTag};
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        let identity = self
            .owners()
            .stores
            .get(store)
            .ok_or_else(invalid)?
            .identity();
        let coordinate = OriginalMapAllocation::SelectedHamt {
            store: identity,
            path,
            depth,
            leaf: None,
        };
        let node = self.hamt_node(store, path, depth)?;
        let count = node.child_count();
        let Some(next) = next else {
            let header = |kind, fields| {
                FragmentStorageWord::from_region_set_header(kind, fields)
                    .map_err(RegionSetFragmentDetachRejection::Word)
            };
            let scalar = FragmentStorageWord::from_region_set_scalar;
            let empty = FragmentStorageWord::empty_tuple();
            let (shape, private, prefix, prefix_len) = match node.tag() {
                OtpHamtHashNodeTag::HeadBitmap { size }
                | OtpHamtHashNodeTag::HeadArray16 { size } => (
                    FragmentObjectShape::HamtMap,
                    false,
                    [
                        header(ObjectKind::HamtMap, (count + 2) as u64)?,
                        scalar(u64::from(node.physical_bitmap().ok_or_else(invalid)?)),
                        scalar(size as u64),
                    ],
                    3,
                ),
                OtpHamtHashNodeTag::Bitmap => (
                    FragmentObjectShape::HamtMap,
                    true,
                    [
                        header(ObjectKind::HamtMap, (count + 1) as u64)?,
                        scalar(u64::from(node.physical_bitmap().ok_or_else(invalid)?)),
                        empty,
                    ],
                    2,
                ),
                OtpHamtHashNodeTag::Collision { len } => (
                    FragmentObjectShape::Tuple,
                    true,
                    [header(ObjectKind::Tuple, len as u64)?, empty, empty],
                    1,
                ),
            };
            // Only this fixed prefix is initialized here. Child fields are
            // admitted one at a time, including arbitrarily wide collisions.
            let prepared = OriginalMapNode::new(shape, private, &prefix[..prefix_len], count)?;
            self.source
                .maps
                .try_reserve(1)
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            if depth == 0 {
                self.source
                    .map_roots
                    .try_reserve(1)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            }
            self.source.maps.insert(coordinate, prepared);
            if depth == 0 {
                self.source.map_roots.insert(identity, coordinate);
            }
            self.work[task] = SourceWork::Hamt {
                store,
                path,
                depth,
                next: Some(0),
            };
            return Ok(());
        };
        if next == count {
            if self
                .source
                .maps
                .get(&coordinate)
                .ok_or_else(invalid)?
                .fields
                .len()
                != count
            {
                return Err(invalid());
            }
            self.work.remove(task);
            return Ok(());
        }
        enum Child {
            Entry(PersistentRoot, PersistentRoot),
            Node,
        }
        let child = match node.child(next).ok_or_else(invalid)? {
            OtpHamtHashChild::Entry(entry) => {
                Child::Entry(entry.key().clone(), entry.value().clone())
            }
            OtpHamtHashChild::Node(_) => Child::Node,
        };
        self.work
            .try_reserve(2)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        let child_coordinate = match child {
            Child::Entry(key, value) => {
                let leaf = OriginalMapAllocation::SelectedHamt {
                    store: identity,
                    path,
                    depth,
                    leaf: Some(next),
                };
                let mut prepared = OriginalMapNode::new(FragmentObjectShape::Cons, true, &[], 2)?;
                prepared.fields.push(OriginalMapField::Owned(key.clone()));
                prepared.fields.push(OriginalMapField::Owned(value.clone()));
                self.source
                    .maps
                    .try_reserve(1)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                self.source.maps.insert(leaf, prepared);
                self.work.push(SourceWork::Root(key));
                self.work.push(SourceWork::Root(value));
                leaf
            }
            Child::Node => {
                if next >= 16 || depth == 16 {
                    return Err(invalid());
                }
                let child_path = path | ((next as u64) << (u32::from(depth) * 4));
                self.work.push(SourceWork::Hamt {
                    store,
                    path: child_path,
                    depth: depth + 1,
                    next: None,
                });
                OriginalMapAllocation::SelectedHamt {
                    store: identity,
                    path: child_path,
                    depth: depth + 1,
                    leaf: None,
                }
            }
        };
        self.source
            .maps
            .get_mut(&coordinate)
            .ok_or_else(invalid)?
            .fields
            .push(OriginalMapField::Link(child_coordinate));
        self.work[task] = SourceWork::Hamt {
            store,
            path,
            depth,
            next: Some(next + 1),
        };
        Ok(())
    }
}

impl RegionSetOriginalDetachSource<'_> {
    pub(in crate::execution_word::region_set::storage) fn selected_origin(
        &self,
        node: &RegionSetDetachNode,
    ) -> Option<&SelectedOriginalOrigin> {
        let OriginalDetachOwners::Selected(owners) = &self.owners else {
            return None;
        };
        match node.selection {
            RegionSetDetachSelection::Fragment {
                identity, object, ..
            } => owners.origins.get(&(identity, object)),
            RegionSetDetachSelection::OriginalMap {
                identity: OriginalMapAllocation::Flat(store),
                ..
            }
            | RegionSetDetachSelection::OriginalMap {
                identity:
                    OriginalMapAllocation::SelectedHamt {
                        store,
                        depth: 0,
                        leaf: None,
                        ..
                    },
                ..
            } => owners.store_origins.get(&store),
            _ => None,
        }
    }

    pub(in crate::execution_word::region_set::storage) fn selected_copy_facts(
        &self,
        node: &RegionSetDetachNode,
    ) -> Result<(usize, bool, Option<&SelectedOriginalOrigin>), RegionSetFragmentDetachRejection>
    {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        let (shell, global_fun) = match node.selection {
            RegionSetDetachSelection::OriginalMap { identity, .. } => {
                let allocation = self.maps.get(&identity).ok_or_else(invalid)?;
                let shell = allocation.prefix.len() + allocation.fields.len()
                    - usize::from(allocation.shape == FragmentObjectShape::HamtMap);
                (shell, false)
            }
            RegionSetDetachSelection::Fragment {
                identity, object, ..
            } => {
                let edge = self
                    .original_copy_fragment(identity)
                    .map_err(|_| invalid())?;
                let backing = edge.semantic_backing().map_err(|_| invalid())?;
                let mut global_fun = false;
                let shell = match node.shape {
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                        usize::try_from(
                            edge.joined_binary_semantic_view(object)
                                .map_err(|_| invalid())?
                                .flat_copy_words(),
                        )
                        .map_err(|_| invalid())?
                    }
                    FragmentObjectShape::Fun => {
                        let fun = backing.fun_projection(object).map_err(|_| invalid())?;
                        global_fun = fun.carrier == FunCarrier::GlobalExport;
                        fun.carrier
                            .literal_copy()
                            .heap_words(node.field_count)
                            .ok_or_else(invalid)?
                    }
                    FragmentObjectShape::BigInt => {
                        node.fragment_span.checked_sub(1).ok_or_else(invalid)?
                    }
                    FragmentObjectShape::Ref
                    | FragmentObjectShape::Port
                    | FragmentObjectShape::Pid => {
                        if let Some(identity) = edge
                            .joined_external_identity_semantic(object)
                            .map_err(|_| invalid())?
                        {
                            usize::try_from(identity.flat_copy_words()).map_err(|_| invalid())?
                        } else if node.shape == FragmentObjectShape::Ref {
                            let crate::vm_identity::ValidatedLocalIdentityPayload::Reference {
                                len,
                                ..
                            } = backing.identity_projection(object).map_err(|_| invalid())?
                            else {
                                return Err(invalid());
                            };
                            // The Fragment stores each ID in a full storage word.
                            // OTP's internal Ref shell packs those u32 IDs.
                            3 + usize::from(len == 5)
                        } else {
                            0
                        }
                    }
                    FragmentObjectShape::MagicRef | FragmentObjectShape::Resource => {
                        ERTS_MAGIC_REF_WORDS
                    }
                    FragmentObjectShape::HamtMap => {
                        node.fragment_span.checked_sub(1).ok_or_else(invalid)?
                    }
                    _ => node.fragment_span,
                };
                (shell, global_fun)
            }
            _ => return Err(invalid()),
        };
        Ok((shell, global_fun, self.selected_origin(node)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnedPhase {
    Owners(usize),
    Selections(usize),
    Pricing,
    Copying,
    Assemble { next: usize, copied: bool },
    Ready,
    Failed,
    Finished,
}

pub(in crate::execution_word::region_set::storage) enum SelectedOwnedAdvance {
    Pending,
    StartOutput,
    Ready,
}

/// The actual immutable input seat of the common detach operation.
/// Original inputs and source tables remain here after result extraction,
/// so existing cancellation custody retires them outside the resident loan.
pub(in crate::execution_word::region_set::storage) struct SelectedOwnedSendState {
    pub(in crate::execution_word::region_set::storage) inputs: Vec<OwnedTerm>,
    preparation: SelectedOriginalPreparation,
    all_roots: Vec<RegionSetDetachSelection>,
    compound_roots: Vec<RegionSetDetachSelection>,
    compound: Vec<bool>,
    outputs: Vec<OwnedTerm>,
    observation: Option<SelectedSendCopyObservation>,
    root_iter: Option<OwnedTermIter>,
    phase: OwnedPhase,
}

impl SelectedOwnedSendState {
    pub(in crate::execution_word::region_set::storage) fn new(
        count: usize,
        purposes: Vec<SelectedSendCopyRole>,
    ) -> Result<Self, RegionSetFragmentDetachRejection> {
        if !matches!(
            purposes.as_slice(),
            [SelectedSendCopyRole::PayloadLitopt]
                | [
                    SelectedSendCopyRole::PayloadLitopt,
                    SelectedSendCopyRole::Ordinary
                ]
        ) || count != purposes.len()
        {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        let mut all_roots = Vec::new();
        let mut compound_roots = Vec::new();
        let mut compound = Vec::new();
        let mut outputs = Vec::new();
        all_roots
            .try_reserve_exact(count)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        compound_roots
            .try_reserve_exact(count)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        compound
            .try_reserve_exact(count)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        outputs
            .try_reserve_exact(count)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        Ok(Self {
            inputs: Vec::new(),
            preparation: SelectedOriginalPreparation::new(),
            all_roots,
            compound_roots,
            compound,
            outputs,
            observation: Some(SelectedSendCopyObservation::new(purposes)?),
            root_iter: None,
            phase: OwnedPhase::Owners(0),
        })
    }

    pub(in crate::execution_word::region_set::storage) fn source(
        &self,
    ) -> RegionSetDetachSource<'_, 'static> {
        RegionSetDetachSource::Original(&self.preparation.source)
    }

    pub(in crate::execution_word::region_set::storage) fn output_roots(
        &self,
    ) -> &[RegionSetDetachSelection] {
        &self.compound_roots
    }

    pub(in crate::execution_word::region_set::storage) fn advance_one(
        &mut self,
        vm: &VmIdentityDomain,
        traversal: &mut Option<RegionSetDetachTraversal>,
        faults: RegionSetFragmentDetachFaultSelector,
    ) -> Result<SelectedOwnedAdvance, RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        match self.phase {
            OwnedPhase::Owners(next) => {
                if !self.preparation.work.is_empty() {
                    self.preparation.advance_one()?;
                } else if let Some(input) = self.inputs.get(next) {
                    if !input.can_import_into(vm) {
                        return Err(invalid());
                    }
                    self.preparation
                        .push_root(input.clone_persistent_root_for_semantics())?;
                    self.phase = OwnedPhase::Owners(next + 1);
                } else {
                    self.phase = OwnedPhase::Selections(0);
                }
            }
            OwnedPhase::Selections(next) => {
                if let Some(input) = self.inputs.get(next) {
                    let root = input.clone_persistent_root_for_semantics();
                    let source = &self.preparation.source;
                    let selection = RegionSetDetachSource::Original(source).original_projection(
                        source
                            .literal_persistent_root_projection(&root)
                            .map_err(map_original_semantic_rejection)?,
                    )?;
                    let compound = !matches!(selection, RegionSetDetachSelection::Immediate(_));
                    self.all_roots.push(selection);
                    self.compound.push(compound);
                    if compound {
                        self.compound_roots.push(selection);
                    }
                    self.phase = OwnedPhase::Selections(next + 1);
                } else {
                    let mut prepared = new_region_set_detach_traversal(
                        capture_allocator(),
                        self.inputs.len(),
                        false,
                    );
                    prepared.copy = self.observation.take();
                    *traversal = Some(prepared);
                    self.phase = OwnedPhase::Pricing;
                }
            }
            OwnedPhase::Pricing => {
                let prepared = traversal.as_mut().ok_or_else(invalid)?;
                if region_set_detach_traversal_complete(prepared) {
                    if self.preparation.requires_copy && !self.compound_roots.is_empty() {
                        self.phase = OwnedPhase::Copying;
                        return Ok(SelectedOwnedAdvance::StartOutput);
                    }
                    self.observation = prepared.copy.take();
                    self.phase = OwnedPhase::Assemble {
                        next: 0,
                        copied: false,
                    };
                } else {
                    advance_region_set_detach_traversal(
                        self.source(),
                        RegionSetDetachRootSet::Selected(&self.all_roots),
                        prepared,
                        faults,
                    )?;
                }
            }
            OwnedPhase::Assemble { next, copied } => {
                if next == self.inputs.len() {
                    if copied
                        && self
                            .root_iter
                            .as_mut()
                            .is_some_and(|roots| roots.next().is_some())
                    {
                        return Err(invalid());
                    }
                    self.phase = OwnedPhase::Ready;
                    return Ok(SelectedOwnedAdvance::Ready);
                }
                let output = if self.compound[next] {
                    if copied {
                        self.root_iter
                            .as_mut()
                            .and_then(Iterator::next)
                            .ok_or_else(invalid)?
                    } else {
                        self.inputs[next].clone()
                    }
                } else {
                    let RegionSetDetachSelection::Immediate(word) = self.all_roots[next] else {
                        return Err(invalid());
                    };
                    match word.decode().map_err(|_| invalid())? {
                        DecodedFragmentStorageWord::Small(value) => {
                            OwnedTerm::portable_small(value).map_err(|_| invalid())?
                        }
                        DecodedFragmentStorageWord::Atom(index) => OwnedTerm::portable_atom(
                            crate::atom_registry::resolve(index)
                                .ok_or_else(invalid)?
                                .atom_index()
                                .atom()
                                .clone(),
                        ),
                        DecodedFragmentStorageWord::EmptyTuple => OwnedTerm::portable_empty_tuple(),
                        DecodedFragmentStorageWord::Nil => OwnedTerm::portable_nil(),
                        _ => return Err(invalid()),
                    }
                };
                self.outputs.push(output);
                self.phase = OwnedPhase::Assemble {
                    next: next + 1,
                    copied,
                };
            }
            OwnedPhase::Copying => return Ok(SelectedOwnedAdvance::StartOutput),
            OwnedPhase::Ready => return Ok(SelectedOwnedAdvance::Ready),
            OwnedPhase::Failed | OwnedPhase::Finished => return Err(invalid()),
        }
        Ok(SelectedOwnedAdvance::Pending)
    }

    pub(in crate::execution_word::region_set::storage) fn start_assembly(
        &mut self,
        publication: &mut RegionSetFragmentDetachPublication,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        if self.phase != OwnedPhase::Copying {
            return Ok(());
        }
        self.root_iter = Some(
            publication
                .take_owned_roots()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
        );
        self.observation = publication.take_selected_send_copy_observation();
        self.phase = OwnedPhase::Assemble {
            next: 0,
            copied: true,
        };
        Ok(())
    }

    pub(in crate::execution_word::region_set::storage) fn is_copying(&self) -> bool {
        self.phase == OwnedPhase::Copying
    }

    pub(in crate::execution_word::region_set::storage) fn fail_allocation(&mut self) {
        if self.phase != OwnedPhase::Finished {
            self.phase = OwnedPhase::Failed;
        }
    }

    pub(in crate::execution_word::region_set::storage) fn take_sources(
        &mut self,
    ) -> Option<Vec<OwnedTerm>> {
        if self.phase == OwnedPhase::Finished {
            return None;
        }
        self.phase = OwnedPhase::Finished;
        Some(core::mem::take(&mut self.inputs))
    }

    pub(in crate::execution_word::region_set::storage) fn take_ready(
        &mut self,
    ) -> Option<(Vec<OwnedTerm>, SelectedSendCopyObservation)> {
        if self.phase != OwnedPhase::Ready {
            return None;
        }
        self.phase = OwnedPhase::Finished;
        Some((core::mem::take(&mut self.outputs), self.observation.take()?))
    }
}
