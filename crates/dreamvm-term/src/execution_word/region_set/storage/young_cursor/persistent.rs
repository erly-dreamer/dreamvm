//! Borrowed immutable values copied through the common nonmoving writer.

use super::*;
use crate::execution_word::fragment_lifecycle::{
    B5ExternalIdentityHandoff, JoinedFragmentBinaryProjection, SharedFragmentRoot,
};
use crate::execution_word::persistent_map::{PersistentRoot, PersistentRootProjection};
use crate::execution_word::structural_fragment::{
    FragmentBigIntSign, FragmentNumericProjection, FragmentStructuralHamtNodeKind,
    ResolvedFragmentRoot,
};
use crate::vm_identity::LocalIdentityMaterialization;

use crate::execution_word::persistent_map_store::PersistentMapStore;
use crate::otp_hamt::{OtpHamtHashChild, OtpHamtHashNode, OtpHamtHashNodeTag};

fn invalid<T>(_: T) -> YoungAllocError {
    RegionSetTermBuildRejection::OwnerStorageInvariant.into()
}

impl YoungCursor<'_> {
    pub(in crate::execution_word) fn copy_persistent_root(
        &mut self,
        root: &PersistentRoot,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.copy_persistent_root_at(root, 0)
    }

    fn copy_persistent_root_at(
        &mut self,
        root: &PersistentRoot,
        depth: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if depth == 128 {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let vm = self
            .core()
            .marker
            .current_encode_identity_domain()
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        if !root.belongs_to_vm(&vm) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        // Logical construction includes fresh cons-tail links. Its completion
        // debt survives a caught error even if each individual cell is filled.
        self.incomplete = self
            .incomplete
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let word = match root.project().map_err(invalid)? {
            PersistentRootProjection::Inline(immediate) => {
                if let Some(value) = immediate.as_small() {
                    self.small(value)?
                } else if let Some(atom) = immediate.as_atom() {
                    ExecutionWord::atom(crate::atom_registry::intern(atom.as_str()).index())
                        .map_err(invalid)?
                } else if immediate.is_nil() {
                    ExecutionWord::nil()
                } else if immediate.is_empty_tuple() {
                    ExecutionWord::empty_tuple()
                } else {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                }
            }
            PersistentRootProjection::Fragment { resolved, .. } => {
                let source = root
                    .fragment_root()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                self.copy_fragment_object(source, resolved, depth)?
            }
            PersistentRootProjection::NestedMap => {
                let edge = root
                    .nested_store_edge()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                self.copy_persistent_map(edge.store(), depth)?
            }
        };
        self.incomplete -= 1;
        Ok(word)
    }

    fn copy_fragment_word(
        &mut self,
        source: &SharedFragmentRoot,
        word: FragmentStorageWord,
        depth: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        match word.decode().map_err(invalid)? {
            DecodedFragmentStorageWord::Small(value) => self.small(value),
            DecodedFragmentStorageWord::Atom(index) => ExecutionWord::atom(index).map_err(invalid),
            DecodedFragmentStorageWord::Nil => Ok(ExecutionWord::nil()),
            DecodedFragmentStorageWord::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
            DecodedFragmentStorageWord::Local(reference) => {
                let (backing, _) = source.projection().map_err(invalid)?;
                let resolved = backing.resolve_reference(reference).map_err(invalid)?;
                self.copy_fragment_object(source, resolved, depth)
            }
            DecodedFragmentStorageWord::Header(_) => Err(invalid(())),
        }
    }

    fn copy_fragment_object(
        &mut self,
        source: &SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
        depth: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        // Only recursive nesting consumes the host stack. List spines below
        // are iterative. Deeper values keep the existing resumable importer.
        if depth == 128 {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let (backing, _) = source.projection().map_err(invalid)?;
        match resolved.shape() {
            FragmentObjectShape::Tuple => {
                let fields = backing.object_fields(resolved).map_err(invalid)?;
                self.alloc_tuple_with(fields.len(), |cursor, index| {
                    cursor.copy_fragment_word(source, fields[index], depth + 1)
                })
            }
            FragmentObjectShape::Cons => {
                let mut current = resolved;
                let mut result = ExecutionWord::nil();
                let mut previous = None;
                loop {
                    let [head, tail] = *backing.object_fields(current).map_err(invalid)? else {
                        return Err(invalid(()));
                    };
                    let head = self.copy_fragment_word(source, head, depth + 1)?;
                    let cell = self.alloc_cons(head, ExecutionWord::nil())?;
                    if let Some(previous) = previous {
                        self.link_fresh_cons_tail(previous, cell)?;
                    } else {
                        result = cell;
                    }
                    previous = Some(cell);
                    if let DecodedFragmentStorageWord::Local(reference) =
                        tail.decode().map_err(invalid)?
                    {
                        let next = backing.resolve_reference(reference).map_err(invalid)?;
                        if next.shape() == FragmentObjectShape::Cons {
                            current = next;
                            continue;
                        }
                    }
                    let tail = self.copy_fragment_word(source, tail, depth + 1)?;
                    self.link_fresh_cons_tail(cell, tail)?;
                    return Ok(result);
                }
            }
            FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                let record = match backing.numeric_projection(resolved).map_err(invalid)? {
                    FragmentNumericProjection::FloatBits(bits) => {
                        return self.alloc_float(f64::from_bits(bits));
                    }
                    FragmentNumericProjection::BigInt { sign, limbs } => {
                        let mut copied = Vec::new();
                        copied
                            .try_reserve_exact(limbs.len())
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        copied.extend(limbs.iter());
                        let sign = match sign {
                            FragmentBigIntSign::Positive => ResidentBigIntSign::Positive,
                            FragmentBigIntSign::Negative => ResidentBigIntSign::Negative,
                        };
                        ColdRecord::BigInt(
                            ResidentBigIntDescriptor::new(
                                sign,
                                finish_exact_box(copied, limbs.len())
                                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                            )
                            .map_err(invalid)?,
                        )
                    }
                };
                self.alloc_cold_record(record)
            }
            FragmentObjectShape::Ref | FragmentObjectShape::Pid | FragmentObjectShape::Port => {
                let identity = match source
                    .clone_external_identity_for_portable(resolved)
                    .map_err(invalid)?
                {
                    Some(B5ExternalIdentityHandoff::Ref(identity)) => {
                        LocalIdentityMaterialization::Ref(identity)
                    }
                    Some(B5ExternalIdentityHandoff::Pid(identity)) => {
                        LocalIdentityMaterialization::Pid(identity)
                    }
                    Some(B5ExternalIdentityHandoff::Port(identity)) => {
                        LocalIdentityMaterialization::Port(identity)
                    }
                    None => backing
                        .identity_projection(resolved)
                        .map_err(invalid)?
                        .materialize(source.vm()),
                };
                let record = match identity {
                    LocalIdentityMaterialization::Ref(identity) => {
                        ColdRecord::Ref(ResidentRefDescriptor { identity })
                    }
                    LocalIdentityMaterialization::Pid(identity) => {
                        ColdRecord::Pid(ResidentPidDescriptor { identity })
                    }
                    LocalIdentityMaterialization::Port(identity) => {
                        ColdRecord::Port(ResidentPortDescriptor { identity })
                    }
                };
                self.alloc_cold_record(record)
            }
            FragmentObjectShape::Resource => {
                let resource = source
                    .joined_resource_identity(resolved)
                    .map_err(invalid)?
                    .clone_resource();
                self.alloc_cold_record(ColdRecord::Resource(ContainedResourceDescriptor::new(
                    resource,
                )))
            }
            FragmentObjectShape::MagicRef => {
                let magic = source.joined_magic_projection(resolved).map_err(invalid)?;
                let input =
                    ResidentDescriptorInput::MagicRef(ContainedMagicRefDescriptor::deferred(
                        magic.identity.clone(),
                        magic.payload.clone(),
                    ));
                let record = ColdRecord::prepare(input, &capture_allocator()).map_err(invalid)?;
                self.alloc_cold_record(record)
            }
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                match source.joined_binary_projection(resolved).map_err(invalid)? {
                    JoinedFragmentBinaryProjection::Inline {
                        kind,
                        bit_len,
                        data,
                    } => {
                        if usize::try_from(bit_len.div_ceil(64)).ok() != Some(data.len()) {
                            return Err(invalid(()));
                        }
                        self.alloc_inline_binary_words(kind, bit_len, 2 + data.len(), |index| {
                            data[index].scalar_payload_bits()
                        })
                    }
                    JoinedFragmentBinaryProjection::Leased {
                        bit_len,
                        bit_start,
                        owner,
                        ..
                    } => {
                        let (_, generation) = self.next_cold_slot()?;
                        let word = self.alloc_cold_record(ColdRecord::BinaryLease(
                            ResidentBinaryLeaseDescriptor::from_validated_owner(
                                BinaryLeaseGeneration::Young,
                                owner.clone_exact(),
                            ),
                        ))?;
                        self.alloc_leased_binary_window(bit_len, bit_start, word, generation.get())
                    }
                }
            }
            FragmentObjectShape::FlatMap => {
                let fields = backing.object_fields(resolved).map_err(invalid)?;
                let (keys, values) = fields.split_first().ok_or_else(|| invalid(()))?;
                let keys = self.copy_fragment_word(source, *keys, depth + 1)?;
                self.alloc_flat_map(keys, values.len(), |cursor, index| {
                    cursor.copy_fragment_word(source, values[index], depth + 1)
                })
            }
            FragmentObjectShape::HamtMap => {
                if let Some(store) = source
                    .borrow_persistent_map_for_lexical(resolved)
                    .map_err(invalid)?
                {
                    self.copy_persistent_map(store, depth)
                } else {
                    self.copy_fragment_hamt(source, resolved, depth)
                }
            }
            FragmentObjectShape::Fun => {
                let fun = backing.fun_projection(resolved).map_err(invalid)?;
                let creator = match fun.creator {
                    Some(creator) => match creator.materialize(source.vm()) {
                        LocalIdentityMaterialization::Pid(pid) => Some(pid),
                        _ => return Err(invalid(())),
                    },
                    None => None,
                };
                let children = self.copy_fragment_children(source, fun.env, depth + 1)?;
                let fun = ResidentFunDescriptor {
                    module: fun.module,
                    function: fun.function,
                    creator,
                    children: ResidentChildren::new(children),
                    new_uniq: fun.new_uniq,
                    arity: fun.arity,
                    fun_label: fun.fun_label,
                    index: fun.index,
                    old_index: fun.old_index,
                    old_uniq: fun.old_uniq,
                    carrier: fun.carrier,
                };
                fun.validate_marker(&self.core().marker).map_err(invalid)?;
                let record =
                    ColdRecord::prepare(ResidentDescriptorInput::Fun(fun), &capture_allocator())
                        .map_err(invalid)?;
                self.alloc_cold_record(record)
            }
            FragmentObjectShape::NativeRecord => {
                let record = backing
                    .native_record_projection(resolved)
                    .map_err(invalid)?;
                let children =
                    self.copy_fragment_children(source, record.physical_children, depth + 1)?;
                let record = ResidentNativeRecordDescriptor::new(children).map_err(invalid)?;
                self.alloc_cold_record(ColdRecord::NativeRecord(record))
            }
        }
    }

    // This is the actual typed cold payload, not an intermediate graph plan.
    fn copy_fragment_children(
        &mut self,
        source: &SharedFragmentRoot,
        fields: &[FragmentStorageWord],
        depth: usize,
    ) -> Result<Box<[ExecutionWord]>, YoungAllocError> {
        let mut children = Vec::new();
        children
            .try_reserve_exact(fields.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for field in fields {
            children.push(self.copy_fragment_word(source, *field, depth)?);
        }
        finish_exact_box(children, fields.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation.into())
    }

    fn copy_fragment_hamt(
        &mut self,
        source: &SharedFragmentRoot,
        root: ResolvedFragmentRoot,
        depth: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let (backing, _) = source.projection().map_err(invalid)?;
        let node = backing.structural_hamt_node(root).map_err(invalid)?;
        let kind = match node.kind {
            FragmentStructuralHamtNodeKind::Head { bitmap, map_size } => {
                DirectMapAllocationKind::HamtHead { bitmap, map_size }
            }
            FragmentStructuralHamtNodeKind::Bitmap { bitmap } => {
                DirectMapAllocationKind::Bitmap { bitmap }
            }
            FragmentStructuralHamtNodeKind::Collision { pair_count } => {
                DirectMapAllocationKind::Collision {
                    entry_count: pair_count,
                }
            }
            FragmentStructuralHamtNodeKind::Leaf => DirectMapAllocationKind::Leaf,
        };
        self.alloc_copied_hamt_node(kind, |cursor, index| {
            if matches!(kind, DirectMapAllocationKind::Leaf) {
                cursor.copy_fragment_word(source, node.children[index], depth + 1)
            } else {
                let child = backing
                    .structural_hamt_child(root, index)
                    .map_err(invalid)?
                    .ok_or_else(|| invalid(()))?;
                cursor.copy_fragment_hamt(source, child, depth)
            }
        })
    }

    fn copy_persistent_map(
        &mut self,
        store: &PersistentMapStore,
        depth: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if let Some(root) = store.semantic_hash_root_node() {
            return self.copy_store_hamt(root, depth);
        }
        let len = store.len();
        if len > 32 {
            return Err(invalid(()));
        }
        let mut rows = [(ExecutionWord::nil(), ExecutionWord::nil()); 32];
        for (index, entry) in store.borrowed_entries().enumerate() {
            rows[index] = (
                self.copy_persistent_root_at(entry.key(), depth + 1)?,
                self.copy_persistent_root_at(entry.value(), depth + 1)?,
            );
        }
        // A Store enumerates hash order. Physical Flat order uses registry
        // order for its atom run and exact term order for all other keys.
        for index in 1..len {
            let mut slot = index;
            while slot > 0
                && self
                    .copied_flat_key_order(rows[slot - 1].0, rows[slot].0)?
                    .is_gt()
            {
                rows.swap(slot - 1, slot);
                slot -= 1;
            }
        }
        let keys = self.alloc_tuple_with(len, |_, index| Ok(rows[index].0))?;
        self.alloc_flat_map(keys, len, |_, index| Ok(rows[index].1))
    }

    fn copied_flat_key_order(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
    ) -> Result<core::cmp::Ordering, YoungAllocError> {
        if let (Ok(DecodedExecutionWord::Atom(left)), Ok(DecodedExecutionWord::Atom(right))) =
            (left.decode(), right.decode())
        {
            return Ok(left.cmp(&right));
        }
        let geometry = SegmentGeometry {
            descriptor: self.core().descriptor,
        };
        self.owner
            .with_owner_term_ref_pair_in(Some(&geometry), left, right, |left, right| {
                left.total_cmp(&right)
            })
            .map_err(invalid)?
            .map_err(invalid)
    }

    fn copy_store_hamt(
        &mut self,
        node: OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>,
        depth: usize,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let kind = match node.tag() {
            OtpHamtHashNodeTag::HeadBitmap { size } | OtpHamtHashNodeTag::HeadArray16 { size } => {
                DirectMapAllocationKind::HamtHead {
                    bitmap: node.physical_bitmap().ok_or_else(|| invalid(()))?,
                    map_size: size,
                }
            }
            OtpHamtHashNodeTag::Bitmap => DirectMapAllocationKind::Bitmap {
                bitmap: node.physical_bitmap().ok_or_else(|| invalid(()))?,
            },
            OtpHamtHashNodeTag::Collision { len } => {
                DirectMapAllocationKind::Collision { entry_count: len }
            }
        };
        self.alloc_copied_hamt_node(kind, |cursor, index| {
            match node.child(index).ok_or_else(|| invalid(()))? {
                OtpHamtHashChild::Entry(entry) => {
                    cursor.alloc_copied_hamt_node(DirectMapAllocationKind::Leaf, |cursor, index| {
                        cursor.copy_persistent_root_at(
                            if index == 0 {
                                entry.key()
                            } else {
                                entry.value()
                            },
                            depth + 1,
                        )
                    })
                }
                OtpHamtHashChild::Node(node) => cursor.copy_store_hamt(node, depth),
            }
        })
    }

    fn alloc_copied_hamt_node(
        &mut self,
        kind: DirectMapAllocationKind,
        mut fill: impl FnMut(&mut Self, usize) -> Result<ExecutionWord, YoungAllocError>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let (controls, count, semantic_words, shape, private): (
            usize,
            usize,
            usize,
            DirectStartShape,
            bool,
        ) = match kind {
            DirectMapAllocationKind::HamtHead { bitmap, map_size }
                if map_size > 0 && bitmap != 0 =>
            {
                (
                    3,
                    bitmap.count_ones() as usize,
                    2 + bitmap.count_ones() as usize,
                    DirectStartShape::Boxed,
                    false,
                )
            }
            DirectMapAllocationKind::Bitmap { bitmap } if bitmap != 0 => (
                2,
                bitmap.count_ones() as usize,
                1 + bitmap.count_ones() as usize,
                DirectStartShape::Boxed,
                true,
            ),
            DirectMapAllocationKind::Collision { entry_count } if entry_count >= 2 => (
                1,
                entry_count,
                1 + entry_count,
                DirectStartShape::Boxed,
                true,
            ),
            DirectMapAllocationKind::Leaf => (0, 2, 2, DirectStartShape::Cons, true),
            _ => return Err(invalid(())),
        };
        let words = controls
            .checked_add(count)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let header = match kind {
            DirectMapAllocationKind::HamtHead { .. } | DirectMapAllocationKind::Bitmap { .. } => {
                Some(
                    ObjectStorageWord::header(ObjectKind::HamtMap, (words - 1) as u64)
                        .map_err(invalid)?,
                )
            }
            DirectMapAllocationKind::Collision { .. } => {
                Some(ObjectStorageWord::header(ObjectKind::Tuple, count as u64).map_err(invalid)?)
            }
            _ => None,
        };
        let (start, word) = self.reserve(words, shape)?;
        if private {
            let metadata = DirectStartMetadata::private_map_allocation(shape, self.placement);
            self.core_mut()
                .young
                .set_start(start, metadata)
                .map_err(invalid)?;
        }
        if let Some(header) = header {
            self.core_mut().young.words[start] = header;
        }
        match kind {
            DirectMapAllocationKind::HamtHead { bitmap, map_size } => {
                self.core_mut().young.words[start + 1] =
                    ObjectStorageWord::from_raw(u64::from(bitmap));
                self.core_mut().young.words[start + 2] =
                    ObjectStorageWord::from_raw(map_size as u64);
            }
            DirectMapAllocationKind::Bitmap { bitmap } => {
                self.core_mut().young.words[start + 1] =
                    ObjectStorageWord::from_raw(u64::from(bitmap))
            }
            _ => {}
        }
        for index in 0..count {
            let child = fill(self, index)?;
            if matches!(kind, DirectMapAllocationKind::Leaf) {
                self.qualify(&[child])?;
            } else {
                self.with_source(|source| {
                    let DecodedExecutionWord::Direct(reference) =
                        child.decode().map_err(invalid)?
                    else {
                        return Err(invalid(()));
                    };
                    let coordinate = source
                        .direct_allocation_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(invalid)?;
                    let view =
                        DirectMapAllocationView::at(source, coordinate.space, coordinate.index)
                            .map_err(invalid)?
                            .ok_or_else(|| invalid(()))?;
                    if coordinate.space != DirectSpace::Young
                        || coordinate.index < self.initial.young_len
                        || !view.is_private()
                        || (matches!(kind, DirectMapAllocationKind::Collision { .. })
                            && view.kind() != DirectMapAllocationKind::Leaf)
                    {
                        return Err(invalid(()));
                    }
                    Ok(())
                })??;
            }
            self.core_mut().young.words[start + controls + index] =
                ObjectStorageWord::execution(child);
        }
        self.account(semantic_words)?;
        self.incomplete -= 1;
        Ok(word)
    }

    fn link_fresh_cons_tail(
        &mut self,
        cons: ExecutionWord,
        tail: ExecutionWord,
    ) -> Result<(), YoungAllocError> {
        self.qualify(&[tail])?;
        let DecodedExecutionWord::Direct(reference) = cons.decode().map_err(invalid)? else {
            return Err(invalid(()));
        };
        let (space, start, kind) = self
            .with_source(|source| {
                source.direct_coordinate(reference, RelocationWordLocation::Root(0))
            })?
            .map_err(invalid)?;
        if space != DirectSpace::Young
            || kind != DirectKind::Cons
            || start < self.initial.young_len
            || self
                .core()
                .young
                .start(start)
                .map_err(invalid)?
                .private_map_allocation
            || start + 2 > self.core().descriptor.young_len
        {
            return Err(invalid(()));
        }
        self.core_mut().young.words[start + 1] = ObjectStorageWord::execution(tail);
        Ok(())
    }
}
