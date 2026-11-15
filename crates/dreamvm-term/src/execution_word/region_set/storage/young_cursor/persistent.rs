//! Borrowed immutable values copied through the common nonmoving writer.

use super::*;

pub(crate) mod build;
mod decoded_map;
use build::BuildSource;

pub(in crate::execution_word::region_set::storage) mod message;
use crate::execution_word::fragment_lifecycle::{
    B5ExternalIdentityHandoff, JoinedFragmentBinaryProjection, SharedFragmentRoot,
};
use crate::execution_word::persistent_map::{PersistentRoot, PersistentRootProjection};
use crate::execution_word::persistent_map_store::PersistentMapStore;
use crate::execution_word::structural_fragment::{
    FragmentBackingV1, FragmentBigIntSign, FragmentNumericProjection,
    FragmentStructuralHamtNodeKind, FragmentStructuralMapProjection, ResolvedFragmentRoot,
};
use crate::otp_hamt::{Entry, OtpHamtHashChild, OtpHamtHashNode, OtpHamtHashNodeTag};
use crate::vm_identity::LocalIdentityMaterialization;
use smallvec::SmallVec;

fn invalid<T>(_: T) -> YoungAllocError {
    RegionSetTermBuildRejection::OwnerStorageInvariant.into()
}

#[derive(Clone, Copy)]
enum CopyValue<'a> {
    Build {
        source: BuildSource<'a>,
        depth: u32,
    },
    Message(message::MessageSource<'a>),
    Root(&'a PersistentRoot),
    Fragment {
        source: &'a SharedFragmentRoot,
        root: ResolvedFragmentRoot,
    },
    Word {
        source: &'a SharedFragmentRoot,
        word: FragmentStorageWord,
    },
    Map(&'a PersistentMapStore),
    Hamt(OtpHamtHashNode<'a, PersistentRoot, PersistentRoot>),
    Entry(&'a Entry<PersistentRoot, PersistentRoot>),
    RawHamt {
        source: &'a SharedFragmentRoot,
        root: ResolvedFragmentRoot,
    },
}

enum CopyChildren<'a> {
    Build {
        source: BuildSource<'a>,
        depth: u32,
    },
    Message {
        reader: message::MessageReader<'a>,
        fields: detach::RegionSetResidentFields,
    },
    Fragment {
        source: &'a SharedFragmentRoot,
        fields: &'a [FragmentStorageWord],
    },
    FragmentMap {
        source: &'a SharedFragmentRoot,
        map: FragmentStructuralMapProjection<'a>,
    },
    RawHamt {
        source: &'a SharedFragmentRoot,
        root: ResolvedFragmentRoot,
    },
    Flat(&'a PersistentMapStore),
    Hamt(OtpHamtHashNode<'a, PersistentRoot, PersistentRoot>),
    Entry(&'a Entry<PersistentRoot, PersistentRoot>),
}

#[derive(Clone, Copy)]
enum CopyDestination {
    DecodedMap {
        first: usize,
        pairs: usize,
    },
    List {
        word: ExecutionWord,
        first: usize,
        length: usize,
    },
    FlatHead {
        word: ExecutionWord,
        first: usize,
        pair_count: usize,
    },
    Cons {
        word: ExecutionWord,
        first: usize,
    },
    Direct {
        word: ExecutionWord,
        first: usize,
    },
    Flat {
        word: ExecutionWord,
        keys: Option<usize>,
        values: usize,
        sort: bool,
    },
    Hamt {
        word: ExecutionWord,
        first: usize,
        kind: DirectMapAllocationKind,
        semantic_words: usize,
    },
    Cold {
        word: ExecutionWord,
        slot: usize,
    },
}

struct CopyFrame<'a> {
    children: CopyChildren<'a>,
    destination: CopyDestination,
    count: usize,
    next: usize,
}

enum CopyStep<'a> {
    Value(ExecutionWord),
    Frame(CopyFrame<'a>),
}

impl<'a> CopyFrame<'a> {
    fn child(&self, cursor: &YoungCursor<'_>) -> Result<Option<CopyValue<'a>>, YoungAllocError> {
        let index = self.next;
        if index == self.count {
            return Ok(None);
        }
        Ok(Some(match &self.children {
            CopyChildren::Build { source, depth } => CopyValue::Build {
                source,
                depth: *depth,
            },
            CopyChildren::Message { reader, fields } => {
                CopyValue::Message(reader.child(cursor, *fields, index)?)
            }
            CopyChildren::Fragment { source, fields } => CopyValue::Word {
                source,
                word: fields[index],
            },
            CopyChildren::FragmentMap { source, map } => {
                let (key, value) = map.pair(index / 2).ok_or_else(|| invalid(()))?;
                CopyValue::Word {
                    source,
                    word: if index.is_multiple_of(2) { key } else { value },
                }
            }
            CopyChildren::RawHamt { source, root } => {
                let (backing, _) = source.projection().map_err(invalid)?;
                let root = backing
                    .structural_hamt_child(*root, index)
                    .map_err(invalid)?
                    .ok_or_else(|| invalid(()))?;
                CopyValue::RawHamt { source, root }
            }
            CopyChildren::Flat(store) => {
                let entry = store
                    .borrowed_entries()
                    .nth(index / 2)
                    .ok_or_else(|| invalid(()))?;
                CopyValue::Root(if index.is_multiple_of(2) {
                    entry.key()
                } else {
                    entry.value()
                })
            }
            CopyChildren::Hamt(node) => match node.child(index).ok_or_else(|| invalid(()))? {
                OtpHamtHashChild::Entry(entry) => CopyValue::Entry(entry),
                OtpHamtHashChild::Node(node) => CopyValue::Hamt(node),
            },
            CopyChildren::Entry(entry) => CopyValue::Root(if index == 0 {
                entry.key()
            } else {
                entry.value()
            }),
        }))
    }
}

impl YoungCursor<'_> {
    fn try_copy_flat_fragment_tuple(
        &mut self,
        backing: &FragmentBackingV1,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<ExecutionWord>, YoungAllocError> {
        if resolved.shape() != FragmentObjectShape::Tuple {
            return Ok(None);
        }
        let fields = backing.object_fields(resolved).map_err(invalid)?;
        if fields.is_empty() {
            return Ok(Some(ExecutionWord::empty_tuple()));
        }
        let mut elements: SmallVec<[ExecutionWord; 16]> = SmallVec::new();
        if elements.try_reserve(fields.len()).is_err() {
            return Err(RegionSetTermBuildRejection::Capacity.into());
        }
        for &field in fields {
            match field.decode().map_err(invalid)? {
                DecodedFragmentStorageWord::Small(value) => {
                    elements.push(self.small(value)?);
                }
                DecodedFragmentStorageWord::Atom(index) => {
                    elements.push(ExecutionWord::atom(index).map_err(invalid)?);
                }
                DecodedFragmentStorageWord::Nil => {
                    elements.push(ExecutionWord::nil());
                }
                DecodedFragmentStorageWord::EmptyTuple => {
                    elements.push(ExecutionWord::empty_tuple());
                }
                DecodedFragmentStorageWord::Local(_) => {
                    return Ok(None);
                }
                DecodedFragmentStorageWord::Header(_) => {
                    return Err(invalid(()));
                }
            }
        }
        let tuple = self.alloc_tuple_with(elements.len(), |_, index| Ok(elements[index]))?;
        Ok(Some(tuple))
    }

    pub(in crate::execution_word) fn copy_persistent_root(
        &mut self,
        root: &PersistentRoot,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let vm = self
            .core()
            .marker
            .current_encode_identity_domain()
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        if !root.belongs_to_vm(&vm) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        match root.project().map_err(invalid)? {
            PersistentRootProjection::Inline(immediate) => {
                if let Some(value) = immediate.as_small() {
                    self.small(value)
                } else if let Some(atom) = immediate.as_atom() {
                    ExecutionWord::atom(crate::atom_registry::intern(atom.as_str()).index())
                        .map_err(invalid)
                } else if immediate.is_nil() {
                    Ok(ExecutionWord::nil())
                } else if immediate.is_empty_tuple() {
                    Ok(ExecutionWord::empty_tuple())
                } else {
                    Err(invalid(()))
                }
            }
            PersistentRootProjection::Fragment { backing, resolved } => {
                if let Some(word) = self.try_copy_flat_fragment_tuple(backing, resolved)? {
                    return Ok(word);
                }
                let source = root.fragment_root().ok_or_else(|| invalid(()))?;
                self.copy_cursor_value(CopyValue::Fragment {
                    source,
                    root: resolved,
                })
            }
            PersistentRootProjection::NestedMap => {
                let edge = root.nested_store_edge().ok_or_else(|| invalid(()))?;
                self.copy_cursor_value(CopyValue::Map(edge.store()))
            }
        }
    }

    pub(in crate::execution_word) fn copy_fragment_word(
        &mut self,
        source: &SharedFragmentRoot,
        word: FragmentStorageWord,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.copy_cursor_value(CopyValue::Word { source, word })
    }

    pub(in crate::execution_word) fn copy_owned_term(
        &mut self,
        term: &crate::OwnedTerm,
    ) -> Result<ExecutionWord, YoungAllocError> {
        use crate::execution_word::fragment_lifecycle::OwnedTermStorage;
        match &term.storage {
            OwnedTermStorage::Inline(immediate) => {
                if let Some(value) = immediate.as_small() {
                    self.small(value)
                } else if let Some(atom) = immediate.as_atom() {
                    ExecutionWord::atom(crate::atom_registry::intern(atom.as_str()).index())
                        .map_err(invalid)
                } else if immediate.is_nil() {
                    Ok(ExecutionWord::nil())
                } else if immediate.is_empty_tuple() {
                    Ok(ExecutionWord::empty_tuple())
                } else {
                    Err(invalid(()))
                }
            }
            OwnedTermStorage::FragmentRoot(source) => {
                let vm = self
                    .core()
                    .marker
                    .current_encode_identity_domain()
                    .map_err(RegionSetTermBuildRejection::TermDomain)?;
                if !source.belongs_to_vm(&vm) {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                }
                let (backing, root) = source.projection().map_err(invalid)?;
                if let Some(word) = self.try_copy_flat_fragment_tuple(backing, root)? {
                    return Ok(word);
                }
                self.copy_cursor_value(CopyValue::Fragment { source, root })
            }
            OwnedTermStorage::PersistentTermValue(source) => {
                let vm = self
                    .core()
                    .marker
                    .current_encode_identity_domain()
                    .map_err(RegionSetTermBuildRejection::TermDomain)?;
                if !source.root.belongs_to_vm(&vm) {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                }
                let (backing, root) = source.root.projection().map_err(invalid)?;
                if let Some(word) = self.try_copy_flat_fragment_tuple(backing, root)? {
                    return Ok(word);
                }
                self.copy_cursor_value(CopyValue::Fragment {
                    source: &source.root,
                    root,
                })
            }
            OwnedTermStorage::PersistentMap(edge) => {
                self.copy_cursor_value(CopyValue::Map(edge.store()))
            }
        }
    }

    /// Copy one slice of owned bucket objects into a proper list under this cursor.
    ///
    /// # Errors
    /// Refuses an invalid object graph or insufficient young tail.
    #[doc(hidden)]
    pub fn copy_owned_bucket(
        &mut self,
        objects: &[crate::OwnedTerm],
    ) -> Result<ExecutionWord, YoungAllocError> {
        let mut list = ExecutionWord::nil();
        for object in objects.iter().rev() {
            let word = self.copy_owned_term(object)?;
            list = self.alloc_cons(word, list)?;
        }
        Ok(list)
    }

    /// Copy the element at 0-based `element_index` of `objects` without copying
    /// surrounding tuple fields. Returns `Ok(None)` when any object is not a
    /// tuple large enough for `element_index` or when `single` sees multiple objects.
    ///
    /// # Errors
    /// Refuses an invalid object graph or insufficient young tail.
    #[doc(hidden)]
    pub fn copy_owned_tuple_element(
        &mut self,
        objects: &[crate::OwnedTerm],
        element_index: usize,
        single: bool,
    ) -> Result<Option<ExecutionWord>, YoungAllocError> {
        use crate::execution_word::structural_fragment::FragmentObjectShape;

        if objects.is_empty() || (single && objects.len() != 1) {
            return Ok(None);
        }
        for object in objects {
            let Some(source) = object.storage.fragment_root() else {
                return Ok(None);
            };
            let (backing, resolved) = source
                .projection()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            if resolved.shape() != FragmentObjectShape::Tuple {
                return Ok(None);
            }
            let fields = backing
                .object_fields(resolved)
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            if element_index >= fields.len() {
                return Ok(None);
            }
        }
        fn element_of(
            object: &crate::OwnedTerm,
            element_index: usize,
        ) -> Result<(&SharedFragmentRoot, FragmentStorageWord), YoungAllocError> {
            let source = object
                .storage
                .fragment_root()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let (backing, resolved) = source
                .projection()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let fields = backing
                .object_fields(resolved)
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            Ok((source, fields[element_index]))
        }
        if single {
            let (source, word) = element_of(&objects[0], element_index)?;
            return self.copy_fragment_word(source, word).map(Some);
        }
        let mut list = ExecutionWord::nil();
        for object in objects.iter().rev() {
            let (source, element_word) = element_of(object, element_index)?;
            let word = self.copy_fragment_word(source, element_word)?;
            list = self.alloc_cons(word, list)?;
        }
        Ok(Some(list))
    }

    #[inline]
    fn copy_cursor_value(
        &mut self,
        value: CopyValue<'_>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        // A rejected child keeps the original logical build uncommittable.
        self.incomplete = self
            .incomplete
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        match self.begin_persistent_copy(value)? {
            CopyStep::Value(word) => {
                self.incomplete -= 1;
                Ok(word)
            }
            CopyStep::Frame(frame) => self.copy_cursor_frame(frame),
        }
    }

    // Keep the traversal bank out of leaf-only copying without changing its
    // inline capacity or the shared compound writer.
    #[inline(never)]
    fn copy_cursor_frame(
        &mut self,
        frame: CopyFrame<'_>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let Some(mut value) = frame.child(self)? else {
            let word = self.finish_persistent_frame(frame)?;
            self.incomplete -= 1;
            return Ok(word);
        };
        let mut frames = SmallVec::<[CopyFrame<'_>; 16]>::new();
        frames.push(frame);
        loop {
            let mut word = match self.begin_persistent_copy(value)? {
                CopyStep::Value(word) => word,
                CopyStep::Frame(frame) => {
                    // Reuse the same continuation along a list spine. Only
                    // nested heads need another frame or traversal allocation.
                    if let Some(parent) = frames.last_mut()
                        && parent.next == 1
                        && let CopyDestination::Cons {
                            word: original,
                            first: previous,
                        } = parent.destination
                        && let CopyDestination::Cons { word: next, first } = frame.destination
                    {
                        if !matches!(frame.children, CopyChildren::Build { .. }) {
                            self.qualify(&[next])?;
                        } else {
                            debug_assert!(self.qualify(&[next]).is_ok());
                        }
                        self.core_mut().young.words[previous + 1] =
                            ObjectStorageWord::execution(next);
                        parent.children = frame.children;
                        parent.destination = CopyDestination::Cons {
                            word: original,
                            first,
                        };
                        parent.next = 0;
                        value = parent.child(self)?.ok_or_else(|| invalid(()))?;
                        continue;
                    }
                    if let Some(child) = frame.child(self)? {
                        frames
                            .try_reserve(1)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        frames.push(frame);
                        value = child;
                        continue;
                    }
                    self.finish_persistent_frame(frame)?
                }
            };
            loop {
                let Some(parent) = frames.last_mut() else {
                    self.incomplete -= 1;
                    return Ok(word);
                };
                self.write_persistent_child(parent, word)?;
                parent.next += 1;
                if let Some(child) = parent.child(self)? {
                    value = child;
                    break;
                }
                let frame = frames.pop().expect("the original frame remains present");
                word = self.finish_persistent_frame(frame)?;
            }
        }
    }

    fn begin_persistent_copy<'a>(
        &mut self,
        mut value: CopyValue<'a>,
    ) -> Result<CopyStep<'a>, YoungAllocError> {
        loop {
            match value {
                CopyValue::Build { source, depth } => {
                    return self.begin_stream_build(source, depth);
                }
                CopyValue::Message(source) => return source.begin(self),
                CopyValue::Root(root) => {
                    let vm = self
                        .core()
                        .marker
                        .current_encode_identity_domain()
                        .map_err(RegionSetTermBuildRejection::TermDomain)?;
                    if !root.belongs_to_vm(&vm) {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
                    }
                    match root.project().map_err(invalid)? {
                        PersistentRootProjection::Inline(immediate) => {
                            let word = if let Some(value) = immediate.as_small() {
                                self.small(value)?
                            } else if let Some(atom) = immediate.as_atom() {
                                ExecutionWord::atom(
                                    crate::atom_registry::intern(atom.as_str()).index(),
                                )
                                .map_err(invalid)?
                            } else if immediate.is_nil() {
                                ExecutionWord::nil()
                            } else if immediate.is_empty_tuple() {
                                ExecutionWord::empty_tuple()
                            } else {
                                return Err(invalid(()));
                            };
                            return Ok(CopyStep::Value(word));
                        }
                        PersistentRootProjection::Fragment { backing, resolved } => {
                            if let Some(word) =
                                self.try_copy_flat_fragment_tuple(backing, resolved)?
                            {
                                return Ok(CopyStep::Value(word));
                            }
                            value = CopyValue::Fragment {
                                source: root.fragment_root().ok_or_else(|| invalid(()))?,
                                root: resolved,
                            };
                        }
                        PersistentRootProjection::NestedMap => {
                            value = CopyValue::Map(
                                root.nested_store_edge().ok_or_else(|| invalid(()))?.store(),
                            );
                        }
                    }
                }
                CopyValue::Word { source, word } => match word.decode().map_err(invalid)? {
                    DecodedFragmentStorageWord::Small(value) => {
                        return self.small(value).map(CopyStep::Value);
                    }
                    DecodedFragmentStorageWord::Atom(index) => {
                        return ExecutionWord::atom(index)
                            .map(CopyStep::Value)
                            .map_err(invalid);
                    }
                    DecodedFragmentStorageWord::Nil => {
                        return Ok(CopyStep::Value(ExecutionWord::nil()));
                    }
                    DecodedFragmentStorageWord::EmptyTuple => {
                        return Ok(CopyStep::Value(ExecutionWord::empty_tuple()));
                    }
                    DecodedFragmentStorageWord::Local(reference) => {
                        let (backing, _) = source.projection().map_err(invalid)?;
                        value = CopyValue::Fragment {
                            source,
                            root: backing.resolve_reference(reference).map_err(invalid)?,
                        };
                    }
                    DecodedFragmentStorageWord::Header(_) => return Err(invalid(())),
                },
                CopyValue::Fragment { source, root } => {
                    let (backing, _) = source.projection().map_err(invalid)?;
                    if let Some(word) = self.try_copy_flat_fragment_tuple(backing, root)? {
                        return Ok(CopyStep::Value(word));
                    }
                    let (children, destination, count) = match root.shape() {
                        FragmentObjectShape::Tuple | FragmentObjectShape::Cons => {
                            let fields = backing.object_fields(root).map_err(invalid)?;
                            let word = if root.shape() == FragmentObjectShape::Tuple {
                                self.alloc_tuple_with(
                                    fields.len(),
                                    |_, _| Ok(ExecutionWord::nil()),
                                )?
                            } else {
                                if fields.len() != 2 {
                                    return Err(invalid(()));
                                }
                                self.alloc_cons(ExecutionWord::nil(), ExecutionWord::nil())?
                            };
                            if fields.is_empty() {
                                return Ok(CopyStep::Value(word));
                            }
                            let start = self.fresh_copy_index(word)?;
                            let first =
                                start + usize::from(root.shape() == FragmentObjectShape::Tuple);
                            (
                                CopyChildren::Fragment { source, fields },
                                if root.shape() == FragmentObjectShape::Cons {
                                    CopyDestination::Cons { word, first }
                                } else {
                                    CopyDestination::Direct { word, first }
                                },
                                fields.len(),
                            )
                        }
                        FragmentObjectShape::FlatMap => {
                            let map = backing.structural_map_projection(root).map_err(invalid)?;
                            let count = map.pair_count();
                            let destination = self.begin_copied_flat_map(count, false)?;
                            (
                                CopyChildren::FragmentMap { source, map },
                                destination,
                                2 * count,
                            )
                        }
                        FragmentObjectShape::HamtMap => {
                            value = match source
                                .borrow_persistent_map_for_lexical(root)
                                .map_err(invalid)?
                            {
                                Some(store) => CopyValue::Map(store),
                                None => CopyValue::RawHamt { source, root },
                            };
                            continue;
                        }
                        FragmentObjectShape::Fun => {
                            let fun = backing.fun_projection(root).map_err(invalid)?;
                            let creator = match fun.creator {
                                Some(creator) => match creator.materialize(source.vm()) {
                                    LocalIdentityMaterialization::Pid(pid) => Some(pid),
                                    _ => return Err(invalid(())),
                                },
                                None => None,
                            };
                            let children = self.copied_children_payload(fun.env.len())?;
                            let record = ResidentFunDescriptor {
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
                            record
                                .validate_marker(&self.core().marker)
                                .map_err(invalid)?;
                            let record = ColdRecord::prepare(
                                ResidentDescriptorInput::Fun(record),
                                &capture_allocator(),
                            )
                            .map_err(invalid)?;
                            let word = self.alloc_cold_record(record)?;
                            (
                                CopyChildren::Fragment {
                                    source,
                                    fields: fun.env,
                                },
                                self.copied_cold_destination(word)?,
                                fun.env.len(),
                            )
                        }
                        FragmentObjectShape::NativeRecord => {
                            let record = backing.native_record_projection(root).map_err(invalid)?;
                            let fields = record.physical_children;
                            let children = self.copied_children_payload(fields.len())?;
                            let record =
                                ResidentNativeRecordDescriptor::new(children).map_err(invalid)?;
                            let word = self.alloc_cold_record(ColdRecord::NativeRecord(record))?;
                            (
                                CopyChildren::Fragment { source, fields },
                                self.copied_cold_destination(word)?,
                                fields.len(),
                            )
                        }
                        _ => return self.copy_fragment_leaf(source, root).map(CopyStep::Value),
                    };
                    return Ok(CopyStep::Frame(CopyFrame {
                        children,
                        destination,
                        count,
                        next: 0,
                    }));
                }
                CopyValue::Map(store) => {
                    if let Some(node) = store.semantic_hash_root_node() {
                        value = CopyValue::Hamt(node);
                        continue;
                    }
                    let destination = self.begin_copied_flat_map(store.len(), true)?;
                    return Ok(CopyStep::Frame(CopyFrame {
                        children: CopyChildren::Flat(store),
                        destination,
                        count: 2 * store.len(),
                        next: 0,
                    }));
                }
                CopyValue::Hamt(node) => {
                    let kind = match node.tag() {
                        OtpHamtHashNodeTag::HeadBitmap { size }
                        | OtpHamtHashNodeTag::HeadArray16 { size } => {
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
                    let destination = self.begin_copied_hamt_node(kind)?;
                    return Ok(CopyStep::Frame(CopyFrame {
                        children: CopyChildren::Hamt(node),
                        destination,
                        count: node.child_count(),
                        next: 0,
                    }));
                }
                CopyValue::Entry(entry) => {
                    let destination = self.begin_copied_hamt_node(DirectMapAllocationKind::Leaf)?;
                    return Ok(CopyStep::Frame(CopyFrame {
                        children: CopyChildren::Entry(entry),
                        destination,
                        count: 2,
                        next: 0,
                    }));
                }
                CopyValue::RawHamt { source, root } => {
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
                    let destination = self.begin_copied_hamt_node(kind)?;
                    let children = if matches!(kind, DirectMapAllocationKind::Leaf) {
                        CopyChildren::Fragment {
                            source,
                            fields: node.children,
                        }
                    } else {
                        CopyChildren::RawHamt { source, root }
                    };
                    return Ok(CopyStep::Frame(CopyFrame {
                        children,
                        destination,
                        count: node.children.len(),
                        next: 0,
                    }));
                }
            }
        }
    }

    fn fresh_copy_index(&self, word: ExecutionWord) -> Result<usize, YoungAllocError> {
        self.with_source(|source| {
            let DecodedExecutionWord::Direct(reference) = word.decode().map_err(invalid)? else {
                return Err(invalid(()));
            };
            let coordinate = source
                .direct_allocation_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(invalid)?;
            if coordinate.space != DirectSpace::Young || coordinate.index < self.initial.young_len {
                return Err(invalid(()));
            }
            Ok(coordinate.index)
        })?
    }

    fn begin_copied_flat_map(
        &mut self,
        len: usize,
        sort: bool,
    ) -> Result<CopyDestination, YoungAllocError> {
        if len > 32 {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let keys = self.alloc_tuple_with(len, |_, _| Ok(ExecutionWord::nil()))?;
        let word = self.alloc_flat_map(keys, len, |_, _| Ok(ExecutionWord::nil()))?;
        Ok(CopyDestination::Flat {
            word,
            keys: if len == 0 {
                None
            } else {
                Some(self.fresh_copy_index(keys)? + 1)
            },
            values: self.fresh_copy_index(word)? + 3,
            sort,
        })
    }

    // This allocation is the actual cold descriptor payload. Children replace
    // initialized nils in place, under the complete logical copy reservation.
    fn copied_children_payload(&self, len: usize) -> Result<Box<[ExecutionWord]>, YoungAllocError> {
        let mut children = Vec::new();
        children
            .try_reserve_exact(len)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        children.resize(len, ExecutionWord::nil());
        finish_exact_box(children, len).map_err(|_| RegionSetTermBuildRejection::Allocation.into())
    }

    fn copied_cold_destination(
        &self,
        word: ExecutionWord,
    ) -> Result<CopyDestination, YoungAllocError> {
        let DecodedExecutionWord::External(reference) = word.decode().map_err(invalid)? else {
            return Err(invalid(()));
        };
        Ok(CopyDestination::Cold {
            word,
            slot: reference.owner_slot() as usize - 1,
        })
    }

    fn write_persistent_child(
        &mut self,
        frame: &CopyFrame<'_>,
        child: ExecutionWord,
    ) -> Result<(), YoungAllocError> {
        if let CopyDestination::Hamt { kind, .. } = frame.destination
            && !matches!(kind, DirectMapAllocationKind::Leaf)
        {
            let retained = match &frame.children {
                CopyChildren::Message { reader, fields } => {
                    reader.retains_private_child(self, *fields, frame.next, child)?
                }
                _ => false,
            };
            if !retained {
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
        } else if !matches!(frame.children, CopyChildren::Build { .. }) {
            self.qualify(&[child])?;
        } else {
            debug_assert!(self.qualify(&[child]).is_ok());
        }
        let index = frame.next;
        if let CopyDestination::FlatHead { pair_count, .. } = frame.destination
            && index == 0
            && self
                .with_term_ref(child, |term| term.tuple_arity())?
                .map_err(invalid)?
                != Some(pair_count)
        {
            return Err(invalid(()));
        }
        match frame.destination {
            CopyDestination::List { first, length, .. } => {
                let slot = if index == length {
                    first + 2 * length - 1
                } else {
                    first + 2 * index
                };
                self.core_mut().young.words[slot] = ObjectStorageWord::execution(child);
            }
            CopyDestination::DecodedMap { first, .. }
            | CopyDestination::FlatHead { first, .. }
            | CopyDestination::Cons { first, .. }
            | CopyDestination::Direct { first, .. }
            | CopyDestination::Hamt { first, .. } => {
                self.core_mut().young.words[first + index] = ObjectStorageWord::execution(child);
            }
            CopyDestination::Flat { keys, values, .. } => {
                let slot = if index.is_multiple_of(2) {
                    keys.ok_or_else(|| invalid(()))? + index / 2
                } else {
                    values + index / 2
                };
                self.core_mut().young.words[slot] = ObjectStorageWord::execution(child);
            }
            CopyDestination::Cold { slot, .. } => match &mut self.core_mut().cold[slot].record {
                ColdRecord::Fun(record) => record.children.slots[index] = child,
                ColdRecord::NativeRecord(record) => record.children.slots[index] = child,
                ColdRecord::MatchContext(record) if index == 0 => record.source = child,
                _ => return Err(invalid(())),
            },
        }
        Ok(())
    }

    fn finish_persistent_frame(
        &mut self,
        frame: CopyFrame<'_>,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let source = match frame.children {
            CopyChildren::Build { source, .. } => Some(source),
            _ => None,
        };
        match frame.destination {
            CopyDestination::DecodedMap { first, pairs } => {
                self.finish_decoded_map(first, pairs, source.ok_or_else(|| invalid(()))?)
            }
            CopyDestination::FlatHead {
                word, pair_count, ..
            } => {
                self.account(pair_count + 3)?;
                self.incomplete -= 1;
                Ok(word)
            }
            CopyDestination::Flat {
                word,
                keys,
                values,
                sort,
            } => {
                if let Some(keys) = keys
                    && sort
                {
                    for index in 1..frame.count / 2 {
                        let mut slot = index;
                        while slot > 0 {
                            let left = self.core().young.words[keys + slot - 1]
                                .decode_execution()
                                .map_err(invalid)?;
                            let right = self.core().young.words[keys + slot]
                                .decode_execution()
                                .map_err(invalid)?;
                            if !self.copied_flat_key_order(left, right)?.is_gt() {
                                break;
                            }
                            self.core_mut()
                                .young
                                .words
                                .swap(keys + slot - 1, keys + slot);
                            self.core_mut()
                                .young
                                .words
                                .swap(values + slot - 1, values + slot);
                            slot -= 1;
                        }
                    }
                }
                if let (Some(keys), Some(source)) = (keys, source) {
                    for index in 1..frame.count / 2 {
                        let left = self.core().young.words[keys + index - 1]
                            .decode_execution()
                            .map_err(invalid)?;
                        let right = self.core().young.words[keys + index]
                            .decode_execution()
                            .map_err(invalid)?;
                        if self.copied_flat_key_order(left, right)?.is_eq() {
                            return Err(source.borrow_mut().duplicate_map_key());
                        }
                    }
                }
                Ok(word)
            }
            CopyDestination::Hamt {
                word,
                semantic_words,
                ..
            } => {
                self.account(semantic_words)?;
                self.incomplete -= 1;
                Ok(word)
            }
            CopyDestination::List { word, .. }
            | CopyDestination::Cons { word, .. }
            | CopyDestination::Cold { word, .. }
            | CopyDestination::Direct { word, .. } => Ok(word),
        }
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
        self.decoded_key_order(left, right)
    }

    fn begin_copied_hamt_node(
        &mut self,
        kind: DirectMapAllocationKind,
    ) -> Result<CopyDestination, YoungAllocError> {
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
        Ok(CopyDestination::Hamt {
            word,
            first: start + controls,
            kind,
            semantic_words,
        })
    }

    fn copy_fragment_leaf(
        &mut self,
        source: &SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let (backing, _) = source.projection().map_err(invalid)?;
        match resolved.shape() {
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
                    None => {
                        if !source.vm().same_vm(&self.core().vm) {
                            return Err(RegionSetTermBuildRejection::RefIdentity.into());
                        }
                        let payload = backing.identity_projection(resolved).map_err(invalid)?;
                        match payload {
                            crate::vm_identity::ValidatedLocalIdentityPayload::Reference {
                                ..
                            } => {
                                return self
                                    .alloc_local_ref(LocalRefPayload::from_validated(payload)?);
                            }
                            crate::vm_identity::ValidatedLocalIdentityPayload::Pid {
                                id,
                                serial,
                            } => {
                                return ExecutionWord::local_pid(id, serial).map_err(invalid);
                            }
                            _ => payload.materialize(source.vm()),
                        }
                    }
                };
                let record = match identity {
                    LocalIdentityMaterialization::Ref(identity) => {
                        return self.alloc_reference(&identity);
                    }
                    LocalIdentityMaterialization::Pid(identity) => {
                        return self.alloc_pid(&identity);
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
                let record = ColdRecord::prepare(
                    ResidentDescriptorInput::Resource(ContainedResourceDescriptor::new(resource)),
                    &capture_allocator(),
                )
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                self.alloc_cold_record(record)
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
                        let word = self.alloc_binary_lease(
                            ResidentBinaryLeaseDescriptor::from_validated_owner(
                                BinaryLeaseGeneration::Young,
                                owner.clone_exact(),
                            ),
                        )?;
                        self.alloc_leased_binary_window(bit_len, bit_start, word, generation.get())
                    }
                }
            }
            _ => Err(invalid(())),
        }
    }
}
