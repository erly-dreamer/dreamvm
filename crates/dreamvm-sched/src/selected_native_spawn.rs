//! The original selected native spawn call owns its async completion receiver.

use crate::{
    ChildReadyClaim, ResidentChildSpawner, SelectedNativeChildFactories,
    SelectedNativeChildFactoryRefusal, SelectedNativeChildFailure, SpawnChildRequest,
};
use dreamvm_process::DirectoryGeneration;
use dreamvm_term::OwnedTerm;
use futures_util::FutureExt;
use std::sync::Arc;

pub(crate) enum NativeSpawnFailure {
    Factory(SelectedNativeChildFactoryRefusal),
    Child(SelectedNativeChildFailure),
    Unavailable(OwnedTerm),
    AlreadyStarted {
        arguments: OwnedTerm,
        owner: dreamvm_process::RegName,
    },
}

/// Exact async child source, separate from the original thread-bound BIF call.
pub(crate) struct NativeSpawnPreparation {
    pub(crate) arguments: OwnedTerm,
    pub(crate) factories: Arc<dyn SelectedNativeChildFactories>,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) spawner: ResidentChildSpawner,
    pub(crate) completion: dreamvm_node_substrate::ResidentHostEffects,
}

pub(crate) enum NativeSpawnPhase {
    /// The original graph stays in the admitted task until postlease start.
    Preparation(OwnedTerm),
    /// One worker owns factory/init work; this receiver is its sole result seat.
    Running {
        result: tokio::sync::oneshot::Receiver<Result<ChildReadyClaim, NativeSpawnFailure>>,
    },
    /// Retain the existing ready claim across destination-capacity retries.
    Complete(Result<ChildReadyClaim, NativeSpawnFailure>),
    /// Destination accepted; original claim/source retires after all loans end.
    Published(Result<ChildReadyClaim, NativeSpawnFailure>),
    /// Source-free placeholder while the original phase is withdrawn.
    Ready,
}

pub(crate) struct PendingResidentNativeSpawn {
    pub(crate) call: Option<dreamvm_interp::ResidentProcessBifCall>,
    pub(crate) request: dreamvm_process::SelectedNativeSpawnRequest,
    pub(crate) generation: DirectoryGeneration,
    pub(crate) resume_ip: usize,
    pub(crate) phase: NativeSpawnPhase,
    pub(crate) worker: Option<tokio::task::JoinHandle<()>>,
    pub(crate) output_owned: Option<Vec<OwnedTerm>>,
    pub(crate) output_plan: Option<dreamvm_term::PreparedTermBuildPlan>,
    pub(crate) ready_failure: Option<crate::ChildReadyError>,
}

