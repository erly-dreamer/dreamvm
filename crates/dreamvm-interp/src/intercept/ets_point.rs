//! The selected ETS point-operation intercept.

use crate::*;

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    /// Drive the selected ordinary ETS point seam up to its stopped action.
    pub(crate) fn try_intercept_selected_ets_point(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let static_module = match module_name {
            "erts_internal" => "erts_internal",
            "ets" => "ets",
            _ => return None,
        };
        // OTP's shared continuation consumer accepts the terminal atom without
        // table lookup or match-program validation (erl_db.c:ets_select1).
        // Returning the original qualified operand requires no graph owner.
        // An admitted call must consume its exact terminal first: X0 may
        // already hold its published end marker during same-IP replay.
        if static_module == "ets"
            && self.process.resident_ets.is_none()
            && arity == 1
            && matches!(
                func_name,
                "select" | "select_reverse" | "match" | "match_object"
            )
        {
            let terms = self
                .proc_ctx
                .as_deref()
                .and_then(|context| context.term_context)?;
            let terminal = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.atom_name_is("$end_of_table").map_err(|_| ())
            });
            if matches!(terminal, Ok(true)) {
                return Some(self.advance_after_intercept(is_tail));
            }
        }
        // A paid original call whose slot is exhausted stops before more table
        // work, whether the call is fresh or a settlement already under way:
        // the settlement keeps its state and continues from the next slot's
        // fresh budget. Without this stop an exhausted budget never ends the
        // slot, because an external call is no longer a top-of-instruction
        // yield point.
        if self.process.gates.paid_call_source().is_some() && self.call_prebody_stop_due() {
            return Some(Ok(DispatchStep::Yield {
                resume_ip: self.process.ip,
            }));
        }
        let (operation, static_function) = if static_module == "erts_internal" {
            dispatch::runtime_erts_internal::selected_ets_operation(func_name, arity)?
        } else {
            selected_public_ets_operation(func_name, arity)?
        };
        let Some(registry) = self
            .proc_ctx
            .as_deref()
            .and_then(|context| context.resident_ets_registry)
        else {
            return Some(Err(InterpError::EtsSettlementFailed(
                ResidentEtsFailure::StaleRequest,
            )));
        };
        if self.process.resident_ets.is_none()
            && static_module == "ets"
            && matches!(
                (operation, arity),
                (
                    ResidentEtsOperation::Lookup | ResidentEtsOperation::Member,
                    2
                ) | (ResidentEtsOperation::LookupElement, 3)
                    | (ResidentEtsOperation::LookupElementDefault, 4)
            )
            && let Some(step) = self.try_inline_ets_point_read(operation, registry, is_tail)
        {
            return Some(step);
        }
        let owner = self.cur_module.owner().dispatch_borrow();
        if self.process.resident_ets.is_none() {
            if let Err(failure) = self.process.begin_ets_settlement(
                owner.shared_dispatch_borrow(),
                operation,
                arity,
                Arc::clone(registry),
            ) {
                return Some(Err(
                    if matches!(failure, ResidentEtsFailure::RequestExhausted) {
                        self.process
                            .request_system_limit_materialization()
                            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)
                    } else if matches!(failure, ResidentEtsFailure::Allocation) {
                        InterpError::SelectedTraceSemanticService {
                            resume_ip: self.process.ip,
                            allocation_retry: true,
                        }
                    } else {
                        InterpError::EtsSettlementFailed(failure)
                    },
                ));
            }
            self.process
                .resident_ets
                .as_mut()
                .expect("admitted ETS holder")
                .tail_call = is_tail;
            if static_module == "ets"
                && arity != 2
                && matches!(
                    func_name,
                    "select" | "select_reverse" | "match" | "match_object"
                )
            {
                let holder = self
                    .process
                    .resident_ets
                    .as_mut()
                    .expect("page request holder");
                holder.pagination_request = Some(ResidentEtsPaginationRequest {
                    arity,
                    pattern: match func_name {
                        "match" => ResidentEtsPagePattern::Match,
                        "match_object" => ResidentEtsPagePattern::Object,
                        _ => ResidentEtsPagePattern::Select,
                    },
                });
                if arity == 1 {
                    holder.key_root = Some(self.process.x_regs[0]);
                }
            }
        }

        loop {
            if self.process.pending_ets_clear_retirement.is_some()
                || self
                    .process
                    .resident_ets
                    .as_ref()
                    .is_some_and(|holder| holder.match_retirement.is_some())
            {
                return Some(Ok(DispatchStep::Yield {
                    resume_ip: self.process.ip,
                }));
            }
            match self.process.consume_ets_terminal(&owner, operation, arity) {
                Ok(Some(ResidentEtsTerminal::Ready)) => {
                    if let Some(result) = self
                        .process
                        .cold
                        .as_mut_opt()
                        .and_then(|cold| cold.pending_dynamic_apply_ready_result.take())
                    {
                        self.process.x_regs[0] = result;
                    }
                    return Some(self.advance_after_intercept(is_tail));
                }
                Ok(Some(ResidentEtsTerminal::Badarg { cause })) => {
                    let error = if let Some(cause) = cause {
                        self.process.request_bif_badarg_cause_materialization(
                            static_module,
                            static_function,
                            arity as usize,
                            cause,
                        )
                    } else {
                        self.process.request_bif_badarg_materialization(
                            static_module,
                            static_function,
                            arity as usize,
                        )
                    };
                    return Some(Err(error.unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
                }
                Ok(Some(ResidentEtsTerminal::SystemLimit)) => {
                    return Some(Err(self
                        .process
                        .request_system_limit_materialization()
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
                Ok(None) => {}
                Err(failure) => return Some(Err(InterpError::EtsSettlementFailed(failure))),
            }
            let stage = self
                .process
                .resident_ets
                .as_ref()
                .map(|holder| &*holder.stage);
            match stage {
                Some(ResidentEtsStage::PageRefreshTable) => {
                    match self.process.prepare_ets_page_refresh() {
                        Ok(()) => continue,
                        Err(ResidentEtsFailure::Allocation) => {
                            self.process.fcalls = 0;
                            return Some(Err(InterpError::Yielded {
                                resume_ip: self.process.ip,
                            }));
                        }
                        Err(failure) => {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                    }
                }
                Some(ResidentEtsStage::ResolveTable) => {
                    let Some(context) = self.proc_ctx.as_deref() else {
                        return Some(Err(InterpError::EtsSettlementFailed(
                            ResidentEtsFailure::StaleRequest,
                        )));
                    };
                    let (Some(terms), Some(registry)) =
                        (context.term_context, context.resident_ets_registry)
                    else {
                        return Some(Err(InterpError::EtsSettlementFailed(
                            ResidentEtsFailure::StaleRequest,
                        )));
                    };
                    if operation == ResidentEtsOperation::RunMatchSpec {
                        let list_shape =
                            with_selected_resident_term(terms, self.process.x_regs[0], |term| {
                                let empty = term.is_nil();
                                let valid_list = if empty {
                                    true
                                } else {
                                    term.with_cons(|_, _| ())
                                        .map(|cell| cell.is_some())
                                        .map_err(|_| ())?
                                };
                                Ok((valid_list, empty))
                            });
                        let (valid_list, empty) = match list_shape {
                            Ok(shape) => shape,
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let program = if valid_list {
                            with_selected_resident_term(terms, self.process.x_regs[1], |term| {
                                term.with_magic_ref(|identity, payload| {
                                    dreamvm_ets::SelectedEtsCompiledMatchSpec::from_reference(
                                        context.services.identity_domain(),
                                        identity,
                                        Some(payload),
                                    )
                                    .cloned()
                                })
                                .map(|program| program.flatten())
                                .map_err(|_| ())
                            })
                        } else {
                            Ok(None)
                        };
                        let program = match program {
                            Ok(Some(program)) => program,
                            Ok(None) => {
                                *self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("admitted holder")
                                    .stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let holder = self.process.resident_ets.as_mut().expect("admitted holder");
                        holder.match_program = Some(program);
                        if empty {
                            let result = holder
                                .fold_acc_root
                                .expect("run accumulator is inventoried");
                            self.process.finish_ets_result_validated(result);
                        } else {
                            *holder.stage = ResidentEtsStage::RunNext;
                        }
                        continue;
                    }
                    if operation == ResidentEtsOperation::IsCompiledMatchSpec {
                        let vm = context.services.identity_domain();
                        let compiled =
                            with_selected_resident_term(terms, self.process.x_regs[0], |term| {
                                term.with_magic_ref(|identity, payload| {
                                    dreamvm_ets::SelectedEtsCompiledMatchSpec::from_reference(
                                        vm,
                                        identity,
                                        Some(payload),
                                    )
                                    .is_some()
                                })
                                .map(|compiled| compiled.unwrap_or(false))
                                .map_err(|_| ())
                            });
                        let compiled = match compiled {
                            Ok(compiled) => compiled,
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let value = ResidentEtsInfoValue::Atom(Atom::known(if compiled {
                            "true"
                        } else {
                            "false"
                        }));
                        if let Err(failure) = self.process.install_ets_info_value(value) {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                        continue;
                    }
                    if operation == ResidentEtsOperation::Whereis {
                        let name =
                            with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                                value.as_atom().map_err(|_| ())
                            });
                        let Ok(Some(name)) = name else {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("an ETS holder was admitted")
                                .stage = ResidentEtsStage::Badarg;
                            continue;
                        };
                        let value = match registry.resolve_name(&name) {
                            ResidentEtsTableLookup::Live(table) => table
                                .snapshot_info(ResidentEtsInfoItem::Id)
                                .value
                                .expect("table identity is scalar metadata"),
                            ResidentEtsTableLookup::Missing => {
                                ResidentEtsInfoValue::Atom(erly_symbols::Atom::known("undefined"))
                            }
                            ResidentEtsTableLookup::Invariant
                            | ResidentEtsTableLookup::Foreign
                            | ResidentEtsTableLookup::InvalidReference => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Table,
                                )));
                            }
                        };
                        if let Err(failure) = self.process.install_ets_info_value(value) {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                        continue;
                    }
                    if operation == ResidentEtsOperation::SuperUser {
                        let flag =
                            with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                                value.as_atom().map_err(|_| ())
                            });
                        let enabled = match flag {
                            Ok(Some(atom)) if atom.as_str() == "true" => true,
                            Ok(Some(atom)) if atom.as_str() == "false" => false,
                            _ => {
                                *self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("an ETS holder was admitted")
                                    .stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                        };
                        if let Err(failure) =
                            self.process
                                .install_ets_info_value(ResidentEtsInfoValue::Atom(
                                    erly_symbols::Atom::known("ok"),
                                ))
                        {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                        self.process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted")
                            .ets_super_user_target = Some(enabled);
                        continue;
                    }
                    if operation == ResidentEtsOperation::New {
                        let name =
                            with_selected_resident_term(terms, self.process.x_regs[0], |name| {
                                name.as_atom().map_err(|_| ())
                            });
                        let Ok(Some(name)) = name else {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("an ETS holder was admitted")
                                .stage = ResidentEtsStage::Badarg;
                            continue;
                        };
                        let parsed = parse_resident_ets_create_options(
                            terms,
                            registry,
                            self.process.x_regs[1],
                        );
                        let Ok(parsed) = parsed else {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("an ETS holder was admitted")
                                .stage = ResidentEtsStage::Badarg;
                            continue;
                        };
                        if let Err(failure) = self.process.install_ets_new_options(name, parsed) {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                        continue;
                    }
                    let locator = if matches!(
                        operation,
                        ResidentEtsOperation::FoldLeft | ResidentEtsOperation::FoldRight
                    ) {
                        self.process.x_regs[2]
                    } else {
                        self.process.x_regs[0]
                    };
                    let resume_page = self.process.resident_ets.as_ref().is_some_and(|holder| {
                        holder
                            .pagination_request
                            .is_some_and(|request| request.arity == 1)
                    });
                    let mut pagination_spare = if resume_page
                        || (arity == 3
                            && matches!(
                                operation,
                                ResidentEtsOperation::Select | ResidentEtsOperation::SelectReverse
                            )) {
                        match crate::resident::ets::ReservedRetirementBox::<ResidentEtsPagination>::try_reserve() {
                            Ok(spare) => Some(spare),
                            Err(failure) => return Some(Err(InterpError::EtsSettlementFailed(failure))),
                        }
                    } else {
                        None
                    };
                    let mut insert_batch_spare = if matches!(
                        operation,
                        ResidentEtsOperation::Insert | ResidentEtsOperation::InsertNew
                    ) {
                        match crate::resident::ets::ReservedRetirementBox::<
                            selected_ets_insert::Batch,
                        >::try_reserve()
                        {
                            Ok(spare) => Some(spare),
                            Err(failure) => {
                                return Some(Err(InterpError::EtsSettlementFailed(failure)));
                            }
                        }
                    } else {
                        None
                    };
                    let lookup = with_selected_resident_term(terms, locator, |locator| {
                        if resume_page {
                            return locator
                                .with_tuple_element(0, |field| {
                                    resolve_resident_ets_locator(registry, field)
                                })
                                .map_err(|_| ())?
                                .ok_or(())?;
                        }
                        resolve_resident_ets_locator(registry, locator)
                    });
                    let table = match lookup {
                        Ok(ResidentEtsTableLookup::Live(table)) => table,
                        Ok(ResidentEtsTableLookup::Missing)
                            if operation == ResidentEtsOperation::Info =>
                        {
                            // OTP dispatches the exact `binary` sentinel to
                            // `erts_internal:ets_info_binary/1` before its
                            // ordinary DB_INFO lookup. The internal iterator's
                            // safe-fix therefore raises badarg for a missing or
                            // stale table, while every other (even invalid)
                            // info item returns undefined for that same valid
                            // locator. Inspect only that exact sentinel here;
                            // parsing the general item still waits until after
                            // a live table has been resolved.
                            let binary = arity == 2
                                && matches!(
                                    with_selected_resident_term(
                                        terms,
                                        self.process.x_regs[1],
                                        |item| item.atom_name_is("binary").map_err(|_| ())
                                    ),
                                    Ok(true)
                                );
                            if binary {
                                let holder = self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("an ETS holder was admitted");
                                holder.endpoint_badarg_cause = Some("id");
                                *holder.stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                            if let Err(failure) =
                                self.process
                                    .install_ets_info_value(ResidentEtsInfoValue::Atom(
                                        erly_symbols::Atom::known("undefined"),
                                    ))
                            {
                                return Some(Err(InterpError::EtsSettlementFailed(failure)));
                            }
                            continue;
                        }
                        Ok(
                            ResidentEtsTableLookup::Missing
                            | ResidentEtsTableLookup::InvalidReference
                            | ResidentEtsTableLookup::Foreign,
                        )
                        | Err(()) => {
                            let holder = self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("an ETS holder was admitted");
                            holder.endpoint_badarg_cause = if resume_page && lookup.is_err() {
                                None
                            } else {
                                match lookup {
                                    Ok(ResidentEtsTableLookup::Missing) => Some("id"),
                                    Ok(
                                        ResidentEtsTableLookup::InvalidReference
                                        | ResidentEtsTableLookup::Foreign,
                                    )
                                    | Err(()) => Some("type"),
                                    _ => None,
                                }
                            };
                            *holder.stage = ResidentEtsStage::Badarg;
                            continue;
                        }
                        Ok(ResidentEtsTableLookup::Invariant) => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::Table,
                            )));
                        }
                    };
                    if operation == ResidentEtsOperation::SetOptions {
                        // Retain the indexed table before later argument or
                        // access refusal can overlap its owner's close.
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("admitted holder")
                            .stage = ResidentEtsStage::SetOptions {
                            source: ResidentEtsSetOptionsSource {
                                table: Arc::clone(&table),
                                locator: None,
                                options: dreamvm_ets::ResidentEtsSetOptions::default(),
                                tuple: false,
                            },
                            phase: ResidentEtsSetOptionsPhase::ProjectOption,
                        };
                    }
                    let caller = &self.process.pid;
                    let allowed = self.process.ets_super_user
                        || match (operation, table.access()) {
                            (ResidentEtsOperation::GiveAway, dreamvm_ets::AccessMode::Public) => {
                                true
                            }
                            (ResidentEtsOperation::Info, _) => true,
                            (
                                ResidentEtsOperation::Lookup
                                | ResidentEtsOperation::LookupElement
                                | ResidentEtsOperation::LookupElementDefault
                                | ResidentEtsOperation::Member
                                | ResidentEtsOperation::MatchObject
                                | ResidentEtsOperation::Match
                                | ResidentEtsOperation::Select
                                | ResidentEtsOperation::SelectReverse
                                | ResidentEtsOperation::SelectCount
                                | ResidentEtsOperation::RawFirst
                                | ResidentEtsOperation::RawLast
                                | ResidentEtsOperation::RawNext
                                | ResidentEtsOperation::RawPrevious
                                | ResidentEtsOperation::Slot
                                | ResidentEtsOperation::FirstLookup
                                | ResidentEtsOperation::LastLookup
                                | ResidentEtsOperation::NextLookup
                                | ResidentEtsOperation::PreviousLookup
                                | ResidentEtsOperation::Fixation
                                | ResidentEtsOperation::LookupBinaryInfo,
                                dreamvm_ets::AccessMode::Public
                                | dreamvm_ets::AccessMode::Protected,
                            ) => true,
                            (
                                ResidentEtsOperation::FoldLeft | ResidentEtsOperation::FoldRight,
                                dreamvm_ets::AccessMode::Public
                                | dreamvm_ets::AccessMode::Protected,
                            ) => true,
                            (_, dreamvm_ets::AccessMode::Public) => true,
                            (
                                _,
                                dreamvm_ets::AccessMode::Protected
                                | dreamvm_ets::AccessMode::Private,
                            ) => table.owner() == *caller,
                        };
                    if !allowed {
                        if operation == ResidentEtsOperation::SetOptions {
                            self.process.withdraw_ets_clear_receipt();
                        }
                        let holder = self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted");
                        holder.endpoint_badarg_cause = Some("access");
                        *holder.stage = ResidentEtsStage::Badarg;
                        continue;
                    }
                    if resume_page {
                        let holder = self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("page request holder");
                        holder.pagination = Some(crate::resident::ets::ResidentEtsPaginationBox(
                            pagination_spare
                                .take()
                                .expect("pre-admitted pagination box")
                                .fill(ResidentEtsPagination {
                                    table: Arc::clone(&table),
                                    limit: 0,
                                    hash: table.ordered().is_none(),
                                    slot: 0,
                                    surplus: 0,
                                    chunk_size: 0,
                                    reverse_word: 0,
                                    reverse: false,
                                    last_key: None,
                                    candidate_prepared: false,
                                    resumed: true,
                                    seek_complete: false,
                                    initial_seek: false,
                                    pattern_synthesized: true,
                                    ordered_bounds: None,
                                    endpoint_root_ready: false,
                                    endpoint_checked: false,
                                    endpoint_compare: None,
                                    ordered_rows: 0,
                                    endpoint_boundary: false,
                                    single_bound_key: false,
                                    chunked: true,
                                    overflow_count: 0,
                                    buffered_count: 0,
                                    result_count: 0,
                                    buffer_complete: false,
                                    visited: false,
                                    stopped: false,
                                    resume_key: None,
                                    end_condition: None,
                                    overflow: None,
                                    program_reference: None,
                                    exhausted: false,
                                }),
                        ));
                        let header = match parse_resident_ets_page_header(
                            terms,
                            registry,
                            self.process.x_regs[0],
                            table.ordered().is_none(),
                        ) {
                            Ok(Some(header)) => header,
                            Ok(_) => {
                                self.process.withdraw_ets_clear_receipt();
                                *self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("page holder")
                                    .stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let holder = self.process.resident_ets.as_mut().expect("page holder");
                        let page = holder
                            .pagination
                            .as_mut()
                            .expect("continuation source retained");
                        page.chunked = header.limit != 0;
                        page.limit = usize::try_from(header.limit).unwrap_or(usize::MAX);
                        page.chunk_size = header.limit;
                        page.reverse_word = header.reverse;
                        page.reverse = header.reverse != 0;
                        page.overflow_count = header.overflow_count;
                        page.slot = header.slot;
                        page.program_reference = Some((header.reference, header.payload));
                        holder.match_program = Some(header.program);
                        *holder.stage = ResidentEtsStage::MatchPatternDetach { table: Some(table) };
                        continue;
                    }
                    if operation == ResidentEtsOperation::SetOptions {
                        let shape =
                            with_selected_resident_term(terms, self.process.x_regs[1], |term| {
                                if term.tuple_arity().map_err(|_| ())?.is_some() {
                                    return Ok(Some(true));
                                }
                                if term.is_nil()
                                    || term.with_cons(|_, _| ()).map_err(|_| ())?.is_some()
                                {
                                    return Ok(Some(false));
                                }
                                Ok(None)
                            });
                        let tuple = match shape {
                            Ok(Some(tuple)) => tuple,
                            Ok(None) => {
                                self.process.withdraw_ets_clear_receipt();
                                *self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("admitted holder")
                                    .stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let locator = match with_selected_resident_term(
                            terms,
                            self.process.x_regs[0],
                            |term| term.as_atom().map_err(|_| ()),
                        ) {
                            Ok(locator) => locator,
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let holder = self.process.resident_ets.as_mut().expect("admitted holder");
                        holder.key_root = Some(self.process.x_regs[1]);
                        let ResidentEtsStage::SetOptions { source, .. } = &mut *holder.stage else {
                            unreachable!("retained options table")
                        };
                        source.locator = locator;
                        source.tuple = tuple;
                        continue;
                    }
                    if operation == ResidentEtsOperation::GiveAway {
                        let recipient = match with_selected_resident_term(
                            terms,
                            self.process.x_regs[1],
                            |term| term.with_pid(Clone::clone).map_err(|_| ()),
                        ) {
                            Ok(Some(recipient)) => recipient,
                            Ok(None) => {
                                *self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("admitted holder")
                                    .stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let locator = match with_selected_resident_term(
                            terms,
                            self.process.x_regs[0],
                            |term| term.as_atom().map_err(|_| ()),
                        ) {
                            Ok(locator) => locator,
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let receipt = registry.prepare_give_away(
                            table,
                            locator,
                            self.process.pid.clone(),
                            recipient,
                        );
                        let holder = self.process.resident_ets.as_mut().expect("admitted holder");
                        holder.heir_data_root = Some(self.process.x_regs[2]);
                        *holder.stage = ResidentEtsStage::GiveAway {
                            receipt,
                            recipient_qualified: false,
                        };
                        continue;
                    }
                    if operation == ResidentEtsOperation::Rename {
                        let name =
                            with_selected_resident_term(terms, self.process.x_regs[1], |term| {
                                term.as_atom().map_err(|_| ())
                            });
                        let name = match name {
                            Ok(Some(name)) => name,
                            Ok(None) => {
                                *self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("admitted holder")
                                    .stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let locator = match with_selected_resident_term(
                            terms,
                            self.process.x_regs[0],
                            |term| term.as_atom().map_err(|_| ()),
                        ) {
                            Ok(locator) => locator,
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let receipt = registry.prepare_rename(
                            table,
                            locator,
                            name,
                            self.process.pid.clone(),
                            self.process.ets_super_user,
                        );
                        let value = receipt.result();
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("admitted holder")
                            .stage = ResidentEtsStage::RenameBuild { receipt, value };
                        continue;
                    }
                    if operation == ResidentEtsOperation::Slot {
                        let slot =
                            with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                                Ok(value.as_small())
                            });
                        let slot = match slot {
                            Ok(Some(slot)) if slot >= 0 => usize::try_from(slot).ok(),
                            _ => None,
                        };
                        let Some(slot) = slot else {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("admitted holder")
                                .stage = ResidentEtsStage::Badarg;
                            continue;
                        };
                        let cursor = match table.begin_slot(slot) {
                            Ok(source) => source,
                            Err(ResidentEtsRawKeyRejection::Allocation) => {
                                self.process.fcalls = 0;
                                return Some(Err(InterpError::Yielded {
                                    resume_ip: self.process.ip,
                                }));
                            }
                            Err(ResidentEtsRawKeyRejection::Projection) => {
                                *self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("admitted holder")
                                    .stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                        };
                        let Some(cursor) = cursor else {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("admitted holder")
                                .stage = ResidentEtsStage::RawEnd;
                            continue;
                        };
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("admitted holder")
                            .stage = ResidentEtsStage::SlotLookup {
                            cursor,
                            owned: Vec::new(),
                            complete: false,
                        };
                        continue;
                    }
                    if matches!(
                        operation,
                        ResidentEtsOperation::RawFirst
                            | ResidentEtsOperation::RawLast
                            | ResidentEtsOperation::RawNext
                            | ResidentEtsOperation::RawPrevious
                            | ResidentEtsOperation::FirstLookup
                            | ResidentEtsOperation::LastLookup
                            | ResidentEtsOperation::NextLookup
                            | ResidentEtsOperation::PreviousLookup
                    ) {
                        if table.ordered().is_some()
                            && matches!(
                                operation,
                                ResidentEtsOperation::NextLookup
                                    | ResidentEtsOperation::PreviousLookup
                            )
                        {
                            let terminal = with_selected_resident_term(
                                terms,
                                self.process.x_regs[1],
                                |value| value.atom_name_is("$end_of_table").map_err(|_| ()),
                            );
                            match terminal {
                                Ok(true) => {
                                    *self
                                        .process
                                        .resident_ets
                                        .as_mut()
                                        .expect("admitted holder")
                                        .stage = ResidentEtsStage::Badarg;
                                    continue;
                                }
                                Ok(false) => {}
                                Err(_) => {
                                    return Some(Err(InterpError::EtsSettlementFailed(
                                        ResidentEtsFailure::Projection,
                                    )));
                                }
                            }
                        }
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted")
                            .stage = ResidentEtsStage::RawStart { table };
                        continue;
                    }
                    if operation == ResidentEtsOperation::Fixation {
                        let fix =
                            with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                                Ok(value.as_atom().map_err(|_| ())?.and_then(|atom| {
                                    match atom.as_str() {
                                        "true" => Some(true),
                                        "false" => Some(false),
                                        _ => None,
                                    }
                                }))
                            });
                        let Ok(Some(fix)) = fix else {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("admitted holder")
                                .stage = ResidentEtsStage::Badarg;
                            continue;
                        };
                        let receipt = registry.prepare_fixation(
                            table,
                            self.process.pid.clone(),
                            self.process.ets_super_user,
                            fix,
                            dreamvm_ets::ResidentEtsFixationTime {
                                monotonic: 0,
                                timestamp: [0; 3],
                            },
                        );
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("admitted holder")
                            .stage = ResidentEtsStage::FixationBuild {
                            receipt,
                            displaced: None,
                            ready: false,
                        };
                        continue;
                    }
                    if operation == ResidentEtsOperation::Info {
                        if arity == 1 {
                            let value = match table.snapshot_info_all() {
                                Ok(value) => value,
                                Err(_) => {
                                    return Some(Err(InterpError::EtsSettlementFailed(
                                        ResidentEtsFailure::Allocation,
                                    )));
                                }
                            };
                            if let Err(failure) = self.process.install_ets_info_value(value) {
                                return Some(Err(InterpError::EtsSettlementFailed(failure)));
                            }
                            continue;
                        }
                        let item =
                            with_selected_resident_term(terms, self.process.x_regs[1], |item| {
                                item.as_atom().map_err(|_| ())
                            });
                        let Ok(Some(item)) = item else {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("an ETS holder was admitted")
                                .stage = ResidentEtsStage::Badarg;
                            continue;
                        };
                        let Some(item) = ResidentEtsInfoItem::from_name(item.as_str()) else {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("an ETS holder was admitted")
                                .stage = ResidentEtsStage::Badarg;
                            continue;
                        };
                        if matches!(
                            item,
                            ResidentEtsInfoItem::SafeFixed
                                | ResidentEtsInfoItem::SafeFixedMonotonicTime
                        ) {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("admitted info holder")
                                .stage = ResidentEtsStage::InfoFixationStart {
                                table,
                                monotonic: item == ResidentEtsInfoItem::SafeFixedMonotonicTime,
                            };
                            continue;
                        }
                        let snapshot = table.snapshot_info(item);
                        let Some(value) = snapshot.value else {
                            if snapshot.item != ResidentEtsInfoItem::Binary {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                            if let Err(failure) = self
                                .process
                                .install_ets_info_binary_table(Arc::clone(&table))
                            {
                                return Some(Err(InterpError::EtsSettlementFailed(failure)));
                            }
                            continue;
                        };
                        if let Err(failure) = self.process.install_ets_info_value(value) {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                        continue;
                    }
                    if matches!(
                        operation,
                        ResidentEtsOperation::UpdateCounter
                            | ResidentEtsOperation::UpdateCounterDefault
                            | ResidentEtsOperation::UpdateElement
                            | ResidentEtsOperation::UpdateElementDefault
                    ) {
                        let keypos = table.keypos();
                        if matches!(
                            operation,
                            ResidentEtsOperation::UpdateCounterDefault
                                | ResidentEtsOperation::UpdateElementDefault
                        ) {
                            let arity = with_selected_resident_term(
                                terms,
                                self.process.x_regs[3],
                                |term| term.tuple_arity().map_err(|_| ()),
                            );
                            if !matches!(arity, Ok(Some(arity)) if arity >= keypos) {
                                let holder = self.process.resident_ets.as_mut().unwrap();
                                holder.endpoint_badarg_cause = Some("default");
                                *holder.stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                        }
                        if !matches!(
                            table.table_type(),
                            dreamvm_ets::TableType::Set | dreamvm_ets::TableType::OrderedSet
                        ) {
                            let holder = self.process.resident_ets.as_mut().unwrap();
                            if matches!(
                                operation,
                                ResidentEtsOperation::UpdateCounter
                                    | ResidentEtsOperation::UpdateCounterDefault
                            ) {
                                holder.endpoint_badarg_cause = Some("table_type");
                            }
                            *holder.stage = ResidentEtsStage::Badarg;
                            continue;
                        }
                        let counter = self
                            .process
                            .resident_ets
                            .as_mut()
                            .unwrap()
                            .counter
                            .as_mut()
                            .unwrap();
                        counter.default_checked = true;
                        counter.keypos = Some(keypos);
                    }
                    if operation == ResidentEtsOperation::SelectReplace
                        && table.table_type() == dreamvm_ets::TableType::Bag
                    {
                        let holder = self.process.resident_ets.as_mut().expect("ETS holder");
                        holder.endpoint_badarg_cause = Some("table_type");
                        *holder.stage = ResidentEtsStage::Badarg;
                        continue;
                    }
                    if operation == ResidentEtsOperation::ClearObjects {
                        let second = self.process.x_regs[1];
                        let starts_clear = with_selected_resident_term(terms, second, |value| {
                            value.atom_name_is("undefined").map_err(|_| ())
                        });
                        match starts_clear {
                            Ok(false) => {
                                // OTP hash/tree get_nitems_from_holder returns
                                // its arbitrary continuation term unchanged.
                                if let Err(failure) = self.process.finish_ets_result_in_dispatch(
                                    &self.process.ets_request().expect("admitted request"),
                                    &owner,
                                    second,
                                ) {
                                    return Some(Err(InterpError::EtsSettlementFailed(failure)));
                                }
                                continue;
                            }
                            Ok(true) => {}
                            Err(()) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        }
                        // ResolveTable has already checked write access against
                        // the exact caller and table owner before preparation.
                        let receipt = match registry.prepare_clear(table) {
                            Ok(receipt) => receipt,
                            Err((_table, dreamvm_ets::ResidentEtsClearRejection::Missing)) => {
                                *self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("admitted ETS holder")
                                    .stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Table,
                                )));
                            }
                        };
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("admitted ETS holder")
                            .stage = ResidentEtsStage::ClearBuildCount {
                            receipt: Some(receipt),
                        };
                        continue;
                    }
                    if operation == ResidentEtsOperation::DeleteTable {
                        let receipt = match registry.prepare_delete(table) {
                            Ok(receipt) => receipt,
                            Err((_table, reason)) => match reason {
                                ResidentEtsTableLookup::Missing
                                | ResidentEtsTableLookup::InvalidReference
                                | ResidentEtsTableLookup::Foreign => {
                                    *self
                                        .process
                                        .resident_ets
                                        .as_mut()
                                        .expect("an ETS holder was admitted")
                                        .stage = ResidentEtsStage::Badarg;
                                    continue;
                                }
                                ResidentEtsTableLookup::Invariant
                                | ResidentEtsTableLookup::Live(_) => {
                                    return Some(Err(InterpError::EtsSettlementFailed(
                                        ResidentEtsFailure::Table,
                                    )));
                                }
                            },
                        };
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted")
                            .stage = ResidentEtsStage::DeleteTable {
                            receipt: Some(receipt),
                        };
                        continue;
                    }
                    if matches!(
                        operation,
                        ResidentEtsOperation::LookupElement
                            | ResidentEtsOperation::LookupElementDefault
                    ) {
                        let position = with_selected_resident_term(
                            terms,
                            self.process.x_regs[2],
                            |position| {
                                Ok(position
                                    .as_small()
                                    .and_then(|position| usize::try_from(position).ok())
                                    .filter(|position| *position > 0))
                            },
                        );
                        let Ok(Some(position)) = position else {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("an ETS holder was admitted")
                                .stage = ResidentEtsStage::Badarg;
                            continue;
                        };
                        self.process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted")
                            .lookup_element_index = position.checked_sub(1);
                    }
                    if arity == 3
                        && matches!(
                            operation,
                            ResidentEtsOperation::Select | ResidentEtsOperation::SelectReverse
                        )
                    {
                        let holder = self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("admitted page holder");
                        // Retain the resolved table before any later refusal.
                        holder.pagination = Some(crate::resident::ets::ResidentEtsPaginationBox(
                            pagination_spare
                                .take()
                                .expect("pre-admitted pagination box")
                                .fill(ResidentEtsPagination {
                                    table: Arc::clone(&table),
                                    limit: 0,
                                    hash: table.ordered().is_none(),
                                    slot: 0,
                                    surplus: 0,
                                    chunk_size: 0,
                                    reverse_word: i64::from(
                                        operation == ResidentEtsOperation::SelectReverse,
                                    ),
                                    reverse: operation == ResidentEtsOperation::SelectReverse,
                                    last_key: None,
                                    candidate_prepared: false,
                                    resumed: false,
                                    seek_complete: true,
                                    initial_seek: false,
                                    pattern_synthesized: false,
                                    ordered_bounds: None,
                                    endpoint_root_ready: false,
                                    endpoint_checked: false,
                                    endpoint_compare: None,
                                    ordered_rows: 0,
                                    endpoint_boundary: false,
                                    single_bound_key: false,
                                    chunked: true,
                                    overflow_count: 0,
                                    buffered_count: 0,
                                    result_count: 0,
                                    buffer_complete: true,
                                    visited: false,
                                    stopped: false,
                                    resume_key: None,
                                    end_condition: None,
                                    overflow: None,
                                    program_reference: None,
                                    exhausted: false,
                                }),
                        ));
                        let limit =
                            with_selected_resident_term(terms, self.process.x_regs[2], |term| {
                                Ok(term
                                    .as_small()
                                    .filter(|value| *value > 0)
                                    .and_then(|value| usize::try_from(value).ok()))
                            });
                        let limit = match limit {
                            Ok(Some(limit)) => limit,
                            Ok(_) => {
                                self.process.withdraw_ets_clear_receipt();
                                *self
                                    .process
                                    .resident_ets
                                    .as_mut()
                                    .expect("page holder")
                                    .stage = ResidentEtsStage::Badarg;
                                continue;
                            }
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        };
                        let page = self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("page holder")
                            .pagination
                            .as_mut()
                            .expect("admitted pagination");
                        page.limit = limit;
                        page.chunk_size = i64::try_from(limit).expect("positive small page limit");
                    }
                    let inserting = matches!(
                        operation,
                        ResidentEtsOperation::Insert | ResidentEtsOperation::InsertNew
                    );
                    if matches!(
                        operation,
                        ResidentEtsOperation::MatchObject
                            | ResidentEtsOperation::Match
                            | ResidentEtsOperation::Select
                            | ResidentEtsOperation::SelectReverse
                            | ResidentEtsOperation::SelectDelete
                            | ResidentEtsOperation::SelectReplace
                            | ResidentEtsOperation::SelectCount
                    ) {
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted")
                            .stage = ResidentEtsStage::MatchPatternDetach { table: Some(table) };
                    } else if matches!(
                        operation,
                        ResidentEtsOperation::FoldLeft | ResidentEtsOperation::FoldRight
                    ) {
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted")
                            .stage = ResidentEtsStage::FoldStart { table };
                    } else if operation == ResidentEtsOperation::DeleteObject {
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("ETS holder")
                            .stage = ResidentEtsStage::DeleteObjectValidate { table };
                    } else if inserting {
                        self.process
                            .resident_ets
                            .as_mut()
                            .expect("ETS holder")
                            .insert_batch = Some(crate::resident::ets::SelectedEtsInsertBatchBox(
                            insert_batch_spare
                                .take()
                                .expect("pre-admitted insert batch box")
                                .fill(selected_ets_insert::Batch::new(
                                    &table,
                                    self.process.x_regs[1],
                                    operation,
                                )),
                        ));
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted")
                            .stage = ResidentEtsStage::ProjectInsertKey { table };
                    } else if table.ordered().is_some() {
                        let snapshot = table
                            .ordered()
                            .expect("ordered table kind is stable")
                            .snapshot();
                        let step = if matches!(
                            operation,
                            ResidentEtsOperation::Lookup
                                | ResidentEtsOperation::LookupElement
                                | ResidentEtsOperation::LookupElementDefault
                                | ResidentEtsOperation::Member
                                | ResidentEtsOperation::LookupBinaryInfo
                        ) {
                            match snapshot.read_query() {
                                Ok(step) => step,
                                Err(dreamvm_ets::ResidentEtsOrderedRejection::Allocation) => {
                                    self.process.fcalls = 0;
                                    return Some(Err(InterpError::Yielded {
                                        resume_ip: self.process.ip,
                                    }));
                                }
                                Err(_) => {
                                    return Some(Err(InterpError::EtsSettlementFailed(
                                        ResidentEtsFailure::Table,
                                    )));
                                }
                            }
                        } else if matches!(
                            operation,
                            ResidentEtsOperation::UpdateCounter
                                | ResidentEtsOperation::UpdateCounterDefault
                                | ResidentEtsOperation::UpdateElement
                                | ResidentEtsOperation::UpdateElementDefault
                        ) {
                            // OTP find_node2 does not consume or invalidate the
                            // static path before an update's arguments succeed.
                            snapshot.query()
                        } else {
                            snapshot.mutation_query()
                        };
                        *self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted")
                            .stage = ResidentEtsStage::OrderedCandidates { table, step };
                    } else if self.process.install_ets_table(table).is_err() {
                        return Some(Err(InterpError::EtsSettlementFailed(
                            ResidentEtsFailure::StaleRequest,
                        )));
                    }
                }
                Some(ResidentEtsStage::Hash { .. }) => {
                    let resident_key = self
                        .process
                        .resident_ets
                        .as_ref()
                        .and_then(|holder| holder.key_root);
                    let ip = self.process.ip;
                    let mut fcalls = self.process.fcalls;
                    let hash = match self.selected_semantic_hash_with_resident(
                        &Operand::Register(Register::X(1)),
                        resident_key,
                        ip,
                        &mut fcalls,
                    ) {
                        Ok(hash) => hash,
                        Err(error) => {
                            self.process.fcalls = fcalls;
                            return Some(Err(error));
                        }
                    };
                    self.process.fcalls = fcalls;
                    if let Err(failure) = self.process.install_ets_hash_route(hash) {
                        return Some(Err(InterpError::EtsSettlementFailed(failure)));
                    }
                }
                Some(ResidentEtsStage::RawKeys { .. })
                    if self
                        .process
                        .resident_ets
                        .as_ref()
                        .is_some_and(|holder| holder.candidate_root.is_some()) =>
                {
                    let holder = self.process.resident_ets.as_ref().expect("checked holder");
                    let ResidentEtsStage::RawKeys {
                        cursor,
                        ordered,
                        seen_anchor,
                        candidate_live,
                        ..
                    } = &*holder.stage
                    else {
                        unreachable!("the raw candidate stage was checked")
                    };
                    let neighbor_ready = cursor.ordered_neighbor_ready();
                    let needs_comparison = cursor.ordered_neighbor_needs_comparison();
                    let (ordered, seen_anchor, candidate_live) =
                        (*ordered, *seen_anchor, *candidate_live);
                    let endpoint = matches!(
                        operation,
                        ResidentEtsOperation::FirstLookup | ResidentEtsOperation::LastLookup
                    );
                    let candidate = holder.candidate_root.expect("checked candidate root");
                    let mut navigation_order = None;
                    let (selected, anchor_found) = if endpoint {
                        // The current live seat is the endpoint. Its retained
                        // cursor supplies both key and objects, with no anchor
                        // comparison or second table observation.
                        (true, false)
                    } else {
                        let anchor = holder.key_root.expect("raw next retains its X1 root");
                        let purpose = if ordered {
                            PreparedLexicalSemanticPurpose::ArithmeticOrder
                        } else {
                            PreparedLexicalSemanticPurpose::ExactEquality
                        };
                        let ip = self.process.ip;
                        let mut fcalls = self.process.fcalls;
                        let result = if ordered && !needs_comparison {
                            Ok(PreparedLexicalSemanticResult::Ordering(
                                core::cmp::Ordering::Equal,
                            ))
                        } else {
                            self.selected_semantic_pair_with_resident_operands(
                                &Operand::Register(Register::X(1)),
                                Some(anchor),
                                &Operand::Register(Register::X(1)),
                                Some(candidate),
                                ip,
                                &mut fcalls,
                                purpose,
                            )
                        };
                        self.process.fcalls = fcalls;
                        match result {
                            Ok(PreparedLexicalSemanticResult::Ordering(order)) if ordered => {
                                if !neighbor_ready {
                                    navigation_order = Some(order);
                                }
                                (neighbor_ready, false)
                            }
                            Ok(PreparedLexicalSemanticResult::Equality(equal)) if !ordered => {
                                (seen_anchor && !equal, equal)
                            }
                            Ok(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                            Err(error) => return Some(Err(error)),
                        }
                    };
                    let request = match self.process.ets_request() {
                        Ok(request) => request,
                        Err(failure) => {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                    };
                    let settled = if let Some(order) = navigation_order {
                        self.process
                            .advance_ets_raw_neighbor(&request, &owner, order)
                    } else if selected
                        && candidate_live
                        && matches!(
                            operation,
                            ResidentEtsOperation::NextLookup
                                | ResidentEtsOperation::PreviousLookup
                                | ResidentEtsOperation::FirstLookup
                                | ResidentEtsOperation::LastLookup
                        )
                    {
                        self.process.select_ets_raw_lookup(&request, &owner)
                    } else if selected && candidate_live {
                        self.process
                            .finish_ets_result_in_dispatch(&request, &owner, candidate)
                    } else {
                        self.process
                            .skip_ets_raw_candidate(&request, &owner, anchor_found)
                    };
                    if let Err(failure) = settled {
                        if matches!(failure, ResidentEtsFailure::Allocation) {
                            // Selection has not withdrawn the exact candidate or
                            // advanced its version-bound cursor. Retry at this IP.
                            self.process.fcalls = 0;
                            return Some(Err(InterpError::Yielded {
                                resume_ip: self.process.ip,
                            }));
                        }
                        return Some(Err(InterpError::EtsSettlementFailed(failure)));
                    }
                }
                Some(ResidentEtsStage::RawEnd) => {
                    let Some((terms, atom_table)) = self
                        .proc_ctx
                        .as_deref()
                        .and_then(|ctx| ctx.term_context.map(|terms| (terms, ctx.atom_table)))
                    else {
                        return Some(Err(InterpError::EtsSettlementFailed(
                            ResidentEtsFailure::StaleRequest,
                        )));
                    };
                    let end_marker = match atom_table.intern("$end_of_table") {
                        Ok(atom) => atom,
                        Err(
                            dreamvm_atom_table::AtomTableError::CapExceeded { .. }
                            | dreamvm_atom_table::AtomTableError::ProcessCapacityExceeded { .. },
                        ) => {
                            *self
                                .process
                                .resident_ets
                                .as_mut()
                                .expect("admitted ETS holder")
                                .stage = ResidentEtsStage::SystemLimit;
                            continue;
                        }
                        Err(dreamvm_atom_table::AtomTableError::NameTooLong { .. }) => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::Projection,
                            )));
                        }
                    };
                    let end = match terms.atom_word(&end_marker) {
                        Ok(end) => end,
                        Err(_) => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::HeapInstall,
                            )));
                        }
                    };
                    let request = match self.process.ets_request() {
                        Ok(request) => request,
                        Err(failure) => {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                    };
                    if let Err(failure) = self
                        .process
                        .finish_ets_result_in_dispatch(&request, &owner, end)
                    {
                        return Some(Err(InterpError::EtsSettlementFailed(failure)));
                    }
                }
                Some(ResidentEtsStage::MatchResultPlan { .. }) => {
                    return Some(Err(InterpError::EtsSettlementRequested {
                        request: self.process.ets_request().unwrap_or_else(|failure| {
                            panic!("validated ETS holder rejected its request: {failure}")
                        }),
                    }));
                }
                Some(ResidentEtsStage::FoldCallback { .. } | ResidentEtsStage::RunCallback) => {
                    if matches!(
                        operation,
                        ResidentEtsOperation::Select
                            | ResidentEtsOperation::SelectReverse
                            | ResidentEtsOperation::SelectDelete
                            | ResidentEtsOperation::SelectReplace
                            | ResidentEtsOperation::SelectCount
                            | ResidentEtsOperation::RunMatchSpec
                    ) {
                        match self.advance_selected_ets_predicate(&owner) {
                            Ok(()) => continue,
                            Err(error) => return Some(Err(error)),
                        }
                    }
                    if matches!(
                        operation,
                        ResidentEtsOperation::MatchObject | ResidentEtsOperation::Match
                    ) {
                        return Some(Err(InterpError::EtsSettlementRequested {
                            request: self.process.ets_request().unwrap_or_else(|failure| {
                                panic!("validated ETS holder rejected its request: {failure}")
                            }),
                        }));
                    }
                    if self.process.x_regs.len() < 3 {
                        return Some(Err(InterpError::EtsSettlementFailed(
                            ResidentEtsFailure::StaleRequest,
                        )));
                    }
                    let (attachment, roots) = match self.process.park_ets_fold_callback() {
                        Ok(parked) => parked,
                        Err(failure) => {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                    };
                    self.process.x_regs[..3].copy_from_slice(&roots);
                    self.process.push_return_frame(ReturnFrame {
                        return_ip: APPLY_FUN_RETURN_SENTINEL,
                        return_module: Some(self.cur_module.owner().shared_execution_handle()),
                        caller_y_top: self.process.y_top,
                        caller_stack_words: self.process.stack_words,
                        return_attachment: Some(attachment),
                        retained_y_ceiling: 0,
                        native_caller: None,
                        #[cfg(feature = "scoped-transaction-jit")]
                        transaction_caller: false,
                    });
                    match self.selected_call_fun_exception(Register::X(2), 2) {
                        Ok(Some(request)) => return Some(Err(request)),
                        Ok(None) => {}
                        Err(error) => return Some(Err(error)),
                    }
                    return Some(self.dispatch_selected_call_fun(
                        Register::X(2),
                        2,
                        "EtsFoldCallback",
                        DispatchSite::CallFunLast,
                        None,
                    ));
                }
                Some(ResidentEtsStage::HashCandidates {
                    route, candidate, ..
                }) if self
                    .process
                    .resident_ets
                    .as_ref()
                    .is_some_and(|holder| holder.candidate_root.is_none()) =>
                {
                    if *candidate >= route.candidate_count() {
                        let holder = self
                            .process
                            .resident_ets
                            .as_mut()
                            .expect("an ETS holder was admitted");
                        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                        let ResidentEtsStage::HashCandidates {
                            table,
                            route,
                            collision_insertion,
                            ..
                        } = old
                        else {
                            unreachable!("the hash candidate stage was checked")
                        };
                        *holder.stage = if matches!(
                            operation,
                            ResidentEtsOperation::Insert
                                | ResidentEtsOperation::InsertNew
                                | ResidentEtsOperation::UpdateCounter
                                | ResidentEtsOperation::UpdateCounterDefault
                                | ResidentEtsOperation::UpdateElement
                                | ResidentEtsOperation::UpdateElementDefault
                        ) {
                            ResidentEtsStage::MissingHashInsert {
                                table,
                                route,
                                collision_insertion,
                            }
                        } else {
                            ResidentEtsStage::Missing {
                                _retained_table: table,
                            }
                        };
                        continue;
                    }
                    return Some(Err(InterpError::EtsSettlementRequested {
                        request: self.process.ets_request().unwrap_or_else(|failure| {
                            panic!("validated ETS holder rejected its request: {failure}")
                        }),
                    }));
                }
                Some(ResidentEtsStage::OrderedCandidates { step, .. })
                    if step.candidate().is_none() =>
                {
                    let holder = self
                        .process
                        .resident_ets
                        .as_mut()
                        .expect("an ETS holder was admitted");
                    let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                    let ResidentEtsStage::OrderedCandidates { table, step } = old else {
                        unreachable!("the ordered candidate stage was checked")
                    };
                    *holder.stage = match step {
                        step @ ResidentEtsOrderedTableQueryStep::Selected { .. } => {
                            ResidentEtsStage::SelectedOrdered {
                                table,
                                selected: step,
                            }
                        }
                        step @ ResidentEtsOrderedTableQueryStep::Missing { .. } => {
                            if matches!(
                                operation,
                                ResidentEtsOperation::Insert
                                    | ResidentEtsOperation::InsertNew
                                    | ResidentEtsOperation::UpdateCounter
                                    | ResidentEtsOperation::UpdateCounterDefault
                                    | ResidentEtsOperation::UpdateElement
                                    | ResidentEtsOperation::UpdateElementDefault
                            ) {
                                ResidentEtsStage::MissingOrderedInsert { table, step }
                            } else {
                                ResidentEtsStage::Missing {
                                    _retained_table: table,
                                }
                            }
                        }
                        ResidentEtsOrderedTableQueryStep::Next { .. } => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::Table,
                            )));
                        }
                    };
                }
                Some(ResidentEtsStage::OrderedCandidates { .. })
                    if self
                        .process
                        .resident_ets
                        .as_ref()
                        .is_some_and(|holder| holder.candidate_root.is_none()) =>
                {
                    return Some(Err(InterpError::EtsSettlementRequested {
                        request: self.process.ets_request().unwrap_or_else(|failure| {
                            panic!("validated ETS holder rejected its request: {failure}")
                        }),
                    }));
                }
                Some(ResidentEtsStage::BagCandidates { .. })
                    if self
                        .process
                        .resident_ets
                        .as_ref()
                        .is_some_and(|holder| holder.candidate_root.is_some()) =>
                {
                    let candidate_root = self
                        .process
                        .resident_ets
                        .as_ref()
                        .and_then(|holder| holder.candidate_root)
                        .expect("bag comparison requires one inventoried root");
                    let ip = self.process.ip;
                    let mut fcalls = self.process.fcalls;
                    let result = self.selected_semantic_pair_with_resident_operands(
                        &Operand::Register(Register::X(1)),
                        self.process
                            .resident_ets
                            .as_ref()
                            .and_then(|holder| holder.insert_batch.as_ref())
                            .and_then(|batch| batch.roots.get(batch.next))
                            .map(|pair| pair[0]),
                        &Operand::Register(Register::X(1)),
                        Some(candidate_root),
                        ip,
                        &mut fcalls,
                        PreparedLexicalSemanticPurpose::ExactEquality,
                    );
                    self.process.fcalls = fcalls;
                    let equal = match result {
                        Ok(PreparedLexicalSemanticResult::Equality(equal)) => equal,
                        Ok(_) => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::Projection,
                            )));
                        }
                        Err(error) => return Some(Err(error)),
                    };
                    let holder = self
                        .process
                        .resident_ets
                        .as_mut()
                        .expect("an ETS holder was admitted");
                    holder.candidate_root = None;
                    let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                    let ResidentEtsStage::BagCandidates {
                        table,
                        selected,
                        objects,
                        candidate,
                    } = old
                    else {
                        unreachable!("the bag candidate stage was checked")
                    };
                    *holder.stage = if equal {
                        drop((table, selected, objects));
                        ResidentEtsStage::InsertNoop
                    } else {
                        ResidentEtsStage::BagCandidates {
                            table,
                            selected,
                            objects,
                            candidate: candidate + 1,
                        }
                    };
                }
                Some(ResidentEtsStage::PageBoundsCompare { .. }) => {
                    if self.process.fcalls <= 0 {
                        return Some(Err(InterpError::Yielded {
                            resume_ip: self.process.ip,
                        }));
                    }
                    let Some(terms) = self.proc_ctx.as_deref().and_then(|ctx| ctx.term_context)
                    else {
                        return Some(Err(InterpError::MissingLexicalTermLender));
                    };
                    let step = match self.process.advance_ets_endpoint_comparison(terms) {
                        Ok(step) => step,
                        Err(ResidentEtsFailure::Allocation) => {
                            self.process.fcalls = 0;
                            return Some(Err(InterpError::Yielded {
                                resume_ip: self.process.ip,
                            }));
                        }
                        Err(failure) => {
                            return Some(Err(InterpError::EtsSettlementFailed(failure)));
                        }
                    };
                    let decision = match step {
                        ResidentEtsEndpointStep::Pending => continue,
                        ResidentEtsEndpointStep::Extrema { improves, done } => {
                            Some((improves, done))
                        }
                        ResidentEtsEndpointStep::Ready(ordering) => {
                            Some((ordering == core::cmp::Ordering::Equal, true))
                        }
                        ResidentEtsEndpointStep::Leaf => None,
                    };
                    let decision = if let Some(decision) = decision {
                        decision
                    } else {
                        let holder = self
                            .process
                            .resident_ets
                            .as_ref()
                            .expect("admitted bounds holder");
                        let (Some(left), Some(right)) =
                            (holder.fold_fun_root, holder.fold_acc_root)
                        else {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::Projection,
                            )));
                        };
                        let compare = holder
                            .pagination
                            .as_ref()
                            .and_then(|page| page.endpoint_compare.as_ref())
                            .expect("admitted bounds comparison");
                        let mode = compare.mode;
                        let numeric_tags_differ = compare.leaf_numeric_tags_differ;
                        let mut fcalls = self.process.fcalls;
                        let comparison = self.selected_semantic_pair_with_resident_operands(
                            &Operand::Register(Register::X(0)),
                            Some(left),
                            &Operand::Register(Register::X(0)),
                            Some(right),
                            self.process.ip,
                            &mut fcalls,
                            PreparedLexicalSemanticPurpose::ArithmeticOrder,
                        );
                        self.process.fcalls = fcalls;
                        let ordering = match comparison {
                            Ok(PreparedLexicalSemanticResult::Ordering(ordering)) => ordering,
                            Ok(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                            Err(error) => return Some(Err(error)),
                        };
                        match mode {
                            ResidentEtsEndpointMode::Lesser => (
                                ordering == core::cmp::Ordering::Less,
                                numeric_tags_differ || ordering != core::cmp::Ordering::Equal,
                            ),
                            ResidentEtsEndpointMode::Greater => (
                                ordering == core::cmp::Ordering::Greater,
                                numeric_tags_differ || ordering != core::cmp::Ordering::Equal,
                            ),
                            ResidentEtsEndpointMode::BoundEqual => {
                                match self.process.finish_ets_endpoint_leaf(ordering) {
                                    Ok(None) => continue,
                                    Ok(Some(_)) => (false, true),
                                    Err(failure) => {
                                        return Some(Err(InterpError::EtsSettlementFailed(
                                            failure,
                                        )));
                                    }
                                }
                            }
                            ResidentEtsEndpointMode::Row => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                        }
                    };
                    if let Err(failure) = self
                        .process
                        .finish_ets_bounds_decision(decision.0, decision.1)
                    {
                        return Some(Err(InterpError::EtsSettlementFailed(failure)));
                    }
                    continue;
                }
                Some(ResidentEtsStage::PageCompare { .. }) => {
                    let endpoint = self
                        .process
                        .resident_ets
                        .as_ref()
                        .and_then(|holder| holder.pagination.as_ref())
                        .is_some_and(|page| page.endpoint_compare.is_some());
                    if endpoint {
                        if self.process.fcalls <= 0 {
                            return Some(Err(InterpError::Yielded {
                                resume_ip: self.process.ip,
                            }));
                        }
                        let Some(terms) = self.proc_ctx.as_deref().and_then(|ctx| ctx.term_context)
                        else {
                            return Some(Err(InterpError::MissingLexicalTermLender));
                        };
                        match self.process.advance_ets_endpoint_comparison(terms) {
                            Ok(ResidentEtsEndpointStep::Pending) => continue,
                            Ok(ResidentEtsEndpointStep::Ready(ordering)) => {
                                if let Err(failure) =
                                    self.process.finish_ets_page_comparison(ordering)
                                {
                                    return Some(Err(InterpError::EtsSettlementFailed(failure)));
                                }
                                continue;
                            }
                            Ok(ResidentEtsEndpointStep::Extrema { .. }) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Projection,
                                )));
                            }
                            Ok(ResidentEtsEndpointStep::Leaf) => {}
                            Err(ResidentEtsFailure::Allocation) => {
                                self.process.fcalls = 0;
                                return Some(Err(InterpError::Yielded {
                                    resume_ip: self.process.ip,
                                }));
                            }
                            Err(failure) => {
                                return Some(Err(InterpError::EtsSettlementFailed(failure)));
                            }
                        }
                    }
                    let holder = self
                        .process
                        .resident_ets
                        .as_ref()
                        .expect("admitted page holder");
                    let candidate = match if endpoint {
                        holder.fold_fun_root
                    } else {
                        holder.candidate_root
                    } {
                        Some(root) => root,
                        None => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::StaleRequest,
                            )));
                        }
                    };
                    let anchor = match if endpoint {
                        holder.fold_acc_root
                    } else {
                        holder.key_root
                    } {
                        Some(root) => root,
                        None => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::StaleRequest,
                            )));
                        }
                    };
                    let ip = self.process.ip;
                    let mut fcalls = self.process.fcalls;
                    let comparison = self.selected_semantic_pair_with_resident_operands(
                        &Operand::Register(Register::X(0)),
                        Some(candidate),
                        &Operand::Register(Register::X(0)),
                        Some(anchor),
                        ip,
                        &mut fcalls,
                        PreparedLexicalSemanticPurpose::ArithmeticOrder,
                    );
                    self.process.fcalls = fcalls;
                    let ordering = match comparison {
                        Ok(PreparedLexicalSemanticResult::Ordering(ordering)) => ordering,
                        Ok(_) => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::Projection,
                            )));
                        }
                        Err(error) => return Some(Err(error)),
                    };
                    let ordering = if endpoint {
                        match self.process.finish_ets_endpoint_leaf(ordering) {
                            Ok(Some(ordering)) => ordering,
                            Ok(None) => continue,
                            Err(failure) => {
                                return Some(Err(InterpError::EtsSettlementFailed(failure)));
                            }
                        }
                    } else {
                        ordering
                    };
                    if let Err(failure) = self.process.finish_ets_page_comparison(ordering) {
                        return Some(Err(InterpError::EtsSettlementFailed(failure)));
                    }
                    continue;
                }
                Some(
                    ResidentEtsStage::HashCandidates { .. }
                    | ResidentEtsStage::OrderedCandidates { .. },
                ) => {
                    let candidate = self
                        .process
                        .resident_ets
                        .as_ref()
                        .and_then(|holder| holder.candidate_root)
                        .expect("candidate comparison requires one inventoried root");
                    let hash_candidates = matches!(
                        self.process
                            .resident_ets
                            .as_ref()
                            .map(|holder| &*holder.stage),
                        Some(ResidentEtsStage::HashCandidates { .. })
                    );
                    let inserting = matches!(
                        operation,
                        ResidentEtsOperation::Insert
                            | ResidentEtsOperation::InsertNew
                            | ResidentEtsOperation::UpdateCounter
                            | ResidentEtsOperation::UpdateCounterDefault
                            | ResidentEtsOperation::UpdateElement
                            | ResidentEtsOperation::UpdateElementDefault
                    );
                    let purpose = if hash_candidates {
                        if inserting {
                            PreparedLexicalSemanticPurpose::TotalOrder
                        } else {
                            PreparedLexicalSemanticPurpose::ExactEquality
                        }
                    } else {
                        PreparedLexicalSemanticPurpose::ArithmeticOrder
                    };
                    let resident_key = self
                        .process
                        .resident_ets
                        .as_ref()
                        .and_then(|holder| holder.key_root);
                    let ip = self.process.ip;
                    let mut fcalls = self.process.fcalls;
                    let result = self.selected_semantic_pair_with_resident_operands(
                        &Operand::Register(Register::X(1)),
                        resident_key,
                        &Operand::Register(Register::X(1)),
                        Some(candidate),
                        ip,
                        &mut fcalls,
                        purpose,
                    );
                    self.process.fcalls = fcalls;
                    let result = match result {
                        Ok(result) => result,
                        Err(error) => return Some(Err(error)),
                    };
                    let holder = self
                        .process
                        .resident_ets
                        .as_mut()
                        .expect("an ETS holder was admitted");
                    holder.candidate_root = None;
                    let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                    *holder.stage = match (old, result) {
                        (
                            ResidentEtsStage::HashCandidates {
                                table,
                                route,
                                candidate,
                                ..
                            },
                            PreparedLexicalSemanticResult::Equality(true),
                        ) => match route.select(candidate) {
                            Ok(selected) => ResidentEtsStage::SelectedHash { table, selected },
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Table,
                                )));
                            }
                        },
                        (
                            ResidentEtsStage::HashCandidates {
                                table,
                                route,
                                candidate,
                                collision_insertion,
                            },
                            PreparedLexicalSemanticResult::Equality(false),
                        ) => ResidentEtsStage::HashCandidates {
                            table,
                            route,
                            candidate: candidate + 1,
                            collision_insertion,
                        },
                        (
                            ResidentEtsStage::HashCandidates {
                                table,
                                route,
                                candidate,
                                collision_insertion: _,
                            },
                            PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Equal),
                        ) => match route.select(candidate) {
                            Ok(selected) => ResidentEtsStage::SelectedHash { table, selected },
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Table,
                                )));
                            }
                        },
                        (
                            ResidentEtsStage::HashCandidates {
                                table,
                                route,
                                candidate,
                                collision_insertion,
                            },
                            PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Less),
                        ) => ResidentEtsStage::HashCandidates {
                            table,
                            route,
                            candidate: candidate + 1,
                            // Retain the first insertion seat, but prove every
                            // candidate distinct. Mutable identity ordering can
                            // leave an equal key later in the original bucket.
                            collision_insertion,
                        },
                        (
                            ResidentEtsStage::HashCandidates {
                                table,
                                route,
                                candidate,
                                collision_insertion,
                            },
                            PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Greater),
                        ) => ResidentEtsStage::HashCandidates {
                            table,
                            route,
                            candidate: candidate + 1,
                            collision_insertion: if collision_insertion == candidate {
                                candidate + 1
                            } else {
                                collision_insertion
                            },
                        },
                        (
                            ResidentEtsStage::OrderedCandidates { table, step },
                            PreparedLexicalSemanticResult::Ordering(order),
                        ) => match step.advance(order) {
                            Ok(step) => ResidentEtsStage::OrderedCandidates { table, step },
                            Err(_) => {
                                return Some(Err(InterpError::EtsSettlementFailed(
                                    ResidentEtsFailure::Table,
                                )));
                            }
                        },
                        _ => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::Projection,
                            )));
                        }
                    };
                }
                Some(ResidentEtsStage::SetOptions {
                    phase: ResidentEtsSetOptionsPhase::ParseOption,
                    ..
                }) => {
                    let holder = self.process.resident_ets.as_ref().expect("admitted holder");
                    let word = match holder.candidate_root {
                        Some(word) => word,
                        None => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::StaleRequest,
                            )));
                        }
                    };
                    let Some(terms) = self
                        .proc_ctx
                        .as_deref()
                        .and_then(|context| context.term_context)
                    else {
                        return Some(Err(InterpError::EtsSettlementFailed(
                            ResidentEtsFailure::StaleRequest,
                        )));
                    };
                    let parsed = match parse_resident_ets_set_option(terms, &holder.registry, word)
                    {
                        Ok(parsed) => parsed,
                        Err(_) => {
                            return Some(Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::Projection,
                            )));
                        }
                    };
                    if let Err(failure) = self.process.finish_ets_setopts_option(parsed) {
                        return Some(Err(InterpError::EtsSettlementFailed(failure)));
                    }
                    continue;
                }
                Some(ResidentEtsStage::SetOptions {
                    phase: ResidentEtsSetOptionsPhase::Prepare,
                    ..
                }) => {
                    if let Err(failure) = self.process.prepare_ets_setopts_result() {
                        return Some(Err(InterpError::EtsSettlementFailed(failure)));
                    }
                    continue;
                }
                Some(
                    ResidentEtsStage::RawStart { .. }
                    | ResidentEtsStage::RawKeys { .. }
                    | ResidentEtsStage::AllStart { .. }
                    | ResidentEtsStage::AllBuild { .. }
                    | ResidentEtsStage::InfoBuild { .. }
                    | ResidentEtsStage::FixationBuild { .. }
                    | ResidentEtsStage::RenameBuild { .. }
                    | ResidentEtsStage::SetOptions { .. }
                    | ResidentEtsStage::SetOptionsBuild { .. }
                    | ResidentEtsStage::GiveAway { .. }
                    | ResidentEtsStage::InfoBinaryStart { .. }
                    | ResidentEtsStage::InfoFixationStart { .. }
                    | ResidentEtsStage::InfoFixation { .. }
                    | ResidentEtsStage::InfoBinaryScan { .. }
                    | ResidentEtsStage::InfoBinaryBuild { .. }
                    | ResidentEtsStage::NewProjectHeirData { .. }
                    | ResidentEtsStage::NewDetachHeirData { .. }
                    | ResidentEtsStage::NewPrepare { .. }
                    | ResidentEtsStage::NewBuildResult { .. }
                    | ResidentEtsStage::NewCommit { .. }
                    | ResidentEtsStage::DeleteTable { .. }
                    | ResidentEtsStage::ClearBuildCount { .. }
                    | ResidentEtsStage::ClearCommit { .. }
                    | ResidentEtsStage::SelectedHash { .. }
                    | ResidentEtsStage::FoldStart { .. }
                    | ResidentEtsStage::FoldCursor { .. }
                    | ResidentEtsStage::MatchPatternDetach { .. }
                    | ResidentEtsStage::MatchPatternCompile { .. }
                    | ResidentEtsStage::CompiledMatchSpecResult
                    | ResidentEtsStage::PageResult { .. }
                    | ResidentEtsStage::PageResumeProject { .. }
                    | ResidentEtsStage::RunNext
                    | ResidentEtsStage::RunAttachNext
                    | ResidentEtsStage::RunAttachBuild
                    | ResidentEtsStage::RunCandidateDetach
                    | ResidentEtsStage::SelectDeleteDrive
                    | ResidentEtsStage::SelectDeleteCount
                    | ResidentEtsStage::SelectCountResult { .. }
                    | ResidentEtsStage::SelectedOrdered { .. }
                    | ResidentEtsStage::Missing { .. }
                    | ResidentEtsStage::InsertNoop
                    | ResidentEtsStage::ProjectInsertKey { .. }
                    | ResidentEtsStage::DeleteObjectValidate { .. }
                    | ResidentEtsStage::DeleteObjectDetach { .. }
                    | ResidentEtsStage::MissingHashInsert { .. }
                    | ResidentEtsStage::MissingOrderedInsert { .. }
                    | ResidentEtsStage::InsertSources { .. }
                    | ResidentEtsStage::Delete { .. }
                    | ResidentEtsStage::SlotLookup { .. }
                    | ResidentEtsStage::RawLookup { .. }
                    | ResidentEtsStage::LookupHash { .. }
                    | ResidentEtsStage::LookupOrdered { .. }
                    | ResidentEtsStage::TakeHash { .. }
                    | ResidentEtsStage::TakeOrdered { .. }
                    | ResidentEtsStage::LookupElementHash { .. }
                    | ResidentEtsStage::LookupElementOrdered { .. }
                    | ResidentEtsStage::BagObjects { .. }
                    | ResidentEtsStage::BagCandidates { .. }
                    | ResidentEtsStage::CandidateImport { .. }
                    | ResidentEtsStage::ResultImport { .. }
                    | ResidentEtsStage::TakeResultImport { .. },
                ) => {
                    return Some(Err(InterpError::EtsSettlementRequested {
                        request: self.process.ets_request().unwrap_or_else(|failure| {
                            panic!("validated ETS holder rejected its request: {failure}")
                        }),
                    }));
                }
                Some(
                    ResidentEtsStage::Ready
                    | ResidentEtsStage::Badarg
                    | ResidentEtsStage::SystemLimit,
                ) => continue,
                None => {
                    return Some(Err(InterpError::EtsSettlementFailed(
                        ResidentEtsFailure::StaleRequest,
                    )));
                }
            }
        }
    }

    /// Try the `persistent_term:*` intercept (Chain S Phase 1).
    ///
    /// Routes all `persistent_term:*` calls through the per-VM PersistentTermTable.
    pub(crate) fn try_intercept_persistent_term(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "persistent_term" {
            return None;
        }

        {
            let operation = match (func_name, arity) {
                ("get", 0) => ResidentPersistentTermOperation::GetAll,
                ("get", 1) => ResidentPersistentTermOperation::Get,
                ("get", 2) => ResidentPersistentTermOperation::GetDefault,
                ("put", 2) => ResidentPersistentTermOperation::Put,
                ("put_new", 2) => ResidentPersistentTermOperation::PutNew,
                ("erase", 1) => ResidentPersistentTermOperation::Erase,
                ("info", 0) => ResidentPersistentTermOperation::Info,
                _ => return None,
            };
            let canonical_function = match operation {
                ResidentPersistentTermOperation::GetAll
                | ResidentPersistentTermOperation::Get
                | ResidentPersistentTermOperation::GetDefault => "get",
                ResidentPersistentTermOperation::Put => "put",
                ResidentPersistentTermOperation::PutNew => "put_new",
                ResidentPersistentTermOperation::Erase => "erase",
                ResidentPersistentTermOperation::Info => "info",
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            let terminal = match self
                .process
                .consume_persistent_term_terminal(&owner, operation)
            {
                Ok(terminal) => terminal,
                Err(failure) => return Some(Err(failure.into())),
            };
            if let Some(success) = terminal {
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                return Some(if success {
                    if let Some(result) = self
                        .process
                        .cold
                        .as_mut_opt()
                        .and_then(|cold| cold.pending_dynamic_apply_ready_result.take())
                    {
                        self.process.x_regs[0] = result;
                    }
                    self.advance_after_intercept(is_tail)
                } else {
                    Err(self
                        .process
                        .request_bif_badarg_materialization(
                            "persistent_term",
                            canonical_function,
                            arity as usize,
                        )
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
                });
            }
            if self.process.cold.resident_persistent_term.is_none()
                && !(self.process.gates.paid_call_source().is_some()
                    && self.call_prebody_stop_due())
                && matches!(
                    operation,
                    ResidentPersistentTermOperation::Get
                        | ResidentPersistentTermOperation::GetDefault
                )
                && let Some(step) = self.try_inline_persistent_term_get(operation, is_tail)
            {
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                return Some(step);
            }
            let request = self
                .process
                .request_persistent_term_settlement(owner, operation);
            if matches!(
                &request,
                InterpError::PersistentTermSettlementRequested { .. }
            ) {
                // OTP saves the export arity before a BIF context switch.
                // The retained same-IP call still owes this exact register
                // prefix to a literal-area check while its source is parked.
                self.process
                    .record_saved_otp_argument_register_count(arity as usize);
            }
            Some(Err(request))
        }
    }

    /// Execute a bounded `persistent_term:get/1,2` directly in the active
    /// scheduler slot when the entry is inline, already bound as a literal area
    /// in this process's heap segment, or absent under `get/2`. Unbound
    /// compound literals, oversized collision buckets, or `get/1` misses return
    /// `None` without mutating process state so `ResidentPersistentTermHolder`
    /// runs unchanged.
    fn try_inline_persistent_term_get(
        &mut self,
        operation: ResidentPersistentTermOperation,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let context = self.proc_ctx.as_deref()?;
        let table = context.persistent_term_table?;
        let terms = context.term_context?;
        let atom_table = context.atom_table;
        let key_word = *self.process.x_regs.first()?;
        let default_word = if operation == ResidentPersistentTermOperation::GetDefault {
            Some(*self.process.x_regs.get(1)?)
        } else {
            None
        };
        let mut domain_qualified = false;
        let result_word = terms.with_current_scope(|scope| {
            try_persistent_term_get_in_scope(
                table,
                atom_table,
                scope,
                &mut domain_qualified,
                key_word,
                default_word,
            )
        })?;
        if let Err(err) = self.process.write_process_word(Register::X(0), result_word) {
            return Some(Err(err));
        }
        Some(self.advance_after_intercept(is_tail))
    }

    /// Packed-burst variant of [`Self::try_inline_persistent_term_get`] using
    /// the already-open [`dreamvm_gc::ProcessTermScope`].
    pub(crate) fn try_packed_persistent_term_get_with_scope(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        domain_qualified: &mut bool,
        arity: u32,
    ) -> Option<dreamvm_term::ExecutionWord> {
        if self.process.cold.resident_persistent_term.is_some() {
            return None;
        }
        let default_word = match arity {
            1 => None,
            2 => Some(*self.process.x_regs.get(1)?),
            _ => return None,
        };
        let context = self.proc_ctx.as_deref()?;
        let table = context.persistent_term_table?;
        let atom_table = context.atom_table;
        let key_word = *self.process.x_regs.first()?;
        try_persistent_term_get_in_scope(
            table,
            atom_table,
            scope,
            domain_qualified,
            key_word,
            default_word,
        )
    }

    /// Execute a bounded `ets:lookup/2`, `ets:member/2`, or `ets:lookup_element/3,4`
    /// directly in the active scheduler slot when the table is live, readable,
    /// and key hashing/comparison plus result construction complete synchronously
    /// within vacant young capacity (`<= 16` matches). Any undecided, oversized,
    /// error, or yield-boundary case returns `None` without mutating process
    /// state so the canonical `ResidentEtsHolder` path runs unchanged.
    fn try_inline_ets_point_read(
        &mut self,
        operation: ResidentEtsOperation,
        registry: &Arc<ResidentEtsRegistry>,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let context = self.proc_ctx.as_deref()?;
        let terms = context.term_context?;
        let atom_table = context.atom_table;
        let locator_word = *self.process.x_regs.first()?;
        let key_word = *self.process.x_regs.get(1)?;
        let pos_word = matches!(
            operation,
            ResidentEtsOperation::LookupElement | ResidentEtsOperation::LookupElementDefault
        )
        .then(|| self.process.x_regs.get(2).copied())
        .flatten();
        let default_word = if operation == ResidentEtsOperation::LookupElementDefault {
            Some(*self.process.x_regs.get(3)?)
        } else {
            None
        };

        let mut trial_fcalls = self.process.fcalls;
        if trial_fcalls <= 0 {
            return None;
        }
        let mut trial_virt = self.process.virtual_reduction_adjustment;
        let mut domain_qualified = false;
        let pid = &self.process.pid;
        let ets_super_user = self.process.ets_super_user;
        let nil_word = self.process.nil_word;

        let word = terms.with_current_scope(|scope| {
            try_ets_point_read_in_scope(
                registry,
                atom_table,
                scope,
                &mut domain_qualified,
                pid,
                ets_super_user,
                nil_word,
                operation,
                locator_word,
                key_word,
                pos_word,
                default_word,
                &mut trial_fcalls,
                &mut trial_virt,
            )
        })?;

        self.process.fcalls = trial_fcalls;
        self.process.virtual_reduction_adjustment = trial_virt;
        if let Err(err) = self.process.write_process_word(Register::X(0), word) {
            return Some(Err(err));
        }
        Some(self.advance_after_intercept(is_tail))
    }

    /// Packed-burst variant of [`Self::try_inline_ets_point_read`] using the
    /// already-open [`dreamvm_gc::ProcessTermScope`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_packed_ets_point_read_with_scope(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        domain_qualified: &mut bool,
        point_kind: u8,
        arity: u32,
        trial_fcalls: &mut i32,
        trial_virt: &mut i64,
    ) -> Option<dreamvm_term::ExecutionWord> {
        if self.process.resident_ets.is_some() {
            return None;
        }
        let operation = match (point_kind, arity) {
            (1, 2) => ResidentEtsOperation::Lookup,
            (2, 2) => ResidentEtsOperation::Member,
            (3, 3) => ResidentEtsOperation::LookupElement,
            (4, 4) => ResidentEtsOperation::LookupElementDefault,
            _ => return None,
        };
        let context = self.proc_ctx.as_deref()?;
        let registry = context.resident_ets_registry?;
        let atom_table = context.atom_table;
        let locator_word = *self.process.x_regs.first()?;
        let key_word = *self.process.x_regs.get(1)?;
        let pos_word = matches!(
            operation,
            ResidentEtsOperation::LookupElement | ResidentEtsOperation::LookupElementDefault
        )
        .then(|| self.process.x_regs.get(2).copied())
        .flatten();
        let default_word = if operation == ResidentEtsOperation::LookupElementDefault {
            Some(*self.process.x_regs.get(3)?)
        } else {
            None
        };
        try_ets_point_read_in_scope(
            registry,
            atom_table,
            scope,
            domain_qualified,
            &self.process.pid,
            self.process.ets_super_user,
            self.process.nil_word,
            operation,
            locator_word,
            key_word,
            pos_word,
            default_word,
            trial_fcalls,
            trial_virt,
        )
    }
}

