//! Native handle metadata; OTP retains descriptor and time-option semantics.

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_resources::native_trap::{BlockingSubmitError, trap_blocking_resume_future_with};

use crate::handles::selected_handle_from_resource;
use crate::trap::{FileReply, FileTrapTerminal, file_resume_recipe};

struct Seed;
struct Continuation {
    root: YieldingRootId,
    admission_refused: bool,
}

impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        1
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [root] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(Continuation {
            root: *root,
            admission_refused: false,
        }))
    }
}

impl YieldingBifContinuation for Continuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.admission_refused {
            context.raise_system_limit()?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        let handle = context
            .resource_ref(self.root)?
            .and_then(|reference| selected_handle_from_resource(&reference).ok());
        let Some(handle) = handle else {
            context.raise_error(&[], |builder, _| {
                let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
                builder.select_result(reason)
            })?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        };
        match trap_blocking_resume_future_with(
            move |token| {
                let guard = handle
                    .file_ref()
                    .lock()
                    .expect("handle metadata lock poisoned");
                if token.is_cancelled() {
                    return FileTrapTerminal::Return(FileReply::error_named("closed"));
                }
                let Some(file) = guard.as_ref() else {
                    return FileTrapTerminal::Return(FileReply::error_named("einval"));
                };
                let file = match file.host() {
                    Ok(file) => file,
                    Err(_) => return FileTrapTerminal::Return(FileReply::error_named("enotsup")),
                };
                let reply = match erly_file_host_core::fs_ops::read_handle_info(
                    file,
                    erly_file::FileTimeFormat::Posix,
                ) {
                    Ok(info) => crate::reply::selected_file_info_record(info),
                    Err(error) => crate::reply::selected_error_posix(error),
                };
                FileTrapTerminal::Return(reply)
            },
            file_resume_recipe,
            || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                self.admission_refused = true;
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }
}

/// Return native handle metadata with POSIX times for OTP's wrapper.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_handle_info_nif",
    arity = 1,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn read_handle_info_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed))
}
