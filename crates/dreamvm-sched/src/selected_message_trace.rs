//! Original TRACE evaluator progress for an accepted message event.
//!
//! Send and visible-receive transactions retain their frozen routes and this
//! rootless progress. Canonical primitive words remain in their independent
//! process banks; this module never owns an interpreter or publishes an event.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ets::{
    SelectedTraceBodyOutcome, SelectedTraceMatchEvaluationProgress as EvaluationProgress,
    SelectedTraceMatchEvaluationRejection as EvaluationRejection,
    SelectedTraceMatchEvaluationWorkspace, SelectedTraceMatchProgram,
};
use dreamvm_interp::selected_trace_expression::{
    ExpressionBuild, ExpressionBuildTransfer, ExpressionContext, ExpressionPrimitive, Failure,
    Progress, SourceCache, SourceRequest, SourceRequestTransfer,
};
use dreamvm_term::{OwnedTerm, Pid, SchedulerTermLease};

/// One immediate heap transaction under the service caller's actual roots.
/// This value never parks callback pins or performs an operation by itself.
// Keep the immediate build plan inline until its original heap transaction.
#[allow(clippy::large_enum_variant)]
pub(crate) enum MessageTraceHeapBuild {
    Argument(OwnedTerm),
    Result {
        plan: dreamvm_term::PreparedTermBuildPlan,
        pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
    },
}

impl MessageTraceHeapBuild {
    pub(crate) fn install(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &AtomTable,
        inventory: crate::root_inventory::RunningRootInventory<'_>,
    ) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), dreamvm_interp::ResidentStatelessBifFailure>
    {
        match self {
            Self::Argument(source) => {
                import_message_trace_argument(source, scope, lease, atoms, inventory)
            }
            Self::Result { plan, pins } => {
                build_message_trace_result(plan, pins, scope, lease, atoms, inventory)
            }
        }
    }
}

/// Capture exactly the arguments used by OTP's trace_receive_session. The
/// non-PID source is retained verbatim, including Port-origin messages.
pub(crate) fn receive_arguments(
    message: OwnedTerm,
    from: dreamvm_resources::SelectedMessageFrom,
    lease: &SchedulerTermLease,
    atoms: &AtomTable,
) -> Result<OwnedTerm, Failure> {
    let plan = dreamvm_term::PreparedTermBuildPlan::build(1, move |builder, roots| {
        let message = builder.existing(
            roots
                .first()
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let (node, sender) = match from {
            dreamvm_resources::SelectedMessageFrom::Process(pid) => {
                (builder.atom(pid.node_atom())?, builder.pid(pid)?)
            }
            dreamvm_resources::SelectedMessageFrom::Atom(atom) => (
                builder.atom(atom)?,
                builder.atom(erly_symbols::Atom::known("undefined"))?,
            ),
            dreamvm_resources::SelectedMessageFrom::Port(port) => (
                builder.port(port)?,
                builder.atom(erly_symbols::Atom::known("undefined"))?,
            ),
        };
        let tail = builder.nil()?;
        let tail = builder.cons(message, tail)?;
        let tail = builder.cons(sender, tail)?;
        let result = builder.cons(node, tail)?;
        builder.select_result(result)
    })
    .map_err(|_| Failure::Storage)?;
    let mut sources = Vec::new();
    sources.try_reserve_exact(1).map_err(|_| Failure::Storage)?;
    sources.push(message);
    match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
        lease,
        sources,
        plan,
        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
    ) {
        Ok((result, false)) => Ok(result),
        Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { .. }) => {
            Err(Failure::Storage)
        }
        _ => Err(Failure::Semantic),
    }
}

/// Import one immutable operand under the actual service caller's complete
/// inventory. The caller publishes the returned word in its exact bank only
/// after this inventory borrow ends, as the original call owner does.
pub(crate) fn import_message_trace_argument(
    source: OwnedTerm,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &SchedulerTermLease,
    atoms: &AtomTable,
    inventory: crate::root_inventory::RunningRootInventory<'_>,
) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
    use dreamvm_interp::ResidentStatelessBifFailure as Failure;

    let plan = dreamvm_term::PreparedTermBuildPlan::build(1, |builder, roots| {
        let source = builder.existing(
            roots
                .first()
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        builder.select_result(source)
    })
    .map_err(|_| Failure::TerminalInstall)?;
    let mut sources = Vec::new();
    sources
        .try_reserve_exact(1)
        .map_err(|_| Failure::HolderAllocation)?;
    sources.push(source);
    let mut retained_zero = None;
    let prepared = scope
        .prepare_same_vm_owned_term_term_build(
            lease,
            sources,
            plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            |admission| {
                let inventory = inventory.admit(admission)?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                retained_zero = Some(zero);
                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
            },
        )
        .map_err(|failure| match failure {
            PreparationFailure::Inventory(_) => Failure::RootInventory,
            PreparationFailure::Build(_)
            | PreparationFailure::TermDomain(_)
            | PreparationFailure::RootScratchAllocationFailure
            | PreparationFailure::EncodeFenced => Failure::TerminalInstall,
        })?;
    let zero = retained_zero.expect("message operand admits its complete owner inventory");
    let commit = prepared.install().map_err(|_| Failure::TerminalInstall)?;
    let (built, _objects, _words, incident) = commit.into_parts();
    drop(zero);
    Ok((built, incident))
}

