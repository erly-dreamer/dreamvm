//! Operand, map, writable, record and process-dictionary materialization on the active slot.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Current allocation retry attempt for this Task's receive removal.
    pub(crate) fn receive_removal_service_attempt(&self) -> Option<u8> {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.receive_removal_service_attempt(),
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    /// Retire the receive-removal cutoff after exact commit or contained abort.
    pub(crate) fn complete_receive_removal_service(&mut self) -> bool {
        match &mut self.context.residents {
            ResidentAccess::Current(resident) => resident.complete_receive_removal_service(),
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    /// Detach an already completed BEAM return without rerunning its opcode.
    pub(crate) fn advance_running_completed_return(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        value: dreamvm_term::ExecutionWord,
    ) -> Result<Option<dreamvm_term::OwnedTerm>, dreamvm_interp::ResidentStatelessBifFailure> {
        use crate::root_inventory::{
            RunningResidentCompletedReturnDetachFailure as Failure,
            RunningResidentCompletedReturnDetachOutcome as Outcome,
        };
        if !task.interp.completed_return_installed() {
            task.interp.retain_completed_return(value);
            return Ok(None);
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
                inventory.advance_resident_completed_return_source_detach(heap_scope, lease)
            });
        match progress {
            Ok(Ok(Outcome::Retry { work_charged })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                Ok(None)
            }
            Ok(Ok(Outcome::SourcesReady { work_charged })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                task.interp.take_completed_return_source().map(Some)
            }
            Ok(Err(Failure::Request(failure))) => Err(failure),
            Ok(Err(Failure::Source {
                failure,
                work_charged,
                retry_safe,
            })) => {
                task.interp
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                let _ = failure;
                if retry_safe {
                    Ok(None)
                } else {
                    Err(dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall)
                }
            }
            Err(_) => Ok(None),
        }
    }

    /// Settle one exact selected BEAM `remove_message` transaction.
    ///
    /// Candidate projection has installed the matched word in an interpreter
    /// register for BEAM code, but settlement uses only the scalar mailbox
    /// coordinate. This method prevalidates that unchanged coordinate, detaches
    /// message and live label once under the complete running inventory,
    /// publishes the receive event, and only then
    /// commits the allocation-free mailbox/token/timer transition. A route or
    /// destination-capacity refusal retains only the owned recipe and rootless
    /// removal proof; it never reopens the source heap.
    pub(crate) fn settle_running_resident_receive_removal(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pending: crate::task::PendingResidentReceiveRemoval,
    ) -> RunningResidentMaterialization<
        crate::task::PendingResidentReceiveRemoval,
        dreamvm_interp::ResidentReceiveFailure,
    > {
        use crate::task::PendingResidentReceiveRemoval;
        use dreamvm_interp::ResidentReceiveFailure as Failure;

        let (request, removal, trace) = match pending {
            PendingResidentReceiveRemoval::Unprepared { request } => {
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
                let identity_domain = self.identity_domain().clone();
                let detached = self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        inventory.prepare_exact_resident_receive_removal(
                            &term_context,
                            term_lease,
                            &request,
                            &identity_domain,
                        )
                    },
                );
                let (removal, detached_trace) = match detached {
                    Ok(Ok(detached)) => detached,
                    Ok(Err(
                        crate::root_inventory::RunningResidentReceivePreparationFailure::Candidate(
                            failure,
                        ),
                    )) => return RunningResidentMaterialization::Fatal(failure),
                    Ok(Err(
                        crate::root_inventory::RunningResidentReceivePreparationFailure::Source(
                            dreamvm_process::ResidentReceiveRemovalPreparationFailure::StaleCandidate,
                        ),
                    )) => {
                        return RunningResidentMaterialization::Fatal(Failure::MailboxChanged);
                    }
                    Ok(Err(
                        crate::root_inventory::RunningResidentReceivePreparationFailure::Source(
                            dreamvm_process::ResidentReceiveRemovalPreparationFailure::ColdState(_),
                        ),
                    )) => {
                        return RunningResidentMaterialization::Retry(
                            PendingResidentReceiveRemoval::Unprepared { request },
                        );
                    }
                    Ok(Err(
                        crate::root_inventory::RunningResidentReceivePreparationFailure::Source(
                            dreamvm_process::ResidentReceiveRemovalPreparationFailure::Detach(_),
                        ),
                    ))
                    | Err(_) => {
                        task.interp.abort_resident_receive_candidate();
                        return RunningResidentMaterialization::Fatal(Failure::TraceDetach);
                    }
                };
                let trace = match detached_trace {
                    None => None,
                    Some((message, token)) => {
                        let vm = self
                            .vm_registries
                            .expect("an active selected BEAM receive retains exact VM registries");
                        dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event(
                            vm,
                            &self.process().pid,
                            message,
                            token,
                        )
                        .map(|(tracer, recipe)| {
                            crate::task::PendingResidentReceiveTrace::new(tracer, recipe)
                        })
                    }
                };
                (request, removal, trace)
            }
            PendingResidentReceiveRemoval::Prepared {
                request,
                removal,
                trace,
            } => (request, removal, trace),
        };

        let mut publication_incident = None;
        if let Some(trace) = trace {
            let (tracer, recipe) = trace.into_parts();
            match self.context.state.prepare_resident_delivery_route(&tracer) {
                Ok(Some(route)) => {
                    let delivery = match route.prepare_seq_trace_receive(recipe) {
                        Ok(delivery) => delivery,
                        Err(failure) => {
                            return RunningResidentMaterialization::Retry(
                                PendingResidentReceiveRemoval::Prepared {
                                    request,
                                    removal,
                                    trace: Some(crate::task::PendingResidentReceiveTrace::new(
                                        tracer,
                                        failure.into_recipe(),
                                    )),
                                },
                            );
                        }
                    };
                    publication_incident =
                        dreamvm_process::commit_prepared_resident_signal_delivery(
                            &mut self.context,
                            delivery,
                        )
                        .err();
                }
                Ok(None) => {
                    publication_incident =
                        crate::task::PendingResidentReceiveTrace::new(tracer, recipe)
                            .retire_with_incident();
                }
                Err(()) => {
                    return RunningResidentMaterialization::Retry(
                        PendingResidentReceiveRemoval::Prepared {
                            request,
                            removal,
                            trace: Some(crate::task::PendingResidentReceiveTrace::new(
                                tracer, recipe,
                            )),
                        },
                    );
                }
            }
        }

        self.with_resident_ops(heap_scope, |residents| {
            if let Some(timer) = residents.commit_exact_current_receive_removal(removal) {
                residents.cancel_receive_timer_ref(&timer);
            }
        });
        task.interp.finish_resident_receive_removal(request);
        if let Some(incident) = publication_incident {
            crate::host_attachment::retire_panic_contained(incident);
            return RunningResidentMaterialization::Fatal(Failure::TracePublication);
        }
        RunningResidentMaterialization::Installed
    }

    /// Build one scalar-only scheduler terminal and detach it before any
    /// process-exit publication.
    ///
    /// The semantic plan has no process-value inputs. Its heap commit still
    /// admits the complete running root inventory, and the resulting private
    /// word is detached under the same term-domain lease before it can escape
    /// this method.
    pub(crate) fn build_running_owned_terminal(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<dreamvm_term::OwnedTerm, RunningOwnedTermBuildFailure> {
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let root_map = root_plan
            .terminal_term_build_root_map()
            .map_err(|_| RunningOwnedTermBuildFailure::RootMap)?;
        let atom_table = self.context.state.arc_atom_table();
        self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let mut retained_zero_roots = None;
                let prepared = heap_scope
                    .prepare_term_build(
                        term_lease,
                        plan,
                        root_map,
                        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory
                                .admit(admission)
                                .map_err(|_| RunningOwnedTermBuildFailure::RootInventory)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, RunningOwnedTermBuildFailure>(roots)
                        },
                    )
                    .map_err(|_| RunningOwnedTermBuildFailure::Preparation)?;
                let retained_zero_roots =
                    retained_zero_roots.ok_or(RunningOwnedTermBuildFailure::RootInventory)?;
                let commit = prepared
                    .build()
                    .map_err(|_| RunningOwnedTermBuildFailure::Build)?;
                let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                let mut output = heap_scope.nil();
                built.publish_into(&mut output);
                let detached = heap_scope
                    .detach_owned_term(term_lease, output)
                    .map_err(|_| RunningOwnedTermBuildFailure::Detach)?;
                drop(retained_zero_roots);
                Ok(detached)
            },
        )
        .map_err(|_| RunningOwnedTermBuildFailure::RootInventory)?
    }

    /// Materialize one module operand while retaining the withdrawn run lease.
    ///
    /// Every portable value uses the activated-module batch transaction with
    /// the complete running root inventory, then publishes through the
    /// interpreter's one-shot private cohort partition. The terminal only
    /// marks the holder ready. The same-IP Move consumer performs the reserved
    /// write, advances once, and retires the holder without scheduler fairness.
    pub(crate) fn install_running_operand_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::OperandMaterializationRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::OperandMaterializationRequest,
        dreamvm_interp::OperandMaterializationFailure,
    > {
        use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as PreparationFailure;
        use dreamvm_interp::OperandMaterializationFailure;

        // OTP Move reads activated code data without a reduction bump
        // (emu/instrs.tab). Origin lookup and installation are this selected
        // representation's preparation, not an additional BEAM operation.
        let transaction = (|| {
            let prepared_target = task.interp.prepare_resident_operand_target(&request)?;

            let term_lease = self.context.state.term_domain_lease();
            let reused = heap_scope
                .try_reuse_activated_module_literals(
                    term_lease,
                    1,
                    |index| request.literal_selection(index),
                    |_| {},
                )
                .map_err(|failure| match failure.rejection {
                    dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure => {
                        OperandMaterializationFailure::RootInventory
                    }
                    _ => OperandMaterializationFailure::ActivatedLiteralUnavailable,
                })?;
            if let Some(built) = reused {
                return Ok((prepared_target, built));
            }
            let literals = request
                .prepare_literal_batch(term_lease)
                .map_err(|rejection| match rejection {
                    dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage => {
                        OperandMaterializationFailure::RootInventory
                    }
                    _ => OperandMaterializationFailure::ActivatedLiteralUnavailable,
                })?;
            let literals = match heap_scope.try_install_direct_module_literal_batch(
                term_lease,
                literals,
                |_| {},
            ) {
                Ok(Ok(built)) => return Ok((prepared_target, built)),
                Ok(Err(literals)) => literals,
                Err((literals, _failure)) => {
                    let _retirement_incident = literals.retire_contained();
                    return Err(OperandMaterializationFailure::HeapInstall);
                }
            };

            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let built = self
                .with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope.prepare_same_vm_module_literal_batch_install(
                            term_lease,
                            literals,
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
                                return Err(OperandMaterializationFailure::RootInventory);
                            }
                            Err(PreparationFailure::Literal(_)) => {
                                return Err(
                                    OperandMaterializationFailure::ActivatedLiteralUnavailable,
                                );
                            }
                            Err(PreparationFailure::RootScratchAllocationFailure) => {
                                return Err(OperandMaterializationFailure::RootInventory);
                            }
                            Err(PreparationFailure::TermDomain(_)) => {
                                return Err(OperandMaterializationFailure::HeapInstall);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("a prepared operand transaction admitted its root inventory");
                        let commit = prepared
                            .install()
                            .map_err(|_| OperandMaterializationFailure::HeapInstall)?;
                        let (built, _report, _retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        Ok::<_, OperandMaterializationFailure>(built)
                    },
                )
                .map_err(|_| OperandMaterializationFailure::RootInventory)??;
            Ok::<_, OperandMaterializationFailure>((prepared_target, built))
        })();

        match transaction {
            Ok((prepared_target, built)) => {
                drop(request);
                task.interp
                    .resident_operand_result_partition(prepared_target)
                    .publish(built);
                RunningResidentMaterialization::Installed
            }
            Err(OperandMaterializationFailure::RootInventory) => {
                RunningResidentMaterialization::Retry(request)
            }
            Err(failure) => match task.interp.abort_resident_operand(request) {
                Ok(()) => RunningResidentMaterialization::Fatal(failure),
                Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
            },
        }
    }

    /// Install and project one activated cons under the complete root scope.
    ///
    /// Every destination and the continuation IP were prevalidated before the
    /// request left the interpreter. The scheduler installs the sole activated
    /// root, projects both children into unpublished local slots, then consumes
    /// the prepared target in an infallible register/IP commit. Root-inventory
    /// refusal retains the exact request for a later service slot.
    pub(crate) fn install_running_list_deconstruction(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ListDeconstructionRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::ListDeconstructionRequest,
        dreamvm_interp::ListDeconstructionFailure,
    > {
        use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as PreparationFailure;
        use dreamvm_interp::ListDeconstructionFailure;

        let transaction = (|| {
            let target = task.interp.prepare_list_deconstruction_target(&request)?;
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let built = self
                .with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let literals = request.prepare_literal_batch(term_lease).map_err(
                            |rejection| match rejection {
                                dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage => {
                                    ListDeconstructionFailure::RootInventory
                                }
                                _ => ListDeconstructionFailure::ActivatedLiteralUnavailable,
                            },
                        )?;
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope.prepare_same_vm_module_literal_batch_install(
                            term_lease,
                            literals,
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
                            Err(PreparationFailure::Inventory(_))
                            | Err(PreparationFailure::RootScratchAllocationFailure) => {
                                return Err(ListDeconstructionFailure::RootInventory);
                            }
                            Err(PreparationFailure::Literal(_)) => {
                                return Err(
                                    ListDeconstructionFailure::ActivatedLiteralUnavailable,
                                );
                            }
                            Err(PreparationFailure::TermDomain(_)) => {
                                return Err(ListDeconstructionFailure::HeapInstall);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots.expect(
                            "a prepared list projection admitted its root inventory",
                        );
                        let commit = prepared
                            .install()
                            .map_err(|_| ListDeconstructionFailure::HeapInstall)?;
                        let (built, _report, _retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        Ok::<_, ListDeconstructionFailure>(built)
                    },
                )
                .map_err(|_| ListDeconstructionFailure::RootInventory)??;
            let mut values = built.into_values();
            let built = values
                .next()
                .expect("one activated list projection installs one exact root");
            assert!(
                values.next().is_none(),
                "one activated list projection installs no extra root"
            );
            let mut tail = heap_scope.nil();
            let mut head = heap_scope.nil();
            built.publish_into(&mut tail);
            let projection = heap_scope
                .project_list_cell_into(&mut tail, &mut head)
                .expect("the exact installed activated cons remains projectable");
            assert_eq!(
                projection,
                dreamvm_term::RegionSetResidentListCell::Cons,
                "the exact installed activated cons retains its qualified shape"
            );
            Ok::<_, ListDeconstructionFailure>((target, head, tail))
        })();

        match transaction {
            Ok((target, head, tail)) => {
                drop(request);
                task.interp.finish_list_deconstruction(target, head, tail);
                RunningResidentMaterialization::Installed
            }
            Err(ListDeconstructionFailure::RootInventory) => {
                RunningResidentMaterialization::Retry(request)
            }
            Err(failure) => match task.interp.abort_list_deconstruction(request) {
                Ok(()) => RunningResidentMaterialization::Fatal(failure),
                Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
            },
        }
    }

    /// Install and project one activated tuple child under complete roots.
    ///
    /// Destination and continuation validation precede the heap transaction.
    /// Root-inventory refusal retains the exact request. Once the qualified
    /// literal installs, projection into unpublished scratch and the final
    /// register/IP publication have no failure edge.
    pub(crate) fn install_running_tuple_element_projection(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::TupleElementProjectionRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::TupleElementProjectionRequest,
        dreamvm_interp::TupleElementProjectionFailure,
    > {
        use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as PreparationFailure;
        use dreamvm_interp::TupleElementProjectionFailure;

        let transaction = (|| {
            let target = task
                .interp
                .prepare_tuple_element_projection_target(&request)?;
            let index = request.index();
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let built = self
                .with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let literals = request.prepare_literal_batch(term_lease).map_err(
                            |rejection| match rejection {
                                dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage => {
                                    TupleElementProjectionFailure::RootInventory
                                }
                                _ => TupleElementProjectionFailure::ActivatedLiteralUnavailable,
                            },
                        )?;
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope.prepare_same_vm_module_literal_batch_install(
                            term_lease,
                            literals,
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
                            Err(PreparationFailure::Inventory(_))
                            | Err(PreparationFailure::RootScratchAllocationFailure) => {
                                return Err(TupleElementProjectionFailure::RootInventory);
                            }
                            Err(PreparationFailure::Literal(_)) => {
                                return Err(
                                    TupleElementProjectionFailure::ActivatedLiteralUnavailable,
                                );
                            }
                            Err(PreparationFailure::TermDomain(_)) => {
                                return Err(TupleElementProjectionFailure::HeapInstall);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots.expect(
                            "a prepared tuple projection admitted its root inventory",
                        );
                        let commit = prepared
                            .install()
                            .map_err(|_| TupleElementProjectionFailure::HeapInstall)?;
                        let (built, _report, _retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        Ok::<_, TupleElementProjectionFailure>(built)
                    },
                )
                .map_err(|_| TupleElementProjectionFailure::RootInventory)??;
            let mut values = built.into_values();
            let built = values
                .next()
                .expect("one activated tuple projection installs one exact root");
            assert!(
                values.next().is_none(),
                "one activated tuple projection installs no extra root"
            );
            let mut tuple = heap_scope.nil();
            built.publish_into(&mut tuple);
            let mut value = heap_scope.nil();
            let projected = heap_scope
                .project_tuple_element_into(tuple, index, &mut value)
                .expect("the exact installed activated tuple remains projectable");
            assert!(
                projected,
                "the exact installed activated tuple retains its qualified shape"
            );
            Ok::<_, TupleElementProjectionFailure>((target, value))
        })();

        match transaction {
            Ok((target, value)) => {
                drop(request);
                task.interp.finish_tuple_element_projection(target, value);
                RunningResidentMaterialization::Installed
            }
            Err(TupleElementProjectionFailure::RootInventory) => {
                RunningResidentMaterialization::Retry(request)
            }
            Err(failure) => match task.interp.abort_tuple_element_projection(request) {
                Ok(()) => RunningResidentMaterialization::Fatal(failure),
                Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
            },
        }
    }

    /// Drive one interpreter-owned map-update semantic action.
    #[allow(
        clippy::result_large_err,
        reason = "point refusal preserves the move-only promotion and exact rooted install transaction without another allocation"
    )]
    pub(crate) fn settle_running_map_update(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::MapUpdateSettlementRequest,
    ) -> RunningMapUpdateSettlement {
        use dreamvm_interp::{
            MapUpdateSettlementAction as Action, MapUpdateSettlementFailure as Failure,
            MapUpdateSettlementProgress as Progress,
        };

        let progress = {
            let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
            let lease = self.context.state.term_domain_lease();
            task.interp
                .drive_map_update_settlement(&request, &term_context, lease)
        };
        let action = match progress {
            Ok(Progress::Action(action)) => action,
            Ok(Progress::BoundReached) => return RunningMapUpdateSettlement::Continue,
            Err(Failure::Allocation) => {
                return RunningMapUpdateSettlement::Retry {
                    allocation_retry: true,
                };
            }
            Err(failure) => {
                return match task.interp.abort_map_update_settlement(request) {
                    Ok(()) => RunningMapUpdateSettlement::Fatal(failure),
                    Err(abort) => RunningMapUpdateSettlement::Fatal(abort),
                };
            }
        };
        match action {
            Action::Service { allocation_retry } => {
                // Local non-retry Service steps already ran under this exact
                // lease. Reaching this arm means the reduction budget is gone
                // or allocation must retry at the next Service boundary.
                RunningMapUpdateSettlement::Retry { allocation_retry }
            }
            Action::TakeWrap => {
                use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

                let plan =
                    match dreamvm_term::PreparedTermBuildPlan::build(2, |builder, roots| {
                        let value = builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        let map = builder.existing(roots.get(1).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        let result = builder.tuple(&[value, map])?;
                        builder.select_result(result)
                    }) {
                        Ok(plan) => plan,
                        Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                            return RunningMapUpdateSettlement::Retry {
                                allocation_retry: true,
                            };
                        }
                        Err(_) => {
                            return match task.interp.abort_map_update_settlement(request) {
                                Ok(()) => {
                                    RunningMapUpdateSettlement::Fatal(Failure::InvalidInstruction)
                                }
                                Err(failure) => RunningMapUpdateSettlement::Fatal(failure),
                            };
                        }
                    };
                let local = match task.interp.map_take_result_root_ordinals(&request) {
                    Ok(local) => local,
                    Err(failure) => return RunningMapUpdateSettlement::Fatal(failure),
                };
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let root_map = match root_plan.map_take_term_build_root_map(local) {
                    Ok(root_map) => root_map,
                    Err(crate::root_inventory::MapQueryTermBuildRootMapRejection::Allocation) => {
                        return RunningMapUpdateSettlement::Retry {
                            allocation_retry: true,
                        };
                    }
                    Err(_) => {
                        return match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => RunningMapUpdateSettlement::Fatal(Failure::RootInventory),
                            Err(failure) => RunningMapUpdateSettlement::Fatal(failure),
                        };
                    }
                };
                let atom_table = self.context.state.arc_atom_table();
                let built = self
                    .with_running_root_inventory(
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
                                    let (roots, zero_roots) =
                                        inventory.into_process_region_install_parts();
                                    retained_zero_roots = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        roots,
                                    )
                                },
                            );
                            let prepared = match prepared {
                                Ok(prepared) => prepared,
                                Err(PreparationFailure::RootScratchAllocationFailure)
                                | Err(PreparationFailure::Plan(
                                    dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                )) => return Err(Failure::Allocation),
                                Err(PreparationFailure::Inventory(_)) => {
                                    return Err(Failure::RootInventory);
                                }
                                Err(PreparationFailure::Plan(_))
                                | Err(PreparationFailure::TermDomain(_))
                                | Err(PreparationFailure::Pins(_)) => {
                                    return Err(Failure::InvalidInstruction);
                                }
                            };
                            let retained_zero_roots = retained_zero_roots
                                .expect("a maps:take result admitted its complete inventory");
                            let commit = prepared.build().map_err(|rejection| match rejection {
                                dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                                    Failure::Allocation
                                }
                                _ => Failure::InvalidInstruction,
                            })?;
                            let (built, _objects, _words, retirement_incident) =
                                commit.into_parts();
                            drop(retained_zero_roots);
                            if retirement_incident {
                                return Err(Failure::InvalidInstruction);
                            }
                            Ok::<_, Failure>(built)
                        },
                    )
                    .map_err(|_| Failure::RootInventory)
                    .and_then(core::convert::identity);
                match built {
                    Ok(results) => match task.interp.finish_map_take_wrap(&request, results) {
                        Ok(()) => RunningMapUpdateSettlement::Continue,
                        Err(failure) => RunningMapUpdateSettlement::Fatal(failure),
                    },
                    Err(Failure::Allocation) => RunningMapUpdateSettlement::Retry {
                        allocation_retry: true,
                    },
                    Err(failure) => {
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        RunningMapUpdateSettlement::Fatal(failure)
                    }
                }
            }
            Action::QueryReady => match task.interp.finish_map_update_settlement(&request) {
                Ok(()) => RunningMapUpdateSettlement::Completed,
                Err(failure) => {
                    let failure = match task.interp.abort_map_update_settlement(request) {
                        Ok(()) => failure,
                        Err(abort) => abort,
                    };
                    RunningMapUpdateSettlement::Fatal(failure)
                }
            },
            Action::BadKey | Action::BadMap => {
                match task.interp.settle_map_update_failure(&request) {
                    Ok(dreamvm_interp::MapUpdateFailureSettlement::Branched) => {
                        RunningMapUpdateSettlement::Completed
                    }
                    Ok(dreamvm_interp::MapUpdateFailureSettlement::RetryAllocation) => {
                        RunningMapUpdateSettlement::Retry {
                            allocation_retry: true,
                        }
                    }
                    Ok(dreamvm_interp::MapUpdateFailureSettlement::Exception(exception)) => {
                        match self.install_running_resident_exception_materialization(
                            task, heap_scope, exception,
                        ) {
                            RunningResidentExceptionMaterialization::Installed => {
                                RunningMapUpdateSettlement::Completed
                            }
                            RunningResidentExceptionMaterialization::Retry => {
                                RunningMapUpdateSettlement::Retry {
                                    allocation_retry: true,
                                }
                            }
                            RunningResidentExceptionMaterialization::Fatal(failure) => {
                                RunningMapUpdateSettlement::ExceptionFatal(failure)
                            }
                        }
                    }
                    Err(failure) => {
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        RunningMapUpdateSettlement::Fatal(failure)
                    }
                }
            }
            Action::NeedPointInstall {
                selection,
                current_map_role,
                key_role,
                value_role,
                hash,
                route,
                promotion,
            } => {
                use dreamvm_gc::ProcessRegionMapUpdatePointFailure as PointFailure;
                use dreamvm_term::RegionSetMapUpdatePointRejection as PointRejection;

                enum PointAttempt {
                    Committed(dreamvm_gc::ProcessRegionMapUpdatePointCommit),
                    Retry(Option<dreamvm_term::PreparedMapUpdateFlatPromotion>),
                    Fatal(
                        Failure,
                        Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
                    ),
                }
                fn point_failure<InventoryError>(
                    failure: PointFailure<InventoryError>,
                ) -> PointAttempt {
                    match failure {
                        PointFailure::RootScratchAllocationFailure { promotion }
                        | PointFailure::Prepare {
                            rejection: PointRejection::Allocation,
                            promotion,
                        } => PointAttempt::Retry(promotion),
                        PointFailure::Install(mut failure)
                            if failure.rejection == PointRejection::Allocation =>
                        {
                            PointAttempt::Retry(failure.receipt.take_flat_promotion())
                        }
                        PointFailure::TermDomain { promotion, .. }
                        | PointFailure::Prepare { promotion, .. } => {
                            PointAttempt::Fatal(Failure::StaleRequest, promotion)
                        }
                        PointFailure::Inventory { promotion, .. }
                        | PointFailure::CommitInvariant { promotion } => {
                            PointAttempt::Fatal(Failure::RootInventory, promotion)
                        }
                        PointFailure::Install(mut failure) => PointAttempt::Fatal(
                            Failure::StaleRequest,
                            failure.receipt.take_flat_promotion(),
                        ),
                    }
                }
                let mut promotion_slot = Some(promotion);
                let lease = self.context.state.term_domain_lease();
                let pending = task.interp.take_prepared_map_update_point(&request);
                let local = match pending {
                    Err(failure) => Err(failure),
                    Ok(Some(pending)) if pending.matches_publication(heap_scope, lease) => Ok(Ok(
                        dreamvm_gc::ProcessRegionMapUpdatePointAttempt::NeedsInventory(pending),
                    )),
                    Ok(pending) => {
                        if let Some(mut pending) = pending {
                            // Collection or another publication invalidates only
                            // this point receipt. Recover its original promotion;
                            // do not repeat the already charged semantic work.
                            promotion_slot = Some(pending.take_flat_promotion());
                        }
                        task.interp.with_map_update_point_install_slots(
                            &request,
                            selection,
                            current_map_role,
                            key_role,
                            value_role,
                            hash,
                            route,
                            |current_map, key, value| {
                                heap_scope.try_install_nonmoving_map_update_point(
                                    lease,
                                    request.update_generation(),
                                    current_map,
                                    key,
                                    value,
                                    hash,
                                    route,
                                    promotion_slot
                                        .take()
                                        .expect("one point attempt consumes its promotion once"),
                                )
                            },
                        )
                    }
                };
                let attempt = match local {
                    Err(failure) => PointAttempt::Fatal(
                        failure,
                        promotion_slot
                            .take()
                            .expect("a refused point lender retains its promotion"),
                    ),
                    Ok(Err(failure)) => point_failure(failure),
                    Ok(Ok(dreamvm_gc::ProcessRegionMapUpdatePointAttempt::Committed(commit))) => {
                        PointAttempt::Committed(commit)
                    }
                    Ok(Ok(dreamvm_gc::ProcessRegionMapUpdatePointAttempt::NeedsInventory(
                        pending,
                    ))) => {
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let root_plan = RootCountPlan::running(
                            self.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                            task.parked_apply_task(),
                        );
                        let mut pending_slot = Some(pending);
                        let installed = self.with_running_root_inventory(
                            task,
                            x_extent,
                            y_extent,
                            root_plan,
                            |term_lease, inventory| {
                                inventory.install_prepared_map_update_point(
                                    heap_scope,
                                    term_lease,
                                    pending_slot
                                        .take()
                                        .expect("one point miss consumes its receipt once"),
                                    current_map_role,
                                    key_role,
                                    value_role,
                                )
                            },
                        );
                        match installed {
                            Ok(Ok(commit)) => PointAttempt::Committed(commit),
                            Ok(Err(failure)) => point_failure(failure),
                            Err(_) => PointAttempt::Fatal(
                                Failure::RootInventory,
                                pending_slot
                                    .take()
                                    .expect("a refused outer inventory retains its point receipt")
                                    .take_flat_promotion(),
                            ),
                        }
                    }
                };
                let commit = match attempt {
                    PointAttempt::Committed(commit) => commit,
                    PointAttempt::Retry(promotion) => {
                        if let Some(promotion) = promotion
                            && let Err(failure) = task
                                .interp
                                .restore_map_update_flat_promotion(&request, selection, promotion)
                        {
                            let failure = match task.interp.abort_map_update_settlement(request) {
                                Ok(()) => failure,
                                Err(abort) => abort,
                            };
                            return RunningMapUpdateSettlement::Fatal(failure);
                        }
                        return RunningMapUpdateSettlement::Retry {
                            allocation_retry: true,
                        };
                    }
                    PointAttempt::Fatal(failure, promotion) => {
                        if let Some(promotion) = promotion
                            && let Err(restore) = task
                                .interp
                                .restore_map_update_flat_promotion(&request, selection, promotion)
                        {
                            let restore = match task.interp.abort_map_update_settlement(request) {
                                Ok(()) => restore,
                                Err(abort) => abort,
                            };
                            return RunningMapUpdateSettlement::Fatal(restore);
                        }
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        return RunningMapUpdateSettlement::Fatal(failure);
                    }
                };
                if commit.retirement_incident {
                    let failure = match task.interp.abort_map_update_settlement(request) {
                        Ok(()) => Failure::InvalidInstruction,
                        Err(abort) => abort,
                    };
                    return RunningMapUpdateSettlement::Fatal(failure);
                }
                match task
                    .interp
                    .finish_map_update_point_install(&request, selection)
                {
                    Ok(true) => match task.interp.finish_map_update_settlement(&request) {
                        Ok(()) => RunningMapUpdateSettlement::Completed,
                        Err(failure) => {
                            let failure = match task.interp.abort_map_update_settlement(request) {
                                Ok(()) => failure,
                                Err(abort) => abort,
                            };
                            RunningMapUpdateSettlement::Fatal(failure)
                        }
                    },
                    Ok(false) => RunningMapUpdateSettlement::Continue,
                    Err(failure) => {
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        RunningMapUpdateSettlement::Fatal(failure)
                    }
                }
            }
            Action::NeedPointRemove {
                selection,
                current_map_role,
                key_role,
                hash,
                route,
            } => {
                use dreamvm_gc::ProcessRegionMapUpdatePointFailure as PointFailure;
                use dreamvm_term::RegionSetMapUpdatePointRejection as PointRejection;

                fn complete_failure(
                    failure: PointFailure<core::convert::Infallible>,
                ) -> PointFailure<crate::root_inventory::RootInventoryAdmissionError>
                {
                    match failure {
                        PointFailure::Inventory { rejection, .. } => match rejection {},
                        PointFailure::TermDomain {
                            rejection,
                            promotion,
                        } => PointFailure::TermDomain {
                            rejection,
                            promotion,
                        },
                        PointFailure::Prepare {
                            rejection,
                            promotion,
                        } => PointFailure::Prepare {
                            rejection,
                            promotion,
                        },
                        PointFailure::RootScratchAllocationFailure { promotion } => {
                            PointFailure::RootScratchAllocationFailure { promotion }
                        }
                        PointFailure::CommitInvariant { promotion } => {
                            PointFailure::CommitInvariant { promotion }
                        }
                        PointFailure::Install(failure) => PointFailure::Install(failure),
                    }
                }
                let lease = self.context.state.term_domain_lease();
                let local = task.interp.with_map_remove_point_install_slots(
                    &request,
                    selection,
                    current_map_role,
                    key_role,
                    hash,
                    route,
                    |current_map, key| {
                        heap_scope.try_install_nonmoving_map_remove_point(
                            lease,
                            request.update_generation(),
                            current_map,
                            key,
                            hash,
                            route,
                        )
                    },
                );
                let installed = match local {
                    Err(failure) => {
                        let failure = task
                            .interp
                            .abort_map_update_settlement(request)
                            .err()
                            .unwrap_or(failure);
                        return RunningMapUpdateSettlement::Fatal(failure);
                    }
                    Ok(Err(failure)) => Ok(Err(complete_failure(failure))),
                    Ok(Ok(dreamvm_gc::ProcessRegionMapUpdatePointAttempt::Committed(commit))) => {
                        Ok(Ok(commit))
                    }
                    Ok(Ok(dreamvm_gc::ProcessRegionMapUpdatePointAttempt::NeedsInventory(
                        pending,
                    ))) => {
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let root_plan = RootCountPlan::running(
                            self.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                            task.parked_apply_task(),
                        );
                        let mut pending_slot = Some(pending);
                        let result = self.with_running_root_inventory(
                            task,
                            x_extent,
                            y_extent,
                            root_plan,
                            |term_lease, inventory| {
                                inventory.install_prepared_map_update_point(
                                    heap_scope,
                                    term_lease,
                                    pending_slot
                                        .take()
                                        .expect("one removal miss consumes its receipt"),
                                    current_map_role,
                                    key_role,
                                    key_role,
                                )
                            },
                        );
                        if let Some(pending) = pending_slot
                            && let Some(incident) = retire_selected_send_values(pending)
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                            report_running_resident_stateless_build_retirement(
                                true,
                                "map removal outer inventory refusal",
                            );
                        }
                        result
                    }
                };
                let commit = match installed {
                    Ok(Ok(commit)) => commit,
                    Ok(Err(PointFailure::RootScratchAllocationFailure { .. }))
                    | Ok(Err(PointFailure::Prepare {
                        rejection: PointRejection::Allocation,
                        ..
                    })) => {
                        return RunningMapUpdateSettlement::Retry {
                            allocation_retry: true,
                        };
                    }
                    Ok(Err(PointFailure::Install(failure)))
                        if failure.rejection == PointRejection::Allocation =>
                    {
                        return RunningMapUpdateSettlement::Retry {
                            allocation_retry: true,
                        };
                    }
                    Ok(Err(failure)) => {
                        let failure = match failure {
                            PointFailure::Inventory { .. }
                            | PointFailure::CommitInvariant { .. } => Failure::RootInventory,
                            PointFailure::TermDomain { .. }
                            | PointFailure::Prepare { .. }
                            | PointFailure::Install(_) => Failure::StaleRequest,
                            PointFailure::RootScratchAllocationFailure { .. } => {
                                unreachable!("root scratch allocation settled in the retry arm")
                            }
                        };
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        return RunningMapUpdateSettlement::Fatal(failure);
                    }
                    Err(_) => {
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => Failure::RootInventory,
                            Err(abort) => abort,
                        };
                        return RunningMapUpdateSettlement::Fatal(failure);
                    }
                };
                if commit.retirement_incident {
                    let failure = match task.interp.abort_map_update_settlement(request) {
                        Ok(()) => Failure::InvalidInstruction,
                        Err(abort) => abort,
                    };
                    return RunningMapUpdateSettlement::Fatal(failure);
                }
                match task
                    .interp
                    .finish_map_update_point_install(&request, selection)
                {
                    Ok(true) => match task.interp.finish_map_update_settlement(&request) {
                        Ok(()) => RunningMapUpdateSettlement::Completed,
                        Err(failure) => {
                            let failure = match task.interp.abort_map_update_settlement(request) {
                                Ok(()) => failure,
                                Err(abort) => abort,
                            };
                            RunningMapUpdateSettlement::Fatal(failure)
                        }
                    },
                    Ok(false) => RunningMapUpdateSettlement::Continue,
                    Err(failure) => {
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        RunningMapUpdateSettlement::Fatal(failure)
                    }
                }
            }
            Action::NeedActivatedOperand {
                mut admission,
                literals,
            } => {
                use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as PreparationFailure;
                use dreamvm_term::{
                    ModuleLiteralValueBatchPreparationRejection, RegionSetFragmentInstallRejection,
                };

                enum AttemptFailure {
                    Retry,
                    Fatal(Failure),
                }

                if !admission.begin_fulfillment() {
                    let failure = match task.interp.abort_map_update_settlement(request) {
                        Ok(()) => Failure::StaleRequest,
                        Err(abort) => abort,
                    };
                    return RunningMapUpdateSettlement::Fatal(failure);
                }
                let term_lease = self.context.state.term_domain_lease();
                let nonmoving = heap_scope
                    .try_install_inline_module_literal_batch(term_lease, literals)
                    .and_then(|attempt| match attempt {
                        Ok(built) => Ok(Ok(built)),
                        Err(literals) => heap_scope.try_install_direct_module_literal_batch(
                            term_lease,
                            literals,
                            |work| {
                                task.interp.charge_resident_yielding_reductions(
                                    u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                                );
                            },
                        ),
                    });
                let installed = match nonmoving {
                    Ok(Ok(built)) => {
                        let mut values = built.into_values();
                        let sole = match (values.next(), values.next()) {
                            (Some(built), None) => Ok(built),
                            _ => Err(AttemptFailure::Fatal(Failure::InvalidInstruction)),
                        };
                        Ok(sole)
                    }
                    Err((literals, failure)) => {
                        let retirement_incident = literals.retire_contained();
                        let attempt = if !failure.retirement_incident
                            && !retirement_incident
                            && matches!(
                                failure.rejection,
                                RegionSetFragmentInstallRejection::AllocationFailure
                            ) {
                            AttemptFailure::Retry
                        } else {
                            AttemptFailure::Fatal(Failure::InvalidInstruction)
                        };
                        Ok(Err(attempt))
                    }
                    Ok(Err(literals)) => {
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
                                let prepared = heap_scope.prepare_same_vm_module_literal_batch_install(
                                    term_lease,
                                    literals,
                                    |owner_admission| {
                                        let inventory = inventory.admit(owner_admission)?;
                                        let (roots, zero_roots) =
                                            inventory.into_process_region_install_parts();
                                        retained_zero_roots = Some(zero_roots);
                                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                                    },
                                );
                                let prepared = match prepared {
                                    Ok(prepared) => prepared,
                                    Err(PreparationFailure::RootScratchAllocationFailure)
                                    | Err(PreparationFailure::Literal(
                                        ModuleLiteralValueBatchPreparationRejection::Storage,
                                    )) => return Err(AttemptFailure::Retry),
                                    Err(PreparationFailure::Inventory(_)) => {
                                        return Err(AttemptFailure::Fatal(Failure::RootInventory));
                                    }
                                    Err(
                                        PreparationFailure::Literal(_) | PreparationFailure::TermDomain(_),
                                    ) => {
                                        return Err(AttemptFailure::Fatal(Failure::InvalidInstruction));
                                    }
                                };
                                let retained_zero_roots = retained_zero_roots.expect(
                                    "an activated map-source install admitted its complete inventory",
                                );
                                let commit = prepared.install().map_err(|failure| {
                                    if !failure.retirement_incident
                                        && matches!(
                                            failure.rejection,
                                            RegionSetFragmentInstallRejection::AllocationFailure
                                        )
                                    {
                                        AttemptFailure::Retry
                                    } else {
                                        AttemptFailure::Fatal(Failure::InvalidInstruction)
                                    }
                                })?;
                                let (built, _report, retirement_incident) = commit.into_parts();
                                drop(retained_zero_roots);
                                if retirement_incident {
                                    return Err(AttemptFailure::Fatal(Failure::InvalidInstruction));
                                }
                                let mut values = built.into_values();
                                let built = values
                                    .next()
                                    .ok_or(AttemptFailure::Fatal(Failure::InvalidInstruction))?;
                                if values.next().is_some() {
                                    return Err(AttemptFailure::Fatal(Failure::InvalidInstruction));
                                }
                                Ok::<_, AttemptFailure>(built)
                            },
                        )
                    }
                };
                match installed {
                    Ok(Ok(built)) => match task
                        .interp
                        .finish_map_update_activated_operand_admission(admission, built)
                    {
                        Ok(()) => RunningMapUpdateSettlement::Continue,
                        Err(failure) => {
                            let failure = match task.interp.abort_map_update_settlement(request) {
                                Ok(()) => failure,
                                Err(abort) => abort,
                            };
                            RunningMapUpdateSettlement::Fatal(failure)
                        }
                    },
                    Ok(Err(attempt)) => {
                        admission.restore_unfulfilled();
                        match attempt {
                            AttemptFailure::Retry => match task
                                .interp
                                .cancel_map_update_activated_operand_admission(admission)
                            {
                                Ok(()) => RunningMapUpdateSettlement::Retry {
                                    allocation_retry: true,
                                },
                                Err(failure) => {
                                    let failure =
                                        match task.interp.abort_map_update_settlement(request) {
                                            Ok(()) => failure,
                                            Err(abort) => abort,
                                        };
                                    RunningMapUpdateSettlement::Fatal(failure)
                                }
                            },
                            AttemptFailure::Fatal(failure) => {
                                let failure = match task
                                    .interp
                                    .cancel_map_update_activated_operand_admission(admission)
                                {
                                    Ok(()) => failure,
                                    Err(cancel) => cancel,
                                };
                                let failure = match task.interp.abort_map_update_settlement(request)
                                {
                                    Ok(()) => failure,
                                    Err(abort) => abort,
                                };
                                RunningMapUpdateSettlement::Fatal(failure)
                            }
                        }
                    }
                    Err(_) => {
                        admission.restore_unfulfilled();
                        let failure = match task
                            .interp
                            .cancel_map_update_activated_operand_admission(admission)
                        {
                            Ok(()) => Failure::RootInventory,
                            Err(cancel) => cancel,
                        };
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        RunningMapUpdateSettlement::Fatal(failure)
                    }
                }
            }
            Action::NeedResidentSemanticRoot { mut admission } => {
                let lease = self.context.state.term_domain_lease();
                let fulfilled = task.interp.with_resident_map_update_semantic_root_slots(
                    &request,
                    &mut admission,
                    |generation, source_role, need, source, target| {
                        heap_scope.fulfill_nonmoving_map_update_resident_semantic_root(
                            lease,
                            source,
                            generation,
                            source_role,
                            need,
                            target,
                        )
                    },
                );
                match fulfilled {
                    Ok(Ok(())) => match task
                        .interp
                        .finish_map_update_semantic_root_admission(admission)
                    {
                        Ok(_) => RunningMapUpdateSettlement::Continue,
                        Err(failure) => {
                            let failure = match task.interp.abort_map_update_settlement(request) {
                                Ok(()) => failure,
                                Err(abort) => abort,
                            };
                            RunningMapUpdateSettlement::Fatal(failure)
                        }
                    },
                    Ok(Err(dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                        dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                    ))) => match task
                        .interp
                        .cancel_map_update_semantic_root_admission(admission)
                    {
                        Ok(()) => RunningMapUpdateSettlement::Retry {
                            allocation_retry: true,
                        },
                        Err(failure) => {
                            let failure = match task.interp.abort_map_update_settlement(request) {
                                Ok(()) => failure,
                                Err(abort) => abort,
                            };
                            RunningMapUpdateSettlement::Fatal(failure)
                        }
                    },
                    Ok(Err(fused_failure)) => {
                        let fused_failure = match fused_failure {
                            dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::TermDomain(_)
                            | dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                dreamvm_term::PreparedMapUpdateSemanticPlanRejection::TermDomain(_)
                                | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::MapRoot
                                | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Candidate,
                            ) => Failure::InvalidInstruction,
                            dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Inventory(_)
                            | dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal => {
                                Failure::RootInventory
                            }
                            dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                dreamvm_term::PreparedMapUpdateSemanticPlanRejection::SourceChanged
                                | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::RoleMismatch
                                | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::PlanIdentityMismatch
                                | dreamvm_term::PreparedMapUpdateSemanticPlanRejection::BindingExpired,
                            ) => Failure::StaleRequest,
                            dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                            ) => unreachable!("allocation rejection settled in the retry arm"),
                        };
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => fused_failure,
                            Err(abort) => abort,
                        };
                        RunningMapUpdateSettlement::Fatal(failure)
                    }
                    Err(_) => {
                        let failure = match task.interp.abort_map_update_settlement(request) {
                            Ok(()) => Failure::InvalidInstruction,
                            Err(abort) => abort,
                        };
                        RunningMapUpdateSettlement::Fatal(failure)
                    }
                }
            }
        }
    }

    /// Install and publish the current GetMapElements pair.
    pub(crate) fn install_running_get_map_elements_settlement(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut request: dreamvm_interp::GetMapElementsSettlementRequest,
    ) -> RunningGetMapElementsSettlement {
        use dreamvm_gc::ProcessRegionPersistentMapPairFailure as InstallFailure;
        use dreamvm_interp::{
            GetMapElementsSettlementAction as Action, GetMapElementsSettlementFailure as Failure,
        };

        let action = if let Some(progress) = request.take_prepared_opcode_progress() {
            progress
        } else {
            let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
            let lease = self.context.state.term_domain_lease();
            task.interp
                .start_or_resume_get_map_elements_settlement(&request, &term_context, lease)
        };
        let action = match action {
            Ok(action) => action,
            Err(Failure::Allocation | Failure::RootInventory) => {
                return RunningGetMapElementsSettlement::Retry;
            }
            Err(failure) => {
                return match task.interp.abort_get_map_elements_settlement(request) {
                    Ok(()) => RunningGetMapElementsSettlement::Fatal(failure),
                    Err(abort) => RunningGetMapElementsSettlement::Fatal(abort),
                };
            }
        };
        match action {
            Action::Service { .. } => return RunningGetMapElementsSettlement::Retry,
            Action::Missing => {
                return match task.interp.settle_get_map_elements_failure(&request) {
                    Ok(dreamvm_interp::GetMapElementsFailureSettlement::Branched) => {
                        RunningGetMapElementsSettlement::Installed
                    }
                    Ok(dreamvm_interp::GetMapElementsFailureSettlement::RetryAllocation) => {
                        RunningGetMapElementsSettlement::Retry
                    }
                    Ok(dreamvm_interp::GetMapElementsFailureSettlement::Exception(exception)) => {
                        match self.install_running_resident_exception_materialization(
                            task, heap_scope, exception,
                        ) {
                            RunningResidentExceptionMaterialization::Installed => {
                                RunningGetMapElementsSettlement::Installed
                            }
                            RunningResidentExceptionMaterialization::Retry => {
                                RunningGetMapElementsSettlement::Retry
                            }
                            RunningResidentExceptionMaterialization::Fatal(_) => {
                                RunningGetMapElementsSettlement::Fatal(Failure::HeapInstall)
                            }
                        }
                    }
                    Err(failure) => {
                        let failure = match task.interp.abort_get_map_elements_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        RunningGetMapElementsSettlement::Fatal(failure)
                    }
                };
            }
            Action::NeedResidentSemanticRoot { mut admission } => {
                let term_lease = self.context.state.term_domain_lease();
                let fulfilled = task.interp.with_get_map_elements_semantic_root_slots(
                    &request,
                    &mut admission,
                    |generation, source_role, need, source, target| {
                        heap_scope.fulfill_nonmoving_map_update_resident_semantic_root(
                            term_lease,
                            source,
                            generation,
                            source_role,
                            need,
                            target,
                        )
                    },
                );
                return match fulfilled {
                    Ok(Ok(())) => match task
                        .interp
                        .finish_get_map_elements_semantic_root_admission(admission)
                    {
                        Ok(()) => RunningGetMapElementsSettlement::Installed,
                        Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                    },
                    Ok(Err(dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                        dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                    ))) => match task
                        .interp
                        .cancel_get_map_elements_semantic_root_admission(admission)
                    {
                        Ok(()) => RunningGetMapElementsSettlement::Retry,
                        Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                    },
                    Ok(Err(_)) | Err(_) => {
                        let failure = match task
                            .interp
                            .cancel_get_map_elements_semantic_root_admission(admission)
                        {
                            Ok(()) => Failure::RootInventory,
                            Err(cancel) => cancel,
                        };
                        RunningGetMapElementsSettlement::Fatal(failure)
                    }
                };
            }
            Action::Completed => {
                return match task.interp.finish_has_map_fields_settlement(request) {
                    Ok(()) => RunningGetMapElementsSettlement::Installed,
                    Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                };
            }
            Action::BifBoolean(value) => {
                let atom = match self.context.state.atom_table().intern(if value {
                    "true"
                } else {
                    "false"
                }) {
                    Ok(atom) => atom,
                    Err(_) => {
                        return match task.interp.abort_get_map_elements_settlement(request) {
                            Ok(()) => RunningGetMapElementsSettlement::Fatal(Failure::HeapInstall),
                            Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                        };
                    }
                };
                let result = match heap_scope.atom(&atom) {
                    Ok(result) => result,
                    Err(_) => {
                        return match task.interp.abort_get_map_elements_settlement(request) {
                            Ok(()) => RunningGetMapElementsSettlement::Fatal(Failure::HeapInstall),
                            Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                        };
                    }
                };
                return match task
                    .interp
                    .finish_map_query_bif_boolean_settlement(request, result)
                {
                    Ok(()) => RunningGetMapElementsSettlement::Installed,
                    Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                };
            }
            Action::BifAtom(name) => {
                let atom = match self.context.state.atom_table().intern(name) {
                    Ok(atom) => atom,
                    Err(_) => {
                        return match task.interp.abort_get_map_elements_settlement(request) {
                            Ok(()) => RunningGetMapElementsSettlement::Fatal(Failure::HeapInstall),
                            Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                        };
                    }
                };
                let result = match heap_scope.atom(&atom) {
                    Ok(result) => result,
                    Err(_) => {
                        return match task.interp.abort_get_map_elements_settlement(request) {
                            Ok(()) => RunningGetMapElementsSettlement::Fatal(Failure::HeapInstall),
                            Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                        };
                    }
                };
                return match task
                    .interp
                    .finish_map_query_bif_missing_atom_settlement(request, result)
                {
                    Ok(()) => RunningGetMapElementsSettlement::Installed,
                    Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                };
            }
            Action::BifResidentDefault => {
                return match task
                    .interp
                    .finish_map_query_bif_resident_default_settlement(request)
                {
                    Ok(()) => RunningGetMapElementsSettlement::Installed,
                    Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                };
            }
            Action::BifActivatedDefault { literals } => {
                use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as PreparationFailure;

                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let installed = self
                    .with_running_root_inventory(
                        task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            let mut retained_zero_roots = None;
                            let prepared = heap_scope.prepare_same_vm_module_literal_batch_install(
                                term_lease,
                                literals,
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
                                Err(PreparationFailure::RootScratchAllocationFailure)
                                | Err(PreparationFailure::Literal(
                                    dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage,
                                )) => return Err(Failure::Allocation),
                                Err(PreparationFailure::Inventory(_)) => {
                                    return Err(Failure::RootInventory);
                                }
                                Err(PreparationFailure::Literal(_))
                                | Err(PreparationFailure::TermDomain(_)) => {
                                    return Err(Failure::HeapInstall);
                                }
                            };
                            let retained_zero_roots = retained_zero_roots.expect(
                                "an activated map default admitted its complete inventory",
                            );
                            let commit = prepared.install().map_err(|failure| {
                                if !failure.retirement_incident
                                    && matches!(
                                        failure.rejection,
                                        dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                                    )
                                {
                                    Failure::Allocation
                                } else {
                                    Failure::HeapInstall
                                }
                            })?;
                            let (built, _report, retirement_incident) = commit.into_parts();
                            drop(retained_zero_roots);
                            if retirement_incident {
                                return Err(Failure::HeapInstall);
                            }
                            Ok::<_, Failure>(built)
                        },
                    )
                    .map_err(|_| Failure::RootInventory)
                    .and_then(core::convert::identity);
                return match installed {
                    Ok(results) => match task
                        .interp
                        .finish_map_query_bif_activated_default_settlement(request, results)
                    {
                        Ok(()) => RunningGetMapElementsSettlement::Installed,
                        Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                    },
                    Err(Failure::Allocation) => RunningGetMapElementsSettlement::Retry,
                    Err(failure) => {
                        let failure = match task.interp.abort_get_map_elements_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        RunningGetMapElementsSettlement::Fatal(failure)
                    }
                };
            }
            Action::BifTakeDelete => {
                return match task.interp.bridge_map_take_query(&request) {
                    Ok(()) => RunningGetMapElementsSettlement::Installed,
                    Err(Failure::Allocation) => RunningGetMapElementsSettlement::Retry,
                    Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                };
            }
            Action::BifFindWrap => {
                use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

                let plan = match dreamvm_term::PreparedTermBuildPlan::build(1, |builder, roots| {
                    let value =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                    let result = builder.tuple(&[ok, value])?;
                    builder.select_result(result)
                }) {
                    Ok(plan) => plan,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        return RunningGetMapElementsSettlement::Retry;
                    }
                    Err(_) => {
                        return match task.interp.abort_get_map_elements_settlement(request) {
                            Ok(()) => RunningGetMapElementsSettlement::Fatal(Failure::HeapInstall),
                            Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                        };
                    }
                };
                let local = match task.interp.map_query_bif_find_result_root_ordinal(&request) {
                    Ok(local) => local,
                    Err(failure) => return RunningGetMapElementsSettlement::Fatal(failure),
                };
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                let root_map = match root_plan.map_query_result_term_build_root_map(local) {
                    Ok(root_map) => root_map,
                    Err(crate::root_inventory::MapQueryTermBuildRootMapRejection::Allocation) => {
                        return RunningGetMapElementsSettlement::Retry;
                    }
                    Err(_) => {
                        return match task.interp.abort_get_map_elements_settlement(request) {
                            Ok(()) => {
                                RunningGetMapElementsSettlement::Fatal(Failure::RootInventory)
                            }
                            Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                        };
                    }
                };
                let atom_table = self.context.state.arc_atom_table();
                let built = self
                    .with_running_root_inventory(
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
                                    let (roots, zero_roots) =
                                        inventory.into_process_region_install_parts();
                                    retained_zero_roots = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        roots,
                                    )
                                },
                            );
                            let prepared = match prepared {
                                Ok(prepared) => prepared,
                                Err(PreparationFailure::RootScratchAllocationFailure)
                                | Err(PreparationFailure::Plan(
                                    dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                )) => return Err(Failure::Allocation),
                                Err(PreparationFailure::Inventory(_)) => {
                                    return Err(Failure::RootInventory);
                                }
                                Err(PreparationFailure::Plan(_))
                                | Err(PreparationFailure::TermDomain(_))
                                | Err(PreparationFailure::Pins(_)) => {
                                    return Err(Failure::HeapInstall);
                                }
                            };
                            let retained_zero_roots = retained_zero_roots
                                .expect("a maps:find result admitted its complete inventory");
                            let commit = prepared.build().map_err(|rejection| match rejection {
                                dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                                    Failure::Allocation
                                }
                                _ => Failure::HeapInstall,
                            })?;
                            let (built, _objects, _words, retirement_incident) =
                                commit.into_parts();
                            drop(retained_zero_roots);
                            if retirement_incident {
                                return Err(Failure::HeapInstall);
                            }
                            Ok::<_, Failure>(built)
                        },
                    )
                    .map_err(|_| Failure::RootInventory)
                    .and_then(core::convert::identity);
                return match built {
                    Ok(results) => match task
                        .interp
                        .finish_map_query_bif_find_wrap_settlement(request, results)
                    {
                        Ok(()) => RunningGetMapElementsSettlement::Installed,
                        Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                    },
                    Err(Failure::Allocation) => RunningGetMapElementsSettlement::Retry,
                    Err(failure) => {
                        let failure = match task.interp.abort_get_map_elements_settlement(request) {
                            Ok(()) => failure,
                            Err(abort) => abort,
                        };
                        RunningGetMapElementsSettlement::Fatal(failure)
                    }
                };
            }
            Action::Ready => {}
        }

        let transaction = (|| {
            let selection = task.interp.take_get_map_elements_selection(&request)?;
            let capability = request.lexical_semantic_capability();
            let selection = match heap_scope.try_install_resident_get_map_elements_selection(
                self.context.state.term_domain_lease(),
                selection,
                &capability,
            ) {
                Ok(Ok(results)) => return Ok(results),
                Ok(Err(selection)) => selection,
                Err((selection, failure)) => {
                    // The original batch retires here under the same contained
                    // source-owner contract as the moving installer.
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(selection)))
                        .is_err()
                    {
                        return Err(Failure::HeapInstall);
                    }
                    return Err(match failure.rejection {
                        dreamvm_term::RegionSetPersistentMapPairRejection::Allocation => {
                            Failure::Allocation
                        }
                        _ => Failure::HeapInstall,
                    });
                }
            };
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let atom_table = self.context.state.arc_atom_table();
            let capability = request.lexical_semantic_capability();
            self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let installed = heap_scope.install_get_map_elements_selection(
                        term_lease,
                        selection,
                        &capability,
                        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    );
                    let installed = installed.map_err(|rejection| match rejection {
                        InstallFailure::Inventory(_)
                        | InstallFailure::RootScratchAllocationFailure => Failure::RootInventory,
                        InstallFailure::TermDomain(_) => Failure::HeapInstall,
                        InstallFailure::Install(failure) => match failure.rejection {
                            dreamvm_term::RegionSetPersistentMapPairRejection::Allocation => {
                                Failure::Allocation
                            }
                            dreamvm_term::RegionSetPersistentMapPairRejection::Root { .. } => {
                                Failure::RootInventory
                            }
                            dreamvm_term::RegionSetPersistentMapPairRejection::TermDomain(_)
                            | dreamvm_term::RegionSetPersistentMapPairRejection::MapRoot
                            | dreamvm_term::RegionSetPersistentMapPairRejection::AtomResolution(_)
                            | dreamvm_term::RegionSetPersistentMapPairRejection::AtomIdentity
                            | dreamvm_term::RegionSetPersistentMapPairRejection::Capacity
                            | dreamvm_term::RegionSetPersistentMapPairRejection::InvalidSource
                            | dreamvm_term::RegionSetPersistentMapPairRejection::OwnerStorageInvariant => {
                                Failure::HeapInstall
                            }
                        },
                    })?;
                    drop(retained_zero_roots.expect(
                        "GetMapElements install admitted its complete root inventory",
                    ));
                    Ok::<_, Failure>(installed)
                },
            )
            .map_err(|_| Failure::RootInventory)?
        })();

        match transaction {
            Ok(results) => match task
                .interp
                .finish_get_map_elements_settlement(request, results)
            {
                Ok(()) => RunningGetMapElementsSettlement::Installed,
                Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
            },
            Err(Failure::Allocation | Failure::RootInventory) => {
                match task.interp.retry_get_map_elements_settlement(request) {
                    Ok(()) => RunningGetMapElementsSettlement::Retry,
                    Err(failure) => RunningGetMapElementsSettlement::Fatal(failure),
                }
            }
            Err(failure) => match task.interp.abort_get_map_elements_settlement(request) {
                Ok(()) => RunningGetMapElementsSettlement::Fatal(failure),
                Err(abort) => RunningGetMapElementsSettlement::Fatal(abort),
            },
        }
    }

    /// Commit writable-construction phase one under the exact live inventory.
    ///
    /// Resident append translates its holder-local source ordinal through the
    /// writable category. Fresh and activated construction instead build one
    /// zero-root active writer from the reversible placeholder. Every
    /// prepublication rejection restores the exact payload; success first
    /// publishes the writer into its dedicated holder root and only then
    /// latches copied-bit reductions in the interpreter.
    pub(crate) fn install_running_writable_construction_phase_one(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::WritableConstructionSettlementRequest,
    ) -> RunningWritableConstructionPhaseOne {
        use dreamvm_gc::{
            ProcessRegionModuleLiteralBatchInstallPreparationFailure as LiteralPreparationFailure,
            ProcessRegionTermBuildPreparationFailure as BuildPreparationFailure,
            ProcessRegionWritableAppendPreparationFailure as AppendPreparationFailure,
        };
        use dreamvm_interp::{
            WritableConstructionLeadingAppend as LeadingAppend,
            WritableConstructionSettlementFailure as Failure,
        };

        enum InstallFailure {
            Retry(Failure),
            AppendSystemLimit,
            Fatal(Failure),
        }

        if heap_scope.is_encode_fenced() {
            return RunningWritableConstructionPhaseOne::Retry;
        }
        let prepared = {
            let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
            task.interp
                .prepare_writable_construction_settlement(&terms, request)
        };
        match prepared {
            Ok(dreamvm_interp::WritableConstructionPreparation::Ready) => {}
            Ok(dreamvm_interp::WritableConstructionPreparation::FinalizationReady) => {
                return RunningWritableConstructionPhaseOne::Installed;
            }
            Ok(dreamvm_interp::WritableConstructionPreparation::SemanticFailure) => {
                return RunningWritableConstructionPhaseOne::SemanticFailure;
            }
            Err(Failure::Allocation) => return RunningWritableConstructionPhaseOne::Retry,
            Err(failure) => return RunningWritableConstructionPhaseOne::Fatal(failure),
        }
        let mut phase_one = match task.interp.take_writable_construction_phase_one(request) {
            Ok(phase_one) => phase_one,
            Err(failure) => return RunningWritableConstructionPhaseOne::Fatal(failure),
        };
        let x_extent = request.live();
        let y_extent = task.interp.initialized_y_root_extent();
        let mut fresh_pending = None;
        let fitting = (|| {
            if phase_one.leading_append == LeadingAppend::None {
                let placeholder = phase_one
                    .placeholder
                    .as_ref()
                    .ok_or(InstallFailure::Fatal(Failure::HeapInstall))?;
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
                    if !roots.is_empty() {
                        return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let writer = builder.fresh_writable_from_placeholder(placeholder)?;
                    builder.select_result(writer)
                })
                .map_err(|rejection| match rejection {
                    dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                        InstallFailure::Retry(Failure::Allocation)
                    }
                    _ => InstallFailure::Fatal(Failure::HeapInstall),
                })?;
                // Existing sizing and copied-bit charges remain on the same
                // writable phase-one commit latch. No bounded active precharge
                // is introduced by this fitting attempt.
                let atom_table = self.context.state.atom_table();
                match heap_scope.try_term_tail_build(
                    self.context.state.term_domain_lease(),
                    plan,
                    Vec::new(),
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                ) {
                    Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built)) => {
                        return Ok(Some((built, 0, false)));
                    }
                    Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending)) => {
                        fresh_pending = Some(pending);
                        return Ok(None);
                    }
                    Err(failure) => {
                        let retry = matches!(
                            &failure,
                            dreamvm_gc::ProcessRegionTermTailBuildFailure::Unprepared {
                                failure: BuildPreparationFailure::RootScratchAllocationFailure
                                    | BuildPreparationFailure::Plan(
                                        dreamvm_term::TermBuildPlanPreparationRejection::Allocation
                                    ),
                                ..
                            } | dreamvm_gc::ProcessRegionTermTailBuildFailure::Refused {
                                rejection: dreamvm_term::RegionSetTermBuildRejection::Allocation,
                                ..
                            }
                        );
                        if let Some(incident) = retire_selected_send_values(failure) {
                            crate::host_attachment::retire_panic_contained(incident);
                            return Err(InstallFailure::Fatal(Failure::HeapInstall));
                        }
                        return Err(if retry {
                            InstallFailure::Retry(Failure::Allocation)
                        } else {
                            InstallFailure::Fatal(Failure::HeapInstall)
                        });
                    }
                }
            }
            let LeadingAppend::Resident {
                source_root_ordinal,
                mode,
            } = phase_one.leading_append
            else {
                return Ok(None);
            };
            let pin = task
                .interp
                .pin_writable_construction_append_source(heap_scope, request, source_root_ordinal)
                .map_err(|failure| {
                    if failure == Failure::Allocation {
                        InstallFailure::Retry(failure)
                    } else {
                        InstallFailure::Fatal(failure)
                    }
                })?;
            let tail = phase_one
                .placeholder
                .take()
                .ok_or(InstallFailure::Fatal(Failure::HeapInstall))?;
            match heap_scope.try_active_writable_append(
                self.context.state.term_domain_lease(),
                pin,
                tail,
                mode,
            ) {
                Ok(Ok(commit)) => Ok(Some(commit.into_parts())),
                Ok(Err(tail)) => {
                    phase_one.placeholder = Some(tail);
                    Ok(None)
                }
                Err(failure) => {
                    phase_one.placeholder = Some(failure.tail);
                    Err(match failure.rejection {
                        dreamvm_term::RegionSetWritableAppendRejection::Build(
                            dreamvm_term::RegionSetTermBuildRejection::Allocation,
                        ) => InstallFailure::Retry(Failure::Allocation),
                        dreamvm_term::RegionSetWritableAppendRejection::EncodeFenced => {
                            InstallFailure::Retry(Failure::EncodeFenced)
                        }
                        dreamvm_term::RegionSetWritableAppendRejection::SystemLimit => {
                            InstallFailure::AppendSystemLimit
                        }
                        _ => InstallFailure::Fatal(Failure::HeapInstall),
                    })
                }
            }
        })();
        let installed = match fitting {
            Ok(Some(commit)) => Ok(commit),
            Err(failure) => Err(failure),
            Ok(None) => {
                let root_plan = RootCountPlan::running(
                    self.process(),
                    &task.interp,
                    x_extent,
                    y_extent,
                    task.parked_apply_task(),
                );
                match phase_one.leading_append {
                    LeadingAppend::Resident {
                        source_root_ordinal,
                        mode,
                    } => {
                        let source_root_ordinal = match root_plan
                            .writable_construction_complete_ordinal(source_root_ordinal)
                        {
                            Ok(ordinal) => ordinal,
                            Err(_) => {
                                let failure = task
                                    .interp
                                    .restore_writable_construction_phase_one(request, phase_one)
                                    .err()
                                    .unwrap_or(Failure::RootInventory);
                                return RunningWritableConstructionPhaseOne::Fatal(failure);
                            }
                        };
                        self.with_running_root_inventory(
                            task,
                            x_extent,
                            y_extent,
                            root_plan,
                            |term_lease, inventory| {
                                let mut retained_zero_roots = None;
                                let prepared = heap_scope.prepare_active_writable_append(
                                    term_lease,
                                    source_root_ordinal,
                                    &mut phase_one.placeholder,
                                    mode,
                                    |admission| {
                                        let inventory = inventory.admit(admission)?;
                                        let (roots, zero_roots) =
                                            inventory.into_process_region_install_parts();
                                        retained_zero_roots = Some(zero_roots);
                                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                            roots,
                                        )
                                    },
                                );
                                let prepared = match prepared {
                                    Ok(prepared) => prepared,
                                    Err(AppendPreparationFailure::Inventory(_)) => {
                                        return Err(InstallFailure::Fatal(Failure::RootInventory));
                                    }
                                    Err(AppendPreparationFailure::EncodeFenced) => {
                                        return Err(InstallFailure::Retry(Failure::EncodeFenced));
                                    }
                                    Err(AppendPreparationFailure::RootScratchAllocationFailure) => {
                                        return Err(InstallFailure::Retry(Failure::Allocation));
                                    }
                                    Err(AppendPreparationFailure::TermDomain(_))
                                    | Err(AppendPreparationFailure::SourceOrdinal)
                                    | Err(AppendPreparationFailure::MissingPayload) => {
                                        return Err(InstallFailure::Fatal(Failure::HeapInstall));
                                    }
                                };
                                let retained_zero_roots = retained_zero_roots.expect(
                                    "writable append preparation admitted its complete inventory",
                                );
                                let commit = match prepared.install() {
                                    Ok(commit) => commit,
                                    Err(failure) => {
                                        phase_one.placeholder = Some(failure.tail);
                                        return Err(match failure.rejection {
                                            dreamvm_term::RegionSetWritableAppendRejection::Build(
                                                dreamvm_term::RegionSetTermBuildRejection::Allocation,
                                            ) => InstallFailure::Retry(Failure::Allocation),
                                            dreamvm_term::RegionSetWritableAppendRejection::EncodeFenced => {
                                                InstallFailure::Retry(Failure::EncodeFenced)
                                            }
                                            dreamvm_term::RegionSetWritableAppendRejection::SystemLimit => {
                                                InstallFailure::AppendSystemLimit
                                            }
                                            _ => InstallFailure::Fatal(Failure::HeapInstall),
                                        });
                                    }
                                };
                                drop(retained_zero_roots);
                                Ok::<_, InstallFailure>(commit.into_parts())
                            },
                        )
                        .map_err(|_| InstallFailure::Fatal(Failure::RootInventory))
                        .and_then(core::convert::identity)
                    }
                    LeadingAppend::Activated {
                        mode: dreamvm_term::RegionSetWritableAppendMode::Checked,
                    } if phase_one.tail_bits == 0 => {
                        let Some(source) = phase_one.activated_source.as_ref() else {
                            let failure = task
                                .interp
                                .restore_writable_construction_phase_one(request, phase_one)
                                .err()
                                .unwrap_or(Failure::StaleRequest);
                            return RunningWritableConstructionPhaseOne::Fatal(failure);
                        };
                        self.with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let literals = source.prepare_literal_batch(term_lease).map_err(
                            |rejection| match rejection {
                                dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage => {
                                    InstallFailure::Retry(Failure::Allocation)
                                }
                                _ => InstallFailure::Fatal(Failure::HeapInstall),
                            },
                        )?;
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope
                            .prepare_same_vm_module_literal_batch_install(
                                term_lease,
                                literals,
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
                            Err(LiteralPreparationFailure::Inventory(_)) => {
                                return Err(InstallFailure::Fatal(Failure::RootInventory));
                            }
                            Err(LiteralPreparationFailure::RootScratchAllocationFailure) => {
                                return Err(InstallFailure::Retry(Failure::Allocation));
                            }
                            Err(LiteralPreparationFailure::Literal(_))
                            | Err(LiteralPreparationFailure::TermDomain(_)) => {
                                return Err(InstallFailure::Fatal(Failure::HeapInstall));
                            }
                        };
                        let retained_zero_roots = retained_zero_roots.expect(
                            "checked-zero activated append admitted complete roots",
                        );
                        let commit = prepared.install().map_err(|failure| {
                            if matches!(
                                failure.rejection,
                                dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                            ) && !failure.retirement_incident
                            {
                                InstallFailure::Retry(Failure::Allocation)
                            } else {
                                InstallFailure::Fatal(Failure::HeapInstall)
                            }
                        })?;
                        let (built, _report, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        let mut values = built.into_values();
                        let source = values.next().ok_or(InstallFailure::Fatal(
                            Failure::PostcommitInvariant,
                        ))?;
                        if values.next().is_some() {
                            return Err(InstallFailure::Fatal(Failure::PostcommitInvariant));
                        }
                        Ok::<_, InstallFailure>((source, 0, retirement_incident))
                    },
                )
                .map_err(|_| InstallFailure::Fatal(Failure::RootInventory))
                .and_then(core::convert::identity)
                    }
                    LeadingAppend::None | LeadingAppend::Activated { .. } => {
                        let Some(placeholder) = phase_one.placeholder.as_ref() else {
                            let failure = task
                                .interp
                                .restore_writable_construction_phase_one(request, phase_one)
                                .err()
                                .unwrap_or(Failure::StaleRequest);
                            return RunningWritableConstructionPhaseOne::Fatal(failure);
                        };
                        let plan = if fresh_pending.is_some() {
                            None
                        } else {
                            Some(
                                match dreamvm_term::PreparedTermBuildPlan::build(
                                    0,
                                    |builder, roots| {
                                        if !roots.is_empty() {
                                            return Err(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    );
                                        }
                                        let writer = match phase_one.leading_append {
                                            LeadingAppend::None => builder
                                                .fresh_writable_from_placeholder(placeholder)?,
                                            LeadingAppend::Activated { mode } => builder
                                                .active_writable_from_placeholder(
                                                    placeholder,
                                                    mode,
                                                )?,
                                            LeadingAppend::Resident { .. } => {
                                                return Err(
                                dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                            );
                                            }
                                        };
                                        builder.select_result(writer)
                                    },
                                ) {
                                    Ok(plan) => plan,
                                    Err(rejection) => {
                                        let restored =
                                            task.interp.restore_writable_construction_phase_one(
                                                request, phase_one,
                                            );
                                        return match (rejection, restored) {
                                        (
                                            dreamvm_term::RegionSetTermBuildRejection::Allocation,
                                            Ok(()),
                                        ) => RunningWritableConstructionPhaseOne::Retry,
                                        (_, Ok(())) => RunningWritableConstructionPhaseOne::Fatal(
                                            Failure::HeapInstall,
                                        ),
                                        (_, Err(failure)) => {
                                            RunningWritableConstructionPhaseOne::Fatal(failure)
                                        }
                                    };
                                    }
                                },
                            )
                        };
                        let root_map = match root_plan.terminal_term_build_root_map() {
                            Ok(root_map) => root_map,
                            Err(_) => {
                                let failure = task
                                    .interp
                                    .restore_writable_construction_phase_one(request, phase_one)
                                    .err()
                                    .unwrap_or(Failure::RootInventory);
                                return RunningWritableConstructionPhaseOne::Fatal(failure);
                            }
                        };
                        let atom_table = self.context.state.arc_atom_table();
                        self.with_running_root_inventory(
                            task,
                            x_extent,
                            y_extent,
                            root_plan,
                            |term_lease, inventory| {
                                let mut retained_zero_roots = None;
                                let build = |admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>| {
                                        let inventory = inventory.admit(admission)?;
                                        let (roots, zero_roots) =
                                            inventory.into_process_region_install_parts();
                                        retained_zero_roots = Some(zero_roots);
                                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                            roots,
                                        )
                                    };
                                let prepared = if let Some(pending) = fresh_pending.take() {
                                    match heap_scope.prepare_term_tail_build_with_inventory(
                                        term_lease, pending, build,
                                    ) {
                                        Ok(prepared) => prepared,
                                        Err((pending, failure)) => {
                                            let retry = matches!(&failure,
                                                dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                                    BuildPreparationFailure::RootScratchAllocationFailure));
                                            if let Some(incident) = retire_selected_send_values((pending, failure)) {
                                                crate::host_attachment::retire_panic_contained(incident);
                                                return Err(InstallFailure::Fatal(Failure::HeapInstall));
                                            }
                                            return Err(if retry {
                                                InstallFailure::Retry(Failure::Allocation)
                                            } else {
                                                InstallFailure::Fatal(Failure::RootInventory)
                                            });
                                        }
                                    }
                                } else {
                                    let prepared = heap_scope.prepare_term_build(
                                        term_lease,
                                        plan.expect("activated fallback retains its original plan"),
                                        root_map,
                                        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                                        build,
                                    );
                                match prepared {
                                    Ok(prepared) => prepared,
                                    Err(BuildPreparationFailure::Inventory(_)) => {
                                        return Err(InstallFailure::Fatal(Failure::RootInventory));
                                    }
                                    Err(BuildPreparationFailure::RootScratchAllocationFailure) => {
                                        return Err(InstallFailure::Retry(Failure::Allocation));
                                    }
                                    Err(BuildPreparationFailure::Plan(
                                        dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                    )) => return Err(InstallFailure::Retry(Failure::Allocation)),
                                    Err(BuildPreparationFailure::Plan(_)) => {
                                        return Err(InstallFailure::Fatal(Failure::HeapInstall));
                                    }
                                    Err(BuildPreparationFailure::TermDomain(_))
                                    | Err(BuildPreparationFailure::Pins(_)) => {
                                        return Err(InstallFailure::Fatal(Failure::HeapInstall));
                                    }
                                }
                                };
                                let retained_zero_roots = retained_zero_roots.expect(
                                    "fresh writable preparation admitted its complete inventory",
                                );
                                let commit =
                                    prepared.build().map_err(|rejection| match rejection {
                                        dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                                            InstallFailure::Retry(Failure::Allocation)
                                        }
                                        _ => InstallFailure::Fatal(Failure::HeapInstall),
                                    })?;
                                let (built, _objects, _words, retirement_incident) =
                                    commit.into_parts();
                                drop(retained_zero_roots);
                                Ok::<_, InstallFailure>((built, 0, retirement_incident))
                            },
                        )
                        .map_err(|_| InstallFailure::Fatal(Failure::RootInventory))
                        .and_then(core::convert::identity)
                    }
                }
            }
        };

        match installed {
            Ok((built, copied_bits, retirement_incident)) => {
                phase_one.placeholder = None;
                let partition = match task.interp.writable_construction_result_partition(request) {
                    Ok(partition) => partition,
                    Err(failure) => return RunningWritableConstructionPhaseOne::Fatal(failure),
                };
                partition.publish(built);
                match task.interp.commit_writable_construction_phase_one(
                    request,
                    phase_one,
                    copied_bits,
                    retirement_incident,
                ) {
                    Ok(()) => RunningWritableConstructionPhaseOne::Installed,
                    Err(failure) => RunningWritableConstructionPhaseOne::Fatal(failure),
                }
            }
            Err(InstallFailure::Retry(Failure::Allocation | Failure::EncodeFenced)) => {
                match task
                    .interp
                    .restore_writable_construction_phase_one(request, phase_one)
                {
                    Ok(()) => RunningWritableConstructionPhaseOne::Retry,
                    Err(failure) => RunningWritableConstructionPhaseOne::Fatal(failure),
                }
            }
            Err(InstallFailure::AppendSystemLimit) => {
                let restored = task
                    .interp
                    .restore_writable_construction_phase_one(request, phase_one);
                match restored
                    .and_then(|()| task.interp.record_writable_append_system_limit(request))
                {
                    Ok(()) => RunningWritableConstructionPhaseOne::SemanticFailure,
                    Err(failure) => RunningWritableConstructionPhaseOne::Fatal(failure),
                }
            }
            Err(InstallFailure::Retry(failure) | InstallFailure::Fatal(failure)) => {
                let failure = task
                    .interp
                    .restore_writable_construction_phase_one(request, phase_one)
                    .err()
                    .unwrap_or(failure);
                RunningWritableConstructionPhaseOne::Fatal(failure)
            }
        }
    }

    /// Install one empty active-writable accumulator through the existing tail writer.
    ///
    /// The request contains only frozen scalar geometry. A fitting transaction
    /// leaves all current roots unchanged. Its miss retains the prepared epoch
    /// and admits the complete moving inventory. Publication plus IP advance
    /// occur only after every fallible step.
    pub(crate) fn install_running_writable_initialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::WritableInitializationRequest,
    ) -> RunningWritableInitialization {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::WritableInitializationFailure as Failure;

        if let Err(failure) = task.interp.prepare_writable_initialization(&request) {
            return RunningWritableInitialization::Fatal(
                dreamvm_interp::InterpError::WritableInitializationFailed(failure),
            );
        }
        let next_ip = match task.interp.ip.checked_add(1) {
            Some(next_ip) => next_ip,
            None => {
                return RunningWritableInitialization::Fatal(
                    dreamvm_interp::InterpError::WritableInitializationFailed(Failure::HeapInstall),
                );
            }
        };
        let capacity = request.capacity();
        let plan = match dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let accumulator = builder.active_writable_binary(capacity)?;
            builder.select_result(accumulator)
        }) {
            Ok(plan) => plan,
            Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                return RunningWritableInitialization::Retry(request);
            }
            Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
                let exception = match task
                    .interp
                    .request_writable_initialization_system_limit(&request)
                {
                    Ok(
                        dreamvm_interp::InterpError::ResidentExceptionMaterializationRequested {
                            request,
                        },
                    ) => request,
                    Ok(other) => return RunningWritableInitialization::Fatal(other),
                    Err(Failure::Allocation) => {
                        return RunningWritableInitialization::Retry(request);
                    }
                    Err(failure) => {
                        return RunningWritableInitialization::Fatal(
                            dreamvm_interp::InterpError::WritableInitializationFailed(failure),
                        );
                    }
                };
                return match self
                    .install_running_resident_exception_materialization(task, heap_scope, exception)
                {
                    RunningResidentExceptionMaterialization::Installed => {
                        RunningWritableInitialization::Installed
                    }
                    RunningResidentExceptionMaterialization::Retry => {
                        RunningWritableInitialization::Retry(request)
                    }
                    RunningResidentExceptionMaterialization::Fatal(failure) => {
                        RunningWritableInitialization::Fatal(
                            dreamvm_interp::InterpError::ResidentExceptionMaterializationFailed(
                                failure,
                            ),
                        )
                    }
                };
            }
            Err(_) => {
                return RunningWritableInitialization::Fatal(
                    dreamvm_interp::InterpError::WritableInitializationFailed(Failure::HeapInstall),
                );
            }
        };
        let x_extent = request.x_extent();
        let y_extent = request.y_extent();
        let installed = (|| {
            let atom_table = self.context.state.atom_table();
            let pending = match heap_scope.try_term_tail_build(
                self.context.state.term_domain_lease(),
                plan,
                Vec::new(),
                |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            ) {
                Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built)) => {
                    return Ok(built);
                }
                Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending)) => {
                    pending
                }
                Err(dreamvm_gc::ProcessRegionTermTailBuildFailure::Unprepared {
                    failure, ..
                }) => {
                    return Err(match failure {
                        PreparationFailure::RootScratchAllocationFailure
                        | PreparationFailure::Pins(
                            dreamvm_term::RegionSetPinnedTermBatchRejection::Allocation,
                        )
                        | PreparationFailure::Plan(
                            dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                        ) => Failure::Allocation,
                        _ => Failure::HeapInstall,
                    });
                }
                Err(dreamvm_gc::ProcessRegionTermTailBuildFailure::Refused {
                    rejection, ..
                }) => {
                    return Err(match rejection {
                        dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                            Failure::Allocation
                        }
                        _ => Failure::HeapInstall,
                    });
                }
            };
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
                    let prepared = heap_scope.prepare_term_tail_build_with_inventory(
                        term_lease,
                        pending,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    );
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err((
                            _,
                            dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                PreparationFailure::Inventory(_),
                            ),
                        )) => {
                            return Err(Failure::RootInventory);
                        }
                        Err((
                            _,
                            dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                PreparationFailure::RootScratchAllocationFailure,
                            ),
                        )) => {
                            return Err(Failure::Allocation);
                        }
                        Err((
                            _,
                            dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                PreparationFailure::Plan(
                                    dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                ),
                            ),
                        )) => return Err(Failure::Allocation),
                        Err(_) => return Err(Failure::HeapInstall),
                    };
                    let retained_zero_roots = retained_zero_roots
                        .expect("writable initialization admitted its complete inventory");
                    let commit = prepared.build().map_err(|rejection| match rejection {
                        dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                            Failure::Allocation
                        }
                        _ => Failure::HeapInstall,
                    })?;
                    let (built, _objects, _words, retirement_incident) = commit.into_parts();
                    drop(retained_zero_roots);
                    if retirement_incident {
                        return Err(Failure::HeapInstall);
                    }
                    Ok(built)
                },
            )
            .map_err(|_| Failure::HeapInstall)
            .and_then(core::convert::identity)
        })();

        match installed {
            Ok(result) => {
                debug_assert_eq!(next_ip, task.interp.ip + 1);
                match task.interp.finish_writable_initialization(request, result) {
                    Ok(()) => RunningWritableInitialization::Installed,
                    Err(failure) => RunningWritableInitialization::Fatal(
                        dreamvm_interp::InterpError::WritableInitializationFailed(failure),
                    ),
                }
            }
            Err(Failure::Allocation) => RunningWritableInitialization::Retry(request),
            Err(failure) => RunningWritableInitialization::Fatal(
                dreamvm_interp::InterpError::WritableInitializationFailed(failure),
            ),
        }
    }

    /// Stream and settle one committed writable construction without replay.
    pub(crate) fn finish_running_writable_construction_postappend(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::WritableConstructionSettlementRequest,
    ) -> RunningWritableConstructionPostAppend {
        let outcome = {
            let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
            task.interp
                .finish_writable_construction_postappend(&terms, request)
        };
        match outcome {
            Ok(dreamvm_interp::WritableConstructionPostAppendOutcome::Installed) => {
                RunningWritableConstructionPostAppend::Installed
            }
            Ok(dreamvm_interp::WritableConstructionPostAppendOutcome::FreshInlineReady) => {
                self.install_running_fresh_inline_writable_construction(task, heap_scope, request)
            }
            Ok(dreamvm_interp::WritableConstructionPostAppendOutcome::Branched) => {
                RunningWritableConstructionPostAppend::Branched
            }
            Ok(dreamvm_interp::WritableConstructionPostAppendOutcome::ExceptionRequired) => {
                RunningWritableConstructionPostAppend::ExceptionRequired
            }
            Err(failure) => RunningWritableConstructionPostAppend::Fatal(failure),
        }
    }

    /// Install ordinary small output from the same finalized construction root.
    fn install_running_fresh_inline_writable_construction(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &dreamvm_interp::WritableConstructionSettlementRequest,
    ) -> RunningWritableConstructionPostAppend {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as BuildFailure;
        use dreamvm_interp::WritableConstructionSettlementFailure as Failure;
        let plan = {
            let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
            task.interp
                .fresh_inline_writable_construction_plan(&terms, request)
        };
        let plan = match plan {
            Ok(plan) => plan,
            Err(Failure::Allocation) => return RunningWritableConstructionPostAppend::Retry,
            Err(failure) => return RunningWritableConstructionPostAppend::Fatal(failure),
        };
        let atom_table = self.context.state.atom_table();
        let pending = match heap_scope.try_term_tail_build(
            self.context.state.term_domain_lease(),
            plan,
            Vec::new(),
            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        ) {
            Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built)) => {
                let mut result = heap_scope.nil();
                built.publish_into(&mut result);
                return match task
                    .interp
                    .finish_fresh_inline_writable_construction(request, result)
                {
                    Ok(()) => RunningWritableConstructionPostAppend::Installed,
                    Err(failure) => RunningWritableConstructionPostAppend::Fatal(failure),
                };
            }
            Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending)) => pending,
            Err(failure) => {
                let retry = matches!(
                    &failure,
                    dreamvm_gc::ProcessRegionTermTailBuildFailure::Unprepared {
                        failure: BuildFailure::RootScratchAllocationFailure
                            | BuildFailure::Plan(
                                dreamvm_term::TermBuildPlanPreparationRejection::Allocation
                            ),
                        ..
                    } | dreamvm_gc::ProcessRegionTermTailBuildFailure::Refused {
                        rejection: dreamvm_term::RegionSetTermBuildRejection::Allocation,
                        ..
                    }
                );
                if let Some(incident) = retire_selected_send_values(failure) {
                    crate::host_attachment::retire_panic_contained(incident);
                    return RunningWritableConstructionPostAppend::Fatal(Failure::HeapInstall);
                }
                return if retry {
                    RunningWritableConstructionPostAppend::Retry
                } else {
                    RunningWritableConstructionPostAppend::Fatal(Failure::HeapInstall)
                };
            }
        };
        let x_extent = request.live();
        let y_extent = task.interp.initialized_y_root_extent();
        let root_plan = RootCountPlan::running(
            self.process(),
            &task.interp,
            x_extent,
            y_extent,
            task.parked_apply_task(),
        );
        let attempt = self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let mut retained_zero_roots = None;
                let prepared = heap_scope.prepare_term_tail_build_with_inventory(
                    term_lease,
                    pending,
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero_roots) = inventory.into_process_region_install_parts();
                        retained_zero_roots = Some(zero_roots);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                    },
                );
                let prepared = match prepared {
                    Ok(prepared) => prepared,
                    Err((pending, failure)) => {
                        let kind = match &failure {
                            dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                BuildFailure::RootScratchAllocationFailure,
                            ) => Failure::Allocation,
                            dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                BuildFailure::Inventory(_),
                            ) => Failure::RootInventory,
                            _ => Failure::HeapInstall,
                        };
                        if let Some(incident) = retire_selected_send_values((pending, failure)) {
                            crate::host_attachment::retire_panic_contained(incident);
                            return Err(Failure::HeapInstall);
                        }
                        return Err(kind);
                    }
                };
                let retained_zero_roots = retained_zero_roots
                    .expect("fresh inline completion admits the original writer and all roots");
                let commit = prepared.build().map_err(|error| match error {
                    dreamvm_term::RegionSetTermBuildRejection::Allocation => Failure::Allocation,
                    _ => Failure::HeapInstall,
                })?;
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                if retirement_incident {
                    return Err(Failure::HeapInstall);
                }
                Ok(built)
            },
        );
        match attempt {
            Ok(Ok(built)) => {
                let mut result = heap_scope.nil();
                built.publish_into(&mut result);
                match task
                    .interp
                    .finish_fresh_inline_writable_construction(request, result)
                {
                    Ok(()) => RunningWritableConstructionPostAppend::Installed,
                    Err(failure) => RunningWritableConstructionPostAppend::Fatal(failure),
                }
            }
            Ok(Err(Failure::Allocation)) => RunningWritableConstructionPostAppend::Retry,
            Ok(Err(failure)) => RunningWritableConstructionPostAppend::Fatal(failure),
            Err(_) => RunningWritableConstructionPostAppend::Fatal(Failure::RootInventory),
        }
    }

    /// Build only the durable EEP-54 terminal retained after writable failure.
    ///
    /// Allocation rejection clears the pending exception generation but
    /// returns the exact rootless settlement token. The next scheduler pass
    /// therefore rebuilds only exception roles, never phase one or an ordered
    /// put. Fatal request preparation explicitly retires the holder; fatal
    /// heap settlement has already done so through the exception terminal.
    pub(crate) fn install_running_writable_construction_exception(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::WritableConstructionSettlementRequest,
    ) -> RunningWritableConstructionException {
        let exception = match task
            .interp
            .request_writable_construction_exception_materialization(&request)
        {
            Ok(dreamvm_interp::InterpError::ResidentExceptionMaterializationRequested {
                request,
            }) => request,
            Ok(_) => {
                let failure = dreamvm_interp::WritableConstructionSettlementFailure::HeapInstall;
                return match task.interp.abort_writable_construction_settlement(request) {
                    Ok(()) => RunningWritableConstructionException::WritableFatal(failure),
                    Err(abort_failure) => {
                        RunningWritableConstructionException::WritableFatal(abort_failure)
                    }
                };
            }
            Err(dreamvm_interp::WritableConstructionSettlementFailure::Allocation) => {
                return RunningWritableConstructionException::Retry(request);
            }
            Err(failure) => {
                return match task.interp.abort_writable_construction_settlement(request) {
                    Ok(()) => RunningWritableConstructionException::WritableFatal(failure),
                    Err(abort_failure) => {
                        RunningWritableConstructionException::WritableFatal(abort_failure)
                    }
                };
            }
        };
        match self.install_running_resident_exception_materialization(task, heap_scope, exception) {
            RunningResidentExceptionMaterialization::Installed => {
                RunningWritableConstructionException::Installed
            }
            RunningResidentExceptionMaterialization::Retry => {
                RunningWritableConstructionException::Retry(request)
            }
            RunningResidentExceptionMaterialization::Fatal(failure) => {
                RunningWritableConstructionException::ExceptionFatal(failure)
            }
        }
    }

    /// Settle the reversible phase, non-yielding puts, and final terminal.
    pub(crate) fn settle_running_writable_construction(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::WritableConstructionSettlementRequest,
    ) -> RunningWritableConstructionSettlement {
        match self.install_running_writable_construction_phase_one(task, heap_scope, &request) {
            RunningWritableConstructionPhaseOne::Retry => {
                return RunningWritableConstructionSettlement::RetryPhaseOne(request);
            }
            RunningWritableConstructionPhaseOne::Fatal(failure) => {
                let failure = task
                    .interp
                    .abort_writable_construction_settlement(request)
                    .err()
                    .unwrap_or(failure);
                return RunningWritableConstructionSettlement::Fatal(
                    dreamvm_interp::InterpError::WritableConstructionSettlementFailed(failure),
                );
            }
            RunningWritableConstructionPhaseOne::Installed
            | RunningWritableConstructionPhaseOne::SemanticFailure => {}
        }

        match self.finish_running_writable_construction_postappend(task, heap_scope, &request) {
            RunningWritableConstructionPostAppend::Retry => {
                RunningWritableConstructionSettlement::RetryPhaseOne(request)
            }
            RunningWritableConstructionPostAppend::Installed
            | RunningWritableConstructionPostAppend::Branched => {
                RunningWritableConstructionSettlement::Installed
            }
            RunningWritableConstructionPostAppend::ExceptionRequired => {
                match self
                    .install_running_writable_construction_exception(task, heap_scope, request)
                {
                    RunningWritableConstructionException::Installed => {
                        RunningWritableConstructionSettlement::Installed
                    }
                    RunningWritableConstructionException::Retry(request) => {
                        RunningWritableConstructionSettlement::RetryException(request)
                    }
                    RunningWritableConstructionException::WritableFatal(failure) => {
                        RunningWritableConstructionSettlement::Fatal(
                            dreamvm_interp::InterpError::WritableConstructionSettlementFailed(
                                failure,
                            ),
                        )
                    }
                    RunningWritableConstructionException::ExceptionFatal(failure) => {
                        RunningWritableConstructionSettlement::Fatal(
                            dreamvm_interp::InterpError::ResidentExceptionMaterializationFailed(
                                failure,
                            ),
                        )
                    }
                }
            }
            RunningWritableConstructionPostAppend::Fatal(failure) => {
                let failure = task
                    .interp
                    .abort_writable_construction_settlement(request)
                    .err()
                    .unwrap_or(failure);
                RunningWritableConstructionSettlement::Fatal(
                    dreamvm_interp::InterpError::WritableConstructionSettlementFailed(failure),
                )
            }
        }
    }

    /// Build one shallow tuple update over qualified local inputs before moving roots.
    ///
    /// Destination and continuation admission, semantic plan allocation, the
    /// exact register cohort, and activated-source qualification all precede
    /// RegionSet mutation. Capacity refusal retains the rootless request. Once
    /// the fused build commits, register and IP publication are infallible.
    pub(crate) fn install_running_update_record_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::UpdateRecordMaterializationRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::UpdateRecordMaterializationRequest,
        dreamvm_interp::UpdateRecordMaterializationFailure,
    > {
        use dreamvm_gc::{
            ProcessRegionRecordBuildAttempt as Attempt, ProcessRegionRecordBuildFailure as Failure,
        };
        use dreamvm_interp::UpdateRecordMaterializationFailure;

        let transaction = (|| {
            let target = task
                .interp
                .prepare_update_record_materialization_target(&request)?;
            let plan = request.prepare_plan()?;
            let pins = task
                .interp
                .pin_update_record_materialization_roots(&request, heap_scope)?;
            let atom_table = self.context.state.atom_table();
            let mut pending = None;
            let appended = {
                let term_lease = self.context.state.term_domain_lease();
                let literals = request
                    .prepare_literal_batch(term_lease)
                    .map_err(|rejection| match rejection {
                        dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage => {
                            UpdateRecordMaterializationFailure::RootInventory
                        }
                        _ => UpdateRecordMaterializationFailure::ForeignLocus,
                    })?;
                match heap_scope.try_native_record_term_build(
                    term_lease,
                    literals,
                    plan,
                    pins,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                    |work| {
                        task.interp.charge_resident_yielding_reductions(
                            u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                        );
                    },
                ) {
                    Ok(Attempt::Appended(built)) => Some(built),
                    Ok(Attempt::NeedsInventory(receipt)) => {
                        pending = Some(receipt);
                        None
                    }
                    Err(Failure::Build(_)) => {
                        return Err(UpdateRecordMaterializationFailure::BuildPlan);
                    }
                    Err(Failure::Pins(
                        dreamvm_term::RegionSetPinnedTermBatchRejection::Allocation,
                    )) => {
                        return Err(UpdateRecordMaterializationFailure::RootInventory);
                    }
                    Err(Failure::Pins(_)) => {
                        return Err(UpdateRecordMaterializationFailure::ForeignLocus);
                    }
                    Err(Failure::Install { pending, .. }) => {
                        pending.retire_contained();
                        return Err(UpdateRecordMaterializationFailure::HeapInstall);
                    }
                    Err(Failure::TermDomain(_) | Failure::Retirement) => {
                        return Err(UpdateRecordMaterializationFailure::HeapInstall);
                    }
                }
            };
            if let Some(built) = appended {
                return Ok((target, built));
            }
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let root_map = root_plan.update_record_term_build_root_map(
                request.registers(),
                task.interp.initialized_y_root_extent(),
            );
            let root_map = match root_map {
                Ok(map) => map,
                Err(_) => {
                    let incident = pending
                        .take()
                        .expect("record miss retains its receipt")
                        .retire_contained();
                    return Err(if incident {
                        UpdateRecordMaterializationFailure::HeapInstall
                    } else {
                        UpdateRecordMaterializationFailure::RootInventory
                    });
                }
            };
            let built = self.with_running_root_inventory(task, x_extent, y_extent, root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = heap_scope.prepare_native_record_build_with_inventory(
                        term_lease, pending.take().expect("record append miss retains its receipt"), root_map,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    );
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err((receipt, failure)) => {
                            let incident = receipt.retire_contained();
                            return Err(if incident { UpdateRecordMaterializationFailure::HeapInstall }
                                else { match failure {
                                    dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(_) => UpdateRecordMaterializationFailure::RootInventory,
                                    dreamvm_gc::ProcessRegionTermTailInventoryFailure::Build(_) => UpdateRecordMaterializationFailure::HeapInstall,
                                }});
                        }
                    };
                    let commit = prepared.install().map_err(|_| UpdateRecordMaterializationFailure::HeapInstall)?;
                    let (built, _report, _objects, _words, _retirement_incident) = commit.into_parts();
                    drop(retained_zero_roots);
                    Ok::<_, UpdateRecordMaterializationFailure>(built)
                });
            if let Some(receipt) = pending.take()
                && receipt.retire_contained()
            {
                return Err(UpdateRecordMaterializationFailure::HeapInstall);
            }
            let built = built.map_err(|_| UpdateRecordMaterializationFailure::RootInventory)??;
            Ok::<_, UpdateRecordMaterializationFailure>((target, built))
        })();

        match transaction {
            Ok((target, built)) => {
                let mut value = heap_scope.nil();
                built.publish_into(&mut value);
                drop(request);
                task.interp
                    .finish_update_record_materialization(target, value);
                RunningResidentMaterialization::Installed
            }
            Err(
                UpdateRecordMaterializationFailure::RootInventory
                | UpdateRecordMaterializationFailure::BuildPlan,
            ) => RunningResidentMaterialization::Retry(request),
            Err(failure) => match task.interp.abort_update_record_materialization(request) {
                Ok(()) => RunningResidentMaterialization::Fatal(failure),
                Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
            },
        }
    }

    /// Settle one process-dictionary target retained by the stateless holder.
    ///
    /// Exact matching and absent-key `put/2` capacity reservation happen
    /// before the complete inventory is admitted. The heap transaction builds
    /// the old-value result before the exact BIF row is charged and the final
    /// allocation-free dictionary mutation arms the generic holder terminal.
    pub(crate) fn settle_running_resident_process_dictionary(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
        target: dreamvm_interp::PreparedResidentStatelessBifTarget,
    ) -> Result<(), dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentStatelessBifFailure;

        let prepared = {
            let terms = dreamvm_process::ProcessTermContext::new(heap_scope);
            task.interp
                .prepare_resident_process_dictionary(target, &terms)?
        };
        let pins = task
            .interp
            .pin_resident_process_dictionary_result(target, &prepared, heap_scope)?;
        let atom_table = self.context.state.arc_atom_table();
        let (prepared_target, plan, roots) = prepared.into_parts();
        let mut plan = Some(plan);
        let mut tail_pending = None;
        if let Some(pins) = pins {
            match heap_scope
                .try_term_tail_build(
                    self.context.state.term_domain_lease(),
                    plan.take().expect("the dictionary plan is consumed once"),
                    pins,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                )
                .map_err(|failure| match failure {
                    dreamvm_gc::ProcessRegionTermTailBuildFailure::Unprepared {
                        failure:
                            PreparationFailure::Pins(
                                dreamvm_term::RegionSetPinnedTermBatchRejection::Allocation,
                            ),
                        ..
                    } => ResidentStatelessBifFailure::RootInventory,
                    dreamvm_gc::ProcessRegionTermTailBuildFailure::Unprepared {
                        failure:
                            PreparationFailure::Plan(
                                dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                            ),
                        ..
                    }
                    | dreamvm_gc::ProcessRegionTermTailBuildFailure::Refused {
                        rejection: dreamvm_term::RegionSetTermBuildRejection::Allocation,
                        ..
                    } => ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation,
                    _ => ResidentStatelessBifFailure::TerminalInstall,
                })? {
                dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built) => {
                    task.interp
                        .charge_resident_process_dictionary_bif(target, heap_scope, table)?;
                    return task.interp.finish_resident_process_dictionary(
                        target,
                        prepared_target,
                        built,
                    );
                }
                dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => {
                    tail_pending = Some(pending);
                }
            }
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
            .process_dictionary_term_build_root_map(&roots)
            .map_err(|_| ResidentStatelessBifFailure::RootInventory)?;
        let built = self
            .with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = if let Some(pending) = tail_pending.take() {
                        heap_scope
                            .prepare_term_tail_build_with_inventory(
                                term_lease,
                                pending,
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
                            .map_err(|(_, failure)| match failure {
                                dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                    PreparationFailure::Inventory(_)
                                    | PreparationFailure::RootScratchAllocationFailure,
                                ) => ResidentStatelessBifFailure::RootInventory,
                                dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                    PreparationFailure::Plan(
                                        dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                    ),
                                )
                                | dreamvm_gc::ProcessRegionTermTailInventoryFailure::Build(
                                    dreamvm_term::RegionSetTermBuildRejection::Allocation,
                                ) => ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation,
                                _ => ResidentStatelessBifFailure::TerminalInstall,
                            })
                    } else {
                        heap_scope
                            .prepare_term_build(
                                term_lease,
                                plan.take()
                                    .expect("a compound dictionary result retains its plan"),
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
                            .map_err(|failure| match failure {
                                PreparationFailure::Inventory(_)
                                | PreparationFailure::RootScratchAllocationFailure => {
                                    ResidentStatelessBifFailure::RootInventory
                                }
                                PreparationFailure::Plan(
                                    dreamvm_term::TermBuildPlanPreparationRejection::Allocation,
                                ) => ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation,
                                PreparationFailure::Plan(_)
                                | PreparationFailure::TermDomain(_)
                                | PreparationFailure::Pins(_) => {
                                    ResidentStatelessBifFailure::TerminalInstall
                                }
                            })
                    }?;
                    let retained_zero_roots = retained_zero_roots
                        .expect("a process-dictionary result admitted its complete inventory");
                    let commit = prepared.build().map_err(|rejection| match rejection {
                        dreamvm_term::RegionSetTermBuildRejection::Allocation => {
                            ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation
                        }
                        _ => ResidentStatelessBifFailure::TerminalInstall,
                    })?;
                    let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                    drop(retained_zero_roots);
                    Ok::<_, ResidentStatelessBifFailure>(built)
                },
            )
            .map_err(|_| ResidentStatelessBifFailure::RootInventory)??;
        task.interp
            .charge_resident_process_dictionary_bif(target, heap_scope, table)?;
        task.interp
            .finish_resident_process_dictionary(target, prepared_target, built)
    }

    /// Install and compare one exact resident `select_val` cohort.
    ///
    /// Qualification has already retained the activated execution generation.
    /// This terminal batch-installs the optional literal source and every case
    /// under the complete running inventory. It then performs the scalar
    /// comparison under the sole process term scope and marks only the scalar
    /// branch target ready for same-IP replay.
    pub(crate) fn install_running_select_val_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::SelectValMaterializationRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::SelectValMaterializationRequest,
        dreamvm_interp::SelectValMaterializationFailure,
    > {
        use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as PreparationFailure;
        use dreamvm_interp::SelectValMaterializationFailure;

        let transaction = (|| {
            let prepared_target = task.interp.prepare_resident_select_val_target(&request)?;

            let term_lease = self.context.state.term_domain_lease();
            let literals = request
                .prepare_literal_batch(term_lease)
                .map_err(|rejection| match rejection {
                    dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage => {
                        SelectValMaterializationFailure::RootInventory
                    }
                    _ => SelectValMaterializationFailure::ActivatedLiteralUnavailable,
                })?;
            let literals =
                match heap_scope.try_install_inline_module_literal_batch(term_lease, literals) {
                    Ok(Ok(built)) => return Ok((prepared_target, built)),
                    Ok(Err(literals)) => literals,
                    Err((literals, _failure)) => {
                        // This refusal retains only immediate roles, with no source to retire.
                        drop(literals);
                        return Err(SelectValMaterializationFailure::HeapInstall);
                    }
                };

            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let built = self
                .with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope.prepare_same_vm_module_literal_batch_install(
                            term_lease,
                            literals,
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
                                return Err(SelectValMaterializationFailure::RootInventory);
                            }
                            Err(PreparationFailure::Literal(_)) => {
                                return Err(
                                    SelectValMaterializationFailure::ActivatedLiteralUnavailable,
                                );
                            }
                            Err(PreparationFailure::RootScratchAllocationFailure) => {
                                return Err(SelectValMaterializationFailure::RootInventory);
                            }
                            Err(PreparationFailure::TermDomain(_)) => {
                                return Err(SelectValMaterializationFailure::HeapInstall);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("a select_val transaction admitted its root inventory");
                        let commit = prepared
                            .install()
                            .map_err(|_| SelectValMaterializationFailure::HeapInstall)?;
                        let (built, _report, _retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        Ok::<_, SelectValMaterializationFailure>(built)
                    },
                )
                .map_err(|_| SelectValMaterializationFailure::RootInventory)??;
            Ok::<_, SelectValMaterializationFailure>((prepared_target, built))
        })();

        match transaction {
            Ok((prepared_target, built)) => {
                task.interp
                    .resident_select_val_result_partition(&prepared_target)
                    .publish(built);
                match task
                    .interp
                    .complete_resident_select_val(heap_scope, prepared_target)
                {
                    Ok(()) => {
                        drop(request);
                        RunningResidentMaterialization::Installed
                    }
                    Err(failure) => match task.interp.abort_resident_select_val(request) {
                        Ok(()) => RunningResidentMaterialization::Fatal(failure),
                        Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
                    },
                }
            }
            Err(SelectValMaterializationFailure::RootInventory) => {
                RunningResidentMaterialization::Retry(request)
            }
            Err(failure) => match task.interp.abort_resident_select_val(request) {
                Ok(()) => RunningResidentMaterialization::Fatal(failure),
                Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
            },
        }
    }

    /// Build one fresh native record or its OTP semantic exception atomically.
    pub(crate) fn install_running_put_record_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::PutRecordMaterializationRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::PutRecordMaterializationRequest,
        dreamvm_interp::PutRecordMaterializationFailure,
    > {
        use dreamvm_gc::ProcessRegionModuleLiteralTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::PutRecordMaterializationFailure;

        let transaction = (|| {
            let prepared_target = task.interp.prepare_resident_put_record_target(&request)?;
            let input_count = request.existing_input_count();
            let plan = request.prepare_plan()?;
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let root_map = root_plan
                .put_record_input_term_build_root_map(input_count)
                .map_err(|_| PutRecordMaterializationFailure::RootInventory)?;
            let atom_table = self.context.state.arc_atom_table();
            let built = self
                .with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let literals = request.prepare_literal_batch(term_lease).map_err(
                            |rejection| match rejection {
                                dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage => {
                                    PutRecordMaterializationFailure::RootInventory
                                }
                                _ => PutRecordMaterializationFailure::HeapInstall,
                            },
                        )?;
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope.prepare_same_vm_native_record_term_build(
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
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(PreparationFailure::Inventory(_)) => {
                                return Err(PutRecordMaterializationFailure::RootInventory);
                            }
                            Err(PreparationFailure::Build(_)) => {
                                return Err(PutRecordMaterializationFailure::BuildPlan);
                            }
                            Err(PreparationFailure::RootScratchAllocationFailure) => {
                                return Err(PutRecordMaterializationFailure::RootInventory);
                            }
                            Err(PreparationFailure::TermDomain(_)) => {
                                return Err(PutRecordMaterializationFailure::HeapInstall);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("a put_record build admitted its complete inventory");
                        let commit = prepared
                            .install()
                            .map_err(|_| PutRecordMaterializationFailure::HeapInstall)?;
                        let (built, _report, _objects, _words, _retirement_incident) =
                            commit.into_parts();
                        drop(retained_zero_roots);
                        Ok::<_, PutRecordMaterializationFailure>(built)
                    },
                )
                .map_err(|_| PutRecordMaterializationFailure::RootInventory)??;
            Ok::<_, PutRecordMaterializationFailure>((prepared_target, built))
        })();

        match transaction {
            Ok((prepared_target, built)) => {
                let exception = request.constructs_exception();
                task.interp
                    .resident_put_record_result_partition(prepared_target)
                    .publish(built);
                if exception {
                    match task.interp.finish_resident_put_record_exception(request) {
                        Ok(()) => RunningResidentMaterialization::Installed,
                        Err(failure) => RunningResidentMaterialization::Fatal(failure),
                    }
                } else {
                    drop(request);
                    RunningResidentMaterialization::Installed
                }
            }
            Err(
                PutRecordMaterializationFailure::RootInventory
                | PutRecordMaterializationFailure::BuildPlan,
            ) => RunningResidentMaterialization::Retry(request),
            Err(failure) => match task.interp.abort_resident_put_record(request) {
                Ok(()) => RunningResidentMaterialization::Fatal(failure),
                Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
            },
        }
    }

    /// Build one complete `module_info/1,2` answer in a single heap commit.
    ///
    /// Imported Attr and CInf roots never become separately published process
    /// values. The fused lower imports zero, one, or two exact-generation
    /// literal roles and constructs the enclosing answer while the complete
    /// running inventory is withdrawn.
    pub(crate) fn install_running_module_info_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ModuleInfoMaterializationRequest,
    ) -> RunningResidentMaterialization<
        dreamvm_interp::ModuleInfoMaterializationRequest,
        dreamvm_interp::ModuleInfoMaterializationFailure,
    > {
        use dreamvm_gc::ProcessRegionModuleLiteralTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ModuleInfoMaterializationFailure;

        let atom_table = self.context.state.arc_atom_table();
        let transaction = (|| {
            let prepared_target = task.interp.prepare_resident_module_info_target(&request)?;
            let plan = request.prepare_plan()?;
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let built = self
                .with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let literals =
                            request
                                .prepare_literal_batch(term_lease)
                                .map_err(|rejection| {
                                    match rejection {
                            dreamvm_term::ModuleLiteralValueBatchPreparationRejection::Storage => {
                                ModuleInfoMaterializationFailure::RootInventory
                            }
                            _ => ModuleInfoMaterializationFailure::HeapInstall,
                        }
                                })?;
                        let mut retained_zero_roots = None;
                        let prepared = if request.uses_record_literal_roles() {
                            let root_map =
                                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                                    0,
                                    Box::new([]),
                                )
                                .map_err(|_| ModuleInfoMaterializationFailure::RootInventory)?;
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
                            Err(PreparationFailure::Inventory(_)) => {
                                return Err(ModuleInfoMaterializationFailure::RootInventory);
                            }
                            Err(PreparationFailure::Build(_)) => {
                                return Err(ModuleInfoMaterializationFailure::BuildPlan);
                            }
                            Err(PreparationFailure::RootScratchAllocationFailure) => {
                                return Err(ModuleInfoMaterializationFailure::RootInventory);
                            }
                            Err(PreparationFailure::TermDomain(_)) => {
                                return Err(ModuleInfoMaterializationFailure::HeapInstall);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("a prepared module-info transaction admitted its inventory");
                        let commit = prepared
                            .install()
                            .map_err(|_| ModuleInfoMaterializationFailure::HeapInstall)?;
                        let (built, _report, _objects, _words, _retirement_incident) =
                            commit.into_parts();
                        drop(retained_zero_roots);
                        Ok::<_, ModuleInfoMaterializationFailure>(built)
                    },
                )
                .map_err(|_| ModuleInfoMaterializationFailure::RootInventory)??;
            Ok::<_, ModuleInfoMaterializationFailure>((prepared_target, built))
        })();

        match transaction {
            Ok((prepared_target, built)) => {
                drop(request);
                task.interp
                    .resident_module_info_result_partition(prepared_target)
                    .publish(built);
                RunningResidentMaterialization::Installed
            }
            Err(
                ModuleInfoMaterializationFailure::RootInventory
                | ModuleInfoMaterializationFailure::BuildPlan
                | ModuleInfoMaterializationFailure::HolderAllocation,
            ) => RunningResidentMaterialization::Retry(request),
            Err(failure) => match task.interp.abort_resident_module_info(request) {
                Ok(()) => RunningResidentMaterialization::Fatal(failure),
                Err(abort_failure) => RunningResidentMaterialization::Fatal(abort_failure),
            },
        }
    }

    /// Import one immutable owned source and publish it only as
    /// the direct call's private destination build.
    pub(crate) fn build_running_owned_value(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        source: dreamvm_term::OwnedTerm,
    ) -> Result<RunningResidentStatelessBuild, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentStatelessBifFailure;

        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let value = builder.existing(
                roots
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(value)
        })
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let mut owned = Vec::new();
        if owned.try_reserve_exact(1).is_err() {
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
            {
                crate::host_attachment::retire_panic_contained(payload);
            }
            return Err(ResidentStatelessBifFailure::TerminalInstall);
        }
        owned.push(source);

        let atom_table = self.context.state.arc_atom_table();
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
                    owned,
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
                    .expect("selected port data admits its complete running inventory");
                let commit = prepared
                    .install()
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                Ok(RunningResidentStatelessBuild {
                    built,
                    retirement_incident,
                })
            },
        )
        .map_err(|_| ResidentStatelessBifFailure::RootInventory)?
    }

    /// Install one retained source-role recipe under the caller's full root inventory.
    pub(crate) fn build_running_retained_owned_plan(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        owned: &mut Option<Vec<OwnedTerm>>,
        plan: &mut Option<PreparedTermBuildPlan>,
    ) -> Result<RunningResidentStatelessBuild, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as Preparation;
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let atoms = self.context.state.arc_atom_table();
        let (x, y) = task.interp.suspended_execution_root_extents();
        let roots =
            RootCountPlan::running(self.process(), &task.interp, x, y, task.parked_apply_task());
        self.with_running_root_inventory(task, x, y, roots, |lease, inventory| {
            let mut zero = None;
            let prepared = heap_scope.prepare_guarded_owned_term_term_build(lease, owned, plan,
                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()), |admission| {
                    let admitted = inventory.admit(admission)?;
                    let (roots, retained) = admitted.into_process_region_install_parts();
                    zero = Some(retained);
                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                });
            let prepared = prepared.map_err(|failure| match failure {
                Preparation::RootScratchAllocationFailure => Failure::HolderAllocation,
                Preparation::Build(dreamvm_term::OwnedTermTermBuildPreparationRejection::OwnedTerm(
                    dreamvm_term::OwnedTermImportBatchPreparationRejection::Storage))
                | Preparation::Build(dreamvm_term::OwnedTermTermBuildPreparationRejection::Plan(
                    dreamvm_term::TermBuildPlanPreparationRejection::Allocation)) => Failure::HolderAllocation,
                Preparation::Inventory(_) => Failure::RootInventory,
                _ => Failure::TerminalInstall,
            })?;
            let retained = zero.expect("retained plan installation admits its complete inventory");
            let commit = match prepared.install_recoverable() {
                Ok(commit) => commit,
                Err(failure) => {
                    *owned = Some(failure.owned);
                    *plan = Some(failure.plan);
                    return Err(if !failure.failure.retirement_incident && matches!(failure.failure.rejection,
                        dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                        | dreamvm_term::RegionSetFragmentInstallRejection::Capacity
                        | dreamvm_term::RegionSetFragmentInstallRejection::YoungBinaryVHeapAccountingOverflow) {
                        Failure::HolderAllocation
                    } else { Failure::TerminalInstall });
                }
            };
            let (built, _, _, retirement_incident) = commit.into_parts();
            drop(retained);
            Ok(RunningResidentStatelessBuild { built, retirement_incident })
        }).map_err(|_| Failure::RootInventory)?
    }

    /// Settle the source-free ordinary Cons before admitting a cold holder.
    // Preserve the interpreter's move-only handoff without allocating an error box.
    #[allow(clippy::result_large_err)]
    pub(crate) fn settle_running_put_list(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ResidentPutListRequest,
    ) -> Result<Option<dreamvm_interp::ResidentStatelessBifRequest>, dreamvm_interp::InterpError>
    {
        task.interp
            .settle_running_put_list(request, heap, self.context.state.identity_domain())
    }

    /// Settle the source-free ordinary tuple before admitting a cold holder.
    // Preserve the interpreter's move-only handoff without allocating an error box.
    #[allow(clippy::result_large_err)]
    pub(crate) fn settle_running_put_tuple(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ResidentPutTupleRequest,
    ) -> Result<Option<dreamvm_interp::ResidentStatelessBifRequest>, dreamvm_interp::InterpError>
    {
        task.interp
            .settle_running_put_tuple(request, heap, self.context.state.identity_domain())
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original interpreter error custody without allocation"
    )]
    pub(crate) fn settle_running_bs_match(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ResidentBinaryMatchRequest,
    ) -> Result<Option<dreamvm_interp::ResidentStatelessBifRequest>, dreamvm_interp::InterpError>
    {
        task.interp
            .settle_running_bs_match(request, heap, self.context.state.term_domain_lease())
    }
}
