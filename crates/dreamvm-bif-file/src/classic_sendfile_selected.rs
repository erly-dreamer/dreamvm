//! Public classic-socket bridge; nonclassic operands keep OTP's wrapper.

use crate::handles::{SelectedHandleFailure, selected_handle_from_resource};
use crate::trap::{FileReply, FileTrapTerminal, file_resume_recipe};
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::{Pid, RegionSetIntegerSignMagnitude, RegionSetTermBuildRejection};
use erly_symbols::Atom;

#[dreamvm_bif_macro::bif(
    module = "file",
    name = "sendfile",
    arity = 5,
    cost = 1,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn file_sendfile_5_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("file caller terminal");
    }
    let reference = match args.with_term_ref(1, |socket| socket.retain_resource()) {
        Ok(Ok(Some(reference))) => reference,
        Ok(Ok(None)) => return NativeOutcome::NotHandled,
        _ => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("socket projection terminal");
        }
    };
    let Some(socket) = dreamvm_bif_inet::select_classic_sendfile_socket(&reference) else {
        return NativeOutcome::NotHandled;
    };
    let raw = args.with_term_ref(
        0,
        |fd| -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
            if fd.tuple_arity()? != Some(3) {
                return Ok(false);
            }
            let tag = fd
                .with_tuple_element(0, |tag| tag.as_atom())?
                .transpose()?
                .flatten();
            let module = fd
                .with_tuple_element(1, |module| module.as_atom())?
                .transpose()?
                .flatten();
            Ok(tag.is_some_and(|tag| tag.as_str() == "file_descriptor")
                && module.is_some_and(|module| module.as_str() == "prim_file"))
        },
    );
    match raw {
        Ok(Ok(true)) => NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed {
            caller: caller.clone(),
            socket,
        })),
        Ok(Ok(false)) => NativeOutcome::NotHandled,
        _ => call
            .raise(ExceptionSpec::RustPanic)
            .expect("descriptor projection terminal"),
    }
}