/// Consume callback pins before leaving their original heap scope. The
/// result becomes the bank's one existing result seat before bounded detach.
pub(crate) fn build_message_trace_result(
    plan: dreamvm_term::PreparedTermBuildPlan,
    pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &SchedulerTermLease,
    atoms: &AtomTable,
    inventory: crate::root_inventory::RunningRootInventory<'_>,
) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
    use dreamvm_interp::ResidentStatelessBifFailure as Failure;

    let mut retained_zero = None;
    let prepared = scope
        .prepare_term_build_with_pins(
            lease,
            plan,
            pins,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            |admission| {
                let inventory = inventory.admit(admission)?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                retained_zero = Some(zero);
                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
            },
        )
        .map_err(|failure| match failure {
            PreparationFailure::Inventory(_) => Failure::RootInventory,
            _ => Failure::TerminalInstall,
        })?;
    let zero = retained_zero.expect("message result admits its complete owner inventory");
    let commit = prepared.build().map_err(|_| Failure::TerminalInstall)?;
    let (built, _objects, _words, incident) = commit.into_parts();
    drop(zero);
    Ok((built, incident))
}

/// Rootless trace mutation requested by the original yielding action parser.
/// The send owner advances it only after its lexical process borrow ends.
pub(crate) enum MessageTraceChange {
    Requested {
        request: dreamvm_error::YieldingTrace4Request,
    },
    Waiting {
        continuation: dreamvm_process::SelectedTraceChangeContinuation,
        return_changed: bool,
    },
    Ready(Result<bool, ()>),
}

impl MessageTraceChange {
    /// Prepare only the original target continuation, outside the heap loan.
    pub(crate) fn prepare(
        &mut self,
        runtime: &crate::selected_tracer_event::SelectedTracerEventContext,
        services: &dreamvm_process::ProcessServices,
        atoms: &AtomTable,
        admission: Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>,
    ) -> Result<(), Failure> {
        use dreamvm_error::{YieldingTrace4Purpose, YieldingTraceTarget};
        let Self::Requested { request } = self else {
            return Ok(());
        };
        let target = match &request.target {
            YieldingTraceTarget::Process(pid) => services.canonical_local_pid(pid),
            YieldingTraceTarget::Registered(name) => atoms
                .existing(name.as_str())
                .and_then(|name| services.whereis_name(&name))
                .and_then(|target| match target {
                    dreamvm_process::RegName::Pid(pid) => services.canonical_local_pid(&pid),
                    dreamvm_process::RegName::Port(_) => None,
                }),
            _ => None,
        };
        let session = {
            let sessions = runtime
                .registries()
                .trace
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.selected_session_handle(request.session_id)
        };
        if target.is_none()
            || (session.is_none() && request.session_id != dreamvm_trace::registry::SESSION_DEFAULT)
        {
            if let Err(incident) = admission.retire() {
                crate::host_attachment::retire_panic_contained(incident);
                return Err(Failure::Resource);
            }
            *self = Self::Ready(Err(()));
            return Ok(());
        }
        let admission =
            if let Some(dreamvm_error::YieldingTraceDestination::Module { module, .. }) =
                &request.destination
            {
                let qualified = admission.qualify_old_module(module);
                if let Err(incident) = admission.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                    return Err(Failure::Resource);
                }
                match qualified {
                    Ok(Some(qualified)) => qualified,
                    Ok(None) => {
                        *self = Self::Ready(Err(()));
                        return Ok(());
                    }
                    Err(_) => return Err(Failure::Resource),
                }
            } else {
                admission
            };
        let YieldingTrace4Purpose::MatchAction { return_changed, .. } = request.purpose else {
            if let Err(incident) = admission.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(Failure::Semantic);
        };
        *self = Self::Waiting {
            continuation: dreamvm_process::SelectedTraceChangeContinuation::new_with_admission(
                target.expect("the original target was qualified"),
                request.clone(),
                session,
                Some(admission),
            ),
            return_changed,
        };
        Ok(())
    }

    /// Consume the original target answer after its resident visit ends.
    pub(crate) fn finish(
        &mut self,
        outcome: std::thread::Result<Option<dreamvm_error::SelectedTraceChangeOutcome>>,
    ) -> Result<(), Failure> {
        use dreamvm_error::SelectedTraceChangeOutcome as Outcome;
        let outcome = match outcome {
            Ok(Some(outcome)) => outcome,
            Ok(None) => return Ok(()),
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                return Err(Failure::Resource);
            }
        };
        let Self::Waiting {
            continuation,
            return_changed,
        } = self
        else {
            return Err(Failure::Semantic);
        };
        if let Some(source) = continuation.take_unsubmitted_source()
            && let Err(incident) = source.finish(outcome)
        {
            crate::host_attachment::retire_panic_contained(incident);
            return Err(Failure::Resource);
        }
        let value = match outcome {
            Outcome::Applied { changed } => Ok(!*return_changed || changed),
            Outcome::TargetGone | Outcome::Badarg | Outcome::MissingSession => Err(()),
            Outcome::StaleGeneration | Outcome::Retired => return Err(Failure::Resource),
            Outcome::Allocation => return Ok(()),
        };
        *self = Self::Ready(value);
        Ok(())
    }
}

pub(crate) enum MessageTraceAdmission {
    Needed(Option<dreamvm_code_server::CodePermissionRetry>),
    Ready(Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>),
    Rejected,
}

pub(crate) enum MessageTraceQualification {
    Requested(erly_symbols::Atom),
    Rejected(erly_symbols::Atom),
}

/// The original parser's code permission and target operation stay together.
/// Only its send owner advances or retires them, outside the lexical heap loan.
#[derive(Default)]
pub(crate) struct MessageTraceAction {
    pub(crate) admission: Option<MessageTraceAdmission>,
    pub(crate) qualification: Option<MessageTraceQualification>,
    pub(crate) change: Option<MessageTraceChange>,
}

impl MessageTraceAction {
    pub(crate) fn has_custody(&self) -> bool {
        self.admission.is_some() || self.qualification.is_some() || self.change.is_some()
    }

