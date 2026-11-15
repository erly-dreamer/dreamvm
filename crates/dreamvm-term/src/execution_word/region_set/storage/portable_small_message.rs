//! Compact single-box transport for small tree-shaped cross-scheduler messages.
//!
//! Ordinary cross-scheduler messages (`{Pid, Msg}`, `{'$gen_call', {Pid, Ref}, Req}`,
//! `{Ref, Reply}`, and scalar atoms/integers/PIDs) contain no literal-area, map,
//! binary, fun, bignum, or external-node carriers. Packing up to 12 tree nodes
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
}

#[derive(Clone)]
struct PortableSmallMessageInner {
    vm: crate::VmIdentityDomain,
    nodes: [PortableSmallNode; MAX_PORTABLE_SMALL_NODES],
    child_indices: [u8; MAX_PORTABLE_SMALL_CHILDREN],
    refs: [LocalRefPayload; MAX_PORTABLE_SMALL_REFS],
    node_len: u8,
    child_len: u8,
    ref_len: u8,
    root: u8,
    physical_words: u8,
    semantic_words: u8,
}

/// Destination-neutral single-box carrier for small tree-shaped same-VM messages.
#[doc(hidden)]
pub struct PortableSmallMessage {
    inner: ControlBox<PortableSmallMessageInner, OriginAllocator>,
}

impl fmt::Debug for PortableSmallMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PortableSmallMessage")
            .field("node_len", &self.inner.node_len)
            .field("physical_words", &self.inner.physical_words)
            .field("semantic_words", &self.inner.semantic_words)
            .finish()
    }
}

#[derive(Clone, Copy)]
enum DetachFrame {
    Visit(ExecutionWord),
    FinishCons,
    FinishTuple { arity: u8 },
}

