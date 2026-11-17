//! Compact single-box transport for small tree-shaped cross-scheduler messages.
//!
//! Ordinary cross-scheduler messages (`{Pid, Msg}`, `{'$gen_call', {Pid, Ref}, Req}`,
//! `{Ref, Reply}`, small maps and inline binaries) need no literal-area,
//! leased binary, fun, bignum, or external-node carriers. Packing bounded trees
//! into one `OriginAllocator`-attributed box avoids `Fragment` sealing, alias
//! memoization, `Vec<OwnedTerm>` role allocation, and receiver atom re-interning
//! while preserving exact BEAM semantics, reference events, and copy pricing.

#![forbid(unsafe_code)]

use core::fmt;

use super::local_ref::LocalRefPayload;
use super::*;

const MAX_PORTABLE_SMALL_NODES: usize = 24;
const MAX_PORTABLE_SMALL_CHILDREN: usize = 24;
const MAX_PORTABLE_SMALL_REFS: usize = 4;
const MAX_PORTABLE_SMALL_COPY_WORDS: usize = 128;

#[derive(Clone, Copy, Debug)]
enum PortableSmallNode {
    Nil,
    EmptyTuple,
    Small(i64),
    Atom(u32),
    LocalPid { id: u32, serial: u32 },
    FloatBits(u64),
    LocalRef(u8),
    Cons { head: u8, tail: u8 },
    Tuple { child_offset: u8, arity: u8 },
    FlatMap { child_offset: u8, pair_count: u8 },
    Binary { byte_offset: u8, byte_len: u8 },
}

#[derive(Clone, Copy)]
pub(super) struct PortableSmallTreePlan {
    nodes: [PortableSmallNode; MAX_PORTABLE_SMALL_NODES],
    child_indices: [u8; MAX_PORTABLE_SMALL_CHILDREN],
    refs: [LocalRefPayload; MAX_PORTABLE_SMALL_REFS],
    bytes: [u8; 64],
    byte_len: u8,
    node_len: u8,
    child_len: u8,
    ref_len: u8,
    root: u8,
    pub(super) physical_words: u8,
    pub(super) semantic_words: u8,
    pub(super) constructed_objects: u8,
}

#[derive(Clone)]
struct PortableSmallMessageInner {
    vm: crate::VmIdentityDomain,
    plan: PortableSmallTreePlan,
}

impl core::ops::Deref for PortableSmallMessageInner {
    type Target = PortableSmallTreePlan;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.plan
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum InlineSmallKind {
    Scalar = 0,
    Tuple2Nil = 1,
    Tuple2EmptyTuple = 2,
    Tuple2SmallI32 = 3,
    Tuple2Atom = 4,
    Tuple2LocalPidLow = 5,
    ConsNil = 6,
    ConsEmptyTuple = 7,
    ConsSmallI32 = 8,
    ConsAtom = 9,
    ConsLocalPidLow = 10,
}

impl InlineSmallKind {
    #[inline]
    const fn copy_words(self) -> usize {
        match self {
            Self::Scalar => 0,
            Self::Tuple2Nil
            | Self::Tuple2EmptyTuple
            | Self::Tuple2SmallI32
            | Self::Tuple2Atom
            | Self::Tuple2LocalPidLow => 3,
            Self::ConsNil
            | Self::ConsEmptyTuple
            | Self::ConsSmallI32
            | Self::ConsAtom
            | Self::ConsLocalPidLow => 2,
        }
    }

    #[inline]
    const fn is_cons(self) -> bool {
        matches!(
            self,
            Self::ConsNil
                | Self::ConsEmptyTuple
                | Self::ConsSmallI32
                | Self::ConsAtom
                | Self::ConsLocalPidLow
        )
    }

    #[inline]
    const fn has_second_local_pid(self) -> bool {
        matches!(self, Self::Tuple2LocalPidLow | Self::ConsLocalPidLow)
    }

    #[inline]
    fn decode_second_word(self, second_bits: u32) -> Option<ExecutionWord> {
        match self {
            Self::Scalar => None,
            Self::Tuple2Nil | Self::ConsNil => Some(ExecutionWord::nil()),
            Self::Tuple2EmptyTuple | Self::ConsEmptyTuple => Some(ExecutionWord::empty_tuple()),
            Self::Tuple2SmallI32 | Self::ConsSmallI32 => {
                ExecutionWord::small(i64::from(second_bits.cast_signed())).ok()
            }
            Self::Tuple2Atom | Self::ConsAtom => ExecutionWord::atom(second_bits).ok(),
            Self::Tuple2LocalPidLow | Self::ConsLocalPidLow => {
                let id = second_bits & 0x00ff_ffff;
                let serial = second_bits >> 24;
                ExecutionWord::local_pid(id, serial).ok()
            }
        }
    }
}

enum PortableSmallStorage {
    Inline {
        vm: Option<crate::VmIdentityDomain>,
        first: ExecutionWord,
        second_bits: u32,
        kind: InlineSmallKind,
    },
    Boxed(ControlBox<PortableSmallMessageInner>),
}

/// Destination-neutral carrier for small tree-shaped same-VM messages.
///
/// Scalar immediates and 2-element immediate pairs (`{Tag, Reply}`, `{Pid, Msg}`,
/// `[H | T]`) live inline (`<= 24 B`) with zero `OriginAllocator` heap allocation;
/// larger trees spill to one compact `ControlBox`.
#[doc(hidden)]
pub struct PortableSmallMessage {
    storage: PortableSmallStorage,
}

const _: () = assert!(
    core::mem::size_of::<PortableSmallMessage>() <= 24,
    "PortableSmallMessage must fit inline within StagedEntry (<= 136 B)"
);

impl fmt::Debug for PortableSmallMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.storage {
            PortableSmallStorage::Inline { kind, .. } => {
                let words = kind.copy_words();
                let node_len = if words == 0 { 1_u8 } else { 3_u8 };
                f.debug_struct("PortableSmallMessage")
                    .field("node_len", &node_len)
                    .field("physical_words", &words)
                    .field("semantic_words", &words)
                    .finish()
            }
            PortableSmallStorage::Boxed(inner) => f
                .debug_struct("PortableSmallMessage")
                .field("node_len", &inner.node_len)
                .field("physical_words", &inner.physical_words)
                .field("semantic_words", &inner.semantic_words)
                .finish(),
        }
    }
}

#[derive(Clone, Copy)]
enum DetachFrame {
    Visit(ExecutionWord),
    FinishCons,
    FinishTuple { arity: u8 },
    FinishFlatMap { pair_count: u8 },
}

#[derive(Clone, Copy)]
enum PreparedNodeEncoding {
    FlatMap {
        header: ObjectStorageWord,
        child_offset: u8,
        pair_count: u8,
    },
    Binary {
        header: ObjectStorageWord,
        byte_offset: u8,
        byte_len: u8,
    },
    Immediate(ExecutionWord),
    Float {
        header: ObjectStorageWord,
        bits: u64,
    },
    LocalRef {
        words: [ObjectStorageWord; 4],
        physical_words: u8,
    },
    Cons {
        head: u8,
        tail: u8,
    },
    Tuple {
        header: ObjectStorageWord,
        child_offset: u8,
        arity: u8,
    },
}

