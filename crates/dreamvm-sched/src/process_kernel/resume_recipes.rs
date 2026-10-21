//! Resume recipes for selected BIF settlements that re-enter a parked caller.

use crate::process_kernel::*;

/// Original callback bytes owned uniquely by the once-effect completion.
#[cfg(feature = "beam")]
pub(crate) struct SelectedInetSubscriptionResumeRecipe {
    pub(crate) reply: Vec<u8>,
}

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for SelectedInetSubscriptionResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let mut list = builder.nil()?;
            for byte in self.reply.iter().rev() {
                let head = builder.small(i64::from(*byte))?;
                list = builder.cons(head, list)?;
            }
            builder.select_result(list)
        });
        context.return_prepared_term_or_retry(self, plan)
    }
}

/// Sole scalar result owner of a non-atomic process-heap area observation.
#[cfg(feature = "beam")]
pub(crate) struct SelectedAllocatedAreasResumeRecipe {
    pub(crate) bytes: Option<usize>,
}

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for SelectedAllocatedAreasResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let Some(bytes) = self.bytes else {
            return Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        };
        context.return_term_or_retry(self, |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let name = builder.atom(erly_symbols::Atom::known("process_heap"))?;
            let bytes = builder.unsigned_integer(bytes as u64)?;
            let row = builder.tuple(&[name, bytes])?;
            let nil = builder.nil()?;
            let result = builder.cons(row, nil)?;
            builder.select_result(result)
        })
    }
}

/// Sole result owner of a node-wide process snapshot for `erlang:system_info(procs)`.
#[cfg(feature = "beam")]
pub(crate) struct SelectedProcsResumeRecipe {
    pub(crate) snapshots: Option<Vec<dreamvm_process::ProcessSnapshot>>,
}

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for SelectedProcsResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let Some(ref snapshots) = self.snapshots else {
            return Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        };
        let procs_bytes = super::active_scope::system::build_procs_binary(snapshots);
        context.return_term_or_retry(self, |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(procs_bytes))?;
            builder.select_result(binary)
        })
    }
}

/// Retain the checked reset outcome while all ordered owner fences settle.
#[cfg(feature = "beam")]
pub(crate) struct SelectedAllocatorResumeRecipe {
    pub(crate) published: bool,
    pub(crate) observed_work: u32,
}

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for SelectedAllocatorResumeRecipe {
    fn resume(
        mut self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        context.charge_reductions(self.observed_work);
        self.observed_work = 0;
        if !self.published {
            return Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        }
        context.return_term_or_retry(self, |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let result = builder.atom(erly_symbols::Atom::known("true"))?;
            builder.select_result(result)
        })
    }
}

#[cfg(feature = "beam")]
pub(crate) struct SelectedSeqTraceResetResumeRecipe {
    pub(crate) activated: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for SelectedSeqTraceResetResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let activated = self.activated.load(std::sync::atomic::Ordering::Acquire);
        fn build_result<'build>(
            builder: &mut dreamvm_term::TermBuilder<'build>,
            roots: dreamvm_term::TermBuildRootCohort<'build>,
            activated: bool,
        ) -> Result<(), RegionSetTermBuildRejection> {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let result = builder.atom(erly_symbols::Atom::known(if activated {
                "true"
            } else {
                "system_limit"
            }))?;
            builder.select_result(result)
        }
        if activated {
            context.return_term_or_retry(self, |builder, roots| build_result(builder, roots, true))
        } else {
            context.raise_term_or_retry(dreamvm_error::Class::Error, self, |builder, roots| {
                build_result(builder, roots, false)
            })
        }
    }
}

/// A process-independent completion recipe allocated before the host effect.
#[cfg(feature = "beam")]
pub(crate) struct SelectedInetControlResumeRecipe {
    pub(crate) reply: Arc<std::sync::Mutex<SelectedInetControlReply>>,
}

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for SelectedInetControlResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let reply = *self
            .reply
            .lock()
            .expect("inet control reply lock remains unpoisoned");
        context.return_term_or_retry(self, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            // inet_drv leaves PORT_CONTROL_FLAG_BINARY unset: control replies
            // are byte lists independently of the port's binary data mode.
            let mut list = builder.nil()?;
            for byte in reply.as_bytes().iter().rev() {
                let head = builder.small(i64::from(*byte))?;
                list = builder.cons(head, list)?;
            }
            builder.select_result(list)
        })
    }
}