#[inline]
fn qualify_scope_word(
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    domain_qualified: &mut bool,
    word: dreamvm_term::ExecutionWord,
) -> bool {
    let proof = dreamvm_term::execution_word_proof();
    if proof.is_small_or_nil(word) {
        return true;
    }
    if *domain_qualified
        && (proof
            .try_atom_index(word)
            .is_some_and(|idx| dreamvm_term::atom_registry::resolve(idx).is_some())
            || proof.is_public_non_atom_immediate(word))
    {
        return true;
    }
    if scope.owner_lexical_class(word).is_ok_and(|c| c.is_ok()) {
        *domain_qualified = true;
        true
    } else {
        false
    }
}

fn try_persistent_term_get_in_scope(
    table: &dreamvm_persistent_term::PersistentTermTable,
    atom_table: &dreamvm_atom_table::AtomTable,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    domain_qualified: &mut bool,
    key_word: dreamvm_term::ExecutionWord,
    default_word: Option<dreamvm_term::ExecutionWord>,
) -> Option<dreamvm_term::ExecutionWord> {
    const SEMANTIC_SLICE_WORK: usize = 64;
    const MAX_CANDIDATES: usize = 16;

    if !qualify_scope_word(scope, domain_qualified, key_word) {
        return None;
    }
    if let Some(def) = default_word
        && !qualify_scope_word(scope, domain_qualified, def)
    {
        return None;
    }

    let (exact_hash, key_is_immediate) =
        match dreamvm_term::RegionSetTermRef::try_exact_hash_immediate_word(key_word).ok()? {
            Some((hash, _work)) => (hash, true),
            None => {
                let (hash, _work) = scope
                    .with_term_ref(key_word, |key| {
                        key.try_exact_hash_bounded(SEMANTIC_SLICE_WORK)
                    })
                    .ok()?
                    .ok()??;
                (hash, false)
            }
        };

    let resolved: Option<dreamvm_term::ExecutionWord> = table
        .with_borrowed_candidates(
            exact_hash,
            |candidates| -> Option<Option<dreamvm_term::ExecutionWord>> {
                let len = candidates.len();
                if len > MAX_CANDIDATES {
                    return None;
                }
                if len == 0 {
                    return Some(None);
                }
                let matched_idx = if key_is_immediate {
                    let mut found = None;
                    for idx in 0..len {
                        let (equal, _work) = candidates
                            .compare_candidate_immediate_key(idx, key_word, |atom| {
                                atom_table.existing(atom.as_str())
                            })
                            .ok()??;
                        if equal {
                            found = Some(idx);
                            break;
                        }
                    }
                    found
                } else {
                    scope
                        .with_term_ref(key_word, |key| {
                            for idx in 0..len {
                                let (equal, _work) = candidates
                                    .compare_candidate_key_bounded(
                                        idx,
                                        &key,
                                        |atom| atom_table.existing(atom.as_str()),
                                        SEMANTIC_SLICE_WORK,
                                    )
                                    .ok()??;
                                if equal {
                                    return Some(Some(idx));
                                }
                            }
                            Some(None)
                        })
                        .ok()??
                };
                match matched_idx {
                    None => Some(None),
                    Some(idx) => {
                        let word = candidates
                            .materialize_candidate_value(idx, scope.segment(), |atom| {
                                atom_table.existing(atom.as_str())
                            })
                            .ok()
                            .flatten()?;
                        Some(Some(word))
                    }
                }
            },
        )
        .ok()??;

    match resolved {
        Some(word) => Some(word),
        None => default_word,
    }
}