    pub(crate) fn prepare(
        &mut self,
        runtime: &crate::selected_tracer_event::SelectedTracerEventContext,
        services: &dreamvm_process::ProcessServices,
        atoms: &AtomTable,
    ) -> Result<(), Failure> {
        use crate::selected_tracer_callback::SelectedTracerAdmissionProgress as Progress;
        use MessageTraceAdmission as Admission;
        if matches!(self.change, Some(MessageTraceChange::Requested { .. }))
            && self.admission.is_none()
        {
            self.admission = Some(Admission::Needed(None));
        }
        if let Some(Admission::Needed(retry)) = &mut self.admission {
            if retry.as_ref().is_some_and(|retry| !retry.is_released()) {
                return Ok(());
            }
            self.admission = Some(match runtime.admit_trace_transaction() {
                Ok(Progress::Busy(retry)) => Admission::Needed(Some(retry)),
                Ok(Progress::Admitted(admission)) => Admission::Ready(admission),
                Ok(Progress::Rejected) => Admission::Rejected,
                Err(incident) => {
                    crate::host_attachment::retire_panic_contained(incident);
                    return Err(Failure::Resource);
                }
            });
        }
        if let Some(MessageTraceQualification::Requested(module)) = &self.qualification {
            let module = module.clone();
            let Some(Admission::Ready(admission)) = self.admission.take() else {
                return Err(Failure::Semantic);
            };
            let qualified = admission.qualify_old_module(&module);
            if let Err(incident) = admission.retire() {
                crate::host_attachment::retire_panic_contained(incident);
                return Err(Failure::Resource);
            }
            match qualified {
                Ok(Some(admission)) => {
                    self.admission = Some(Admission::Ready(admission));
                    self.qualification = None;
                }
                Ok(None) => {
                    self.admission = Some(Admission::Rejected);
                    self.qualification = Some(MessageTraceQualification::Rejected(module));
                }
                Err(_) => return Err(Failure::Resource),
            }
        }
        if let Some(change @ MessageTraceChange::Requested { .. }) = &mut self.change {
            match &self.admission {
                Some(Admission::Ready(admission)) => {
                    change.prepare(runtime, services, atoms, Arc::clone(admission))?;
                }
                Some(Admission::Rejected) => *change = MessageTraceChange::Ready(Err(())),
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn finish(
        &mut self,
        outcome: std::thread::Result<Option<dreamvm_error::SelectedTraceChangeOutcome>>,
    ) -> Result<(), Failure> {
        self.change
            .as_mut()
            .ok_or(Failure::Semantic)?
            .finish(outcome)?;
        if matches!(self.change, Some(MessageTraceChange::Ready(_))) {
            self.retire_admission()?;
        }
        Ok(())
    }

    pub(crate) fn retire_admission(&mut self) -> Result<(), Failure> {
        self.qualification = None;
        if let Some(MessageTraceAdmission::Ready(admission)) = self.admission.take()
            && let Err(incident) = admission.retire()
        {
            crate::host_attachment::retire_panic_contained(incident);
            return Err(Failure::Resource);
        }
        Ok(())
    }
}

impl Drop for MessageTraceAction {
    fn drop(&mut self) {
        let change = self.change.take();
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(change)))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        let _ = self.retire_admission();
    }
}

impl Drop for MessageTraceChange {
    fn drop(&mut self) {
        if let Self::Waiting { continuation, .. } = self
            && let Some(source) = continuation.take_unsubmitted_source()
            && let Err(incident) = source.retire()
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

pub(crate) struct PendingMessageTraceEvaluation {
    workspace: SelectedTraceMatchEvaluationWorkspace,
    pub(crate) process_dump: Vec<u8>,
    pub(crate) trace_action: MessageTraceAction,
    arguments: OwnedTerm,
    // Rests in transfer form: the live request is thread-bound, and a pending
    // send carries this evaluation across scheduler threads in migration. It
    // is restored only inside the steps below, on the owning scheduler.
    source: Option<SourceRequestTransfer>,
    cache: SourceCache,
    result: Option<OwnedTerm>,
    pub(crate) primitive: Option<PendingMessageTracePrimitive>,
}

pub(crate) enum MessageTraceEvaluationStep {
    Pending {
        work_charged: usize,
        allocation_retry: bool,
    },
    Primitive {
        argument_count: usize,
    },
    Rejected {
        failure: Failure,
        work_charged: usize,
    },
    Ready {
        outcome: SelectedTraceBodyOutcome,
        result: Option<OwnedTerm>,
        work_charged: usize,
    },
}

pub(crate) enum MessageTraceServiceStep {
    Pending {
        work: usize,
        allocation_retry: bool,
    },
    Import {
        index: usize,
        source: OwnedTerm,
    },
    Invoke,
    Ready {
        outcome: SelectedTraceBodyOutcome,
        result: Option<OwnedTerm>,
        work: usize,
    },
}

impl PendingMessageTraceEvaluation {
    pub(crate) fn new(program: Arc<SelectedTraceMatchProgram>, arguments: OwnedTerm) -> Self {
        Self {
            workspace: SelectedTraceMatchEvaluationWorkspace::new(program),
            process_dump: Vec::new(),
            trace_action: MessageTraceAction::default(),
            arguments,
            source: None,
            cache: SourceCache::default(),
            result: None,
            primitive: None,
        }
    }

    pub(crate) fn take_primitive(&mut self) -> Result<ExpressionPrimitive, Failure> {
        self.with_source(SourceRequest::take_expression_primitive)
            .flatten()
            .ok_or(Failure::Semantic)
    }

    pub(crate) fn finish_primitive(
        &mut self,
        result: Result<OwnedTerm, ()>,
    ) -> Result<(), Failure> {
        self.with_source(|source| source.finish_expression_primitive(result))
            .ok_or(Failure::Semantic)?
    }

    fn with_source<R>(&mut self, f: impl FnOnce(&mut SourceRequest) -> R) -> Option<R> {
        let mut live = self.source.take()?.restore();
        let result = f(&mut live);
        self.source = Some(live.into_transfer());
        Some(result)
    }

    pub(crate) fn prepare_primitive(
        &mut self,
        process: &mut dreamvm_process::Process,
        kind: dreamvm_process::selected_message_trace_roots::SelectedMessageTraceKind,
        nil: dreamvm_term::ExecutionWord,
        argument_count: usize,
    ) -> Result<(), Failure> {
        if self.primitive.is_some() {
            return Ok(());
        }
        let roots = process
            .prepare_selected_message_trace_roots(kind, argument_count, nil)
            .map_err(|failure| match failure {
                dreamvm_error::YieldingResumeFailure::Allocation => Failure::Storage,
                _ => Failure::Semantic,
            })?;
        let primitive = match self.take_primitive() {
            Ok(primitive) if primitive.arguments.len() == argument_count => primitive,
            _ => {
                drop(process.finish_selected_message_trace_roots(&roots));
                return Err(Failure::Semantic);
            }
        };
        self.primitive = Some(PendingMessageTracePrimitive::new(primitive, roots));
        Ok(())
    }

    /// Withdraw the exact bank before a failed original evaluation retires.
    /// A caught send failure may leave the process alive for another event.
    pub(crate) fn retire_primitive_roots(
        &mut self,
        process: &mut dreamvm_process::Process,
    ) -> Result<(), Failure> {
        let Some(primitive) = self.primitive.as_ref() else {
            return Ok(());
        };
        let bank = process
            .finish_selected_message_trace_roots(&primitive.roots)
            .map_err(|_| Failure::Semantic)?;
        let primitive = self
            .primitive
            .take()
            .expect("the validated original primitive remains owned");
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop((primitive, bank)))).map_err(
            |payload| {
                crate::host_attachment::retire_panic_contained(payload);
                Failure::Resource
            },
        )
    }

