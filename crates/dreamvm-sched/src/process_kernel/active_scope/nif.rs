//! Resident NIF initialisation and Rustler call settlement.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    pub(crate) fn finalize_running_resident_nif_init(
        interp: &mut dreamvm_interp::ProcessImpl,
        code_server: &std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
        attempt: dreamvm_code_server::ModuleNifLoadAttempt,
        resources: Option<dreamvm_resources::NativeResourceSet>,
    ) -> bool {
        let completion = {
            let mut server = code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            server.finalize_module_nif_load(attempt, resources)
        };
        let (result, attempt) = completion.into_parts();
        interp.retain_resident_code_mutation_retirement(
            dreamvm_interp::ResidentCodeMutationRetirement::Attempt {
                attempt,
                rollback: None,
            },
        );
        result.is_ok()
    }

    fn rollback_running_resident_nif_init(
        task: &mut crate::Task,
        code_server: &std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
        request: &dreamvm_interp::ResidentNifInitRequest,
        failure: dreamvm_interp::ResidentNifInitFailure,
    ) -> RunningResidentNifInitSettlement {
        if let Ok((attempt, _receipt)) = task.interp.abort_resident_nif_init(request) {
            Self::finalize_running_resident_nif_init(&mut task.interp, code_server, attempt, None);
        }
        RunningResidentNifInitSettlement::Fatal(failure)
    }

    /// Advance one selected Rustler module initialization without replaying
    /// either the calling opcode or its linked callback.
    pub(crate) fn settle_running_resident_nif_init(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        code_server: &std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
        request: dreamvm_interp::ResidentNifInitRequest,
    ) -> RunningResidentNifInitSettlement {
        use crate::root_inventory::{
            RunningResidentNifInitDetachOutcome as DetachOutcome,
            RunningResidentNifInitPreparationFailure as PreparationFailure,
        };
        use dreamvm_bif_traits::{
            TermDocumentCapacityRequest as CapacityRequest,
            TermDocumentProgress as DocumentProgress,
        };
        use dreamvm_interp::{ResidentNifInitFailure as Failure, ResidentNifInitProgressStage};

        let stage = match task.interp.resident_nif_init_progress_stage(&request) {
            Ok(stage) => stage,
            Err(failure) => return RunningResidentNifInitSettlement::Fatal(failure),
        };
        match stage {
            ResidentNifInitProgressStage::AwaitingDetach
            | ResidentNifInitProgressStage::Detaching => {
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
                let progress = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        inventory.advance_resident_nif_init_detach(
                            &term_context,
                            term_lease,
                            &request,
                        )
                    },
                );
                match progress {
                    Ok(Ok(DetachOutcome::Retry { work_performed: _ }))
                    | Ok(Ok(DetachOutcome::DocumentReady { work_performed: _ })) => {
                        RunningResidentNifInitSettlement::Retry {
                            request,
                            allocation_retry: false,
                        }
                    }
                    Ok(Err(PreparationFailure::Request(failure))) => {
                        Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            failure,
                        )
                    }
                    Ok(Err(PreparationFailure::RequestAfterWork {
                        failure,
                        work_performed: _,
                    })) => Self::rollback_running_resident_nif_init(
                        task,
                        code_server,
                        &request,
                        failure,
                    ),
                    Ok(Err(PreparationFailure::Source { work_performed: _ })) => {
                        Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            Failure::Detach,
                        )
                    }
                    Err(_) => Self::rollback_running_resident_nif_init(
                        task,
                        code_server,
                        &request,
                        Failure::RootInventory,
                    ),
                }
            }
            ResidentNifInitProgressStage::BuildingDocument => {
                let session = match task
                    .interp
                    .take_resident_nif_init_document_session(&request)
                {
                    Ok(Some(session)) => session,
                    Ok(None) => {
                        return Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            Failure::InvalidStage,
                        );
                    }
                    Err(failure) => {
                        return Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            failure,
                        );
                    }
                };
                match session.resume(64) {
                    DocumentProgress::Pending {
                        session,
                        work_charged,
                    } => {
                        task.interp.charge_resident_nif_init_reductions(
                            u32::try_from(work_charged).unwrap_or(u32::MAX),
                        );
                        if let Err(failure) = task
                            .interp
                            .restore_resident_nif_init_document_session(&request, session)
                        {
                            return Self::rollback_running_resident_nif_init(
                                task,
                                code_server,
                                &request,
                                failure,
                            );
                        }
                        RunningResidentNifInitSettlement::Retry {
                            request,
                            allocation_retry: false,
                        }
                    }
                    DocumentProgress::NeedCapacity {
                        session,
                        request: capacity,
                        work_charged,
                    } => {
                        task.interp.charge_resident_nif_init_reductions(
                            u32::try_from(work_charged).unwrap_or(u32::MAX),
                        );
                        let (session, allocation_retry) = match capacity {
                            CapacityRequest::CursorWork(required) => {
                                #[cfg(feature = "fault-inject")]
                                let refuse = TEST_NIF_INIT_CURSOR_RESERVATION_REFUSAL
                                    .with(|pending| pending.replace(false));
                                #[cfg(not(feature = "fault-inject"))]
                                let refuse = false;
                                if refuse {
                                    (session, true)
                                } else {
                                    match session.reserve_cursor_capacity(required) {
                                        Ok(session) => (session, false),
                                        Err(failure) => (failure.session, true),
                                    }
                                }
                            }
                            CapacityRequest::DocumentWork(_) => (session, true),
                        };
                        if let Err(failure) = task
                            .interp
                            .restore_resident_nif_init_document_session(&request, session)
                        {
                            return Self::rollback_running_resident_nif_init(
                                task,
                                code_server,
                                &request,
                                failure,
                            );
                        }
                        RunningResidentNifInitSettlement::Retry {
                            request,
                            allocation_retry,
                        }
                    }
                    DocumentProgress::Ready {
                        source,
                        document,
                        work_charged,
                    } => {
                        task.interp.charge_resident_nif_init_reductions(
                            u32::try_from(work_charged).unwrap_or(u32::MAX),
                        );
                        if let Err(failure) = task
                            .interp
                            .finish_resident_nif_init_document(&request, source, document)
                        {
                            return Self::rollback_running_resident_nif_init(
                                task,
                                code_server,
                                &request,
                                failure,
                            );
                        }
                        RunningResidentNifInitSettlement::Retry {
                            request,
                            allocation_retry: false,
                        }
                    }
                    DocumentProgress::Failed {
                        source,
                        work_charged,
                        ..
                    } => {
                        task.interp.charge_resident_nif_init_reductions(
                            u32::try_from(work_charged).unwrap_or(u32::MAX),
                        );
                        drop(source);
                        Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            Failure::Document,
                        )
                    }
                }
            }
            ResidentNifInitProgressStage::CallbackReady => {
                let callback = match task.interp.take_resident_nif_init_callback(&request) {
                    Ok(Some(callback)) => callback,
                    Ok(None) => {
                        return Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            Failure::InvalidStage,
                        );
                    }
                    Err(failure) => {
                        return Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            failure,
                        );
                    }
                };
                let dreamvm_interp::ResidentNifInitCallback {
                    callback,
                    source,
                    document,
                    module,
                    native_impl,
                } = callback;
                let mut transaction =
                    dreamvm_resources::NativeResourceTransaction::new(module, native_impl);
                let registration_ready = transaction.register_collected().is_ok();
                let domain = match code_server.lock() {
                    Ok(server) => server.native_resource_domain(),
                    Err(_) => {
                        return Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            Failure::Finalization,
                        );
                    }
                };
                let accepted = if registration_ready {
                    match callback {
                        None => true,
                        Some(callback) => {
                            let mut timeslice = ResidentNifInitTimeslice {
                                interp: &mut task.interp,
                            };
                            let mut env = ResidentNifInitProcessEnv {
                                resident: self,
                                effects: Vec::new(),
                            };
                            let accepted = callback(
                                &mut transaction,
                                &domain,
                                &mut timeslice,
                                &mut env,
                                document,
                            );
                            let effects = env.into_effects();
                            if let Err(failure) = task.interp.finish_resident_nif_init_callback(
                                &request,
                                source,
                                accepted.then_some(transaction),
                                effects,
                            ) {
                                return Self::rollback_running_resident_nif_init(
                                    task,
                                    code_server,
                                    &request,
                                    failure,
                                );
                            }
                            return RunningResidentNifInitSettlement::Retry {
                                request,
                                allocation_retry: false,
                            };
                        }
                    }
                } else {
                    false
                };
                if accepted {
                    if let Err(failure) = task.interp.finish_resident_nif_init_callback(
                        &request,
                        source,
                        Some(transaction),
                        Vec::new(),
                    ) {
                        return Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            failure,
                        );
                    }
                    return RunningResidentNifInitSettlement::Retry {
                        request,
                        allocation_retry: false,
                    };
                }
                drop(source);
                let (attempt, receipt) = match task.interp.abort_resident_nif_init(&request) {
                    Ok(aborted) => aborted,
                    Err(failure) => return RunningResidentNifInitSettlement::Fatal(failure),
                };
                let finalized = Self::finalize_running_resident_nif_init(
                    &mut task.interp,
                    code_server,
                    attempt,
                    None,
                );
                match task
                    .interp
                    .install_resident_nif_init_result(receipt, false, finalized)
                {
                    Ok(request) => RunningResidentNifInitSettlement::ResultReady(request),
                    Err(failure) => RunningResidentNifInitSettlement::Fatal(failure),
                }
            }
            ResidentNifInitProgressStage::CallbackComplete => {
                match task.interp.take_resident_nif_init_effect(&request) {
                    Ok(Some(effect)) => {
                        let (target, source) = effect.into_parts();
                        return match crate::task::PendingResidentSend::nif_init(
                            target,
                            source,
                            request,
                            std::sync::Arc::clone(code_server),
                            self.context.state.identity_domain(),
                        ) {
                            Ok(pending) => RunningResidentNifInitSettlement::Send(pending),
                            Err(request) => Self::rollback_running_resident_nif_init(
                                task,
                                code_server,
                                &request,
                                Failure::Document,
                            ),
                        };
                    }
                    Ok(None) => {}
                    Err(failure) => {
                        return Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            failure,
                        );
                    }
                }
                let terminal = match task.interp.take_resident_nif_init_terminal(&request) {
                    Ok(Some(terminal)) => terminal,
                    Ok(None) => {
                        return Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            Failure::InvalidStage,
                        );
                    }
                    Err(failure) => {
                        return Self::rollback_running_resident_nif_init(
                            task,
                            code_server,
                            &request,
                            failure,
                        );
                    }
                };
                let (attempt, transaction, receipt) = terminal.into_parts();
                let initialized = transaction.is_some();
                let finalized = Self::finalize_running_resident_nif_init(
                    &mut task.interp,
                    code_server,
                    attempt,
                    transaction.map(dreamvm_resources::NativeResourceTransaction::finish),
                );
                match task
                    .interp
                    .install_resident_nif_init_result(receipt, initialized, finalized)
                {
                    Ok(request) => RunningResidentNifInitSettlement::ResultReady(request),
                    Err(failure) => RunningResidentNifInitSettlement::Fatal(failure),
                }
            }
        }
    }

    pub(crate) fn settle_running_selected_rustler_call(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use crate::root_inventory::{
            RunningResidentRustlerCallDetachFailure as Failure,
            RunningResidentRustlerCallDetachOutcome as Outcome,
        };
        use dreamvm_interp::ResidentStatelessBifFailure;
        if task.interp.resident_rustler_call_needs_documents(&call)? {
            let progress = task.interp.advance_resident_rustler_call_documents(&call);
            let work = match progress {
                Ok((_, work)) => work,
                Err((failure, work)) => {
                    task.interp.charge_selected_rustler_call_work(work);
                    return if matches!(failure, ResidentStatelessBifFailure::HolderAllocation) {
                        Ok(RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                            resume_ip: task.interp.resident_rustler_call_resume_ip(&call)?,
                        })
                    } else {
                        Err(failure)
                    };
                }
            };
            task.interp.charge_selected_rustler_call_work(work);
            return Ok(RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                resume_ip: task.interp.resident_rustler_call_resume_ip(&call)?,
            });
        }
        let seat_admission = if let Some(deferred) = task
            .interp
            .take_resident_rustler_call_deferred_seat(&call)?
        {
            Some(deferred)
        } else if let Some((generation, schedule)) =
            task.interp.resident_rustler_call_dirty_admission(&call)?
        {
            let vm = self
                .vm_registries
                .expect("an active native call has its VM owner");
            let prepared = {
                let _setter = vm.system_flags.lock_selected_setter();
                vm.runtime_metrics.prepare_dirty_seats(
                    vm.dirty_cpu_schedulers.load(Ordering::Relaxed),
                    vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed),
                    vm.dirty_io_schedulers.load(Ordering::Relaxed),
                )
            };
            let accounting = dreamvm_resources::blocking_pool::current()
                .expect("an active native call has its blocking owner");
            let admission = prepared.ok().and_then(move |()| {
                dreamvm_resources::blocking_pool::admit_tokio(Some(accounting)).ok()
            });
            let Some(admission) = admission else {
                task.interp
                    .retire_unadmitted_resident_rustler_call(&call, generation)?;
                return self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                        terminal: dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                            spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                );
            };
            let kind = match schedule {
                dreamvm_bif_traits::BifSchedule::DirtyCpu => {
                    dreamvm_resources::runtime_metrics::DirtyWorkKind::Cpu
                }
                dreamvm_bif_traits::BifSchedule::DirtyIo => {
                    dreamvm_resources::runtime_metrics::DirtyWorkKind::Io
                }
                dreamvm_bif_traits::BifSchedule::Normal => {
                    unreachable!("only dirty callbacks request seats")
                }
            };
            let work = vm
                .runtime_metrics
                .admit_dirty_work(kind)
                .with_admission(admission);
            Some((generation, work))
        } else {
            None
        };
        if let Some((generation, mut work)) = seat_admission {
            if work.try_acquire_seat() {
                task.interp
                    .retain_resident_rustler_call_seat(&call, generation, Ok(work))?;
            } else {
                let (reply, receipt) = std::sync::mpsc::channel();
                task.interp
                    .retain_resident_rustler_call_seat(&call, generation, Err(receipt))?;
                let future = Box::pin(async move {
                    work.acquire_seat().await;
                    let _ = reply.send(work);
                    dreamvm_error::TrapCompletion::Resume(Box::new(RustlerWorkerResume(
                        dreamvm_error::RustlerCallResumeRequest::new(generation),
                    )))
                });
                return Ok(RunningSelectedProcessBifSettlement::Trap {
                    call,
                    future,
                    publication: None,
                });
            }
        }
        if task.interp.resident_rustler_call_callback_ready(&call)? {
            let mut invocation = task.interp.take_resident_rustler_call_invocation(&call)?;
            if invocation.selected.schedule != dreamvm_bif_traits::BifSchedule::Normal {
                let generation = invocation.generation;
                let mut env = RustlerWorkerProcessEnv {
                    caller: self.process().pid.clone(),
                    services: self.services().clone(),
                    atoms: self.context.state.arc_atom_table(),
                    exports: self.context.state.export_lookup().cloned(),
                    sender: self.query_sender.clone(),
                    wake: Arc::clone(self.query_wake),
                };
                let (reply, receipt) = std::sync::mpsc::channel();
                let mut dirty_work = invocation
                    .dirty_work
                    .take()
                    .expect("an admitted dirty callback owns its exact seat");
                let admission = dirty_work.take_admission();
                let worker = dreamvm_resources::native_trap::submit_pre_admitted_blocking_with(
                    dreamvm_resources::blocking_pool::current()
                        .expect("an active native call has its blocking owner"),
                    admission,
                    dreamvm_resources::cancel::CancelToken::never(),
                    move |_cancel, admission| {
                        dirty_work = dirty_work.with_admission(admission);
                        if !dirty_work.try_start() {
                            return dreamvm_interp::ResidentRustlerCallCompletion::WorkerEntrySeatDeferred { invocation, work: dirty_work };
                        }
                        let _caught_dispatch = dreamvm_resources::CaughtDispatch::new();
                        let outcome =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                dreamvm_resources::with_loaded_resource_call(
                                    Some(invocation.capability.clone()),
                                    || {
                                        dreamvm_bif_traits::scheduler_thread::with_scheduler_thread(
                                            || {
                                                (invocation.selected.callback)(
                                                    &mut env,
                                                    &mut RustlerWorkerTimeslice,
                                                    &invocation.arguments,
                                                )
                                            },
                                        )
                                    },
                                )
                            }))
                            .unwrap_or(dreamvm_bif_traits::NifCallOutcome::Panicked);
                        dreamvm_interp::ResidentRustlerCallCompletion::Callback {
                            invocation,
                            outcome,
                        }
                    },
                );
                let worker = match worker {
                    Ok(worker) => worker,
                    Err(_) => {
                        task.interp
                            .retire_unadmitted_resident_rustler_call(&call, generation)?;
                        return self.settle_running_direct_process_bif(
                            task,
                            heap_scope,
                            process_table,
                            port_table,
                            call,
                            dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                                terminal:
                                    dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                                        spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                                        value: None,
                                    },
                                retained_pins: Vec::new(),
                            },
                            None,
                        );
                    }
                };
                task.interp
                    .install_resident_rustler_call_worker(&call, generation, receipt)?;
                let future = Box::pin(async move {
                    let completion = worker.await;
                    let _ = reply.send(completion);
                    dreamvm_error::TrapCompletion::Resume(Box::new(RustlerWorkerResume(
                        dreamvm_error::RustlerCallResumeRequest::new(generation),
                    )))
                });
                return Ok(RunningSelectedProcessBifSettlement::Trap {
                    call,
                    future,
                    publication: None,
                });
            }
            let task_loan = std::cell::RefCell::new(&mut *task);
            let mut timeslice = RustlerNormalTimeslice { task: &task_loan };
            let mut env = RustlerNormalProcessEnv {
                base: ResidentNifInitProcessEnv {
                    resident: self,
                    effects: Vec::new(),
                },
                task: &task_loan,
                heap: heap_scope,
                ports: port_table,
                failure: None,
            };
            let outcome = dreamvm_resources::with_loaded_resource_call(
                Some(invocation.capability.clone()),
                || {
                    dreamvm_bif_traits::scheduler_thread::with_scheduler_thread(|| {
                        (invocation.selected.callback)(
                            &mut env,
                            &mut timeslice,
                            &invocation.arguments,
                        )
                    })
                },
            );
            let failure = env.failure.take();
            drop(env);
            #[allow(
                clippy::drop_non_drop,
                reason = "the native callback timeslice loan ends before resuming the interpreter"
            )]
            drop(timeslice);
            #[allow(
                clippy::drop_non_drop,
                reason = "the native callback task loan ends before its interpreter transaction resumes"
            )]
            drop(task_loan);
            task.interp.finish_resident_rustler_call_invocation(
                &call,
                invocation,
                outcome,
                Vec::new(),
            )?;
            if failure.is_some() {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
            return Ok(RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                resume_ip: task.interp.resident_rustler_call_resume_ip(&call)?,
            });
        }
        if !task.interp.resident_rustler_call_needs_detach(&call)? {
            let entry = process_table
                .entry_view(call.bif().slot())
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            if let Err(failure) =
                task.interp
                    .prepare_resident_rustler_terminal(&call, entry.module, entry.function)
            {
                return if matches!(failure, ResidentStatelessBifFailure::HolderAllocation) {
                    Ok(RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                        resume_ip: task.interp.resident_rustler_call_resume_ip(&call)?,
                    })
                } else {
                    Err(failure)
                };
            }
            let (raises, reason_code, sources, recipe) =
                task.interp.take_resident_rustler_terminal_plan(&call)?;
            let mut owned = Some(sources);
            let mut plan = Some(recipe);
            let build = match self
                .build_running_retained_owned_plan(task, heap_scope, &mut owned, &mut plan)
            {
                Ok(build) => build,
                Err(failure) => {
                    task.interp.restore_resident_rustler_terminal_plan(
                        &call,
                        owned
                            .take()
                            .ok_or(ResidentStatelessBifFailure::TerminalInstall)?,
                        plan.take()
                            .ok_or(ResidentStatelessBifFailure::TerminalInstall)?,
                    )?;
                    return if matches!(failure, ResidentStatelessBifFailure::HolderAllocation) {
                        Ok(RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                            resume_ip: task.interp.resident_rustler_call_resume_ip(&call)?,
                        })
                    } else {
                        Err(failure)
                    };
                }
            };
            let terminal = if raises {
                let nil = heap_scope.nil();
                let mut installed = [nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
                let _literal_area_admissions = heap_scope
                    .unpack_built_tuple_into_slice(build.built, &mut installed[..4])
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let exception = dreamvm_error::ResidentExceptionInstallMetadata::private_nif_error(
                    reason_code,
                    call.site() == dreamvm_interp::ResidentStatelessBifSite::NifStartBifIntercept,
                )
                .finish_installed(installed, nil);
                task.interp
                    .finish_direct_process_bif_exception(call, exception)
            } else {
                task.interp
                    .finish_direct_process_bif_return_build(call, build.built)
            };
            report_running_resident_stateless_build_retirement(
                build.retirement_incident,
                "rustler-call",
            );
            terminal?;
            task.interp.retire_installed_resident_rustler_terminal();
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let progress =
            self.with_running_root_inventory(task, x_extent, y_extent, plan, |lease, inventory| {
                inventory.advance_resident_rustler_call_detach(heap_scope, lease, &call)
            });
        match progress {
            Ok(Ok(
                Outcome::Retry { work_performed: _ } | Outcome::SourcesReady { work_performed: _ },
            )) => {}
            Ok(Err(Failure::Request(failure))) => return Err(failure),
            Ok(Err(Failure::RequestAfterWork {
                failure,
                work_performed: _,
            })) => return Err(failure),
            Ok(Err(Failure::Source {
                failure,
                work_performed: _,
                retry_safe,
            })) => {
                let _ = failure;
                return if retry_safe {
                    Ok(RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                        resume_ip: task.interp.resident_rustler_call_resume_ip(&call)?,
                    })
                } else {
                    Err(ResidentStatelessBifFailure::Dispatch)
                };
            }
            Err(_) => return Err(ResidentStatelessBifFailure::RootInventory),
        }
        Ok(RunningSelectedProcessBifSettlement::DirectProcessBifYield {
            resume_ip: task.interp.resident_rustler_call_resume_ip(&call)?,
        })
    }
}
