//! Resident accessors and pending resident service.

use crate::process_kernel::*;

impl ProcessKernel {
    /// Borrow a pid only after proving it belongs to this kernel.
    pub(crate) fn local_pid_key<'pid>(&self, pid: &'pid DreamPid) -> Option<&'pid DreamPid> {
        pid.local_parts(self.state().identity_domain())?;
        Some(pid)
    }

    /// Number of coalesced resident-service nominations currently indexed.
    #[cfg(feature = "beam")]
    pub(crate) fn pending_resident_service_len(&self) -> usize {
        self.residents.pending_len(PendingResidentKind::Service)
    }

    /// Coalesce one resident-service retry under exact Store authority.
    #[cfg(feature = "beam")]
    pub(crate) fn nominate_pending_resident_service(
        &mut self,
        pid: &DreamPid,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        self.residents
            .nominate_pending_service(pid, attempt, retry_not_before_ms)
    }

    /// Observe one due service front without withdrawing its unwind authority.
    #[cfg(feature = "beam")]
    pub(crate) fn pending_resident_service_due(
        &mut self,
        now_ms: u64,
    ) -> Option<PendingResidentServiceObservation> {
        let candidates = self.residents.pending_len(PendingResidentKind::Service);
        for _ in 0..candidates {
            let observed = self.residents.pending_service_front()?;
            if observed.retry.retry_not_before_ms <= now_ms {
                return Some(observed);
            }
            self.residents.rotate_pending_service_front();
        }
        None
    }

    /// Observe the exact-generation resident at the owner-action FIFO front.
    #[cfg(feature = "beam")]
    pub(crate) fn pending_resident_action_front(&self) -> Option<DreamPid> {
        self.residents.pending_action_front_pid()
    }

    /// Snapshot the finite owner-action frontier for one scheduler turn.
    #[cfg(feature = "beam")]
    pub(crate) fn pending_resident_action_len(&self) -> usize {
        self.residents
            .pending_len(crate::resident_store::PendingResidentKind::Action)
    }

    /// Commit one exact routed owner action after its sibling handoff arrives.
    #[cfg(feature = "beam")]
    pub(crate) fn commit_routed_resident_action(
        &mut self,
        request: dreamvm_process::PreparedResidentPostleaseReconcile,
    ) -> bool {
        self.with_resident_owner(|owner| {
            let prepared = match ResidentOwner::prepare_postlease_reconcile(owner, request) {
                Ok(prepared) => prepared,
                Err(_) => return false,
            };
            ResidentOwner::commit_postlease_reconcile(owner, prepared);
            true
        })
    }

    /// Re-arm one still-current service observation after a retryable result.
    #[cfg(feature = "beam")]
    pub(crate) fn renew_pending_resident_service(
        &mut self,
        observed: &PendingResidentServiceObservation,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        self.residents
            .renew_pending_service_front(observed, attempt, retry_not_before_ms)
    }

    /// Remove one still-current completed service observation.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_pending_resident_service(
        &mut self,
        observed: &PendingResidentServiceObservation,
    ) -> Result<bool, ResidentSeatError> {
        self.residents.complete_pending_service_front(observed)
    }

    /// Retain a failed stable prefix for scheduler-owned relationship cleanup.
    pub(crate) fn finish_resident_staged_fatal(
        &mut self,
        pid: &DreamPid,
        mut fatal: ResidentRootlessStagedFatalContainment,
    ) {
        let preclose_panic = self
            .with_resident_owner(|owner| commit_contained_staged_failures(owner, &mut fatal))
            .err();
        let selected = self.select_resident_exit_with_mode(
            pid,
            fatal.reason,
            ResidentExitMode::Ordinary,
            preclose_panic,
            None,
        );
        let selected = match selected {
            Ok(selected) => selected,
            Err(error) => panic!(
                "resident terminal prevalidation must retain fatal prefix authority: {error:?}"
            ),
        };
        match selected {
            ResidentTerminalStart::Ready(selected) => {
                #[cfg(feature = "beam")]
                self.park_selected_owner_exit_retry(selected, 0, dreamvm_timer::now_ms());
                #[cfg(not(feature = "beam"))]
                self.finish_selected_resident_terminal(selected);
            }
            ResidentTerminalStart::Prepared(prepared) => {
                #[cfg(feature = "beam")]
                self.park_prepared_selected_owner_exit_retry(prepared, 0, dreamvm_timer::now_ms());
                #[cfg(not(feature = "beam"))]
                self.finish_prepared_selected_resident_terminal(prepared);
            }
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn resident_has_pending_relationship_trace(&mut self, pid: &DreamPid) -> bool {
        match self.residents.resident_has_pending_relationship_trace(pid) {
            Ok(pending) => pending,
            Err(error) => {
                self.exit_process_with_contained_incident(
                    pid,
                    ExitReason::SystemLimit,
                    Box::new(error),
                );
                false
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_online_runnable_resident(&self, online_count: usize) -> bool {
        self.residents.has_online_queued(online_count)
    }

    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn claim_resident_home(&mut self) -> Result<(), ResidentSeatError> {
        self.residents.claim_current_thread()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn runnable_resident_count(&self) -> usize {
        self.residents.queued_count()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn resident_run_queue_observer(
        &self,
    ) -> crate::resident_store::ResidentRunQueueObserver {
        self.residents.run_queue_observer()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn with_beam_task<R>(
        &self,
        pid: &DreamPid,
        read: impl FnOnce(&Task) -> R,
    ) -> Option<R> {
        self.residents.with_beam_task(pid, read).ok().flatten()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn with_beam_task_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut Task) -> R,
    ) -> Option<R> {
        self.residents.with_beam_task_mut(pid, write).ok().flatten()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn with_gc_seat<R>(
        &self,
        pid: &DreamPid,
        read: impl FnOnce(&Option<crate::run_loop::GcRetrySeat>) -> R,
    ) -> Option<R> {
        self.residents.with_gc_seat(pid, read).ok().flatten()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn with_gc_seat_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut Option<crate::run_loop::GcRetrySeat>) -> R,
    ) -> Option<R> {
        self.residents.with_gc_seat_mut(pid, write).ok().flatten()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_pending_gc_purpose(&self, pid: &DreamPid) -> bool {
        self.with_gc_seat(pid, |seat| {
            seat.as_ref().is_some_and(|seat| seat[0].is_some())
        })
        .unwrap_or(false)
    }

    /// The original admitted collection excludes heap mutation until its
    /// phase completes or a proven terminal discards its retained marks.
    #[cfg(feature = "beam")]
    pub(crate) fn gc_source_is_frozen(&self, pid: &DreamPid) -> bool {
        self.with_resident(
            pid,
            dreamvm_process::Process::persistent_literal_release_freezes_source,
        )
        .unwrap_or(false)
            || self
                .with_gc_seat(pid, |seat| {
                    seat.as_ref()
                        .and_then(|seat| seat[0].as_ref())
                        .is_some_and(crate::run_loop::PendingGc::freezes_source)
                })
                .unwrap_or(false)
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn gc_source_is_frozen(&self, pid: &DreamPid) -> bool {
        self.residents
            .with_native_gc_seat(pid, |seat| {
                matches!(
                    seat.as_ref().and_then(|seat| seat[0].as_ref()),
                    Some(dreamvm_gc::ProcessRegionCollectionAdmission::Resume(_))
                )
            })
            .ok()
            .flatten()
            .unwrap_or(false)
    }

    /// The literal release has completed its frozen unread scan and semantic
    /// check, so the enclosing OTP signal pass may finish before its later GC
    /// continuation runs.
    #[cfg(feature = "beam")]
    pub(crate) fn literal_release_signal_check_complete(&self, pid: &DreamPid) -> bool {
        self.with_resident(
            pid,
            dreamvm_process::Process::persistent_literal_release_signal_check_complete,
        )
        .unwrap_or(false)
            || self
                .with_gc_seat(pid, |seat| {
                    seat.as_ref()
                        .and_then(|seat| seat[0].as_ref())
                        .is_some_and(crate::run_loop::PendingGc::is_literal_release)
                })
                .unwrap_or(false)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn beam_task_count(&self) -> usize {
        self.residents.beam_task_count()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_beam_tasks(&self) -> bool {
        self.residents.has_beam_tasks()
    }

    /// The exact resident PID this owner holds for `pid`, if it holds one.
    pub(crate) fn resident_pid(&self, pid: &DreamPid) -> Option<DreamPid> {
        self.residents
            .resident_pid_if_alive(pid, false)
            .ok()
            .flatten()
            .cloned()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn resident_execution_kind(&self, pid: &DreamPid) -> Option<ResidentExecutionKind> {
        self.residents.resident_execution_kind(pid).ok().flatten()
    }

    /// Whether an exact VM-local PID names a resident of this owner.
    ///
    /// A shared read needs no lease, so this is an owner read rather than a
    /// `ResidentOps` binding.
    pub(crate) fn contains_resident(&self, pid: &DreamPid) -> bool {
        matches!(self.residents.observe(pid), Ok(Some(_)))
            || matches!(
                self.residents.resident_has_pending_owner_exit(pid),
                Ok(true)
            )
    }

    pub(crate) fn matches_local_resident_observation(
        &self,
        pid: &DreamPid,
        key: &LocalPidKey,
        generation: dreamvm_process::DirectoryGeneration,
    ) -> bool {
        self.residents
            .matches_local_observation(pid, key, generation)
            .unwrap_or(false)
    }

    /// Whether this owner holds no residents at all.
    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn has_no_residents(&self) -> bool {
        self.residents.is_empty()
    }

    /// Whether `target`'s current home is this owner.
    ///
    /// Needs both halves: a physically resident target is local even before
    /// its residency override is published, and only a pid this owner does not
    /// hold consults the state half's route and placement resolver. A caller
    /// that gets `false` forwards through [`Self::try_route_cross_sched`].
    pub(crate) fn home_is_local(&self, target: &DreamPid) -> bool {
        if target.local_parts(self.state.identity_domain()).is_none() {
            return false;
        }
        self.contains_resident(target)
            || self.state.cross_sched_home().is_none()
            || self.state.coordination_owner_home(target) == self.state.cross_sched_home()
    }

    /// Whether `target` is currently migrating to another scheduler.
    #[cfg(feature = "beam")]
    pub(crate) fn owner_route_is_moving(&self, target: &DreamPid) -> bool {
        if target.local_parts(self.state.identity_domain()).is_none() {
            return false;
        }
        match self.state.pid_directory_handle().resolve_route(target) {
            Ok(route) => matches!(
                route.state(),
                dreamvm_process::ResolvedPidRouteState::Moving { .. }
            ),
            // The directory deliberately withholds an admissible route while
            // its live arrival cell is Moving. That phase resolves as NotActive.
            Err(dreamvm_process::PidMigrationError::NotActive) => true,
            Err(_) => false,
        }
    }

    // -----------------------------------------------------------------------
    // Delivery and distribution boundaries
    //
    // Each of these needs BOTH halves at once -- the state half's directory,
    // routing, alias and name registries plus the target resident's mailbox --
    // so none of them splits. A store-backed owner keeps the same body and
    // reaches its residents through a visit instead of the local pid map.
    // -----------------------------------------------------------------------

    /// Establish a monitor on a registered name, answering whether the name
    /// resolved to a live target.
    #[cfg(feature = "beam")]
    pub(crate) fn monitor_by_name(
        &mut self,
        observer: &DreamPid,
        name: &AtomIndex,
        monitor_ref: DreamRef,
    ) -> bool {
        self.with_resident_owner(|owner| owner.monitor_by_name(observer, name, monitor_ref))
    }

    /// Every resident PID this owner holds.
    pub(crate) fn resident_pids(&self) -> Vec<DreamPid> {
        self.residents.resident_pid_list()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_trap_waiting_resident(&self) -> bool {
        self.residents
            .has_trap_waiting_resident()
            .expect("an idle trap query observes a coherent store")
    }

    /// Read every resident in turn without collecting their identities.
    ///
    /// The allocation-free enumeration: `ResidentStore::visit_residents` is its
    /// store counterpart. Use [`Self::resident_pids`] only when the caller
    /// must keep the identities past the walk.
    #[cfg(feature = "beam")]
    pub(crate) fn visit_residents(&self, visit: impl FnMut(&dreamvm_process::Process)) {
        self.residents.visit_residents(visit);
    }

    /// A stopped-scheduler snapshot of every resident, for crash rendering.
    #[cfg(feature = "beam")]
    pub(crate) fn resident_snapshot(&self) -> Vec<dreamvm_process::ProcessSnapshot> {
        let mut snapshots = Vec::with_capacity(self.residents.resident_count());

        self.residents
            .visit_residents_with_heap_observation(|process, heap| {
                let state = match &process.status {
                    ProcessStatus::Created => "Created",
                    ProcessStatus::Runnable => "Runnable",
                    ProcessStatus::Running => "Running",
                    ProcessStatus::Waiting => "Waiting",
                    ProcessStatus::TrapWaiting => "TrapWaiting",
                    ProcessStatus::Hibernated => "Hibernated",
                    ProcessStatus::Suspended => "Suspended",
                    ProcessStatus::Exiting(_) => "Exiting",
                    ProcessStatus::Exited => "Exited",
                };
                snapshots.push(dreamvm_process::ProcessSnapshot {
                    pid: process.pid.to_string(),
                    registered_name: self
                        .state
                        .registered_name(&process.pid)
                        .map(|name| name.as_str().to_owned()),
                    state: state.to_owned(),
                    message_queue_len: process.inbox.message_len() as u64,
                    spawned_as: process
                        .initial_call
                        .as_ref()
                        .map(|(module, function, arity)| {
                            format!(
                                "{}:{}/{}",
                                module.atom().as_str(),
                                function.atom().as_str(),
                                arity
                            )
                        }),
                    reductions: process.reductions,
                    stack_heap_words: heap.map_or(0, |heap| heap.live_words as u64),
                });
            });
        snapshots
    }

    /// Snapshot this stopped owner's physical lookup and route-authority work.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn resident_authority_observation(
        &self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        let mut snapshot = self.residents.resident_authority_observation();
        snapshot.merge_from(self.state.route_authority_observation());
        snapshot
    }

    /// Take and reset this stopped owner's physical authority counters.
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn take_resident_authority_observation(
        &mut self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        let mut snapshot = self.residents.take_resident_authority_observation();
        snapshot.merge_from(self.state.take_route_authority_observation());
        snapshot
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn resident_message_observation(
        &self,
    ) -> dreamvm_process::message_observation::MessageSnapshot {
        self.state.message_observation()
    }

    /// Whether this owner holds a live resident for `pid`.
    pub(crate) fn resident_is_alive(&self, pid: &DreamPid) -> bool {
        self.residents
            .resident_pid_if_alive(pid, false)
            .is_ok_and(|pid| pid.is_some())
    }

    /// Whether `pid` is observably live in this VM.
    ///
    /// Stronger than [`Self::resident_is_alive`]: it also refuses a resident
    /// holding a queued fatal exit, and falls back to the node-global live set
    /// for a local pid this owner does not hold. A shared read needs no lease,
    /// so this is an owner read rather than a `ResidentOps` binding.
    pub(crate) fn resident_is_alive_observed(&self, pid: &DreamPid) -> bool {
        self.residents
            .with_resident(pid, |process| {
                matches!(
                    process.status,
                    ProcessStatus::Created
                        | ProcessStatus::Runnable
                        | ProcessStatus::Running
                        | ProcessStatus::Waiting
                        | ProcessStatus::TrapWaiting
                        | ProcessStatus::Hibernated
                        | ProcessStatus::Suspended
                ) && !process.has_pending_fatal_exit()
            })
            .ok()
            .flatten()
            .unwrap_or_else(|| self.state.live_set_handle().contains(pid))
    }

    /// How many residents this owner currently holds.
    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn resident_count(&self) -> usize {
        self.residents.resident_count()
    }

    #[cfg(all(test, not(feature = "beam")))]
    pub(crate) fn try_test_admit_resident(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        self.try_spawn_resident(opts)
    }

    /// Read one resident held by this owner.
    pub(crate) fn with_resident<R>(
        &self,
        pid: &DreamPid,
        read: impl FnOnce(&dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.residents.with_resident(pid, read).ok().flatten()
    }

    /// Whether one selected arrival entry awaits this resident.
    #[cfg(any(feature = "beam", test))]
    pub(crate) fn resident_has_staged_ingress(&self, pid: &DreamPid) -> bool {
        self.with_resident(pid, dreamvm_process::Process::has_staged_arrival)
            .unwrap_or(false)
    }

    /// Whether a staged direct kill must precede a semantic Service barrier.
    pub(crate) fn resident_has_staged_high_priority_signal(&self, pid: &DreamPid) -> bool {
        self.with_resident(
            pid,
            dreamvm_process::Process::has_staged_arrival_high_priority_signal,
        )
        .unwrap_or(false)
    }

    /// Whether selected system-task work awaits the resident's exact FIFO
    /// ingress fold.
    #[cfg(feature = "beam")]
    pub(crate) fn resident_has_staged_system_task_work(&self, pid: &DreamPid) -> bool {
        self.with_resident(
            pid,
            dreamvm_process::Process::has_staged_arrival_system_task_work,
        )
        .unwrap_or(false)
    }

    /// Whether `pid` already has the sole durable resident-service retry.
    pub(crate) fn resident_has_pending_service(&self, pid: &DreamPid) -> bool {
        self.residents
            .resident_has_pending_service(pid)
            .unwrap_or(false)
    }

    /// Whether `pid` owns an unpublished receive-removal cutoff.
    #[cfg(feature = "beam")]
    pub(crate) fn resident_has_pending_receive_removal_service(&self, pid: &DreamPid) -> bool {
        self.residents
            .resident_has_pending_receive_removal_service(pid)
            .unwrap_or(false)
    }

    /// Whether a selected owner-exit purpose dominates ordinary wake work.
    pub(crate) fn resident_has_pending_owner_exit(&self, pid: &DreamPid) -> bool {
        self.residents
            .resident_has_pending_owner_exit(pid)
            .unwrap_or(false)
    }

    /// Mutate one resident held by this owner without changing its scheduling
    /// state.
    ///
    /// A status or priority change has to name its new run-queue membership
    /// and therefore has its own path; see
    /// `ResidentStore::with_resident_mut`, which enforces that.
    pub(crate) fn with_resident_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.residents.with_resident_mut(pid, write).ok().flatten()
    }

    /// Mutate one resident held by this owner, deriving its run-queue
    /// membership from the status the write leaves behind.
    ///
    /// [`Self::with_resident_mut`] deliberately cannot express a scheduling
    /// change. Under the resident store the run lanes *are* the membership,
    /// so a write that flips a resident to `Runnable` and then republishes its
    /// prior parked membership strands it on no lane, and the store's
    /// membership-preserving primitive rejects such a write outright. This is
    /// the entry for a site that does change status: the store derives the new
    /// membership from the transition, exactly as the removal walks do.
    ///
    /// It is not a wake. A caller that owes the resident a scheduler slot
    /// still nominates it; the two are idempotent.
    pub(crate) fn with_rescheduled_resident_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.residents
            .with_resident_body_disposed(pid, |body| {
                let process = &mut body.process;
                let before = process.status.clone();
                let value = write(process);
                let disposition = membership_for_status(&before, &process.status);
                (value, disposition)
            })
            .ok()
            .flatten()
    }

    /// Run one process-aware operation sequence against this owner's
    /// residents, with no resident of its own executing.
    ///
    /// This is the scheduler's own boundary binding: drain, cross-scheduler
    /// routing, introspection replies, diagnostic rendering, shutdown
    /// liveness. It is scoped rather than returned because the resident-store
    /// owner supplies `ResidentOps` through a stack-borrowed callback context
    /// that cannot outlive its call, and because keeping the binding in one
    /// place is what stops every consumer from naming the storage.
    ///
    /// A resident executing its own slice binds with its exact current pid
    /// instead; that path stays with the run loop, which owns the lease.
    pub(crate) fn with_resident_ops<R>(
        &mut self,
        run: impl for<'scope, 'owner> FnOnce(&mut ResidentOps<'scope, 'owner>) -> R,
    ) -> R {
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        ResidentOps::with_callbacks(&mut context, &ResidentCallbackContext::CALLBACKS, None, run)
    }

    /// Run one owner-shaped operation against this kernel's resident owner.
    ///
    /// [`Self::with_resident_ops`] is the semantic surface a BIF sees.
    /// This is the surface the SCHEDULER owns: publication of pending work,
    /// delivery and distribution variants, timers. Neither is a resident visit
    /// nor a state read, and both halves are needed at once, so each is a
    /// [`ResidentOwner`] method whose two implementations the backend
    /// differential compares.
    ///
    /// The closure names no storage. That is the point: the parameter type is
    /// whichever concrete owner this kernel holds, so the storage flip changes
    /// this one body and every call site follows.
    pub(crate) fn with_resident_owner<R>(
        &mut self,
        run: impl FnOnce(&mut ResidentCallbackContext<'_, '_>) -> R,
    ) -> R {
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        run(&mut context)
    }

    /// Whether one resident of this owner is alive.
    ///
    /// A shared read, so it is an owner read rather than a `ResidentOps`
    /// binding: `ResidentOps` needs `&mut`, and the callers that ask this are
    /// `&self` contexts filtering work whose owner may have died. A pid this
    /// owner does not hold answers `false`.
    ///
    /// Status-flag liveness, not the `erlang:is_process_alive/1` answer;
    /// The standalone [`ProcessTable::is_alive`] carries the shared OTP
    /// reasoning for the classification.
    #[cfg(feature = "beam")]
    pub(crate) fn is_alive(&self, pid: &DreamPid) -> bool {
        self.with_resident(pid, |process| {
            matches!(
                process.status,
                ProcessStatus::Created
                    | ProcessStatus::Runnable
                    | ProcessStatus::Running
                    | ProcessStatus::Waiting
                    | ProcessStatus::TrapWaiting
                    | ProcessStatus::Hibernated
                    | ProcessStatus::Suspended
            )
        })
        .unwrap_or(false)
    }

    /// Aggregate memory across this owner's residents.
    pub(crate) fn resident_memory_stats(&self) -> dreamvm_bif_traits::MemoryStats {
        let mut process_count = 0usize;
        let mut total_heap_words = 0usize;
        let mut total_message_queue_len = 0usize;

        self.residents
            .visit_residents_with_heap_observation(|process, heap| {
                process_count += 1;
                total_heap_words += heap.map_or(0, |heap| heap.live_words);
                total_message_queue_len += process.inbox.message_len();
            });
        dreamvm_bif_traits::MemoryStats {
            process_count,
            total_heap_words,
            total_message_queue_len,
        }
    }

    /// Snapshot resident processes on this kernel for `system_info(procs)`.
    #[cfg(feature = "beam")]
    pub(crate) fn process_snapshots(&self) -> Vec<dreamvm_process::ProcessSnapshot> {
        let domain = self.state.identity_domain();
        let names: HashMap<(u32, u32), AtomIndex> = self
            .state
            .registered_process_names()
            .into_iter()
            .filter_map(|(pid, name)| Some((pid.local_parts(domain)?, name)))
            .collect();
        let mut snapshots = Vec::new();
        self.residents
            .visit_residents_with_heap_observation(|process, heap| {
                let live_words = heap.map(|heap| heap.live_words as u64).unwrap_or(0);
                snapshots.push(crate::process_kernel::callbacks::snapshot_resident_process(
                    domain, &names, process, live_words,
                ));
            });
        snapshots
    }
}