    pub(crate) fn finish_ready_primitive(
        &mut self,
        process: &mut dreamvm_process::Process,
    ) -> Result<bool, Failure> {
        let Some(primitive) = self.primitive.as_mut() else {
            return Ok(false);
        };
        process
            .selected_message_trace_roots_mut(&primitive.roots)
            .map_err(|_| Failure::Semantic)?;
        let Some(result) = primitive.ready.take() else {
            return Ok(false);
        };
        let roots = primitive.roots.clone();
        self.finish_primitive(result)?;
        let bank = process
            .finish_selected_message_trace_roots(&roots)
            .map_err(|_| Failure::Semantic)?;
        let primitive = self
            .primitive
            .take()
            .expect("one settled primitive retains its owner");
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop((primitive, bank))))
            .map_err(|payload| {
                crate::host_attachment::retire_panic_contained(payload);
                Failure::Resource
            })?;
        Ok(true)
    }

    /// Advance one original evaluator or primitive stage. Heap growth stays
    /// with the actual caller, which supplies its complete inventory for the
    /// returned import or the immediate invocation terminal.
    pub(crate) fn service(
        &mut self,
        process: &mut dreamvm_process::Process,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &AtomTable,
        kind: dreamvm_process::selected_message_trace_roots::SelectedMessageTraceKind,
        dump: &[u8],
    ) -> Result<MessageTraceServiceStep, (Failure, usize)> {
        use MessageTraceServiceStep as Step;
        use dreamvm_error::YieldingResumeFailure;
        if self
            .finish_ready_primitive(process)
            .map_err(|failure| (failure, 0))?
        {
            return Ok(Step::Pending {
                work: 0,
                allocation_retry: false,
            });
        }
        if let Some(primitive) = &mut self.primitive {
            primitive.allocation_retry = false;
            let bank = process
                .selected_message_trace_roots_mut(&primitive.roots)
                .map_err(|_| (Failure::Semantic, 0))?;
            if primitive.next_argument < primitive.arguments.len() {
                return Ok(Step::Import {
                    index: primitive.next_argument,
                    source: primitive.arguments[primitive.next_argument].clone(),
                });
            }
            if primitive.build.is_some() {
                return primitive
                    .advance_build(lease, atoms)
                    .map(|work| Step::Pending {
                        work,
                        allocation_retry: primitive.allocation_retry,
                    })
                    .map_err(|(_, work)| (Failure::Resource, work));
            }
            if primitive.awaiting_detach {
                return primitive
                    .advance_detach(bank, scope, lease)
                    .map(|work| Step::Pending {
                        work,
                        allocation_retry: primitive.allocation_retry,
                    })
                    .map_err(|(_, work)| (Failure::Resource, work));
            }
            if primitive.start.is_some() {
                return match primitive.bind_yielding(bank, scope.nil()) {
                    Ok(()) => Ok(Step::Pending {
                        work: 0,
                        allocation_retry: false,
                    }),
                    Err(YieldingResumeFailure::Allocation) if primitive.start.is_some() => {
                        Ok(Step::Pending {
                            work: 0,
                            allocation_retry: true,
                        })
                    }
                    Err(_) => Err((Failure::Resource, 0)),
                };
            }
            if primitive.continuation.is_some() {
                return primitive
                    .resume_yielding(bank, scope, lease, atoms, &mut self.trace_action)
                    .map(|work| Step::Pending {
                        work,
                        allocation_retry: primitive.allocation_retry,
                    })
                    .map_err(|(_, work)| (Failure::Resource, work));
            }
            return Ok(Step::Invoke);
        }
        let tracee = process.pid.clone();
        match self
            .advance(lease, atoms, &tracee, dump, 64)
            .map_err(|failure| (failure, 0))?
        {
            MessageTraceEvaluationStep::Pending {
                work_charged,
                allocation_retry,
            } => Ok(Step::Pending {
                work: work_charged,
                allocation_retry,
            }),
            MessageTraceEvaluationStep::Primitive { argument_count } => {
                match self.prepare_primitive(process, kind, scope.nil(), argument_count) {
                    Ok(()) => Ok(Step::Pending {
                        work: 0,
                        allocation_retry: false,
                    }),
                    // No primitive or bank moves before this fallible admission.
                    Err(Failure::Storage) => Ok(Step::Pending {
                        work: 0,
                        allocation_retry: true,
                    }),
                    Err(failure) => Err((failure, 0)),
                }
            }
            MessageTraceEvaluationStep::Rejected {
                failure,
                work_charged,
            } => Err((failure, work_charged)),
            MessageTraceEvaluationStep::Ready {
                outcome,
                result,
                work_charged,
            } => Ok(Step::Ready {
                outcome,
                result,
                work: work_charged,
            }),
        }
    }

    /// Advance only the existing evaluator and source projection owners.
    /// A primitive is not removed until its caller admits the original bank.
    pub(crate) fn advance(
        &mut self,
        lease: &SchedulerTermLease,
        atoms: &AtomTable,
        tracee: &Pid,
        dump: &[u8],
        budget: usize,
    ) -> Result<MessageTraceEvaluationStep, Failure> {
        let mut live = self.source.take().map(SourceRequestTransfer::restore);
        let step = self.advance_live(&mut live, lease, atoms, tracee, dump, budget);
        self.source = live.map(SourceRequest::into_transfer);
        step
    }

    fn advance_live(
        &mut self,
        live: &mut Option<SourceRequest>,
        lease: &SchedulerTermLease,
        atoms: &AtomTable,
        tracee: &Pid,
        dump: &[u8],
        budget: usize,
    ) -> Result<MessageTraceEvaluationStep, Failure> {
        if budget == 0 {
            return Err(Failure::Semantic);
        }
        if let Some(source) = live.as_mut() {
            if let Some(build) = source.take_expression_build() {
                let ExpressionBuild { sources, plan } = build;
                return match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    lease,
                    sources,
                    plan,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                ) {
                    Ok((result, false)) => {
                        source.finish_expression_build(result)?;
                        Ok(MessageTraceEvaluationStep::Pending {
                            work_charged: 1,
                            allocation_retry: false,
                        })
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => {
                        source.restore_expression_build(ExpressionBuild {
                            sources: owned,
                            plan,
                        })?;
                        Ok(MessageTraceEvaluationStep::Pending {
                            work_charged: 1,
                            allocation_retry: true,
                        })
                    }
                    Ok((_, true))
                    | Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                        Err(Failure::Semantic)
                    }
                };
            }
            if let Some(retry) = source.finish_expression_projection(lease)? {
                return Ok(MessageTraceEvaluationStep::Pending {
                    work_charged: usize::from(!retry),
                    allocation_retry: retry,
                });
            }
            if let Some(argument_count) = source.expression_primitive_argument_count() {
                return Ok(MessageTraceEvaluationStep::Primitive { argument_count });
            }
            if source.literal_plan_pending() {
                let plan = source.take_literal_plan()?.ok_or(Failure::Semantic)?;
                return match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    lease,
                    Vec::new(),
                    plan,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                ) {
                    Ok((result, false)) => {
                        source.finish_literal_source(result)?;
                        Ok(MessageTraceEvaluationStep::Pending {
                            work_charged: 1,
                            allocation_retry: false,
                        })
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => {
                        assert!(
                            owned.is_empty(),
                            "the original literal plan has no input roles"
                        );
                        source.restore_literal_plan(plan)?;
                        Ok(MessageTraceEvaluationStep::Pending {
                            work_charged: 1,
                            allocation_retry: true,
                        })
                    }
                    Ok((_, true))
                    | Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                        Err(Failure::Semantic)
                    }
                };
            }
            if source.map_finish_pending() {
                let retry = source.finish_map_lookup(lease)?;
                return Ok(MessageTraceEvaluationStep::Pending {
                    work_charged: usize::from(!retry),
                    allocation_retry: retry,
                });
            }
            match source.resume(
                &self.workspace,
                &mut self.cache,
                ExpressionContext::for_message(tracee, dump),
                budget,
            )? {
                Progress::Rejected {
                    failure,
                    work_charged,
                } => {
                    return Ok(MessageTraceEvaluationStep::Rejected {
                        failure,
                        work_charged,
                    });
                }
                Progress::Pending {
                    work_charged,
                    allocation_retry,
                } => {
                    return Ok(MessageTraceEvaluationStep::Pending {
                        work_charged,
                        allocation_retry,
                    });
                }
                Progress::Rootless { work_charged, .. } => {
                    return Ok(MessageTraceEvaluationStep::Rejected {
                        failure: Failure::Semantic,
                        work_charged,
                    });
                }
                Progress::Ready {
                    work_charged,
                    reply,
                } => {
                    if let Some(result) = source.take_body_result() {
                        self.result = Some(result);
                    }
                    self.workspace
                        .accept_reply(reply)
                        .map_err(|_| Failure::Semantic)?;
                    *live = None;
                    return Ok(MessageTraceEvaluationStep::Pending {
                        work_charged,
                        allocation_retry: false,
                    });
                }
            }
        }
        let progress = match self.workspace.resume(budget) {
            Ok(progress) => progress,
            Err(failure) => {
                return Ok(MessageTraceEvaluationStep::Rejected {
                    failure: match failure.rejection {
                        EvaluationRejection::Storage => Failure::Storage,
                        EvaluationRejection::SystemLimit => Failure::Resource,
                        _ => Failure::Semantic,
                    },
                    work_charged: failure.work_charged,
                });
            }
        };
        match progress {
            EvaluationProgress::Pending { work_charged } => {
                Ok(MessageTraceEvaluationStep::Pending {
                    work_charged,
                    allocation_retry: false,
                })
            }
            EvaluationProgress::NeedCapacity {
                work_charged,
                required,
            } => match self.workspace.reserve_capacity(required) {
                Ok(()) => Ok(MessageTraceEvaluationStep::Pending {
                    work_charged,
                    allocation_retry: false,
                }),
                Err(EvaluationRejection::Storage) => Ok(MessageTraceEvaluationStep::Pending {
                    work_charged,
                    allocation_retry: true,
                }),
                Err(_) => Err(Failure::Semantic),
            },
            EvaluationProgress::NeedSemantic {
                work_charged,
                request,
            } => {
                *live = Some(SourceRequest::new(request, self.arguments.clone())?);
                Ok(MessageTraceEvaluationStep::Pending {
                    work_charged,
                    allocation_retry: false,
                })
            }
            EvaluationProgress::Ready {
                work_charged,
                outcome,
            } => Ok(MessageTraceEvaluationStep::Ready {
                outcome,
                result: self.result.take(),
                work_charged,
            }),
        }
    }

    pub(crate) fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// Canonical primitive progress beside its exact process-owned argument bank.
