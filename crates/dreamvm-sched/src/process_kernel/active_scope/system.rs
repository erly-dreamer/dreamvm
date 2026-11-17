//! Selected system BIF settlement: system info, statistics, allocators, timers, name registry and system tasks.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Finish an admitted self query without issuing a request to its own
    /// mailbox or granting another scheduler slot.
    // Keep the original call and parsed request beside their scoped owners.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn settle_running_self_process_info(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_bifs: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        request: dreamvm_process::SelectedIntrospectRequest,
        item_reductions: u32,
        force_signal: bool,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        // The original completion retains its free-fetch receipt until the
        // return commits. A refused build may yield or collect without opening
        // the snapshot to another outer suffix or invoking the provider again.
        let prepared: Result<_, Failure> = (|| {
            let parsed = task
                .interp
                .parse_direct_process_info_request(heap_scope, &call, &request)?;
            let current_slot_spent = task
                .reduction_accounting
                .current_spent(task.interp.current_slot_reductions());
            let prepared = self.prepare_running_selected_introspect_plan(
                process_bifs,
                task,
                heap_scope,
                Some(port_table),
                current_slot_spent,
                &ProcessStatus::Running,
                parsed,
                false,
                true,
            )?;
            let (plan, pins, display, work_reductions) =
                prepared.ok_or(Failure::TerminalInstall)?;
            debug_assert!(display.is_none());
            let built = self.build_running_resident_stateless_term(task, heap_scope, plan, pins)?;
            Ok((built, work_reductions))
        })();
        let (built, work_reductions) = match prepared {
            Ok(prepared) => prepared,
            Err(
                Failure::HolderAllocation
                | Failure::DestinationReservation
                | Failure::RootInventory
                | Failure::ProcessDictionaryBuildAllocation,
            ) => {
                task.interp.defer_direct_process_info_completion(
                    call,
                    dreamvm_process::SelectedProcessInfoTarget::Current,
                    request,
                    item_reductions,
                    force_signal,
                )?;
                return Ok(RunningSelectedProcessBifSettlement::Yield);
            }
            Err(failure) => return Err(failure),
        };
        // OTP-29.0.5 erl_bif_info.c::process_info_bif builds its snapshot
        // before BUMP_REDS, whose debit clamps at the current allowance.
        let allowance = u32::try_from(task.interp.fcalls.max(0)).unwrap_or(u32::MAX);
        task.interp.charge_resident_yielding_reductions(
            item_reductions
                .saturating_add(work_reductions)
                .min(allowance),
        );
        let tail_return = call.heavy_tail_return_reductions(process_bifs);
        task.interp
            .finish_direct_process_bif_return_build(call, built.built)?;
        task.interp.charge_resident_yielding_reductions(tail_return);
        assert!(
            self.context
                .residents
                .acknowledge_current_inbox_fetch(dreamvm_process::ResidentInboxFetchKind::Free,),
            "only the successful original self snapshot consumes its receipt"
        );
        report_running_resident_stateless_build_retirement(
            built.retirement_incident,
            "self-process-info",
        );
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Import the front selected introspection request role into its target.
    ///
    /// The immutable source remains on the parked request until the import
    /// commits. A nil placeholder enters the complete inventory first, then
    /// one fused owned-term build publishes into the private interpreter
    /// holder. Any precommit rejection clears only the placeholder, leaving
    /// the original request available for retry.
    fn import_running_selected_introspect_source(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<(), dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentStatelessBifFailure;

        if task.interp.has_resident_introspect_source() {
            return Ok(());
        }
        let Some(source) = self
            .process()
            .rare_opt()
            .and_then(|rare| rare.pending_introspect.first())
            .and_then(|request| request.items.selected_owned_source())
        else {
            return Ok(());
        };
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let value = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(value)
        })
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        task.interp
            .begin_resident_introspect_source(heap_scope.nil())?;
        let atom_table = self.context.state.arc_atom_table();
        let transaction = (|| {
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = heap_scope.prepare_same_vm_owned_term_term_build(
                        term_lease,
                        vec![source],
                        plan,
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
                            return Err(ResidentStatelessBifFailure::RootInventory);
                        }
                        Err(
                            PreparationFailure::Build(_)
                            | PreparationFailure::TermDomain(_)
                            | PreparationFailure::RootScratchAllocationFailure
                            | PreparationFailure::EncodeFenced,
                        ) => return Err(ResidentStatelessBifFailure::TerminalInstall),
                    };
                    let retained_zero_roots = retained_zero_roots
                        .expect("an introspection source import admitted its inventory");
                    let commit = prepared
                        .install()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                    drop(retained_zero_roots);
                    Ok::<_, ResidentStatelessBifFailure>(built)
                },
            )
            .map_err(|_| ResidentStatelessBifFailure::RootInventory)?
        })();
        match transaction {
            Ok(built) => {
                task.interp
                    .resident_introspect_source_partition()?
                    .publish(built);
                Ok(())
            }
            Err(failure) => {
                task.interp.clear_resident_introspect_source();
                Err(failure)
            }
        }
    }

    /// Serve the oldest selected process-info request against this exact live
    /// target state.
    ///
    /// The request remains parked until a detached result has been built. Only
    /// then is its retained default reply selected, the imported request holder
    /// cleared, and the stable requester delivery committed.
    pub(crate) fn complete_running_selected_introspect(
        &mut self,
        process_bifs: &dreamvm_bif_erlang::ProcessBifTable,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: Option<&dreamvm_port::PortTable>,
        current_slot_spent: u64,
    ) -> Result<Option<SelectedIntrospectCompletion>, SelectedIntrospectTargetBuildFailure> {
        if heap_scope.is_encode_fenced() {
            return Err(SelectedIntrospectTargetBuildFailure::Retry);
        }
        let Some((items, observed_status)) = self
            .process()
            .rare_opt()
            .and_then(|rare| rare.pending_introspect.first())
            .map(|request| {
                (
                    request.items.clone(),
                    request
                        .observed_status
                        .clone()
                        .expect("an admitted introspection request retains its target status"),
                )
            })
        else {
            return Ok(None);
        };
        if let dreamvm_resources::IntrospectItems::TraceInfo { session } = items {
            let snapshot = self.vm_registries.map_or(
                Err(dreamvm_resources::ResidentTraceInfoFailure::Unavailable),
                |vm| {
                    dreamvm_bif_erlang::trace::selected_process_trace_info_snapshot(
                        vm,
                        &self.process().pid,
                        session,
                    )
                },
            );
            let request = self.process_mut().rare_mut().pending_introspect.remove(0);
            let (reply, source) = request.select_trace_info(snapshot);
            return Ok(Some(SelectedIntrospectCompletion::new(reply, source)));
        }
        self.import_running_selected_introspect_source(task, heap_scope)
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
        let parsed = task
            .interp
            .parse_selected_introspect_request(heap_scope, &items)
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
        let prepared = self
            .prepare_running_selected_introspect_plan(
                process_bifs,
                task,
                heap_scope,
                port_table,
                current_slot_spent,
                &observed_status,
                parsed,
                matches!(items, dreamvm_resources::IntrospectItems::ProcessDisplay),
                false,
            )
            .map_err(|failure| match failure {
                dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation => {
                    SelectedIntrospectTargetBuildFailure::Retry
                }
                _ => SelectedIntrospectTargetBuildFailure::Fatal,
            })?;
        // OTP's forced-signal path bills target signal service, not the
        // requester's resumed BIF. Keep the existing foreign reply value-only;
        // that service-accounting boundary is separate from direct self work.
        let Some((plan, pins, display_output, _work_reductions)) = prepared else {
            let request = self.process_mut().rare_mut().pending_introspect.remove(0);
            let (reply, source) = request.select_debugger_context_unavailable();
            task.interp.clear_resident_introspect_source();
            return Ok(Some(SelectedIntrospectCompletion::new(reply, source)));
        };
        let mut detach_retirement = None;
        let result = build_selected_introspect_result(
            heap_scope,
            self.context.state.term_domain_lease(),
            self.context.state.atom_table(),
            plan,
            pins,
            &mut detach_retirement,
        );
        if let Some(cancellation) = detach_retirement.take() {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        let (detached, retirement_incident) = result?;
        let request = self.process_mut().rare_mut().pending_introspect.remove(0);
        let keep_source = request.reply.is_process_info_message();
        let completion = SelectedIntrospectCompletion::from_result(request, detached);
        if !keep_source {
            task.interp.clear_resident_introspect_source();
        }
        Ok(Some(
            completion
                .with_display_output(display_output)
                .with_retirement_incident(retirement_incident),
        ))
    }

    /// Prepare the same target snapshot and result plan for direct self calls
    /// and ordered foreign requests. The caller retains its original source.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn prepare_running_selected_introspect_plan(
        &mut self,
        process_bifs: &dreamvm_bif_erlang::ProcessBifTable,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: Option<&dreamvm_port::PortTable>,
        current_slot_spent: u64,
        observed_status: &ProcessStatus,
        mut parsed: dreamvm_interp::SelectedIntrospectParsedRequest,
        display: bool,
        inner_messages: bool,
    ) -> Result<
        Option<(
            PreparedTermBuildPlan,
            Vec<RegionSetPinnedTerm>,
            Option<Vec<u8>>,
            u32,
        )>,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        let heap_observation =
            if crate::process_kernel::introspect::selected_process_info_requires_heap_inventory(
                &parsed,
            ) {
                let off_heap = self.process().message_queue_data_off_heap();
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    plan,
                    |lease, inventory| {
                        let mut zero = None;
                        let observation =
                            heap_scope.observe_heap_with_root_inventory(lease, |admission| {
                                let inventory = inventory.admit(admission)?;
                                let excluded =
                                    Some((inventory.selected_mailbox_root_range(), off_heap));
                                let (roots, zero_roots, post) =
                                    inventory.into_process_region_collection_parts();
                                zero = Some(zero_roots);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                    roots, post, excluded,
                                ))
                            });
                        drop(zero);
                        observation.map_err(|_| {
                            dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation
                        })
                    },
                )
                .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)??
            } else {
                selected_process_info_heap_observation(heap_scope, &parsed)
            };
        let mut process_snapshot = self.process().selected_process_info_snapshot_fields_at(
            heap_observation,
            observed_status,
            selected_process_info_fields(&parsed),
        );
        if inner_messages {
            process_snapshot.message_queue_len = self.process().inbox.inner_message_count();
        }
        // OTP adds the running slice to the stored tally for process_info.
        // The scheduler still folds that same receipt once at slot completion.
        process_snapshot.reductions = process_snapshot
            .reductions
            .saturating_add(current_slot_spent);
        complete_selected_introspect_snapshot(
            &mut process_snapshot,
            heap_scope,
            &parsed,
            port_table,
            self.context.state,
        )?;
        if crate::process_kernel::introspect::selected_introspect_requires_canonical_frames(&parsed)
        {
            task.materialize_native_frames(heap_scope);
        }
        let mut pins = std::mem::take(&mut parsed.pins);
        let mut execution_snapshot = match task.interp.selected_introspect_execution_snapshot(
            process_bifs,
            heap_scope,
            &parsed,
            &mut pins,
            process_snapshot.sensitive,
            self.context.state.spawn_defaults().get().backtrace_depth,
            process_snapshot.status == dreamvm_process::SelectedProcessInfoStatus::Suspended,
        ) {
            Ok(snapshot) => snapshot,
            Err(dreamvm_interp::ResidentStatelessBifFailure::DebuggerContextUnavailable) => {
                return Ok(None);
            }
            Err(_) => return Err(dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall),
        };
        let include_messages = !process_snapshot.sensitive
            && parsed.keys.iter().any(|key| {
                matches!(key, dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "messages")
            });
        let include_seq_trace = parsed.keys.iter().any(|key| {
            matches!(key, dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "sequential_trace_token")
        });
        let process = self.process_mut();
        let (process_pins, message_pins, seq_trace) = if inner_messages {
            process.selected_inner_process_info_pins(
                heap_scope,
                pins.len(),
                include_messages,
                include_seq_trace,
            )
        } else {
            process.selected_process_info_pins(
                heap_scope,
                pins.len(),
                include_messages,
                include_seq_trace,
            )
        }
        .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)?;
        pins.extend(process_pins);
        let registered_name = self.context.state.registered_name(&process_snapshot.pid);
        let local_node = self.context.state.local_node();
        let display_output = display.then(|| std::mem::take(&mut execution_snapshot.backtrace));
        let (plan, work_reductions) = if display_output.is_some() {
            prepare_selected_process_display_plan("true").map(|plan| (plan, 0))
        } else {
            prepare_selected_introspect_plan(
                parsed,
                execution_snapshot,
                process_snapshot,
                registered_name,
                local_node,
                message_pins,
                seq_trace,
                pins.len(),
            )
        }
        .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)?;
        Ok(Some((plan, pins, display_output, work_reductions)))
    }

    /// Replace a local timer-access placeholder with its exact synchronous
    /// wheel result. The same scheduler owns the wheel throughout the build,
    /// so cancellation can follow a prepared return without racing expiry.
    pub(crate) fn settle_running_selected_local_timer_access(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        reference: DreamRef,
        cancel: bool,
        info: bool,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure;

        let now = dreamvm_timer::now_ms();
        if cancel {
            task.interp
                .prepare_direct_process_bif_return_immediate(&call)?;
            let ok = if info {
                None
            } else {
                let atom = self
                    .context
                    .state
                    .atom_table()
                    .intern("ok")
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                task.interp
                    .prepare_direct_process_bif_return_atom(heap_scope, &call, &atom)?;
                Some(atom)
            };
            let maximum = if info {
                dreamvm_term::fixnum::FIXNUM_MAX as u64
            } else {
                u64::MAX
            };
            if let Ok(remaining) = self
                .context
                .state
                .timers_mut()
                .cancel_up_to(&reference, now, maximum)
            {
                match (info, remaining) {
                    (true, Some(ms)) => task
                        .interp
                        .finish_direct_process_bif_return_small(heap_scope, call, ms as i64)
                        .expect("prevalidated Small timer cancellation return"),
                    (true, None) => {
                        let atom = self
                            .context
                            .state
                            .atom_table()
                            .intern("false")
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        task.interp
                            .finish_direct_process_bif_return_atom(heap_scope, call, &atom)?;
                    }
                    (false, _) => task
                        .interp
                        .finish_direct_process_bif_return_atom(
                            heap_scope,
                            call,
                            &ok.expect("prepared ok atom"),
                        )
                        .expect("prevalidated atom timer cancellation return"),
                }
                return Ok(RunningSelectedProcessBifSettlement::Continue);
            }
        }
        let remaining = self.context.state.timers().read(&reference, now);
        match (info, remaining) {
            (false, _) | (true, None) => {
                let atom = self
                    .context
                    .state
                    .atom_table()
                    .intern(if info { "false" } else { "ok" })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                task.interp
                    .finish_direct_process_bif_return_atom(heap_scope, call, &atom)?;
            }
            (true, Some(ms)) => {
                if let Ok(small) = i64::try_from(ms)
                    && heap_scope.small(small).is_ok()
                {
                    task.interp
                        .finish_direct_process_bif_return_small(heap_scope, call, small)?;
                } else {
                    let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                        if !roots.is_empty() {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                        let value = builder.unsigned_integer(ms)?;
                        builder.select_result(value)
                    })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    let RunningResidentStatelessBuild {
                        built,
                        retirement_incident,
                    } = self.build_running_resident_stateless_term(
                        task,
                        heap_scope,
                        plan,
                        Vec::new(),
                    )?;
                    task.interp
                        .finish_direct_process_bif_return_build(call, built)
                        .expect(
                            "a leased timer-access BIF retains its prepared return destination",
                        );
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "timer-access",
                    );
                }
            }
        }
        // Every fallible result step precedes cancellation. The return and
        // wheel mutation share this nonyielding, exclusive scheduler scope.
        if cancel {
            let cancelled = self.context.state.timers_mut().cancel(&reference, now);
            assert_eq!(
                cancelled, remaining,
                "one scheduler owns a local timer through its BIF return build"
            );
        }
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Complete one asynchronous timer access without parking the caller.
    /// A local or no-timer info message is built under the caller's complete
    /// roots before any wheel mutation. A sibling-home request carries only
    /// canonical reference identity and returns before its owner reads the
    /// wheel, as in OTP `access_bif_timer`.
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact caller transaction retains reference, timer home and decoded operation flags"
    )]
    pub(crate) fn settle_running_selected_async_timer_access(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        reference: Option<DreamRef>,
        arming_home: Option<usize>,
        cancel: bool,
        info: bool,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;

        let ok = self
            .context
            .state
            .atom_table()
            .intern("ok")
            .map_err(|_| Failure::TerminalInstall)?;
        if let Some(arming_home) = arming_home {
            let reference = reference.ok_or(Failure::Dispatch)?;
            let requester = self.process().pid.clone();
            if !self.context.state.route_control_to_home(
                arming_home,
                dreamvm_resources::CrossSchedSignal::SelectedTimerAccess {
                    requester,
                    arming_home,
                    timer_ref: reference,
                    cancel,
                    completion: dreamvm_resources::SelectedTimerAccessCompletion::Async { info },
                },
            ) {
                return Err(Failure::TerminalInstall);
            }
            task.interp
                .finish_direct_process_bif_return_atom(heap_scope, call, &ok)
                .expect("a leased async timer call retains its atom destination");
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }

        let now = dreamvm_timer::now_ms();
        let remaining = reference
            .as_ref()
            .and_then(|reference| self.context.state.timers().read(reference, now));
        if info {
            let original = task
                .interp
                .pin_direct_process_bif_argument(&call, heap_scope, 0)?;
            let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
                let original = builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let tag = builder.atom(erly_symbols::Atom::known(if cancel {
                    "cancel_timer"
                } else {
                    "read_timer"
                }))?;
                let result = match remaining {
                    Some(ms) => builder.unsigned_integer(ms)?,
                    None => builder.atom(erly_symbols::Atom::known("false"))?,
                };
                let message = builder.tuple(&[tag, original, result])?;
                builder.select_result(message)
            })
            .map_err(|_| Failure::TerminalInstall)?;
            let mut output = Vec::new();
            output
                .try_reserve_exact(1)
                .map_err(|_| Failure::TerminalInstall)?;
            output.push(heap_scope.non_value());
            let mut output = output.into_boxed_slice();
            let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                self.process().effective_message_queue_data_off_heap(),
            );
            let reservation = self
                .process_mut()
                .inbox
                .reserve_message_insertion_with_mode(
                    dreamvm_process::InboxMessageTokenPurpose::Preserve,
                    false,
                    1,
                    data_mode,
                )
                .map_err(|_| Failure::TerminalInstall)?;
            let mut pins = Vec::new();
            if pins.try_reserve_exact(1).is_err() {
                let _ = self
                    .process_mut()
                    .inbox
                    .cancel_message_insertion(reservation);
                return Err(Failure::TerminalInstall);
            }
            pins.push(original);
            let built =
                match self.build_running_resident_stateless_term(task, heap_scope, plan, pins) {
                    Ok(built) => built,
                    Err(failure) => {
                        let _ = self
                            .process_mut()
                            .inbox
                            .cancel_message_insertion(reservation);
                        return Err(failure);
                    }
                };
            if cancel && let Some(reference) = reference.as_ref() {
                let cancelled = self.context.state.timers_mut().cancel(reference, now);
                assert_eq!(
                    cancelled, remaining,
                    "one scheduler owns a local async timer access"
                );
            }
            built.built.publish_into(&mut output[0]);
            self.process_mut()
                .inbox
                .publish_reserved_messages(reservation, output);
            task.interp
                .finish_direct_process_bif_return_atom(heap_scope, call, &ok)
                .expect("a leased async timer call retains its atom destination");
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "async-timer-info",
            );
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
        if cancel && let Some(reference) = reference.as_ref() {
            let cancelled = self.context.state.timers_mut().cancel(reference, now);
            assert_eq!(
                cancelled, remaining,
                "one scheduler owns a local async timer access"
            );
        }
        task.interp
            .finish_direct_process_bif_return_atom(heap_scope, call, &ok)
            .expect("a leased async timer call retains its atom destination");
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Arm names and the currently leased recipient without parking the caller.
    /// Recipient admission, wheel storage and the return value precede commit.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn settle_running_selected_start_timer(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        request: dreamvm_process::process_bif::SelectedStartTimerRequest,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;

        let self_target = match &request.destination {
            dreamvm_timer::SelectedTimerDestination::Pid(target) => {
                assert_eq!(
                    target,
                    &self.process().pid,
                    "peer timers use recipient ingress"
                );
                true
            }
            dreamvm_timer::SelectedTimerDestination::Name(_) => false,
        };
        let prepared = (|| {
            let held = self_target
                && (self.process().is_suspended() || self.process().has_suspension_timer_custody());
            let retirement = if self_target {
                Some(
                    self.process_mut()
                        .prepare_recipient_bif_timer()
                        .map_err(|()| Failure::TerminalInstall)?,
                )
            } else {
                None
            };
            self.context
                .state
                .reserve_selected_timer_insertion()
                .map_err(|_| Failure::TerminalInstall)?;
            let timer_ref = self.context.state.reserve_selected_timer_ref();
            let term_lease = self.context.state.term_domain_lease();
            let payload = task.interp.detach_direct_process_bif_argument(
                &call,
                heap_scope,
                term_lease,
                request.message_argument,
            )?;
            let payload = build_selected_timer_payload(
                self.context.state,
                &timer_ref,
                payload,
                request.kind,
            )?;
            // The detached payload and call metadata retain no untracked words.
            // Collection uses the same complete task/resident inventory as the
            // fallback builder, before the timer or its return is published.
            // The cursor commits its measured physical words to the active
            // allocation slot; no separate heap occupancy refresh is needed.
            // Wheel references have three identity words and occupy three
            // physical words in the local reference cursor representation.
            let build = (|| {
                if let Some(built) = heap_scope
                    .with_young_built_term(3, 0, |cursor| cursor.alloc_reference(&timer_ref))
                    .map_err(|_| Failure::TerminalInstall)?
                {
                    return Ok(RunningResidentStatelessBuild {
                        built,
                        retirement_incident: false,
                    });
                }
                if self
                    .prepare_running_young_cursor(task, heap_scope, 3, 0)
                    .is_ok()
                    && let Some(built) = heap_scope
                        .with_young_built_term(3, 0, |cursor| cursor.alloc_reference(&timer_ref))
                        .map_err(|_| Failure::TerminalInstall)?
                {
                    return Ok(RunningResidentStatelessBuild {
                        built,
                        retirement_incident: false,
                    });
                }
                let result_ref = timer_ref.clone();
                let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                    if !roots.is_empty() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let value = builder.reference(result_ref)?;
                    builder.select_result(value)
                })
                .map_err(|_| Failure::TerminalInstall)?;
                self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())
            })();
            let build = match build {
                Ok(build) => build,
                Err(failure) => {
                    if let Some(incident) = retire_selected_send_values(payload) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(failure);
                }
            };
            if let Err((_reference, _destination, payload)) = self
                .context
                .state
                .commit_selected_timer_message_with_recipient(
                    timer_ref.clone(),
                    request.deadline,
                    request.destination,
                    payload,
                    request.kind,
                    if held { None } else { retirement },
                )
            {
                report_running_resident_stateless_build_retirement(
                    build.retirement_incident,
                    "start-timer",
                );
                if let Some(incident) = retire_selected_send_values(payload) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(Failure::TerminalInstall);
            }
            if self_target {
                // Match RecipientTimerArm: suspension custody can outlive the
                // final suspender until its timer-resume service has completed.
                let entry = if held {
                    let pid = self.process().pid.clone();
                    dreamvm_process::ResidentBifTimer::Paused(
                        self.context
                            .state
                            .timers_mut()
                            .take_selected_for_pause(&timer_ref, &pid, dreamvm_timer::now_ms())
                            .expect("the leased recipient owns its newly committed timer"),
                    )
                } else {
                    dreamvm_process::ResidentBifTimer::Active {
                        wheel: self.context.state.timers_mut().retirement_receipt(),
                    }
                };
                self.process_mut()
                    .commit_recipient_bif_timer(timer_ref.clone(), entry);
            }
            Ok(build)
        })();
        let RunningResidentStatelessBuild {
            built,
            retirement_incident,
        } = match prepared {
            Ok(build) => build,
            Err(Failure::TerminalInstall) if self_target => {
                // Keep RecipientTimerArm's system_limit terminal on resource
                // refusal, before publishing any timer or return reference.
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
            }
            Err(failure) => return Err(failure),
        };
        task.interp
            .finish_direct_process_bif_return_build(call, built)
            .expect("a leased timer BIF retains its prepared return destination");
        report_running_resident_stateless_build_retirement(retirement_incident, "start-timer");
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Admit the exact debugger terminal before mutating its sole VM registry.
    pub(crate) fn settle_running_selected_debugger(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        operation: dreamvm_process::process_bif::SelectedDebuggerOperation,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::SelectedDebuggerOperation as Operation;
        let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
        // Qualify the preadmitted destination and continuation before any effect.
        let ok = self
            .context
            .state
            .atom_table()
            .intern("ok")
            .map_err(|_| Failure::TerminalInstall)?;
        task.interp
            .prepare_direct_process_bif_return_atom(heap_scope, &call, &ok)?;
        match operation {
            Operation::Whereis => {
                let live = self.context.state.live_set_handle();
                let mut incident = false;
                vm.selected_debugger_whereis(
                    |pid| live.contains(pid),
                    |pid| {
                        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                            let result = match pid {
                                Some(pid) => builder.pid(pid.clone())?,
                                None => builder.atom(erly_symbols::Atom::known("undefined"))?,
                            };
                            builder.select_result(result)
                        })
                        .map_err(|_| Failure::TerminalInstall)?;
                        let built = self.build_running_resident_stateless_term(
                            task,
                            heap_scope,
                            plan,
                            Vec::new(),
                        )?;
                        incident = built.retirement_incident;
                        task.interp
                            .finish_direct_process_bif_return_build(call, built.built)
                    },
                )?;
                report_running_resident_stateless_build_retirement(
                    incident,
                    "debugger-whereis-terminal",
                );
            }
            Operation::Register { pid } => {
                // Observe only the existing registration while the same lock is held.
                let mut incident = false;
                let live = self.context.state.live_set_handle();
                vm.selected_debugger_register(
                    pid,
                    |pid| live.contains(pid),
                    |session| {
                        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                            let (tag, value) = match session {
                                Some(session) => (
                                    builder.atom(erly_symbols::Atom::known("ok"))?,
                                    builder.small(i64::from(session))?,
                                ),
                                None => (
                                    builder.atom(erly_symbols::Atom::known("error"))?,
                                    builder.atom(erly_symbols::Atom::known("already_exists"))?,
                                ),
                            };
                            let result = builder.tuple(&[tag, value])?;
                            builder.select_result(result)
                        })
                        .map_err(|_| Failure::TerminalInstall)?;
                        let built = self.build_running_resident_stateless_term(
                            task,
                            heap_scope,
                            plan,
                            Vec::new(),
                        )?;
                        incident = built.retirement_incident;
                        task.interp
                            .finish_direct_process_bif_return_build(call, built.built)
                    },
                )?;
                report_running_resident_stateless_build_retirement(
                    incident,
                    "debugger-registration-terminal",
                );
            }
            Operation::Unregister { pid, session } => {
                let mut call = Some(call);
                let mut mismatch = false;
                vm.selected_debugger_unregister(&pid, session, |valid| {
                    if !valid {
                        mismatch = true;
                        return Ok(());
                    }
                    task.interp.finish_direct_process_bif_return_atom(
                        heap_scope,
                        call.take().expect("one valid unregister publishes once"),
                        &ok,
                    )
                })?;
                if mismatch {
                    return self.settle_running_direct_process_bif(
                        task,
                        heap_scope,
                        process_table,
                        port_table,
                        call.take().expect("a mismatch retains the original call"),
                        dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                            terminal:
                                dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                                    spec: dreamvm_bif_traits::ExceptionSpec::Badarg,
                                    value: None,
                                },
                            retained_pins: Vec::new(),
                        },
                        None,
                    );
                }
            }
        }
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Adjudicate once under the sole registry lock. All process routes and
    /// rootless port holders exist before the canonical mutation commits.
    pub(crate) fn settle_running_selected_name_registry(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        operation: dreamvm_process::name_registry::SelectedNameRegistryOperation,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_bif_traits::ExceptionSpec;
        use dreamvm_interp::{ResidentStatelessBifInvocation, ResidentStatelessBifStagedTerminal};
        use dreamvm_process::name_registry::{
            SelectedNameRegistryOperation as Operation, SelectedNameRegistryRejection as Rejection,
        };
        let result = self
            .context
            .state
            .atom_table()
            .intern("true")
            .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall)?;
        task.interp
            .prepare_direct_process_bif_return_atom(heap_scope, &call, &result)?;
        let containment = self.prepare_running_process_bif_postpublication_containment()?;
        let trace_sessions = self.vm_registries.map(|vm| {
            vm.trace
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let target_port = match &operation {
            Operation::Register {
                target: RegName::Port(port),
                ..
            } => Some(port.clone()),
            Operation::Unregister { name } => match self.services.whereis_name(name) {
                Some(RegName::Port(port)) => Some(port),
                _ => None,
            },
            _ => None,
        };
        if let Some(port) = target_port
            && let Ok(Some(home)) = port_table.selected_port_name_home(&port)
        {
            task.pending_resident_materialization
                .try_admit()
                .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)?;
            let resume_ip = task.interp.direct_process_bif_source_ip(&call)?;
            let completion = dreamvm_node_substrate::ResidentHostEffects::bind(
                self.classic_datagram_home()
                    .expect("the original caller retains its ingress")
                    .clone(),
                self.process().pid.clone(),
                self.schedule_directory_generation(),
            );
            let source = dreamvm_node_substrate::selected_port_home::SelectedPortNameRequest {
                port: port.clone(),
                operation,
                resume_ip,
                completion,
            };
            return Ok(RunningSelectedProcessBifSettlement::NameRegistry(
                crate::task::PendingResidentNameRegistry {
                    operation: None,
                    port_home: Some(crate::task::PendingResidentPortNameHome {
                        port,
                        home,
                        phase: crate::task::PortNamePhase::Admission(source),
                    }),
                    expected_target: None,
                    documents_ready: false,
                    call: Some(call),
                    result,
                    events: Vec::new(),
                    next: 0,
                    port_batch: None,
                    failure: None,
                    retired_routes: Vec::new(),
                },
            ));
        }
        let (name, registered) = match &operation {
            Operation::Register { name, .. } => (name.atom(), true),
            Operation::Unregister { name } => (name.atom(), false),
        };
        let registry = self.context.state.name_registry_handle();
        let mut registry = registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let alive = match &operation {
            Operation::Register {
                target: RegName::Pid(pid),
                ..
            } => self.context.is_alive_observed(pid),
            Operation::Register {
                target: RegName::Port(port),
                ..
            } => port_table.is_port_open(port).unwrap_or(false),
            Operation::Unregister { .. } => false,
        };
        let mut prepared = None;
        let mut events = Vec::new();
        let mut retired_routes = Vec::new();
        let mut expected_target = None;
        let mut rejection = None;
        let mut terminal = |adjudication: Result<RegName, Rejection>| {
            let target = match adjudication {
                Ok(target) => target,
                Err(error) => {
                    rejection = Some(error);
                    return false;
                }
            };
            match self.prepare_running_selected_name_registry_trace(
                port_table,
                trace_sessions.as_deref(),
                &target,
                name,
                registered,
                &mut events,
                &mut retired_routes,
            ) {
                Ok(admission) => {
                    expected_target = Some(target);
                    let deferred = events.iter().flatten().any(|event| {
                        matches!(
                            event,
                            crate::task::PendingResidentNameRegistryTrace::CustomRecipe { .. }
                                | crate::task::PendingResidentNameRegistryTrace::RoutedPort(_)
                        )
                    });
                    prepared = Some(admission);
                    !deferred
                }
                Err(_) => {
                    rejection = Some(Rejection::Resource);
                    false
                }
            }
        };
        let committed = match &operation {
            Operation::Register { name, target } => {
                registry.selected_register(name.clone(), target.clone(), alive, &mut terminal)
            }
            Operation::Unregister { name } => registry.selected_unregister(name, &mut terminal),
        };
        #[allow(
            clippy::drop_non_drop,
            reason = "the callback borrower must end before its locked registry is released"
        )]
        drop(terminal);
        drop(registry);
        drop(trace_sessions);
        if !committed && (!events.is_empty() || !retired_routes.is_empty()) {
            let (port_batch, work) = prepared.unwrap_or((None, 0));
            task.interp
                .charge_reductions(u32::try_from(work).unwrap_or(u32::MAX));
            return Ok(RunningSelectedProcessBifSettlement::NameRegistry(
                crate::task::PendingResidentNameRegistry {
                    operation: Some(operation),
                    port_home: None,
                    expected_target: if rejection.is_some() {
                        None
                    } else {
                        expected_target
                    },
                    documents_ready: false,
                    call: Some(call),
                    result,
                    events,
                    next: 0,
                    port_batch,
                    failure: rejection,
                    retired_routes,
                },
            ));
        }
        if !committed {
            let spec = match rejection {
                Some(Rejection::Cause(cause)) => ExceptionSpec::RegisterCause(cause),
                Some(Rejection::MissingName) => ExceptionSpec::Badarg,
                Some(Rejection::Resource) => ExceptionSpec::SystemLimit,
                Some(Rejection::PortAuthorityUnavailable) | None => ExceptionSpec::RustPanic,
            };
            return self.settle_running_direct_process_bif(
                task,
                heap_scope,
                process_table,
                port_table,
                call,
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::Exception { spec, value: None },
                    retained_pins: Vec::new(),
                },
                None,
            );
        }
        let (port_batch, work_charged) =
            prepared.expect("an accepted registration retains its complete trace sequence");
        task.interp
            .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
        let pending = crate::task::PendingResidentNameRegistry {
            operation: None,
            port_home: None,
            expected_target: None,
            documents_ready: true,
            call: Some(call),
            failure: None,
            retired_routes,
            result,
            events,
            next: 0,
            port_batch,
        };
        match self.publish_running_selected_name_registry(
            task,
            heap_scope,
            process_table,
            port_table,
            pending,
        ) {
            RunningResidentMaterialization::Installed => {
                Ok(RunningSelectedProcessBifSettlement::Continue)
            }
            RunningResidentMaterialization::Fatal(_) => {
                Ok(RunningSelectedProcessBifSettlement::PostpublicationIncident(containment))
            }
            RunningResidentMaterialization::Retry(pending) => {
                Ok(RunningSelectedProcessBifSettlement::NameRegistry(pending))
            }
        }
    }

    #[allow(
        clippy::type_complexity,
        reason = "ordered trace events, reserved port batch and charged work retain distinct terminal contracts"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "partial event and source owners survive every preparation refusal"
    )]
    fn prepare_running_selected_name_registry_trace(
        &mut self,
        port_table: &mut dreamvm_port::PortTable,
        sessions: Option<&dreamvm_trace::registry::SessionMap>,
        target: &RegName,
        name: &erly_symbols::Atom,
        registered: bool,
        events: &mut Vec<Option<crate::task::PendingResidentNameRegistryTrace>>,
        retired_routes: &mut Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    ) -> Result<(Option<dreamvm_port::PreparedSelectedTracePortBatch>, usize), ()> {
        use crate::task::PendingResidentNameRegistryTrace as Event;
        use dreamvm_trace::registry::SelectedTraceDestination;
        let RegName::Pid(tracee) = target else {
            return Ok((None, 0));
        };
        let Some(sessions) = sessions else {
            return Ok((None, 0));
        };
        *retired_routes = sessions.selected_proc_routes(tracee).map_err(|_| ())?;
        events
            .try_reserve_exact(retired_routes.len())
            .map_err(|_| ())?;
        let mut payloads = Vec::new();
        payloads
            .try_reserve_exact(retired_routes.len())
            .map_err(|_| ())?;
        let mut work_charged = 0usize;
        for route in retired_routes.iter() {
            if let SelectedTraceDestination::Module { module, state } = &route.destination
                && module.as_str() != "erl_tracer"
            {
                let timestamp = dreamvm_trace::message::snapshot_timestamp(
                    dreamvm_trace::flags::ts_type(route.flags),
                );
                let recipe = dreamvm_process::ResidentCallTraceRecipe::name_event(
                    tracee.clone(),
                    name.clone(),
                    registered,
                    timestamp,
                );
                events.push(Some(Event::CustomRecipe {
                    module: module.clone(),
                    state: state.clone(),
                    parts: recipe.into_selected_port_parts(),
                    flags: route.flags,
                }));
                continue;
            }
            let destination = selected_builtin_tracer_destination(
                &route.destination,
                Some(tracee),
                Some(port_table),
            )?;
            let Some(destination) = destination else {
                continue;
            };
            let timestamp = dreamvm_trace::message::snapshot_timestamp(
                dreamvm_trace::flags::ts_type(route.flags),
            );
            let recipe = dreamvm_process::ResidentCallTraceRecipe::name_event(
                tracee.clone(),
                name.clone(),
                registered,
                timestamp,
            );
            match destination {
                SelectedTraceDestination::Process(tracer) => {
                    let Some(route) = self
                        .context
                        .state
                        .prepare_resident_delivery_route(&tracer)?
                    else {
                        continue;
                    };
                    let delivery = route.prepare_call_trace(recipe).map_err(|_| ())?;
                    events.push(Some(Event::Process(delivery)));
                }
                SelectedTraceDestination::Port(port) => {
                    let mut event = crate::task::PendingSelectedPortTrace::new(
                        port,
                        recipe.into_selected_port_parts(),
                    );
                    // Both variable atoms obey erly-symbols' 255-codepoint cap,
                    // so their UTF-8 payloads total at most 2040 bytes. PID,
                    // tuple, timestamp, and tag framing fit in the remainder.
                    match event.advance(4_096) {
                        crate::task::SelectedPortTraceAdvance::Ready {
                            work_charged: charged,
                        } => work_charged = work_charged.saturating_add(charged),
                        crate::task::SelectedPortTraceAdvance::Pending { .. }
                        | crate::task::SelectedPortTraceAdvance::Fatal { .. } => return Err(()),
                    }
                    if port_table
                        .selected_port_home(&event.port)
                        .ok()
                        .flatten()
                        .is_some_and(|home| home != port_table.original_home())
                    {
                        let routed =
                            prepare_routed_port_trace(port_table, self.host_op_router, event)
                                .map_err(|_| ())?;
                        events.push(Some(Event::RoutedPort(routed)));
                        continue;
                    }
                    let bytes = event
                        .ready
                        .take()
                        .expect("a scalar registration event fits one bounded frame");
                    payloads.push((event.port.clone(), bytes));
                    events.push(Some(Event::Port(event)));
                }
                SelectedTraceDestination::Module { .. } => unreachable!("built-in tracer resolved"),
            }
        }
        let port_batch = if payloads.is_empty() {
            None
        } else {
            Some(
                port_table
                    .prepare_selected_trace_port_batch(payloads)
                    .map_err(|_| ())?,
            )
        };
        Ok((port_batch, work_charged))
    }

    /// Finish the original online setter only after physical-home completion.
    pub(crate) fn publish_running_selected_scheduler_online(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut pending: crate::offline_evacuation::PendingSchedulerOnline,
    ) -> RunningResidentMaterialization<
        crate::offline_evacuation::PendingSchedulerOnline,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let previous = match pending.previous() {
            Ok(Some(previous)) => previous,
            Ok(None) => return RunningResidentMaterialization::Retry(pending),
            Err(_) => return RunningResidentMaterialization::Fatal(Failure::TerminalInstall),
        };
        let previous = match i64::try_from(previous) {
            Ok(previous) => previous,
            Err(_) => return RunningResidentMaterialization::Fatal(Failure::TerminalInstall),
        };
        let Some(call) = pending.call.take() else {
            return RunningResidentMaterialization::Fatal(Failure::StaleRequest);
        };
        match task
            .interp
            .finish_direct_process_bif_return_small(heap_scope, call, previous)
        {
            Ok(()) => RunningResidentMaterialization::Installed,
            Err(error) => RunningResidentMaterialization::Fatal(error),
        }
    }

    /// Revalidate prepared arguments before the sole name mutation, then
    /// resume frozen registration traces without replaying a durable event.
    pub(crate) fn publish_running_selected_name_registry(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        mut pending: crate::task::PendingResidentNameRegistry,
    ) -> RunningResidentMaterialization<
        crate::task::PendingResidentNameRegistry,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        if let Some(home) = pending.port_home.as_mut() {
            let crate::task::PortNamePhase::Completed(completion) = &home.phase else {
                return RunningResidentMaterialization::Retry(pending);
            };
            if completion.incident.is_some() || completion.retry.is_some() || pending.call.is_none()
            {
                return RunningResidentMaterialization::Retry(pending);
            }
            if let Some(rejection) = completion.rejection {
                use dreamvm_process::name_registry::SelectedNameRegistryRejection as Rejection;
                let spec = match rejection {
                    Rejection::Cause(cause) => {
                        dreamvm_bif_traits::ExceptionSpec::RegisterCause(cause)
                    }
                    Rejection::MissingName => dreamvm_bif_traits::ExceptionSpec::Badarg,
                    Rejection::Resource => dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                    Rejection::PortAuthorityUnavailable => {
                        dreamvm_bif_traits::ExceptionSpec::RustPanic
                    }
                };
                let call = pending.call.take().expect("one original name terminal");
                let settled = self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                        terminal: dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                            spec,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                );
                return match settled {
                    Ok(RunningSelectedProcessBifSettlement::Continue) => {
                        RunningResidentMaterialization::Retry(pending)
                    }
                    outcome => {
                        task.pending_resident_materialization.set(Some(
                            crate::task::PendingResidentMaterialization::NameRegistry(pending),
                        ));
                        RunningResidentMaterialization::Fatal(match outcome {
                            Err(failure) => failure,
                            _ => Failure::TerminalInstall,
                        })
                    }
                };
            }
            match task.interp.finish_direct_process_bif_return_atom(
                heap_scope,
                pending
                    .call
                    .take()
                    .expect("one accepted original name result"),
                &pending.result,
            ) {
                Ok(()) => return RunningResidentMaterialization::Retry(pending),
                Err(failure) => {
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::NameRegistry(pending),
                    ));
                    return RunningResidentMaterialization::Fatal(failure);
                }
            }
        }
        if let Some(rejection) = pending.failure.take() {
            if !pending.events.is_empty() || !pending.retired_routes.is_empty() {
                pending.failure = Some(rejection);
                return RunningResidentMaterialization::Retry(pending);
            }
            use dreamvm_process::name_registry::SelectedNameRegistryRejection as Rejection;
            let spec = match rejection {
                Rejection::Cause(cause) => dreamvm_bif_traits::ExceptionSpec::RegisterCause(cause),
                Rejection::MissingName => dreamvm_bif_traits::ExceptionSpec::Badarg,
                Rejection::Resource => dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                Rejection::PortAuthorityUnavailable => dreamvm_bif_traits::ExceptionSpec::RustPanic,
            };
            return match self.settle_running_direct_process_bif(
                task,
                heap_scope,
                process_table,
                port_table,
                pending.call.take().expect("one name terminal"),
                dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                    terminal: dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                        spec,
                        value: None,
                    },
                    retained_pins: Vec::new(),
                },
                None,
            ) {
                Ok(RunningSelectedProcessBifSettlement::Continue) => {
                    RunningResidentMaterialization::Installed
                }
                Ok(_) => RunningResidentMaterialization::Fatal(Failure::TerminalInstall),
                Err(failure) => RunningResidentMaterialization::Fatal(failure),
            };
        }
        if pending.operation.is_some() {
            if pending.expected_target.is_none() {
                if !pending.events.is_empty() {
                    return RunningResidentMaterialization::Retry(pending);
                }
                let operation = pending.operation.take().expect("one uncommitted operation");
                return match self.settle_running_selected_name_registry(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    pending.call.take().expect("one name call"),
                    operation,
                ) {
                    Ok(RunningSelectedProcessBifSettlement::Continue) => {
                        RunningResidentMaterialization::Installed
                    }
                    Ok(RunningSelectedProcessBifSettlement::NameRegistry(pending)) => {
                        RunningResidentMaterialization::Retry(pending)
                    }
                    Ok(_) => RunningResidentMaterialization::Fatal(Failure::TerminalInstall),
                    Err(failure) => RunningResidentMaterialization::Fatal(failure),
                };
            }
            if !pending.documents_ready {
                return RunningResidentMaterialization::Retry(pending);
            }
            use dreamvm_process::name_registry::{
                SelectedNameRegistryOperation as Operation,
                SelectedNameRegistryRejection as Rejection,
            };
            let operation = pending.operation.as_ref().expect("uncommitted operation");
            let registry = self.context.state.name_registry_handle();
            let mut registry = registry
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let alive = match operation {
                Operation::Register {
                    target: RegName::Pid(pid),
                    ..
                } => self.context.is_alive_observed(pid),
                Operation::Register {
                    target: RegName::Port(port),
                    ..
                } => port_table.is_port_open(port).unwrap_or(false),
                Operation::Unregister { .. } => false,
            };
            let mut terminal = |adjudication: Result<RegName, Rejection>| match adjudication {
                Ok(target) => pending.expected_target.as_ref() == Some(&target),
                Err(_) => false,
            };
            let committed = match operation {
                Operation::Register { name, target } => {
                    registry.selected_register(name.clone(), target.clone(), alive, &mut terminal)
                }
                Operation::Unregister { name } => registry.selected_unregister(name, &mut terminal),
            };
            drop(registry);
            if !committed {
                // Re-adjudicate after retiring the previous argument batch.
                // A changed unregister target must never emit the old event.
                pending.expected_target = None;
                pending.documents_ready = false;
                pending.next = 0;
                return RunningResidentMaterialization::Retry(pending);
            }
            pending.operation = None;
            pending.expected_target = None;
            pending.next = 0;
        }
        if pending.next < pending.events.len() {
            return RunningResidentMaterialization::Retry(pending);
        }
        match task.interp.finish_direct_process_bif_return_atom(
            heap_scope,
            pending.call.take().expect("one name return"),
            &pending.result,
        ) {
            Ok(()) => RunningResidentMaterialization::Installed,
            Err(failure) => {
                assert!(task.pending_resident_materialization.is_none());
                task.pending_resident_materialization.set(Some(
                    crate::task::PendingResidentMaterialization::NameRegistry(pending),
                ));
                RunningResidentMaterialization::Fatal(failure)
            }
        }
    }

    /// Admit every canonical reply before any normal scheduler observes it.
    pub(crate) fn settle_running_selected_allocator(
        &mut self,
        _task: &mut crate::Task,
        _heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        request: dreamvm_process::process_bif::SelectedAllocatorRequest,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure;
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let domain = self.context.state.identity_domain().clone();
        if request.requester != self.process().pid
            || request.reference.local_parts(&domain).is_none()
            || request.len == 0
            || usize::from(request.len) > request.names.len()
        {
            return Err(Failure::Dispatch);
        }
        let mut seen = 0u16;
        for index in &request.names[..usize::from(request.len)] {
            if usize::from(*index) >= dreamvm_process::process_bif::SELECTED_ALLOCATOR_NAMES.len()
                || seen & (1 << *index) != 0
            {
                return Err(Failure::Dispatch);
            }
            seen |= 1 << *index;
        }
        let router = self.query_router.ok_or(Failure::Dispatch)?;
        let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
        let count = vm
            .total_schedulers
            .load(std::sync::atomic::Ordering::Relaxed);
        if count == 0
            || router.senders.len() != count
            || router.notifies.len() != count
            || router.home >= count
        {
            return Err(Failure::Dispatch);
        }
        let mut requests = Vec::new();
        let mut waits = Vec::new();
        requests
            .try_reserve_exact(count)
            .map_err(|_| Failure::HolderAllocation)?;
        waits
            .try_reserve_exact(count)
            .map_err(|_| Failure::HolderAllocation)?;
        let requester = &request.requester;
        for home in 0..count {
            let global = home == router.home;
            let names = &request.names;
            let len = request.len;
            let sizes = request.sizes;
            let reference = request.reference.clone();
            let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                if !roots.is_empty() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let mut rows = builder.nil()?;
                if global {
                    for index in names[..usize::from(len)].iter().rev() {
                        let name = dreamvm_process::process_bif::SELECTED_ALLOCATOR_NAMES
                            [usize::from(*index)];
                        let name_term = builder.atom(erly_symbols::Atom::known(name))?;
                        let row = if name == "sys_alloc" {
                            let mut info = builder.nil()?;
                            if !sizes {
                                let key = builder.atom(erly_symbols::Atom::known("m"))?;
                                let value =
                                    builder.atom(erly_symbols::Atom::known("rust_global"))?;
                                let pair = builder.tuple(&[key, value])?;
                                let nil = builder.nil()?;
                                let options = builder.cons(pair, nil)?;
                                let key = builder.atom(erly_symbols::Atom::known("e"))?;
                                let value = builder.atom(erly_symbols::Atom::known("true"))?;
                                let pair = builder.tuple(&[key, value])?;
                                let options = builder.cons(pair, options)?;
                                let key = builder.atom(erly_symbols::Atom::known("options"))?;
                                let options = builder.tuple(&[key, options])?;
                                info = builder.cons(options, info)?;
                            }
                            let zero = builder.unsigned_integer(0)?;
                            builder.tuple(&[name_term, zero, info])?
                        } else {
                            let disabled = builder.atom(erly_symbols::Atom::known("false"))?;
                            builder.tuple(&[name_term, disabled])?
                        };
                        rows = builder.cons(row, rows)?;
                    }
                }
                // Internal mode observes the same absent allocator mechanisms.
                let reference = builder.reference(reference)?;
                let home = builder.unsigned_integer((home + 1) as u64)?;
                let result = builder.tuple(&[reference, home, rows])?;
                builder.select_result(result)
            })
            .map_err(|error| match error {
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity => {
                    Failure::HolderAllocation
                }
                _ => Failure::TerminalInstall,
            })?;
            let (message, retirement_incident) =
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.context.state.term_domain_lease(),
                    Vec::new(),
                    plan,
                    |atom: erly_symbols::Atom| {
                        self.context.state.atom_table().intern(atom.as_str())
                    },
                )
                .map_err(|error| match error {
                    OffVmRecoverableOwnedTermBuildFailure::Retry { .. } => {
                        Failure::HolderAllocation
                    }
                    OffVmRecoverableOwnedTermBuildFailure::Fatal { .. } => Failure::TerminalInstall,
                })?;
            if retirement_incident {
                return Err(Failure::TerminalInstall);
            }
            let mut roles = Vec::new();
            roles
                .try_reserve_exact(1)
                .map_err(|_| Failure::HolderAllocation)?;
            let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message)
                .into_local_message_with_storage(
                    false,
                    dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                        "system",
                    )),
                    roles,
                );
            let route = self
                .context
                .state
                .prepare_transferable_resident_delivery_route(requester)
                .map_err(|_| Failure::HolderAllocation)?
                .ok_or(Failure::Dispatch)?;
            let delivery = route
                .prepare_user_message(message)
                .map_err(|_| Failure::HolderAllocation)?;
            let (reply, wait) = tokio::sync::oneshot::channel();
            requests.push((
                router.senders[home].clone(),
                router.notifies[home].clone(),
                SubstrateQuery::AllocatorObservation {
                    domain: domain.clone(),
                    home,
                    delivery: Box::new(delivery),
                    reply: reply.into(),
                },
            ));
            waits.push((home, wait));
        }
        let containment = self.prepare_running_process_bif_postpublication_containment()?;
        let mut recipe = Box::new(SelectedAllocatorResumeRecipe {
            published: true,
            observed_work: u32::try_from(count)
                .unwrap_or(u32::MAX)
                .saturating_add(u32::from(request.len)),
        });
        let future: dreamvm_error::TrapFuture = Box::pin(async move {
            for (home, wait) in waits {
                recipe.published &= matches!(wait.await, Ok(Ok(observed)) if observed == home);
            }
            dreamvm_error::TrapCompletion::Resume(recipe)
        });
        let effect = PreparedSelectedProcessBifEffect {
            monitor_flush_peer: None,
            request: None,
            failure_reply: None,
            pg_request: None,
            trace_delivered: None,
            relationship: Some(PreparedSelectedProcessBifRelationship::Allocator { requests }),
        };
        Ok(RunningSelectedProcessBifSettlement::Trap {
            call,
            future,
            publication: Some(PreparedSelectedProcessBifPublication {
                effect,
                containment,
            }),
        })
    }

    /// Retain one checked scalar per original home in the existing trap.
    fn settle_running_selected_allocated_areas(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let router = self.query_router.ok_or(Failure::Dispatch)?;
        let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
        let count = vm
            .total_schedulers
            .load(std::sync::atomic::Ordering::Relaxed);
        if count == 0
            || router.senders.len() != count
            || router.notifies.len() != count
            || router.home >= count
        {
            return Err(Failure::Dispatch);
        }
        // The leased visitor includes the exact caller with no installed heap.
        // Substitute its original active scope once; never query this home again.
        let active_bytes = heap_scope.observation().allocated_backing_bytes;
        let mut bytes = Some(0usize);
        self.context
            .residents
            .visit_residents_with_heap_observation(|_, heap| {
                let allocated = heap.map_or(active_bytes, |heap| heap.allocated_backing_bytes);
                bytes = bytes.and_then(|sum| sum.checked_add(allocated));
            });
        let mut requests = Vec::new();
        let mut waits = Vec::new();
        requests
            .try_reserve_exact(count - 1)
            .map_err(|_| Failure::HolderAllocation)?;
        waits
            .try_reserve_exact(count - 1)
            .map_err(|_| Failure::HolderAllocation)?;
        for home in 0..count {
            if home == router.home {
                continue;
            }
            let (reply, wait) = tokio::sync::oneshot::channel();
            requests.push((
                router.senders[home].clone(),
                router.notifies[home].clone(),
                SubstrateQuery::ProcessHeapAllocatedBytes {
                    domain: self.context.state.identity_domain().clone(),
                    home,
                    reply: reply.into(),
                },
            ));
            waits.push((home, wait));
        }
        let containment = self.prepare_running_process_bif_postpublication_containment()?;
        let future: dreamvm_error::TrapFuture = Box::pin(async move {
            for (home, wait) in waits {
                bytes = match wait.await {
                    Ok(Some((observed, subtotal))) if observed == home => {
                        bytes.and_then(|sum| sum.checked_add(subtotal))
                    }
                    _ => None,
                };
            }
            dreamvm_error::TrapCompletion::Resume(Box::new(SelectedAllocatedAreasResumeRecipe {
                bytes,
            }))
        });
        Ok(RunningSelectedProcessBifSettlement::Trap {
            call,
            future,
            publication: Some(PreparedSelectedProcessBifPublication {
                effect: PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: None,
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: Some(PreparedSelectedProcessBifRelationship::AllocatedAreas {
                        requests,
                    }),
                },
                containment,
            }),
        })
    }

    fn settle_running_selected_procs(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let obs = heap_scope.observation();
        let active_live_words = obs.young_len + obs.old_len;
        let local_snapshots = self
            .context
            .process_snapshots_with_active_heap(Some(active_live_words));

        let Some(router) = self.query_router else {
            let mut snapshots = local_snapshots;
            snapshots.sort_by_key(|snap| pid_sort_key(&snap.pid));
            snapshots.dedup_by(|a, b| a.pid == b.pid);
            let future: dreamvm_error::TrapFuture = Box::pin(async move {
                dreamvm_error::TrapCompletion::Resume(Box::new(SelectedProcsResumeRecipe {
                    snapshots: Some(snapshots),
                }))
            });
            return Ok(RunningSelectedProcessBifSettlement::Trap {
                call,
                future,
                publication: None,
            });
        };

        let Some(vm) = self.vm_registries else {
            return Err(Failure::Dispatch);
        };
        let count = vm
            .total_schedulers
            .load(std::sync::atomic::Ordering::Relaxed);
        if count <= 1
            || router.senders.len() != count
            || router.notifies.len() != count
            || router.home >= count
        {
            let mut snapshots = local_snapshots;
            snapshots.sort_by_key(|snap| pid_sort_key(&snap.pid));
            snapshots.dedup_by(|a, b| a.pid == b.pid);
            let future: dreamvm_error::TrapFuture = Box::pin(async move {
                dreamvm_error::TrapCompletion::Resume(Box::new(SelectedProcsResumeRecipe {
                    snapshots: Some(snapshots),
                }))
            });
            return Ok(RunningSelectedProcessBifSettlement::Trap {
                call,
                future,
                publication: None,
            });
        }

        let mut requests = Vec::new();
        let mut waits = Vec::new();
        requests
            .try_reserve_exact(count - 1)
            .map_err(|_| Failure::HolderAllocation)?;
        waits
            .try_reserve_exact(count - 1)
            .map_err(|_| Failure::HolderAllocation)?;
        for home in 0..count {
            if home == router.home {
                continue;
            }
            let (reply, wait) = tokio::sync::oneshot::channel();
            requests.push((
                router.senders[home].clone(),
                router.notifies[home].clone(),
                SubstrateQuery::ProcessSnapshots {
                    domain: self.context.state.identity_domain().clone(),
                    home,
                    reply: reply.into(),
                },
            ));
            waits.push((home, wait));
        }
        let containment = self.prepare_running_process_bif_postpublication_containment()?;
        let future: dreamvm_error::TrapFuture = Box::pin(async move {
            let mut all_snapshots = local_snapshots;
            for (home, wait) in waits {
                match wait.await {
                    Ok(Some((observed, remote_snapshots))) if observed == home => {
                        all_snapshots.extend(remote_snapshots);
                    }
                    _ => {}
                }
            }
            all_snapshots.sort_by_key(|snap| pid_sort_key(&snap.pid));
            all_snapshots.dedup_by(|a, b| a.pid == b.pid);
            dreamvm_error::TrapCompletion::Resume(Box::new(SelectedProcsResumeRecipe {
                snapshots: Some(all_snapshots),
            }))
        });
        Ok(RunningSelectedProcessBifSettlement::Trap {
            call,
            future,
            publication: Some(PreparedSelectedProcessBifPublication {
                effect: PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: None,
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: Some(PreparedSelectedProcessBifRelationship::Procs { requests }),
                },
                containment,
            }),
        })
    }

    /// Admit the complete scalar owner fanout before trapping and publication.
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact caller roots, provider tables, decoded query and code service join one terminal"
    )]
    pub(crate) fn settle_running_selected_native_info(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        query: dreamvm_process::process_bif::SelectedNativeInfoQuery,
        code_service: dreamvm_interp::CodeServiceHandle,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_process::process_bif::{
            SelectedNativeInfoQuery as Query, SelectedNativeInfoReplyFence,
            SelectedNativeInfoSnapshot,
        };
        match query {
            Query::Continue { snapshot, offset } => {
                let future: dreamvm_error::TrapFuture = Box::pin(async move {
                    dreamvm_error::TrapCompletion::Resume(
                        dreamvm_interp::resume_selected_native_info_page(snapshot, offset, None),
                    )
                });
                Ok(RunningSelectedProcessBifSettlement::Trap {
                    call,
                    future,
                    publication: None,
                })
            }
            Query::Enumerate => {
                let requester = &self
                    .context
                    .residents
                    .current_process()
                    .expect("an active BEAM scope owns its current process")
                    .pid;
                let domain = self.context.state.identity_domain().clone();
                let admitted = (|| -> Result<_, ()> {
                    let targets = self.context.state.try_live_pids().map_err(|_| ())?;
                    let visited = u32::try_from(targets.len()).unwrap_or(u32::MAX);
                    let mut requests = Vec::new();
                    let mut waits = Vec::new();
                    let mut rows = Vec::new();
                    requests.try_reserve_exact(targets.len()).map_err(|_| ())?;
                    waits.try_reserve_exact(targets.len()).map_err(|_| ())?;
                    rows.try_reserve_exact(targets.len()).map_err(|_| ())?;
                    for target in targets {
                        let Some(route) = self
                            .context
                            .state
                            .prepare_resident_delivery_route(&target)?
                        else {
                            continue;
                        };
                        let (fence, wait) = SelectedNativeInfoReplyFence::channel();
                        let reply = self
                            .context
                            .state
                            .prepare_transferable_resident_delivery_route(requester)?
                            .ok_or(())?
                            .prepare_native_info_reply(fence)?;
                        requests.push(route.prepare_native_info_request(reply)?);
                        waits.push(wait);
                    }
                    Ok((requests, waits, rows, visited))
                })();
                let (requests, waits, mut rows, visited) =
                    match admitted {
                        Ok(batch) => batch,
                        Err(()) => return self.settle_running_direct_process_bif(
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
                        ),
                    };
                let containment = self.prepare_running_process_bif_postpublication_containment()?;
                let future: dreamvm_error::TrapFuture = Box::pin(async move {
                    for wait in waits {
                        if let Some(snapshot) = wait.await {
                            rows.push((snapshot.pid, snapshot.type_name));
                        }
                    }
                    let snapshot = dreamvm_resources::Resource::new_unregistered(
                        SelectedNativeInfoSnapshot::new(domain, rows),
                    );
                    dreamvm_error::TrapCompletion::Resume(
                        dreamvm_interp::resume_selected_native_info_page(
                            snapshot,
                            0,
                            Some(visited),
                        ),
                    )
                });
                let effect = PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: None,
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: Some(PreparedSelectedProcessBifRelationship::NativeInfo {
                        requests,
                    }),
                };
                Ok(RunningSelectedProcessBifSettlement::Trap {
                    call,
                    future,
                    publication: Some(PreparedSelectedProcessBifPublication {
                        effect,
                        containment,
                    }),
                })
            }
            Query::Pid(target) => {
                let requester = self.process().pid.clone();
                let admitted = (|| -> Result<_, ()> {
                    let Some(route) = self
                        .context
                        .state
                        .prepare_resident_delivery_route(&target)?
                    else {
                        return Ok(None);
                    };
                    let (fence, wait) = SelectedNativeInfoReplyFence::channel();
                    let reply = self
                        .context
                        .state
                        .prepare_transferable_resident_delivery_route(&requester)?
                        .ok_or(())?
                        .prepare_native_info_reply(fence)?;
                    let request = route.prepare_native_info_request(reply)?;
                    let mut requests = Vec::new();
                    requests.try_reserve_exact(1).map_err(|_| ())?;
                    requests.push(request);
                    Ok(Some((requests, wait)))
                })();
                let admitted =
                    match admitted {
                        Ok(admitted) => admitted,
                        Err(()) => return self.settle_running_direct_process_bif(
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
                        ),
                    };
                let (requests, wait) = match admitted {
                    Some((requests, wait)) => (requests, Some(wait)),
                    None => (Vec::new(), None),
                };
                let containment = self.prepare_running_process_bif_postpublication_containment()?;
                let future: dreamvm_error::TrapFuture = Box::pin(async move {
                    let resident = match wait {
                        Some(wait) => wait.await,
                        None => None,
                    };
                    match resident {
                        Some(resident) => {
                            code_service
                                .submit(
                                    requester,
                                    dreamvm_interp::CodeServiceOperation::NativeInfo(resident),
                                )
                                .await
                        }
                        None => dreamvm_error::TrapCompletion::Resume(
                            dreamvm_interp::resume_selected_native_info_lens(
                                None,
                                dreamvm_interp::SelectedNativeInfoMetadata {
                                    dangling_imports: Vec::new(),
                                    nif_interceptions: Vec::new(),
                                },
                            ),
                        ),
                    }
                });
                let effect = PreparedSelectedProcessBifEffect {
                    monitor_flush_peer: None,
                    request: None,
                    failure_reply: None,
                    pg_request: None,
                    trace_delivered: None,
                    relationship: Some(PreparedSelectedProcessBifRelationship::NativeInfo {
                        requests,
                    }),
                };
                Ok(RunningSelectedProcessBifSettlement::Trap {
                    call,
                    future,
                    publication: Some(PreparedSelectedProcessBifPublication {
                        effect,
                        containment,
                    }),
                })
            }
        }
    }

    /// Install a static capability from the interpreter's compiled authority.
    pub(crate) fn settle_running_selected_system_info_build(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        query: dreamvm_process::process_bif::SelectedSystemInfoQuery,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_process::process_bif::SelectedSystemInfoQuery as Query;
        if let Query::AuxWorkThreads = query {
            use dreamvm_interp::ResidentStatelessBifFailure as Failure;
            let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
            let normal = vm
                .total_schedulers
                .load(std::sync::atomic::Ordering::Relaxed);
            if normal == 0 {
                return Err(Failure::Dispatch);
            }
            let count = normal.checked_add(1).ok_or(Failure::HolderAllocation)?;
            let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
                let value = builder.unsigned_integer(count as u64)?;
                builder.select_result(value)
            })
            .map_err(|error| match error {
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity => {
                    Failure::HolderAllocation
                }
                _ => Failure::TerminalInstall,
            })?;
            let built =
                self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "aux-work-thread-count",
            );
            task.interp
                .finish_direct_process_bif_return_build(call, built.built)?;
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
        if let Query::CpuTopology(query) = query {
            return self.settle_running_selected_cpu_topology(task, heap_scope, call, query);
        }
        if let Query::InternalCpuTopology(query) = query {
            return self
                .settle_running_selected_internal_cpu_topology(task, heap_scope, call, query);
        }
        if let Query::Identity(query) = query {
            let plan = dreamvm_interp::prepare_system_info_identity(query).map_err(|error| {
                use dreamvm_term::RegionSetTermBuildRejection as Rejection;
                match error {
                    Rejection::Allocation | Rejection::Capacity => {
                        dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation
                    }
                    _ => dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall,
                }
            })?;
            let built =
                self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "system-info-identity",
            );
            task.interp
                .finish_direct_process_bif_return_build(call, built.built)?;
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
        if let Query::Host(query) = query {
            let plan = dreamvm_interp::prepare_system_info_host(query).map_err(|error| {
                use dreamvm_term::RegionSetTermBuildRejection as Rejection;
                match error {
                    Rejection::Allocation | Rejection::Capacity => {
                        dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation
                    }
                    _ => dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall,
                }
            })?;
            let built =
                self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "system-info-host",
            );
            task.interp
                .finish_direct_process_bif_return_build(call, built.built)?;
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
        if let Query::Vm(query) = query {
            return self
                .settle_running_selected_system_info_vm(task, heap_scope, port_table, call, query);
        }
        // Resolve in the interpreter crate, whose assertions may differ from
        // this crate's assertions under a custom Cargo profile.
        let capability = match query {
            Query::AuxWorkThreads => unreachable!("auxiliary count settles through its exact VM"),
            Query::BuildType | Query::EmulatorType => dreamvm_interp::compiled_emulator_type(),
            Query::EmulatorFlavor => {
                if self
                    .native_executor
                    .is_some_and(|executor| executor.execution_available())
                {
                    "jit"
                } else {
                    "emu"
                }
            }
            // OTP erl_bif_info.c reports compiled support, independent of
            // how many schedulers are currently online.
            Query::SmpSupport => "true",
            Query::DebugCompiled => {
                if dreamvm_interp::compiled_emulator_type() == "debug" {
                    "true"
                } else {
                    "false"
                }
            }
            Query::LockChecking | Query::LockCounting => "false",
            Query::ConstantPoolSupport => "true",
            Query::BeamJumpTable => "true",
            Query::LiteralTest => "range",
            Query::BreakIgnored => "false",
            Query::EagerCheckIo => "true",
            Query::HaltFlushTimeout => "infinity",
            Query::ModifiedTimingLevel => "undefined",
            Query::HipeArchitecture => "undefined",
            Query::EtsReallocMoves => "false",
            Query::MessageQueueData => "on_heap",
            Query::CpuTopology(_) | Query::InternalCpuTopology(_) => {
                unreachable!("CPU topology settles through its owner")
            }
            Query::Identity(_) => {
                unreachable!("version metadata settles through its prepared plan")
            }
            Query::Host(_) => unreachable!("host metadata settles through its prepared plan"),
            Query::Vm(_) => unreachable!("VM observations settle through their exact owners"),
        };
        let atom = self
            .context
            .state
            .atom_table()
            .intern(capability)
            .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall)?;
        task.interp
            .prepare_direct_process_bif_return_atom(heap_scope, &call, &atom)?;
        task.interp
            .finish_direct_process_bif_return_atom(heap_scope, call, &atom)?;
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Read the calling VM's admitted identities, configuration, and defaults.
    fn settle_running_selected_system_info_vm(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        port_table: &dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        query: dreamvm_process::process_bif::SelectedSystemInfoVmQuery,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::SelectedSystemInfoVmQuery as Query;
        use std::sync::atomic::Ordering;
        if matches!(query, Query::AllocatedAreas) {
            return self.settle_running_selected_allocated_areas(heap_scope, call);
        }
        if matches!(query, Query::Procs) {
            return self.settle_running_selected_procs(heap_scope, call);
        }
        let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
        if matches!(
            query,
            Query::PortCount | Query::PortLimit | Query::DiagnosticInfo
        ) && !port_table
            .identity_domain()
            .same_vm(self.context.state.identity_domain())
        {
            return Err(Failure::Dispatch);
        }
        let scheduler_id = if matches!(query, Query::SchedulerId) {
            let router = self.query_router.ok_or(Failure::Dispatch)?;
            if router.home >= router.senders.len() {
                return Err(Failure::Dispatch);
            }
            Some(router.home + 1)
        } else {
            None
        };
        let dist_buf_busy_limit = if matches!(query, Query::DistBufBusyLimit) {
            Some(
                self.dist_buf_busy_limit
                    .ok_or(Failure::Dispatch)?
                    .load(Ordering::Relaxed),
            )
        } else {
            None
        };
        // The daemon enters the same Tokio runtime for boot and every
        // scheduler drive thread. An embedder supplies its own entered runtime.
        // Observe that actual I/O pool, rather than mirroring the +A setting.
        let thread_pool_size = if matches!(query, Query::ThreadPoolSize) {
            match tokio::runtime::Handle::try_current() {
                Ok(handle) => Some(handle.metrics().num_workers()),
                Err(_) => {
                    // A synchronously driven embedded Scheduler can have no
                    // async I/O runtime at all. Return the existing typed
                    // absence terminal instead of claiming an invented pool.
                    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                        let reason = builder.atom(erly_symbols::Atom::known("notsup"))?;
                        let roles = builder.tuple(&[reason])?;
                        builder.select_result(roles)
                    })
                    .map_err(|_| Failure::HolderAllocation)?;
                    let built = self.build_running_resident_stateless_term(
                        task,
                        heap_scope,
                        plan,
                        Vec::new(),
                    )?;
                    let nil = heap_scope.nil();
                    let mut roles = [nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
                    let unpacked =
                        heap_scope.unpack_built_tuple_into_slice(built.built, &mut roles[..1]);
                    report_running_resident_stateless_build_retirement(
                        built.retirement_incident,
                        "system-info-thread-pool-unavailable",
                    );
                    let _literal_area_admissions =
                        unpacked.map_err(|_| Failure::TerminalInstall)?;
                    let exception =
                        dreamvm_error::ResidentExceptionInstallMetadata::yielding_error()
                            .finish_installed(roles, nil);
                    task.interp
                        .finish_direct_process_bif_exception(call, exception)?;
                    return Ok(RunningSelectedProcessBifSettlement::Continue);
                }
            }
        } else {
            None
        };
        // These are canonical VM counters, not byte-accounting estimates.
        // Capture each once for this diagnostic construction attempt.
        let diagnostic_counts = matches!(query, Query::DiagnosticInfo).then(|| {
            [
                ("process_count", self.context.state.live_set_len() as u64),
                ("atom_count", self.context.state.atom_table().len() as u64),
                ("port_count", port_table.vm_port_count() as u64),
                (
                    "schedulers",
                    vm.total_schedulers.load(Ordering::Relaxed) as u64,
                ),
                (
                    "schedulers_online",
                    vm.online_schedulers.load(Ordering::Relaxed) as u64,
                ),
            ]
        });
        let host_source = match query {
            Query::OsMonotonicTimeSource | Query::OsSystemTimeSource => Some(
                vm.clock
                    .host_time_source(matches!(query, Query::OsMonotonicTimeSource))
                    .map_err(|_| Failure::TerminalInstall)?,
            ),
            _ => None,
        };
        let loaded_bytes = if matches!(query, Query::Loaded) {
            let snapshots = self
                .code_server
                .map(|cs| cs.lock().unwrap().module_snapshot())
                .unwrap_or_default();
            Some(build_loaded_binary(&snapshots))
        } else {
            None
        };
        let dist_bytes = if matches!(query, Query::Dist) {
            Some(build_dist_binary(
                self.context.state.local_node().as_str(),
                vm,
            ))
        } else {
            None
        };
        let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
            let result = match query {
                Query::AllocatedAreas | Query::Procs => {
                    unreachable!("allocated areas and procs retain their owner fanout")
                }
                Query::OsMonotonicTimeSource | Query::OsSystemTimeSource => {
                    let source =
                        host_source.expect("source metadata was qualified before building");
                    let mut pairs = Vec::new();
                    pairs
                        .try_reserve_exact(7)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    let key = builder.atom(erly_symbols::Atom::known("function"))?;
                    let value = builder.atom(erly_symbols::Atom::known(source.function))?;
                    pairs.push(builder.tuple(&[key, value])?);
                    if let Some(id) = source.clock_id {
                        let key = builder.atom(erly_symbols::Atom::known("clock_id"))?;
                        let value = builder.atom(erly_symbols::Atom::known(id))?;
                        pairs.push(builder.tuple(&[key, value])?);
                    }
                    let key = builder.atom(erly_symbols::Atom::known("resolution"))?;
                    let value = builder.unsigned_integer(source.resolution)?;
                    pairs.push(builder.tuple(&[key, value])?);
                    if let Some(resolution) = source.used_resolution {
                        let key = builder.atom(erly_symbols::Atom::known("used_resolution"))?;
                        let value = builder.unsigned_integer(resolution)?;
                        pairs.push(builder.tuple(&[key, value])?);
                        let key = builder.atom(erly_symbols::Atom::known("extended"))?;
                        let value = builder.atom(erly_symbols::Atom::known("no"))?;
                        pairs.push(builder.tuple(&[key, value])?);
                    }
                    let key = builder.atom(erly_symbols::Atom::known("parallel"))?;
                    let value = builder.atom(erly_symbols::Atom::known("yes"))?;
                    pairs.push(builder.tuple(&[key, value])?);
                    let key = builder.atom(erly_symbols::Atom::known("time"))?;
                    let value = builder.signed_integer(source.time_ns)?;
                    pairs.push(builder.tuple(&[key, value])?);
                    selected_introspect_list(builder, &pairs)?
                }
                Query::TimeWarpMode => {
                    builder.atom(erly_symbols::Atom::known(match vm.clock.mode() {
                        dreamvm_timer::TimeWarpMode::No => "no_time_warp",
                        dreamvm_timer::TimeWarpMode::Single => "single_time_warp",
                        dreamvm_timer::TimeWarpMode::Multi => "multi_time_warp",
                    }))?
                }
                Query::TimeOffsetState => {
                    builder.atom(erly_symbols::Atom::known(match vm.clock.offset_state() {
                        dreamvm_timer::TimeOffsetState::Preliminary => "preliminary",
                        dreamvm_timer::TimeOffsetState::Final => "final",
                        dreamvm_timer::TimeOffsetState::Volatile => "volatile",
                    }))?
                }
                Query::TimeCorrection => builder.atom(erly_symbols::Atom::known(
                    if vm.clock.has_time_correction() {
                        "true"
                    } else {
                        "false"
                    },
                ))?,
                Query::DiagnosticInfo => {
                    // OTP break.c::info prints memory and allocator sections;
                    // erl_bif_info.c returns that text as a binary. This scoped
                    // query has no coherent all-home memory snapshot. Preserve
                    // unknown fields instead of labeling a local sum as a VM
                    // total, and use the canonical Rust allocator capability.
                    let text = dreamvm_logging::crashdump::system_info_memory_text(
                        &dreamvm_logging::crashdump::MemoryStats::default(),
                        diagnostic_counts
                            .as_ref()
                            .expect("the diagnostic captured its canonical counters"),
                    );
                    builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(text.into_bytes()))?
                }
                Query::DelayedNodeTableGc => builder.small(60)?,
                Query::TolerantTimeofday => builder.atom(erly_symbols::Atom::known(
                    if vm.clock.has_time_correction()
                        && matches!(
                            vm.clock.offset_state(),
                            dreamvm_timer::TimeOffsetState::Final
                        )
                    {
                        "enabled"
                    } else {
                        "disabled"
                    },
                ))?,
                Query::MultiSchedulingBlockers
                | Query::NormalMultiSchedulingBlockers
                | Query::Taints => builder.nil()?,
                // OTP erl_bif_info.c builds erts_this_node->creation as unsigned.
                Query::DistBufBusyLimit => builder.unsigned_integer(
                    dist_buf_busy_limit
                        .expect("the query borrowed its canonical environment owner"),
                )?,
                Query::Creation => {
                    builder.unsigned_integer(u64::from(vm.node_creation.load(Ordering::Relaxed)))?
                }
                // The scheduler currently has no suspension transition. A
                // system_flag block request does not change its execution mode.
                Query::MultiScheduling => builder.atom(erly_symbols::Atom::known("enabled"))?,
                // Port effects serialize through their exact table owner;
                // the accepted per-port option does not enable parallel work.
                Query::PortParallelism => builder.atom(erly_symbols::Atom::known("false"))?,
                // This composition uses OS scheduler threads and Tokio's
                // enabled network reactor, including kernel event polling.
                Query::Threads | Query::KernelPoll => {
                    builder.atom(erly_symbols::Atom::known("true"))?
                }
                Query::SchedulerBindType => {
                    builder.atom(erly_symbols::Atom::known(vm.scheduler_bindings.policy()))?
                }
                Query::SchedulerBindings => {
                    let count = vm.total_schedulers.load(Ordering::Relaxed);
                    let mut values = Vec::new();
                    values
                        .try_reserve_exact(count)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    vm.scheduler_bindings.with_realized(
                        |slots| -> Result<(), RegionSetTermBuildRejection> {
                            for home in 0..count {
                                values.push(match slots.get(home).copied().flatten() {
                                    Some(core) => builder.unsigned_integer(u64::from(core))?,
                                    None => builder.atom(erly_symbols::Atom::known("unbound"))?,
                                });
                            }
                            Ok(())
                        },
                    )?;
                    builder.tuple(&values)?
                }
                Query::TraceControlWord => {
                    builder.unsigned_integer(u64::from(vm.system_flags.trace_control_word()))?
                }
                Query::SystemLogger => {
                    use dreamvm_bif_erlang::vm_registries::SystemLoggerDestination;
                    match vm.system_flags.system_logger_destination() {
                        SystemLoggerDestination::Registered => {
                            builder.atom(erly_symbols::Atom::known("logger"))?
                        }
                        SystemLoggerDestination::Disabled => {
                            builder.atom(erly_symbols::Atom::known("undefined"))?
                        }
                        SystemLoggerDestination::Pid(pid) => builder.pid(pid)?,
                    }
                }
                Query::EtsAlwaysCompress => builder.atom(erly_symbols::Atom::known("false"))?,
                Query::GarbageCollection
                | Query::FullSweepAfter
                | Query::MinHeapSize
                | Query::MinBinVHeapSize
                | Query::MaxHeapSize => {
                    let defaults = vm.spawn_defaults.get();
                    match query {
                        Query::GarbageCollection => {
                            let pairs = [
                                ("max_heap_size", defaults.max_heap_size as u64),
                                ("min_bin_vheap_size", defaults.min_bin_vheap_size as u64),
                                ("min_heap_size", defaults.min_heap_size as u64),
                                ("fullsweep_after", u64::from(defaults.fullsweep_after)),
                            ];
                            let mut list = builder.nil()?;
                            for (key, value) in pairs.into_iter().rev() {
                                let key = builder.atom(erly_symbols::Atom::known(key))?;
                                let value = builder.unsigned_integer(value)?;
                                let pair = builder.tuple(&[key, value])?;
                                list = builder.cons(pair, list)?;
                            }
                            list
                        }
                        Query::MaxHeapSize => {
                            let size = builder.unsigned_integer(defaults.max_heap_size as u64)?;
                            let kill = builder.atom(erly_symbols::Atom::known(
                                if defaults.max_heap_size_kill {
                                    "true"
                                } else {
                                    "false"
                                },
                            ))?;
                            let logger = builder.atom(erly_symbols::Atom::known(
                                if defaults.max_heap_size_error_logger {
                                    "true"
                                } else {
                                    "false"
                                },
                            ))?;
                            let shared = builder.atom(erly_symbols::Atom::known(
                                if defaults.max_heap_size_include_shared_binaries {
                                    "true"
                                } else {
                                    "false"
                                },
                            ))?;
                            builder.ordered_atom_map(&[
                                (erly_symbols::Atom::known("error_logger"), logger),
                                (erly_symbols::Atom::known("include_shared_binaries"), shared),
                                (erly_symbols::Atom::known("kill"), kill),
                                (erly_symbols::Atom::known("size"), size),
                            ])?
                        }
                        Query::FullSweepAfter | Query::MinHeapSize | Query::MinBinVHeapSize => {
                            let (key, value) = match query {
                                Query::FullSweepAfter => {
                                    ("fullsweep_after", u64::from(defaults.fullsweep_after))
                                }
                                Query::MinHeapSize => {
                                    ("min_heap_size", defaults.min_heap_size as u64)
                                }
                                Query::MinBinVHeapSize => {
                                    ("min_bin_vheap_size", defaults.min_bin_vheap_size as u64)
                                }
                                _ => unreachable!("default tuple query"),
                            };
                            let key = builder.atom(erly_symbols::Atom::known(key))?;
                            let value = builder.unsigned_integer(value)?;
                            builder.tuple(&[key, value])?
                        }
                        _ => unreachable!("spawn default query"),
                    }
                }
                Query::HeapSizes => {
                    let mut list = builder.nil()?;
                    for &sz in dreamvm_gc::heap_sizes_slice().iter().rev() {
                        let val = builder.unsigned_integer(sz as u64)?;
                        list = builder.cons(val, list)?;
                    }
                    list
                }
                Query::SchedulersState => {
                    let total = builder
                        .unsigned_integer(vm.total_schedulers.load(Ordering::Relaxed) as u64)?;
                    let online = builder
                        .unsigned_integer(vm.online_schedulers.load(Ordering::Relaxed) as u64)?;
                    builder.tuple(&[total, online, online])?
                }
                Query::AllSchedulersState => {
                    let normal_tag = builder.atom(erly_symbols::Atom::known("normal"))?;
                    let total = builder
                        .unsigned_integer(vm.total_schedulers.load(Ordering::Relaxed) as u64)?;
                    let online = builder
                        .unsigned_integer(vm.online_schedulers.load(Ordering::Relaxed) as u64)?;
                    let normal_tuple = builder.tuple(&[normal_tag, total, online, online])?;

                    let dirty_cpu_tag = builder.atom(erly_symbols::Atom::known("dirty_cpu"))?;
                    let dirty_cpu_total = builder
                        .unsigned_integer(vm.dirty_cpu_schedulers.load(Ordering::Relaxed) as u64)?;
                    let dirty_cpu_online = builder.unsigned_integer(
                        vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed) as u64,
                    )?;
                    let dirty_cpu_tuple = builder.tuple(&[
                        dirty_cpu_tag,
                        dirty_cpu_total,
                        dirty_cpu_online,
                        dirty_cpu_online,
                    ])?;

                    let dirty_io_tag = builder.atom(erly_symbols::Atom::known("dirty_io"))?;
                    let dirty_io_total = builder
                        .unsigned_integer(vm.dirty_io_schedulers.load(Ordering::Relaxed) as u64)?;
                    let dirty_io_tuple = builder.tuple(&[
                        dirty_io_tag,
                        dirty_io_total,
                        dirty_io_total,
                        dirty_io_total,
                    ])?;

                    let mut list = builder.nil()?;
                    list = builder.cons(dirty_io_tuple, list)?;
                    list = builder.cons(dirty_cpu_tuple, list)?;
                    list = builder.cons(normal_tuple, list)?;
                    list
                }
                Query::SequentialTracer => {
                    let tracer_pid = vm
                        .system_seq_tracer
                        .read()
                        .expect("system seq tracer read lock")
                        .clone();
                    let tracer_term = match tracer_pid {
                        Some(pid) => builder.pid(pid)?,
                        None => builder.atom(erly_symbols::Atom::known("false"))?,
                    };
                    let tag = builder.atom(erly_symbols::Atom::known("sequential_tracer"))?;
                    builder.tuple(&[tag, tracer_term])?
                }
                Query::Loaded => builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(
                    loaded_bytes.expect("loaded bytes captured"),
                ))?,
                Query::Dist => builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(
                    dist_bytes.expect("dist bytes captured"),
                ))?,
                _ => {
                    let value = match query {
                        Query::OutstandingSystemRequestsLimit => {
                            vm.system_flags.outstanding_system_requests_limit() as u64
                        }
                        Query::ContextReductions => u64::try_from(
                            dreamvm_interp::LatencyPolicy::SLOT_BUDGET,
                        )
                        .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        Query::SchedulerId => scheduler_id
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                            as u64,
                        Query::EtsCount(value) | Query::EtsLimit(value) => value,
                        Query::PortCount => port_table.vm_port_count() as u64,
                        Query::PortLimit => u64::from(port_table.max_ports()),
                        Query::ProcessCount => self.context.state.live_set_len() as u64,
                        Query::ProcessLimit => u64::from(self.context.state.max_processes()),
                        Query::AtomCount => self.context.state.atom_table().len() as u64,
                        Query::AtomLimit => self.context.state.atom_table().capacity() as u64,
                        Query::Schedulers => vm.total_schedulers.load(Ordering::Relaxed) as u64,
                        Query::SchedulersOnline => {
                            vm.online_schedulers.load(Ordering::Relaxed) as u64
                        }
                        Query::DirtyCpuSchedulers => {
                            vm.dirty_cpu_schedulers.load(Ordering::Relaxed) as u64
                        }
                        Query::DirtyCpuSchedulersOnline => {
                            vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed) as u64
                        }
                        Query::DirtyIoSchedulers => {
                            vm.dirty_io_schedulers.load(Ordering::Relaxed) as u64
                        }
                        Query::ThreadPoolSize => u64::try_from(
                            thread_pool_size.expect("thread-pool query observed its runtime"),
                        )
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        _ => unreachable!("VM scalar query"),
                    };
                    builder.unsigned_integer(value)?
                }
            };
            builder.select_result(result)
        })
        .map_err(|error| match error {
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity => {
                Failure::HolderAllocation
            }
            _ => Failure::TerminalInstall,
        })?;
        let built =
            self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
        report_running_resident_stateless_build_retirement(
            built.retirement_incident,
            "system-info-vm",
        );
        task.interp
            .finish_direct_process_bif_return_build(call, built.built)?;
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Render existing VM accounting into the exact caller's selected heap.
    pub(crate) fn settle_running_selected_statistics(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        query: dreamvm_process::process_bif::SelectedStatisticsQuery,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::SelectedStatisticsQuery as Query;
        let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
        // Match the exact slot fold without publishing its reductions twice.
        let in_flight = task
            .reduction_accounting
            .current_spent(task.interp.current_slot_reductions());
        let queued = if matches!(
            query,
            Query::RunQueue
                | Query::RunQueues
                | Query::RunQueueLengths { .. }
                | Query::TotalRunQueueLengths { .. }
        ) {
            let snapshot = vm.run_queue_snapshot().ok_or(Failure::Dispatch)?;
            let active = matches!(
                query,
                Query::RunQueueLengths { active: true, .. }
                    | Query::TotalRunQueueLengths { active: true, .. }
            );
            let include_io = matches!(
                query,
                Query::RunQueues
                    | Query::RunQueueLengths { all: true, .. }
                    | Query::TotalRunQueueLengths { all: true, .. }
            );
            let dirty = vm.runtime_metrics.dirty_work_snapshot();
            let mut lengths = Vec::new();
            lengths
                .try_reserve_exact(snapshot.len().saturating_add(2))
                .map_err(|_| Failure::HolderAllocation)?;
            for (length, executing) in snapshot {
                lengths.push(length.saturating_add(u64::from(active && executing)));
            }
            let dirty_len = |count: dreamvm_resources::runtime_metrics::DirtyWorkCounts| {
                count
                    .queued
                    .saturating_add(if active { count.executing } else { 0 })
            };
            lengths.push(dirty_len(dirty[0]));
            if include_io {
                lengths.push(dirty_len(dirty[1]));
            }
            task.interp.charge_resident_yielding_reductions(
                u32::try_from(lengths.len()).unwrap_or(u32::MAX),
            );
            Some(lengths)
        } else {
            None
        };
        let microstates = if matches!(query, Query::MicrostateAccounting) {
            let count = vm
                .total_schedulers
                .load(std::sync::atomic::Ordering::Relaxed);
            let counters = dreamvm_bif_erlang::msacc::settle_live_home_prefixes(vm);
            let mut records = Vec::new();
            records
                .try_reserve_exact(count)
                .map_err(|_| Failure::HolderAllocation)?;
            for id in 1..=count {
                let id = u32::try_from(id).map_err(|_| Failure::Dispatch)?;
                records.push((id, counters.get(&id).copied().unwrap_or_default()));
            }
            task.interp
                .charge_resident_yielding_reductions(u32::try_from(count).unwrap_or(u32::MAX));
            Some(records)
        } else {
            None
        };
        let runtime_available = !matches!(query, Query::Runtime)
            || dreamvm_resources::runtime_metrics::UserCpuScope::charge_current_prefix(
                &vm.runtime_metrics,
            );
        let wall_times = if let Query::SchedulerWallTime { all } = query {
            let rows = dreamvm_bif_erlang::msacc::wall_time_snapshot(vm, all)
                .map_err(|_| Failure::HolderAllocation)?;
            if let Some(rows) = &rows {
                task.interp.charge_resident_yielding_reductions(
                    u32::try_from(rows.len()).unwrap_or(u32::MAX),
                );
            }
            rows
        } else {
            None
        };
        if !runtime_available {
            // Unsupported host thread accounting is an explicit capability
            // refusal, not a fabricated zero or another kind of clock.
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let reason = builder.atom(erly_symbols::Atom::known("notsup"))?;
                let roles = builder.tuple(&[reason])?;
                builder.select_result(roles)
            })
            .map_err(|_| Failure::HolderAllocation)?;
            let built =
                self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
            let nil = heap_scope.nil();
            let mut roles = [nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
            let unpacked = heap_scope.unpack_built_tuple_into_slice(built.built, &mut roles[..1]);
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "statistics-runtime-unavailable",
            );
            let _literal_area_admissions = unpacked.map_err(|_| Failure::TerminalInstall)?;
            let exception = dreamvm_error::ResidentExceptionInstallMetadata::yielding_error()
                .finish_installed(roles, nil);
            task.interp
                .finish_direct_process_bif_exception(call, exception)?;
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
        // Heap replacement can retire resources, so prepare outside the
        // metrics lock. A concurrent baseline change rebuilds this fixed
        // scalar result, without replaying the native call or its effect.
        // Only the exact word publication and baseline commit hold the lock.
        let lane = std::cell::RefCell::new((self, task, heap_scope));
        let prepare = |observation: Option<(u64, u64)>| {
            let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
                if !roots.is_empty() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let result = match query {
                    Query::WallClock
                    | Query::Reductions
                    | Query::ExactReductions
                    | Query::Runtime => {
                        let (total, delta) =
                            observation.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let total = builder.unsigned_integer(total)?;
                        let delta = builder.unsigned_integer(delta)?;
                        builder.tuple(&[total, delta])?
                    }
                    Query::ContextSwitches => {
                        let count =
                            builder.unsigned_integer(vm.runtime_metrics.context_switches())?;
                        let zero = builder.small(0)?;
                        builder.tuple(&[count, zero])?
                    }
                    Query::RunQueue | Query::TotalRunQueueLengths { .. } => {
                        let total = queued
                            .as_ref()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                            .iter()
                            .fold(0_u64, |sum, value| sum.saturating_add(*value));
                        builder.unsigned_integer(total)?
                    }
                    Query::RunQueues | Query::RunQueueLengths { .. } => {
                        let lengths = queued
                            .as_ref()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let mut fields = Vec::new();
                        fields
                            .try_reserve_exact(lengths.len())
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        for length in lengths {
                            fields.push(builder.unsigned_integer(*length)?);
                        }
                        if matches!(query, Query::RunQueues) {
                            builder.tuple(&fields)?
                        } else {
                            let mut list = builder.nil()?;
                            for field in fields.into_iter().rev() {
                                list = builder.cons(field, list)?;
                            }
                            list
                        }
                    }
                    Query::SchedulerWallTime { .. } => {
                        if let Some(rows) = &wall_times {
                            let mut list = builder.nil()?;
                            for &(id, active, total) in rows.iter().rev() {
                                let id = builder.unsigned_integer(u64::from(id))?;
                                let active = builder.unsigned_integer(active)?;
                                let total = builder.unsigned_integer(total)?;
                                let row = builder.tuple(&[id, active, total])?;
                                list = builder.cons(row, list)?;
                            }
                            list
                        } else {
                            builder.atom(erly_symbols::Atom::known("undefined"))?
                        }
                    }
                    Query::MicrostateAccounting => {
                        let records = microstates
                            .as_ref()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let mut list = builder.nil()?;
                        for (id, counters) in records.iter().rev() {
                            let aux = builder.unsigned_integer(counters.aux_ns)?;
                            let emulator = builder.unsigned_integer(counters.emulator_ns)?;
                            let gc = builder.unsigned_integer(counters.gc_ns)?;
                            let other = builder.unsigned_integer(counters.other_ns)?;
                            let sleep = builder.unsigned_integer(counters.sleep_ns)?;
                            let counters = builder.ordered_atom_map(&[
                                (erly_symbols::Atom::known("aux"), aux),
                                (erly_symbols::Atom::known("emulator"), emulator),
                                (erly_symbols::Atom::known("gc"), gc),
                                (erly_symbols::Atom::known("other"), other),
                                (erly_symbols::Atom::known("sleep"), sleep),
                            ])?;
                            let id = builder.unsigned_integer(u64::from(*id))?;
                            let kind = builder.atom(erly_symbols::Atom::known("scheduler"))?;
                            let record = builder.ordered_atom_map(&[
                                (erly_symbols::Atom::known("counters"), counters),
                                (erly_symbols::Atom::known("id"), id),
                                (erly_symbols::Atom::known("type"), kind),
                            ])?;
                            list = builder.cons(record, list)?;
                        }
                        list
                    }
                    Query::GarbageCollection => {
                        let (collections, words) = vm.gc_accounting.totals();
                        let collections = builder.unsigned_integer(collections)?;
                        let words = builder.unsigned_integer(words)?;
                        let zero = builder.small(0)?;
                        builder.tuple(&[collections, words, zero])?
                    }
                    Query::Io => {
                        // OTP 29 io.c counts driver traffic; prim_tty NIF traffic
                        // bypasses those counters, as do file and modern socket NIFs.
                        let (input, output) = vm.io_accounting.totals();
                        let input = builder.unsigned_integer(input)?;
                        let output = builder.unsigned_integer(output)?;
                        let input_key = builder.atom(erly_symbols::Atom::known("input"))?;
                        let output_key = builder.atom(erly_symbols::Atom::known("output"))?;
                        let input = builder.tuple(&[input_key, input])?;
                        let output = builder.tuple(&[output_key, output])?;
                        builder.tuple(&[input, output])?
                    }
                };
                builder.select_result(result)
            })
            .map_err(|error| match error {
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity => {
                    Failure::HolderAllocation
                }
                _ => Failure::TerminalInstall,
            })?;
            let mut lane = lane.borrow_mut();
            let (scope, task, heap_scope) = &mut *lane;
            let built =
                scope.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "statistics",
            );
            Ok::<_, Failure>(built.built)
        };
        let install = |built| {
            lane.borrow_mut()
                .1
                .interp
                .finish_direct_process_bif_return_build(call, built)
        };
        match query {
            Query::WallClock => vm
                .runtime_metrics
                .observe_wall_clock(|value| prepare(Some(value)), install),
            Query::Reductions => vm
                .runtime_metrics
                .observe_reductions(|value| prepare(Some(value)), install),
            Query::ExactReductions => vm.runtime_metrics.observe_exact_reductions(
                in_flight,
                |value| prepare(Some(value)),
                install,
            ),
            Query::Runtime => vm
                .runtime_metrics
                .observe_runtime(|value| prepare(Some(value)), install),
            Query::RunQueue
            | Query::RunQueues
            | Query::RunQueueLengths { .. }
            | Query::TotalRunQueueLengths { .. }
            | Query::SchedulerWallTime { .. }
            | Query::ContextSwitches
            | Query::MicrostateAccounting
            | Query::GarbageCollection
            | Query::Io => install(prepare(None)?),
        }?;
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Normalize one exact retained topology through the sole CPU renderer.
    fn prepare_selected_cpu_topology_plan(
        value: dreamvm_term::OwnedTerm,
        use_detected_when_undefined: bool,
    ) -> Result<PreparedTermBuildPlan, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let normalized = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dreamvm_interp::cpu_topology::validate_cpu_topology(value)
        }));
        let normalized = match normalized {
            Ok(Ok(topology)) => topology,
            Ok(Err(dreamvm_interp::cpu_topology::CpuTopologyValidationFailure::Allocation)) => {
                return Err(Failure::TerminalInstall);
            }
            Ok(Err(_)) => return Err(Failure::Dispatch),
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                return Err(Failure::Dispatch);
            }
        };
        match normalized {
            Some(topology) => topology
                .prepare_term_plan()
                .map_err(|_| Failure::TerminalInstall),
            None if use_detected_when_undefined => dreamvm_interp::prepare_detected_cpu_topology()
                .map_err(|_| Failure::TerminalInstall),
            None => PreparedTermBuildPlan::build(0, |builder, _roots| {
                let value = builder.atom(erly_symbols::Atom::known("undefined"))?;
                builder.select_result(value)
            })
            .map_err(|_| Failure::TerminalInstall),
        }
    }

    /// Read one topology snapshot and install it before advancing the caller.
    fn settle_running_selected_cpu_topology(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        query: dreamvm_process::process_bif::SelectedCpuTopologyQuery,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::SelectedCpuTopologyQuery as Query;
        let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
        let plan = match query {
            Query::Detected => dreamvm_interp::prepare_detected_cpu_topology()
                .map_err(|_| Failure::TerminalInstall)?,
            Query::Used | Query::Defined => Self::prepare_selected_cpu_topology_plan(
                vm.system_flags.cpu_topology_snapshot(),
                matches!(query, Query::Used),
            )?,
        };
        let built =
            self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
        report_running_resident_stateless_build_retirement(
            built.retirement_incident,
            "cpu-topology-read",
        );
        task.interp
            .finish_direct_process_bif_return_build(call, built.built)?;
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Read one internal topology snapshot and install it before advancing the caller.
    fn prepare_selected_internal_cpu_topology_plan(
        value: dreamvm_term::OwnedTerm,
        use_detected_when_undefined: bool,
    ) -> Result<PreparedTermBuildPlan, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let normalized = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dreamvm_interp::cpu_topology::validate_cpu_topology(value)
        }));
        let normalized = match normalized {
            Ok(Ok(topology)) => topology,
            Ok(Err(dreamvm_interp::cpu_topology::CpuTopologyValidationFailure::Allocation)) => {
                return Err(Failure::TerminalInstall);
            }
            Ok(Err(_)) => return Err(Failure::Dispatch),
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                return Err(Failure::Dispatch);
            }
        };
        match normalized {
            Some(topology) => topology
                .prepare_internal_term_plan()
                .map_err(|_| Failure::TerminalInstall),
            None if use_detected_when_undefined => {
                dreamvm_interp::prepare_detected_internal_cpu_topology()
                    .map_err(|_| Failure::TerminalInstall)
            }
            None => PreparedTermBuildPlan::build(0, |builder, _roots| {
                let value = builder.atom(erly_symbols::Atom::known("undefined"))?;
                builder.select_result(value)
            })
            .map_err(|_| Failure::TerminalInstall),
        }
    }

    /// Read one internal topology snapshot and install it before advancing the caller.
    fn settle_running_selected_internal_cpu_topology(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: dreamvm_interp::ResidentProcessBifCall,
        query: dreamvm_process::process_bif::SelectedCpuTopologyQuery,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::SelectedCpuTopologyQuery as Query;
        let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
        let plan = match query {
            Query::Detected => dreamvm_interp::prepare_detected_internal_cpu_topology()
                .map_err(|_| Failure::TerminalInstall)?,
            Query::Used | Query::Defined => Self::prepare_selected_internal_cpu_topology_plan(
                vm.system_flags.cpu_topology_snapshot(),
                matches!(query, Query::Used),
            )?,
        };
        let built =
            self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
        report_running_resident_stateless_build_retirement(
            built.retirement_incident,
            "internal-cpu-topology-read",
        );
        task.interp
            .finish_direct_process_bif_return_build(call, built.built)?;
        Ok(RunningSelectedProcessBifSettlement::Continue)
    }

    /// Admit every home control and the prior return before changing binding policy.
    fn settle_running_selected_scheduler_binding(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        name: Option<erly_symbols::Atom>,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::SchedulerBindingFailure as BindingFailure;
        let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
        loop {
            let setter = vm.system_flags.lock_selected_setter();
            let router = self.query_router.ok_or(Failure::Dispatch)?;
            let count = router.senders.len();
            if router.home >= count
                || router.notifies.len() != count
                || count
                    != vm
                        .total_schedulers
                        .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Err(Failure::Dispatch);
            }
            let unsupported =
                match crate::affinity::probe_binding_support(&vm.scheduler_bindings, router.home) {
                    Ok(()) => false,
                    Err(crate::affinity::BindingApplyFailure::Unsupported) => true,
                    Err(_) => return Err(Failure::HolderAllocation),
                };
            let exception = if unsupported
                && !(vm.scheduler_bindings.policy() == "unbound"
                    && name.as_ref().is_some_and(|name| name.as_str() == "unbound"))
            {
                Some(dreamvm_bif_traits::ExceptionSpec::ErrorName("notsup"))
            } else if name.is_none() {
                Some(dreamvm_bif_traits::ExceptionSpec::Badarg)
            } else {
                None
            };
            if let Some(spec) = exception {
                drop(setter);
                return self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                        terminal: dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                            spec,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                );
            }
            let name = name.as_ref().expect("validated binding atom");
            let prepared = match vm.scheduler_bindings.prepare(name.as_str(), count) {
                Ok(prepared) => prepared,
                Err(BindingFailure::Storage) => return Err(Failure::HolderAllocation),
                Err(_) => {
                    drop(setter);
                    return self.settle_running_direct_process_bif(
                        task,
                        heap_scope,
                        process_table,
                        port_table,
                        call,
                        dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                            terminal:
                                dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                                    spec: dreamvm_bif_traits::ExceptionSpec::Badarg,
                                    value: None,
                                },
                            retained_pins: Vec::new(),
                        },
                        None,
                    );
                }
            };
            let normalized = if name.as_str() == "default_bind" {
                "thread_no_node_processor_spread"
            } else {
                name.as_str()
            };
            let cores = if unsupported {
                Vec::new()
            } else {
                let topology = dreamvm_interp::cpu_topology::validate_cpu_topology(
                    vm.system_flags.cpu_topology_snapshot(),
                );
                let topology = match topology {
                    Ok(Some(topology)) => Some(topology),
                    Ok(None) => dreamvm_interp::cpu_topology::detect(),
                    Err(dreamvm_interp::cpu_topology::CpuTopologyValidationFailure::Allocation) => {
                        return Err(Failure::HolderAllocation);
                    }
                    Err(_) => return Err(Failure::Dispatch),
                };
                let Some(topology) = topology else {
                    drop(setter);
                    return self.settle_running_direct_process_bif(
                        task,
                        heap_scope,
                        process_table,
                        port_table,
                        call,
                        dreamvm_interp::ResidentStatelessBifInvocation::Synchronous {
                            terminal:
                                dreamvm_interp::ResidentStatelessBifStagedTerminal::Exception {
                                    spec: dreamvm_bif_traits::ExceptionSpec::Badarg,
                                    value: None,
                                },
                            retained_pins: Vec::new(),
                        },
                        None,
                    );
                };
                crate::affinity::prepare_bindings(
                    &vm.scheduler_bindings,
                    router.home,
                    normalized,
                    &topology,
                    count,
                )
                .map_err(|_| Failure::HolderAllocation)?
            };
            let mut requests = Vec::new();
            requests
                .try_reserve_exact(cores.len())
                .map_err(|_| Failure::HolderAllocation)?;
            for (home, core) in cores.iter().copied().enumerate() {
                let (reply, _wait) = tokio::sync::oneshot::channel();
                requests.push((
                    router.senders[home].clone(),
                    router.notifies[home].clone(),
                    SubstrateQuery::SchedulerBindChange {
                        domain: self.identity_domain().clone(),
                        home,
                        generation: prepared.generation(),
                        core,
                        reply: reply.into(),
                    },
                ));
            }
            let prepared = prepared.with_requests(cores);
            let prior = prepared.prior();
            let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
                let result = builder.atom(erly_symbols::Atom::known(prior))?;
                builder.select_result(result)
            })
            .map_err(|error| match error {
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity => {
                    Failure::HolderAllocation
                }
                _ => Failure::TerminalInstall,
            })?;
            let containment = self.prepare_running_process_bif_postpublication_containment()?;
            // Heap preparation can retire resources and run callbacks. Recheck the
            // checked policy credit after preparing the prior result without locks.
            drop(setter);
            let built =
                self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
            let _setter = vm.system_flags.lock_selected_setter();
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "scheduler-bind-prior",
            );
            if !vm.scheduler_bindings.is_current(&prepared) {
                let _ = built;
                continue;
            }
            task.interp
                .finish_direct_process_bif_return_build(call, built.built)?;
            if vm.scheduler_bindings.activate(prepared).is_err() {
                return Ok(
                    RunningSelectedProcessBifSettlement::PostpublicationIncident(containment),
                );
            }
            for (sender, notify, request) in requests {
                if sender.send(request).is_err() {
                    tracing::error!(
                        "scheduler binding control home stopped after policy publication"
                    );
                    return Ok(
                        RunningSelectedProcessBifSettlement::PostpublicationIncident(containment),
                    );
                }
                notify.notify_one();
            }
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
    }

    /// Admit the exact previous flag value before publishing its replacement.
    pub(crate) fn settle_running_selected_system_flag(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        port_table: &mut dreamvm_port::PortTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        flag: dreamvm_process::process_bif::SelectedSystemFlag,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::{
            ResidentStatelessBifFailure as Failure, ResidentStatelessBifInvocation,
            ResidentStatelessBifStagedTerminal,
        };
        use dreamvm_process::process_bif::SelectedSystemFlag as Flag;
        use std::sync::atomic::Ordering;

        if let Flag::SchedulerBindType(name) = flag {
            return self.settle_running_selected_scheduler_binding(
                task,
                heap_scope,
                process_table,
                port_table,
                call,
                name,
            );
        }
        if matches!(flag, Flag::ResetSeqTrace) {
            return self.settle_running_selected_seq_trace_reset(
                task,
                heap_scope,
                process_table,
                port_table,
                call,
            );
        }
        let vm = self.vm_registries.ok_or(Failure::Dispatch)?;
        if let Flag::SchedulersOnline(target) = &flag
            && *target != 0
            && *target <= vm.total_schedulers.load(Ordering::Relaxed)
            && let Some(transitions) = self.online_transitions
        {
            task.pending_resident_materialization
                .try_admit()
                .map_err(|_| Failure::HolderAllocation)?;
            let (prepared, completion) = transitions
                .prepare(*target, self.context.state, &task.pid)
                .map_err(|_| Failure::HolderAllocation)?;
            return Ok(RunningSelectedProcessBifSettlement::SchedulerOnline {
                pending: crate::offline_evacuation::PendingSchedulerOnline::new(call, completion),
                prepared,
            });
        }
        if matches!(flag, Flag::TimeOffset) {
            loop {
                let update = vm
                    .clock
                    .prepare_finalize()
                    .map_err(|_| Failure::TerminalInstall)?;
                let prior = update
                    .prior_offset_state()
                    .ok_or(Failure::TerminalInstall)?;
                let name = match prior {
                    dreamvm_timer::TimeOffsetState::Preliminary => "preliminary",
                    dreamvm_timer::TimeOffsetState::Final => "final",
                    dreamvm_timer::TimeOffsetState::Volatile => "volatile",
                };
                let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
                    let prior = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(prior)
                })
                .map_err(|_| Failure::TerminalInstall)?;
                let built =
                    self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
                report_running_resident_stateless_build_retirement(
                    built.retirement_incident,
                    "clock-finalization-prior-value",
                );
                let prepared = prepare_clock_offset_notifications(
                    &mut self.context,
                    vm,
                    update.offset_change(),
                )
                .map_err(|_| Failure::TerminalInstall)?;
                let mut deferred = Vec::new();
                if deferred
                    .try_reserve_exact(prepared.deliveries.len())
                    .is_err()
                {
                    if let Some(incident) = retire_selected_send_values(prepared) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(Failure::TerminalInstall);
                }
                let cohort = vm.clock_monitors.lock();
                if cohort.generation() != prepared.generation {
                    drop(cohort);
                    if let Some(incident) = retire_selected_send_values(prepared) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    continue;
                }
                let clock = match vm.clock.admit(update) {
                    Ok(clock) => clock,
                    Err(rejected) => {
                        drop(cohort);
                        if let Some(incident) = retire_selected_send_values(prepared) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if rejected.reason == dreamvm_timer::ClockError::StaleUpdate {
                            continue;
                        }
                        return Err(Failure::TerminalInstall);
                    }
                };
                if let Err(failure) = task
                    .interp
                    .finish_direct_process_bif_return_build(call, built.built)
                {
                    drop(clock);
                    drop(cohort);
                    if let Some(incident) = retire_selected_send_values(prepared) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(failure);
                }
                clock.commit();
                let mut remaining = prepared.deliveries.into_iter();
                let mut first_incident = None;
                for delivery in remaining.by_ref() {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        dreamvm_process::enqueue_prepared_time_offset_delivery(
                            &mut self.context,
                            delivery,
                        )
                    })) {
                        Ok(delivery) => deferred.push(delivery),
                        Err(incident) => {
                            first_incident = Some(incident);
                            break;
                        }
                    }
                }
                drop(cohort);
                for delivery in deferred {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        delivery.finish(&mut self.context)
                    })) {
                        Ok(Ok(_)) => {}
                        Ok(Err(incident)) | Err(incident) => {
                            retain_first_panic(Err(incident), &mut first_incident);
                        }
                    }
                }
                for delivery in remaining {
                    if let Some(incident) = retire_selected_send_values(delivery) {
                        retain_first_panic(Err(incident), &mut first_incident);
                    }
                }
                if let Some(incident) = first_incident {
                    crate::host_attachment::retire_panic_contained(incident);
                    tracing::error!("time-offset monitor delivery incident contained");
                }
                return Ok(RunningSelectedProcessBifSettlement::Continue);
            }
        }
        let _setter = vm.system_flags.lock_selected_setter();
        let defaults = vm.spawn_defaults.get();
        let total = vm.total_schedulers.load(Ordering::Relaxed);
        let online = vm.online_schedulers.load(Ordering::Relaxed);
        let dirty_total = vm.dirty_cpu_schedulers.load(Ordering::Relaxed);
        let invalid = match &flag {
            Flag::MaxHeapSize { size, .. } => *size != 0 && *size < defaults.min_heap_size,
            Flag::DirtyCpuSchedulersOnline(n) => *n == 0 || *n > dirty_total.min(online),
            Flag::SchedulersOnline(n) => *n == 0 || *n > total,
            Flag::SequentialTracer(Some(pid)) => {
                !vm.system_flags.accepts_system_logger_pid(pid)
                    || !self.context.is_alive_observed(pid)
            }
            _ => false,
        };
        if invalid {
            drop(_setter);
            return self.settle_running_direct_process_bif(
                task,
                heap_scope,
                process_table,
                port_table,
                call,
                ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::Exception {
                        spec: dreamvm_bif_traits::ExceptionSpec::Badarg,
                        value: None,
                    },
                    retained_pins: Vec::new(),
                },
                None,
            );
        }

        if let Flag::CpuTopology { value_argument } = flag {
            drop(_setter);
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let roots = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let next = self
                .with_running_root_inventory(task, x_extent, y_extent, roots, |lease, inventory| {
                    inventory.detach_direct_process_bif_argument(
                        heap_scope,
                        lease,
                        &call,
                        value_argument,
                    )
                })
                .map_err(|_| Failure::RootInventory)??;
            // Validate every authored hierarchy and entity before the prior
            // result or the canonical override can become visible.
            let validation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                dreamvm_interp::cpu_topology::validate_cpu_topology(next.clone())
            }));
            let rejection = match validation {
                Ok(Ok(_)) => None,
                Ok(Err(dreamvm_interp::cpu_topology::CpuTopologyValidationFailure::Badarg)) => {
                    Some(dreamvm_bif_traits::ExceptionSpec::Badarg)
                }
                Ok(Err(dreamvm_interp::cpu_topology::CpuTopologyValidationFailure::Allocation)) => {
                    Some(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
                }
                Ok(Err(_)) => Some(dreamvm_bif_traits::ExceptionSpec::RustPanic),
                Err(payload) => {
                    crate::host_attachment::retire_panic_contained(payload);
                    Some(dreamvm_bif_traits::ExceptionSpec::RustPanic)
                }
            };
            if let Some(spec) = rejection {
                if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(next)))
                {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                return self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::Exception {
                            spec,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                );
            }
            let state = std::cell::RefCell::new((self, task, heap_scope));
            let result = vm.system_flags.commit_cpu_topology_after(
                next,
                |prior| {
                    let plan = Self::prepare_selected_cpu_topology_plan(prior.clone(), true)?;
                    let mut state = state.borrow_mut();
                    let (kernel, task, heap_scope) = &mut *state;
                    let built = kernel.build_running_resident_stateless_term(
                        task,
                        heap_scope,
                        plan,
                        Vec::new(),
                    )?;
                    report_running_resident_stateless_build_retirement(
                        built.retirement_incident,
                        "cpu-topology-prior-value",
                    );
                    Ok(built.built)
                },
                |built| {
                    state
                        .borrow_mut()
                        .1
                        .interp
                        .finish_direct_process_bif_return_build(call, built)
                },
            );
            let displaced = match result {
                Ok(((), displaced)) => displaced,
                Err((failure, incoming)) => {
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incoming)))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(failure);
                }
            };
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }

        if matches!(
            &flag,
            Flag::FullsweepAfter(_)
                | Flag::MinHeapSize(_)
                | Flag::MinBinVheapSize(_)
                | Flag::BacktraceDepth(_)
                | Flag::MaxHeapSize { .. }
        ) {
            drop(_setter);
            enum DefaultFailure {
                Badarg,
                Build(Failure),
            }
            let flag_for_result = flag.clone();
            let return_call = std::cell::RefCell::new(Some(call));
            let state = std::cell::RefCell::new((self, task, heap_scope));
            let result = vm.spawn_defaults.commit_system_flag_after(
                |next| match flag.clone() {
                    Flag::FullsweepAfter(n) => next.fullsweep_after = n,
                    Flag::MinHeapSize(n) => {
                        next.min_heap_size = dreamvm_gc::next_bin_vheap_size_with_floor(n, 0)
                    }
                    Flag::MinBinVheapSize(n) => {
                        next.min_bin_vheap_size = dreamvm_gc::next_bin_vheap_size_with_floor(n, 0)
                    }
                    Flag::BacktraceDepth(n) => next.backtrace_depth = n,
                    Flag::MaxHeapSize {
                        size,
                        kill,
                        error_logger,
                        include_shared_binaries,
                    } => {
                        next.max_heap_size = size;
                        next.max_heap_size_kill = kill;
                        next.max_heap_size_error_logger = error_logger;
                        next.max_heap_size_include_shared_binaries = include_shared_binaries;
                    }
                    _ => unreachable!("only spawn default flags enter the default transaction"),
                },
                |prior| {
                    if let Flag::MaxHeapSize { size, .. } = &flag_for_result
                        && *size != 0
                        && *size < prior.min_heap_size
                    {
                        return Err(DefaultFailure::Badarg);
                    }
                    let prior = prior.clone();
                    let flag_for_result = flag_for_result.clone();
                    let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                        if !roots.is_empty() {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                        let value = match flag_for_result.clone() {
                            Flag::FullsweepAfter(_) => {
                                builder.unsigned_integer(prior.fullsweep_after as u64)?
                            }
                            Flag::MinHeapSize(_) => {
                                builder.unsigned_integer(prior.min_heap_size as u64)?
                            }
                            Flag::MinBinVheapSize(_) => {
                                builder.unsigned_integer(prior.min_bin_vheap_size as u64)?
                            }
                            Flag::BacktraceDepth(_) => {
                                builder.unsigned_integer(prior.backtrace_depth as u64)?
                            }
                            Flag::MaxHeapSize { .. } => {
                                let size = builder.unsigned_integer(prior.max_heap_size as u64)?;
                                let kill = builder.atom(erly_symbols::Atom::known(
                                    if prior.max_heap_size_kill {
                                        "true"
                                    } else {
                                        "false"
                                    },
                                ))?;
                                let logger = builder.atom(erly_symbols::Atom::known(
                                    if prior.max_heap_size_error_logger {
                                        "true"
                                    } else {
                                        "false"
                                    },
                                ))?;
                                let shared = builder.atom(erly_symbols::Atom::known(
                                    if prior.max_heap_size_include_shared_binaries {
                                        "true"
                                    } else {
                                        "false"
                                    },
                                ))?;
                                builder.ordered_atom_map(&[
                                    (erly_symbols::Atom::known("error_logger"), logger),
                                    (erly_symbols::Atom::known("include_shared_binaries"), shared),
                                    (erly_symbols::Atom::known("kill"), kill),
                                    (erly_symbols::Atom::known("size"), size),
                                ])?
                            }
                            _ => unreachable!("only spawn defaults render a default prior value"),
                        };
                        builder.select_result(value)
                    })
                    .map_err(|_| DefaultFailure::Build(Failure::TerminalInstall))?;
                    let mut state = state.borrow_mut();
                    let (kernel, task, heap_scope) = &mut *state;
                    let built = kernel
                        .build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())
                        .map_err(DefaultFailure::Build)?;
                    report_running_resident_stateless_build_retirement(
                        built.retirement_incident,
                        "system-default-prior-value",
                    );
                    Ok(built.built)
                },
                |built| {
                    state
                        .borrow_mut()
                        .1
                        .interp
                        .finish_direct_process_bif_return_build(
                            return_call
                                .borrow_mut()
                                .take()
                                .expect("one admitted default return"),
                            built,
                        )
                        .map_err(DefaultFailure::Build)
                },
            );
            let (kernel, task, heap_scope) = state.into_inner();
            match result {
                Ok(()) => {}
                Err(DefaultFailure::Build(failure)) => return Err(failure),
                Err(DefaultFailure::Badarg) => {
                    return kernel.settle_running_direct_process_bif(
                        task,
                        heap_scope,
                        process_table,
                        port_table,
                        return_call
                            .into_inner()
                            .expect("a refused preparation retains its call"),
                        ResidentStatelessBifInvocation::Synchronous {
                            terminal: ResidentStatelessBifStagedTerminal::Exception {
                                spec: dreamvm_bif_traits::ExceptionSpec::Badarg,
                                value: None,
                            },
                            retained_pins: Vec::new(),
                        },
                        None,
                    );
                }
            }
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }

        if let Flag::TraceControlWord(value) = &flag {
            drop(_setter);
            let state = std::cell::RefCell::new((self, task, heap_scope));
            vm.system_flags.commit_trace_control_word_after(
                *value,
                |prior| {
                    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
                        let value = builder.unsigned_integer(u64::from(prior))?;
                        builder.select_result(value)
                    })
                    .map_err(|_| Failure::TerminalInstall)?;
                    let mut state = state.borrow_mut();
                    let (kernel, task, heap_scope) = &mut *state;
                    let built = kernel.build_running_resident_stateless_term(
                        task,
                        heap_scope,
                        plan,
                        Vec::new(),
                    )?;
                    report_running_resident_stateless_build_retirement(
                        built.retirement_incident,
                        "trace-control-prior-value",
                    );
                    Ok(built.built)
                },
                |built| {
                    let mut state = state.borrow_mut();
                    state
                        .1
                        .interp
                        .finish_direct_process_bif_return_build(call, built)
                },
            )?;
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }

        drop(_setter);
        loop {
            let setter = vm.system_flags.lock_selected_setter();
            let revision = *setter;
            let next_revision = revision.checked_add(1);
            let online = vm.online_schedulers.load(Ordering::Relaxed);
            let invalid = match &flag {
                Flag::DirtyCpuSchedulersOnline(n) => *n == 0 || *n > dirty_total.min(online),
                Flag::SchedulersOnline(n) => *n == 0 || *n > total,
                Flag::SequentialTracer(Some(pid)) => {
                    !vm.system_flags.accepts_system_logger_pid(pid)
                        || !self.context.is_alive_observed(pid)
                }
                _ => false,
            };
            if invalid || next_revision.is_none() {
                drop(setter);
                return self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::Exception {
                            spec: if invalid {
                                dreamvm_bif_traits::ExceptionSpec::Badarg
                            } else {
                                dreamvm_bif_traits::ExceptionSpec::SystemLimit
                            },
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                );
            }
            enum Prior {
                Atom(erly_symbols::Atom),
                Unsigned(u64),
                Pid(dreamvm_term::Pid),
            }
            let boolean = |value| {
                Prior::Atom(erly_symbols::Atom::known(if value {
                    "true"
                } else {
                    "false"
                }))
            };
            let prior = match &flag {
                Flag::FullsweepAfter(_)
                | Flag::MinHeapSize(_)
                | Flag::MinBinVheapSize(_)
                | Flag::BacktraceDepth(_)
                | Flag::MaxHeapSize { .. } => unreachable!("spawn defaults have already settled"),
                Flag::MultiScheduling(result) => Prior::Atom(result.clone()),
                Flag::DirtyCpuSchedulersOnline(_) => {
                    Prior::Unsigned(vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed) as u64)
                }
                Flag::OutstandingSystemRequestsLimit(_) => {
                    Prior::Unsigned(vm.system_flags.outstanding_system_requests_limit() as u64)
                }
                Flag::SchedulersOnline(_) => Prior::Unsigned(online as u64),
                Flag::SchedulerBindType(_) => {
                    unreachable!("binding policy settles through exact home controls")
                }
                Flag::MicrostateAccounting(_) => boolean(vm.msacc_enabled.load(Ordering::Relaxed)),
                Flag::SchedulerWallTime { .. } => {
                    boolean(vm.wall_time_enabled.load(Ordering::Relaxed))
                }
                Flag::SequentialTracer(_) => match vm
                    .system_seq_tracer
                    .read()
                    .expect("sequential tracer lock poisoned")
                    .clone()
                {
                    Some(pid) => Prior::Pid(pid),
                    None => boolean(false),
                },
                Flag::ResetSeqTrace => boolean(true),
                Flag::TraceControlWord(_) => unreachable!("trace control word has already settled"),
                Flag::TimeOffset => {
                    unreachable!("clock finalization uses its original owner transaction")
                }
                Flag::CpuTopology { .. } => {
                    unreachable!("topology uses the canonical owned-value transaction")
                }
            };
            drop(setter);
            let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                if !roots.is_empty() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let value = match prior {
                    Prior::Atom(atom) => builder.atom(atom)?,
                    Prior::Unsigned(n) => builder.unsigned_integer(n)?,
                    Prior::Pid(pid) => builder.pid(pid)?,
                };
                builder.select_result(value)
            })
            .map_err(|_| Failure::TerminalInstall)?;
            let built =
                self.build_running_resident_stateless_term(task, heap_scope, plan, Vec::new())?;
            report_running_resident_stateless_build_retirement(
                built.retirement_incident,
                "system-flag-prior-value",
            );
            let mut setter = vm.system_flags.lock_selected_setter();
            if *setter != revision {
                drop(setter);
                drop(built.built);
                continue;
            }
            if let Flag::SequentialTracer(Some(pid)) = &flag
                && (!vm.system_flags.accepts_system_logger_pid(pid)
                    || !self.context.is_alive_observed(pid))
            {
                drop(setter);
                drop(built.built);
                return self.settle_running_direct_process_bif(
                    task,
                    heap_scope,
                    process_table,
                    port_table,
                    call,
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::Exception {
                            spec: dreamvm_bif_traits::ExceptionSpec::Badarg,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                    None,
                );
            }
            task.interp
                .finish_direct_process_bif_return_build(call, built.built)?;

            // Every fallible validation, allocation, owner import and terminal
            // admission precedes this publication point.
            match flag {
                Flag::FullsweepAfter(_)
                | Flag::MinHeapSize(_)
                | Flag::MinBinVheapSize(_)
                | Flag::BacktraceDepth(_)
                | Flag::MaxHeapSize { .. } => unreachable!("spawn defaults have already settled"),
                Flag::DirtyCpuSchedulersOnline(n) => {
                    vm.dirty_cpu_schedulers_online.store(n, Ordering::Relaxed);
                    vm.runtime_metrics.set_dirty_cpu_online(n);
                }
                Flag::OutstandingSystemRequestsLimit(n) => {
                    vm.system_flags.swap_outstanding_system_requests_limit(n);
                }
                Flag::SchedulersOnline(n) => {
                    let dirty_online = vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed);
                    let total_pct = dirty_total * 100 / total;
                    let online_pct = n * total_pct / online.max(1);
                    let adjusted = (dirty_online * online_pct / 100)
                        .max(1)
                        .min(dirty_total)
                        .min(n);
                    vm.online_schedulers.store(n, Ordering::Relaxed);
                    vm.dirty_cpu_schedulers_online
                        .store(adjusted, Ordering::Relaxed);
                    vm.runtime_metrics.set_dirty_cpu_online(adjusted);
                }
                Flag::SchedulerBindType(_) => {
                    unreachable!("binding policy settles through exact home controls")
                }
                Flag::MicrostateAccounting(state) => {
                    dreamvm_bif_erlang::msacc::set_enabled_on(vm, state);
                }
                Flag::SchedulerWallTime { enable, .. } => {
                    dreamvm_bif_erlang::scheduler_wall_time::set_enabled_on(vm, enable);
                }
                Flag::SequentialTracer(pid) => {
                    *vm.system_seq_tracer
                        .write()
                        .expect("sequential tracer lock poisoned") = pid;
                }
                Flag::ResetSeqTrace => {
                    unreachable!("reset settles through its admitted owner fences")
                }
                Flag::TraceControlWord(_) => unreachable!("trace control word has already settled"),
                Flag::MultiScheduling(_) => {}
                Flag::TimeOffset => unreachable!("clock finalization has already settled"),
                Flag::CpuTopology { .. } => unreachable!("topology has already settled"),
            }
            *setter =
                next_revision.expect("scalar publication revision admitted before preparation");
            drop(setter);
            return Ok(RunningSelectedProcessBifSettlement::Continue);
        }
    }

    /// Complete every selected system-GC reply after the collection has
    /// committed, while the target's running holder still supplies its exact
    /// source-root inventory.
    pub(crate) fn complete_running_selected_system_gc(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<(), ()> {
        if heap_scope.is_encode_fenced() {
            return Err(());
        }
        let pending = self
            .process()
            .prepare_selected_pending_system_gc()
            .map_err(|_| ())?;
        let deliveries = self.prepare_running_selected_system_task_replies(
            task,
            heap_scope,
            &pending,
            std::iter::repeat_n(true, pending.len()),
        )?;
        self.process_mut()
            .commit_selected_pending_system_gc(&pending);
        self.commit_running_selected_system_task_replies(deliveries);
        Ok(())
    }

    /// Complete every selected code-check reply against this exact running
    /// interpreter state before any BEAM instruction executes.
    pub(crate) fn complete_running_selected_system_code_checks(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        code_server: &std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    ) -> Result<SelectedSystemCodeCheckCompletion, ()> {
        if heap_scope.is_encode_fenced() {
            return Err(());
        }
        let pending = self
            .process()
            .prepare_selected_pending_system_code_checks()
            .map_err(|_| ())?;
        let mut internal_modules = self
            .process()
            .prepare_internal_system_code_check_modules()
            .map_err(|_| ())?;
        let mut results = Vec::new();
        results.try_reserve_exact(pending.len()).map_err(|_| ())?;
        let mut internal_results = Vec::new();
        internal_results
            .try_reserve_exact(internal_modules.len())
            .map_err(|_| ())?;
        let mut reductions = 0u32;
        for request in &pending {
            let dreamvm_process::SystemTaskKind::CheckProcessCode { module } = &request.kind else {
                return Err(());
            };
            let old = code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .old_code_scan_identity(module.atom());
            let (result, cost) = match old {
                Some(old) => {
                    let scan = task.scan_process_code(&old);
                    (scan.has_live_frame, scan.reductions)
                }
                None => (false, dreamvm_interp::process_code_lookup_reductions()),
            };
            results.push(result);
            reductions = reductions.saturating_add(cost);
        }
        for (module, _) in &internal_modules {
            let old = code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .old_code_scan_identity(module.atom());
            let (result, cost) = match old {
                Some(old) => {
                    let scan = task.scan_process_code(&old);
                    (scan.has_live_frame, scan.reductions)
                }
                None => (false, dreamvm_interp::process_code_lookup_reductions()),
            };
            internal_results.push(result);
            reductions = reductions.saturating_add(cost);
        }
        let deliveries = self.prepare_running_selected_system_task_replies(
            task,
            heap_scope,
            &pending,
            results.iter().copied(),
        )?;
        let internal = self
            .process_mut()
            .drain_pending_internal_system_code_checks(&mut internal_modules);
        if internal.len() != internal_results.len() {
            return Err(());
        }
        self.process_mut()
            .commit_selected_pending_system_code_checks(&pending);
        let mut first = None;
        let mut internal = internal
            .into_iter()
            .zip(internal_results)
            .zip(
                internal_modules
                    .into_iter()
                    .map(|(_, predecessors)| predecessors),
            )
            .map(|((request, result), predecessors)| (predecessors, request, result))
            .peekable();
        for (public_index, delivery) in deliveries.into_iter().enumerate() {
            while internal
                .peek()
                .is_some_and(|(predecessors, _, _)| *predecessors == public_index)
            {
                let (_, request, result) = internal.next().expect("peeked internal CPC");
                let publication = ResidentCallbackContext::publish_process_liveness_reply(
                    &mut self.context,
                    request.reply,
                    result,
                )
                .map(|_| ());
                retain_first_panic(publication, &mut first);
            }
            if let Some(delivery) = delivery {
                let publication = dreamvm_process::commit_prepared_resident_signal_delivery(
                    &mut self.context,
                    delivery,
                )
                .map(|_| ());
                retain_first_panic(publication, &mut first);
            }
        }
        for (predecessors, request, result) in internal {
            debug_assert_eq!(predecessors, pending.len());
            let publication = ResidentCallbackContext::publish_process_liveness_reply(
                &mut self.context,
                request.reply,
                result,
            )
            .map(|_| ());
            retain_first_panic(publication, &mut first);
        }
        Ok(SelectedSystemCodeCheckCompletion {
            reductions,
            publication_incident: first,
        })
    }

    fn prepare_running_selected_system_task_replies(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: &[dreamvm_process::SelectedPendingSystemTask],
        results: impl ExactSizeIterator<Item = bool>,
    ) -> Result<Vec<Option<dreamvm_process::PreparedResidentSignalDelivery>>, ()> {
        if pending.len() != results.len() {
            return Err(());
        }
        if pending.is_empty() {
            return Ok(Vec::new());
        }
        let mut routes = Vec::new();
        routes.try_reserve_exact(pending.len()).map_err(|_| ())?;
        for request in pending {
            routes.push(
                self.context
                    .state
                    .prepare_resident_delivery_route(&request.requester)
                    .map_err(|_| ())?,
            );
        }
        let mut roots = Vec::new();
        roots.try_reserve_exact(pending.len()).map_err(|_| ())?;
        roots.extend(pending.iter().map(|request| request.request_id));
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let mut detach_retirement = None;
        let request_ids = self
            .with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let detached = heap_scope.detach_owned_term_cohort(
                        term_lease,
                        &roots,
                        &mut detach_retirement,
                    );
                    #[allow(
                        clippy::drop_non_drop,
                        reason = "the complete lexical root proof ends before its resident owners resume access"
                    )]
                    drop(inventory);
                    detached
                },
            );
        if let Some(cancellation) = detach_retirement {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        let request_ids = request_ids.map_err(|_| ())?;
        let _physical_work_performed = request_ids.work_performed;
        let request_ids = request_ids.result.map_err(|_| ())?;
        let mut request_ids = request_ids.into_terms();
        let mut deliveries = Vec::new();
        deliveries
            .try_reserve_exact(pending.len())
            .map_err(|_| ())?;
        for ((request, result), route) in pending.iter().zip(results).zip(routes) {
            let request_id = request_ids.next().ok_or(())?;
            deliveries.push(
                route
                    .map(|route| route.prepare_system_task_reply(request_id, &request.kind, result))
                    .transpose()
                    .map_err(|_| ())?,
            );
        }
        if request_ids.next().is_some() {
            return Err(());
        }
        Ok(deliveries)
    }

    fn commit_running_selected_system_task_replies(
        &mut self,
        deliveries: Vec<Option<dreamvm_process::PreparedResidentSignalDelivery>>,
    ) {
        let mut first = None;
        for delivery in deliveries.into_iter().flatten() {
            let result = dreamvm_process::commit_prepared_resident_signal_delivery(
                &mut self.context,
                delivery,
            )
            .map(|_| ());
            retain_first_panic(result, &mut first);
        }
        if let Some(first) = first {
            std::panic::resume_unwind(first);
        }
    }
}