impl PendingResidentNativeSpawn {
    /// Start exactly once after the original caller/argument source is admitted.
    pub(crate) fn start(&mut self, source: NativeSpawnPreparation) {
        assert!(
            matches!(self.phase, NativeSpawnPhase::Ready),
            "start consumes the withdrawn preparation phase"
        );
        let type_name = self.request.type_name.clone();
        let name = self.request.name.clone();
        let resume_ip = self.resume_ip;
        let runtime = source.runtime.clone();
        let (sender, result) = tokio::sync::oneshot::channel();
        let worker = runtime.spawn(async move {
            let prepared = {
                let _caught = dreamvm_resources::CaughtDispatch::new();
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    source.factories.prepare(&type_name, name, source.arguments)
                }))
            };
            let outcome = std::panic::AssertUnwindSafe(async {
                match prepared {
                    Ok(Ok(prepared)) => {
                        let (request, reply) = SpawnChildRequest::new_async(prepared.plan);
                        if let Err(error) = source.spawner.send_linked(request) {
                            let error = match error {
                                crate::ChildRequestSendError::RequesterGone => {
                                    crate::ChildAdmissionError::RequesterGone
                                }
                                crate::ChildRequestSendError::SchedulerGone => {
                                    crate::ChildAdmissionError::VmStopped
                                }
                            };
                            Err(NativeSpawnFailure::Child(
                                SelectedNativeChildFailure::Admission(Box::new(error)),
                            ))
                        } else {
                            match reply.await {
                                Ok(Ok(receipt)) => match receipt.activate().await {
                                    Ok(receipt) => match (prepared.initialize)(receipt).await {
                                        Ok(receipt) => {
                                            receipt.finish_ready_claim().await.map_err(|error| {
                                                NativeSpawnFailure::Child(
                                                    SelectedNativeChildFailure::Ready(error),
                                                )
                                            })
                                        }
                                        Err(error) => Err(NativeSpawnFailure::Child(error)),
                                    },
                                    Err(error) => Err(NativeSpawnFailure::Child(
                                        SelectedNativeChildFailure::Ready(error),
                                    )),
                                },
                                Ok(Err(error)) => Err(NativeSpawnFailure::Child(
                                    source.factories.classify_admission(error),
                                )),
                                Err(_) => Err(NativeSpawnFailure::Child(
                                    SelectedNativeChildFailure::Interrupted,
                                )),
                            }
                        }
                    }
                    Ok(Err(error)) => Err(NativeSpawnFailure::Factory(error)),
                    Err(incident) => {
                        let message = native_factory_panic_message(incident.as_ref());
                        crate::host_attachment::retire_panic_contained(incident);
                        Err(NativeSpawnFailure::Child(
                            SelectedNativeChildFailure::FactoryPanicked(message),
                        ))
                    }
                }
            })
            .catch_unwind()
            .await
            .unwrap_or_else(|incident| {
                let message = native_factory_panic_message(incident.as_ref());
                crate::host_attachment::retire_panic_contained(incident);
                Err(NativeSpawnFailure::Child(
                    SelectedNativeChildFailure::FactoryPanicked(message),
                ))
            });
            // Result custody moves first. A lost receiver retires the exact
            // claim here, outside all runtime owner loans, and needs no wake.
            if let Err(outcome) = sender.send(outcome) {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(outcome)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return;
            }
            if let Err(rejected) = source.completion.send_recovering(
                dreamvm_node_substrate::ResidentHostOp::NativeChildReady { resume_ip },
            ) {
                rejected.into_op().reject_process_gone();
            }
        });
        self.worker = Some(worker);
        self.phase = NativeSpawnPhase::Running { result };
    }

    /// Withdraw only after all interpreter and process owner loans end.
    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let worker = self.worker.take();
        if let Some(worker) = &worker {
            worker.abort();
        }
        let phase = std::mem::replace(&mut self.phase, NativeSpawnPhase::Ready);
        let mut first = match phase {
            NativeSpawnPhase::Published(Ok(claim)) if self.ready_failure.is_none() => {
                claim.retire_selected_publication().err()
            }
            NativeSpawnPhase::Complete(Err(NativeSpawnFailure::Unavailable(arguments)))
            | NativeSpawnPhase::Published(Err(NativeSpawnFailure::Unavailable(arguments))) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(arguments))).err()
            }
            NativeSpawnPhase::Complete(Err(NativeSpawnFailure::AlreadyStarted {
                arguments,
                owner,
            }))
            | NativeSpawnPhase::Published(Err(NativeSpawnFailure::AlreadyStarted {
                arguments,
                owner,
            })) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop((arguments, owner))))
                    .err()
            }
            phase => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(phase))).err(),
        };
        // Each original source retires independently after abort and outside loans.
        for result in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(worker))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.output_owned.take())
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.output_plan.take())
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self))),
        ] {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

pub(crate) fn prepare_native_spawn_output<'source>(
    outcome: &'source Result<ChildReadyClaim, NativeSpawnFailure>,
    ready_failure: Option<&crate::ChildReadyError>,
    request: &'source dreamvm_process::SelectedNativeSpawnRequest,
    arity: usize,
) -> Result<
    dreamvm_nif::SelectedEncodeRecipe,
    dreamvm_nif::SelectedEncodeFailure<NativeSpawnOutput<'source>>,