pub(crate) struct PendingMessageTracePrimitive {
    pub(crate) opcode: dreamvm_ets::SelectedTraceCallOpcode,
    pub(crate) arguments: Vec<OwnedTerm>,
    pub(crate) roots:
        dreamvm_process::selected_message_trace_roots::SelectedMessageTraceRootRequest,
    pub(crate) next_argument: usize,
    pub(crate) invoked: bool,
    // `start` and `build` rest in transfer form for the same reason as the
    // evaluation's source: their live forms are thread-bound.
    pub(crate) start: Option<dreamvm_error::YieldingBifStartTransfer>,
    pub(crate) continuation: Option<Box<dyn dreamvm_error::YieldingBifContinuation>>,
    pub(crate) seed_arguments: Vec<(dreamvm_error::YieldingRootId, usize)>,
    pub(crate) ready: Option<Result<OwnedTerm, ()>>,
    pub(crate) build: Option<ExpressionBuildTransfer>,
    pub(crate) awaiting_detach: bool,
    pub(crate) allocation_retry: bool,
}

impl PendingMessageTracePrimitive {
    pub(crate) fn new(
        primitive: ExpressionPrimitive,
        roots: dreamvm_process::selected_message_trace_roots::SelectedMessageTraceRootRequest,
    ) -> Self {
        Self {
            opcode: primitive.opcode,
            arguments: primitive.arguments,
            roots,
            next_argument: 0,
            invoked: false,
            start: None,
            continuation: None,
            seed_arguments: Vec::new(),
            ready: None,
            build: None,
            awaiting_detach: false,
            allocation_retry: false,
        }
    }

