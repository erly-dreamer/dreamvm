//! Process-owned `prim_file` positioned-I/O continuations.

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_resources::async_bif::owning_pid_attribution;
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;
use dreamvm_term::{Pid, RegionSetNumber};
use erly_symbols::Atom;
use num_traits::ToPrimitive as _;

use crate::handles::{SelectedHandleFailure, selected_handle_from_resource};
use crate::pread_pwrite::{
    SelectedListTerminal, SelectedPosition, SelectedPositionedRequest, SelectedPositionedTerminal,
    run_selected_positioned,
};
use crate::trap::{
    BYTE_SLICE, FileReply, FileTrapTerminal, LIST_SLICE, admit_blocking_trap, file_resume_recipe,
    finish_function_clause, finish_reply, handle_failure,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    PreadOne,
    PreadMany,
    PwriteOne,
    PwriteMany,
}

impl Operation {
    const fn arity(self) -> usize {
        match self {
            Self::PreadOne | Self::PwriteOne => 3,
            Self::PreadMany | Self::PwriteMany => 2,
        }
    }
}

struct PositionedSeed {
    operation: Operation,
    owner: Option<Pid>,
}

impl PositionedSeed {
    fn start(operation: Operation) -> YieldingBifStart {
        YieldingBifStart::new(Self {
            operation,
            owner: owning_pid_attribution(),
        })
    }
}

impl YieldingBifSeed for PositionedSeed {
    fn root_seed_count(&self) -> usize {
        self.operation.arity()
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.operation.arity()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !snapshots.is_empty() || roots.len() != self.operation.arity() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let byte_collector =
            (self.operation == Operation::PwriteOne).then(|| ByteCollector::new(roots[2]));
        Ok(Box::new(PositionedContinuation {
            operation: self.operation,
            owner: self.owner,
            roots: roots.to_vec().into_boxed_slice(),
            descriptor: DescriptorDecoder::new(roots[0], false),
            handle: None,
            byte_collector,
            scalar_bytes: None,
            pread_pairs: Vec::new(),
            pwrite_pairs: Vec::new(),
            current_offset: None,
            pending_head: None,
            pending_size: None,
            pending_bytes: None,
            list_terminal: None,
            finished: false,
        }))
    }
}

#[derive(Clone, Copy)]
enum BytePiece {
    Value(YieldingRootId),
    ListTail(YieldingRootId),
    Binary {
        root: YieldingRootId,
        offset: usize,
        len: usize,
    },
}

pub(crate) struct ByteCollector {
    stack: Vec<BytePiece>,
    bytes: Vec<u8>,
}

pub(crate) enum ByteCollection {
    Pending,
    Complete(Vec<u8>),
    Invalid,
}

impl ByteCollector {
    pub(crate) fn new(root: YieldingRootId) -> Self {
        Self {
            stack: vec![BytePiece::ListTail(root)],
            bytes: Vec::new(),
        }
    }

    pub(crate) fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<ByteCollection, YieldingResumeFailure> {
        let mut budget = BYTE_SLICE;
        while budget != 0 {
            let Some(piece) = self.stack.pop() else {
                return Ok(ByteCollection::Complete(std::mem::take(&mut self.bytes)));
            };
            match piece {
                BytePiece::Binary { root, offset, len } => {
                    let copy = len.min(budget);
                    self.bytes
                        .try_reserve(copy)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let start = self.bytes.len();
                    self.bytes.resize(start + copy, 0);
                    if !context.copy_binary_window(root, offset, &mut self.bytes[start..])? {
                        self.bytes.truncate(start);
                        return Ok(ByteCollection::Invalid);
                    }
                    budget -= copy;
                    if copy == len {
                        context.release_root(root)?;
                    } else {
                        self.stack.push(BytePiece::Binary {
                            root,
                            offset: offset + copy,
                            len: len - copy,
                        });
                    }
                }
                BytePiece::Value(root) | BytePiece::ListTail(root) => {
                    if let Some(len) = context.binary_len(root)? {
                        self.stack.push(BytePiece::Binary {
                            root,
                            offset: 0,
                            len,
                        });
                        continue;
                    }
                    if let Some(byte) = context.small_integer(root)? {
                        if matches!(piece, BytePiece::ListTail(_)) {
                            context.release_root(root)?;
                            return Ok(ByteCollection::Invalid);
                        }
                        let Ok(byte) = u8::try_from(byte) else {
                            context.release_root(root)?;
                            return Ok(ByteCollection::Invalid);
                        };
                        self.bytes
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        self.bytes.push(byte);
                        context.release_root(root)?;
                        budget -= 1;
                        continue;
                    }
                    match context.pop_list_root(root)? {
                        YieldingListCell::Cons { head } => {
                            self.stack
                                .try_reserve(2)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            self.stack.push(BytePiece::ListTail(root));
                            self.stack.push(BytePiece::Value(head));
                            budget -= 1;
                        }
                        YieldingListCell::Nil => {
                            context.release_root(root)?;
                            budget -= 1;
                        }
                        YieldingListCell::Improper => {
                            context.release_root(root)?;
                            return Ok(ByteCollection::Invalid);
                        }
                    }
                }
            }
        }
        Ok(ByteCollection::Pending)
    }