impl PortableSmallMessage {
    /// Exact OTP `PayloadLitopt` copied-word price for this message.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn copy_words(&self) -> usize {
        match &self.storage {
            PortableSmallStorage::Inline { kind, .. } => kind.copy_words(),
            PortableSmallStorage::Boxed(inner) => usize::from(inner.semantic_words),
        }
    }

    fn build_immediate_word_into<'build>(
        vm: Option<&crate::VmIdentityDomain>,
        word: ExecutionWord,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match word
            .decode()
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
        {
            DecodedExecutionWord::Nil => builder.nil(),
            DecodedExecutionWord::EmptyTuple => builder.tuple(&[]),
            DecodedExecutionWord::Small(value) => builder.small(value),
            DecodedExecutionWord::Atom(index) => {
                let entry = crate::atom_registry::resolve(index)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                builder.atom(entry.atom_index().atom().clone())
            }
            DecodedExecutionWord::LocalPid { id, serial } => {
                let vm = vm.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                builder.pid(Pid::from_internal(vm.clone(), id, serial))
            }
            _ => Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        }
    }

    /// Stage this message into an existing `TermBuilder` for cold fallback or
    /// deferred mailbox materialization.
    #[doc(hidden)]
    pub fn build_into<'build>(
        &self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let inner = match &self.storage {
            PortableSmallStorage::Inline {
                vm,
                first,
                second_bits,
                kind,
            } => {
                let vm_ref = vm.as_ref();
                if matches!(kind, InlineSmallKind::Scalar) {
                    return Self::build_immediate_word_into(vm_ref, *first, builder);
                }
                let second_word = kind
                    .decode_second_word(*second_bits)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                builder.reserve_graph(3, 2)?;
                let left = Self::build_immediate_word_into(vm_ref, *first, builder)?;
                let right = Self::build_immediate_word_into(vm_ref, second_word, builder)?;
                return if kind.is_cons() {
                    builder.cons(left, right)
                } else {
                    builder.tuple(&[left, right])
                };
            }
            PortableSmallStorage::Boxed(inner) => &**inner,
        };
        let node_len = usize::from(inner.node_len);
        if node_len == 0 || node_len > MAX_PORTABLE_SMALL_NODES {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        if node_len > 1 {
            builder.reserve_graph(node_len, node_len)?;
        }
        let mut built: [Option<BuiltTerm<'build>>; MAX_PORTABLE_SMALL_NODES] =
            [None; MAX_PORTABLE_SMALL_NODES];
        let mut tuple_scratch: Vec<BuiltTerm<'build>> = Vec::new();
        let mut map_keys = [false; MAX_PORTABLE_SMALL_NODES];
        for node in &inner.nodes[..node_len] {
            if let PortableSmallNode::FlatMap {
                child_offset,
                pair_count,
            } = *node
                && pair_count > 0
            {
                map_keys[usize::from(inner.child_indices[usize::from(child_offset)])] = true;
            }
        }
        for idx in 0..node_len {
            // The map constructor owns its keys header. Building a separate
            // tuple would leave an unreachable node in the sealed recipe.
            if map_keys[idx] {
                continue;
            }
            let handle = match inner.nodes[idx] {
                PortableSmallNode::Nil => builder.nil()?,
                PortableSmallNode::EmptyTuple => builder.tuple(&[])?,
                PortableSmallNode::Small(value) => builder.small(value)?,
                PortableSmallNode::Atom(index) => {
                    let entry = crate::atom_registry::resolve(index)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    builder.atom(entry.atom_index().atom().clone())?
                }
                PortableSmallNode::LocalPid { id, serial } => {
                    builder.pid(Pid::from_internal(inner.vm.clone(), id, serial))?
                }
                PortableSmallNode::FloatBits(bits) => builder.float(f64::from_bits(bits))?,
                PortableSmallNode::LocalRef(ref_idx) => {
                    let ref_idx = usize::from(ref_idx);
                    if ref_idx >= usize::from(inner.ref_len) {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let payload = inner.refs[ref_idx];
                    builder.reference(Ref::from_internal(inner.vm.clone(), payload.ids()))?
                }
                PortableSmallNode::Binary {
                    byte_offset,
                    byte_len,
                } => {
                    let start = usize::from(byte_offset);
                    let end = start + usize::from(byte_len);
                    let bytes = inner
                        .bytes
                        .get(start..end)
                        .filter(|_| end <= usize::from(inner.byte_len))
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let mut owned = Vec::new();
                    owned
                        .try_reserve_exact(bytes.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    owned.extend_from_slice(bytes);
                    builder.binary(OwnedBinaryBytes::from_vec(owned))?
                }
                PortableSmallNode::FlatMap {
                    child_offset,
                    pair_count,
                } => {
                    let offset = usize::from(child_offset);
                    let len = usize::from(pair_count);
                    let children = inner
                        .child_indices
                        .get(offset..offset + len + 1)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let keys = match inner.nodes[usize::from(children[0])] {
                        PortableSmallNode::EmptyTuple if len == 0 => &[][..],
                        PortableSmallNode::Tuple {
                            child_offset,
                            arity,
                        } if usize::from(arity) == len => {
                            let offset = usize::from(child_offset);
                            &inner.child_indices[offset..offset + len]
                        }
                        _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
                    };
                    let mut pairs = Vec::new();
                    pairs
                        .try_reserve_exact(len)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    for (key, value) in keys.iter().zip(&children[1..]) {
                        pairs.push((
                            built[usize::from(*key)]
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            built[usize::from(*value)]
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        ));
                    }
                    builder.canonical_map_from_destination_ordered_roots(&pairs)?
                }
                PortableSmallNode::Cons { head, tail } => {
                    let head = built
                        .get(usize::from(head))
                        .and_then(|slot| *slot)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let tail = built
                        .get(usize::from(tail))
                        .and_then(|slot| *slot)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    builder.cons(head, tail)?
                }
                PortableSmallNode::Tuple {
                    child_offset,
                    arity,
                } => {
                    let start = usize::from(child_offset);
                    let len = usize::from(arity);
                    let end = start
                        .checked_add(len)
                        .filter(|end| *end <= usize::from(inner.child_len))
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    if tuple_scratch.capacity() < len {
                        tuple_scratch
                            .try_reserve(len - tuple_scratch.capacity())
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    }
                    tuple_scratch.clear();
                    for child_node in inner.child_indices[start..end].iter().copied() {
                        let field = built
                            .get(usize::from(child_node))
                            .and_then(|slot| *slot)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        tuple_scratch.push(field);
                    }
                    builder.tuple(&tuple_scratch)?
                }
            };
            built[idx] = Some(handle);
        }
        built
            .get(usize::from(inner.root))
            .and_then(|slot| *slot)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)
    }

    /// Materialize this portable message into a standalone rootless build plan.
    #[doc(hidden)]
    pub fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let result = self.build_into(builder)?;
            builder.select_result(result)
        })
    }
}

#[inline(always)]
fn write_young_direct_metadata(
    core: &mut RegionSetCore,
    start: usize,
    words: usize,
    shape: DirectStartShape,
    kind: DirectKind,
    placement: HeapObjectPlacement,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    let pointer = core
        .young
        .pointer(start)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let word = ExecutionWord::direct(pointer, kind)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let end = start + words;
    let start_bits = DirectStartMetadata::allocated(shape, placement).bits();
    let byte_idx = start / 2;
    if words == 2 {
        if start.is_multiple_of(2) {
            core.young.starts[byte_idx] = 0x10 | start_bits;
        } else {
            core.young.starts[byte_idx] = (core.young.starts[byte_idx] & 0x0f) | (start_bits << 4);
            core.young.starts[byte_idx + 1] = (core.young.starts[byte_idx + 1] & 0xf0) | 0x01;
        }
    } else if words == 3 {
        if start.is_multiple_of(2) {
            core.young.starts[byte_idx] = 0x10 | start_bits;
            core.young.starts[byte_idx + 1] = (core.young.starts[byte_idx + 1] & 0xf0) | 0x01;
        } else {
            core.young.starts[byte_idx] = (core.young.starts[byte_idx] & 0x0f) | (start_bits << 4);
            core.young.starts[byte_idx + 1] = 0x11;
        }
    } else {
        core.young
            .set_start(start, DirectStartMetadata::allocated(shape, placement))
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.young
            .fill_starts(
                start + 1,
                end,
                DirectStartMetadata::heap(DirectStartShape::Interior),
            )
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    }
    Ok(word)
}

#[inline]
fn is_valid_immediate_word(word: ExecutionWord) -> bool {
    match word.decode() {
        Ok(
            DecodedExecutionWord::Nil
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Small(_),
        ) => true,
        Ok(DecodedExecutionWord::Atom(index)) => crate::atom_registry::resolve(index).is_some(),
        Ok(DecodedExecutionWord::LocalPid { id, .. }) => id < (1 << 28),
        _ => false,
    }
}

#[inline]
fn word_is_local_pid(word: ExecutionWord) -> bool {
    matches!(word.decode(), Ok(DecodedExecutionWord::LocalPid { .. }))
}

#[inline]
fn inline_vm_if_needed(
    vm: &crate::VmIdentityDomain,
    first: ExecutionWord,
    kind: InlineSmallKind,
) -> Option<crate::VmIdentityDomain> {
    if word_is_local_pid(first) || kind.has_second_local_pid() {
        Some(vm.clone())
    } else {
        None
    }
}

#[inline]
fn is_boxed_empty_tuple(source: &LiveB5Source<'_>, word: ExecutionWord) -> bool {
    let Ok(DecodedExecutionWord::Direct(reference)) = word.decode() else {
        return false;
    };
    let Ok((space, start, DirectKind::Boxed)) =
        source.direct_coordinate(reference, RelocationWordLocation::Root(0))
    else {
        return false;
    };
    let Ok(None) = DirectMapAllocationView::at(source, space, start) else {
        return false;
    };
    let Ok(raw_word) = source.word(space, start) else {
        return false;
    };
    let Ok(ObjectStorageControl::Header(header)) = raw_word.decode_control() else {
        return false;
    };
    header.kind() == ObjectKind::Tuple
        && header.payload_words() == 0
        && matches!(
            collection::direct_object_end(source, space, start),
            Ok(end) if end == start + 1
        )
}

#[inline]
fn try_normalize_first_word(
    source: &LiveB5Source<'_>,
    word: ExecutionWord,
) -> Option<ExecutionWord> {
    if is_valid_immediate_word(word) {
        Some(word)
    } else if is_boxed_empty_tuple(source, word) {
        Some(ExecutionWord::empty_tuple())
    } else {
        None
    }
}

#[inline]
fn try_encode_compact_second(
    source: &LiveB5Source<'_>,
    word: ExecutionWord,
    is_cons: bool,
) -> Option<(InlineSmallKind, u32)> {
    match word.decode().ok()? {
        DecodedExecutionWord::Nil => Some((
            if is_cons {
                InlineSmallKind::ConsNil
            } else {
                InlineSmallKind::Tuple2Nil
            },
            0,
        )),
        DecodedExecutionWord::EmptyTuple => Some((
            if is_cons {
                InlineSmallKind::ConsEmptyTuple
            } else {
                InlineSmallKind::Tuple2EmptyTuple
            },
            0,
        )),
        DecodedExecutionWord::Small(value) => {
            let v32 = i32::try_from(value).ok()?;
            Some((
                if is_cons {
                    InlineSmallKind::ConsSmallI32
                } else {
                    InlineSmallKind::Tuple2SmallI32
                },
                v32.cast_unsigned(),
            ))
        }
        DecodedExecutionWord::Atom(index) => {
            crate::atom_registry::resolve(index)?;
            Some((
                if is_cons {
                    InlineSmallKind::ConsAtom
                } else {
                    InlineSmallKind::Tuple2Atom
                },
                index,
            ))
        }
        DecodedExecutionWord::LocalPid { id, serial } if id < (1 << 24) && serial < (1 << 8) => {
            Some((
                if is_cons {
                    InlineSmallKind::ConsLocalPidLow
                } else {
                    InlineSmallKind::Tuple2LocalPidLow
                },
                id | (serial << 24),
            ))
        }
        DecodedExecutionWord::Direct(_) if is_boxed_empty_tuple(source, word) => Some((
            if is_cons {
                InlineSmallKind::ConsEmptyTuple
            } else {
                InlineSmallKind::Tuple2EmptyTuple
            },
            0,
        )),
        _ => None,
    }
}