#[allow(clippy::too_many_arguments)]
fn try_ets_point_read_in_scope(
    registry: &Arc<ResidentEtsRegistry>,
    atom_table: &dreamvm_atom_table::AtomTable,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    domain_qualified: &mut bool,
    pid: &Pid,
    ets_super_user: bool,
    nil_word: dreamvm_term::ExecutionWord,
    operation: ResidentEtsOperation,
    locator_word: dreamvm_term::ExecutionWord,
    key_word: dreamvm_term::ExecutionWord,
    pos_word: Option<dreamvm_term::ExecutionWord>,
    default_word: Option<dreamvm_term::ExecutionWord>,
    trial_fcalls: &mut i32,
    trial_virt: &mut i64,
) -> Option<dreamvm_term::ExecutionWord> {
    const SEMANTIC_SLICE_WORK: usize = 64;
    const MAX_INLINE_OBJECTS: usize = 16;

    if *trial_fcalls <= 0 {
        return None;
    }
    if !qualify_scope_word(scope, domain_qualified, locator_word)
        || !qualify_scope_word(scope, domain_qualified, key_word)
    {
        return None;
    }
    if let Some(def) = default_word
        && !qualify_scope_word(scope, domain_qualified, def)
    {
        return None;
    }
    let proof = dreamvm_term::execution_word_proof();
    let element_index = if matches!(
        operation,
        ResidentEtsOperation::LookupElement | ResidentEtsOperation::LookupElementDefault
    ) {
        let pos = proof
            .try_small(pos_word?)
            .and_then(|p| usize::try_from(p).ok())
            .filter(|p| *p > 0)?;
        Some(pos - 1)
    } else {
        None
    };

    enum LookupRead {
        Member(bool),
        LookupEmpty,
        Word(dreamvm_term::ExecutionWord),
        LookupBuilt {
            word: dreamvm_term::ExecutionWord,
            live_objects: usize,
        },
    }

    let read = {
        let directory = registry.read_directory();
        let table = if let Some(atom_idx) = proof.try_atom_index(locator_word) {
            let entry = dreamvm_term::atom_registry::resolve(atom_idx)?;
            directory.resolve_name(entry.atom_index().atom())?
        } else {
            scope
                .with_term_ref(locator_word, |locator| {
                    locator
                        .with_magic_ref(|identity, payload| {
                            directory.resolve_tid(identity, payload)
                        })
                        .ok()
                        .flatten()
                        .flatten()
                })
                .ok()??
        };
        let allowed = ets_super_user
            || matches!(
                table.access(),
                dreamvm_ets::AccessMode::Public | dreamvm_ets::AccessMode::Protected
            )
            || table.owner() == *pid;
        if !allowed {
            return None;
        }
        let bag = matches!(
            table.table_type(),
            dreamvm_ets::TableType::Bag | dreamvm_ets::TableType::DuplicateBag
        );

        if let Some(hash_table) = table.hash() {
            let (hash, hash_work, key_is_immediate) =
                match dreamvm_term::RegionSetTermRef::try_exact_hash_immediate_word(key_word)
                    .ok()?
                {
                    Some((h, w)) => (h, w, true),
                    None => {
                        let (h, w) = scope
                            .with_term_ref(key_word, |key| {
                                key.try_exact_hash_bounded(SEMANTIC_SLICE_WORK)
                            })
                            .ok()?
                            .ok()??;
                        (h, w, false)
                    }
                };
            crate::resident::lexical::charge_lexical_semantic_work(
                trial_fcalls,
                trial_virt,
                hash_work,
            );

            hash_table
                .with_borrowed_candidates(hash, |candidates| -> Option<LookupRead> {
                    let candidate_count = candidates.candidate_count();
                    if candidate_count > MAX_INLINE_OBJECTS {
                        return None;
                    }
                    let mut matched: Option<(usize, usize)> = None;
                    if candidate_count > 0 {
                        if key_is_immediate {
                            for idx in 0..candidate_count {
                                if *trial_fcalls <= 0 {
                                    return None;
                                }
                                let (equal, live_objects, cmp_work) = candidates
                                    .compare_candidate_immediate_key(idx, key_word)
                                    .ok()??;
                                crate::resident::lexical::charge_lexical_semantic_work(
                                    trial_fcalls,
                                    trial_virt,
                                    cmp_work,
                                );
                                if equal {
                                    matched = Some((idx, live_objects));
                                    break;
                                }
                            }
                        } else {
                            let compared = scope
                                .with_term_ref(key_word, |key| {
                                    for idx in 0..candidate_count {
                                        if *trial_fcalls <= 0 {
                                            return None;
                                        }
                                        let (equal, live_objects, cmp_work) = candidates
                                            .compare_candidate_key_bounded(
                                                idx,
                                                &key,
                                                SEMANTIC_SLICE_WORK,
                                            )
                                            .ok()??;
                                        crate::resident::lexical::charge_lexical_semantic_work(
                                            trial_fcalls,
                                            trial_virt,
                                            cmp_work,
                                        );
                                        if equal {
                                            return Some(Some((idx, live_objects)));
                                        }
                                    }
                                    Some(None)
                                })
                                .ok()??;
                            matched = compared;
                        }
                    }
                    match (operation, matched) {
                        (ResidentEtsOperation::Member, m) => Some(LookupRead::Member(m.is_some())),
                        (ResidentEtsOperation::Lookup, None) => Some(LookupRead::LookupEmpty),
                        (ResidentEtsOperation::Lookup, Some((candidate_idx, live_objects))) => {
                            if live_objects == 0 || live_objects > MAX_INLINE_OBJECTS {
                                return None;
                            }
                            let obj_reds = i32::try_from(live_objects).ok()?;
                            if *trial_fcalls < obj_reds {
                                return None;
                            }
                            let word = scope
                                .with_young_cursor(|cursor| {
                                    candidates.copy_candidate_bucket_in_young_cursor(
                                        candidate_idx,
                                        cursor,
                                    )
                                })
                                .ok()??;
                            Some(LookupRead::LookupBuilt { word, live_objects })
                        }
                        (ResidentEtsOperation::LookupElement, None) => None,
                        (ResidentEtsOperation::LookupElementDefault, None) => {
                            Some(LookupRead::Word(default_word?))
                        }
                        (
                            ResidentEtsOperation::LookupElement
                            | ResidentEtsOperation::LookupElementDefault,
                            Some((candidate_idx, live_objects)),
                        ) => {
                            if live_objects == 0 || live_objects > MAX_INLINE_OBJECTS {
                                return None;
                            }
                            let obj_reds = i32::try_from(live_objects).ok()?;
                            if *trial_fcalls < obj_reds {
                                return None;
                            }
                            let idx = element_index?;
                            let word = scope
                                .with_young_cursor(|cursor| {
                                    candidates.copy_candidate_element_in_young_cursor(
                                        candidate_idx,
                                        idx,
                                        !bag,
                                        cursor,
                                    )
                                })
                                .ok()???;
                            Some(LookupRead::LookupBuilt { word, live_objects })
                        }
                        _ => None,
                    }
                })
                .ok()??
        } else if let Some(ordered_table) = table.ordered() {
            enum ScalarProbeKey<'atom> {
                Small(i64),
                Atom(&'atom erly_symbols::Atom),
            }
            let probe = if let Some(v) = proof.try_small(key_word) {
                ScalarProbeKey::Small(v)
            } else if let Some(atom_idx) = proof.try_atom_index(key_word) {
                let entry = dreamvm_term::atom_registry::resolve(atom_idx)?;
                ScalarProbeKey::Atom(entry.atom_index().atom())
            } else {
                return None;
            };
            let fcalls_cell = core::cell::Cell::new(*trial_fcalls);
            let virt_cell = core::cell::Cell::new(*trial_virt);
            let outcome = ordered_table
                .with_borrowed_lookup(
                    |node_key| -> Result<Option<core::cmp::Ordering>, ()> {
                        let mut cur_fcalls = fcalls_cell.get();
                        if cur_fcalls <= 0 {
                            return Ok(None);
                        }
                        let (ordering, work) = match (
                            &probe,
                            node_key.as_portable_small(),
                            node_key.as_portable_atom(),
                        ) {
                            (ScalarProbeKey::Small(p), Some(n), _) => (p.cmp(&n), 1),
                            (ScalarProbeKey::Small(_), None, Some(_)) => {
                                (core::cmp::Ordering::Less, 1)
                            }
                            (ScalarProbeKey::Atom(_), Some(_), _) => {
                                (core::cmp::Ordering::Greater, 1)
                            }
                            (ScalarProbeKey::Atom(p), None, Some(n)) => {
                                let p_str = p.as_str();
                                let n_str = n.as_str();
                                let chunks = p_str.len().min(n_str.len()) / 32 + 1;
                                (p_str.cmp(n_str), chunks)
                            }
                            _ => return Ok(None),
                        };
                        let mut cur_virt = virt_cell.get();
                        crate::resident::lexical::charge_lexical_semantic_work(
                            &mut cur_fcalls,
                            &mut cur_virt,
                            work,
                        );
                        fcalls_cell.set(cur_fcalls);
                        virt_cell.set(cur_virt);
                        Ok(Some(ordering))
                    },
                    |_node_key, objects| -> Result<Option<LookupRead>, ()> {
                        let cur_fcalls = fcalls_cell.get();
                        let live_objects = objects.len();
                        match operation {
                            ResidentEtsOperation::Member => {
                                Ok(Some(LookupRead::Member(live_objects > 0)))
                            }
                            ResidentEtsOperation::Lookup => {
                                if live_objects == 0 || live_objects > MAX_INLINE_OBJECTS {
                                    return Ok(None);
                                }
                                let Some(obj_reds) = i32::try_from(live_objects).ok() else {
                                    return Ok(None);
                                };
                                if cur_fcalls < obj_reds {
                                    return Ok(None);
                                }
                                let Some(word) = scope
                                    .with_young_cursor(|cursor| cursor.copy_owned_bucket(objects))
                                    .map_err(|_| ())?
                                else {
                                    return Ok(None);
                                };
                                Ok(Some(LookupRead::LookupBuilt { word, live_objects }))
                            }
                            ResidentEtsOperation::LookupElement
                            | ResidentEtsOperation::LookupElementDefault => {
                                if live_objects == 0 || live_objects > MAX_INLINE_OBJECTS {
                                    return Ok(None);
                                }
                                let Some(obj_reds) = i32::try_from(live_objects).ok() else {
                                    return Ok(None);
                                };
                                if cur_fcalls < obj_reds {
                                    return Ok(None);
                                }
                                let Some(idx) = element_index else {
                                    return Ok(None);
                                };
                                let Some(Some(word)) = scope
                                    .with_young_cursor(|cursor| {
                                        cursor.copy_owned_tuple_element(objects, idx, !bag)
                                    })
                                    .map_err(|_| ())?
                                else {
                                    return Ok(None);
                                };
                                Ok(Some(LookupRead::LookupBuilt { word, live_objects }))
                            }
                            _ => Ok(None),
                        }
                    },
                )
                .ok()?;
            *trial_fcalls = fcalls_cell.get();
            *trial_virt = virt_cell.get();
            match outcome {
                dreamvm_ets::ResidentEtsOrderedBorrowedLookup::Fallback => return None,
                dreamvm_ets::ResidentEtsOrderedBorrowedLookup::Decided(Some(Some(read))) => read,
                dreamvm_ets::ResidentEtsOrderedBorrowedLookup::Decided(Some(None)) => return None,
                dreamvm_ets::ResidentEtsOrderedBorrowedLookup::Decided(None) => match operation {
                    ResidentEtsOperation::Member => LookupRead::Member(false),
                    ResidentEtsOperation::Lookup => LookupRead::LookupEmpty,
                    ResidentEtsOperation::LookupElement => return None,
                    ResidentEtsOperation::LookupElementDefault => LookupRead::Word(default_word?),
                    _ => return None,
                },
            }
        } else {
            return None;
        }
    };

    match read {
        LookupRead::Member(present) => {
            let atom = atom_table.existing_bool(present)?;
            proof.atom(atom.index()).ok()
        }
        LookupRead::LookupEmpty => Some(nil_word),
        LookupRead::Word(word) => Some(word),
        LookupRead::LookupBuilt { word, live_objects } => {
            crate::resident::lexical::charge_lexical_semantic_work(
                trial_fcalls,
                trial_virt,
                live_objects,
            );
            Some(word)
        }
    }
}