struct Seed {
    caller: Pid,
    socket: dreamvm_bif_inet::SelectedClassicSendfileSocket,
}
impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        5
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 5).then_some(YieldingRootSeed::Argument(index))
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [fd, socket_root, offset, count, options] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(Continuation {
            caller: self.caller,
            socket: Some(self.socket),
            roots: [*fd, *socket_root, *offset, *count, *options],
            option_head: None,
            option_tag: None,
            option_value: None,
            options_done: false,
            data: None,
        }))
    }
}
struct Continuation {
    caller: Pid,
    socket: Option<dreamvm_bif_inet::SelectedClassicSendfileSocket>,
    roots: [YieldingRootId; 5],
    option_head: Option<YieldingRootId>,
    option_tag: Option<YieldingRootId>,
    option_value: Option<YieldingRootId>,
    options_done: bool,
    data: Option<YieldingRootId>,
}
fn reply(
    context: &mut YieldingResumeContext<'_>,
    value: FileReply,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.return_term(&[], move |builder, _| {
        let result = value.build(builder)?;
        builder.select_result(result)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}
fn integer(value: RegionSetIntegerSignMagnitude) -> bool {
    !matches!(
        value,
        RegionSetIntegerSignMagnitude::Float | RegionSetIntegerSignMagnitude::NotInteger
    )
}
fn range(value: RegionSetIntegerSignMagnitude) -> Option<u64> {
    match value {
        RegionSetIntegerSignMagnitude::Nonnegative(value) if value <= i64::MAX as u64 => {
            Some(value)
        }
        _ => None,
    }
}
impl Continuation {
    fn options(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        for inspected in 0..64 {
            let head = match self.option_head {
                Some(head) => head,
                None => match context.pop_list_root(self.roots[4])? {
                    YieldingListCell::Nil => {
                        self.options_done = true;
                        return Ok(Some(YieldingBifStep::Yielded {
                            reductions: inspected + 1,
                        }));
                    }
                    YieldingListCell::Improper => {
                        return reply(context, FileReply::error_named("badarg")).map(Some);
                    }
                    YieldingListCell::Cons { head } => {
                        self.option_head = Some(head);
                        head
                    }
                },
            };
            if context
                .atom_identity(head)?
                .is_some_and(|atom| atom.as_str() == "chunk_size")
            {
                return reply(context, FileReply::error_named("badarg")).map(Some);
            }
            if let Some(arity) = context.tuple_arity(head)?
                && arity != 0
            {
                let tag = match self.option_tag {
                    Some(tag) => tag,
                    None => {
                        let tag = context.retain_tuple_element(head, 0)?;
                        self.option_tag = Some(tag);
                        tag
                    }
                };
                if context
                    .atom_identity(tag)?
                    .is_some_and(|atom| atom.as_str() == "chunk_size")
                {
                    if arity == 2 {
                        let value = match self.option_value {
                            Some(value) => value,
                            None => {
                                let value = context.retain_tuple_element(head, 1)?;
                                self.option_value = Some(value);
                                value
                            }
                        };
                        if !integer(context.integer_sign_magnitude(value)?) {
                            return reply(context, FileReply::error_named("badarg")).map(Some);
                        }
                    }
                    // proplists:get_value stops at the first matching key,
                    // including tuples with an arity other than two.
                    self.options_done = true;
                    return Ok(Some(YieldingBifStep::Yielded {
                        reductions: inspected + 1,
                    }));
                }
            }
            if let Some(value) = self.option_value.take() {
                context.release_root(value)?;
            }
            if let Some(tag) = self.option_tag.take() {
                context.release_root(tag)?;
            }
            context.release_root(head)?;
            self.option_head = None;
        }
        Ok(Some(YieldingBifStep::Yielded { reductions: 64 }))
    }
}
impl YieldingBifContinuation for Continuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.options_done
            && let Some(step) = self.options(context)?
        {
            return Ok(step);
        }
        let offset = context.integer_sign_magnitude(self.roots[2])?;
        let count = context.integer_sign_magnitude(self.roots[3])?;
        if !integer(offset) || !integer(count) {
            return reply(context, FileReply::error_named("badarg"));
        }
        let data = match self.data {
            Some(data) => data,
            None => {
                let data = context.retain_tuple_element(self.roots[0], 2)?;
                self.data = Some(data);
                data
            }
        };
        let Some(source) = context.resource_ref(data)? else {
            context.raise_error(&[data], |builder, roots| {
                let value = builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let tag = builder.atom(Atom::known("badmatch"))?;
                let reason = builder.tuple(&[tag, value])?;
                builder.select_result(reason)
            })?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        };
        match selected_handle_from_resource(&source, Some(&self.caller)) {
            Ok(_) => {}
            Err(SelectedHandleFailure::NotController) => {
                context.raise_error(&[], |builder, _| {
                    let reason = builder.atom(Atom::known("not_on_controlling_process"))?;
                    builder.select_result(reason)
                })?;
                return Ok(YieldingBifStep::Complete { reductions: 1 });
            }
            Err(SelectedHandleFailure::FunctionClause) => {
                context.raise_error(&[data], |builder, roots| {
                    let value = builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let tag = builder.atom(Atom::known("badmatch"))?;
                    let reason = builder.tuple(&[tag, value])?;
                    builder.select_result(reason)
                })?;
                return Ok(YieldingBifStep::Complete { reductions: 1 });
            }
        }
        let socket = self
            .socket
            .as_ref()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if let Err(reason) = socket.check_owner(&self.caller) {
            return reply(context, FileReply::error(reason));
        }
        let (Some(offset), Some(count)) = (range(offset), range(count)) else {
            return reply(context, FileReply::error_named("einval"));
        };
        if let Err(reason) = socket.check_transport() {
            return reply(context, FileReply::error(reason));
        }
        if tokio::runtime::Handle::try_current().is_err() {
            context.raise_error(&[], |builder, _| {
                let reason = builder.atom(Atom::known("no_runtime"))?;
                builder.select_result(reason)
            })?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(64 * 1024)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        bytes.resize(64 * 1024, 0);
        let (accounting, admission) = match dreamvm_resources::blocking_pool::admit_tokio_with_owner(
            dreamvm_resources::blocking_pool::current(),
        ) {
            Ok(pair) => pair,
            Err(_) => {
                context.raise_system_limit()?;
                return Ok(YieldingBifStep::Complete { reductions: 1 });
            }
        };
        let socket = self
            .socket
            .take()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let caller = self.caller.clone();
        let cancel = dreamvm_resources::CancelToken::new();
        let guard = dreamvm_resources::CancelOnDrop::new(cancel.clone());
        let future = Box::pin(async move {
            let duplicate_caller = caller.clone();
            let result = socket
                .transfer(
                    caller,
                    offset,
                    count,
                    move || {
                        crate::handles::duplicate_selected_sendfile_resource(
                            &source,
                            &duplicate_caller,
                        )
                        .map_err(|failure| match failure {
                            crate::handles::SelectedSendfileSourceFailure::Host(error) => error,
                            _ => std::io::Error::from(rustix::io::Errno::INVAL),
                        })
                    },
                    (accounting, admission),
                    bytes,
                    (cancel, guard),
                )
                .await;
            let value = match result {
                Ok(sent) => FileReply::ok_value(FileReply::integer(sent)),
                Err(reason) => FileReply::error(reason),
            };
            dreamvm_error::TrapCompletion::Resume(file_resume_recipe(FileTrapTerminal::Return(
                value,
            )))
        });
        Ok(YieldingBifStep::Trap {
            future,
            reductions: 1,
        })
    }
}