impl RegionSetOwner {
    /// Detach a small tree-shaped message into an inline carrier or one compact box.
    ///
    /// Returns `None` for non-tree (DAG-aliased) graphs, graphs exceeding 24
    /// nodes, or terms containing large maps, leased binaries, bignums, funs, ports, magic
    /// references, external identities, or literal-area objects so the caller
    /// falls back cleanly to the general cohort detach session.
    #[doc(hidden)]
    pub fn try_detach_portable_small_message(
        &self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
    ) -> Option<PortableSmallMessage> {
        self.validate_term_publication(lease).ok()?;
        if is_valid_immediate_word(root) {
            let core = self.core.as_deref()?;
            core.validate_geometry().ok()?;
            return Some(PortableSmallMessage {
                storage: PortableSmallStorage::Inline {
                    vm: inline_vm_if_needed(&core.vm, root, InlineSmallKind::Scalar),
                    first: root,
                    second_bits: 0,
                    kind: InlineSmallKind::Scalar,
                },
            });
        }

        let source = LiveB5Source::open(self).ok()?;

        if let Ok(DecodedExecutionWord::Direct(reference)) = root.decode()
            && let Ok((space, start, kind)) =
                source.direct_coordinate(reference, RelocationWordLocation::Root(0))
            && DirectMapAllocationView::at(&source, space, start)
                .ok()?
                .is_none()
            && let Ok(end) = collection::direct_object_end(&source, space, start)
        {
            if kind == DirectKind::Cons && end == start + 2 {
                let head = source.word(space, start).ok()?.decode_execution().ok()?;
                let tail = source
                    .word(space, start + 1)
                    .ok()?
                    .decode_execution()
                    .ok()?;
                if let (Some(first), Some((inline_kind, second_bits))) = (
                    try_normalize_first_word(&source, head),
                    try_encode_compact_second(&source, tail, true),
                ) {
                    return Some(PortableSmallMessage {
                        storage: PortableSmallStorage::Inline {
                            vm: inline_vm_if_needed(&source.core.vm, first, inline_kind),
                            first,
                            second_bits,
                            kind: inline_kind,
                        },
                    });
                }
            } else if kind == DirectKind::Boxed
                && let Ok(ObjectStorageControl::Header(header)) =
                    source.word(space, start).ok()?.decode_control()
                && header.kind() == ObjectKind::Tuple
            {
                let arity = header.payload_words();
                if arity == 0 && end == start + 1 {
                    return Some(PortableSmallMessage {
                        storage: PortableSmallStorage::Inline {
                            vm: None,
                            first: ExecutionWord::empty_tuple(),
                            second_bits: 0,
                            kind: InlineSmallKind::Scalar,
                        },
                    });
                }
                if arity == 2 && end == start + 3 {
                    let f0 = source
                        .word(space, start + 1)
                        .ok()?
                        .decode_execution()
                        .ok()?;
                    let f1 = source
                        .word(space, start + 2)
                        .ok()?
                        .decode_execution()
                        .ok()?;
                    if let (Some(first), Some((inline_kind, second_bits))) = (
                        try_normalize_first_word(&source, f0),
                        try_encode_compact_second(&source, f1, false),
                    ) {
                        return Some(PortableSmallMessage {
                            storage: PortableSmallStorage::Inline {
                                vm: inline_vm_if_needed(&source.core.vm, first, inline_kind),
                                first,
                                second_bits,
                                kind: inline_kind,
                            },
                        });
                    }
                }
            }
        }

        let plan = try_build_portable_small_tree_plan(&source, root)?;
        let inner = ControlBox::try_new_in(
            PortableSmallMessageInner {
                vm: source.core.vm.clone(),
                plan,
            },
            allocator_api2::alloc::Global,
        )
        .ok()?;
        Some(PortableSmallMessage {
            storage: PortableSmallStorage::Boxed(inner),
        })
    }

    /// Install a small message into the vacant Young tail without moving roots.
    ///
    /// Heap and Fragment placement share the same physical fit check. Immediates
    /// need neither storage nor a Fragment slot. A capacity miss returns
    /// `Ok(None)` before reserving a slot, retaining the original message for
    /// complete-root moving installation through `prepare_plan`.
    ///
    /// # Errors
    /// Returns a domain, storage, span-allocation or slot-reservation refusal
    /// before writing the tail. The caller retains the portable source.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "publication carries independent placement, binary accounting, reservation and reference-event loans"
    )]
    pub fn try_install_portable_small_message_with_fragment_slot(
        &mut self,
        lease: &SchedulerTermLease,
        message: &PortableSmallMessage,
        allocation: Option<RegionSetIncomingMessageAllocation>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<Option<RegionSetTermBuildCommit>, RegionSetFragmentInstallFailure> {
        let reject = |rejection| RegionSetFragmentInstallFailure {
            rejection,
            retirement_incident: false,
        };
        let reject_build = |error| {
            reject(map_fragment_install_rejection(
                map_term_build_fragment_rejection(error),
            ))
        };
        self.validate_term_publication(lease)
            .map_err(|error| reject(RegionSetFragmentInstallRejection::TermDomain(error)))?;
        let core = self
            .core
            .as_deref_mut()
            .ok_or_else(|| reject(RegionSetFragmentInstallRejection::OwnerStorageInvariant))?;
        let (source_vm, physical_words, constructed_objects) = match &message.storage {
            PortableSmallStorage::Inline { vm, kind, .. } => (
                vm.as_ref(),
                kind.copy_words(),
                usize::from(kind.copy_words() > 0),
            ),
            PortableSmallStorage::Boxed(inner) => (
                Some(&inner.vm),
                usize::from(inner.physical_words),
                usize::from(inner.constructed_objects),
            ),
        };
        if source_vm.is_some_and(|vm| !core.vm.same_vm(vm)) {
            return Err(reject(RegionSetFragmentInstallRejection::SourceVmMismatch));
        }
        core.validate_geometry()
            .map_err(|_| reject(RegionSetFragmentInstallRejection::OwnerStorageInvariant))?;
        let semantic_words = message.copy_words();
        let placement = allocation.map_or(HeapObjectPlacement::Fragment, |alloc| {
            alloc.placement(Some(semantic_words))
        });
        let start = core.descriptor.young_len;
        let Some(end) = start.checked_add(physical_words) else {
            return Ok(None);
        };
        if end > core.descriptor.young_capacity
            || (physical_words > 0 && !collection::direct_tail_fits(core.descriptor, end))
        {
            return Ok(None);
        }
        let prepared_tree = match &message.storage {
            PortableSmallStorage::Boxed(inner) => Some(
                prepare_portable_small_tree(&inner.plan)
                    .ok_or_else(|| reject(RegionSetFragmentInstallRejection::InvalidSource))?,
            ),
            _ => None,
        };
        let inline_second = match &message.storage {
            PortableSmallStorage::Inline {
                kind, second_bits, ..
            } if physical_words > 0 => Some(
                kind.decode_second_word(*second_bits)
                    .ok_or_else(|| reject(RegionSetFragmentInstallRejection::InvalidSource))?,
            ),
            _ => None,
        };
        let fragment_words = if placement == HeapObjectPlacement::Fragment {
            semantic_words
        } else {
            0
        };
        let physical_fragment_words = core
            .descriptor
            .young_fragment_words
            .checked_add(if placement == HeapObjectPlacement::Fragment {
                physical_words
            } else {
                0
            })
            .ok_or_else(|| reject(RegionSetFragmentInstallRejection::Capacity))?;
        let fragment_span = if fragment_words > 0 {
            Some(
                RegionSetLiteralAreaFragmentSpan::from_committed_tail(
                    core.marker.generation(),
                    core.layout_generation,
                    start,
                    end,
                    BuildVec::new_in(capture_allocator()).into_boxed_slice(),
                )
                .map_err(reject_build)?,
            )
        } else {
            None
        };
        if fragment_span.is_some() {
            reserve_fragment_slot().map_err(reject_build)?;
        }
        let exported_root = match &message.storage {
            PortableSmallStorage::Inline { first, kind, .. } => {
                if physical_words == 0 {
                    *first
                } else {
                    let second = inline_second.ok_or_else(|| {
                        reject(RegionSetFragmentInstallRejection::OwnerStorageInvariant)
                    })?;
                    let (shape, direct_kind) = if kind.is_cons() {
                        core.young.words[start] = ObjectStorageWord::execution(*first);
                        core.young.words[start + 1] = ObjectStorageWord::execution(second);
                        (DirectStartShape::Cons, DirectKind::Cons)
                    } else {
                        core.young.words[start] = ObjectStorageWord::header(ObjectKind::Tuple, 2)
                            .map_err(|_| {
                            reject(RegionSetFragmentInstallRejection::OwnerStorageInvariant)
                        })?;
                        core.young.words[start + 1] = ObjectStorageWord::execution(*first);
                        core.young.words[start + 2] = ObjectStorageWord::execution(second);
                        (DirectStartShape::Boxed, DirectKind::Boxed)
                    };
                    let word = write_young_direct_metadata(
                        core,
                        start,
                        physical_words,
                        shape,
                        direct_kind,
                        placement,
                    )
                    .map_err(reject_build)?;
                    core.descriptor.young_len = end;
                    core.add_heap_word_stock(RegionSetHeapWordObservation {
                        young_words: semantic_words,
                        young_fragment_words: fragment_words,
                        ..RegionSetHeapWordObservation::default()
                    });
                    word
                }
            }
            PortableSmallStorage::Boxed(inner) => {
                match write_portable_small_tree_into_core(
                    &inner.plan,
                    prepared_tree.as_ref().ok_or_else(|| {
                        reject(RegionSetFragmentInstallRejection::OwnerStorageInvariant)
                    })?,
                    core,
                    start..end,
                    placement,
                    ref_events,
                ) {
                    Ok(word) => word,
                    Err(()) => {
                        return Err(reject(
                            RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                        ));
                    }
                }
            }
        };
        core.descriptor.young_fragment_words = physical_fragment_words;
        Ok(Some(RegionSetTermBuildCommit {
            cohort_outputs: None,
            rewritten_existing_roots: None,
            exported_root,
            constructed_objects,
            constructed_words: physical_words,
            allocation_words: semantic_words,
            fragment_words,
            fragment_span,
            replacement_young_binary_words: binary_vheap_base.young_binary_words,
            replacement_old_binary_words: binary_vheap_base.old_binary_words,
            retirement_incident: false,
        }))
    }
}

