//! The runtime BIF intercept.

use crate::*;

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    pub(crate) fn try_intercept_runtime_bif(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        site: DispatchSite,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let is_tail = site.is_tail();
        if module_name != "erlang"
            && module_name != "erts_internal"
            && module_name != "dreamvm_on_load_coordinator"
            && module_name != "records"
        {
            return None;
        }
        if !runtime_bif_may_intercept(module_name, func_name, arity) {
            return None;
        }

        if module_name == "erts_internal"
            && dispatch::runtime_erts_internal::selected_ets_operation(func_name, arity).is_some()
        {
            return self.try_intercept_selected_ets_point(module_name, func_name, arity, is_tail);
        }

        if module_name == "erlang" && func_name == "load_nif" && arity == 2 {
            let resident_site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if let Some(replay) =
                self.process
                    .replay_selected_nif_init(resident_site, is_tail, &owner)
            {
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                return Some(replay.map(|()| DispatchStep::Continue));
            }
            if self.process.selected_compatibility_build_replay_ready(
                resident_site,
                is_tail,
                &owner.0,
            ) {
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                return Some(
                    self.process
                        .replay_selected_compatibility_build(resident_site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }

            let answer = if !site.is_direct() {
                ResidentCompatibilityBuildAnswer::LoadNifError {
                    reason: erly_symbols::Atom::known("bad_lib"),
                    detail: ResidentLoadNifErrorDetail::Text(
                        "load_nif/2 must be explicitly called from the NIF module. It cannot be called through apply/3."
                            .to_owned(),
                    ),
                }
            } else {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let path = match decode_selected_charlist(terms, self.process.x_regs[0]) {
                    Ok(path) => path,
                    Err(()) => {
                        trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                        return Some(Err(self
                            .process
                            .request_bif_badarg_materialization("erlang", "load_nif", 2)
                            .unwrap_or_else(
                                InterpError::ResidentExceptionMaterializationFailed,
                            )));
                    }
                };
                match dreamvm_code_server::nif_interception::by_basename(
                    dispatch::runtime_code_loading::nif_basename(&path),
                ) {
                    Some(entry) => match entry.fake_load {
                        dreamvm_code_server::nif_interception::FakeLoad::AlreadyLoaded => {
                            ResidentCompatibilityBuildAnswer::Atom(erly_symbols::Atom::known("ok"))
                        }
                        dreamvm_code_server::nif_interception::FakeLoad::Reload => {
                            ResidentCompatibilityBuildAnswer::LoadNifError {
                                reason: erly_symbols::Atom::known("reload"),
                                detail: ResidentLoadNifErrorDetail::Atom(
                                    erly_symbols::Atom::from_utf8(entry.modules[0].as_bytes())
                                        .expect("a registered NIF module name is a valid atom"),
                                ),
                            }
                        }
                    },
                    None => {
                        if let Err(failure) = self.process.prevalidate_selected_nif_init() {
                            return Some(Err(failure.into()));
                        }
                        let mut permission = None;
                        let code_server = self.proc_ctx.as_deref()?.code_server;
                        let lifecycle = match code_server.as_ref() {
                            Some(server) => {
                                let mut server = server
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                match server.try_code_permission(
                                    dreamvm_code_server::CodePermissionPurpose::Mutation,
                                ) {
                                    dreamvm_code_server::CodePermissionAdmission::Closed => {
                                        return Some(Err(
                                            ResidentNifInitFailure::Finalization.into()
                                        ));
                                    }
                                    dreamvm_code_server::CodePermissionAdmission::Busy(retry) => {
                                        drop(server);
                                        let module = self
                                            .cur_module
                                            .activated_module()
                                            .module()
                                            .module_name()
                                            .clone();
                                        self.process.park_code_permission_retry(
                                            retry,
                                            ModuleActivationRetryOperation::LoadNif,
                                            module,
                                        );
                                        self.save_dispatch_module();
                                        return Some(Err(InterpError::ModuleActivationPending {
                                            resume_ip: self.process.ip,
                                        }));
                                    }
                                    dreamvm_code_server::CodePermissionAdmission::Acquired(
                                        acquired,
                                    ) => permission = Some(acquired),
                                }
                                server.begin_module_nif_load(
                                    &mut permission,
                                    self.cur_module.activated_module(),
                                )
                            }
                            None => Ok(dreamvm_code_server::ModuleNifLoadResult::NotIntercepted),
                        };
                        if let Some(permission) = permission {
                            self.process.retain_resident_code_mutation_retirement(
                                ResidentCodeMutationRetirement::Permission(permission),
                            );
                        }
                        let lifecycle = match lifecycle {
                            Ok(lifecycle) => lifecycle,
                            Err(_) => {
                                return Some(Err(ResidentNifInitFailure::Finalization.into()));
                            }
                        };
                        use dreamvm_code_server::ModuleNifLoadResult;
                        match lifecycle {
                            ModuleNifLoadResult::Started(attempt) => {
                                let callback = attempt.selected_load_callback();
                                trace_call_ext_intercept(
                                    is_tail,
                                    module_name,
                                    func_name,
                                    dest_arity,
                                );
                                return Some(Err(self.process.prepare_selected_nif_init(
                                    resident_site,
                                    is_tail,
                                    owner,
                                    self.process.x_regs[1],
                                    attempt,
                                    callback,
                                    std::sync::Arc::clone(
                                        code_server
                                            .as_ref()
                                            .expect("a started NIF has its exact code server"),
                                    ),
                                )));
                            }
                            ModuleNifLoadResult::ActivationReserved(retry) => {
                                let module = self
                                    .cur_module
                                    .activated_module()
                                    .module()
                                    .module_name()
                                    .clone();
                                self.process.park_module_activation_retry(
                                    retry,
                                    ModuleActivationRetryOperation::LoadNif,
                                    module,
                                );
                                self.save_dispatch_module();
                                trace_call_ext_intercept(
                                    is_tail,
                                    module_name,
                                    func_name,
                                    dest_arity,
                                );
                                return Some(Err(InterpError::ModuleActivationPending {
                                    resume_ip: self.process.ip,
                                }));
                            }
                            ModuleNifLoadResult::Reload => {
                                ResidentCompatibilityBuildAnswer::LoadNifError {
                                    reason: erly_symbols::Atom::known("reload"),
                                    detail: ResidentLoadNifErrorDetail::Text(
                                        "NIF library already loaded (reload disallowed since OTP 20)."
                                            .to_owned(),
                                    ),
                                }
                            }
                            ModuleNifLoadResult::Upgrade => {
                                ResidentCompatibilityBuildAnswer::LoadNifError {
                                    reason: erly_symbols::Atom::known("upgrade"),
                                    detail: ResidentLoadNifErrorDetail::Text(
                                        "Upgrade not supported by this NIF library.".to_owned(),
                                    ),
                                }
                            }
                            ModuleNifLoadResult::OldCode => {
                                ResidentCompatibilityBuildAnswer::LoadNifError {
                                    reason: erly_symbols::Atom::known("old_code"),
                                    detail: ResidentLoadNifErrorDetail::Text(format!(
                                        "Calling load_nif from old module '{}' not allowed",
                                        self.cur_module
                                            .activated_module()
                                            .module()
                                            .module_name()
                                            .as_str()
                                    )),
                                }
                            }
                            ModuleNifLoadResult::UnknownGeneration => {
                                ResidentCompatibilityBuildAnswer::LoadNifError {
                                    reason: erly_symbols::Atom::known("bad_lib"),
                                    detail: ResidentLoadNifErrorDetail::Text(
                                        "The calling module generation is not registered in this DREAM VM."
                                            .to_owned(),
                                    ),
                                }
                            }
                            ModuleNifLoadResult::NotIntercepted => {
                                ResidentCompatibilityBuildAnswer::LoadNifError {
                                    reason: erly_symbols::Atom::known("load_failed"),
                                    detail: ResidentLoadNifErrorDetail::Text(format!(
                                        "Failed to load NIF library: {path}"
                                    )),
                                }
                            }
                            ModuleNifLoadResult::UnsupportedEmptyRegistration => {
                                ResidentCompatibilityBuildAnswer::LoadNifError {
                                    reason: erly_symbols::Atom::known("load"),
                                    detail: ResidentLoadNifErrorDetail::Atom(
                                        erly_symbols::Atom::known("not_supported"),
                                    ),
                                }
                            }
                        }
                    }
                }
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .prepare_selected_compatibility_build(resident_site, is_tail, owner, answer)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        if module_name == "erts_internal" && func_name == "erase_persistent_terms" && arity == 0 {
            let ctx = self.proc_ctx.as_deref()?;
            let ok = ctx.atom_table.existing("ok")?;
            let result = ctx.term_context?.atom_word(&ok).ok()?;
            if ctx.persistent_term_table?.erase_all().is_err() {
                return Some(Err(self
                    .process
                    .request_system_limit_materialization()
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(self.finish_intercept_value(result, is_tail));
        }

        if module_name == "erts_internal" && func_name == "notify_breakpoint_hit" && arity == 3 {
            if !self.proc_ctx.as_deref()?.vm_registries?.debugger_enabled() {
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                // OTP rejects debugger-disabled calls before inspecting arguments.
                return Some(Err(self
                    .process
                    .request_synthetic_undef_materialization(
                        erly_symbols::Atom::known("erts_internal"),
                        erly_symbols::Atom::known("notify_breakpoint_hit"),
                        arity as usize,
                        is_tail,
                    )
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            let resident_site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if self.process.selected_runtime_debugger_notify_replay_ready(
                resident_site,
                is_tail,
                &owner,
            ) {
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                return Some(self.finish_resident_stateless_bif_replay());
            }

            let caller = &self.process.pid;
            let identity_domain = self.proc_ctx.as_deref()?.services.identity_domain();
            let answer = match dreamvm_bif_erlang::debugger::registered() {
                Some((debugger, _)) if &debugger == caller => Err("abort"),
                Some((debugger, session))
                    if caller.local_parts(identity_domain).is_some()
                        && debugger.local_parts(identity_domain).is_some() =>
                {
                    Ok(RuntimeDebuggerNotifyAnswer {
                        debugger,
                        caller: caller.clone(),
                        session,
                    })
                }
                Some(_) | None => Err("noproc"),
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(match answer {
                Ok(answer) => self
                    .process
                    .prepare_selected_runtime_debugger_notify(resident_site, is_tail, owner, answer)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
                Err(atom_name) => {
                    let ctx = self
                        .proc_ctx
                        .as_deref()
                        .expect("selected runtime debugger dispatch retains process context");
                    let terms = ctx
                        .term_context
                        .expect("selected runtime debugger dispatch retains term context");
                    let atom = match ctx.atom_table.intern(atom_name) {
                        Ok(atom) => atom,
                        Err(_) => {
                            return Some(Err(ResidentStatelessBifFailure::TerminalInstall.into()));
                        }
                    };
                    let value = match terms.atom_word(&atom) {
                        Ok(value) => value,
                        Err(_) => {
                            return Some(Err(ResidentStatelessBifFailure::TerminalInstall.into()));
                        }
                    };
                    self.process.x_regs[0] = value;
                    if is_tail {
                        self.tail_return_step()
                    } else {
                        self.process.ip += 1;
                        Ok(DispatchStep::Continue)
                    }
                }
            });
        }

        if module_name == "erlang" && func_name == "halt" && arity == 2 {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let options = with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                Ok(dreamvm_bif_erlang::lifecycle::parse_selected_halt_options(
                    value,
                ))
            });
            let flush = match options {
                Ok(Ok(flush)) => flush,
                Ok(Err(dreamvm_bif_erlang::lifecycle::SelectedHaltParseError::BadOptions)) => {
                    trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                    return Some(Err(self
                        .process
                        .request_bif_badopt_materialization("erlang", "halt", 2)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
                Ok(Err(_)) | Err(()) => {
                    return Some(Err(ResidentStatelessBifFailure::Dispatch.into()));
                }
            };
            let status = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                Ok(dreamvm_bif_erlang::lifecycle::parse_selected_halt_status(
                    value,
                ))
            });
            let action = match status {
                Ok(Ok(action)) => action,
                Ok(Err(dreamvm_bif_erlang::lifecycle::SelectedHaltParseError::BadStatus)) => {
                    trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                    return Some(Err(self
                        .process
                        .request_bif_badarg_materialization("erlang", "halt", 2)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
                Ok(Err(_)) | Err(()) => {
                    return Some(Err(ResidentStatelessBifFailure::Dispatch.into()));
                }
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return match action {
                dreamvm_bif_erlang::HaltAction::ExitCode(code) if flush => {
                    let ctx = self
                        .proc_ctx
                        .as_deref_mut()
                        .expect("selected halt intercept retains its scheduler context");
                    let request = ctx
                        .halt_request
                        .as_deref_mut()
                        .expect("selected halt intercept retains its scheduler halt request");
                    if request.is_none() {
                        *request = Some(code);
                    }
                    ctx.halt_caller = true;
                    Some(self.terminate_caller_at_halt_site())
                }
                immediate => {
                    dreamvm_bif_erlang::lifecycle::execute_selected_halt_immediate(immediate, flush)
                }
            };
        }

        if module_name == "erlang" && func_name == "system_info" && arity == 1 {
            if let Some(result) =
                self.try_intercept_selected_system_info_system_logger(site, dest_arity)
            {
                return Some(result);
            }
            if let Some(result) =
                self.try_intercept_selected_system_info_sequential_tracer(site, dest_arity)
            {
                return Some(result);
            }
        }

        if module_name == "erlang" && func_name == "system_flag" && arity == 2 {
            if let Some(result) = self.try_intercept_selected_scheduler_wall_time(site) {
                return Some(result);
            }
            let error_logger = {
                let ctx = self.proc_ctx.as_deref()?;
                let terms = ctx.term_context?;
                with_selected_resident_term(terms, *self.process.x_regs.first()?, |value| {
                    value.atom_name_is("error_logger").map_err(|_| ())
                })
                .ok()?
            };
            if error_logger {
                trace_call_ext_intercept(site.is_tail(), "erlang", "system_flag", dest_arity);
                return Some(Err(self
                    .process
                    .request_bif_badopt_materialization("erlang", "system_flag", 2)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            if let Some(result) = self.try_intercept_selected_system_logger_swap(site, dest_arity) {
                return Some(result);
            }
        }

        if module_name == "records" && func_name == "get_definition" && arity == 2 {
            return Some(self.try_intercept_selected_record_definition(site, dest_arity));
        }

        if module_name == "erlang" && func_name == "get_module_info" && matches!(arity, 1 | 2) {
            return Some(self.try_intercept_selected_module_info(arity, site, dest_arity));
        }

        if module_name == "erlang" && func_name == "match_spec_test" && arity == 3 {
            return Some(self.try_intercept_selected_match_spec_test(site, dest_arity));
        }

        if func_name == "trace_pattern"
            && ((module_name == "erlang" && arity == 2)
                || (module_name == "erts_internal" && matches!(arity, 3 | 4)))
        {
            let module = if module_name == "erlang" {
                "erlang"
            } else {
                "erts_internal"
            };
            return Some(
                self.try_intercept_selected_trace_pattern(module, arity, site, dest_arity),
            );
        }
        if module_name == "dreamvm_on_load_coordinator" && func_name == "finish" && arity == 2 {
            {
                let stateless_site = if is_tail {
                    ResidentStatelessBifSite::CallExtOnly
                } else {
                    ResidentStatelessBifSite::CallExt
                };
                let owner = self.cur_module.owner().dispatch_borrow();
                if self.process.selected_compatibility_build_replay_ready(
                    stateless_site,
                    is_tail,
                    &owner.0,
                ) {
                    trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                    return Some(
                        self.process
                            .replay_selected_compatibility_build(stateless_site, is_tail, owner)
                            .and_then(|()| self.finish_resident_stateless_bif_replay()),
                    );
                }
            }
            if !site.is_direct() {
                return Some(Err(self
                    .process
                    .request_bif_badarg_materialization("dreamvm_on_load_coordinator", "finish", 2)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }

            let module = {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_atom().map_err(|_| ())?.ok_or(())
                }) {
                    Ok(module) => module,
                    Err(()) => {
                        return Some(Err(self
                            .process
                            .request_bif_badarg_materialization(
                                "dreamvm_on_load_coordinator",
                                "finish",
                                2,
                            )
                            .unwrap_or_else(
                                InterpError::ResidentExceptionMaterializationFailed,
                            )));
                    }
                }
            };
            let module_index = AtomIndex::pack(module.clone(), 0, 0);

            let keep = {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                    value.atom_name_is("ok").map_err(|_| ())
                })
                .unwrap_or(false)
            };
            if !keep {
                self.process.consume_module_activation_replay(
                    ModuleActivationRetryOperation::FailedOnLoadPurge,
                    &module,
                );
            }
            let recovering_failed_purge =
                !keep && self.process.resume_failed_on_load_purge(&module);
            if !recovering_failed_purge && !self.process.classify_on_load_result(&module, keep) {
                return Some(Err(self
                    .process
                    .request_bif_badarg_materialization("dreamvm_on_load_coordinator", "finish", 2)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            if keep {
                return Some(self.finish_purge_answer(PurgeAnswer::Boolean(true), site));
            }

            if !recovering_failed_purge {
                let marked = self
                    .proc_ctx
                    .as_ref()
                    .and_then(|ctx| ctx.code_server.map(Arc::as_ref))
                    .is_some_and(|server| {
                        server
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .mark_pending_on_load_failed(&module)
                            .is_ok()
                    });
                if !marked {
                    self.process.mark_on_load_failed_terminal(&module);
                    return Some(self.finish_purge_answer(PurgeAnswer::Boolean(false), site));
                }
            }
            let purpose = dreamvm_process::PendingPurgePurpose::Return(
                dreamvm_process::PurgeReturnShape::Boolean,
            );
            return Some(
                match self.begin_purge_orchestration(
                    module_index,
                    true,
                    purpose,
                    PurgePreparation::FailedOnLoad,
                ) {
                    Some(PurgeStart::Trapped(future)) => {
                        self.bif_trap_step(future, is_tail, dest_arity as usize)
                    }
                    Some(PurgeStart::NoOldGeneration) => {
                        self.finish_purge_answer(PurgeAnswer::Boolean(true), site)
                    }
                    Some(PurgeStart::FailedTerminal) => {
                        self.process.mark_on_load_failed_terminal(&module);
                        self.finish_purge_answer(PurgeAnswer::Boolean(false), site)
                    }
                    Some(PurgeStart::ActivationReserved(retry)) => {
                        self.process.park_module_activation_retry(
                            retry,
                            ModuleActivationRetryOperation::FailedOnLoadPurge,
                            module,
                        );
                        self.save_dispatch_module();
                        Err(InterpError::ModuleActivationPending {
                            resume_ip: self.process.ip,
                        })
                    }
                    Some(PurgeStart::PermissionBusy(retry)) => {
                        self.process.park_code_permission_retry(
                            retry,
                            ModuleActivationRetryOperation::FailedOnLoadPurge,
                            module,
                        );
                        self.save_dispatch_module();
                        Err(InterpError::ModuleActivationPending {
                            resume_ip: self.process.ip,
                        })
                    }
                    Some(PurgeStart::Busy | PurgeStart::ExistingPurge(_)) | None => Err(self
                        .process
                        .request_bif_badarg_materialization(
                            "dreamvm_on_load_coordinator",
                            "finish",
                            2,
                        )
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)),
                },
            );
        }

        if module_name == "erlang" && func_name == "call_on_load_function" && arity == 1 {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let module = match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            }) {
                Ok(module) => module,
                Err(()) => {
                    return Some(Err(self
                        .process
                        .request_bif_badarg_materialization("erlang", "call_on_load_function", 1)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            };
            let lease = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.code_server.map(Arc::as_ref))
                .and_then(|server| {
                    let server = server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match self.process.on_load_coordinator.as_ref() {
                        Some(state) if state.module == module => state
                            .candidate
                            .as_ref()
                            .and_then(|token| server.acquire_pending_on_load_for_token(token).ok()),
                        Some(_) => None,
                        None => server.acquire_pending_on_load(&module).ok(),
                    }
                });
            let Some(lease) = lease else {
                return Some(Err(self
                    .process
                    .request_bif_badarg_materialization("erlang", "call_on_load_function", 1)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            };
            let entry_ip = lease.entry_ip();
            let owner = ExecutionModuleOwner::pending_on_load(lease);
            let target = owner.dispatch_borrow();
            let return_trace = match self.selected_call_trace_preflight(&target, entry_ip, is_tail)
            {
                Ok(return_trace) => return_trace,
                Err(error) => return Some(Err(error)),
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            if is_tail {
                self.enter_tail_module(owner);
                self.push_tail_trace_return_frame(return_trace);
            } else {
                let caller = self.cur_module.replace(owner);
                self.process.push_return_frame(ReturnFrame {
                    return_ip: self.process.ip + 1,
                    return_module: Some(caller),
                    caller_y_top: self.process.y_top,
                    caller_stack_words: self.process.stack_words,
                    return_attachment: return_trace,

                    resident_ets_fold: None,
                    retained_y_ceiling: 0,
                    debugger_saved_x: None,
                    native_caller: None,
                    #[cfg(feature = "scoped-transaction-jit")]
                    transaction_caller: false,
                });
            }
            self.process.ip = entry_ip;
            return Some(Ok(DispatchStep::Continue));
        }

        if module_name == "erlang" && func_name == "finish_after_on_load" && arity == 2 {
            let ctx = self.proc_ctx.as_deref()?;
            let terms = ctx.term_context?;
            let module = match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            }) {
                Ok(module) => module,
                Err(()) => {
                    return Some(Err(self
                        .process
                        .request_bif_badarg_materialization("erlang", "finish_after_on_load", 2)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            };
            let keep = match decode_selected_boolean(terms, self.process.x_regs[1]) {
                Ok(keep) => keep,
                Err(()) => {
                    return Some(Err(self
                        .process
                        .request_bif_badarg_materialization("erlang", "finish_after_on_load", 2)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            if keep {
                let submission = self.proc_ctx.as_ref().and_then(|ctx| {
                    let caller = ctx.resident_ops.current_pid()?.clone();
                    Some((Arc::clone(ctx.code_service?), caller))
                });
                let Some((service, caller)) = submission else {
                    return Some(Err(self
                        .process
                        .request_bif_badarg_materialization("erlang", "finish_after_on_load", 2)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                };
                return Some(self.bif_trap_step(
                    service.submit(caller, CodeServiceOperation::FinishAfterOnLoad(module)),
                    is_tail,
                    dest_arity as usize,
                ));
            }

            let marked = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.code_server.map(Arc::as_ref))
                .is_some_and(|server| {
                    server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .mark_pending_on_load_failed(&module)
                        .is_ok()
                });
            if !marked {
                return Some(Err(self
                    .process
                    .request_bif_badarg_materialization("erlang", "finish_after_on_load", 2)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            let true_atom = ctx
                .atom_table
                .existing("true")
                .expect("the VM atom table retains the true atom");
            self.process.x_regs[0] = terms
                .atom_word(&true_atom)
                .expect("the exact process term context retains admitted atoms");
            return Some(if is_tail {
                self.tail_return_step()
            } else {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            });
        }

        if module_name == "erlang" && func_name == "finish_loading" && arity == 1 {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let handles = match decode_selected_prepared_code_handles(terms, self.process.x_regs[0])
            {
                Ok(handles) => handles,
                Err(dreamvm_bif_erlang::prepared_code::PreparedCodeClaimRejection::Allocation) => {
                    return Some(Err(self
                        .process
                        .request_system_limit_materialization()
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
                Err(
                    dreamvm_bif_erlang::prepared_code::PreparedCodeClaimRejection::InvalidHandle,
                ) => {
                    return Some(Err(self
                        .process
                        .request_bif_badarg_materialization("erlang", "finish_loading", 1)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            };
            let submission = self.proc_ctx.as_ref().and_then(|ctx| {
                let caller = ctx.resident_ops.current_pid()?.clone();
                Some((
                    Arc::clone(ctx.code_service?),
                    caller,
                    Arc::clone(ctx.prepared_code),
                ))
            });
            let Some((service, caller, prepared_code)) = submission else {
                return Some(Err(self
                    .process
                    .request_bif_badarg_materialization("erlang", "finish_loading", 1)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(self.bif_trap_step(
                service.submit(
                    caller,
                    CodeServiceOperation::FinishLoading {
                        registry: prepared_code,
                        handles,
                    },
                ),
                is_tail,
                dest_arity as usize,
            ));
        }

        None
    }
}