    pub(crate) fn install_argument(
        &mut self,
        process: &mut dreamvm_process::Process,
        index: usize,
        mut built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), Failure> {
        if index != self.next_argument || self.invoked {
            return Err(Failure::Semantic);
        }
        let bank = process
            .selected_message_trace_roots_mut(&self.roots)
            .map_err(|_| Failure::Semantic)?;
        let target = bank.arguments.get_mut(index).ok_or(Failure::Semantic)?;
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(target);
        self.next_argument += 1;
        drop(literal_area_admissions);
        Ok(())
    }

    pub(crate) fn bind_yielding(
        &mut self,
        bank: &mut dreamvm_process::selected_message_trace_roots::SelectedMessageTraceRoots,
        nil: dreamvm_term::ExecutionWord,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let mut start = self.start.take().map(|transfer| transfer.restore());
        let bound = self.bind_start(&mut start, bank, nil);
        self.start = start.map(dreamvm_error::YieldingBifStart::into_transfer);
        bound
    }

    fn bind_start(
        &mut self,
        start: &mut Option<dreamvm_error::YieldingBifStart>,
        bank: &mut dreamvm_process::selected_message_trace_roots::SelectedMessageTraceRoots,
        nil: dreamvm_term::ExecutionWord,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{YieldingResumeFailure, YieldingRootSeed};
        let seed = start.as_ref().ok_or(YieldingResumeFailure::InvalidRoot)?;
        let count = seed.root_seed_count();
        self.seed_arguments
            .try_reserve_exact(count)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(count)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        for index in 0..count {
            arguments.push(match seed.root_seed(index) {
                Some(YieldingRootSeed::Argument(argument)) if argument < self.arguments.len() => {
                    Some(argument)
                }
                Some(YieldingRootSeed::Nil) => None,
                _ => return Err(YieldingResumeFailure::InvalidRoot),
            });
        }
        let (continuation, roots) = bank.prepare_yielding(start, nil)?;
        assert_eq!(
            roots.len(),
            arguments.len(),
            "the original binding retains every declared seed"
        );
        self.seed_arguments.clear();
        for (root, argument) in roots.into_iter().zip(arguments) {
            if let Some(argument) = argument {
                self.seed_arguments.push((root, argument));
            }
        }
        self.continuation = Some(continuation);
        Ok(())
    }

