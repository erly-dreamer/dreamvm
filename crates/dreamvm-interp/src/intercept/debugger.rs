//! The debugger intercepts.

use crate::*;

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    pub(crate) fn finish_debugger_entry(
        &mut self,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        let mark =
            self.selected_call_trace_preflight_surface(module, self.process.ip, false, true)?;
        let frame = self
            .process
            .call_stack
            .last_mut()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        let attachment = frame
            .return_attachment
            .as_mut()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        let attachment: &mut ReturnAttachment = attachment;
        let bank = attachment
            .debugger_saved_x
            .as_mut()
            .filter(|bank| bank.entry_pending)
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        attachment.trace = mark.and_then(|mut mark| mark.trace.take());
        bank.entry_pending = false;
        Ok(DispatchStep::Continue)
    }

    /// Enter the loaded debugger helper while retaining live X in ordinary Y.
    pub(crate) fn op_debug_line(
        &mut self,
        module: &ExecutionModuleDispatchBorrow,
        live: u32,
    ) -> Result<DispatchStep, InterpError> {
        self.process.record_gc_live(live);
        if !module.line_breakpoint_instrumented()
            || !dreamvm_bif_erlang::debugger::attached()
            || !dreamvm_bif_erlang::debugger::any_line_breakpoint()
        {
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        }
        let Some((_, line)) = module
            .module()
            .line_map
            .location_at_ip_borrowed(self.process.ip)
        else {
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        };
        let module_atom = module.atom(module.module().name).atom();
        if !dreamvm_bif_erlang::debugger::is_line_breakpoint(module_atom, line) {
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        }
        let Some(function) = module.module().function_at_ip(self.process.ip) else {
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        };
        let function_atom = module.atom(function.name).atom();
        if module_atom.as_str() == "erts_internal"
            && function_atom.as_str() == "breakpoint"
            && function.arity == 4
        {
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        }
        let (helper_module, helper_function, resolution, arguments) = {
            let context = self
                .proc_ctx
                .as_deref()
                .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
            let helper_module = context
                .atom_table
                .intern("erts_internal")
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            let helper_function = context
                .atom_table
                .intern("breakpoint")
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            let resolution = resolve_dynamic_mfa_target(
                self.cur_module.owner(),
                context.module_table,
                context.code_server.map(Arc::as_ref),
                &helper_module,
                &helper_function,
                4,
            );
            let terms = context
                .term_context
                .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
            let arguments = [
                terms
                    .atom_word(module.atom(module.module().name))
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                terms
                    .atom_word(module.atom(function.name))
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                terms
                    .small_word(i64::from(function.arity))
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                terms
                    .small_word(i64::from(line))
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
            ];
            (helper_module, helper_function, resolution, arguments)
        };
        let (owner, entry_ip) = match resolution {
            DirectMfaTargetResolution::CurrentExport { owner, entry_ip } => (owner, entry_ip),
            DirectMfaTargetResolution::Absent
                if !self.process.autoload_already_failed(&helper_module) =>
            {
                let live = usize::try_from(live)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                if live > X_REG_COUNT {
                    return Err(ResidentStatelessBifFailure::TerminalInstall.into());
                }
                self.process.record_saved_otp_argument_register_count(live);
                return self.signal_stock_autoload("debug_line", helper_module, helper_function, 4);
            }
            _ => {
                self.process.ip += 1;
                return Ok(DispatchStep::Continue);
            }
        };
        let live =
            usize::try_from(live).map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        if live > X_REG_COUNT {
            return Err(ResidentStatelessBifFailure::TerminalInstall.into());
        }
        let extent = live.max(4);
        let start = self.process.y_stack.len();
        let end = start
            .checked_add(live)
            .ok_or(ResidentStatelessBifFailure::HolderAllocation)?;
        // OTP saves both the original continuation and the cleanup continuation.
        // Physical Y tail retention does not add logical stack words.
        self.process
            .record_gc_live(u32::try_from(live).expect("validated debugger live extent"));
        if !dreamvm_gc::request_young_capacity(live.saturating_add(2)) && self.preemptible {
            return Ok(DispatchStep::Service {
                resume_ip: self.process.ip,
            });
        }
        if self
            .process
            .x_regs
            .try_reserve(extent.saturating_sub(self.process.x_regs.len()))
            .is_err()
            || self.process.try_reserve_y_words(live).is_err()
            || self.process.try_reserve_return_frames(1).is_err()
        {
            return Ok(DispatchStep::Service {
                resume_ip: self.process.ip,
            });
        }
        let Ok(mut return_attachment) = ReturnAttachmentBox::try_empty() else {
            return Ok(DispatchStep::Service {
                resume_ip: self.process.ip,
            });
        };
        return_attachment.debugger_saved_x = Some(DebuggerSavedX {
            start,
            live,
            entry_pending: true,
        });
        let caller_y_top = self.process.y_top;
        let caller_stack_words = self.process.stack_words;
        let nil = self.process.nil_value();
        if self.process.x_regs.len() < extent {
            self.process.x_regs.resize(extent, nil);
        }
        for index in 0..live {
            self.process.y_stack.push(self.process.x_regs[index]);
        }
        self.process.y_top = end;
        self.process.grow_stack_words(live.saturating_add(2));
        let caller = self.cur_module.replace(owner);
        self.process.push_return_frame(ReturnFrame {
            return_ip: self.process.ip + 1,
            return_module: Some(caller),
            caller_y_top,
            caller_stack_words,
            return_attachment: Some(return_attachment),
            native_caller: None,
            #[cfg(feature = "scoped-transaction-jit")]
            transaction_caller: false,
            retained_y_ceiling: 0,
        });
        self.process.x_regs[..4].copy_from_slice(&arguments);
        self.process.record_gc_live(4);
        self.process.ip = entry_ip;
        Ok(DispatchStep::Continue)
    }

    /// Advance a source marker without changing process state.
    ///
    /// Instrumented body markers retain their live register extent separately
    /// from ordinary source and coverage markers. Their debugger call joins
    /// the selected return-frame protocol.
    pub(crate) fn op_line_marker(
        &mut self,
        module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
    ) -> Result<DispatchStep, InterpError> {
        module.activated_module().record_line_coverage_at_ip(*ip);

        *ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// Resolve a module atom to its currently-loaded code, for the debugger.
    ///
    /// The callable-set union `erlang:module_loaded/1` consults: the dispatch
    /// `module_table` (a strict superset of the code server's current
    /// generation -- it also holds preloaded modules) plus the code server's
    /// current generation. `None` means the module has no current code, which is
    /// what OTP's `erts_get_module` / null `code_hdr` check reports as
    /// `{badkey, Module}`.
    fn debugger_loaded_module(
        &self,
        name: &erly_symbols::Atom,
    ) -> Option<Arc<ActivatedExecutionModule>> {
        let ctx = self.proc_ctx.as_ref()?;
        if let Some(table) = ctx.module_table
            && let Ok(index) = ctx.atom_table.intern(name.as_str())
            && let Some(module) = table.get(&index)
        {
            return Some(Arc::clone(module));
        }
        ctx.code_server.map(Arc::as_ref).and_then(|server| {
            server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .acquire_current_for_dispatch(name)
        })
    }

    /// Prepare the debugger breakpoint verdict through the original holder.
    ///
    /// Disabled debugger configuration raises `undef`. Enabled calls validate
    /// the original arguments before looking up current code and its genuine
    /// instrumented body sites. The prepared result and registry change publish
    /// once through the selected holder; malformed arguments do not fall through
    /// to a second installing provider.
    ///
    /// OTP source: `erts/emulator/beam/erl_debugger.c::erl_debugger_breakpoint_3`.
    pub(crate) fn try_intercept_erl_debugger_breakpoint(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erl_debugger" || func_name != "breakpoint" || arity != 3 {
            return None;
        }
        // No process context means no code table to judge against: fall through
        // rather than answer `badkey` for a module we simply cannot see.
        self.proc_ctx.as_ref()?;

        if !self.proc_ctx.as_deref()?.vm_registries?.debugger_enabled() {
            // OTP's BIF checks ERTS_DEBUGGER_ENABLED before argument shape.
            return None;
        }

        {
            let site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if self
                .process
                .selected_erl_debugger_breakpoint_replay_ready(site, is_tail, &owner)
            {
                return Some(
                    self.process
                        .replay_selected_erl_debugger_breakpoint_verdict(site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }

            let terms = self.proc_ctx.as_deref()?.term_context?;
            let m_atom = match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            }) {
                Ok(module) => module,
                Err(()) => {
                    return Some(Err(self
                        .process
                        .request_error_atom_materialization("badarg")
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            };
            let (original_line, line) =
                match with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                    let original = value.as_small().ok_or(())?;
                    // OTP erl_debugger.c::erl_debugger_breakpoint_3 narrows its
                    // signed Small to C int before checking positivity.
                    let line = original as i32;
                    (line > 0).then_some((original, line as u32)).ok_or(())
                }) {
                    Ok(line) => line,
                    Err(()) => {
                        return Some(Err(self
                            .process
                            .request_error_atom_materialization("badarg")
                            .unwrap_or_else(
                                InterpError::ResidentExceptionMaterializationFailed,
                            )));
                    }
                };
            let install =
                match with_selected_resident_term(terms, self.process.x_regs[2], |value| {
                    let flag = value.as_atom().map_err(|_| ())?.ok_or(())?;
                    match flag.as_str() {
                        "true" => Ok(true),
                        "false" => Ok(false),
                        _ => Err(()),
                    }
                }) {
                    Ok(install) => install,
                    Err(()) => {
                        return Some(Err(self
                            .process
                            .request_error_atom_materialization("badarg")
                            .unwrap_or_else(
                                InterpError::ResidentExceptionMaterializationFailed,
                            )));
                    }
                };

            let verdict = match self.debugger_loaded_module(&m_atom) {
                None => ErlDebuggerBreakpointVerdict::ModuleMissing(m_atom),
                Some(module) if !module.line_breakpoint_instrumented() => {
                    ErlDebuggerBreakpointVerdict::ModuleUnsupported(m_atom)
                }
                Some(module) if module.module().breakpoint_lines.contains_line(line) => {
                    ErlDebuggerBreakpointVerdict::Accepted {
                        module: m_atom,
                        line,
                        install,
                    }
                }
                Some(module) => ErlDebuggerBreakpointVerdict::LineRejected {
                    unsupported: module.module().line_map.contains_line(line),
                    line: original_line,
                },
            };
            Some(
                self.process
                    .prepare_selected_erl_debugger_breakpoint_verdict(site, is_tail, owner, verdict)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            )
        }
    }

    /// `erl_debugger:breakpoints/1,3` intercept: enumerate a module's available
    /// line breakpoints.
    ///
    /// Both BIFs read the loaded module's line-breakpoint sites, which the
    /// layer-6 `#[bif]` surface cannot see, so they live here rather than as
    /// `#[bif]`s (their preloaded `erl_debugger.beam` bodies are
    /// `erlang:nif_error(undef)`).
    ///
    /// - `breakpoints(Module)` -> `{ok, #{{F, A} => #{Line => boolean()}}}` with
    ///   an entry for EVERY function in the module, including `module_info/0,1`;
    ///   a function with no breakpoint site maps to the empty map. A module with
    ///   no current code answers `{error, badkey}` -- the bare atom, not a tuple
    ///   (`erl_debugger.c::erl_debugger_breakpoints_1`).
    /// - `breakpoints(Module, Fun, Arity)` -> `{ok, #{Line => boolean()}}`, or
    ///   `{error, {badkey, Module}}` when the module is not loaded and
    ///   `{error, {badkey, {Fun, Arity}}}` when the module carries no such
    ///   function.
    ///
    /// Each line's value is whether a breakpoint is currently ARMED there,
    /// straight from the debugger's line-breakpoint registry -- OTP reads the
    /// installed/uninstalled state of the trampoline at the same code position
    /// (`erts_is_line_breakpoint_code`).
    ///
    /// A malformed argument raises `badarg` here rather than falling through:
    /// the preloaded body would raise `undef`, and OTP checks argument shape
    /// first.
    ///
    /// OTP source: `erts/emulator/beam/erl_debugger.c::erl_debugger_breakpoints_1`
    /// / `erl_debugger_breakpoints_3` / `build_breakpoints_info_for_fun`.
    pub(crate) fn try_intercept_erl_debugger_breakpoints(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erl_debugger" || func_name != "breakpoints" {
            return None;
        }
        if arity != 1 && arity != 3 {
            return None;
        }
        // No process context means no code table to enumerate; fall through to
        // the preloaded `nif_error(undef)` body rather than invent an answer.
        self.proc_ctx.as_ref()?;

        if !self.proc_ctx.as_deref()?.vm_registries?.debugger_enabled() {
            // OTP's BIF checks ERTS_DEBUGGER_ENABLED before argument shape.
            return None;
        }

        {
            let site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if self
                .process
                .selected_erl_debugger_breakpoint_replay_ready(site, is_tail, &owner)
            {
                return Some(
                    self.process
                        .replay_selected_erl_debugger_breakpoint_verdict(site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }

            let terms = self.proc_ctx.as_deref()?.term_context?;
            let m_atom = match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            }) {
                Ok(module) => module,
                Err(()) => {
                    return Some(Err(self
                        .process
                        .request_error_atom_materialization("badarg")
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            };
            // breakpoints/3 validates Fun and Arity before looking up Module.
            let target = if arity == 3 {
                let function =
                    match with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                        value.as_atom().map_err(|_| ())?.ok_or(())
                    }) {
                        Ok(function) => function,
                        Err(()) => {
                            return Some(Err(self
                                .process
                                .request_error_atom_materialization("badarg")
                                .unwrap_or_else(
                                    InterpError::ResidentExceptionMaterializationFailed,
                                )));
                        }
                    };
                let function_arity =
                    match with_selected_resident_term(terms, self.process.x_regs[2], |value| {
                        value
                            .as_small()
                            .and_then(|value| u32::try_from(value).ok())
                            .ok_or(())
                    }) {
                        Ok(function_arity) => function_arity,
                        Err(()) => {
                            return Some(Err(self
                                .process
                                .request_error_atom_materialization("badarg")
                                .unwrap_or_else(
                                    InterpError::ResidentExceptionMaterializationFailed,
                                )));
                        }
                    };
                Some((function, function_arity))
            } else {
                None
            };

            let verdict = match self.debugger_loaded_module(&m_atom) {
                None if arity == 1 => ErlDebuggerBreakpointEnumeration::ModuleMissing,
                None => ErlDebuggerBreakpointEnumeration::FunctionModuleMissing(m_atom),
                Some(module) => match target {
                    None => {
                        let functions = &module.module().functions;
                        let mut snapshots = Vec::new();
                        if snapshots.try_reserve_exact(functions.len()).is_err() {
                            return Some(Err(ResidentStatelessBifFailure::HolderAllocation.into()));
                        }
                        for (index, function) in functions.iter().enumerate() {
                            if u32::try_from(index).is_err() {
                                return Some(Err(
                                    ResidentStatelessBifFailure::HolderAllocation.into()
                                ));
                            }
                            snapshots.push(ErlDebuggerBreakpointFunctionSnapshot {
                                function: module
                                    .atom(function.name)
                                    .expect("a debugger function name was activated")
                                    .atom()
                                    .clone(),
                                arity: function.arity,
                                lines: Vec::new(),
                            });
                        }
                        if module.line_breakpoint_instrumented() {
                            for (func_idx, line) in module.module().breakpoint_lines.entries() {
                                if let Some(snapshot) = snapshots.get_mut(func_idx as usize) {
                                    if snapshot.lines.try_reserve(1).is_err() {
                                        return Some(Err(
                                            ResidentStatelessBifFailure::HolderAllocation.into(),
                                        ));
                                    }
                                    snapshot.lines.push(ErlDebuggerBreakpointLineSnapshot {
                                        line,
                                        armed: false,
                                    });
                                }
                            }
                            for snapshot in &mut snapshots {
                                snapshot.lines.sort_unstable_by_key(|entry| entry.line);
                                snapshot.lines.dedup_by_key(|entry| entry.line);
                                for entry in &mut snapshot.lines {
                                    entry.armed = dreamvm_bif_erlang::debugger::is_line_breakpoint(
                                        &m_atom, entry.line,
                                    );
                                }
                            }
                        }
                        ErlDebuggerBreakpointEnumeration::Module(snapshots)
                    }
                    Some((function, function_arity)) => {
                        let snapshot_lines = |index: u32| {
                            if !module.line_breakpoint_instrumented() {
                                return Ok::<_, ResidentStatelessBifFailure>(Vec::new());
                            }
                            let mut lines: Vec<u32> = module
                                .module()
                                .breakpoint_lines
                                .lines_for_function(index)
                                .collect();
                            lines.sort_unstable();
                            lines.dedup();
                            let mut snapshots = Vec::new();
                            snapshots
                                .try_reserve_exact(lines.len())
                                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                            for line in lines {
                                snapshots.push(ErlDebuggerBreakpointLineSnapshot {
                                    line,
                                    armed: dreamvm_bif_erlang::debugger::is_line_breakpoint(
                                        &m_atom, line,
                                    ),
                                });
                            }
                            Ok::<_, ResidentStatelessBifFailure>(snapshots)
                        };
                        let found = module.module().functions.iter().position(|candidate| {
                            module
                                .atom(candidate.name)
                                .is_some_and(|name| name.atom() == &function)
                                && candidate.arity == function_arity
                        });
                        match found.and_then(|index| u32::try_from(index).ok()) {
                            Some(index) => match snapshot_lines(index) {
                                Ok(lines) => ErlDebuggerBreakpointEnumeration::Function(lines),
                                Err(error) => return Some(Err(error.into())),
                            },
                            None => ErlDebuggerBreakpointEnumeration::FunctionMissing {
                                function,
                                arity: function_arity,
                            },
                        }
                    }
                },
            };
            let verdict = ErlDebuggerBreakpointVerdict::Enumeration(verdict);
            Some(
                self.process
                    .prepare_selected_erl_debugger_breakpoint_verdict(site, is_tail, owner, verdict)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            )
        }
    }

    /// Reroute a call into an interpreted module to
    /// `error_handler:breakpoint(Mod, Func, Args)` -- the OTP `int`/`debugger`
    /// interpret path.
    ///
    /// When the `int` debugger interprets a module (via
    /// `erts_debug:breakpoint({Mod,'_','_'}, true)`), the C BEAM reroutes every
    /// call into that module to `error_handler:breakpoint/3`, which forwards to
    /// `int:eval/3` -> `dbg_debugged:eval/3` -> `dbg_ieval:eval/3`, the
    /// pure-Erlang meta-interpreter. The meta-interpreter reads the module's
    /// abstract code from `dbg_iserver` and never calls the native bytecode, so
    /// this reroute does not recurse through the interpreted module.
    ///
    /// Returns `Some(...)` when the call was rerouted (the target module is
    /// interpreted and `error_handler` is loaded with a `breakpoint/3` entry);
    /// `None` to fall through to ordinary native dispatch. The caller has
    /// already gated this on
    /// [`dreamvm_bif_erlang::breakpoint::any_breakpoint_active`].
    ///
    /// OTP source: `lib/kernel/src/erts_debug.erl:50` (reroute semantics),
    /// `lib/kernel/src/error_handler.erl:133` (`breakpoint(M,F,A) ->
    /// (int()):eval(M,F,A)`), `lib/debugger/src/dbg_ieval.erl`.
    pub(crate) fn try_reroute_breakpoint(
        &mut self,
        module: &erly_symbols::Atom,
        _func_name: &str,
        dest_arity: u32,
        _site: DispatchSite,
    ) -> Option<MfaDispatchOutcome> {
        // Only the module-keyed registry matters here; the resolved Atom is
        // already available from the shared MFA funnel.
        if !dreamvm_bif_erlang::breakpoint::is_interpreted(module) {
            return None;
        }

        // Resolve `error_handler:breakpoint/3`. `error_handler` is never itself
        // interpreted, so the forwarded call runs natively -- no reroute loop.
        let ctx = self.proc_ctx.as_ref()?;
        let mt = ctx.module_table?;
        let eh_idx = error_handler_atom_index();
        let bp_idx = breakpoint_func_atom_index();
        let handler_mod = mt.get(eh_idx).cloned()?;
        let entry_ip = find_function_entry_ip(&handler_mod, bp_idx, 3)?;

        let (target_module, target_function) = (
            ctx.atom_table
                .intern(module.as_str())
                .expect("a resolved MFA module atom remains interned"),
            ctx.atom_table
                .intern(_func_name)
                .expect("a resolved MFA function atom remains interned"),
        );

        {
            let is_tail = _site.is_tail();
            let holder_site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            let replay_ready = self
                .process
                .selected_erl_debugger_reroute_args_replay_ready(
                    holder_site,
                    Register::X(2),
                    is_tail,
                    &owner,
                    dest_arity as usize,
                );
            if let Err(error) = self.process.reserve_selected_erl_debugger_reroute_args(
                holder_site,
                Register::X(2),
                is_tail,
                owner,
                dest_arity as usize,
            ) {
                return Some(MfaDispatchOutcome::Handled(Err(error)));
            }
            if !replay_ready {
                return Some(MfaDispatchOutcome::Handled(Err(
                    ResidentStatelessBifFailure::StaleRequest.into(),
                )));
            }
            let terms = match self.proc_ctx.as_deref().and_then(|ctx| ctx.term_context) {
                Some(terms) => terms,
                None => {
                    return Some(MfaDispatchOutcome::Handled(Err(
                        ResidentStatelessBifFailure::TerminalInstall.into(),
                    )));
                }
            };
            let target_module = match terms.atom_word(&target_module) {
                Ok(module) => module,
                Err(_) => {
                    return Some(MfaDispatchOutcome::Handled(Err(
                        ResidentStatelessBifFailure::TerminalInstall.into(),
                    )));
                }
            };
            let target_function = match terms.atom_word(&target_function) {
                Ok(function) => function,
                Err(_) => {
                    return Some(MfaDispatchOutcome::Handled(Err(
                        ResidentStatelessBifFailure::TerminalInstall.into(),
                    )));
                }
            };
            if let Err(failure) = self
                .process
                .finish_selected_erl_debugger_reroute_args(Register::X(2))
            {
                return Some(MfaDispatchOutcome::Handled(Err(failure.into())));
            }

            let caller = self
                .cur_module
                .replace(ExecutionModuleOwner::activated(handler_mod));
            self.process.push_return_frame(ReturnFrame {
                return_ip: self.process.ip + 1,
                return_module: Some(caller),
                caller_y_top: self.process.y_top,
                caller_stack_words: self.process.stack_words,
                return_attachment: None,

                retained_y_ceiling: 0,
                native_caller: None,
                #[cfg(feature = "scoped-transaction-jit")]
                transaction_caller: false,
            });
            self.process.ip = entry_ip;
            self.process.x_regs[0] = target_module;
            self.process.x_regs[1] = target_function;
            Some(MfaDispatchOutcome::Handled(Ok(DispatchStep::Continue)))
        }
    }

    /// `erts_debug:breakpoint(MFASpec, Flag)` -- populate / clear the debugger
    /// reroute registry, returning the count of matched functions.
    ///
    /// `MFASpec` is `{Module, Function, Arity}` where `Function` may be `'_'`
    /// (all functions) and `Arity` may be `'_'`. `Flag` is `true` (install the
    /// reroute) or `false` (clear it). The return value is the number of
    /// functions the spec matched -- `int:i/1` asserts this is `> 0`
    /// (`int.erl:891`). The count includes the compiler-generated
    /// `module_info/0` and `module_info/1` (OTP counts every loaded function),
    /// so a whole-module wildcard on a module with N source functions returns
    /// N + 2.
    ///
    /// Implemented as an intercept (not a `#[bif]`) because it needs the loaded
    /// module's function list from the interpreter's module table.
    ///
    /// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_breakpoint_2`,
    /// `lib/kernel/src/erts_debug.erl:50-66`.
    pub(crate) fn try_intercept_erts_debug_breakpoint(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erts_debug" || func_name != "breakpoint" || arity != 2 {
            return None;
        }

        {
            let site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if self
                .process
                .selected_erts_debug_breakpoint_replay_ready(site, is_tail, &owner)
            {
                return Some(
                    self.process
                        .replay_selected_erts_debug_breakpoint_verdict(site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }

            let terms = self.proc_ctx.as_deref()?.term_context?;
            let spec = with_selected_resident_term(terms, self.process.x_regs[0], |spec| {
                let decoded = spec
                    .with_tuple(|tuple| {
                        if tuple.arity() != 3 {
                            return Err(());
                        }
                        let module = tuple
                            .with_element(0, |value| value.as_atom().map_err(|_| ()))
                            .map_err(|_| ())?
                            .map_err(|_| ())?
                            .ok_or(())?;
                        let function = tuple
                            .with_element(1, |value| value.as_atom().map_err(|_| ()))
                            .map_err(|_| ())?
                            .map_err(|_| ())?
                            .ok_or(())?;
                        let function = (function.as_str() != "_").then_some(function);
                        let function_arity = tuple
                            .with_element(2, |value| {
                                if let Some(atom) = value.as_atom().map_err(|_| ())? {
                                    return (atom.as_str() == "_").then_some(None).ok_or(());
                                }
                                let value = value.as_small().ok_or(())?;
                                u32::try_from(value).map(Some).map_err(|_| ())
                            })
                            .map_err(|_| ())?
                            .map_err(|_| ())?;
                        Ok((module, function, function_arity))
                    })
                    .map_err(|_| ())?
                    .ok_or(())??;
                Ok(decoded)
            });
            let (module, want_func, want_arity) = match spec {
                Ok(spec) => spec,
                Err(()) => {
                    return Some(Err(self
                        .process
                        .request_error_atom_materialization("badarg")
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            };
            let install = with_selected_resident_term(terms, self.process.x_regs[1], |flag| {
                match flag.as_atom().map_err(|_| ())? {
                    Some(flag) if flag.as_str() == "true" => Ok(true),
                    Some(flag) if flag.as_str() == "false" => Ok(false),
                    _ => Err(()),
                }
            });
            let install = match install {
                Ok(install) => install,
                Err(()) => {
                    return Some(Err(self
                        .process
                        .request_error_atom_materialization("badarg")
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
            };

            let count = self.debugger_loaded_module(&module).map_or(0, |module| {
                module
                    .module()
                    .functions
                    .iter()
                    .filter(|function| {
                        want_func.as_ref().is_none_or(|wanted| {
                            module
                                .atom(function.name)
                                .is_some_and(|name| name.atom() == wanted)
                        }) && want_arity.is_none_or(|wanted| function.arity == wanted)
                    })
                    .count() as u64
            });
            let verdict = ErlDebuggerBreakpointVerdict::MatchCount {
                module,
                install,
                count,
            };
            Some(
                self.process
                    .prepare_selected_erts_debug_breakpoint_verdict(site, is_tail, owner, verdict)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            )
        }
    }
}