pub(super) fn try_build_portable_small_tree_plan(
    source: &LiveB5Source<'_>,
    root: ExecutionWord,
) -> Option<PortableSmallTreePlan> {
    let mut nodes = [PortableSmallNode::Nil; MAX_PORTABLE_SMALL_NODES];
    let mut child_indices = [0u8; MAX_PORTABLE_SMALL_CHILDREN];
    let mut refs = [LocalRefPayload::EMPTY; MAX_PORTABLE_SMALL_REFS];
    let mut node_len = 0usize;
    let mut child_len = 0usize;
    let mut ref_len = 0usize;
    let mut bytes = [0u8; 64];
    let mut byte_len = 0usize;
    let mut physical_words = 0usize;
    let mut semantic_words = 0usize;
    let mut constructed_objects = 0usize;

    let mut visited_direct = [0u64; MAX_PORTABLE_SMALL_NODES];
    let mut visited_len = 0usize;

    let mut stack = [DetachFrame::FinishCons; MAX_PORTABLE_SMALL_NODES * 2 + 1];
    let mut stack_len = 1usize;
    stack[0] = DetachFrame::Visit(root);

    let mut val_stack = [0u8; MAX_PORTABLE_SMALL_NODES];
    let mut val_len = 0usize;

    while stack_len > 0 {
        stack_len -= 1;
        match stack[stack_len] {
            DetachFrame::Visit(word) => match word.decode().ok()? {
                DecodedExecutionWord::Nil => {
                    if node_len >= MAX_PORTABLE_SMALL_NODES || val_len >= MAX_PORTABLE_SMALL_NODES {
                        return None;
                    }
                    nodes[node_len] = PortableSmallNode::Nil;
                    val_stack[val_len] = node_len as u8;
                    node_len += 1;
                    val_len += 1;
                }
                DecodedExecutionWord::EmptyTuple => {
                    if node_len >= MAX_PORTABLE_SMALL_NODES || val_len >= MAX_PORTABLE_SMALL_NODES {
                        return None;
                    }
                    nodes[node_len] = PortableSmallNode::EmptyTuple;
                    val_stack[val_len] = node_len as u8;
                    node_len += 1;
                    val_len += 1;
                }
                DecodedExecutionWord::Small(value) => {
                    if node_len >= MAX_PORTABLE_SMALL_NODES || val_len >= MAX_PORTABLE_SMALL_NODES {
                        return None;
                    }
                    nodes[node_len] = PortableSmallNode::Small(value);
                    val_stack[val_len] = node_len as u8;
                    node_len += 1;
                    val_len += 1;
                }
                DecodedExecutionWord::Atom(index) => {
                    if node_len >= MAX_PORTABLE_SMALL_NODES
                        || val_len >= MAX_PORTABLE_SMALL_NODES
                        || crate::atom_registry::resolve(index).is_none()
                    {
                        return None;
                    }
                    nodes[node_len] = PortableSmallNode::Atom(index);
                    val_stack[val_len] = node_len as u8;
                    node_len += 1;
                    val_len += 1;
                }
                DecodedExecutionWord::LocalPid { id, serial } => {
                    if id >= (1 << 28)
                        || node_len >= MAX_PORTABLE_SMALL_NODES
                        || val_len >= MAX_PORTABLE_SMALL_NODES
                    {
                        return None;
                    }
                    nodes[node_len] = PortableSmallNode::LocalPid { id, serial };
                    val_stack[val_len] = node_len as u8;
                    node_len += 1;
                    val_len += 1;
                }
                DecodedExecutionWord::Direct(reference) => {
                    let (space, start, kind) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .ok()?;
                    let space_bit = match space {
                        DirectSpace::Young => 0u64,
                        DirectSpace::Old => 1u64 << 63,
                    };
                    let visit_key = space_bit | (u64::try_from(start).ok()?);
                    if visited_direct[..visited_len].contains(&visit_key)
                        || visited_len >= MAX_PORTABLE_SMALL_NODES
                    {
                        return None;
                    }
                    visited_direct[visited_len] = visit_key;
                    visited_len += 1;

                    if let Some(map) = DirectMapAllocationView::at(source, space, start).ok()? {
                        let DirectMapAllocationKind::FlatMap { pair_count } = map.kind() else {
                            return None;
                        };
                        if pair_count > 8
                            || kind != DirectKind::Boxed
                            || collection::direct_object_end(source, space, start).ok()?
                                != map.end()
                        {
                            return None;
                        }
                        let keys = source
                            .word(space, start + 2)
                            .ok()?
                            .decode_execution()
                            .ok()?;
                        // Literal keys have zero PayloadLitopt price. Keep those
                        // maps on the literal-aware cohort path rather than
                        // materializing and charging their shared keys tuple.
                        if pair_count == 0 {
                            if keys != ExecutionWord::empty_tuple()
                                && !is_boxed_empty_tuple(source, keys)
                            {
                                return None;
                            }
                        } else {
                            let DecodedExecutionWord::Direct(reference) = keys.decode().ok()?
                            else {
                                return None;
                            };
                            let (key_space, key_start, DirectKind::Boxed) = source
                                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                                .ok()?
                            else {
                                return None;
                            };
                            let ObjectStorageControl::Header(header) = source
                                .word(key_space, key_start)
                                .ok()?
                                .decode_control()
                                .ok()?
                            else {
                                return None;
                            };
                            if header.kind() != ObjectKind::Tuple
                                || header.payload_words() != pair_count as u64
                            {
                                return None;
                            }
                        }
                        physical_words = physical_words.checked_add(pair_count + 3)?;
                        semantic_words = semantic_words.checked_add(pair_count + 3)?;
                        constructed_objects = constructed_objects.checked_add(1)?;
                        if physical_words > MAX_PORTABLE_SMALL_COPY_WORDS
                            || semantic_words > MAX_PORTABLE_SMALL_COPY_WORDS
                            || stack_len + pair_count + 2 > stack.len()
                        {
                            return None;
                        }
                        stack[stack_len] = DetachFrame::FinishFlatMap {
                            pair_count: pair_count as u8,
                        };
                        stack_len += 1;
                        for field in (2..pair_count + 3).rev() {
                            stack[stack_len] = DetachFrame::Visit(
                                source
                                    .word(space, start + field)
                                    .ok()?
                                    .decode_execution()
                                    .ok()?,
                            );
                            stack_len += 1;
                        }
                        continue;
                    }
                    let end = collection::direct_object_end(source, space, start).ok()?;
                    if kind == DirectKind::Cons {
                        if end != start + 2 {
                            return None;
                        }
                        physical_words = physical_words.checked_add(2)?;
                        semantic_words = semantic_words.checked_add(2)?;
                        constructed_objects = constructed_objects.checked_add(1)?;
                        if physical_words > MAX_PORTABLE_SMALL_COPY_WORDS
                            || semantic_words > MAX_PORTABLE_SMALL_COPY_WORDS
                            || stack_len + 3 > stack.len()
                        {
                            return None;
                        }
                        let head = source.word(space, start).ok()?.decode_execution().ok()?;
                        let tail = source
                            .word(space, start + 1)
                            .ok()?
                            .decode_execution()
                            .ok()?;
                        stack[stack_len] = DetachFrame::FinishCons;
                        stack[stack_len + 1] = DetachFrame::Visit(tail);
                        stack[stack_len + 2] = DetachFrame::Visit(head);
                        stack_len += 3;
                    } else {
                        let ObjectStorageControl::Header(header) =
                            source.word(space, start).ok()?.decode_control().ok()?
                        else {
                            return None;
                        };
                        match header.kind() {
                            ObjectKind::Binary => {
                                let window =
                                    source.validate_binary_window(space, start, header).ok()?;
                                let len = usize::try_from(window.bit_len / 8).ok()?;
                                if source.word(space, start + 1).ok()?.raw() != BINARY_WINDOW_INLINE
                                    || byte_len.checked_add(len)? > bytes.len()
                                    || node_len >= MAX_PORTABLE_SMALL_NODES
                                    || val_len >= MAX_PORTABLE_SMALL_NODES
                                {
                                    return None;
                                }
                                let data_words = len.div_ceil(8);
                                physical_words = physical_words.checked_add(3 + data_words)?;
                                semantic_words = semantic_words.checked_add(2 + data_words)?;
                                constructed_objects = constructed_objects.checked_add(1)?;
                                if physical_words > MAX_PORTABLE_SMALL_COPY_WORDS
                                    || semantic_words > MAX_PORTABLE_SMALL_COPY_WORDS
                                {
                                    return None;
                                }
                                for index in 0..len {
                                    let raw = source.word(space, start + 3 + index / 8).ok()?.raw();
                                    bytes[byte_len + index] = raw.to_be_bytes()[index % 8];
                                }
                                nodes[node_len] = PortableSmallNode::Binary {
                                    byte_offset: byte_len as u8,
                                    byte_len: len as u8,
                                };
                                byte_len += len;
                                val_stack[val_len] = node_len as u8;
                                node_len += 1;
                                val_len += 1;
                            }
                            ObjectKind::Float => {
                                let bits = source.direct_float_bits(space, start, header).ok()?;
                                physical_words = physical_words.checked_add(2)?;
                                semantic_words = semantic_words.checked_add(2)?;
                                constructed_objects = constructed_objects.checked_add(1)?;
                                if physical_words > MAX_PORTABLE_SMALL_COPY_WORDS
                                    || semantic_words > MAX_PORTABLE_SMALL_COPY_WORDS
                                    || node_len >= MAX_PORTABLE_SMALL_NODES
                                    || val_len >= MAX_PORTABLE_SMALL_NODES
                                {
                                    return None;
                                }
                                nodes[node_len] = PortableSmallNode::FloatBits(bits);
                                val_stack[val_len] = node_len as u8;
                                node_len += 1;
                                val_len += 1;
                            }
                            ObjectKind::Ref => {
                                if ref_len >= MAX_PORTABLE_SMALL_REFS
                                    || node_len >= MAX_PORTABLE_SMALL_NODES
                                    || val_len >= MAX_PORTABLE_SMALL_NODES
                                {
                                    return None;
                                }
                                let payload =
                                    source.direct_ref_payload(space, start, header).ok()?;
                                physical_words =
                                    physical_words.checked_add(payload.physical_words())?;
                                semantic_words =
                                    semantic_words.checked_add(payload.semantic_words())?;
                                constructed_objects = constructed_objects.checked_add(1)?;
                                if physical_words > MAX_PORTABLE_SMALL_COPY_WORDS
                                    || semantic_words > MAX_PORTABLE_SMALL_COPY_WORDS
                                {
                                    return None;
                                }
                                refs[ref_len] = payload;
                                nodes[node_len] = PortableSmallNode::LocalRef(ref_len as u8);
                                val_stack[val_len] = node_len as u8;
                                ref_len += 1;
                                node_len += 1;
                                val_len += 1;
                            }
                            ObjectKind::Tuple => {
                                let arity = usize::try_from(header.payload_words()).ok()?;
                                if start.checked_add(arity)?.checked_add(1)? != end {
                                    return None;
                                }
                                if arity == 0 {
                                    if node_len >= MAX_PORTABLE_SMALL_NODES
                                        || val_len >= MAX_PORTABLE_SMALL_NODES
                                    {
                                        return None;
                                    }
                                    nodes[node_len] = PortableSmallNode::EmptyTuple;
                                    val_stack[val_len] = node_len as u8;
                                    node_len += 1;
                                    val_len += 1;
                                } else {
                                    if arity > MAX_PORTABLE_SMALL_CHILDREN
                                        || stack_len + 1 + arity > stack.len()
                                    {
                                        return None;
                                    }
                                    physical_words = physical_words.checked_add(arity + 1)?;
                                    semantic_words = semantic_words.checked_add(arity + 1)?;
                                    constructed_objects = constructed_objects.checked_add(1)?;
                                    if physical_words > MAX_PORTABLE_SMALL_COPY_WORDS
                                        || semantic_words > MAX_PORTABLE_SMALL_COPY_WORDS
                                    {
                                        return None;
                                    }
                                    stack[stack_len] = DetachFrame::FinishTuple {
                                        arity: u8::try_from(arity).ok()?,
                                    };
                                    stack_len += 1;
                                    for field_idx in (0..arity).rev() {
                                        let child = source
                                            .word(space, start + 1 + field_idx)
                                            .ok()?
                                            .decode_execution()
                                            .ok()?;
                                        stack[stack_len] = DetachFrame::Visit(child);
                                        stack_len += 1;
                                    }
                                }
                            }
                            _ => return None,
                        }
                    }
                }
                DecodedExecutionWord::External(_) | DecodedExecutionWord::NonValue => {
                    return None;
                }
            },
            DetachFrame::FinishCons => {
                if val_len < 2 || node_len >= MAX_PORTABLE_SMALL_NODES {
                    return None;
                }
                let tail = val_stack[val_len - 1];
                let head = val_stack[val_len - 2];
                val_len -= 2;
                nodes[node_len] = PortableSmallNode::Cons { head, tail };
                val_stack[val_len] = node_len as u8;
                node_len += 1;
                val_len += 1;
            }
            frame @ (DetachFrame::FinishTuple { .. } | DetachFrame::FinishFlatMap { .. }) => {
                let len = match frame {
                    DetachFrame::FinishTuple { arity } => usize::from(arity),
                    DetachFrame::FinishFlatMap { pair_count } => usize::from(pair_count) + 1,
                    _ => unreachable!(),
                };
                if val_len < len
                    || node_len >= MAX_PORTABLE_SMALL_NODES
                    || child_len + len > MAX_PORTABLE_SMALL_CHILDREN
                {
                    return None;
                }
                let child_offset = child_len as u8;
                let base = val_len - len;
                child_indices[child_len..child_len + len]
                    .copy_from_slice(&val_stack[base..val_len]);
                child_len += len;
                val_len = base;
                nodes[node_len] = match frame {
                    DetachFrame::FinishTuple { arity } => PortableSmallNode::Tuple {
                        child_offset,
                        arity,
                    },
                    DetachFrame::FinishFlatMap { pair_count } => {
                        // The keys header is physical storage of the map, not
                        // another constructed semantic object.
                        if pair_count > 0 {
                            constructed_objects = constructed_objects.checked_sub(1)?;
                        }
                        PortableSmallNode::FlatMap {
                            child_offset,
                            pair_count,
                        }
                    }
                    _ => unreachable!(),
                };
                val_stack[val_len] = node_len as u8;
                node_len += 1;
                val_len += 1;
            }
        }
    }

    if val_len != 1 || node_len == 0 {
        return None;
    }
    let root_idx = val_stack[0];
    Some(PortableSmallTreePlan {
        nodes,
        child_indices,
        refs,
        bytes,
        byte_len: u8::try_from(byte_len).ok()?,
        node_len: u8::try_from(node_len).ok()?,
        child_len: u8::try_from(child_len).ok()?,
        ref_len: u8::try_from(ref_len).ok()?,
        root: root_idx,
        physical_words: u8::try_from(physical_words).ok()?,
        semantic_words: u8::try_from(semantic_words).ok()?,
        constructed_objects: u8::try_from(constructed_objects).ok()?,
    })
}

