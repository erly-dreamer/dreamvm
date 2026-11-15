//! The trace_pattern intercept.

use crate::*;

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    fn selected_module_info_badarg(&mut self, arity: u32) -> InterpError {
        self.process
            .request_bif_badarg_materialization("erlang", "get_module_info", arity as usize)
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)
    }

    fn selected_code_get_debug_info_badarg(&mut self) -> InterpError {
        self.process
            .request_bif_badarg_materialization("code", "get_debug_info", 1)
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)
    }

    fn selected_record_definition_badarg(&mut self) -> InterpError {
        self.process
            .request_bif_badarg_materialization("records", "get_definition", 2)
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)
    }

    fn selected_trace_pattern_badarg(&mut self, module: &'static str, arity: u32) -> InterpError {
        self.process.clear_selected_trace_pattern_compile();
        self.process
            .request_bif_badarg_materialization(module, "trace_pattern", arity as usize)
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)
    }

    fn selected_trace_pattern_cause(
        &mut self,
        module: &'static str,
        arity: u32,
        cause: &'static str,
    ) -> InterpError {
        self.process.clear_selected_trace_pattern_compile();
        self.process
            .request_bif_badarg_cause_materialization(
                module,
                "trace_pattern",
                arity as usize,
                cause,
            )
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)
    }

    fn selected_trace_pattern_session_error(&mut self) -> InterpError {
        self.process.clear_selected_trace_pattern_compile();
        self.process
            .request_bif_session_materialization("erts_internal", "trace_pattern", 4)
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)
    }

    fn finish_selected_trace_pattern(
        &mut self,
        module: &'static str,
        _arity: u32,
        dispatch: SelectedTracePatternDispatch,
        count: usize,
    ) -> Result<DispatchStep, InterpError> {
        let count = i64::try_from(count).map_err(|_| {
            InterpError::SelectedTracePatternSourceFailed(
                SelectedTracePatternSourceFailure::SourceUnavailable,
            )
        })?;
        let value = self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| ctx.term_context)
            .ok_or(SelectedTracePatternSourceFailure::SourceUnavailable)?
            .small_word(count)
            .map_err(|_| {
                InterpError::SelectedTracePatternSourceFailed(
                    SelectedTracePatternSourceFailure::SourceUnavailable,
                )
            })?;
        trace_call_ext_intercept(
            matches!(
                dispatch.site,
                ModuleInfoDispatchSite::CallExtOnly
                    | ModuleInfoDispatchSite::ApplyLast
                    | ModuleInfoDispatchSite::CallFunLast
                    | ModuleInfoDispatchSite::Apply2Last
                    | ModuleInfoDispatchSite::Apply3Last
            ),
            module,
            "trace_pattern",
            dispatch.destination_arity,
        );
        self.process.x_regs[0] = value;
        if matches!(
            dispatch.site,
            ModuleInfoDispatchSite::CallExtOnly
                | ModuleInfoDispatchSite::ApplyLast
                | ModuleInfoDispatchSite::CallFunLast
                | ModuleInfoDispatchSite::Apply2Last
                | ModuleInfoDispatchSite::Apply3Last
        ) {
            self.tail_return_step()
        } else {
            self.process.ip += 1;
            Ok(DispatchStep::Continue)
        }
    }

    fn publish_selected_trace_pattern(
        vm: &dreamvm_bif_erlang::VmRegistries,
        plan: &mut SelectedTracePatternPlan,
        publication: dreamvm_bif_erlang::trace::SelectedTracePatternPublication,
        mut charge: impl FnMut(usize),
    ) -> Result<
        (
            u64,
            Option<dreamvm_bif_erlang::trace::SelectedOnLoadTraceRetirement>,
        ),
        dreamvm_bif_erlang::trace::SelectedTracePatternPublicationConflict,
    > {
        let session_id = plan
            .session_handle
            .as_ref()
            .map_or(dreamvm_trace::registry::SESSION_DEFAULT, |handle| {
                handle.identity().id()
            });
        match &plan.subject {
            SelectedTracePatternSubject::UnvalidatedCall => {
                unreachable!("source and subject validate before publication")
            }
            SelectedTracePatternSubject::Call(call) => {
                charge(
                    call.key
                        .module
                        .len()
                        .saturating_add(call.key.function.len()),
                );
                dreamvm_bif_erlang::trace::publish_selected_call_pattern_options_if_generation(
                    vm,
                    plan.expected_vm_generation,
                    session_id,
                    (call.key.clone(), plan.options, plan.meta_tracer.as_ref()),
                    &mut plan.preparation,
                    publication,
                    charge,
                )
                .map(|(generation, retirement)| {
                    (generation, (!retirement.is_empty()).then_some(retirement))
                })
            }
            SelectedTracePatternSubject::OnLoad => {
                dreamvm_bif_erlang::trace::publish_selected_on_load_pattern_if_generation(
                    vm,
                    plan.expected_vm_generation,
                    session_id,
                    (plan.options, plan.meta_tracer.as_ref()),
                    publication,
                )
                .map(|(generation, retirement)| {
                    (generation, (!retirement.is_empty()).then_some(retirement))
                })
            }
            SelectedTracePatternSubject::Message(class) => {
                dreamvm_bif_erlang::trace::publish_selected_message_pattern_if_generation(
                    vm,
                    plan.expected_vm_generation,
                    session_id,
                    *class,
                    publication,
                )
                .map(|generation| (generation, None))
            }
        }
    }

    pub(crate) fn try_intercept_selected_trace_pattern(
        &mut self,
        module: &'static str,
        arity: u32,
        site: DispatchSite,
        destination_arity: u32,
    ) -> Result<DispatchStep, InterpError> {
        let dispatch = SelectedTracePatternDispatch {
            site: site.into(),
            destination_arity,
        };

        if let Some(holder) = self.process.selected_trace_pattern_compile.as_ref()
            && (holder.resume_ip != self.process.ip || holder.plan.dispatch != dispatch)
        {
            return Err(SelectedTracePatternSourceFailure::StaleRequest.into());
        }

        if let Some(pending) = self.process.cold.pending_module_activation_retry.as_ref()
            && pending.operation == ModuleActivationRetryOperation::TracePattern
        {
            if pending.retry.is_some() {
                return Err(InterpError::ModuleActivationPending {
                    resume_ip: self.process.ip,
                });
            }
            let module = pending.module.clone();
            self.process.consume_module_activation_replay(
                ModuleActivationRetryOperation::TracePattern,
                &module,
            );
        }
        let mut completed_flags = None;
        if self
            .process
            .selected_trace_pattern_compile
            .as_ref()
            .is_some_and(|holder| {
                matches!(holder.state, SelectedTracePatternCompileState::Flags { .. })
            })
        {
            let terms = self
                .proc_ctx
                .as_deref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(SelectedTracePatternSourceFailure::StaleRequest)?;
            let domain = self
                .proc_ctx
                .as_deref()
                .expect("trace flag context")
                .services
                .identity_domain();
            let holder = self
                .process
                .selected_trace_pattern_compile
                .as_mut()
                .expect("retained trace flags");
            let holder: &mut SelectedTracePatternCompileHolder = holder;
            if holder.resume_ip != self.process.ip || holder.plan.dispatch != dispatch {
                return Err(SelectedTracePatternSourceFailure::StaleRequest.into());
            }
            if holder.plan.meta_rejected {
                self.process.clear_selected_trace_pattern_compile();
                return Err(self.selected_trace_pattern_cause(module, arity, "badopt"));
            }
            if holder.plan.meta_module_pending.is_some() {
                return Err(InterpError::SelectedTracePatternSourceRequested {
                    request: SelectedTracePatternSourceRequest {
                        generation: holder.generation,
                        resume_ip: holder.resume_ip,
                        _thread_bound: core::marker::PhantomData,
                    },
                });
            }
            let SelectedTracePatternCompileState::Flags {
                cursor,
                options,
                ready,
            } = &mut holder.state
            else {
                unreachable!()
            };
            let budget = usize::try_from(self.process.fcalls.max(0))
                .unwrap_or(0)
                .min(64);
            let mut complete = *ready;
            let mut invalid = false;
            for _ in 0..if *ready { 0 } else { budget } {
                self.process.fcalls = self.process.fcalls.saturating_sub(1);
                let mut head = self.process.nil_word;
                let shape = match terms.project_list_cell_into(cursor, &mut head) {
                    Ok(shape) => shape,
                    Err(_) => {
                        invalid = true;
                        break;
                    }
                };
                match shape {
                    dreamvm_term::RegionSetResidentListCell::Nil => {
                        complete = true;
                        break;
                    }
                    dreamvm_term::RegionSetResidentListCell::Improper => {
                        invalid = true;
                        break;
                    }
                    dreamvm_term::RegionSetResidentListCell::Cons => {}
                }
                match decode_selected_trace_pattern_meta_flag(
                    terms,
                    head,
                    options,
                    &mut holder.plan,
                    &self.process.pid,
                    domain,
                ) {
                    Ok(true) => {
                        if holder.plan.meta_module_pending.is_some() {
                            return Err(InterpError::SelectedTracePatternSourceRequested {
                                request: SelectedTracePatternSourceRequest {
                                    generation: holder.generation,
                                    resume_ip: holder.resume_ip,
                                    _thread_bound: core::marker::PhantomData,
                                },
                            });
                        }
                    }
                    Ok(false)
                        if decode_selected_trace_pattern_flag(terms, head, options).is_ok() => {}
                    _ => {
                        invalid = true;
                        break;
                    }
                }
            }
            if invalid {
                self.process.clear_selected_trace_pattern_compile();
                return Err(self.selected_trace_pattern_cause(module, arity, "badopt"));
            }
            if !complete || !*ready {
                *ready = complete;
                return Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                });
            }
            completed_flags = Some(*options);
        }

        if self
            .process
            .selected_trace_pattern_compile
            .as_ref()
            .is_none_or(|holder| {
                matches!(holder.state, SelectedTracePatternCompileState::Admission)
            })
            || completed_flags.is_some()
        {
            let Some(ctx) = self.proc_ctx.as_deref() else {
                return Err(self.selected_trace_pattern_badarg(module, arity));
            };
            let (Some(vm), Some(terms)) = (ctx.vm_registries, ctx.term_context) else {
                return Err(self.selected_trace_pattern_badarg(module, arity));
            };
            let offset = usize::from(arity == 4);
            if self.process.selected_trace_pattern_compile.is_none() {
                let generation = self
                    .process
                    .next_selected_trace_pattern_generation
                    .ok_or(SelectedTracePatternSourceFailure::StaleRequest)?;
                let owner = SelectedTracePatternCompileOwner::try_admit(
                    SelectedTracePatternCompileHolder {
                        generation,
                        resume_ip: self.process.ip,
                        plan: SelectedTracePatternPlan {
                            session_handle: None,
                            subject: SelectedTracePatternSubject::UnvalidatedCall,
                            source_index: offset + 1,
                            source_kind: SelectedTracePatternSourceKind::Compile,
                            meta_state: None,
                            meta_admission: None,
                            meta_module_pending: None,
                            meta_rejected: false,
                            meta_tracer: None,
                            options: Default::default(),
                            functions: Vec::new(),
                            preparation: Default::default(),
                            snapshot_ready: false,
                            expected_vm_generation:
                                dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm),
                            match_count: 0,
                            dispatch,
                        },
                        call_cost_paid: false,
                        state: SelectedTracePatternCompileState::Admission,
                    },
                )
                .map_err(|_| InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: true,
                })?;
                self.process.next_selected_trace_pattern_generation = generation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                self.process.selected_trace_pattern_compile = Some(owner);
                self.process.gates.note_trace_pattern();
            }
            if offset == 1
                && self
                    .process
                    .selected_trace_pattern_compile
                    .as_ref()
                    .expect("admitted original holder")
                    .plan
                    .session_handle
                    .is_none()
            {
                let handle =
                    match with_selected_resident_term(terms, self.process.x_regs[0], |session| {
                        dreamvm_bif_erlang::trace::resolve_selected_trace_session_region(
                            vm, &session,
                        )
                        .map_err(|_| ())
                    }) {
                        Ok(Some(handle)) => handle,
                        Ok(None) | Err(()) => {
                            return Err(self.selected_trace_pattern_session_error());
                        }
                    };
                self.process
                    .selected_trace_pattern_compile
                    .as_mut()
                    .expect("admitted original holder")
                    .plan
                    .session_handle = Some(handle);
            }
            let session_handle = self
                .process
                .selected_trace_pattern_compile
                .as_ref()
                .expect("admitted original holder")
                .plan
                .session_handle
                .clone();
            // OTP validates flags and the match source before the callable
            // subject. Only event atoms select a different compiler dialect.
            let subject =
                with_selected_resident_term(terms, self.process.x_regs[offset], |value| {
                    if value.atom_name_is("on_load").map_err(|_| ())? {
                        Ok(SelectedTracePatternSubject::OnLoad)
                    } else if value.atom_name_is("send").map_err(|_| ())? {
                        Ok(SelectedTracePatternSubject::Message(
                            dreamvm_trace::registry::SelectedMessageTraceClass::Send,
                        ))
                    } else if value.atom_name_is("receive").map_err(|_| ())? {
                        Ok(SelectedTracePatternSubject::Message(
                            dreamvm_trace::registry::SelectedMessageTraceClass::Receive,
                        ))
                    } else {
                        Ok(SelectedTracePatternSubject::UnvalidatedCall)
                    }
                })
                .map_err(|_| SelectedTracePatternSourceFailure::StaleRequest)?;
            let flags_call_cost_paid = completed_flags.is_some();
            let mut options = if let Some(options) = completed_flags {
                options
            } else if arity == 2 {
                dreamvm_bif_erlang::trace::SelectedTraceCallPatternOptions::default()
            } else {
                let holder = self
                    .process
                    .selected_trace_pattern_compile
                    .as_mut()
                    .expect("original admitted holder");
                holder.plan = SelectedTracePatternPlan {
                    session_handle,
                    subject,
                    source_index: offset + 1,
                    source_kind: SelectedTracePatternSourceKind::Compile,
                    meta_state: None,
                    meta_admission: None,
                    meta_module_pending: None,
                    meta_rejected: false,
                    meta_tracer: None,
                    options: Default::default(),
                    functions: Vec::new(),
                    preparation: Default::default(),
                    snapshot_ready: false,
                    expected_vm_generation:
                        dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm),
                    match_count: 0,
                    dispatch,
                };
                holder.call_cost_paid = true;
                holder.state = SelectedTracePatternCompileState::Flags {
                    cursor: self.process.x_regs[offset + 2],
                    options: Default::default(),
                    ready: false,
                };
                return Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                });
            };
            if matches!(&subject, SelectedTracePatternSubject::Message(_))
                && (options.global
                    || options.meta
                    || options.local
                    || options.call_count.is_some()
                    || options.call_time.is_some()
                    || options.call_memory.is_some())
            {
                return Err(self.selected_trace_pattern_badarg(module, arity));
            }
            let source = match classify_selected_trace_pattern_source(
                terms,
                self.process.x_regs[offset + 1],
            ) {
                Ok(source) => source,
                Err(()) => {
                    return Err(self.selected_trace_pattern_cause(module, arity, "match_spec"));
                }
            };
            // OTP erl_bif_trace.c rejects profiling operations for event atoms.
            if matches!(&subject, SelectedTracePatternSubject::Message(_))
                && matches!(
                    source,
                    SelectedTracePatternSourceKind::Pause | SelectedTracePatternSourceKind::Restart
                )
            {
                return Err(self.selected_trace_pattern_badarg(module, arity));
            }
            if options.call_count.is_some() {
                use dreamvm_bif_erlang::trace::SelectedCallCountOperation as Operation;
                options.call_count = Some(match source {
                    SelectedTracePatternSourceKind::Disable => Operation::Disable,
                    SelectedTracePatternSourceKind::Pause => Operation::Pause,
                    SelectedTracePatternSourceKind::Restart => Operation::Restart,
                    _ => Operation::Enable,
                });
            }
            if options.call_time.is_some() {
                use dreamvm_bif_erlang::trace::SelectedCallCountOperation as Operation;
                options.call_time = Some(match source {
                    SelectedTracePatternSourceKind::Disable => Operation::Disable,
                    SelectedTracePatternSourceKind::Pause => Operation::Pause,
                    SelectedTracePatternSourceKind::Restart => Operation::Restart,
                    _ => Operation::Enable,
                });
            }
            if options.call_memory.is_some() {
                use dreamvm_bif_erlang::trace::SelectedCallCountOperation as Operation;
                options.call_memory = Some(match source {
                    SelectedTracePatternSourceKind::Disable => Operation::Disable,
                    SelectedTracePatternSourceKind::Pause => Operation::Pause,
                    SelectedTracePatternSourceKind::Restart => Operation::Restart,
                    _ => Operation::Enable,
                });
            }
            let expected_vm_generation =
                dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm);
            // Capture callable rows only after source preparation has settled.
            // The source handoff refunds speculative instruction work.
            let functions = Vec::new();
            let match_count = 0;
            let (meta_state, meta_tracer, meta_admission) = self
                .process
                .selected_trace_pattern_compile
                .as_mut()
                .map_or((None, None, None), |holder| {
                    (
                        holder.plan.meta_state.take(),
                        holder.plan.meta_tracer.take(),
                        holder.plan.meta_admission.take(),
                    )
                });
            let plan = SelectedTracePatternPlan {
                session_handle,
                subject,
                source_index: offset + 1,
                source_kind: source,
                meta_state,
                meta_admission,
                meta_module_pending: None,
                meta_rejected: false,
                meta_tracer,
                options,
                functions,
                preparation: Default::default(),
                snapshot_ready: false,
                expected_vm_generation,
                match_count,
                dispatch,
            };
            if plan.meta_state.is_some() {
                let handoff = self.process.request_selected_trace_pattern_source(plan);
                if flags_call_cost_paid {
                    self.process
                        .selected_trace_pattern_compile
                        .as_mut()
                        .expect("State source holder")
                        .call_cost_paid = true;
                }
                return handoff.map(|()| DispatchStep::Continue);
            }
            match source {
                SelectedTracePatternSourceKind::Compile => {
                    let handoff = self.process.request_selected_trace_pattern_source(plan);
                    if flags_call_cost_paid {
                        self.process
                            .selected_trace_pattern_compile
                            .as_mut()
                            .expect("trace source holder installed")
                            .call_cost_paid = true;
                    }
                    return handoff.map(|()| DispatchStep::Continue);
                }
                SelectedTracePatternSourceKind::Enable
                | SelectedTracePatternSourceKind::Disable
                | SelectedTracePatternSourceKind::Pause
                | SelectedTracePatternSourceKind::Restart => {
                    let publication = match source {
                        SelectedTracePatternSourceKind::Enable
                        | SelectedTracePatternSourceKind::Pause
                        | SelectedTracePatternSourceKind::Restart => {
                            dreamvm_bif_erlang::trace::SelectedTracePatternPublication::Enable
                        }
                        SelectedTracePatternSourceKind::Disable => {
                            dreamvm_bif_erlang::trace::SelectedTracePatternPublication::Disable
                        }
                        SelectedTracePatternSourceKind::Compile => unreachable!(),
                    };
                    let holder = self
                        .process
                        .selected_trace_pattern_compile
                        .as_mut()
                        .expect("original admitted holder");
                    holder.plan = plan;
                    holder.call_cost_paid = true;
                    holder.state = SelectedTracePatternCompileState::Publication(publication);
                    return Err(InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry: false,
                    });
                }
            }
        }

        let holder = self
            .process
            .selected_trace_pattern_compile
            .as_ref()
            .expect("checked selected trace-pattern holder");
        if holder.resume_ip != self.process.ip || holder.plan.dispatch != dispatch {
            return Err(SelectedTracePatternSourceFailure::StaleRequest.into());
        }

        loop {
            let work_budget = usize::try_from(self.process.fcalls.max(1))
                .unwrap_or(1)
                .min(64);
            let progress = {
                let holder = self
                    .process
                    .selected_trace_pattern_compile
                    .as_mut()
                    .expect("selected trace-pattern holder remains installed");
                let holder: &mut SelectedTracePatternCompileHolder = holder;
                match &mut holder.state {
                    SelectedTracePatternCompileState::CancelledDetach(_)
                    | SelectedTracePatternCompileState::Admission
                    | SelectedTracePatternCompileState::AwaitingDetach
                    | SelectedTracePatternCompileState::Detaching(_)
                    | SelectedTracePatternCompileState::Flags { .. } => {
                        return Err(SelectedTracePatternSourceFailure::StaleRequest.into());
                    }
                    SelectedTracePatternCompileState::Ready(_)
                    | SelectedTracePatternCompileState::Publication(_) => None,
                    SelectedTracePatternCompileState::Compiling(workspace) => {
                        Some(workspace.resume(work_budget))
                    }
                }
            };
            let Some(progress) = progress else { break };
            match progress {
                Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::NeedSourceBuild {
                    work_charged,
                }) => {
                    self.process
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    let holder = self
                        .process
                        .selected_trace_pattern_compile
                        .as_ref()
                        .expect("the original compile holder retains its build");
                    return Err(InterpError::SelectedTracePatternSourceRequested {
                        request: SelectedTracePatternSourceRequest {
                            generation: holder.generation,
                            resume_ip: holder.resume_ip,
                            _thread_bound: core::marker::PhantomData,
                        },
                    });
                }
                Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::Pending { work_charged }) => {
                    self.process
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    return Err(InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry: false,
                    });
                }
                Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::NeedCapacity {
                    work_charged,
                    required,
                }) => {
                    self.process
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    let reserve = match &mut self
                        .process
                        .selected_trace_pattern_compile
                        .as_mut()
                        .expect("selected trace-pattern holder remains installed")
                        .state
                    {
                        SelectedTracePatternCompileState::Compiling(workspace) => {
                            workspace.reserve_capacity(required)
                        }
                        _ => unreachable!(),
                    };
                    if reserve.is_err() {
                        return Err(InterpError::SelectedTraceSemanticService {
                            resume_ip: self.process.ip,
                            allocation_retry: true,
                        });
                    }
                }
                Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::Ready {
                    work_charged,
                    program,
                }) => {
                    self.process
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    self.process
                        .selected_trace_pattern_compile
                        .as_mut()
                        .expect("selected trace-pattern holder remains installed")
                        .state = SelectedTracePatternCompileState::Ready(program);
                    break;
                }
                Err(failure) => {
                    self.process
                        .charge_reductions(u32::try_from(failure.work_charged).unwrap_or(u32::MAX));
                    let system_limit = matches!(
                        failure.rejection,
                        dreamvm_ets::SelectedTraceMatchCompileRejection::SystemLimit
                    );
                    self.process.clear_selected_trace_pattern_compile();
                    if system_limit {
                        return Err(self
                            .process
                            .request_system_limit_materialization()
                            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                    }
                    return Err(self.selected_trace_pattern_cause(module, arity, "match_spec"));
                }
            }
        }

        if self
            .process
            .selected_trace_pattern_compile
            .as_ref()
            .is_some_and(|holder| {
                matches!(holder.state, SelectedTracePatternCompileState::Ready(_))
                    && (holder.plan.options.call_count.is_some()
                        || holder.plan.options.call_time.is_some()
                        || holder.plan.options.call_memory.is_some())
                    && !holder.plan.options.local
                    && !holder.plan.options.meta
            })
        {
            self.process.clear_selected_trace_pattern_compile();
            return Err(self
                .process
                .request_bif_badarg_cause_materialization(
                    module,
                    "trace_pattern",
                    arity as usize,
                    "call_count",
                )
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
        }

        if self
            .process
            .selected_trace_pattern_compile
            .as_ref()
            .is_some_and(|holder| {
                matches!(
                    holder.plan.subject,
                    SelectedTracePatternSubject::UnvalidatedCall
                )
            })
        {
            let terms = self
                .proc_ctx
                .as_deref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(SelectedTracePatternSourceFailure::StaleRequest)?;
            let source_index = self
                .process
                .selected_trace_pattern_compile
                .as_ref()
                .expect("validated source retains its plan")
                .plan
                .source_index;
            let subject = match decode_selected_trace_pattern_subject(
                terms,
                self.process.x_regs[source_index - 1],
            ) {
                Ok(subject) => subject,
                Err(()) => {
                    self.process.clear_selected_trace_pattern_compile();
                    return Err(self.selected_trace_pattern_badarg(module, arity));
                }
            };
            self.process
                .selected_trace_pattern_compile
                .as_mut()
                .expect("validated subject retains its plan")
                .plan
                .subject = subject;
        }

        let Some(ctx) = self.proc_ctx.as_deref_mut() else {
            self.process.clear_selected_trace_pattern_compile();
            return Err(self.selected_trace_pattern_badarg(module, arity));
        };
        let Some(vm) = ctx.vm_registries else {
            self.process.clear_selected_trace_pattern_compile();
            return Err(self.selected_trace_pattern_badarg(module, arity));
        };
        if self.process.fcalls <= 0 {
            return Err(InterpError::SelectedTraceSemanticService {
                resume_ip: self.process.ip,
                allocation_retry: false,
            });
        }
        let current_generation = dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm);
        let plan = &self
            .process
            .selected_trace_pattern_compile
            .as_ref()
            .expect("ready trace plan")
            .plan;
        if !plan.snapshot_ready || plan.expected_vm_generation != current_generation {
            let fcalls = &mut self.process.fcalls;
            let functions = match &plan.subject {
                SelectedTracePatternSubject::UnvalidatedCall => {
                    unreachable!("subject validates before snapshot")
                }
                SelectedTracePatternSubject::Call(call) => match ctx.resident_ops.export_lookup() {
                    Some(exports) => exports
                        .matching_trace_functions(
                            call.module.as_ref(),
                            call.function.as_ref(),
                            call.arity,
                            plan.options.local
                                || plan.options.meta
                                || plan.options.call_count.is_some()
                                || plan.options.call_time.is_some()
                                || plan.options.call_memory.is_some(),
                            &mut |work| {
                                *fcalls =
                                    fcalls.saturating_sub(i32::try_from(work).unwrap_or(i32::MAX))
                            },
                        )
                        .map_err(|_| InterpError::SelectedTraceSemanticService {
                            resume_ip: self.process.ip,
                            allocation_retry: true,
                        })?,
                    None => Vec::new(),
                },
                SelectedTracePatternSubject::Message(_) | SelectedTracePatternSubject::OnLoad => {
                    Vec::new()
                }
            };
            if dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm)
                != current_generation
            {
                return Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                });
            }
            let plan = &mut self
                .process
                .selected_trace_pattern_compile
                .as_mut()
                .expect("retained trace plan")
                .plan;
            plan.match_count = match &plan.subject {
                SelectedTracePatternSubject::UnvalidatedCall => {
                    unreachable!("subject validates before count")
                }
                SelectedTracePatternSubject::Call(_) => functions.len(),
                SelectedTracePatternSubject::Message(_) => 1,
                SelectedTracePatternSubject::OnLoad => 0,
            };
            plan.functions = functions;
            plan.preparation = Default::default();
            plan.snapshot_ready = true;
            plan.expected_vm_generation = current_generation;
        }
        if self.process.fcalls <= 0 {
            return Err(InterpError::SelectedTraceSemanticService {
                resume_ip: self.process.ip,
                allocation_retry: false,
            });
        }
        let row_budget = usize::try_from(self.process.fcalls).unwrap_or(1).min(64);
        let fcalls = &mut self.process.fcalls;
        let plan = &mut self
            .process
            .selected_trace_pattern_compile
            .as_mut()
            .expect("retained trace plan")
            .plan;
        let ready = plan
            .preparation
            .resume(&plan.functions, row_budget, |work| {
                *fcalls = fcalls.saturating_sub(i32::try_from(work).unwrap_or(i32::MAX));
            })
            .map_err(|_| InterpError::SelectedTraceSemanticService {
                resume_ip: self.process.ip,
                allocation_retry: true,
            })?;
        if !ready || self.process.fcalls <= 0 {
            return Err(InterpError::SelectedTraceSemanticService {
                resume_ip: self.process.ip,
                allocation_retry: false,
            });
        }
        let mut holder = self
            .process
            .selected_trace_pattern_compile
            .take()
            .expect("ready selected trace holder remains installed");
        let publication = match core::mem::replace(
            &mut holder.state,
            SelectedTracePatternCompileState::Admission,
        ) {
            SelectedTracePatternCompileState::Ready(program) => {
                dreamvm_bif_erlang::trace::SelectedTracePatternPublication::Program(
                    dreamvm_trace::registry::SelectedTraceMatchProgramRef::new(program),
                )
            }
            SelectedTracePatternCompileState::Publication(publication) => publication,
            state => {
                holder.state = state;
                if let Some(admission) = holder.plan.meta_admission.take() {
                    self.process.retain_resident_code_mutation_retirement(
                        ResidentCodeMutationRetirement::TraceAdmission(admission),
                    );
                }
                if let Some(tracer) = holder.plan.meta_tracer.take() {
                    self.process.retain_resident_code_mutation_retirement(
                        ResidentCodeMutationRetirement::MetaTracer(tracer),
                    );
                }
                self.process.selected_trace_pattern_compile = Some(holder);
                self.process.gates.note_trace_pattern();
                self.process.clear_selected_trace_pattern_compile();
                return Err(SelectedTracePatternSourceFailure::StaleRequest.into());
            }
        };
        let admission = holder.plan.meta_admission.clone();
        let mut publication = Some(publication);
        let mut publication_result = None;
        let mut publish = || {
            publication_result = Some(Self::publish_selected_trace_pattern(
                vm,
                &mut holder.plan,
                publication
                    .take()
                    .expect("trace-pattern publication is consumed once"),
                |work| {
                    self.process
                        .charge_reductions(u32::try_from(work).unwrap_or(u32::MAX))
                },
            ));
        };
        let permission = if let Some(admission) = &admission {
            admission.with_publication_permission(ctx.services.identity_domain(), &mut publish)
        } else {
            publish();
            Ok(Ok(()))
        };
        if !matches!(permission, Ok(Ok(()))) {
            let retirement = if let Some(publication) = publication.take() {
                dreamvm_bif_erlang::trace::SelectedOnLoadTraceRetirement::unpublished(publication)
            } else {
                match publication_result.take() {
                    Some(Ok((_, retirement))) => retirement,
                    Some(Err(conflict)) => {
                        dreamvm_bif_erlang::trace::SelectedOnLoadTraceRetirement::unpublished(
                            conflict.publication,
                        )
                    }
                    None => None,
                }
            };
            assert!(self.process.cold.pending_on_load_trace_retirement.is_none());
            if let Some(r) = retirement {
                self.process
                    .cold
                    .ensure_mut()
                    .pending_on_load_trace_retirement = Some(Box::new([r]));
            }
            if let Err(incident) = permission {
                self.process.retain_resident_code_mutation_retirement(
                    ResidentCodeMutationRetirement::Incident(incident),
                );
            }
            if let Some(admission) = holder.plan.meta_admission.take() {
                self.process.retain_resident_code_mutation_retirement(
                    ResidentCodeMutationRetirement::TraceAdmission(admission),
                );
            }
            if let Some(tracer) = holder.plan.meta_tracer.take() {
                self.process.retain_resident_code_mutation_retirement(
                    ResidentCodeMutationRetirement::MetaTracer(tracer),
                );
            }
            self.process.selected_trace_pattern_compile = Some(holder);
            self.process.gates.note_trace_pattern();
            self.process.clear_selected_trace_pattern_compile();
            return Err(SelectedTracePatternSourceFailure::StaleRequest.into());
        }
        match publication_result.expect("qualified trace-pattern publication runs once") {
            Ok((_, retirement)) => {
                if let Some(admission) = holder.plan.meta_admission.take() {
                    self.process.retain_resident_code_mutation_retirement(
                        ResidentCodeMutationRetirement::TraceAdmission(admission),
                    );
                }
                assert!(
                    self.process.cold.pending_on_load_trace_retirement.is_none(),
                    "slot retires the prior on-load source before another update"
                );
                if let Some(r) = retirement {
                    self.process
                        .cold
                        .ensure_mut()
                        .pending_on_load_trace_retirement = Some(Box::new([r]));
                }
                let dispatch = holder.plan.dispatch;
                let match_count = holder.plan.match_count;
                self.process.selected_trace_pattern_compile = Some(holder);
                self.process.gates.note_trace_pattern();
                self.process.clear_selected_trace_pattern_compile();
                if let Some(barrier) = ctx.resident_ops.trace_code_barrier() {
                    barrier();
                }
                match self.finish_selected_trace_pattern(module, arity, dispatch, match_count) {
                    Ok(DispatchStep::Continue)
                        if self.process.cold.pending_on_load_trace_retirement.is_some()
                            || self
                                .process
                                .gates
                                .resident_code_mutation_retirement()
                                .is_some() =>
                    {
                        Ok(DispatchStep::Yield {
                            resume_ip: self.process.ip,
                        })
                    }
                    result => result,
                }
            }
            Err(conflict) => {
                if conflict.missing_session {
                    holder.state =
                        SelectedTracePatternCompileState::Publication(conflict.publication);
                    if let Some(admission) = holder.plan.meta_admission.take() {
                        self.process.retain_resident_code_mutation_retirement(
                            ResidentCodeMutationRetirement::TraceAdmission(admission),
                        );
                    }
                    if let Some(tracer) = holder.plan.meta_tracer.take() {
                        self.process.retain_resident_code_mutation_retirement(
                            ResidentCodeMutationRetirement::MetaTracer(tracer),
                        );
                    }
                    self.process.selected_trace_pattern_compile = Some(holder);
                    self.process.gates.note_trace_pattern();
                    self.process.clear_selected_trace_pattern_compile();
                    return Err(self.selected_trace_pattern_session_error());
                }
                let state = match conflict.publication {
                    dreamvm_bif_erlang::trace::SelectedTracePatternPublication::Program(
                        program,
                    ) => {
                        let Some(program) = program.downcast_arc::<SelectedTraceMatchProgram>()
                        else {
                            holder.state = SelectedTracePatternCompileState::Publication(
                                dreamvm_bif_erlang::trace::SelectedTracePatternPublication::Program(
                                    program,
                                ),
                            );
                            if let Some(admission) = holder.plan.meta_admission.take() {
                                self.process.retain_resident_code_mutation_retirement(
                                    ResidentCodeMutationRetirement::TraceAdmission(admission),
                                );
                            }
                            if let Some(tracer) = holder.plan.meta_tracer.take() {
                                self.process.retain_resident_code_mutation_retirement(
                                    ResidentCodeMutationRetirement::MetaTracer(tracer),
                                );
                            }
                            self.process.selected_trace_pattern_compile = Some(holder);
                            self.process.gates.note_trace_pattern();
                            self.process.clear_selected_trace_pattern_compile();
                            return Err(SelectedTracePatternSourceFailure::StaleRequest.into());
                        };
                        SelectedTracePatternCompileState::Ready(program)
                    }
                    publication => SelectedTracePatternCompileState::Publication(publication),
                };
                holder.state = state;
                self.process.selected_trace_pattern_compile = Some(holder);
                self.process.gates.note_trace_pattern();
                Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: conflict.storage_refused,
                })
            }
        }
    }

    pub(crate) fn try_intercept_selected_module_info(
        &mut self,
        arity: u32,
        site: DispatchSite,
        dest_arity: u32,
    ) -> Result<DispatchStep, InterpError> {
        let ready_replay = self
            .process
            .is_ready_module_info_replay(self.process.ip, site.into());
        let Some(ctx) = self.proc_ctx.as_deref_mut() else {
            return Err(self.selected_module_info_badarg(arity));
        };
        let Some(terms) = ctx.term_context else {
            return Err(self.selected_module_info_badarg(arity));
        };
        let module_atom =
            match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            }) {
                Ok(atom) => atom,
                Err(()) => return Err(self.selected_module_info_badarg(arity)),
            };
        let Some(module_index) = ctx.atom_table.by_name(module_atom.as_str()) else {
            return Err(self.selected_module_info_badarg(arity));
        };
        let key = if arity == 1 {
            ModuleInfoKey::All
        } else {
            let key_atom =
                match with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                    value.as_atom().map_err(|_| ())?.ok_or(())
                }) {
                    Ok(atom) => atom,
                    Err(()) => return Err(self.selected_module_info_badarg(arity)),
                };
            match key_atom.as_str() {
                "module" => ModuleInfoKey::Module,
                "md5" => ModuleInfoKey::Md5,
                "exports" => ModuleInfoKey::Exports,
                "functions" => ModuleInfoKey::Functions,
                "nifs" => ModuleInfoKey::Nifs,
                "attributes" => ModuleInfoKey::Attributes,
                "compile" => ModuleInfoKey::Compile,
                "native_addresses" => ModuleInfoKey::NativeAddresses,
                "native" => ModuleInfoKey::Native,
                _ => return Err(self.selected_module_info_badarg(arity)),
            }
        };
        let stripped = ctx
            .code_server
            .map(|server| {
                server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_preloaded(&module_atom)
            })
            .unwrap_or(false);
        let activated = ctx
            .module_table
            .and_then(|modules| modules.get(&module_index).cloned())
            .or_else(|| {
                ctx.code_server.map(Arc::as_ref).and_then(|server| {
                    server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .acquire_current_for_dispatch(&module_atom)
                })
            });
        let Some(activated) = activated else {
            if stripped {
                self.process
                    .record_saved_otp_argument_register_count(arity as usize);
                self.save_dispatch_module();
                return Err(InterpError::ModuleNotLoaded {
                    module: module_index,
                    resume_ip: self.process.ip,
                });
            }
            return Err(self.selected_module_info_badarg(arity));
        };
        let owner = ExecutionModuleOwner::activated(activated).dispatch_borrow();
        if !ready_replay {
            trace_call_ext_intercept(site.is_tail(), "erlang", "get_module_info", dest_arity);
        }
        match self.process.prepare_module_info(
            owner,
            module_atom,
            key,
            stripped,
            self.process.ip,
            site.into(),
        ) {
            Ok(value) => {
                self.process.x_regs[0] = value;
                if site.is_tail() {
                    self.tail_return_step()
                } else {
                    self.process.ip += 1;
                    Ok(DispatchStep::Continue)
                }
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn try_intercept_selected_code_get_debug_info(
        &mut self,
        site: DispatchSite,
        dest_arity: u32,
    ) -> Result<DispatchStep, InterpError> {
        let ready_replay = self
            .process
            .is_ready_module_info_replay(self.process.ip, site.into());
        let Some(ctx) = self.proc_ctx.as_deref_mut() else {
            return Err(self.selected_code_get_debug_info_badarg());
        };
        let Some(terms) = ctx.term_context else {
            return Err(self.selected_code_get_debug_info_badarg());
        };
        let module_atom =
            match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            }) {
                Ok(atom) => atom,
                Err(()) => return Err(self.selected_code_get_debug_info_badarg()),
            };
        let Some(module_index) = ctx.atom_table.by_name(module_atom.as_str()) else {
            return Err(self.selected_code_get_debug_info_badarg());
        };
        let activated = ctx
            .module_table
            .and_then(|modules| modules.get(&module_index).cloned())
            .or_else(|| {
                ctx.code_server.map(Arc::as_ref).and_then(|server| {
                    server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .acquire_current_for_dispatch(&module_atom)
                })
            });
        let Some(activated) = activated else {
            return Err(self.selected_code_get_debug_info_badarg());
        };
        let owner = ExecutionModuleOwner::activated(activated).dispatch_borrow();
        if !ready_replay {
            trace_call_ext_intercept(site.is_tail(), "code", "get_debug_info", dest_arity);
        }
        match self.process.prepare_module_info(
            owner,
            module_atom,
            ModuleInfoKey::DebugInfo,
            false,
            self.process.ip,
            site.into(),
        ) {
            Ok(value) => {
                self.process.x_regs[0] = value;
                if site.is_tail() {
                    self.tail_return_step()
                } else {
                    self.process.ip += 1;
                    Ok(DispatchStep::Continue)
                }
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn try_intercept_selected_record_definition(
        &mut self,
        site: DispatchSite,
        dest_arity: u32,
    ) -> Result<DispatchStep, InterpError> {
        let ready_replay = self
            .process
            .is_ready_module_info_replay(self.process.ip, site.into());
        let Some(ctx) = self.proc_ctx.as_deref_mut() else {
            return Err(self.selected_record_definition_badarg());
        };
        let Some(terms) = ctx.term_context else {
            return Err(self.selected_record_definition_badarg());
        };
        let module_atom =
            match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            }) {
                Ok(atom) => atom,
                Err(()) => return Err(self.selected_record_definition_badarg()),
            };
        let name_atom = match with_selected_resident_term(terms, self.process.x_regs[1], |value| {
            value.as_atom().map_err(|_| ())?.ok_or(())
        }) {
            Ok(atom) => atom,
            Err(()) => return Err(self.selected_record_definition_badarg()),
        };
        let Some(module_index) = ctx.atom_table.by_name(module_atom.as_str()) else {
            return Err(self.selected_record_definition_badarg());
        };
        let activated = ctx
            .module_table
            .and_then(|modules| modules.get(&module_index).cloned())
            .or_else(|| {
                ctx.code_server.map(Arc::as_ref).and_then(|server| {
                    server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .acquire_current_for_dispatch(&module_atom)
                })
            });
        let Some(activated) = activated else {
            return Err(self.selected_record_definition_badarg());
        };
        let owner = ExecutionModuleOwner::activated(activated).dispatch_borrow();
        let Some(record_index) = owner.module().records.iter().position(|def| {
            owner
                .activated_module()
                .atom(def.name)
                .is_some_and(|name| name.atom() == &name_atom)
        }) else {
            return Err(self.selected_record_definition_badarg());
        };
        if !ready_replay {
            trace_call_ext_intercept(site.is_tail(), "records", "get_definition", dest_arity);
        }
        match self.process.prepare_module_info(
            owner,
            module_atom,
            ModuleInfoKey::RecordDefinition { record_index },
            false,
            self.process.ip,
            site.into(),
        ) {
            Ok(value) => {
                self.process.x_regs[0] = value;
                if site.is_tail() {
                    self.tail_return_step()
                } else {
                    self.process.ip += 1;
                    Ok(DispatchStep::Continue)
                }
            }
            Err(error) => Err(error),
        }
    }
}