> {
    use crate::SelectedNativeChildFailure as ChildFailure;
    let output = if let Some(error) = ready_failure {
        native_ready_failure_output(error)
    } else {
        match outcome {
            Ok(claim) => NativeSpawnOutput::Success(claim.pid().clone()),
            Err(NativeSpawnFailure::Unavailable(_)) => NativeSpawnOutput::FailureAtom("notsup"),
            Err(NativeSpawnFailure::AlreadyStarted { owner, .. }) => match owner {
                dreamvm_process::RegName::Pid(pid) => {
                    NativeSpawnOutput::AlreadyStarted(pid.clone())
                }
                dreamvm_process::RegName::Port(port) => {
                    NativeSpawnOutput::AlreadyStartedPort(port.clone())
                }
            },
            Err(NativeSpawnFailure::Factory(failure)) => match &failure.kind {
                crate::SelectedNativeChildFactoryRefusalKind::UnknownType { known } => {
                    NativeSpawnOutput::UnknownType {
                        type_name: &request.type_name,
                        known: known.as_slice(),
                        arguments: &failure.arguments,
                        name: &request.name,
                        arity,
                    }
                }
                crate::SelectedNativeChildFactoryRefusalKind::Badarg => {
                    NativeSpawnOutput::FailureAtom("badarg")
                }
                crate::SelectedNativeChildFactoryRefusalKind::Storage => {
                    NativeSpawnOutput::FailureAtom("system_limit")
                }
            },
            Err(NativeSpawnFailure::Child(ChildFailure::Reason(reason))) => {
                NativeSpawnOutput::FailureReason(reason.clone())
            }
            Err(NativeSpawnFailure::Child(ChildFailure::Admission(error))) => {
                native_admission_failure_output(error)
            }
            Err(NativeSpawnFailure::Child(ChildFailure::FactoryPanicked(message))) => {
                NativeSpawnOutput::PanicReason(message.clone())
            }
            Err(NativeSpawnFailure::Child(ChildFailure::InitializationInterrupted(message))) => {
                NativeSpawnOutput::FailureText((*message).to_owned())
            }
            Err(NativeSpawnFailure::Child(ChildFailure::Interrupted)) => {
                NativeSpawnOutput::FailureAtom("shutdown")
            }
            Err(NativeSpawnFailure::Child(ChildFailure::Ready(error))) => {
                native_ready_failure_output(error)
            }
        }
    };
    dreamvm_nif::SelectedEncodeRecipe::try_from_owned(output)
}

fn native_factory_panic_message(incident: &(dyn std::any::Any + Send)) -> String {
    let message = incident
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| incident.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload");
    dreamvm_resources::truncate_panic_message(message).to_owned()
}

fn native_ready_failure_output(error: &crate::ChildReadyError) -> NativeSpawnOutput<'static> {
    NativeSpawnOutput::FailureAtom(match error {
        crate::ChildReadyError::LinkFailed => "noproc",
        _ => "shutdown",
    })
}

fn native_admission_failure_output(error: &crate::ChildSpawnError) -> NativeSpawnOutput<'static> {
    use crate::ChildAdmissionError as Admission;
    match error.downcast_ref::<Admission>() {
        Some(Admission::ProcessLimit | Admission::AtomLimit) => {
            NativeSpawnOutput::FailureAtom("system_limit")
        }
        Some(Admission::Name {
            reason: dreamvm_process::NameRegError::NameAlreadyRegistered,
            existing: Some(dreamvm_process::RegName::Pid(pid)),
            ..
        }) => NativeSpawnOutput::AlreadyStarted(pid.clone()),
        Some(Admission::Name {
            reason: dreamvm_process::NameRegError::NameAlreadyRegistered,
            existing: Some(dreamvm_process::RegName::Port(port)),
            ..
        }) => NativeSpawnOutput::AlreadyStartedPort(port.clone()),
        Some(Admission::RequesterGone | Admission::LinkFailed) => {
            NativeSpawnOutput::FailureAtom("noproc")
        }
        Some(Admission::VmStopped | Admission::ActivationFailed) => {
            NativeSpawnOutput::FailureAtom("shutdown")
        }
        Some(Admission::UnboundLink) => NativeSpawnOutput::FailureAtom("badarg"),
        _ => NativeSpawnOutput::FailureText(error.to_string()),
    }
}

