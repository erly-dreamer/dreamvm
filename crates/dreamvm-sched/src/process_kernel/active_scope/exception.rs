//! Selected exception settlement and resident exception unwinding.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Settle one selected `exception_from` event without reopening its source.
    ///
    /// The call-entry mark freezes the provider generation before the traced
    /// body starts. Conversion to a process recipe and destination preparation
    /// are both prepublication work. A capacity refusal retains only the
    /// rootless generation and tracer plus the destination-neutral owned
    /// recipe. The provider generation is checked again immediately before
    /// publication; a replacement or dead tracer retires this exact event and
    /// advances the caller's monotonic mark cursor.
    pub(crate) fn settle_running_exception_from_event(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        tracee: &DreamPid,
        class: dreamvm_error::Class,
        pending: crate::task::PendingResidentExceptionFromEvent,
    ) -> RunningResidentExceptionFromSettlement {
        use crate::task::PendingResidentExceptionFromEvent;
        use dreamvm_trace::registry::SelectedTraceDestination;

        let Some(vm) = self.vm_registries else {
            let mut first: Option<crate::host_attachment::HostPanic> = Some(Box::new(
                "selected exception-from settlement lacks its explicit VM registry authority",
            ));
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pending))),
                &mut first,
            );
            return RunningResidentExceptionFromSettlement::Settled(first);
        };
        let pending = match pending {
            PendingResidentExceptionFromEvent::Completed => {
                return RunningResidentExceptionFromSettlement::Settled(None);
            }
            pending @ (PendingResidentExceptionFromEvent::CustomRecipe { .. }
            | PendingResidentExceptionFromEvent::ModuleEvent(_)
            | PendingResidentExceptionFromEvent::CallbackInFlight) => {
                return RunningResidentExceptionFromSettlement::Retry(pending);
            }
            pending => pending,
        };
        let (expected_generation, tracer, mut recipe, flags) = match pending {
            PendingResidentExceptionFromEvent::Unprepared { mark, value } => {
                // Return trace frames retain their session. OTP samples silent
                // when emitting the terminal event, independently of entry.
                if mark.purpose()
                    == dreamvm_trace::registry::SelectedCallTraceRoutePurpose::Ordinary
                    && dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm)
                        == mark.provider_generation()
                    && dreamvm_bif_erlang::trace::selected_session_process_flags(
                        vm,
                        mark.session_id(),
                        tracee,
                    )
                    .is_some_and(|flags| flags & dreamvm_trace::flags::TRACE_SILENT != 0)
                {
                    let retirement = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop((mark, value))
                    }))
                    .err();
                    return RunningResidentExceptionFromSettlement::Settled(retirement);
                }
                match dreamvm_bif_erlang::trace::prepare_selected_exception_from_event(
                    vm,
                    tracee.clone(),
                    class,
                    value,
                    mark,
                ) {
                    Ok(event) => event.into_parts(),
                    Err(source) => {
                        let retirement =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                                .err();
                        return RunningResidentExceptionFromSettlement::Settled(retirement);
                    }
                }
            }
            PendingResidentExceptionFromEvent::Prepared {
                expected_generation,
                tracer,
                recipe,
                flags,
            } => (expected_generation, tracer, recipe, flags),
            PendingResidentExceptionFromEvent::CustomRecipe { .. }
            | PendingResidentExceptionFromEvent::ModuleEvent(_)
            | PendingResidentExceptionFromEvent::CallbackInFlight
            | PendingResidentExceptionFromEvent::Completed => {
                unreachable!("custom event handled before recipe preparation")
            }
            PendingResidentExceptionFromEvent::RoutedPort(mut routed) => {
                return if routed.advance(port_table) {
                    RunningResidentExceptionFromSettlement::Settled(None)
                } else {
                    RunningResidentExceptionFromSettlement::Retry(
                        PendingResidentExceptionFromEvent::RoutedPort(routed),
                    )
                };
            }
            PendingResidentExceptionFromEvent::PortEncoding {
                expected_generation,
                event,
            } => {
                return self.settle_running_exception_port_event(
                    port_table,
                    expected_generation,
                    event,
                );
            }
        };
        if let SelectedTraceDestination::Module { module, state } = &tracer
            && module.as_str() != "erl_tracer"
        {
            return RunningResidentExceptionFromSettlement::Retry(
                PendingResidentExceptionFromEvent::CustomRecipe {
                    module: module.clone(),
                    state: state.clone(),
                    parts: recipe.into_selected_port_parts(),
                    flags,
                },
            );
        }
        let tracer =
            match selected_builtin_tracer_destination(&tracer, Some(tracee), Some(port_table)) {
                Ok(Some(tracer)) => tracer,
                Ok(None) => {
                    let retirement =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(recipe)))
                            .err();
                    return RunningResidentExceptionFromSettlement::Settled(retirement);
                }
                Err(()) => {
                    return RunningResidentExceptionFromSettlement::Settled(Some(Box::new(
                        "selected exception_from tracer module is unsupported",
                    )));
                }
            };
        let tracer = match tracer {
            SelectedTraceDestination::Process(tracer) => tracer,
            SelectedTraceDestination::Port(port) => {
                return self.settle_running_exception_port_event(
                    port_table,
                    expected_generation,
                    crate::task::PendingSelectedPortTrace::new(
                        port,
                        recipe.into_selected_port_parts(),
                    ),
                );
            }
            SelectedTraceDestination::Module { .. } => unreachable!("built-in tracer resolved"),
        };
        let route = match self.context.state.prepare_resident_delivery_route(&tracer) {
            Ok(Some(route)) => route,
            Ok(None) => {
                let retirement =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(recipe))).err();
                return RunningResidentExceptionFromSettlement::Settled(retirement);
            }
            Err(()) => {
                return RunningResidentExceptionFromSettlement::Retry(
                    PendingResidentExceptionFromEvent::Prepared {
                        expected_generation,
                        tracer: SelectedTraceDestination::Process(tracer),
                        recipe,
                        flags,
                    },
                );
            }
        };
        recipe.select_timestamp(dreamvm_trace::message::snapshot_timestamp(
            dreamvm_trace::flags::ts_type(flags),
        ));
        let delivery = match route.prepare_call_trace(recipe) {
            Ok(delivery) => delivery,
            Err(failure) => {
                return RunningResidentExceptionFromSettlement::Retry(
                    PendingResidentExceptionFromEvent::Prepared {
                        expected_generation,
                        tracer: SelectedTraceDestination::Process(tracer),
                        recipe: failure.into_recipe(),
                        flags,
                    },
                );
            }
        };
        if expected_generation.is_some_and(|generation| {
            dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm) != generation
        }) {
            let retirement =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(delivery))).err();
            return RunningResidentExceptionFromSettlement::Settled(retirement);
        }
        RunningResidentExceptionFromSettlement::Settled(
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut self.context, delivery)
                .err(),
        )
    }

    fn settle_running_exception_port_event(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        expected_generation: Option<u64>,
        mut event: crate::task::PendingSelectedPortTrace,
    ) -> RunningResidentExceptionFromSettlement {
        use crate::task::{PendingResidentExceptionFromEvent, SelectedPortTraceAdvance};

        let vm = self
            .vm_registries
            .expect("one selected trace has VM authority");
        if expected_generation.is_some_and(|generation| {
            dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm) != generation
        }) {
            return RunningResidentExceptionFromSettlement::Settled(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event))).err(),
            );
        }
        match event.advance(4_096) {
            SelectedPortTraceAdvance::Pending { .. } => {
                return RunningResidentExceptionFromSettlement::Retry(
                    PendingResidentExceptionFromEvent::PortEncoding {
                        expected_generation,
                        event,
                    },
                );
            }
            SelectedPortTraceAdvance::Ready { .. } => {}
            SelectedPortTraceAdvance::Fatal { error, .. } => {
                return RunningResidentExceptionFromSettlement::Settled(Some(Box::new(error)));
            }
        }
        if port_table
            .selected_port_home(&event.port)
            .ok()
            .flatten()
            .is_some_and(|home| home != port_table.original_home())
        {
            return match prepare_routed_port_trace(port_table, self.host_op_router, event) {
                Ok(mut routed) => {
                    if routed.advance(port_table) {
                        RunningResidentExceptionFromSettlement::Settled(None)
                    } else {
                        RunningResidentExceptionFromSettlement::Retry(
                            PendingResidentExceptionFromEvent::RoutedPort(routed),
                        )
                    }
                }
                Err(event) => RunningResidentExceptionFromSettlement::Retry(
                    PendingResidentExceptionFromEvent::PortEncoding {
                        expected_generation,
                        event,
                    },
                ),
            };
        }
        let bytes = event
            .ready
            .take()
            .expect("one ready IP trace retains its ETF frame");
        let mut prepared = match prepare_single_selected_trace_port(port_table, &event.port, bytes)
        {
            Ok(prepared) => prepared,
            Err((dreamvm_port::SelectedTracePortBatchError::Storage, bytes)) => {
                event.ready = Some(bytes);
                return RunningResidentExceptionFromSettlement::Retry(
                    PendingResidentExceptionFromEvent::PortEncoding {
                        expected_generation,
                        event,
                    },
                );
            }
            Err((_error, bytes)) => {
                drop(bytes);
                return RunningResidentExceptionFromSettlement::Settled(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event))).err(),
                );
            }
        };
        if expected_generation.is_some_and(|generation| {
            dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm) != generation
        }) {
            drop(prepared);
            return RunningResidentExceptionFromSettlement::Settled(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event))).err(),
            );
        }
        let clock = complete_unpublished_call_port_clock(&mut event.parts);
        let delivered = match clock {
            Some((original_length, suffix, length)) => {
                match prepared.complete_next_trace_suffix(original_length, &suffix[..length]) {
                    Ok(()) => prepared
                        .commit_next(port_table)
                        .expect("one exception Port route owns one admitted ETF frame"),
                    Err(outcome) => {
                        if let Err(incident) = outcome.retire() {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        false
                    }
                }
            }
            None => prepared
                .commit_next(port_table)
                .expect("one exception Port route owns one admitted ETF frame"),
        };
        RunningResidentExceptionFromSettlement::Settled(if delivered {
            event.finish_after_port_commit().err()
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event))).err()
        })
    }

    /// Advance at most one event from an ordered selected exception sequence.
    ///
    /// A capacity refusal restores the exact current event. A committed, dead,
    /// or generation-stale event advances the sequence once. Publication
    /// incidents are retained chronologically for the later owner terminal;
    /// they do not replay an already durable trace event.
    pub(crate) fn settle_running_exception_from_sequence(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        mut pending: crate::task::PendingResidentExceptionFromSequence,
    ) -> RunningResidentExceptionFromSequenceSettlement {
        let Some(event) = pending.take_event() else {
            return RunningResidentExceptionFromSequenceSettlement::Complete(pending.finish());
        };
        match self.settle_running_exception_from_event(
            port_table,
            pending.tracee(),
            pending.class(),
            event,
        ) {
            RunningResidentExceptionFromSettlement::Settled(incident) => {
                if let Some(incident) = incident {
                    pending.retain_incident(incident);
                }
                match pending.take_event() {
                    Some(next) => {
                        pending.restore_event(next);
                        RunningResidentExceptionFromSequenceSettlement::Retry(pending)
                    }
                    None => {
                        RunningResidentExceptionFromSequenceSettlement::Complete(pending.finish())
                    }
                }
            }
            RunningResidentExceptionFromSettlement::Retry(event) => {
                pending.restore_event(event);
                RunningResidentExceptionFromSequenceSettlement::Retry(pending)
            }
        }
    }

    /// Build the existing rich selected exception using its exact callee and pins.
    #[allow(
        clippy::too_many_arguments,
        reason = "callee, original X prefix and exception metadata are independent qualifications"
    )]
    pub(crate) fn build_running_selected_exception(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        spec: dreamvm_bif_traits::ExceptionSpec,
        value: Option<dreamvm_term::RegionSetPinnedTerm>,
        mut selected: Vec<dreamvm_term::RegionSetPinnedTerm>,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: usize,
        is_rustler: bool,
        nif_start_intercept: bool,
    ) -> Result<(dreamvm_error::ResidentException, bool), dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_error::{RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentExceptionInstallMetadata};
        use dreamvm_interp::ResidentStatelessBifFailure;
        use dreamvm_term::PreparedTermBuildPlan;
        let is_cookie_distribution_error = matches!(
            spec,
            dreamvm_bif_traits::ExceptionSpec::CookieDistributionNotStarted
        );
        if is_cookie_distribution_error
            && (module.as_str() != "erlang"
                || function.as_str() != "set_cookie"
                || !matches!(arity, 1 | 2)
                || value.is_some())
        {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        let error_info_module =
            dreamvm_interp::bif_format_module(module.as_str()).unwrap_or("erl_erts_errors");
        let is_exit = matches!(spec, dreamvm_bif_traits::ExceptionSpec::ExitBadarg);
        let is_nif_error = matches!(spec, dreamvm_bif_traits::ExceptionSpec::NifError);
        if is_nif_error
            && (module.as_str() != "erlang"
                || function.as_str() != "nif_error"
                || !matches!(arity, 1 | 2))
        {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        let is_crypto_nif = matches!(
            spec,
            dreamvm_bif_traits::ExceptionSpec::CryptoNifError { .. }
        );
        let is_socket_invalid = matches!(
            spec,
            dreamvm_bif_traits::ExceptionSpec::SocketInvalidState
                | dreamvm_bif_traits::ExceptionSpec::SocketInvalidHow
                | dreamvm_bif_traits::ExceptionSpec::SocketInvalidData
        );
        let reason = match spec {
            dreamvm_bif_traits::ExceptionSpec::Badarg => ("badarg", 3, false),
            dreamvm_bif_traits::ExceptionSpec::BadOption => ("badarg", 3, true),
            dreamvm_bif_traits::ExceptionSpec::BadType => ("badarg", 3, true),
            dreamvm_bif_traits::ExceptionSpec::TimerTime => ("badarg", 3, true),
            dreamvm_bif_traits::ExceptionSpec::RegisterCause(_) => ("badarg", 3, true),
            dreamvm_bif_traits::ExceptionSpec::Session => ("badarg", 3, true),
            dreamvm_bif_traits::ExceptionSpec::Badarith => ("badarith", 4, false),
            dreamvm_bif_traits::ExceptionSpec::FunctionClause => ("function_clause", 6, false),
            dreamvm_bif_traits::ExceptionSpec::SystemLimit => ("system_limit", 15, false),
            dreamvm_bif_traits::ExceptionSpec::NoRuntime => ("no_runtime", 0, false),
            dreamvm_bif_traits::ExceptionSpec::ErrorName(name) => (name, 0, false),
            dreamvm_bif_traits::ExceptionSpec::CookieDistributionNotStarted => {
                ("distribution_not_started", 0, false)
            }
            dreamvm_bif_traits::ExceptionSpec::NifError => ("undefined", 0, false),
            dreamvm_bif_traits::ExceptionSpec::SocketInvalidState => ("invalid", 0, false),
            dreamvm_bif_traits::ExceptionSpec::SocketInvalidHow
            | dreamvm_bif_traits::ExceptionSpec::SocketInvalidData => ("invalid", 0, false),
            dreamvm_bif_traits::ExceptionSpec::CryptoNifError { kind, .. } => (kind, 0, false),
            dreamvm_bif_traits::ExceptionSpec::ExitBadarg => ("badarg", 0, false),
            dreamvm_bif_traits::ExceptionSpec::RustPanic => ("rust_panic", 0, false),
            dreamvm_bif_traits::ExceptionSpec::Badmap => ("badmap", 18, false),
            dreamvm_bif_traits::ExceptionSpec::Badrecord => ("badrecord", 20, false),
            dreamvm_bif_traits::ExceptionSpec::Badfield => ("badfield", 21, false),
            dreamvm_bif_traits::ExceptionSpec::PgNotLocal => ("nolocal", 3, false),
        };
        let case_role = value.map(|pin| {
            let role = selected.len();
            selected.push(pin);
            role
        });
        let plan = PreparedTermBuildPlan::build(selected.len(), move |builder, roots| {
            let mut args = builder.nil()?;
            if !is_cookie_distribution_error {
                for ordinal in (0..arity).rev() {
                    let argument = selected_existing_build_root(builder, roots, ordinal)?;
                    args = builder.cons(argument, args)?;
                }
            }
            let tag = builder.atom(erly_symbols::Atom::known(reason.0))?;
            let built_reason = if is_nif_error {
                selected_existing_build_root(builder, roots, 0)?
            } else if let dreamvm_bif_traits::ExceptionSpec::CryptoNifError {
                file,
                line,
                argument,
                message,
                ..
            } = spec
            {
                let c_file_name = selected_static_charlist(builder, file)?;
                let c_file_line = builder.small(line)?;
                let c_argument = builder.small(argument)?;
                let details = builder.ordered_atom_map(&[
                    (erly_symbols::Atom::known("c_file_line_num"), c_file_line),
                    (erly_symbols::Atom::known("c_file_name"), c_file_name),
                    (erly_symbols::Atom::known("c_function_arg_num"), c_argument),
                ])?;
                let message = selected_static_charlist(builder, message)?;
                builder.tuple(&[tag, details, message])?
            } else if matches!(
                spec,
                dreamvm_bif_traits::ExceptionSpec::SocketInvalidHow
                    | dreamvm_bif_traits::ExceptionSpec::SocketInvalidData
            ) {
                let role = case_role.expect("invalid socket value terminal pins its lexical value");
                let field = if spec == dreamvm_bif_traits::ExceptionSpec::SocketInvalidHow {
                    "how"
                } else {
                    "data"
                };
                let field = builder.atom(erly_symbols::Atom::known(field))?;
                let value = selected_existing_build_root(builder, roots, role)?;
                let detail = builder.tuple(&[field, value])?;
                builder.tuple(&[tag, detail])?
            } else if is_socket_invalid {
                let state = builder.atom(erly_symbols::Atom::known("state"))?;
                builder.tuple(&[tag, state])?
            } else if spec == dreamvm_bif_traits::ExceptionSpec::Badfield {
                let (mod_atom_name, name_atom_name) =
                    dreamvm_bif_traits::take_pending_badfield_record()
                        .unwrap_or_else(|| (module.clone(), function.clone()));
                let role = case_role.expect("badfield pins offending field");
                let mod_atom = builder.atom(mod_atom_name)?;
                let name_atom = builder.atom(name_atom_name)?;
                let target = builder.tuple(&[mod_atom, name_atom])?;
                let value = selected_existing_build_root(builder, roots, role)?;
                let detail = builder.tuple(&[target, value])?;
                builder.tuple(&[tag, detail])?
            } else {
                match case_role {
                    Some(role) => {
                        let value = selected_existing_build_root(builder, roots, role)?;
                        builder.tuple(&[tag, value])?
                    }
                    None => tag,
                }
            };
            let module = builder.atom(module.clone())?;
            let function = builder.atom(function.clone())?;
            let roles = if is_cookie_distribution_error {
                // The raising frame is auth:set_cookie/N, as in pinned OTP:
                // {auth, set_cookie, N, [{file,"auth.erl"},{line,L}]}.
                let auth = builder.atom(erly_symbols::Atom::known("auth"))?;
                let file_key = builder.atom(erly_symbols::Atom::known("file"))?;
                let file = selected_static_charlist(builder, "auth.erl")?;
                let file_row = builder.tuple(&[file_key, file])?;
                let line_key = builder.atom(erly_symbols::Atom::known("line"))?;
                let line = builder.small(if arity == 1 { 174 } else { 187 })?;
                let line_row = builder.tuple(&[line_key, line])?;
                let nil = builder.nil()?;
                let with_line = builder.cons(line_row, nil)?;
                let location = builder.cons(file_row, with_line)?;
                let arity = builder.small(arity as i64)?;
                let frame = builder.tuple(&[auth, function, arity, location])?;
                builder.tuple(&[built_reason, frame])?
            } else if is_exit || is_crypto_nif || is_socket_invalid || is_rustler {
                builder.tuple(&[built_reason, module, function, args])?
            } else {
                let error_module = builder.atom(erly_symbols::Atom::known(error_info_module))?;
                let error_info = if reason.2 {
                    let cause = builder.atom(erly_symbols::Atom::known(
                        if let dreamvm_bif_traits::ExceptionSpec::RegisterCause(cause) = spec {
                            cause.atom_name()
                        } else if matches!(spec, dreamvm_bif_traits::ExceptionSpec::Session) {
                            "session"
                        } else if matches!(spec, dreamvm_bif_traits::ExceptionSpec::BadType) {
                            "badtype"
                        } else if matches!(spec, dreamvm_bif_traits::ExceptionSpec::TimerTime) {
                            "time"
                        } else {
                            "badopt"
                        },
                    ))?;
                    builder.ordered_atom_map(&[
                        (erly_symbols::Atom::known("cause"), cause),
                        (erly_symbols::Atom::known("module"), error_module),
                    ])?
                } else {
                    let key = builder.atom(erly_symbols::Atom::known("module"))?;
                    builder.singleton_map(key, error_module)?
                };
                builder.tuple(&[built_reason, module, function, args, error_info])?
            };
            builder.select_result(roles)
        })
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let RunningResidentStatelessBuild {
            built,
            retirement_incident,
        } = self.build_running_resident_stateless_term(task, heap_scope, plan, selected)?;
        let owner_nil = heap_scope.nil();
        let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
        let mut roles = [owner_nil; 5];
        let role_count = if is_cookie_distribution_error {
            2
        } else if is_exit || is_crypto_nif || is_socket_invalid || is_rustler {
            4
        } else {
            5
        };
        let _literal_area_admissions =
            match heap_scope.unpack_built_tuple_into_slice(built, &mut roles[..role_count]) {
                Ok(admissions) => admissions,
                Err(_) => {
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "direct-process-bif",
                    );
                    return Err(ResidentStatelessBifFailure::TerminalInstall);
                }
            };
        installed[..role_count].copy_from_slice(&roles[..role_count]);
        let metadata = if is_exit {
            ResidentExceptionInstallMetadata::bif_exit_with_synthetic_frame()
        } else if is_cookie_distribution_error {
            ResidentExceptionInstallMetadata::cookie_distribution_not_started()
        } else if is_rustler {
            ResidentExceptionInstallMetadata::private_nif_error(reason.1, nif_start_intercept)
        } else if is_crypto_nif {
            ResidentExceptionInstallMetadata::crypto_private_nif_error(false)
        } else if is_nif_error {
            ResidentExceptionInstallMetadata::nif_error_with_synthetic_frame(arity == 2)
        } else {
            ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(reason.1)
        };
        Ok((
            metadata.finish_installed(installed, owner_nil),
            retirement_incident,
        ))
    }

    /// Install one complete resident exception in a single heap transaction.
    ///
    /// The request names an exact X-register prefix in the immutable running
    /// root plan. Preparation validates that prefix against the complete root
    /// inventory, the term build commits once, and fixed stack scratch
    /// partitions the private result tuple into semantic exception roles. No
    /// partially projected role becomes visible to the interpreter.
    pub(crate) fn install_running_resident_exception_materialization(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ResidentExceptionMaterializationRequest,
    ) -> RunningResidentExceptionMaterialization {
        use dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY;
        use dreamvm_gc::{
            ProcessRegionModuleLiteralTermBuildPreparationFailure as LiteralPreparationFailure,
            ProcessRegionTermBuildPreparationFailure as PreparationFailure,
        };
        use dreamvm_interp::ResidentExceptionMaterializationFailure;
        use dreamvm_term::{
            ModuleLiteralTermBuildPreparationRejection,
            ModuleLiteralValueBatchPreparationRejection, RegionSetFragmentInstallRejection,
            RegionSetTermBuildRejection, TermBuildPlanPreparationRejection,
        };

        enum AttemptFailure {
            Retry(ResidentExceptionMaterializationFailure),
            Fatal(ResidentExceptionMaterializationFailure),
        }

        let retains_get_map_elements = request.retains_get_map_elements();
        let retains_writable = request.retains_writable_construction();
        let retains_map_update = request.retains_map_update();
        let retries_writable_initialization = request.retries_writable_initialization();
        let (request, root_selection, plan, metadata) = request.into_term_build_parts();
        let atom_table = self.context.state.arc_atom_table();
        let transaction = (|| {
            task.interp
                .prepare_resident_exception_materialization(&request)
                .map_err(AttemptFailure::Fatal)?;
            if metadata.term_count() > RESIDENT_EXCEPTION_TERM_CAPACITY {
                return Err(AttemptFailure::Fatal(
                    ResidentExceptionMaterializationFailure::RoleProjection,
                ));
            }
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let active_y_top = task.interp.initialized_y_root_extent();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let built = self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let map_query_root_map = if root_selection
                        .map_query_bif_resident_roles()
                        .is_some()
                    {
                        Some(
                            root_plan
                                .resident_exception_term_build_root_map(&root_selection, active_y_top)
                                .map_err(|failure| match failure {
                                    crate::root_inventory::ResidentExceptionTermBuildRootMapRejection::Allocation => {
                                        AttemptFailure::Retry(
                                            ResidentExceptionMaterializationFailure::RootInventory,
                                        )
                                    }
                                    _ => AttemptFailure::Fatal(
                                        ResidentExceptionMaterializationFailure::RootInventory,
                                    ),
                                })?,
                        )
                    } else {
                        None
                    };
                    let literals = root_selection
                        .prepare_activated_literal_batch(term_lease)
                        .map_err(|rejection| match rejection {
                            ModuleLiteralValueBatchPreparationRejection::Storage => {
                                AttemptFailure::Retry(
                                    ResidentExceptionMaterializationFailure::HeapInstall,
                                )
                            }
                            _ => AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::HeapInstall,
                            ),
                        })?;
                    let mut retained_zero_roots = None;
                    let built = if let Some(literals) = literals {
                        let prepared = if let Some(root_map) = map_query_root_map {
                            heap_scope.prepare_same_vm_native_record_term_build(
                                term_lease,
                                literals,
                                plan,
                                root_map,
                                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let (roots, zero_roots) =
                                        inventory.into_process_region_install_parts();
                                    retained_zero_roots = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        roots,
                                    )
                                },
                            )
                        } else {
                            heap_scope.prepare_same_vm_module_literal_term_build(
                                term_lease,
                                literals,
                                plan,
                                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let (roots, zero_roots) =
                                        inventory.into_process_region_install_parts();
                                    retained_zero_roots = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        roots,
                                    )
                                },
                            )
                        };
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(LiteralPreparationFailure::Inventory(_)) => {
                                return Err(AttemptFailure::Fatal(
                                    ResidentExceptionMaterializationFailure::RootInventory,
                                ));
                            }
                            Err(LiteralPreparationFailure::Build(
                                ModuleLiteralTermBuildPreparationRejection::Plan(
                                    TermBuildPlanPreparationRejection::Allocation,
                                )
                                | ModuleLiteralTermBuildPreparationRejection::Literal(
                                    ModuleLiteralValueBatchPreparationRejection::Storage,
                                ),
                            ))
                            | Err(LiteralPreparationFailure::RootScratchAllocationFailure) => {
                                return Err(AttemptFailure::Retry(
                                    ResidentExceptionMaterializationFailure::HeapInstall,
                                ));
                            }
                            Err(LiteralPreparationFailure::Build(_)) => {
                                return Err(AttemptFailure::Fatal(
                                    ResidentExceptionMaterializationFailure::BuildPlan,
                                ));
                            }
                            Err(LiteralPreparationFailure::TermDomain(_)) => {
                                return Err(AttemptFailure::Fatal(
                                    ResidentExceptionMaterializationFailure::HeapInstall,
                                ));
                            }
                        };
                        let commit = prepared.install().map_err(|failure| {
                            if !failure.retirement_incident
                                && matches!(
                                    failure.rejection,
                                    RegionSetFragmentInstallRejection::AllocationFailure
                                )
                            {
                                AttemptFailure::Retry(
                                    ResidentExceptionMaterializationFailure::HeapInstall,
                                )
                            } else {
                                AttemptFailure::Fatal(
                                    ResidentExceptionMaterializationFailure::HeapInstall,
                                )
                            }
                        })?;
                        let (built, _report, _objects, _words, retirement_incident) =
                            commit.into_parts();
                        if retirement_incident {
                            return Err(AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::HeapInstall,
                            ));
                        }
                        built
                    } else {
                        let root_map = root_plan
                            .resident_exception_term_build_root_map(&root_selection, active_y_top)
                            .map_err(|failure| match failure {
                                crate::root_inventory::ResidentExceptionTermBuildRootMapRejection::Allocation => {
                                    AttemptFailure::Retry(
                                        ResidentExceptionMaterializationFailure::RootInventory,
                                    )
                                }
                                _ => AttemptFailure::Fatal(
                                    ResidentExceptionMaterializationFailure::RootInventory,
                                ),
                            })?;
                        let prepared = heap_scope.prepare_term_build(
                            term_lease,
                            plan,
                            root_map,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(PreparationFailure::Inventory(_)) => {
                                return Err(AttemptFailure::Fatal(
                                    ResidentExceptionMaterializationFailure::RootInventory,
                                ));
                            }
                            Err(PreparationFailure::Plan(
                                TermBuildPlanPreparationRejection::Allocation,
                            ))
                            | Err(PreparationFailure::RootScratchAllocationFailure) => {
                                return Err(AttemptFailure::Retry(
                                    ResidentExceptionMaterializationFailure::HeapInstall,
                                ));
                            }
                            Err(PreparationFailure::Plan(_)) => {
                                return Err(AttemptFailure::Fatal(
                                    ResidentExceptionMaterializationFailure::BuildPlan,
                                ));
                            }
                            Err(PreparationFailure::TermDomain(_) | PreparationFailure::Pins(_)) => {
                                return Err(AttemptFailure::Fatal(
                                    ResidentExceptionMaterializationFailure::HeapInstall,
                                ));
                            }
                        };
                        let commit = prepared.build().map_err(|failure| match failure {
                            RegionSetTermBuildRejection::Allocation => AttemptFailure::Retry(
                                ResidentExceptionMaterializationFailure::HeapInstall,
                            ),
                            _ => AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::HeapInstall,
                            ),
                        })?;
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        if retirement_incident {
                            return Err(AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::HeapInstall,
                            ));
                        }
                        built
                    };
                    let retained_zero_roots = retained_zero_roots
                        .expect("a prepared resident-exception transaction admitted its inventory");
                    drop(retained_zero_roots);
                    Ok::<_, AttemptFailure>(built)
                },
            )
            .map_err(|_| {
                AttemptFailure::Fatal(ResidentExceptionMaterializationFailure::RootInventory)
            })??;
            let owner_nil = heap_scope.nil();
            let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
            let literal_area_admissions = match metadata.term_count() {
                1 => {
                    let mut roles = [owner_nil; 1];
                    let literal_area_admissions = heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| {
                            AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::RoleProjection,
                            )
                        })?;
                    installed[..1].copy_from_slice(&roles);
                    literal_area_admissions
                }
                2 => {
                    let mut roles = [owner_nil; 2];
                    let literal_area_admissions = heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| {
                            AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::RoleProjection,
                            )
                        })?;
                    installed[..2].copy_from_slice(&roles);
                    literal_area_admissions
                }
                3 => {
                    let mut roles = [owner_nil; 3];
                    let literal_area_admissions = heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| {
                            AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::RoleProjection,
                            )
                        })?;
                    installed[..3].copy_from_slice(&roles);
                    literal_area_admissions
                }
                4 => {
                    let mut roles = [owner_nil; 4];
                    let literal_area_admissions = heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| {
                            AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::RoleProjection,
                            )
                        })?;
                    installed[..4].copy_from_slice(&roles);
                    literal_area_admissions
                }
                5 => {
                    let mut roles = [owner_nil; 5];
                    let literal_area_admissions = heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| {
                            AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::RoleProjection,
                            )
                        })?;
                    installed[..5].copy_from_slice(&roles);
                    literal_area_admissions
                }
                6 => {
                    let mut roles = [owner_nil; 6];
                    let literal_area_admissions = heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| {
                            AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::RoleProjection,
                            )
                        })?;
                    installed[..6].copy_from_slice(&roles);
                    literal_area_admissions
                }
                7 => {
                    let mut roles = [owner_nil; 7];
                    let literal_area_admissions = heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| {
                            AttemptFailure::Fatal(
                                ResidentExceptionMaterializationFailure::RoleProjection,
                            )
                        })?;
                    installed[..7].copy_from_slice(&roles);
                    literal_area_admissions
                }
                RESIDENT_EXCEPTION_TERM_CAPACITY => heap_scope
                    .unpack_built_tuple_into(built, &mut installed)
                    .map_err(|_| {
                        AttemptFailure::Fatal(
                            ResidentExceptionMaterializationFailure::RoleProjection,
                        )
                    })?,
                _ => {
                    return Err(AttemptFailure::Fatal(
                        ResidentExceptionMaterializationFailure::RoleProjection,
                    ));
                }
            };
            let exception = metadata.finish_installed(installed, owner_nil);
            Ok::<_, AttemptFailure>((exception, literal_area_admissions))
        })();

        match transaction {
            Ok((exception, literal_area_admissions)) => {
                let result = task
                    .interp
                    .finish_resident_exception_materialization(request, exception);
                drop(literal_area_admissions);
                match result {
                    Ok(()) => RunningResidentExceptionMaterialization::Installed,
                    Err(failure) => RunningResidentExceptionMaterialization::Fatal(failure),
                }
            }
            Err(AttemptFailure::Retry(_failure)) if retains_get_map_elements => match task
                .interp
                .retry_get_map_elements_exception_materialization(request)
            {
                Ok(()) => RunningResidentExceptionMaterialization::Retry,
                Err(retry_failure) => RunningResidentExceptionMaterialization::Fatal(retry_failure),
            },
            Err(AttemptFailure::Retry(_failure)) if retains_writable => match task
                .interp
                .retry_writable_exception_materialization(request)
            {
                Ok(()) => RunningResidentExceptionMaterialization::Retry,
                Err(retry_failure) => RunningResidentExceptionMaterialization::Fatal(retry_failure),
            },
            Err(AttemptFailure::Retry(_failure)) if retains_map_update => match task
                .interp
                .retry_map_update_exception_materialization(request)
            {
                Ok(()) => RunningResidentExceptionMaterialization::Retry,
                Err(retry_failure) => RunningResidentExceptionMaterialization::Fatal(retry_failure),
            },
            Err(AttemptFailure::Retry(_failure)) if retries_writable_initialization => {
                match task
                    .interp
                    .retry_writable_initialization_exception_materialization(request)
                {
                    Ok(()) => RunningResidentExceptionMaterialization::Retry,
                    Err(retry_failure) => {
                        RunningResidentExceptionMaterialization::Fatal(retry_failure)
                    }
                }
            }
            Err(AttemptFailure::Retry(failure) | AttemptFailure::Fatal(failure)) => {
                let failure = task
                    .interp
                    .abort_resident_exception_materialization(request)
                    .err()
                    .unwrap_or(failure);
                RunningResidentExceptionMaterialization::Fatal(failure)
            }
        }
    }

    /// Build and publish the complete caught-exception register cohort.
    ///
    /// The installed exception remains part of the exact running inventory
    /// until the stacktrace and class outputs commit. Only then does the
    /// interpreter consume the holder, unwind scalar stacks, and publish X0
    /// through X3 in one infallible terminal.
    pub(crate) fn install_running_resident_exception_unwind(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ResidentExceptionUnwindRequest,
    ) -> Result<
        dreamvm_interp::ResidentExceptionUnwindDisposition,
        dreamvm_interp::ResidentExceptionUnwindFailure,
    > {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentExceptionUnwindFailure;

        let (request, exception_root_count, plan) = request.into_term_build_parts();
        let atom_table = self.context.state.arc_atom_table();
        let mut detach_retirement = None;
        let transaction = (|| {
            task.interp.prepare_resident_exception_unwind(&request)?;
            if task.interp.resident_exception_root_count() != exception_root_count {
                return Err(ResidentExceptionUnwindFailure::StaleRequest);
            }
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let root_map = root_plan
                .exception_term_build_root_map()
                .map_err(|_| ResidentExceptionUnwindFailure::RootInventory)?;
            self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = heap_scope.prepare_term_build(
                        term_lease,
                        plan,
                        root_map,
                        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    );
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err(PreparationFailure::Inventory(_)) => {
                            return Err(ResidentExceptionUnwindFailure::RootInventory);
                        }
                        Err(PreparationFailure::Plan(_)) => {
                            return Err(ResidentExceptionUnwindFailure::BuildPlan);
                        }
                        Err(
                            PreparationFailure::TermDomain(_)
                            | PreparationFailure::Pins(_)
                            | PreparationFailure::RootScratchAllocationFailure,
                        ) => return Err(ResidentExceptionUnwindFailure::HeapInstall),
                    };
                    let retained_zero_roots = retained_zero_roots
                        .expect("a prepared exception-unwind transaction admitted its inventory");
                    let commit = prepared
                        .build()
                        .map_err(|_| ResidentExceptionUnwindFailure::HeapInstall)?;
                    let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                    let owner_nil = heap_scope.nil();
                    let mut outputs = [owner_nil; 4];
                    let _literal_area_admissions = heap_scope
                        .unpack_built_tuple_into(built, &mut outputs)
                        .map_err(|_| ResidentExceptionUnwindFailure::ResultProjection)?;
                    let non_value = heap_scope.non_value();
                    let terminal_terms = if request.is_uncaught() {
                        Some(
                            heap_scope
                                .detach_owned_term_cohort(
                                    term_lease,
                                    &[outputs[0], outputs[1], outputs[3]],
                                    &mut detach_retirement,
                                )
                                .result
                                .map_err(|_| ResidentExceptionUnwindFailure::TerminalDetach)?,
                        )
                    } else {
                        None
                    };
                    let caught_exception_value =
                        if !request.is_uncaught() && request.has_exception_from_marks() {
                            Some(
                                heap_scope
                                    .detach_owned_term(
                                        term_lease,
                                        outputs[0],
                                        &mut detach_retirement,
                                    )
                                    .result
                                    .map_err(|_| ResidentExceptionUnwindFailure::TerminalDetach)?,
                            )
                        } else {
                            None
                        };
                    drop(retained_zero_roots);
                    Ok::<_, ResidentExceptionUnwindFailure>((
                        outputs,
                        non_value,
                        terminal_terms,
                        caught_exception_value,
                    ))
                },
            )
            .map_err(|_| ResidentExceptionUnwindFailure::RootInventory)?
        })();

        if let Some(cancellation) = detach_retirement {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                    cancellation,
                ),
            );
        }
        match transaction {
            Ok((outputs, non_value, terminal_terms, caught_exception_value)) => {
                let disposition = task.interp.finish_resident_exception_unwind(
                    request,
                    outputs,
                    non_value,
                    terminal_terms,
                    caught_exception_value,
                    heap_scope.committed_allocation_words(),
                )?;
                task.finish_lexical_semantic_instruction();
                Ok(disposition)
            }
            Err(failure) => match task.interp.abort_resident_exception_unwind(request) {
                Ok(()) => Err(failure),
                Err(abort_failure) => Err(abort_failure),
            },
        }
    }

    /// Publish the defined exception after a resident transaction fails.
    ///
    /// The owner-minted `system_limit` immediate is preferred. If atom-table
    /// admission or execution-word packing fails, owner-minted nil provides an
    /// allocation-free emergency reason. Publication retires every private
    /// request holder and replaces an exception whose unwind failed, so the
    /// interpreter can re-enter ordinary catch or uncaught routing without a
    /// stuck same-IP request.
    pub(crate) fn install_running_resident_transaction_failure(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) {
        let owner_nil = heap_scope.nil();
        let system_limit = self
            .context
            .state
            .atom_table()
            .intern("system_limit")
            .ok()
            .and_then(|atom| heap_scope.atom(&atom).ok());
        let exception = match system_limit {
            Some(value) => dreamvm_error::ResidentExceptionInstallMetadata::resume_system_limit()
                .finish_owner_minted_value(value, owner_nil),
            None => dreamvm_error::ResidentExceptionInstallMetadata::resume_emergency_nil()
                .finish_owner_minted_value(owner_nil, owner_nil),
        };
        task.interp.finish_resident_transaction_failure(exception);
        task.finish_lexical_semantic_instruction();
    }
}
