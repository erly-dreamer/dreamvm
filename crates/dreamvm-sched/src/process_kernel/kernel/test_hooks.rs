//! Test-only seams into the kernel.

use crate::process_kernel::*;

impl ProcessKernel {
    /// Refuse one fully prepared crypto private-NIF error before publication.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_crypto_hash_nif_error_refusal() {
        assert_eq!(
            TEST_SELECTED_CRYPTO_HASH_NIF_ERROR_REFUSALS.replace(1),
            0,
            "the crypto private-NIF error refusal seam is armed once"
        );
        TEST_SELECTED_CRYPTO_HASH_NIF_ERROR_ATTEMPTS.set(0);
    }

    /// Take crypto private-NIF error destination attempts on this test thread.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_crypto_hash_nif_error_attempts() -> usize {
        TEST_SELECTED_CRYPTO_HASH_NIF_ERROR_ATTEMPTS.with(|attempts| attempts.replace(0))
    }

    /// Refuse one fully prepared map-size badmap terminal before publication.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_map_size_badmap_prepublication_refusal() {
        assert!(
            !TEST_SELECTED_MAP_SIZE_BADMAP_PREPUBLICATION_REFUSAL.replace(true),
            "the map-size badmap refusal seam is armed once"
        );
        TEST_SELECTED_MAP_SIZE_BADMAP_ATTEMPTS.set(0);
    }

    /// Take map-size badmap settlement attempts on this test thread.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_map_size_badmap_attempts() -> usize {
        TEST_SELECTED_MAP_SIZE_BADMAP_ATTEMPTS.with(|attempts| attempts.replace(0))
    }

    /// Observe one owned mailbox message through the existing resident transaction.
    /// A stopped BEAM owner may already have scanned past unmatched messages;
    /// the test observation starts at the mailbox head before the native take.
    #[cfg(all(feature = "beam", any(test, feature = "test-observability")))]
    pub(crate) fn test_take_mailbox_message(
        &mut self,
        pid: &DreamPid,
    ) -> Result<Option<OwnedTerm>, SelectedFileDeviceMailboxTakeFailure> {
        self.with_resident_mut(pid, |process| process.inbox.reset_save());
        // Initial source admission deliberately yields before the inventory
        // recount. Each retry opens and restores the exact original lease;
        // the process-owned detach session retains the unconsumed candidate.
        for attempt in 0..64 {
            let result = FileDeviceServiceContext {
                state: &mut self.state,
                residents: &mut self.residents,
                work_performed: 0,
                _scope: std::marker::PhantomData,
            }
            .take_mailbox_message_with_disposition(pid, true);
            match result {
                Err(SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) if attempt < 63 => {}
                result => return result.map(|message| message.map(|(term, _)| term)),
            }
        }
        unreachable!("the final bounded attempt returns its typed outcome")
    }

    /// Force the next callback-complete counters build to retain its exact
    /// portable terminal for one inventory retry.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_selected_once_terminal_settlement_retry_after(skips: u8) {
        assert!(
            TEST_SELECTED_ONCE_TERMINAL_SETTLEMENT_RETRY
                .replace(Some(skips))
                .is_none(),
            "the once-terminal settlement retry seam is armed once"
        );
    }

    /// Force the next selected resident Action installation on this thread to
    /// retain its exact staged front for one scheduler retry.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_selected_resident_action_install_retry() {
        // An empty `run_one` retries Action after inbound work and once more
        // while checking spawn activation before it reports the retained
        // Action. Cover both bounded attempts as one observable owner turn.
        TEST_SELECTED_RESIDENT_ACTION_INSTALL_RETRY.set(2);
    }

    /// Refuse one fully prepared selected list-directory terminal before any
    /// warning or return publication.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_prim_file_list_dir_prepublication_refusal() {
        assert!(
            !TEST_SELECTED_PRIM_FILE_LIST_DIR_PREPUBLICATION_REFUSAL.replace(true),
            "the list_dir prepublication refusal seam is armed once"
        );
    }

    /// Take purpose-specific list-directory terminal attempt and warning
    /// publication observations from this scheduler thread.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_prim_file_list_dir_resume_observation() -> (usize, usize) {
        let attempts = TEST_SELECTED_PRIM_FILE_LIST_DIR_ATTEMPTS.replace(0);
        let warning_commits = TEST_SELECTED_PRIM_FILE_LIST_DIR_WARNING_COMMITS.replace(0);
        (attempts, warning_commits)
    }

    /// Refuse one Rust-host mailbox build after reserving its private output
    /// and inbox coordinate but before any heap or mailbox publication.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_selected_rust_host_mailbox_prepublication_refusal() {
        assert!(
            !TEST_SELECTED_RUST_HOST_MAILBOX_PREPUBLICATION_REFUSAL.replace(true),
            "the RustHost mailbox refusal seam is armed once"
        );
    }

    /// Observe whether one resident currently owns a staged Action index.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_resident_has_pending_action(&self, pid: &DreamPid) -> bool {
        self.residents
            .resident_has_pending_action(pid)
            .unwrap_or(false)
    }

    /// Submit one selected NIF callback document through the production
    /// stable-delivery route.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_selected_nif_callback_send(
        scheduler: &mut crate::Scheduler,
        target: &DreamPid,
        message: Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        scheduler.claim_test_resident_home();
        let mut callback = crate::SchedulerResourceCallbackEnv {
            kernel: &mut scheduler.kernel,
            _scope: std::marker::PhantomData,
        };
        dreamvm_bif_traits::NifResourceCallbackEnv::nif_send_selected(
            &mut callback,
            target,
            message,
        )
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn test_shutdown_residents_contained(&mut self) -> std::thread::Result<()> {
        self.shutdown_residents_contained()
    }

    /// Admit one parentless BEAM child through the production boundary path.
    ///
    /// Integration tests use this narrow entry point to observe the interval
    /// between publication and task installation. It returns only the owned
    /// PID and does not expose either process-state or resident-store
    /// authority.
    #[cfg(feature = "beam")]
    pub(crate) fn test_admit_pending_beam(
        &mut self,
        opts: SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        self.residents
            .admit_boundary_beam_child(&mut self.state, opts, intent)
    }

    /// Resolve one immutable route observation for integration tests.
    ///
    /// The observation carries no directory mutation authority and may become
    /// stale immediately. That is precisely the contract exercised by routed
    /// delivery after an exact resident generation closes.
    #[cfg(feature = "beam")]
    pub(crate) fn test_resolve_resident_route(
        &self,
        pid: &DreamPid,
    ) -> Result<dreamvm_process::ResolvedPidRoute, dreamvm_process::PidMigrationError> {
        self.state.pid_directory_handle().resolve_route(pid)
    }

    /// Copy the directory generation of one currently published resident.
    ///
    /// This is scalar test instrumentation. It exposes neither the directory
    /// handle nor mutation authority and remains meaningful when sibling
    /// routing is not installed for a single-scheduler fixture.
    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn test_resident_generation(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::DirectoryGeneration> {
        self.state.pid_directory_handle().directory_generation(pid)
    }

    /// Fail the next selected owner-exit monitor-tag reservation before its
    /// resident close is published.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_force_next_selected_owner_exit_monitor_tag_reservation_failure(&self) {
        self.state
            .test_force_next_selected_owner_exit_monitor_tag_reservation_failure();
    }

    /// Whether the current scheduler thread still holds the injected failure.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_selected_owner_exit_monitor_tag_reservation_failure_pending(&self) -> bool {
        self.state
            .test_selected_owner_exit_monitor_tag_reservation_failure_pending()
    }

    #[cfg(all(test, feature = "beam", feature = "fault-inject"))]
    pub(crate) fn test_refuse_next_schedule_trace_publication() {
        assert!(!TEST_SCHEDULE_TRACE_PREPUBLICATION_REFUSAL.replace(true));
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn test_pending_port_start_identity(
        &self,
        caller: &DreamPid,
    ) -> Option<dreamvm_term::Port> {
        let source = self
            .pending_selected_host_relationship
            .as_ref()?
            .2
            .first()?;
        if source.port_trace_phase != SelectedPortBirthTracePhase::StartPrefix {
            return None;
        }
        let start = source.port_start.as_ref()?;
        (start.caller == *caller).then(|| {
            start
                .identity
                .as_ref()
                .expect("original unexecuted start")
                .port()
                .clone()
        })
    }

    // Use the actual owner lender and collector while the accepted Home still
    // retains its prefix. This advances no bytecode and invokes no driver.
    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn test_collect_pending_port_start(&mut self, caller: &DreamPid) {
        use dreamvm_interp::{
            InterpreterExecutionRootLifecycle as Lifecycle, InterpreterExecutionRootRole as Role,
        };
        assert!(self.test_pending_port_start_identity(caller).is_some());
        self.nominate_pending_resident_service(caller, 0, 0)
            .unwrap();
        let limit = std::sync::atomic::AtomicU64::new(0);
        let address = self
            .residents
            .observe(caller)
            .unwrap()
            .expect("same original owner");
        let driven = self.drive_selected_beam(None, usize::MAX, Some((caller, address)), false, &Cell::new(false), &limit, None, |scope| {
            let (task, mut heap, mut resident, _) = scope.into_parts();
            assert_eq!(&resident.process().pid, caller);
            let (x, y) = task.interp.suspended_execution_root_extents();
            assert_eq!(task.interp.execution_root_counts(Lifecycle::Running { x_extent: x, y_extent: y }, false).get(Role::ResidentPortSource), 1);
            let plan = RootCountPlan::running(resident.process(), &task.interp, x, y, task.parked_apply_task());
            let minimum = resident.process().flags.min_heap_size;
            let reserve = task.interp.stack_words.saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS);
            let lexical = task.interp.current_dispatch_literal_semantic_authority().expect("original activated caller");
            let commit = lexical.consume(|capability| resident.with_running_root_inventory(task, x, y, plan, |lease, inventory| {
                let mut zero = None;
                let commit = heap.collect_with_region_root_inventory_and_max_heap_semantics_lexical(
                    lease, &capability, dreamvm_term::RegionSetCollectionKind::Full, minimum, dreamvm_gc::ProcessRegionCollectionCapacity::new(reserve, reserve, 0),
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, retained, post) = inventory.into_process_region_collection_parts();
                        zero = Some(retained);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((roots, post, None))
                    },
                ).expect("actual complete inventoried result collection");
                drop(zero);
                commit
            })).expect("actual BEAM root lender");
            assert!(!commit.retirement_incident);
            task.interp.charge_reductions(u32::try_from(commit.reduction_cost).unwrap_or(u32::MAX));
            assert_eq!(task.interp.execution_root_counts(Lifecycle::Running { x_extent: x, y_extent: y }, false).get(Role::ResidentPortSource), 1);
        }, |_, _, _| {}).unwrap().expect("original waiting owner has its nominated service turn");
        assert!(driven.prepared_terminal.is_none());
        assert!(self.test_pending_port_start_identity(caller).is_some());
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_trace_pattern_detach_installed(&self, pid: &DreamPid) -> bool {
        self.with_beam_task(pid, |task| {
            let Some(crate::task::PendingResidentMaterialization::TracePatternSource(request)) =
                task.pending_resident_materialization.as_ref()
            else {
                return false;
            };
            task.interp
                .selected_trace_pattern_detach_installed(request)
                .expect("the retained source request remains qualified")
        })
        .unwrap_or(false)
    }

    /// Observe whether one BEAM task retains the continuation paired with its
    /// pending direct process-BIF future.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_has_parked_direct_process_bif_trap(&self, pid: &DreamPid) -> bool {
        self.with_beam_task(pid, |task| task.interp.has_parked_direct_process_bif_trap())
            .unwrap_or(false)
    }

    /// Observe the original imported request holder without projecting its word.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_has_resident_introspect_source(&self, pid: &DreamPid) -> bool {
        self.with_beam_task(pid, |task| task.interp.has_resident_introspect_source())
            .unwrap_or_else(|| {
                self.with_resident(pid, |process| {
                    process.has_selected_taskless_introspect_source()
                })
                .unwrap_or(false)
            })
    }

    /// Observe only whether one BEAM task retains a resident yielding BIF.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_has_resident_yielding_bif(&self, pid: &DreamPid) -> bool {
        self.with_beam_task(pid, |task| task.interp.has_resident_yielding_bif())
            .unwrap_or(false)
    }

    /// Observe only whether one BEAM task retains its completed return.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_has_completed_return(&self, pid: &DreamPid) -> bool {
        self.with_beam_task(pid, |task| task.interp.completed_return_installed())
            .unwrap_or(false)
    }

    /// Stage a real selected major-GC request without exporting resident roots.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_request_major_gc(
        &mut self,
        target: &DreamPid,
        requester: &DreamPid,
        request_id: i64,
    ) -> bool {
        self.test_request_gc(
            target,
            requester,
            request_id,
            dreamvm_process::GcRequest::Major,
        )
    }

    /// Stage either real collection mode through the selected system task.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_request_gc(
        &mut self,
        target: &DreamPid,
        requester: &DreamPid,
        request_id: i64,
        mode: dreamvm_process::GcRequest,
    ) -> bool {
        let route = self
            .state
            .prepare_resident_delivery_route(target)
            .expect("reserve test GC delivery route");
        let Some(route) = route else {
            return false;
        };
        let mut roots = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1)
            .expect("reserve test GC request identifier");
        roots.push(OwnedTerm::portable_small(request_id).expect("small test GC request ID"));
        let roots = dreamvm_term::OwnedTermCohort::from_preallocated(roots)
            .expect("retain test GC request identifier");
        let delivery = route
            .prepare_system_task(
                roots,
                requester.clone(),
                SystemTaskKind::GarbageCollect { mode },
                None,
            )
            .expect("prepare selected test GC request");
        self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        })
        .unwrap_or_else(|_| panic!("test GC request retirement panicked"))
    }

    /// Publish one owned test message through the real selected ingress.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_deliver_owned_message(
        &mut self,
        target: &DreamPid,
        payload: OwnedTerm,
    ) -> bool {
        let route = self
            .state
            .prepare_resident_delivery_route(target)
            .expect("reserve test message delivery route");
        let Some(route) = route else {
            return false;
        };
        let message = dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
            payload,
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("test_driver")),
        )
        .unwrap_or_else(|_| panic!("reserve selected test message source"));
        let delivery = route
            .prepare_user_message(message)
            .unwrap_or_else(|_| panic!("prepare selected test message delivery"));
        self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        })
        .unwrap_or_else(|_| panic!("test message retirement panicked"))
    }

    /// Observe a callback-complete counters terminal without exporting it.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_selected_once_terminal_observation(
        &mut self,
        pid: &DreamPid,
    ) -> Option<(usize, i32, bool)> {
        self.with_beam_task_mut(pid, |task| {
            let roots = task
                .interp
                .test_resident_stateless_bif_once_terminal_root_count()?;
            Some((
                roots,
                task.interp.fcalls,
                task.pending_resident_materialization.is_some(),
            ))
        })
        .flatten()
    }

    /// Observe the rooted offender retained by a map-size badmap retry.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_selected_map_size_badmap_observation(
        &self,
        pid: &DreamPid,
    ) -> Option<(usize, bool)> {
        self.with_beam_task(pid, |task| {
            task.interp
                .test_resident_map_size_badmap_argument_root_count()
                .map(|roots| (roots, task.pending_resident_materialization.is_some()))
        })
        .flatten()
    }

    /// Qualify an ordinary receive park in an exact activated fixture function.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_at_receive_boundary(
        &self,
        pid: &DreamPid,
        module_name: &str,
        function_name: &str,
        arity: u32,
    ) -> bool {
        self.test_receive_boundary(pid, module_name, function_name, arity, false)
    }

    /// Qualify the original query helper after its complete selective scan.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_at_process_info_receive_boundary(&self, pid: &DreamPid) -> bool {
        self.test_receive_boundary(pid, "erts_internal", "await_result", 1, true)
    }

    /// Observe only the original source-free owner query while it awaits its
    /// captured completion. A genuine trap or receive helper cannot satisfy it.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_at_process_info_owner_query_boundary(&self, pid: &DreamPid) -> bool {
        self.with_resident(pid, |process| process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_none()) == Some(true)
            && self.with_beam_task(pid, |task| {
                matches!(task.pending_resident_materialization.as_ref(),
                    Some(crate::task::PendingResidentMaterialization::ProcessInfoProbe(pending))
                        if pending.validates(&task.interp) && matches!(pending.phase, crate::process_info_probe::ProcessInfoProbePhase::Running))
                    && task.reduction_accounting.open
            }) == Some(true)
    }

    /// Discard one original queued probe as fixed-home receiver retirement
    /// would. Keep every unrelated query on its original local lane.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_discard_process_info_probe_query(&mut self) -> bool {
        let mut discarded = false;
        for query in self.take_queries() {
            if !discarded
                && matches!(
                    &query,
                    dreamvm_node_substrate::SubstrateQuery::ProcessInfoProbe(_)
                )
            {
                drop(query);
                discarded = true;
            } else if let Err(rejected) = self.query_tx.send(query) {
                drop(rejected);
            }
        }
        discarded
    }

    /// Read only the original private query's remaining logical allowance.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_process_info_probe_allowance(&self, pid: &DreamPid) -> Option<(i64, bool)> {
        self.with_beam_task(pid, |task| {
            matches!(
                task.pending_resident_materialization.as_ref(),
                Some(crate::task::PendingResidentMaterialization::ProcessInfoProbe(_))
            )
            .then_some((
                i64::from(task.interp.fcalls),
                task.reduction_accounting.open,
            ))
        })
        .flatten()
    }

    /// Read the actual frozen reply and retained allowance without advancing it.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_process_info_probe_frozen_result(
        &self,
        pid: &DreamPid,
    ) -> Option<(dreamvm_term::OwnedTerm, i64, bool)> {
        self.with_beam_task(pid, |task| {
            let Some(crate::task::PendingResidentMaterialization::ProcessInfoProbe(pending)) =
                task.pending_resident_materialization.as_ref()
            else {
                return None;
            };
            let crate::process_info_probe::ProcessInfoProbePhase::Completed(completion) =
                &pending.phase
            else {
                return None;
            };
            let dreamvm_node_substrate::process_info_probe::ProcessInfoProbeResult::Ready {
                owned: Some(owned),
                ..
            } = &completion.result
            else {
                return None;
            };
            Some((
                owned.first()?.clone(),
                i64::from(task.interp.fcalls),
                task.reduction_accounting.open,
            ))
        })
        .flatten()
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    fn test_receive_boundary(
        &self,
        pid: &DreamPid,
        module_name: &str,
        function_name: &str,
        arity: u32,
        allow_unmatched: bool,
    ) -> bool {
        if !matches!(self.residents.resident_has_pending_action(pid), Ok(false))
            || self.with_resident(pid, |process| {
                matches!(process.status, dreamvm_process::ProcessStatus::Waiting)
                    && process.pending_trap.is_none()
                    && !process.has_pending_system_gc()
                    && !process.has_pending_system_code_checks()
                    && !process.has_pending_internal_system_code_checks()
                    && !process.has_pending_system_task_signal()
                    && !process.has_staged_arrival()
                    && if allow_unmatched {
                        !process.inbox.has_unscanned_message()
                    } else {
                        process.inbox.message_len() == 0
                    }
            }) != Some(true)
        {
            return false;
        }
        if self.has_pending_gc_purpose(pid) {
            return false;
        }
        self.with_beam_task(pid, |task| {
            if task.pending_resident_materialization.is_some()
                || task.pending_hibernate_collection.is_some()
                || task.interp.has_resident_yielding_bif()
            {
                return false;
            }
            let Some(owner) = task.interp.current_dispatch_activated_module() else {
                return false;
            };
            let module = owner.module();
            let Some(function) = module.function_at_ip(task.interp.ip) else {
                return false;
            };
            if owner
                .atom(module.name)
                .map(|atom| atom.atom().as_str() == module_name)
                != Some(true)
                || owner
                    .atom(function.name)
                    .map(|atom| atom.atom().as_str() == function_name)
                    != Some(true)
                || function.arity != arity
            {
                return false;
            }
            // Wait parks at its original receive-start label. Skip only the
            // loader's label and line markers, never an executable operation.
            module.instructions[task.interp.ip..]
                .iter()
                .find(|instruction| {
                    !matches!(
                        instruction,
                        dreamvm_ir::Instruction::Label { .. }
                            | dreamvm_ir::Instruction::Line { .. }
                    )
                })
                .is_some_and(|instruction| {
                    matches!(instruction, dreamvm_ir::Instruction::LoopRec { .. })
                })
        })
        .unwrap_or(false)
    }

    /// Observe only the scalar heap state of one selected resident.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_selected_process_heap_observation(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::ProcessHeapObservation> {
        self.residents.process_heap_observation(pid).ok().flatten()
    }

    /// Take the number of selected resident-build retirement reports emitted
    /// on this scheduler test thread.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_take_selected_resident_build_retirement_reports() -> usize {
        TEST_SELECTED_RESIDENT_BUILD_RETIREMENT_REPORTS.with(|reports| reports.replace(0))
    }

    /// Exercise only the recovering pending-seat transaction for selected
    /// integration evidence. This does not arm an interpreter continuation;
    /// paired run-loop behavior is proved by real process-BIF fixtures.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_install_pending_direct_process_bif_trap(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> Result<(), dreamvm_process::TrapFuture> {
        self.with_resident_owner(|owner| owner.install_pending_direct_process_bif_trap(pid, future))
    }

    // Native unit fixtures use the same selected admission and scoped operation
    // paths as the BEAM scheduler's test instrumentation.
    #[cfg(all(test, not(feature = "beam")))]
    pub(crate) fn test_admit_resident(&mut self, opts: SpawnOpts) -> DreamPid {
        self.spawn_resident(opts)
    }

    #[cfg(all(test, not(feature = "beam")))]
    pub(crate) fn test_resident_count(&self) -> usize {
        self.resident_count()
    }

    #[cfg(all(test, not(feature = "beam")))]
    pub(crate) fn test_contains_resident(&self, pid: &DreamPid) -> bool {
        self.contains_resident(pid)
    }

    #[cfg(all(test, not(feature = "beam")))]
    pub(crate) fn test_with_resident_ops<R>(
        &mut self,
        run: impl for<'scope, 'owner> FnOnce(&mut ResidentOps<'scope, 'owner>) -> R,
    ) -> R {
        self.claim_resident_home()
            .expect("test resident operations run on the scheduler home thread");
        self.with_resident_ops(run)
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn test_with_rust_host_term_scope<R>(
        &mut self,
        pid: &DreamPid,
        inspect: impl for<'scope> FnOnce(
            &'scope dreamvm_process::Process,
            &mut dreamvm_gc::ProcessTermScope<'scope>,
        ) -> R,
    ) -> Option<R> {
        let (directory, key) = self.host_attachments.active_identity(pid)?;
        let (_state, residents, _native_owner) = self
            .split_rust_host_gc_owner(
                pid,
                directory,
                crate::host_attachment::RustHostEffectPurpose::Live,
            )
            .ok()?;
        let mut lease = residents.lease_pid(pid).ok()??;
        let observed = lease.with_rust_host_gc_scope(key, |process, mut scope, _store_roots| {
            inspect(process, &mut scope)
        });
        lease.restore_origin().ok()?;
        observed.ok()
    }

    #[cfg(all(test, not(feature = "beam")))]
    pub(crate) fn test_with_resident<R>(
        &self,
        pid: &DreamPid,
        inspect: impl for<'scope> FnOnce(&'scope dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.with_resident(pid, inspect)
    }

    #[cfg(all(test, not(feature = "beam")))]
    pub(crate) fn test_child_spawner_for(
        &self,
        parent: &DreamPid,
    ) -> Option<crate::spawn_child::ResidentChildSpawner> {
        let parent = self.resident_pid(parent)?;
        let parent_key = LocalPidKey::validated(self.state.identity_domain(), &parent)?;
        let directory = self.state.pid_directory_handle();
        let generation = directory.directory_generation(&parent)?;
        Some(crate::spawn_child::ResidentChildSpawner::new(
            self.spawn_child_sender(),
            parent,
            parent_key,
            generation,
            directory,
        ))
    }
}