fn prepare_portable_small_tree(
    inner: &PortableSmallTreePlan,
) -> Option<[PreparedNodeEncoding; MAX_PORTABLE_SMALL_NODES]> {
    let node_len = usize::from(inner.node_len);
    if node_len == 0 || node_len > MAX_PORTABLE_SMALL_NODES || usize::from(inner.root) >= node_len {
        return None;
    }

    // Validate and encode the complete tree before reserving a Fragment slot.
    let mut prepared =
        [PreparedNodeEncoding::Immediate(ExecutionWord::nil()); MAX_PORTABLE_SMALL_NODES];
    for (idx, (slot, node)) in prepared
        .iter_mut()
        .zip(inner.nodes.iter().copied())
        .enumerate()
        .take(node_len)
    {
        *slot = match node {
            PortableSmallNode::Nil => PreparedNodeEncoding::Immediate(ExecutionWord::nil()),
            PortableSmallNode::EmptyTuple => {
                PreparedNodeEncoding::Immediate(ExecutionWord::empty_tuple())
            }
            PortableSmallNode::Small(value) => {
                let Ok(word) = ExecutionWord::small(value) else {
                    return None;
                };
                PreparedNodeEncoding::Immediate(word)
            }
            PortableSmallNode::Atom(index) => {
                let Ok(word) = ExecutionWord::atom(index) else {
                    return None;
                };
                PreparedNodeEncoding::Immediate(word)
            }
            PortableSmallNode::LocalPid { id, serial } => {
                let Ok(word) = ExecutionWord::local_pid(id, serial) else {
                    return None;
                };
                PreparedNodeEncoding::Immediate(word)
            }
            PortableSmallNode::FloatBits(bits) => {
                if !f64::from_bits(bits).is_finite() {
                    return None;
                }
                let Ok(header) = ObjectStorageWord::header(ObjectKind::Float, 1) else {
                    return None;
                };
                PreparedNodeEncoding::Float { header, bits }
            }
            PortableSmallNode::LocalRef(ref_idx) => {
                let ref_idx = usize::from(ref_idx);
                if ref_idx >= usize::from(inner.ref_len) {
                    return None;
                }
                let payload = inner.refs[ref_idx];
                let Ok(words) = payload.object_words() else {
                    return None;
                };
                PreparedNodeEncoding::LocalRef {
                    words,
                    physical_words: payload.physical_words() as u8,
                }
            }
            PortableSmallNode::Binary {
                byte_offset,
                byte_len,
            } => {
                if usize::from(byte_offset) + usize::from(byte_len) > usize::from(inner.byte_len)
                    || inner.byte_len > 64
                {
                    return None;
                }
                let header = ObjectStorageWord::header(
                    ObjectKind::Binary,
                    2 + u64::from(byte_len).div_ceil(8),
                )
                .ok()?;
                PreparedNodeEncoding::Binary {
                    header,
                    byte_offset,
                    byte_len,
                }
            }
            PortableSmallNode::FlatMap {
                child_offset,
                pair_count,
            } => {
                let offset = usize::from(child_offset);
                let len = usize::from(pair_count);
                if len > 8 || offset + len + 1 > usize::from(inner.child_len) {
                    return None;
                }
                let children = &inner.child_indices[offset..offset + len + 1];
                if children.iter().any(|child| usize::from(*child) >= idx) {
                    return None;
                }
                match inner.nodes[usize::from(children[0])] {
                    PortableSmallNode::EmptyTuple if len == 0 => {}
                    PortableSmallNode::Tuple { arity, .. } if usize::from(arity) == len => {}
                    _ => return None,
                }
                let header =
                    ObjectStorageWord::header(ObjectKind::FlatMap, u64::from(pair_count) + 2)
                        .ok()?;
                PreparedNodeEncoding::FlatMap {
                    header,
                    child_offset,
                    pair_count,
                }
            }
            PortableSmallNode::Cons { head, tail } => {
                if usize::from(head) >= idx || usize::from(tail) >= idx {
                    return None;
                }
                PreparedNodeEncoding::Cons { head, tail }
            }
            PortableSmallNode::Tuple {
                child_offset,
                arity,
            } => {
                let offset = usize::from(child_offset);
                let len = usize::from(arity);
                if len == 0 || offset.saturating_add(len) > usize::from(inner.child_len) {
                    return None;
                }
                for child_node in inner.child_indices[offset..offset + len].iter().copied() {
                    if usize::from(child_node) >= idx {
                        return None;
                    }
                }
                let Ok(header) = ObjectStorageWord::header(ObjectKind::Tuple, u64::from(arity))
                else {
                    return None;
                };
                PreparedNodeEncoding::Tuple {
                    header,
                    child_offset,
                    arity,
                }
            }
        };
    }

    Some(prepared)
}

pub(super) fn install_portable_small_tree_into_core(
    inner: &PortableSmallTreePlan,
    core: &mut RegionSetCore,
    start_base: usize,
    end: usize,
    ref_events: Option<&mut dyn FnMut([u32; 3])>,
) -> Result<Option<ExecutionWord>, ()> {
    let Some(prepared) = prepare_portable_small_tree(inner) else {
        return Ok(None);
    };
    write_portable_small_tree_into_core(
        inner,
        &prepared,
        core,
        start_base..end,
        HeapObjectPlacement::Heap,
        ref_events,
    )
    .map(Some)
}

