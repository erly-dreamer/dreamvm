//! Process-owned `prim_file` operations on an open raw-file handle.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_process::ProcessBifContext;
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;
use dreamvm_term::{Pid, RegionSetNumber};
use erly_symbols::Atom;

use crate::positioned_selected::{
    ByteCollection, ByteCollector, DescriptorDecoded, DescriptorDecoder,
};
use crate::trap::{FileReply, FileTrapTerminal, admit_blocking_trap, file_resume_recipe};

#[derive(Clone, Copy)]
enum HandleOperation {
    Close,
    Write,
    Read,
    ReadLine,
    Position,
    Truncate,
    Sync,
    Datasync,
    Advise,
    Allocate,
    GetHandle,
}

struct HandleSeed {
    operation: HandleOperation,
    owner: Pid,
}

impl YieldingBifSeed for HandleSeed {
    fn root_seed_count(&self) -> usize {
        match self.operation {
            HandleOperation::Close
            | HandleOperation::ReadLine
            | HandleOperation::Truncate
            | HandleOperation::Sync
            | HandleOperation::Datasync
            | HandleOperation::GetHandle => 1,
            HandleOperation::Write | HandleOperation::Read | HandleOperation::Position => 2,
            HandleOperation::Allocate => 3,
            HandleOperation::Advise => 4,
        }
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.root_seed_count()).then_some(YieldingRootSeed::Argument(index))
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if roots.len() != self.root_seed_count() || !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(HandleContinuation {
            operation: self.operation,
            owner: self.owner,
            prepared_bytes: None,
            prepared_seek: None,
            prepared_size: None,
            prepared_range: None,
            prepared_advice: None,
            descriptor: DescriptorDecoder::new(
                roots[0],
                matches!(
                    self.operation,
                    HandleOperation::Read | HandleOperation::ReadLine
                ),
            ),
            handle: None,
            bytes: matches!(self.operation, HandleOperation::Write)
                .then(|| ByteCollector::new(roots[1])),
            size: matches!(
                self.operation,
                HandleOperation::Read | HandleOperation::Position
            )
            .then(|| roots[1]),
            range: matches!(
                self.operation,
                HandleOperation::Allocate | HandleOperation::Advise
            )
            .then(|| (roots[1], roots[2])),
            advice: matches!(self.operation, HandleOperation::Advise).then(|| roots[3]),
        }))
    }
}

struct HandleContinuation {
    operation: HandleOperation,
    owner: Pid,
    descriptor: DescriptorDecoder,
    handle: Option<crate::handles::SelectedFileDescriptor>,
    bytes: Option<ByteCollector>,
    size: Option<YieldingRootId>,
    range: Option<(YieldingRootId, YieldingRootId)>,
    advice: Option<YieldingRootId>,
    prepared_bytes: Option<Option<Vec<u8>>>,
    prepared_seek: Option<(crate::handles::SelectedSeekMark, Option<RegionSetNumber>)>,
    prepared_size: Option<Option<RegionSetNumber>>,
    prepared_range: Option<(Option<RegionSetNumber>, Option<RegionSetNumber>)>,
    prepared_advice: Option<Option<Atom>>,
}

