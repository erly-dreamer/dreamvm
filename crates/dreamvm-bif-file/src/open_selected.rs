//! Process-owned `prim_file:open/2` continuation.

use std::path::PathBuf;

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_process::ProcessBifContext;
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;
use dreamvm_term::Pid;

use crate::path_collector::{PathCollection, PathCollector, PathPolicy};
use crate::trap::{
    FileReply, FileTrapTerminal, LIST_SLICE, admit_blocking_trap, file_resume_recipe, finish_reply,
};

struct OpenSeed {
    source: dreamvm_process::SelectedLoaderFileSource,
    owner: dreamvm_resources::ResourceOwner,
    encoding: crate::NativeNameEncoding,
}

impl YieldingBifSeed for OpenSeed {
    fn root_seed_count(&self) -> usize {
        2
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 2).then_some(YieldingRootSeed::Argument(index))
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [path, modes] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(OpenContinuation {
            source: Some(self.source),
            owner: Some(self.owner),
            path: {
                let mut collector = PathCollector::for_mutation(*path, self.encoding);
                collector.policy = PathPolicy::Open(self.encoding);
                collector
            },
            collected_path: None,
            modes: *modes,
            flags: Default::default(),
            seen_mode: false,
            pending_head: None,
        }))
    }
}

struct OpenContinuation {
    source: Option<dreamvm_process::SelectedLoaderFileSource>,
    owner: Option<dreamvm_resources::ResourceOwner>,
    path: PathCollector,
    collected_path: Option<PathBuf>,
    modes: YieldingRootId,
    flags: crate::handles::SelectedOpenModes,
    seen_mode: bool,
    pending_head: Option<YieldingRootId>,
}

impl YieldingBifContinuation for OpenContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.collected_path.is_none() {
            match self.path.resume(context)? {
                PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
                PathCollection::Invalid => {
                    return finish_reply(context, FileReply::error_named("badarg"));
                }
                PathCollection::Untranslatable => {
                    return finish_reply(context, FileReply::error_named("no_translation"));
                }
                PathCollection::Complete(path) => self.collected_path = Some(path),
            }
        }
        let mut proper = None;
        for _ in 0..LIST_SLICE {
            if self.pending_head.is_none() {
                match context.pop_list_root(self.modes)? {
                    YieldingListCell::Nil => {
                        proper = Some(true);
                        break;
                    }
                    YieldingListCell::Improper => {
                        if !self.seen_mode {
                            return finish_reply(context, FileReply::error_named("badarg"));
                        }
                        proper = Some(false);
                        break;
                    }
                    YieldingListCell::Cons { head } => {
                        self.seen_mode = true;
                        self.pending_head = Some(head);
                    }
                }
            }
            let head = self
                .pending_head
                .ok_or(YieldingResumeFailure::InvalidRoot)?;
            if let Some(atom) = context.atom_identity(head)? {
                match atom.as_str() {
                    "read_ahead" => {
                        self.flags
                            .displaced_ahead
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        self.flags.displaced_ahead.push(std::mem::replace(
                            &mut self.flags.read_ahead_source,
                            dreamvm_term::OwnedTerm::portable_small(64 * 1024)
                                .expect("read ahead immediate"),
                        ));
                    }
                    "read" => {
                        self.flags.read = true;
                        self.flags.data_readable = true;
                        self.flags.data_read_selected = true;
                    }
                    "write" => {
                        self.flags.write = true;
                        if !self.flags.data_read_selected {
                            self.flags.data_readable = false;
                        }
                    }
                    "append" => self.flags.append = true,
                    "exclusive" => self.flags.exclusive = true,
                    "sync" => self.flags.sync = true,
                    "directory" => self.flags.directory = true,
                    "skip_type_check" => self.flags.skip_type_check = true,
                    _ => {}
                }
            }
            if context.tuple_arity(head)? == Some(2) {
                let tag = context.retain_tuple_element(head, 0)?;
                let is_ahead = context.atom_identity(tag);
                let released = context.release_root(tag);
                let is_ahead = is_ahead?.is_some_and(|atom| atom.as_str() == "read_ahead");
                released?;
                if is_ahead {
                    self.flags
                        .displaced_ahead
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let value = context.retain_tuple_element(head, 1)?;
                    // Keep the original mode head if detach refuses, and release
                    // the temporary value seat after its exact source is restored.
                    let result = (|| {
                        let mut owned = context.take_owned_roots(&[value])?;
                        let source = owned.pop().ok_or(YieldingResumeFailure::InvalidRoot)?;
                        Ok::<_, YieldingResumeFailure>(source)
                    })();
                    let source = match result {
                        Ok(result) => result,
                        Err(error) => {
                            context.release_root(value)?;
                            return Err(error);
                        }
                    };
                    self.flags
                        .displaced_ahead
                        .push(std::mem::replace(&mut self.flags.read_ahead_source, source));
                }
            }
            context.release_root(head)?;
            self.pending_head = None;
        }
        let Some(proper) = proper else {
            return Ok(YieldingBifStep::Yielded { reductions: 1 });
        };
        context.release_root(self.modes)?;
        let path = self
            .collected_path
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let owner = self
            .owner
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let flags = std::mem::take(&mut self.flags);
        let source = self
            .source
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |token| {
                    crate::handles::selected_open(&path, flags, proper, owner, &token, &source)
                },
                file_resume_recipe,
                || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
            ),
        )
    }
}

/// Open a raw file owned by the calling process on the dirty-I/O pool.
/// The descriptor retains the controlling identity and closes on owner death.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "open",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_open_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("open caller terminal");
    }
    let owner = match dreamvm_resources::ResourceOwner::current() {
        Ok(owner)
            if owner.pid().exact_local_identity_key() == caller.exact_local_identity_key() =>
        {
            owner
        }
        _ => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("open owner terminal");
        }
    };
    let Some(source) = process.take_loader_file_source() else {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("open loader source terminal");
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(OpenSeed {
        source,
        owner,
        encoding: crate::encoding::resolve_native_name_encoding(),
    }))
}