fn write_portable_small_tree_into_core(
    inner: &PortableSmallTreePlan,
    prepared: &[PreparedNodeEncoding; MAX_PORTABLE_SMALL_NODES],
    core: &mut RegionSetCore,
    range: core::ops::Range<usize>,
    placement: HeapObjectPlacement,
    mut ref_events: Option<&mut dyn FnMut([u32; 3])>,
) -> Result<ExecutionWord, ()> {
    let physical_words = usize::from(inner.physical_words);
    let semantic_words = usize::from(inner.semantic_words);
    let node_len = usize::from(inner.node_len);
    let start_base = range.start;
    let end = range.end;
    let mut built_words = [ExecutionWord::nil(); MAX_PORTABLE_SMALL_NODES];
    let mut cursor = start_base;
    for idx in 0..node_len {
        built_words[idx] = match prepared[idx] {
            PreparedNodeEncoding::Immediate(word) => word,
            PreparedNodeEncoding::Binary {
                header,
                byte_offset,
                byte_len,
            } => {
                let len = usize::from(byte_len);
                let total = 3 + len.div_ceil(8);
                core.young.words[cursor] = header;
                core.young.words[cursor + 1] = ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE);
                core.young.words[cursor + 2] = ObjectStorageWord::from_raw(u64::from(byte_len) * 8);
                for (index, chunk) in inner.bytes
                    [usize::from(byte_offset)..usize::from(byte_offset) + len]
                    .chunks(8)
                    .enumerate()
                {
                    let mut data = [0u8; 8];
                    data[..chunk.len()].copy_from_slice(chunk);
                    core.young.words[cursor + 3 + index] =
                        ObjectStorageWord::from_raw(u64::from_be_bytes(data));
                }
                let word = write_young_direct_metadata(
                    core,
                    cursor,
                    total,
                    DirectStartShape::Boxed,
                    DirectKind::Boxed,
                    placement,
                )
                .map_err(|_| ())?;
                cursor += total;
                word
            }
            PreparedNodeEncoding::FlatMap {
                header,
                child_offset,
                pair_count,
            } => {
                let len = usize::from(pair_count);
                let offset = usize::from(child_offset);
                let total = len + 3;
                core.young.words[cursor] = header;
                core.young.words[cursor + 1] = ObjectStorageWord::from_raw(u64::from(pair_count));
                for (index, child) in inner.child_indices[offset..offset + len + 1]
                    .iter()
                    .enumerate()
                {
                    core.young.words[cursor + 2 + index] =
                        ObjectStorageWord::execution(built_words[usize::from(*child)]);
                }
                let word = write_young_direct_metadata(
                    core,
                    cursor,
                    total,
                    DirectStartShape::Boxed,
                    DirectKind::Boxed,
                    placement,
                )
                .map_err(|_| ())?;
                cursor += total;
                word
            }
            PreparedNodeEncoding::Float { header, bits } => {
                core.young.words[cursor] = header;
                core.young.words[cursor + 1] = ObjectStorageWord::from_raw(bits);
                let Ok(word) = write_young_direct_metadata(
                    core,
                    cursor,
                    2,
                    DirectStartShape::Boxed,
                    DirectKind::Boxed,
                    placement,
                ) else {
                    return Err(());
                };
                cursor += 2;
                word
            }
            PreparedNodeEncoding::LocalRef {
                words,
                physical_words: ref_words,
            } => {
                let ref_words = usize::from(ref_words);
                core.young.words[cursor..cursor + ref_words].copy_from_slice(&words[..ref_words]);
                let Ok(word) = write_young_direct_metadata(
                    core,
                    cursor,
                    ref_words,
                    DirectStartShape::Boxed,
                    DirectKind::Boxed,
                    placement,
                ) else {
                    return Err(());
                };
                cursor += ref_words;
                if let Some(visit) = ref_events.as_deref_mut()
                    && let PortableSmallNode::LocalRef(ref_idx) = inner.nodes[idx]
                {
                    let ids = inner.refs[usize::from(ref_idx)].ids();
                    let len = ids.len().min(3);
                    let mut event = [0u32; 3];
                    event[..len].copy_from_slice(&ids[..len]);
                    visit(event);
                }
                word
            }
            PreparedNodeEncoding::Cons { head, tail } => {
                core.young.words[cursor] =
                    ObjectStorageWord::execution(built_words[usize::from(head)]);
                core.young.words[cursor + 1] =
                    ObjectStorageWord::execution(built_words[usize::from(tail)]);
                let Ok(word) = write_young_direct_metadata(
                    core,
                    cursor,
                    2,
                    DirectStartShape::Cons,
                    DirectKind::Cons,
                    placement,
                ) else {
                    return Err(());
                };
                cursor += 2;
                word
            }
            PreparedNodeEncoding::Tuple {
                header,
                child_offset,
                arity,
            } => {
                let offset = usize::from(child_offset);
                let len = usize::from(arity);
                let total = len + 1;
                core.young.words[cursor] = header;
                for (slot, child_node) in inner.child_indices[offset..offset + len]
                    .iter()
                    .copied()
                    .enumerate()
                {
                    core.young.words[cursor + 1 + slot] =
                        ObjectStorageWord::execution(built_words[usize::from(child_node)]);
                }
                let Ok(word) = write_young_direct_metadata(
                    core,
                    cursor,
                    total,
                    DirectStartShape::Boxed,
                    DirectKind::Boxed,
                    placement,
                ) else {
                    return Err(());
                };
                cursor += total;
                word
            }
        };
    }
    debug_assert_eq!(cursor, end);
    if physical_words > 0 {
        core.descriptor.young_len = end;
        core.add_heap_word_stock(RegionSetHeapWordObservation {
            young_words: semantic_words,
            young_fragment_words: if placement == HeapObjectPlacement::Fragment {
                semantic_words
            } else {
                0
            },
            ..RegionSetHeapWordObservation::default()
        });
    }
    Ok(built_words[usize::from(inner.root)])
}

#[cfg(test)]
mod unit_tests {
    use erly_symbols::Atom;

    use super::*;
    use crate::{VmIdentityDomain, VmIdentityRuntimeOwner};

    struct TestDomain {
        vm: VmIdentityDomain,
        _runtime: VmIdentityRuntimeOwner,
        owner: crate::execution_word::term_domain::TermDomainOwner,
        lease: SchedulerTermLease,
    }

    impl TestDomain {
        fn new() -> Self {
            let vm = VmIdentityDomain::new();
            let runtime = VmIdentityRuntimeOwner::new(vm.clone());
            let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
            Self {
                vm,
                _runtime: runtime,
                owner,
                lease,
            }
        }
    }

    impl Drop for TestDomain {
        fn drop(&mut self) {
            self.owner.begin_close();
        }
    }