    pub(crate) fn release_pending(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        for piece in self.stack.drain(..) {
            let root = match piece {
                BytePiece::Value(root)
                | BytePiece::ListTail(root)
                | BytePiece::Binary { root, .. } => root,
            };
            context.release_root(root)?;
        }
        Ok(())
    }
}

struct PositionedContinuation {
    operation: Operation,
    owner: Option<Pid>,
    roots: Box<[YieldingRootId]>,
    descriptor: DescriptorDecoder,
    handle: Option<crate::handles::SelectedFileDescriptor>,
    byte_collector: Option<ByteCollector>,
    scalar_bytes: Option<Vec<u8>>,
    pread_pairs: Vec<(SelectedPosition, SelectedPosition)>,
    pwrite_pairs: Vec<(SelectedPosition, Vec<u8>)>,
    current_offset: Option<YieldingRootId>,
    pending_head: Option<YieldingRootId>,
    pending_size: Option<YieldingRootId>,
    pending_bytes: Option<Vec<u8>>,
    list_terminal: Option<SelectedListTerminal>,
    finished: bool,
}

fn position(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<SelectedPosition, YieldingResumeFailure> {
    let value = match context.number(root)? {
        Some(RegionSetNumber::Small(value)) => u64::try_from(value)
            .map(SelectedPosition::Value)
            .unwrap_or(SelectedPosition::Einval),
        Some(RegionSetNumber::BigInt(value)) => value
            .to_u64()
            .map(SelectedPosition::Value)
            .unwrap_or(SelectedPosition::Einval),
        Some(RegionSetNumber::Float(_)) => SelectedPosition::Einval,
        None => SelectedPosition::Badarg,
    };
    Ok(value)
}

// The original FD and retained Data seats stay
// in the existing slab until decoding or exception publication commits.
pub(crate) struct DescriptorDecoder {
    root: YieldingRootId,
    data: Option<YieldingRootId>,
    valid_tag: Option<bool>,
    read_number: bool,
    released: bool,
}

pub(crate) enum DescriptorDecoded {
    Handle(crate::handles::SelectedFileDescriptor),
    Terminal(YieldingBifStep),
}

impl DescriptorDecoder {
    pub(crate) fn new(root: YieldingRootId, read_number: bool) -> Self {
        Self {
            root,
            data: None,
            valid_tag: None,
            read_number,
            released: false,
        }
    }

    pub(crate) fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        owner: &Pid,
    ) -> Result<DescriptorDecoded, YieldingResumeFailure> {
        if self.valid_tag.is_none() {
            if context.tuple_arity(self.root)? != Some(3) {
                return finish_function_clause(context).map(DescriptorDecoded::Terminal);
            }
            let tag = context.retain_tuple_element(self.root, 0)?;
            let valid = context
                .atom_identity(tag)
                .map(|atom| atom.is_some_and(|atom| atom.as_str() == "file_descriptor"));
            let released = context.release_root(tag);
            self.valid_tag = Some(valid?);
            released?;
        }
        if self.valid_tag != Some(true) {
            return finish_function_clause(context).map(DescriptorDecoded::Terminal);
        }
        let data = match self.data {
            Some(data) => data,
            None => {
                let data = context.retain_tuple_element(self.root, 2)?;
                self.data = Some(data);
                data
            }
        };
        let fields = context.owner_resource_map_fields(data, owner, self.read_number)?;
        let Some(fields) = fields else {
            return self.badmatch(context, data);
        };
        if fields.owner_matches.is_none() {
            return self.badmatch(context, data);
        }
        if fields.owner_matches != Some(true) {
            return handle_failure(context, SelectedHandleFailure::NotController)
                .map(DescriptorDecoded::Terminal);
        }
        if self.read_number && !fields.buffer_present {
            return finish_reply(context, FileReply::error_named("ebadf"))
                .map(DescriptorDecoded::Terminal);
        }
        if self.read_number && fields.number.is_none() {
            return self.badmatch(context, data);
        }
        if !fields.resource_present {
            return self.badmatch(context, data);
        }
        let Some(reference) = fields.resource else {
            return finish_reply(context, FileReply::error_named("badarg"))
                .map(DescriptorDecoded::Terminal);
        };
        let handle = match selected_handle_from_resource(&reference) {
            Ok(handle) => handle,
            Err(_) => {
                return finish_reply(context, FileReply::error_named("badarg"))
                    .map(DescriptorDecoded::Terminal);
            }
        };
        let buffer = fields.buffer.and_then(|reference| {
            std::sync::Arc::downcast::<dreamvm_resources::prim_buffer::PrimBufferResource>(
                reference.clone_any_arc(),
            )
            .ok()
        });
        Ok(DescriptorDecoded::Handle(
            crate::handles::SelectedFileDescriptor {
                handle,
                read_state: crate::handles::SelectedReadState {
                    ahead: fields.number.flatten(),
                    buffer_present: fields.buffer_present,
                    buffer,
                },
            },
        ))
    }

    pub(crate) fn release(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if self.released {
            return Ok(());
        }
        if let Some(data) = self.data {
            context.release_root(data)?;
            self.data = None;
        }
        context.release_root(self.root)?;
        self.released = true;
        Ok(())
    }

    fn badmatch(
        &self,
        context: &mut YieldingResumeContext<'_>,
        data: YieldingRootId,
    ) -> Result<DescriptorDecoded, YieldingResumeFailure> {
        crate::trap::raise_badmatch(context, data)?;
        Ok(DescriptorDecoded::Terminal(YieldingBifStep::Complete {
            reductions: 1,
        }))
    }
}