    /// Invoke against the already imported seats. The returned terminal must
    /// settle in this same lexical heap scope; retained pins cannot be parked.
    pub(crate) fn invoke(
        &mut self,
        bank: &dreamvm_process::selected_message_trace_roots::SelectedMessageTraceRoots,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
        fcalls: &mut i32,
    ) -> Result<
        Option<dreamvm_interp::ResidentStatelessBifInvocation>,
        dreamvm_interp::SelectedCallTraceEmissionFailure,
    > {
        if self.next_argument != self.arguments.len()
            || bank.arguments.len() != self.arguments.len()
        {
            return Err(dreamvm_interp::SelectedCallTraceEmissionFailure::StaleRequest);
        }
        dreamvm_interp::invoke_selected_trace_primitive(
            self.opcode,
            &bank.arguments,
            &mut self.invoked,
            fcalls,
            scope,
            table,
        )
    }

    /// Settle the same invocation before callback pins leave this scope. A
    /// build refusal is terminal, as it is for the original call consumer.
    pub(crate) fn invoke_and_settle(
        &mut self,
        process: &mut dreamvm_process::Process,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
        fcalls: &mut i32,
        build: impl FnOnce(
            &mut dreamvm_process::Process,
            &mut dreamvm_gc::ProcessTermScope<'_>,
            dreamvm_term::PreparedTermBuildPlan,
            Vec<dreamvm_term::RegionSetPinnedTerm>,
        ) -> Result<
            (dreamvm_gc::ProcessBuiltTerm, bool),
            dreamvm_interp::ResidentStatelessBifFailure,
        >,
    ) -> Result<(), dreamvm_interp::SelectedCallTraceEmissionFailure> {
        use dreamvm_interp::{
            ResidentStatelessBifInvocation as Invocation,
            ResidentStatelessBifStagedTerminal as Terminal,
            SelectedCallTraceEmissionFailure as Failure,
        };
        let bank = process
            .selected_message_trace_roots_mut(&self.roots)
            .map_err(|_| Failure::StaleRequest)?;
        let invocation = self
            .invoke(bank, scope, table, fcalls)?
            .ok_or(Failure::StaleRequest)?;
        let (terminal, mut retained_pins) = match invocation {
            Invocation::Yielding(start) => {
                self.start = Some(start.into_transfer());
                return Ok(());
            }
            Invocation::Synchronous {
                terminal,
                retained_pins,
            } => (terminal, retained_pins),
            Invocation::NotHandled
            | Invocation::Trap(_)
            | Invocation::MailboxAwait(_)
            | Invocation::ExitBuild(_) => return Err(Failure::Publication),
        };
        let (plan, pins) = match terminal {
            Terminal::GuardFailed | Terminal::UserRaise { .. } => {
                self.ready = Some(Err(()));
                return Ok(());
            }
            Terminal::Exception { spec, .. } => {
                if matches!(spec, dreamvm_bif_traits::ExceptionSpec::SystemLimit) {
                    return Err(Failure::Publication);
                }
                self.ready = Some(Err(()));
                return Ok(());
            }
            Terminal::ReturnPreparedBuild(_) => return Err(Failure::Publication),
            Terminal::ReturnArgument(index) => {
                self.ready = Some(Ok(self
                    .arguments
                    .get(index)
                    .ok_or(Failure::StaleRequest)?
                    .clone()));
                return Ok(());
            }
            Terminal::ReturnAtom(atom) => {
                self.ready = Some(Ok(OwnedTerm::portable_atom(atom)));
                return Ok(());
            }
            Terminal::ReturnSmall(value) => {
                self.ready = Some(Ok(
                    OwnedTerm::portable_small(value).map_err(|_| Failure::Publication)?
                ));
                return Ok(());
            }
            Terminal::ReturnNil => {
                self.ready = Some(Ok(OwnedTerm::portable_nil()));
                return Ok(());
            }
            Terminal::ReturnTerm(pin) => {
                let plan = dreamvm_term::PreparedTermBuildPlan::build(1, |builder, roots| {
                    let value =
                        builder.existing(roots.first().ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    builder.select_result(value)
                })
                .map_err(|_| Failure::Publication)?;
                let mut pins = Vec::new();
                pins.try_reserve_exact(1)
                    .map_err(|_| Failure::Publication)?;
                pins.push(pin);
                (plan, pins)
            }
            Terminal::ReturnBuild {
                arguments,
                pins,
                plan,
            } => {
                if arguments.is_empty() && pins.is_empty() {
                    self.build = Some(
                        ExpressionBuild {
                            sources: Vec::new(),
                            plan,
                        }
                        .into_transfer(),
                    );
                    return Ok(());
                }
                let bank = process
                    .selected_message_trace_roots_mut(&self.roots)
                    .map_err(|_| Failure::StaleRequest)?;
                let mut selected = Vec::new();
                selected
                    .try_reserve_exact(
                        arguments
                            .len()
                            .checked_add(pins.len())
                            .ok_or(Failure::Publication)?,
                    )
                    .map_err(|_| Failure::Publication)?;
                for index in arguments.iter() {
                    let word = *bank.arguments.get(index).ok_or(Failure::StaleRequest)?;
                    selected.push(
                        scope
                            .with_term_ref(word, |value| {
                                dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
                            })
                            .map_err(|_| Failure::Publication)?
                            .map_err(|_| Failure::Publication)?,
                    );
                }
                for index in pins {
                    selected.push(
                        retained_pins
                            .get_mut(index)
                            .and_then(Option::take)
                            .ok_or(Failure::Publication)?,
                    );
                }
                (plan, selected)
            }
        };
        let (mut built, incident) =
            build(process, scope, plan, pins).map_err(|_| Failure::Publication)?;
        if incident {
            return Err(Failure::Publication);
        }
        let bank = process
            .selected_message_trace_roots_mut(&self.roots)
            .map_err(|_| Failure::StaleRequest)?;
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(&mut bank.result);
        self.awaiting_detach = true;
        drop(literal_area_admissions);
        Ok(())
    }

    pub(crate) fn resume_yielding(
        &mut self,
        bank: &mut dreamvm_process::selected_message_trace_roots::SelectedMessageTraceRoots,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &AtomTable,
        trace_action: &mut MessageTraceAction,
    ) -> Result<usize, (dreamvm_error::YieldingResumeFailure, usize)> {
        let mut observed_work = 0;
        let continuation = self
            .continuation
            .as_mut()
            .ok_or((dreamvm_error::YieldingResumeFailure::BackendInvariant, 0))?;
        let mut destination =
            crate::selected_message_trace_primitive::MessageTracePrimitiveDestination {
                bank,
                scope,
                lease,
                atoms,
                arguments: &self.arguments,
                seed_arguments: &self.seed_arguments,
                terminal: &mut self.ready,
                observed_work: &mut observed_work,
                allocation_retry: &mut self.allocation_retry,
                trace_action,
            };
        let mut context = dreamvm_error::YieldingResumeContext::new(&mut destination);
        match continuation
            .resume(&mut context)
            .map_err(|failure| (failure, observed_work))?
        {
            dreamvm_error::YieldingBifStep::Yielded { reductions } => Ok(reductions as usize),
            dreamvm_error::YieldingBifStep::Complete { reductions } => {
                if self.ready.is_none() {
                    return Err((
                        dreamvm_error::YieldingResumeFailure::BackendInvariant,
                        observed_work,
                    ));
                }
                self.continuation = None;
                Ok(reductions as usize)
            }
            _ => Err((
                dreamvm_error::YieldingResumeFailure::BackendInvariant,
                observed_work,
            )),
        }
    }

    pub(crate) fn advance_detach(
        &mut self,
        bank: &mut dreamvm_process::selected_message_trace_roots::SelectedMessageTraceRoots,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<usize, (dreamvm_interp::SelectedCallTraceEmissionFailure, usize)> {
        use dreamvm_gc::ProcessOwnedTermCohortDetachProgress as Progress;
        use dreamvm_interp::SelectedCallTraceEmissionFailure as Failure;

        if !self.awaiting_detach {
            return Err((Failure::StaleRequest, 0));
        }
        if bank.detach.is_none() {
            return match scope.start_owned_term_cohort_detach(lease, &[bank.result]) {
                Ok(detach) => {
                    bank.detach = Some(detach);
                    bank.result = scope.nil();
                    Ok(0)
                }
                Err(failure)
                    if crate::root_inventory::cohort_detach_allocation_failure(&failure) =>
                {
                    self.allocation_retry = true;
                    Ok(0)
                }
                Err(_) => Err((Failure::Publication, 0)),
            };
        }
        let detach = bank
            .detach
            .as_mut()
            .expect("the original result detach is installed");
        let refresh = match scope.refresh_owned_term_cohort_detach_after_collection(lease, detach) {
            Ok(work) => work,
            Err(failure) if crate::root_inventory::cohort_detach_allocation_failure(&failure) => {
                self.allocation_retry = true;
                return Ok(0);
            }
            Err(_) => return Err((Failure::Publication, 0)),
        };
        let progress = match scope.advance_owned_term_cohort_detach(lease, detach) {
            Ok(progress) => progress,
            Err(failure) if crate::root_inventory::cohort_detach_allocation_failure(&failure) => {
                self.allocation_retry = true;
                return Ok(refresh);
            }
            Err(_) => return Err((Failure::Publication, refresh)),
        };
        let charged = |work| {
            refresh
                .checked_add(work)
                .expect("message detach work fits usize")
        };
        let (work, result) = match progress {
            Progress::Pending { work_charged } | Progress::NeedEntryAllocation { work_charged } => {
                return Ok(charged(work_charged));
            }
            Progress::NeedCapacity { work_charged, need } => (
                charged(work_charged),
                scope.reserve_owned_term_cohort_detach_capacity(detach, need),
            ),
            Progress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => (
                charged(work_charged),
                if placeholder_prepared {
                    scope.fulfill_owned_term_cohort_detach_semantic_root(lease, detach, &need)
                } else {
                    scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                },
            ),
            Progress::Ready { work_charged } => {
                let work = charged(work_charged);
                let detach = bank
                    .detach
                    .take()
                    .expect("one ready result retains its source");
                let cohort = scope
                    .finish_owned_term_cohort_detach(lease, detach)
                    .map_err(|_| (Failure::Publication, work))?;
                let mut terms = cohort.into_terms();
                let result = terms.next().ok_or((Failure::Publication, work))?;
                if terms.next().is_some() {
                    return Err((Failure::Publication, work));
                }
                self.ready = Some(Ok(result));
                self.awaiting_detach = false;
                return Ok(work);
            }
        };
        match result {
            Ok(()) => Ok(work),
            Err(failure) if crate::root_inventory::cohort_detach_allocation_failure(&failure) => {
                self.allocation_retry = true;
                Ok(work)
            }
            Err(_) => Err((Failure::Publication, work)),
        }
    }

    pub(crate) fn advance_build(
        &mut self,
        lease: &SchedulerTermLease,
        atoms: &AtomTable,
    ) -> Result<usize, (dreamvm_interp::SelectedCallTraceEmissionFailure, usize)> {
        use dreamvm_interp::SelectedCallTraceEmissionFailure as Failure;
        let ExpressionBuild { sources, plan } = self
            .build
            .take()
            .ok_or((Failure::StaleRequest, 0))?
            .restore();
        match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            lease,
            sources,
            plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
        ) {
            Ok((result, false)) => {
                self.ready = Some(Ok(result));
                Ok(1)
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                self.allocation_retry = true;
                self.build = Some(
                    ExpressionBuild {
                        sources: owned,
                        plan,
                    }
                    .into_transfer(),
                );
                Ok(1)
            }
            Ok((_, true))
            | Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                Err((Failure::Publication, 1))
            }
        }
    }
}