    fn build_root_in(
        domain: &TestDomain,
        owner: &mut RegionSetOwner,
        plan: PreparedTermBuildPlan,
    ) -> ExecutionWord {
        let resolved = plan
            .prepare_same_vm_process_term_build_with_transient_pins(
                |atom| {
                    Ok::<AtomIndex, core::convert::Infallible>(crate::atom_registry::intern_atom(
                        &atom,
                    ))
                },
                0,
                0,
            )
            .unwrap();
        owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                resolved,
            )
            .unwrap()
            .exported_root
    }

    fn build_owner_with_young_capacity(
        domain: &TestDomain,
        young_capacity: usize,
    ) -> RegionSetOwner {
        let marker = domain.lease.mint_publication_target_marker().unwrap();
        let core = RegionSetCore::prepare(
            marker,
            CanonicalDescriptor {
                young_capacity,
                ..CanonicalDescriptor::default()
            },
            capture_allocator(),
        )
        .unwrap();
        RegionSetOwner { core: Some(core) }
    }

    fn roots_exact_equal(
        left_owner: &RegionSetOwner,
        left_root: ExecutionWord,
        right_owner: &RegionSetOwner,
        right_root: ExecutionWord,
    ) -> bool {
        left_owner
            .with_owner_term_ref(left_root, |left| {
                right_owner
                    .with_owner_term_ref(right_root, |right| left.exact_equal(&right).unwrap())
                    .unwrap()
            })
            .unwrap()
    }

    #[test]
    fn portable_small_message_roundtrips_gen_call_and_alias_refs_into_young_tail_and_plan_fallback()
    {
        let domain = TestDomain::new();
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let pid = Pid::from_internal(domain.vm.clone(), 42, 7);
        let ref3 = Ref::from_internal(domain.vm.clone(), &[11, 22, 33]);
        let alias_ref = Ref::from_internal(domain.vm.clone(), &[1 << 16, 44, 55, 42, 7]);
        let gen_call = Atom::from_utf8(b"$gen_call").unwrap();
        let ok = Atom::from_utf8(b"ok").unwrap();

        let source_root = build_root_in(
            &domain,
            &mut sender,
            PreparedTermBuildPlan::build(0, |builder, _| {
                let tag = builder.atom(gen_call.clone())?;
                let from_pid = builder.pid(pid.clone())?;
                let from_ref = builder.reference(alias_ref.clone())?;
                let from = builder.tuple(&[from_pid, from_ref])?;
                let neg_zero = builder.float(-0.0)?;
                let ordinary_ref = builder.reference(ref3.clone())?;
                let empty_tuple = builder.tuple(&[])?;
                let nil = builder.nil()?;
                let list = builder.cons(neg_zero, nil)?;
                let list = builder.cons(ordinary_ref, list)?;
                let ok_atom = builder.atom(ok.clone())?;
                let small = builder.small(-99)?;
                let req = builder.tuple(&[ok_atom, small, empty_tuple, list])?;
                let msg = builder.tuple(&[tag, from, req])?;
                builder.select_result(msg)
            })
            .unwrap(),
        );

        let portable = sender
            .try_detach_portable_small_message(&domain.lease, source_root)
            .expect("tree-shaped gen_call message fits PortableSmallMessage");
        assert!(portable.copy_words() > 0);

        let mut fallback_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        // Empty receiver has 0 vacant young tail, so fast install returns Ok(None) cleanly.
        assert!(
            fallback_receiver
                .try_install_portable_small_message_with_fragment_slot(
                    &domain.lease,
                    &portable,
                    None,
                    RegionSetFragmentInstallVHeapBase::default(),
                    || panic!("capacity miss must not reserve a Fragment slot"),
                    None,
                )
                .unwrap()
                .is_none()
        );
        let fallback_word = build_root_in(
            &domain,
            &mut fallback_receiver,
            portable.prepare_plan().unwrap(),
        );
        assert!(roots_exact_equal(
            &sender,
            source_root,
            &fallback_receiver,
            fallback_word,
        ));

        // Both placements preserve preexisting roots and exact priority ref events.
        for allocation in [
            Some(RegionSetIncomingMessageAllocation::new(233)),
            None,
            Some(RegionSetIncomingMessageAllocation::new(0)),
        ] {
            let mut receiver = build_owner_with_young_capacity(&domain, 64);
            let existing = build_root_in(
                &domain,
                &mut receiver,
                PreparedTermBuildPlan::build(0, |builder, _| {
                    let value = builder.small(8)?;
                    let pair = builder.tuple(&[value, value])?;
                    builder.select_result(pair)
                })
                .unwrap(),
            );
            let before = receiver.core.as_ref().unwrap().descriptor;
            let backing = receiver.core.as_ref().unwrap().young.words.as_ptr();
            let mut observed_refs = Vec::new();
            let mut reservations = 0;
            let commit = receiver
                .try_install_portable_small_message_with_fragment_slot(
                    &domain.lease,
                    &portable,
                    allocation,
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: 7,
                        old_binary_words: 11,
                    },
                    || {
                        reservations += 1;
                        Ok(())
                    },
                    Some(&mut |ids| observed_refs.push(ids)),
                )
                .unwrap()
                .expect("fitting tree installs in either placement");
            let fragment = allocation.is_none_or(|a| {
                a.placement(Some(portable.copy_words())) == HeapObjectPlacement::Fragment
            });
            assert_eq!(reservations, usize::from(fragment));
            assert_eq!(commit.fragment_span.is_some(), fragment);
            assert_eq!(
                commit.fragment_words,
                if fragment { portable.copy_words() } else { 0 }
            );
            assert_eq!(commit.allocation_words, portable.copy_words());
            assert_eq!(commit.replacement_young_binary_words, 7);
            assert_eq!(commit.replacement_old_binary_words, 11);
            assert_eq!(observed_refs, vec![[1 << 16, 44, 55], [11, 22, 33]]);
            assert_eq!(
                receiver.core.as_ref().unwrap().young.words.as_ptr(),
                backing
            );
            assert_eq!(
                receiver
                    .with_owner_term_ref(existing, |term| term.tuple_arity().unwrap())
                    .unwrap(),
                Some(2)
            );
            assert!(roots_exact_equal(
                &sender,
                source_root,
                &receiver,
                commit.exported_root
            ));
            let after = receiver.core.as_ref().unwrap().descriptor;
            assert_eq!(
                after.young_fragment_words,
                if fragment {
                    after.young_len - before.young_len
                } else {
                    0
                }
            );
            assert_eq!(
                receiver.heap_word_observation().young_fragment_words,
                commit.fragment_words
            );
            if let Some(span) = commit.fragment_span {
                assert_eq!(span.direct_range(), (before.young_len, after.young_len));
                let source = LiveB5Source::open(&receiver).unwrap();
                literal_area_scan::visit_fragment_allocations(
                    &source,
                    &span,
                    |error| error,
                    |_| Ok(()),
                )
                .unwrap();
            }
            let collected = receiver
                .collect_stopped_for(
                    &domain.lease,
                    vec![existing, commit.exported_root].into_boxed_slice(),
                    B5CollectionMode::Full,
                    None,
                )
                .unwrap_or_else(|_| panic!("ordinary collection absorbs a direct Fragment"));
            assert_eq!(
                collected.owner.heap_word_observation().young_fragment_words,
                0
            );
            assert!(roots_exact_equal(
                &sender,
                source_root,
                &collected.owner,
                collected.roots[1]
            ));
            let receiver = collected.owner;
            receiver.close();
        }

        sender.close();
        fallback_receiver.close();
    }

    #[test]
    fn portable_small_maps_and_inline_binaries_preserve_stock_placement_and_gc() {
        let domain = TestDomain::new();
        for pair_count in 0..=8 {
            for binary_len in [0usize, 1, 7, 8, 9, 32, 64] {
                let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
                let root = build_root_in(
                    &domain,
                    &mut sender,
                    PreparedTermBuildPlan::build(0, |builder, _| {
                        let mut pairs = Vec::new();
                        for index in 0..pair_count {
                            let key = builder.small(index as i64)?;
                            let value = builder.small(-(index as i64))?;
                            pairs.push((key, value));
                        }
                        let map = builder.canonical_map_from_destination_ordered_roots(&pairs)?;
                        let bytes = (0..binary_len).map(|index| index as u8).collect();
                        let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
                        let result = builder.tuple(&[map, binary])?;
                        builder.select_result(result)
                    })
                    .unwrap(),
                );
                let portable = sender
                    .try_detach_portable_small_message(&domain.lease, root)
                    .expect("small map and inline binary tree fits");
                let map_words = if pair_count == 0 {
                    3
                } else {
                    4 + 2 * pair_count
                };
                let expected_words = 3 + map_words + 2 + binary_len.div_ceil(8);
                assert_eq!(portable.copy_words(), expected_words);
                assert_eq!(sender.heap_word_observation().young_words, expected_words);
                assert_eq!(
                    sender
                        .with_owner_term_ref(root, |term| term.flat_copy_words().unwrap())
                        .unwrap() as usize,
                    expected_words
                );

                // The ordinary detached cohort goes through MultiFragmentHeapCopy.
                let owned = sender
                    .detach_fragment_root_batch(&domain.lease, &[root], &mut None)
                    .result
                    .unwrap()
                    .fragment
                    .into_owned_roots()
                    .unwrap()
                    .into_terms()
                    .collect();
                let import = OwnedTerm::prepare_same_vm_process_import_batch(owned, |atom| {
                    Ok::<_, core::convert::Infallible>(crate::atom_registry::intern_atom(&atom))
                })
                .unwrap();
                let mut generic = RegionSetOwner::build_empty(&domain.lease).unwrap();
                let generic_commit = generic
                    .install_prepared_same_vm_owned_term_import_batch(
                        &domain.lease,
                        Box::new([]),
                        import,
                        RegionSetFragmentInstallVHeapBase::default(),
                    )
                    .unwrap();
                assert_eq!(
                    generic_commit.report.imported_allocation_words,
                    expected_words
                );

                let mut fallback = RegionSetOwner::build_empty(&domain.lease).unwrap();
                assert!(
                    fallback
                        .try_install_portable_small_message_with_fragment_slot(
                            &domain.lease,
                            &portable,
                            None,
                            RegionSetFragmentInstallVHeapBase::default(),
                            || panic!("tail miss must precede Fragment reservation"),
                            None
                        )
                        .unwrap()
                        .is_none()
                );
                let fallback_root =
                    build_root_in(&domain, &mut fallback, portable.prepare_plan().unwrap());
                assert!(roots_exact_equal(&sender, root, &fallback, fallback_root));
                assert_eq!(fallback.heap_word_observation().young_words, expected_words);

                for allocation in [None, Some(RegionSetIncomingMessageAllocation::new(233))] {
                    let mut receiver = build_owner_with_young_capacity(&domain, 128);
                    let commit = receiver
                        .try_install_portable_small_message_with_fragment_slot(
                            &domain.lease,
                            &portable,
                            allocation,
                            RegionSetFragmentInstallVHeapBase::default(),
                            || Ok(()),
                            None,
                        )
                        .unwrap()
                        .unwrap();
                    assert_eq!(commit.constructed_objects, 3);
                    assert_eq!(commit.constructed_words, expected_words + 1);
                    assert_eq!(commit.allocation_words, expected_words);
                    assert_eq!(
                        commit.fragment_words,
                        if allocation.is_none() {
                            expected_words
                        } else {
                            0
                        }
                    );
                    assert_eq!(receiver.core.as_ref().unwrap().descriptor.cold_len, 0);
                    assert!(roots_exact_equal(
                        &sender,
                        root,
                        &receiver,
                        commit.exported_root
                    ));
                    assert!(roots_exact_equal(
                        &generic,
                        generic_commit.exported_roots[0],
                        &receiver,
                        commit.exported_root
                    ));
                    let mut roots = [commit.exported_root];
                    for kind in [
                        RegionSetCollectionKind::Minor,
                        RegionSetCollectionKind::Full,
                    ] {
                        receiver
                            .compact_stopped_roots(&domain.lease, kind, &mut roots)
                            .unwrap();
                        assert!(roots_exact_equal(&sender, root, &receiver, roots[0]));
                        assert_eq!(
                            receiver.heap_word_observation().young_words
                                + receiver.heap_word_observation().old_words,
                            expected_words
                        );
                    }
                    receiver.close();
                }
                fallback.close();
                generic.close();
                sender.close();
            }
        }
    }

    #[test]
    fn portable_small_nested_maps_preserve_boxed_keys_and_reject_aliases() {
        let domain = TestDomain::new();
        for alias in [false, true] {
            let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let root = build_root_in(
                &domain,
                &mut sender,
                PreparedTermBuildPlan::build(0, |builder, _| {
                    let number = builder.small(7)?;
                    let key = builder.tuple(&[number])?;
                    let value = if alias {
                        key
                    } else {
                        builder.canonical_map_from_destination_ordered_roots(&[])?
                    };
                    let nested = builder.singleton_map(key, value)?;
                    let outer = builder.singleton_map(number, nested)?;
                    builder.select_result(outer)
                })
                .unwrap(),
            );
            let portable = sender.try_detach_portable_small_message(&domain.lease, root);
            if alias {
                assert!(
                    portable.is_none(),
                    "boxed key shared with a value keeps cohort detach"
                );
            } else {
                let portable = portable.unwrap();
                assert_eq!(portable.copy_words(), 17);
                let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
                let copied =
                    build_root_in(&domain, &mut receiver, portable.prepare_plan().unwrap());
                assert!(roots_exact_equal(&sender, root, &receiver, copied));
                receiver.close();
            }
            sender.close();
        }
    }

    #[test]
    fn portable_small_top_level_maps_keep_physical_key_order() {
        let domain = TestDomain::new();
        for empty in [true, false] {
            let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let root = build_root_in(
                &domain,
                &mut sender,
                PreparedTermBuildPlan::build(0, |builder, _| {
                    let mut pairs = Vec::new();
                    if !empty {
                        let a = builder.atom(Atom::known("z"))?;
                        let b = builder.atom(Atom::known("a"))?;
                        let small = builder.small(1)?;
                        let float = builder.float(1.0)?;
                        let tuple = builder.tuple(&[small])?;
                        for (index, key) in [a, tuple, small, b, float].into_iter().enumerate() {
                            let value = builder.small(index as i64)?;
                            pairs.push((key, value));
                        }
                    }
                    let map = builder.canonical_map(
                        &pairs,
                        CanonicalMapBuildBudget::new(8, 64, 100_000, 1 << 20),
                    )?;
                    builder.select_result(map)
                })
                .unwrap(),
            );
            let portable = sender
                .try_detach_portable_small_message(&domain.lease, root)
                .unwrap();
            if empty {
                assert_eq!(portable.copy_words(), 3);
            }
            let mut receiver = build_owner_with_young_capacity(&domain, 128);
            let commit = receiver
                .try_install_portable_small_message_with_fragment_slot(
                    &domain.lease,
                    &portable,
                    Some(RegionSetIncomingMessageAllocation::new(233)),
                    RegionSetFragmentInstallVHeapBase::default(),
                    || Ok(()),
                    None,
                )
                .unwrap()
                .unwrap();
            let physical_entries = |owner: &RegionSetOwner, root| {
                let mut entries = Vec::new();
                owner
                    .with_owner_term_ref(root, |term| {
                        term.visit_map_entries(|key, value| {
                            entries.push((key.exact_hash().unwrap(), value.as_small().unwrap()));
                            true
                        })
                        .unwrap();
                    })
                    .unwrap();
                entries
            };
            assert_eq!(
                physical_entries(&sender, root),
                physical_entries(&receiver, commit.exported_root)
            );
            assert!(roots_exact_equal(
                &sender,
                root,
                &receiver,
                commit.exported_root
            ));
            let mut fallback = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let copied = build_root_in(&domain, &mut fallback, portable.prepare_plan().unwrap());
            assert_eq!(
                physical_entries(&sender, root),
                physical_entries(&fallback, copied)
            );
            fallback.close();
            receiver.close();
            sender.close();
        }
    }

    #[test]
    fn portable_small_maps_decline_literal_keys_without_area_admission() {
        let domain = TestDomain::new();
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let root = build_root_in(
            &domain,
            &mut sender,
            PreparedTermBuildPlan::build(0, |builder, _| {
                let key = builder.small(7)?;
                let map = builder.singleton_map(key, key)?;
                builder.select_result(map)
            })
            .unwrap(),
        );
        let keys = erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(7)]);
        let identity = crate::ModuleLiteralActivationIdentity::new(
            core::num::NonZeroU64::new(1).unwrap(),
            core::num::NonZeroU64::new(1).unwrap(),
        );
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[crate::ModuleLiteralInput::etf(&keys)],
                identity,
                |atom| Ok::<_, core::convert::Infallible>(crate::atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let area = cohort.resident_literal_area().unwrap().clone();
        area.enable_admission().unwrap();
        let selection = cohort.select_role(cohort.roles().first().unwrap()).unwrap();
        let prepared = crate::ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(vec![selection], &domain.lease).unwrap();
        let installed = sender
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([root]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let root = installed
            .rewritten_existing_roots
            .map_or(root, |roots| roots[0]);
        let literal_keys = installed.exported_roots[0];
        assert!(matches!(
            literal_keys.decode(),
            Ok(DecodedExecutionWord::External(_))
        ));
        let start = {
            let source = LiveB5Source::open(&sender).unwrap();
            let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() else {
                unreachable!()
            };
            let (space, start, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap();
            assert_eq!(space, DirectSpace::Young);
            start
        };
        sender.core.as_deref_mut().unwrap().young.words[start + 2] =
            ObjectStorageWord::execution(literal_keys);
        let admissions = area.outstanding_admissions();
        assert!(
            sender
                .try_detach_portable_small_message(&domain.lease, root)
                .is_none()
        );
        assert_eq!(area.outstanding_admissions(), admissions);
        sender.close();
    }

    #[test]
    fn portable_small_maps_reject_shared_keys_headers_and_malformed_interiors() {
        let domain = TestDomain::new();
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let root = build_root_in(
            &domain,
            &mut sender,
            PreparedTermBuildPlan::build(0, |builder, _| {
                let key = builder.small(7)?;
                let first = builder.singleton_map(key, key)?;
                let second = builder.singleton_map(key, key)?;
                let value = builder.tuple(&[first, second])?;
                builder.select_result(value)
            })
            .unwrap(),
        );
        assert!(
            sender
                .try_detach_portable_small_message(&domain.lease, root)
                .is_some()
        );
        let (first, second, keys) = {
            let source = LiveB5Source::open(&sender).unwrap();
            let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() else {
                unreachable!()
            };
            let (space, start, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap();
            let map_start = |index| {
                let word = source
                    .word(space, start + index)
                    .unwrap()
                    .decode_execution()
                    .unwrap();
                let DecodedExecutionWord::Direct(reference) = word.decode().unwrap() else {
                    unreachable!()
                };
                let (space, start, _) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .unwrap();
                assert_eq!(space, DirectSpace::Young);
                start
            };
            let first = map_start(1);
            let second = map_start(2);
            (
                first,
                second,
                source.word(DirectSpace::Young, first + 2).unwrap(),
            )
        };
        let saved = sender.core.as_ref().unwrap().young.words[second + 2];
        sender.core.as_deref_mut().unwrap().young.words[second + 2] = keys;
        assert!(
            sender
                .try_detach_portable_small_message(&domain.lease, root)
                .is_none()
        );
        sender.core.as_deref_mut().unwrap().young.words[second + 2] = saved;
        sender
            .core
            .as_deref_mut()
            .unwrap()
            .young
            .set_start(
                first + 1,
                DirectStartMetadata::heap(DirectStartShape::Boxed),
            )
            .unwrap();
        assert!(
            sender
                .try_detach_portable_small_message(&domain.lease, root)
                .is_none()
        );
        sender.close();
    }

    #[test]
    fn portable_small_bounds_decline_without_destination_effects() {
        let domain = TestDomain::new();
        for (pairs, bytes) in [(9, 0), (0, 65)] {
            let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let root = build_root_in(
                &domain,
                &mut sender,
                PreparedTermBuildPlan::build(0, |builder, _| {
                    let mut entries = Vec::new();
                    for index in 0..pairs {
                        let key = builder.small(index)?;
                        entries.push((key, key));
                    }
                    let map = builder.canonical_map_from_destination_ordered_roots(&entries)?;
                    let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0; bytes]))?;
                    let value = builder.tuple(&[map, binary])?;
                    builder.select_result(value)
                })
                .unwrap(),
            );
            let before = sender.heap_word_observation();
            assert!(
                sender
                    .try_detach_portable_small_message(&domain.lease, root)
                    .is_none()
            );
            assert_eq!(sender.heap_word_observation(), before);
            sender.close();
        }
    }

    #[test]
    fn portable_small_immediates_need_no_young_storage_or_fragment_slot() {
        let domain = TestDomain::new();
        let sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let atom = crate::atom_registry::intern_atom(&Atom::known("ok"));
        for word in [
            ExecutionWord::nil(),
            ExecutionWord::empty_tuple(),
            ExecutionWord::small(-9).unwrap(),
            sender.atom_word(&atom).unwrap(),
            ExecutionWord::local_pid(17, 3).unwrap(),
        ] {
            let portable = sender
                .try_detach_portable_small_message(&domain.lease, word)
                .unwrap();
            for allocation in [
                None,
                Some(RegionSetIncomingMessageAllocation::new(0)),
                Some(RegionSetIncomingMessageAllocation::new(233)),
            ] {
                let mut receiver = build_owner_with_young_capacity(&domain, 0);
                let commit = receiver
                    .try_install_portable_small_message_with_fragment_slot(
                        &domain.lease,
                        &portable,
                        allocation,
                        RegionSetFragmentInstallVHeapBase {
                            young_binary_words: 7,
                            old_binary_words: 11,
                        },
                        || panic!("immediates never reserve a Fragment slot"),
                        None,
                    )
                    .unwrap()
                    .unwrap();
                assert_eq!(commit.exported_root, word);
                assert_eq!(commit.allocation_words, 0);
                assert_eq!(commit.fragment_words, 0);
                assert!(commit.fragment_span.is_none());
                assert_eq!(commit.replacement_young_binary_words, 7);
                assert_eq!(commit.replacement_old_binary_words, 11);
                assert_eq!(
                    receiver.heap_word_observation(),
                    RegionSetHeapWordObservation::default()
                );
                receiver.close();
            }
        }
        sender.close();
    }

    #[test]
    fn portable_small_message_declines_dag_aliasing_so_sharing_uses_cohort_detach() {
        let domain = TestDomain::new();
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let aliased_root = build_root_in(
            &domain,
            &mut sender,
            PreparedTermBuildPlan::build(0, |builder, _| {
                let a = builder.small(1)?;
                let b = builder.small(2)?;
                let shared = builder.tuple(&[a, b])?;
                let pair = builder.tuple(&[shared, shared])?;
                builder.select_result(pair)
            })
            .unwrap(),
        );
        assert!(
            sender
                .try_detach_portable_small_message(&domain.lease, aliased_root)
                .is_none()
        );
        sender.close();
    }

    #[test]
    fn portable_small_message_inline_carrier_roundtrips_scalars_two_tuples_and_cons_cells() {
        let domain = TestDomain::new();
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let pid = Pid::from_internal(domain.vm.clone(), 17, 3);
        let done = Atom::from_utf8(b"done").unwrap();

        let scalar_root = build_root_in(
            &domain,
            &mut sender,
            PreparedTermBuildPlan::build(0, |builder, _| {
                let atom = builder.atom(done.clone())?;
                builder.select_result(atom)
            })
            .unwrap(),
        );
        let tuple2_root = build_root_in(
            &domain,
            &mut sender,
            PreparedTermBuildPlan::build(0, |builder, _| {
                let p = builder.pid(pid.clone())?;
                let n = builder.small(-42)?;
                let t = builder.tuple(&[p, n])?;
                builder.select_result(t)
            })
            .unwrap(),
        );
        let cons_root = build_root_in(
            &domain,
            &mut sender,
            PreparedTermBuildPlan::build(0, |builder, _| {
                let a = builder.atom(done.clone())?;
                let p = builder.pid(pid.clone())?;
                let c = builder.cons(a, p)?;
                builder.select_result(c)
            })
            .unwrap(),
        );

        for (source_root, expected_words) in [(scalar_root, 0), (tuple2_root, 3), (cons_root, 2)] {
            let portable = sender
                .try_detach_portable_small_message(&domain.lease, source_root)
                .expect("inline portable carrier accepts scalar and 2-element immediate pair");
            assert!(matches!(
                portable.storage,
                PortableSmallStorage::Inline { .. }
            ));
            assert_eq!(portable.copy_words(), expected_words);

            for allocation in [
                Some(RegionSetIncomingMessageAllocation::new(233)),
                None,
                Some(RegionSetIncomingMessageAllocation::new(0)),
            ] {
                let mut receiver = build_owner_with_young_capacity(&domain, 16);
                let mut reservations = 0;
                let commit = receiver
                    .try_install_portable_small_message_with_fragment_slot(
                        &domain.lease,
                        &portable,
                        allocation,
                        RegionSetFragmentInstallVHeapBase::default(),
                        || {
                            reservations += 1;
                            Ok(())
                        },
                        None,
                    )
                    .unwrap()
                    .expect("fitting inline message installs in either placement");
                let fragment = expected_words > 0
                    && allocation.is_none_or(|a| {
                        a.placement(Some(expected_words)) == HeapObjectPlacement::Fragment
                    });
                assert_eq!(reservations, usize::from(fragment));
                assert_eq!(commit.fragment_span.is_some(), fragment);
                assert_eq!(
                    commit.fragment_words,
                    if fragment { expected_words } else { 0 }
                );
                assert_eq!(commit.allocation_words, expected_words);
                assert!(roots_exact_equal(
                    &sender,
                    source_root,
                    &receiver,
                    commit.exported_root
                ));
                assert_eq!(
                    receiver.heap_word_observation().young_fragment_words,
                    commit.fragment_words
                );
                if let Some(span) = commit.fragment_span {
                    let source = LiveB5Source::open(&receiver).unwrap();
                    literal_area_scan::visit_fragment_allocations(
                        &source,
                        &span,
                        |error| error,
                        |_| Ok(()),
                    )
                    .unwrap();
                }
                receiver.close();
            }

            let mut fallback_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let fallback = build_root_in(
                &domain,
                &mut fallback_receiver,
                portable.prepare_plan().unwrap(),
            );
            assert!(roots_exact_equal(
                &sender,
                source_root,
                &fallback_receiver,
                fallback,
            ));

            fallback_receiver.close();
        }

        sender.close();
    }
}