fn format_atom_ptt(name: &str) -> String {
    fn is_lower(c: char) -> bool {
        let c = c as u32;
        (b'a' as u32..=b'z' as u32).contains(&c) || ((223..=255).contains(&c) && c != 247)
    }
    fn is_upper(c: char) -> bool {
        let c = c as u32;
        (b'A' as u32..=b'Z' as u32).contains(&c) || ((192..=222).contains(&c) && c != 215)
    }
    fn is_alnum(c: char) -> bool {
        c.is_ascii_digit() || is_lower(c) || is_upper(c)
    }

    let need_quote = {
        let mut chars = name.chars();
        match chars.next() {
            None => true,
            Some(first) => !is_lower(first) || chars.any(|c| !is_alnum(c) && c != '_'),
        }
    };
    if !need_quote {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len() + 2);
    out.push('\'');
    for c in name.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\x0C' => out.push_str("\\f"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\x08' => out.push_str("\\b"),
            '\x0B' => out.push_str("\\v"),
            c if (c as u32) < 32 || ((128..=159).contains(&(c as u32))) => {
                out.push('\\');
                out.push_str(&format!("{:03o}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn pid_sort_key(pid: &str) -> (u32, u32, u32) {
    let trimmed = pid.trim_matches(|c| c == '<' || c == '>');
    let mut parts = trimmed.split('.');
    let a: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let b: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let c: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (a, b, c)
}

pub(crate) fn build_procs_binary(snapshots: &[dreamvm_process::ProcessSnapshot]) -> Vec<u8> {
    use std::io::Write;
    let mut buf: Vec<u8> = Vec::with_capacity(snapshots.len() * 256);
    for snap in snapshots {
        let _ = writeln!(buf, "=proc:{}", snap.pid);
        let _ = writeln!(buf, "State: {}", snap.state);
        if let Some(name) = &snap.registered_name {
            let _ = writeln!(buf, "Name: {}", name);
        }
        if let Some(mfa) = &snap.spawned_as {
            let _ = writeln!(buf, "Spawned as: {}", mfa);
        }
        let _ = writeln!(buf, "Message queue length: {}", snap.message_queue_len);
        let _ = writeln!(buf, "Reductions: {}", snap.reductions);
        let _ = writeln!(buf, "Stack+heap: {}", snap.stack_heap_words);
    }
    buf
}

fn build_loaded_binary(snapshots: &[dreamvm_code_server::ModuleSnapshot]) -> Vec<u8> {
    use std::io::Write;
    let cur_total: u64 = snapshots
        .iter()
        .map(|s| s.current_size_bytes.unwrap_or(0))
        .sum();
    let old_total: u64 = snapshots
        .iter()
        .map(|s| s.old_size_bytes.unwrap_or(0))
        .sum();

    let mut buf: Vec<u8> = Vec::with_capacity(snapshots.len() * 32 + 32);
    let _ = writeln!(buf, "Current code: {cur_total}");
    let _ = writeln!(buf, "Old code: {old_total}");
    for s in snapshots {
        if s.current_size_bytes.is_none() && s.old_size_bytes.is_none() {
            continue;
        }
        let cur = s.current_size_bytes.unwrap_or(0);
        let _ = write!(buf, "{} {cur}", format_atom_ptt(&s.name));
        if let Some(old) = s.old_size_bytes {
            let _ = write!(buf, " ({old} old)");
        }
        let _ = writeln!(buf);
    }
    buf
}

fn build_dist_binary(this_node: &str, vm: &dreamvm_bif_erlang::VmRegistries) -> Vec<u8> {
    use std::io::Write;
    let mut buf: Vec<u8> = Vec::with_capacity(64);
    let _ = writeln!(buf, "=node:{}", format_atom_ptt(this_node));
    if this_node == "nonode@nohost" {
        let _ = writeln!(buf, "=no_distribution");
        return buf;
    }
    let peers = dreamvm_bif_erlang::lifecycle::connected_peers_snapshot_on(vm);
    for (name, conn_id) in &peers.visible {
        let _ = writeln!(buf, "=visible_node:{conn_id}");
        let _ = writeln!(buf, "Name: {}", format_atom_ptt(name));
    }
    for (name, conn_id) in &peers.hidden {
        let _ = writeln!(buf, "=hidden_node:{conn_id}");
        let _ = writeln!(buf, "Name: {}", format_atom_ptt(name));
    }
    buf
}