#[derive(Clone, Copy)]
enum PreparedNodeEncoding {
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
        usize::from(self.inner.semantic_words)
    }

    /// Stage this message into an existing `TermBuilder` for cold fallback or
    /// deferred mailbox materialization.
    #[doc(hidden)]
    pub fn build_into<'build>(
        &self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let inner = &*self.inner;
        let node_len = usize::from(inner.node_len);
        if node_len == 0 || node_len > MAX_PORTABLE_SMALL_NODES {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        if node_len > 1 {
            builder.reserve_graph(node_len, node_len)?;
        }
        let mut built: [Option<BuiltTerm<'build>>; MAX_PORTABLE_SMALL_NODES] =
            [None; MAX_PORTABLE_SMALL_NODES];
        let mut tuple_fields: [Option<BuiltTerm<'build>>; MAX_PORTABLE_SMALL_CHILDREN] =
            [None; MAX_PORTABLE_SMALL_CHILDREN];
        let mut tuple_scratch: Vec<BuiltTerm<'build>> = Vec::new();
        for idx in 0..node_len {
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
                    for (slot_idx, child_node) in
                        inner.child_indices[start..end].iter().copied().enumerate()
                    {
                        let field = built
                            .get(usize::from(child_node))
                            .and_then(|slot| *slot)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        tuple_fields[slot_idx] = Some(field);
                        tuple_scratch.push(field);
                    }
                    let _ = &tuple_fields;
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
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    let pointer = core
        .young
        .pointer(start)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let word = ExecutionWord::direct(pointer, kind)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let end = start + words;
    let start_bits = DirectStartMetadata::allocated(shape, HeapObjectPlacement::Heap).bits();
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
            .set_start(
                start,
                DirectStartMetadata::allocated(shape, HeapObjectPlacement::Heap),
            )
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

impl RegionSetOwner {
    /// Detach a small tree-shaped message into one compact `OriginAllocator` box.
    ///
    /// Returns `None` for non-tree (DAG-aliased) graphs, graphs exceeding 12
    /// nodes, or terms containing maps, binaries, bignums, funs, ports, magic
    /// references, external identities, or literal-area objects so the caller
    /// falls back cleanly to the general cohort detach session.
    #[doc(hidden)]
    pub fn try_detach_portable_small_message(
        &self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
    ) -> Option<PortableSmallMessage> {
        self.validate_term_publication(lease).ok()?;
        let source = LiveB5Source::open(self).ok()?;

        let mut nodes = [PortableSmallNode::Nil; MAX_PORTABLE_SMALL_NODES];
        let mut child_indices = [0u8; MAX_PORTABLE_SMALL_CHILDREN];
        let mut refs = [LocalRefPayload::EMPTY; MAX_PORTABLE_SMALL_REFS];
        let mut node_len = 0usize;
        let mut child_len = 0usize;
        let mut ref_len = 0usize;
        let mut physical_words = 0usize;
        let mut semantic_words = 0usize;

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
                        if node_len >= MAX_PORTABLE_SMALL_NODES
                            || val_len >= MAX_PORTABLE_SMALL_NODES
                        {
                            return None;
                        }
                        nodes[node_len] = PortableSmallNode::Nil;
                        val_stack[val_len] = node_len as u8;
                        node_len += 1;
                        val_len += 1;
                    }
                    DecodedExecutionWord::EmptyTuple => {
                        if node_len >= MAX_PORTABLE_SMALL_NODES
                            || val_len >= MAX_PORTABLE_SMALL_NODES
                        {
                            return None;
                        }
                        nodes[node_len] = PortableSmallNode::EmptyTuple;
                        val_stack[val_len] = node_len as u8;
                        node_len += 1;
                        val_len += 1;
                    }
                    DecodedExecutionWord::Small(value) => {
                        if node_len >= MAX_PORTABLE_SMALL_NODES
                            || val_len >= MAX_PORTABLE_SMALL_NODES
                        {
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

                        if DirectMapAllocationView::at(&source, space, start)
                            .ok()?
                            .is_some()
                        {
                            return None;
                        }
                        let end = collection::direct_object_end(&source, space, start).ok()?;
                        if kind == DirectKind::Cons {
                            if end != start + 2 {
                                return None;
                            }
                            physical_words = physical_words.checked_add(2)?;
                            semantic_words = semantic_words.checked_add(2)?;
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
                                ObjectKind::Float => {
                                    let bits =
                                        source.direct_float_bits(space, start, header).ok()?;
                                    physical_words = physical_words.checked_add(2)?;
                                    semantic_words = semantic_words.checked_add(2)?;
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
                DetachFrame::FinishTuple { arity } => {
                    let len = usize::from(arity);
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
                    nodes[node_len] = PortableSmallNode::Tuple {
                        child_offset,
                        arity,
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
        let allocator = capture_allocator();
        let inner = ControlBox::try_new_in(
            PortableSmallMessageInner {
                vm: source.core.vm.clone(),
                nodes,
                child_indices,
                refs,
                node_len: u8::try_from(node_len).ok()?,
                child_len: u8::try_from(child_len).ok()?,
                ref_len: u8::try_from(ref_len).ok()?,
                root: root_idx,
                physical_words: u8::try_from(physical_words).ok()?,
                semantic_words: u8::try_from(semantic_words).ok()?,
            },
            allocator,
        )
        .ok()?;
        Some(PortableSmallMessage { inner })
    }

    /// Install a `PortableSmallMessage` directly into this receiver's vacant
    /// Young tail without allocating or re-interning atoms.
    ///
    /// Returns `Ok(None)` when the receiver requires Fragment placement,
    /// belongs to another VM domain, or lacks vacant Young tail capacity so the
    /// caller can fall back to `prepare_plan`.
    #[doc(hidden)]
    pub fn try_install_portable_small_message(
        &mut self,
        lease: &SchedulerTermLease,
        message: &PortableSmallMessage,
        allocation: Option<RegionSetIncomingMessageAllocation>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        mut ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<
        Option<(ExecutionWord, RegionSetFragmentInstallReport)>,
        RegionSetFragmentInstallFailure,
    > {
        if let Err(rejection) = self.validate_term_publication(lease) {
            return Err(RegionSetFragmentInstallFailure {
                rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                retirement_incident: false,
            });
        }
        let inner = &*message.inner;
        let semantic_words = usize::from(inner.semantic_words);
        let placement = allocation.map_or(HeapObjectPlacement::Fragment, |alloc| {
            alloc.placement(Some(semantic_words))
        });
        if placement != HeapObjectPlacement::Heap {
            return Ok(None);
        }
        let Some(core) = self.core.as_deref_mut() else {
            return Ok(None);
        };
        if core.vm != inner.vm || core.validate_geometry().is_err() {
            return Ok(None);
        }
        let physical_words = usize::from(inner.physical_words);
        let start_base = core.descriptor.young_len;
        let end = if physical_words == 0 {
            if start_base > core.descriptor.young_capacity {
                return Ok(None);
            }
            start_base
        } else {
            let Some(end) = start_base.checked_add(physical_words) else {
                return Ok(None);
            };
            if end > core.descriptor.young_capacity
                || !collection::direct_tail_fits(core.descriptor, end)
            {
                return Ok(None);
            }
            end
        };

        let node_len = usize::from(inner.node_len);
        if node_len == 0
            || node_len > MAX_PORTABLE_SMALL_NODES
            || usize::from(inner.root) >= node_len
        {
            return Ok(None);
        }

        // Pre-encode headers and scalar words before mutating `core.young`.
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
                        return Ok(None);
                    };
                    PreparedNodeEncoding::Immediate(word)
                }
                PortableSmallNode::Atom(index) => {
                    let Ok(word) = ExecutionWord::atom(index) else {
                        return Ok(None);
                    };
                    PreparedNodeEncoding::Immediate(word)
                }
                PortableSmallNode::LocalPid { id, serial } => {
                    let Ok(word) = ExecutionWord::local_pid(id, serial) else {
                        return Ok(None);
                    };
                    PreparedNodeEncoding::Immediate(word)
                }
                PortableSmallNode::FloatBits(bits) => {
                    if !f64::from_bits(bits).is_finite() {
                        return Ok(None);
                    }
                    let Ok(header) = ObjectStorageWord::header(ObjectKind::Float, 1) else {
                        return Ok(None);
                    };
                    PreparedNodeEncoding::Float { header, bits }
                }
                PortableSmallNode::LocalRef(ref_idx) => {
                    let ref_idx = usize::from(ref_idx);
                    if ref_idx >= usize::from(inner.ref_len) {
                        return Ok(None);
                    }
                    let payload = inner.refs[ref_idx];
                    let Ok(words) = payload.object_words() else {
                        return Ok(None);
                    };
                    PreparedNodeEncoding::LocalRef {
                        words,
                        physical_words: payload.physical_words() as u8,
                    }
                }
                PortableSmallNode::Cons { head, tail } => {
                    if usize::from(head) >= idx || usize::from(tail) >= idx {
                        return Ok(None);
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
                        return Ok(None);
                    }
                    for child_node in inner.child_indices[offset..offset + len].iter().copied() {
                        if usize::from(child_node) >= idx {
                            return Ok(None);
                        }
                    }
                    let Ok(header) = ObjectStorageWord::header(ObjectKind::Tuple, u64::from(arity))
                    else {
                        return Ok(None);
                    };
                    PreparedNodeEncoding::Tuple {
                        header,
                        child_offset,
                        arity,
                    }
                }
            };
        }

        let mut built_words = [ExecutionWord::nil(); MAX_PORTABLE_SMALL_NODES];
        let mut cursor = start_base;
        for idx in 0..node_len {
            built_words[idx] = match prepared[idx] {
                PreparedNodeEncoding::Immediate(word) => word,
                PreparedNodeEncoding::Float { header, bits } => {
                    core.young.words[cursor] = header;
                    core.young.words[cursor + 1] = ObjectStorageWord::from_raw(bits);
                    let Ok(word) = write_young_direct_metadata(
                        core,
                        cursor,
                        2,
                        DirectStartShape::Boxed,
                        DirectKind::Boxed,
                    ) else {
                        return Err(RegionSetFragmentInstallFailure {
                            rejection: RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                            retirement_incident: false,
                        });
                    };
                    cursor += 2;
                    word
                }
                PreparedNodeEncoding::LocalRef {
                    words,
                    physical_words: ref_words,
                } => {
                    let ref_words = usize::from(ref_words);
                    core.young.words[cursor..cursor + ref_words]
                        .copy_from_slice(&words[..ref_words]);
                    let Ok(word) = write_young_direct_metadata(
                        core,
                        cursor,
                        ref_words,
                        DirectStartShape::Boxed,
                        DirectKind::Boxed,
                    ) else {
                        return Err(RegionSetFragmentInstallFailure {
                            rejection: RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                            retirement_incident: false,
                        });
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
                    ) else {
                        return Err(RegionSetFragmentInstallFailure {
                            rejection: RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                            retirement_incident: false,
                        });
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
                    ) else {
                        return Err(RegionSetFragmentInstallFailure {
                            rejection: RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                            retirement_incident: false,
                        });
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
                ..RegionSetHeapWordObservation::default()
            });
        }
        let exported = built_words[usize::from(inner.root)];
        let report = RegionSetFragmentInstallReport {
            imported_allocation_words: semantic_words,
            exported_roots: 1,
            replacement_young_binary_words: binary_vheap_base.young_binary_words,
            replacement_old_binary_words: binary_vheap_base.old_binary_words,
            imported_young_binary_words: 0,
            imported_young_binary_leases: 0,
            placed_in_fragment: false,
        };
        Ok(Some((exported, report)))
    }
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
                .try_install_portable_small_message(
                    &domain.lease,
                    &portable,
                    Some(RegionSetIncomingMessageAllocation::new(233)),
                    RegionSetFragmentInstallVHeapBase::default(),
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

        // Now test direct Young-tail fast install with priority reference event tracking.
        let mut fast_receiver = build_owner_with_young_capacity(&domain, 64);
        let mut observed_refs = Vec::new();
        let mut record_ref = |ids: [u32; 3]| observed_refs.push(ids);
        let (installed_word, report) = fast_receiver
            .try_install_portable_small_message(
                &domain.lease,
                &portable,
                Some(RegionSetIncomingMessageAllocation::new(233)),
                RegionSetFragmentInstallVHeapBase::default(),
                Some(&mut record_ref),
            )
            .unwrap()
            .expect("vacant Young tail accepts PortableSmallMessage");
        assert_eq!(report.imported_allocation_words, portable.copy_words());
        assert!(!report.placed_in_fragment);
        assert_eq!(observed_refs, vec![[1 << 16, 44, 55], [11, 22, 33]]);
        assert!(roots_exact_equal(
            &sender,
            source_root,
            &fast_receiver,
            installed_word,
        ));

        sender.close();
        fallback_receiver.close();
        fast_receiver.close();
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
}