fn resume_recipe(
    terminal: SelectedPositionedTerminal,
) -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
    match terminal {
        SelectedPositionedTerminal::Reply(reply) => {
            file_resume_recipe(FileTrapTerminal::Return(reply))
        }
        SelectedPositionedTerminal::FunctionClause => {
            file_resume_recipe(FileTrapTerminal::RaiseFunctionClause)
        }
    }
}

impl PositionedContinuation {
    fn ensure_handle(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        if self.handle.is_some() {
            return Ok(None);
        }
        let owner = self
            .owner
            .as_ref()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        match self.descriptor.resume(context, owner)? {
            DescriptorDecoded::Handle(handle) => self.handle = Some(handle),
            DescriptorDecoded::Terminal(step) => return Ok(Some(step)),
        }
        self.descriptor.release(context)?;
        Ok(None)
    }

    fn collect_scalar_bytes(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        let Some(collector) = self.byte_collector.as_mut() else {
            return Ok(None);
        };
        match collector.resume(context)? {
            ByteCollection::Pending => Ok(Some(YieldingBifStep::Yielded { reductions: 1 })),
            ByteCollection::Invalid => {
                collector.release_pending(context)?;
                Ok(Some(finish_reply(
                    context,
                    FileReply::error(Atom::known("badarg")),
                )?))
            }
            ByteCollection::Complete(bytes) => {
                self.scalar_bytes = Some(bytes);
                self.byte_collector = None;
                Ok(None)
            }
        }
    }