impl YieldingBifContinuation for HandleContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.handle.is_none() {
            match self.descriptor.resume(context, &self.owner)? {
                DescriptorDecoded::Handle(handle) => self.handle = Some(handle),
                DescriptorDecoded::Terminal(step) => return Ok(step),
            }
        }
        self.descriptor.release(context)?;
        if self.prepared_bytes.is_none() {
            let bytes = if let Some(collector) = self.bytes.as_mut() {
                match collector.resume(context)? {
                    ByteCollection::Pending => {
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    ByteCollection::Invalid => {
                        collector.release_pending(context)?;
                        None
                    }
                    ByteCollection::Complete(bytes) => Some(bytes),
                }
            } else {
                Some(Vec::new())
            };
            self.prepared_bytes = Some(bytes);
        }
        if self.prepared_seek.is_none() && matches!(self.operation, HandleOperation::Position) {
            use crate::handles::SelectedSeekMark;
            let root = self.size.ok_or(YieldingResumeFailure::InvalidRoot)?;
            let mark = |atom: Option<Atom>| match atom.as_ref().map(Atom::as_str) {
                Some("bof") => SelectedSeekMark::Bof,
                Some("cur") => SelectedSeekMark::Cur,
                Some("eof") => SelectedSeekMark::Eof,
                _ => SelectedSeekMark::Invalid,
            };
            let result = if context.tuple_arity(root)? == Some(2) {
                let origin = context.retain_tuple_element(root, 0)?;
                let offset = match context.retain_tuple_element(root, 1) {
                    Ok(offset) => offset,
                    Err(error) => {
                        context.release_root(origin)?;
                        return Err(error);
                    }
                };
                let result = (|| {
                    Ok::<_, YieldingResumeFailure>((
                        mark(context.atom_identity(origin)?),
                        context.number(offset)?,
                    ))
                })();
                let release_origin = context.release_root(origin);
                let release_offset = context.release_root(offset);
                let result = result?;
                release_origin?;
                release_offset?;
                result
            } else if let Some(atom) = context.atom_identity(root)? {
                match atom.as_str() {
                    "bof" | "cur" | "eof" => (mark(Some(atom)), Some(RegionSetNumber::Small(0))),
                    _ => (SelectedSeekMark::Bof, None),
                }
            } else {
                (SelectedSeekMark::Bof, context.number(root)?)
            };
            self.prepared_seek = Some(result);
        }
        if self.prepared_size.is_none()
            && !matches!(self.operation, HandleOperation::Position)
            && let Some(root) = self.size
        {
            self.prepared_size = Some(context.number(root)?);
        }
        if self.prepared_range.is_none()
            && let Some((offset, length)) = self.range
        {
            self.prepared_range = Some((context.number(offset)?, context.number(length)?));
        }
        if self.prepared_advice.is_none()
            && let Some(root) = self.advice
        {
            self.prepared_advice = Some(context.atom_identity(root)?);
        }
        // All decoded facts are now retained. Root withdrawal cannot make a
        // later allocation retry reconstruct an already consumed argument.
        if let Some(root) = self.size {
            context.release_root(root)?;
            self.size = None;
        }
        if let Some((offset, length)) = self.range {
            context.release_root(offset)?;
            context.release_root(length)?;
            self.range = None;
        }
        if let Some(root) = self.advice {
            context.release_root(root)?;
            self.advice = None;
        }
        let bytes = self
            .prepared_bytes
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let seek = self.prepared_seek.take();
        let size = self.prepared_size.take().flatten();
        let range = self.prepared_range.take();
        let advice = self.prepared_advice.take().flatten();
        let handle = self
            .handle
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let request = match self.operation {
            HandleOperation::Allocate => {
                let (offset, length) = range.ok_or(YieldingResumeFailure::InvalidRoot)?;
                crate::handles::SelectedHandleRequest::Allocate(handle, offset, length)
            }
            HandleOperation::Advise => {
                let (offset, length) = range.ok_or(YieldingResumeFailure::InvalidRoot)?;
                crate::handles::SelectedHandleRequest::Advise(handle, offset, length, advice)
            }
            HandleOperation::GetHandle => crate::handles::SelectedHandleRequest::GetHandle(handle),
            HandleOperation::Position => {
                let (mark, offset) = seek.ok_or(YieldingResumeFailure::InvalidRoot)?;
                crate::handles::SelectedHandleRequest::Position(handle, mark, offset)
            }
            HandleOperation::Truncate => crate::handles::SelectedHandleRequest::Truncate(handle),
            HandleOperation::Sync => crate::handles::SelectedHandleRequest::Sync(handle, false),
            HandleOperation::Datasync => crate::handles::SelectedHandleRequest::Sync(handle, true),
            HandleOperation::Read => crate::handles::SelectedHandleRequest::Read(handle, size),
            HandleOperation::ReadLine => crate::handles::SelectedHandleRequest::ReadLine(handle),
            HandleOperation::Close => crate::handles::SelectedHandleRequest::Close(handle),
            HandleOperation::Write => crate::handles::SelectedHandleRequest::Write(handle, bytes),
        };
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |token| crate::handles::selected_handle_io(request, token),
                file_resume_recipe,
                || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
            ),
        )
    }
}

fn start_handle<'call>(
    operation: HandleOperation,
    caller: &Pid,
    call: &mut NativeCall<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("file caller terminal");
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(HandleSeed {
        operation,
        owner: caller.clone(),
    }))
}

/// Close the descriptor on the dirty-I/O pool under its controlling identity.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "close",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_close_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Close, caller, call, process)
}

/// Write rooted iodata through the descriptor's existing resource owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "write",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_write_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Write, caller, call, process)
}

/// Read through the descriptor's existing sequential read-ahead state.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_read_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Read, caller, call, process)
}

/// Read a line, retaining unread bytes in the same descriptor owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_line",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_read_line_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::ReadLine, caller, call, process)
}

/// Perform the descriptor position operation through its current owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "position",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_position_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Position, caller, call, process)
}

/// Perform the descriptor truncate operation through its current owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "truncate",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_truncate_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Truncate, caller, call, process)
}

/// Perform the descriptor sync operation through its current owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "sync",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_sync_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Sync, caller, call, process)
}

/// Perform the descriptor datasync operation through its current owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "datasync",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_datasync_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Datasync, caller, call, process)
}

/// Return opaque native handle bytes under the descriptor's controlling identity.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "get_handle",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_get_handle_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::GetHandle, caller, call, process)
}

/// Recommend an access pattern for a controlled descriptor without changing its position.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "advise",
    arity = 4,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_advise_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Advise, caller, call, process)
}

/// Allocate a descriptor range without changing its current position.
/// Native allocation failures are returned as POSIX error tuples.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "allocate",
    arity = 3,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_allocate_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Allocate, caller, call, process)
}