pub(crate) enum NativeSpawnOutput<'source> {
    Success(dreamvm_term::Pid),
    FailureAtom(&'static str),
    FailureReason(OwnedTerm),
    FailureText(String),
    PanicReason(String),
    AlreadyStarted(dreamvm_term::Pid),
    AlreadyStartedPort(dreamvm_term::Port),
    UnknownType {
        type_name: &'source erly_symbols::Atom,
        known: &'source [erly_symbols::Atom],
        arguments: &'source OwnedTerm,
        name: &'source erly_symbols::Atom,
        arity: usize,
    },
}
impl dreamvm_nif::Encode for NativeSpawnOutput<'_> {
    fn selected_owned_role_count(&self) -> usize {
        usize::from(matches!(
            self,
            Self::FailureReason(_) | Self::UnknownType { .. }
        ))
    }
    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        if let Self::UnknownType {
            type_name,
            known,
            arguments,
            name,
            arity,
        } = self
        {
            let tag = context.atom(erly_symbols::Atom::known("unknown_native_type"))?;
            let ty = context.atom((*type_name).clone())?;
            let mut types = context.nil()?;
            for name in known.iter().rev() {
                let name = context.atom(name.clone())?;
                types = context.cons(name, types)?;
            }
            let reason = context.tuple(&[tag, ty, types])?;
            let argument = arguments.encode_selected(context)?;
            let mut args = context.nil()?;
            if *arity == 3 {
                let name = context.atom((*name).clone())?;
                args = context.cons(name, args)?;
            }
            args = context.cons(argument, args)?;
            args = context.cons(ty, args)?;
            let module = context.atom(erly_symbols::Atom::known("dreamvm"))?;
            let function = context.atom(erly_symbols::Atom::known("spawn_native"))?;
            return context.tuple(&[reason, module, function, args]);
        }
        let status = context.atom(erly_symbols::Atom::known(
            if matches!(self, Self::Success(_)) {
                "ok"
            } else {
                "error"
            },
        ))?;
        let value = match self {
            Self::Success(pid) => pid.encode_selected(context)?,
            Self::FailureAtom(reason) => context.atom(erly_symbols::Atom::known(reason))?,
            Self::FailureReason(reason) => reason.encode_selected(context)?,
            Self::FailureText(message) => context.binary(message.as_bytes().to_vec())?,
            Self::PanicReason(message) => {
                let tag = context.atom(erly_symbols::Atom::known("rust_panic"))?;
                let message = context.binary(message.as_bytes().to_vec())?;
                context.tuple(&[tag, message])?
            }
            Self::AlreadyStartedPort(port) => {
                let tag = context.atom(erly_symbols::Atom::known("already_started"))?;
                let port = port.encode_selected(context)?;
                context.tuple(&[tag, port])?
            }
            Self::UnknownType { .. } => unreachable!("unknown exception encoded above"),
            Self::AlreadyStarted(pid) => {
                let tag = context.atom(erly_symbols::Atom::known("already_started"))?;
                let pid = pid.encode_selected(context)?;
                context.tuple(&[tag, pid])?
            }
        };
        context.tuple(&[status, value])
    }
}

/// Exact original native spawn custody, including its existing worker and outcome.
pub(crate) struct PendingResidentNativeSpawnFlight {
    call: Option<dreamvm_interp::ResidentProcessBifCallTransfer>,
    request: dreamvm_process::SelectedNativeSpawnRequest,
    generation: DirectoryGeneration,
    resume_ip: usize,
    phase: NativeSpawnPhase,
    worker: Option<tokio::task::JoinHandle<()>>,
    output_owned: Option<Vec<OwnedTerm>>,
    output_plan: Option<dreamvm_term::PreparedTermBuildPlanTransfer>,
    ready_failure: Option<crate::ChildReadyError>,
}
impl PendingResidentNativeSpawn {
    pub(crate) fn into_owner_transfer(self) -> PendingResidentNativeSpawnFlight {
        let Self {
            call,
            request,
            generation,
            resume_ip,
            phase,
            worker,
            output_owned,
            output_plan,
            ready_failure,
        } = self;
        let call = call.map(dreamvm_interp::ResidentProcessBifCall::into_owner_transfer);
        let output_plan = output_plan.map(dreamvm_term::PreparedTermBuildPlan::into_transfer);
        PendingResidentNativeSpawnFlight {
            call,
            request,
            generation,
            resume_ip,
            phase,
            worker,
            output_owned,
            output_plan,
            ready_failure,
        }
    }
}
impl PendingResidentNativeSpawnFlight {
    pub(crate) fn restore(self) -> PendingResidentNativeSpawn {
        let Self {
            call,
            request,
            generation,
            resume_ip,
            phase,
            worker,
            output_owned,
            output_plan,
            ready_failure,
        } = self;
        let call = call.map(dreamvm_interp::ResidentProcessBifCallTransfer::restore);
        let output_plan = output_plan.map(dreamvm_term::PreparedTermBuildPlanTransfer::restore);
        PendingResidentNativeSpawn {
            call,
            request,
            generation,
            resume_ip,
            phase,
            worker,
            output_owned,
            output_plan,
            ready_failure,
        }
    }
}