    fn retain_pair(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<bool, YieldingResumeFailure> {
        let cursor = self.roots[1];
        if self.pending_head.is_none() {
            match context.pop_list_root(cursor)? {
                YieldingListCell::Nil => {
                    context.release_root(cursor)?;
                    self.finished = true;
                    return Ok(false);
                }
                YieldingListCell::Improper => {
                    context.release_root(cursor)?;
                    self.list_terminal = Some(SelectedListTerminal::FunctionClause);
                    self.finished = true;
                    return Ok(false);
                }
                YieldingListCell::Cons { head } => self.pending_head = Some(head),
            }
        }
        let head = self
            .pending_head
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        if context.tuple_arity(head)? != Some(2) {
            context.release_root(head)?;
            self.pending_head = None;
            context.release_root(cursor)?;
            self.list_terminal = Some(SelectedListTerminal::FunctionClause);
            self.finished = true;
            return Ok(false);
        }
        if self.current_offset.is_none() {
            self.current_offset = Some(context.retain_tuple_element(head, 0)?);
        }
        if self.pending_size.is_none() {
            self.pending_size = Some(context.retain_tuple_element(head, 1)?);
        }
        Ok(true)
    }

    fn release_pair(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if let Some(root) = self.current_offset {
            context.release_root(root)?;
            self.current_offset = None;
        }
        if let Some(root) = self.pending_size {
            context.release_root(root)?;
            self.pending_size = None;
        }
        if let Some(root) = self.pending_head {
            context.release_root(root)?;
            self.pending_head = None;
        }
        Ok(())
    }

    fn parse_pread_list(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        for _ in 0..LIST_SLICE {
            self.pread_pairs
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            if !self.retain_pair(context)? {
                return Ok(None);
            }
            let offset = position(
                context,
                self.current_offset
                    .ok_or(YieldingResumeFailure::InvalidRoot)?,
            )?;
            let size = position(
                context,
                self.pending_size
                    .ok_or(YieldingResumeFailure::InvalidRoot)?,
            )?;
            // No fallible allocation follows the decoded pair before it becomes durable.
            self.pread_pairs.push((offset, size));
            self.release_pair(context)?;
        }
        Ok(Some(YieldingBifStep::Yielded { reductions: 1 }))
    }

    fn parse_pwrite_list(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        self.pwrite_pairs
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        if self.pending_bytes.is_none() {
            if self.byte_collector.is_none() {
                if !self.retain_pair(context)? {
                    return Ok(None);
                }
                let data = self
                    .pending_size
                    .ok_or(YieldingResumeFailure::InvalidRoot)?;
                self.byte_collector = Some(ByteCollector::new(data));
                self.pending_size = None;
            }
            let collector = self
                .byte_collector
                .as_mut()
                .ok_or(YieldingResumeFailure::InvalidRoot)?;
            match collector.resume(context)? {
                ByteCollection::Pending => {
                    return Ok(Some(YieldingBifStep::Yielded { reductions: 1 }));
                }
                ByteCollection::Invalid => {
                    collector.release_pending(context)?;
                    self.byte_collector = None;
                    self.release_pair(context)?;
                    self.list_terminal = Some(SelectedListTerminal::Badarg);
                    self.finished = true;
                    return Ok(None);
                }
                ByteCollection::Complete(bytes) => {
                    self.pending_bytes = Some(bytes);
                    self.byte_collector = None;
                }
            }
        }
        let offset = position(
            context,
            self.current_offset
                .ok_or(YieldingResumeFailure::InvalidRoot)?,
        )?;
        let bytes = self
            .pending_bytes
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        self.pwrite_pairs.push((offset, bytes));
        self.release_pair(context)?;
        Ok(Some(YieldingBifStep::Yielded { reductions: 1 }))
    }

    fn submit(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        request: SelectedPositionedRequest,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |token| run_selected_positioned(request, token),
                resume_recipe,
                || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
            ),
        )
    }

    fn run(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.operation == Operation::PwriteOne
            && let Some(step) = self.collect_scalar_bytes(context)?
        {
            return Ok(step);
        }
        if let Some(step) = self.ensure_handle(context)? {
            return Ok(step);
        }

        match self.operation {
            Operation::PreadOne => {
                let offset = position(context, self.roots[1])?;
                let size = position(context, self.roots[2])?;
                let handle = self
                    .handle
                    .take()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                self.submit(
                    context,
                    SelectedPositionedRequest::PreadOne {
                        handle,
                        offset,
                        size,
                    },
                )
            }
            Operation::PwriteOne => {
                let offset = position(context, self.roots[1])?;
                let handle = self
                    .handle
                    .take()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let data = self
                    .scalar_bytes
                    .take()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                self.submit(
                    context,
                    SelectedPositionedRequest::PwriteOne {
                        handle,
                        offset,
                        data,
                    },
                )
            }
            Operation::PreadMany => {
                if !self.finished
                    && let Some(step) = self.parse_pread_list(context)?
                {
                    return Ok(step);
                }
                if self.pread_pairs.is_empty()
                    && self.list_terminal == Some(SelectedListTerminal::FunctionClause)
                {
                    return finish_function_clause(context);
                }
                let handle = self
                    .handle
                    .take()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let pairs = std::mem::take(&mut self.pread_pairs);
                let terminal = self.list_terminal.take();
                self.submit(
                    context,
                    SelectedPositionedRequest::PreadMany {
                        handle,
                        pairs,
                        terminal,
                    },
                )
            }
            Operation::PwriteMany => {
                if !self.finished
                    && let Some(step) = self.parse_pwrite_list(context)?
                {
                    return Ok(step);
                }
                let handle = self
                    .handle
                    .take()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let pairs = std::mem::take(&mut self.pwrite_pairs);
                let terminal = self.list_terminal.take();
                self.submit(
                    context,
                    SelectedPositionedRequest::PwriteMany {
                        handle,
                        pairs,
                        terminal,
                    },
                )
            }
        }
    }
}

impl YieldingBifContinuation for PositionedContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        self.run(context)
    }
}

#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "pread",
    arity = 3,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn pread3_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(PositionedSeed::start(Operation::PreadOne))
}

#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "pread",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn pread2_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(PositionedSeed::start(Operation::PreadMany))
}

#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "pwrite",
    arity = 3,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn pwrite3_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(PositionedSeed::start(Operation::PwriteOne))
}

#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "pwrite",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn pwrite2_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(PositionedSeed::start(Operation::PwriteMany))
}
