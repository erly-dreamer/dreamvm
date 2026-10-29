//! `ResidentOps` signals, system tasks, purges, traps and timers.

use super::*;

impl<'a, 'heap> ResidentOps<'a, 'heap> {
    /// Reserve one exact current-process signal publication and mint its inert
    /// role slots. The scheduler must next supply the complete RootInventory
    /// cohort install; this process facade exposes no mutable slot.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns exact move-only publication owners without another allocation"
    )]
    pub fn prepare_exact_current_resident_signal(
        &mut self,
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<PreparedResidentSignalPublication, ResidentSignalPublicationPreparationError> {
        let placeholder = self
            .current_heap
            .expect("resident signal preparation requires the exact current heap controller")
            .nil();
        self.write_current_process(|process| {
            process
                .expect("the exact current resident remains seated during signal preparation")
                .prepare_resident_signal_publication(placeholder, recipe)
        })
    }

    /// Take the next process signal, preferring an untrappable priority exit.
    pub fn take_next_signal(&mut self, pid: &Pid) -> Option<(Option<usize>, Signal)> {
        self.write_process(pid, |process| {
            let process = process?;
            if let Some(signal) = process.pop_high_prio_signal(false) {
                Some((None, signal))
            } else {
                process
                    .take_next_queued_signal(false)
                    .map(|(index, signal)| (Some(index), signal))
            }
        })
    }

    /// Whether the exact current resident has a signal awaiting owner service.
    ///
    /// This selected scalar observation exposes neither the signal nor any of
    /// its resident roots. Include the exact accepted arrival-owner prefix as
    /// well as folded inbox signals: an in-slot self publication is accepted
    /// before scheduler folding. Leave bytecode at the same instruction for
    /// the ProcessKernel service to fold and consume that prefix.
    #[doc(hidden)]
    #[must_use]
    pub fn exact_current_has_pending_signal(&self) -> bool {
        self.read_current_process(|process| {
            process.is_some_and(|process| process.pending_signal_len() != 0)
        })
    }

    /// Whether one resident has accepted process-introspection work.
    #[must_use]
    pub fn has_pending_introspect(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| !process.pending_introspect_is_empty())
        })
    }

    /// Take accepted introspection work with the resident metadata it observes.
    pub fn take_pending_introspect(
        &mut self,
        pid: &Pid,
    ) -> Option<(Vec<crate::PendingIntrospect>, GcInfoSnapshot, u64, bool)> {
        let mut gc_info = self.process_heap_observation(pid)?.gc_info;
        self.write_process(pid, |process| {
            let process = process?;
            if process.pending_introspect_is_empty() {
                return None;
            }
            let inbox_mbuf_words = process.inbox.effective_mbuf_words();
            gc_info.mbuf_size = gc_info.mbuf_size.max(inbox_mbuf_words);
            let reductions = process.reductions;
            let sensitive = process.flags.sensitive;
            Some((
                process.drain_pending_introspect(),
                gc_info,
                reductions,
                sensitive,
            ))
        })
    }

    /// Whether one resident has accepted process-code checks.
    #[must_use]
    pub fn has_pending_system_code_checks(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(Process::has_pending_system_code_checks)
        })
    }

    /// Take every accepted system code check for one resident.
    pub fn take_pending_system_code_checks(
        &mut self,
        pid: &Pid,
    ) -> Option<Vec<crate::PendingSystemCodeCheck>> {
        self.write_process(pid, |process| {
            Some(process?.drain_pending_system_code_checks())
        })
    }

    /// Prepare both pending holders before taking the boxed request signal.
    #[doc(hidden)]
    pub fn admit_next_selected_introspect(&mut self, pid: &Pid) -> SelectedSignalAdmission {
        self.backend.admit_next_selected_introspect(
            self.current.as_mut().map(|current| &mut *current.process),
            pid,
        )
    }

    /// Reserve and move one internal CPC only while its boxed signal is intact.
    #[doc(hidden)]
    pub fn admit_next_selected_internal_system_task(
        &mut self,
        pid: &Pid,
        encode_fenced: bool,
    ) -> SelectedSignalAdmission {
        use SelectedSignalAdmission as Admission;
        let classification = self.read_process(pid, |process| {
            let Some(process) = process else {
                return Admission::Exiting;
            };
            if !process.next_signal_is_selected_internal_system_task(encode_fenced) {
                return Admission::NotFront;
            }
            if matches!(
                process.status,
                ProcessStatus::Exiting(_) | ProcessStatus::Exited
            ) {
                Admission::Exiting
            } else {
                Admission::Accepted
            }
        });
        if classification != Admission::Accepted {
            return classification;
        }
        let committed = self.write_process(pid, |process| {
            let process = process?;
            if process.try_reserve_selected_internal_system_task().is_err() {
                return Some(false);
            }
            assert!(
                process.commit_next_selected_internal_system_task(encode_fenced,),
                "the boxed internal system task remains installed through reservation"
            );
            Some(true)
        });
        match committed {
            Some(true) => {
                self.slot_requests.requests().request_self_system_task();
                Admission::Accepted
            }
            Some(false) => Admission::Retry,
            None => Admission::Exiting,
        }
    }

    /// Re-publish one resident's parked async trap for the next scheduler
    /// poll.
    ///
    /// Answers whether the pid named a resident of this owner. The
    /// publication index is a scheduler-owned candidate set: a stale entry is
    /// harmless because the trap drain revalidates every candidate, but a
    /// missing entry leaves a `TrapWaiting` resident event-idle forever, so a
    /// path that returns `Poll::Pending` without an event to republish it owes
    /// this call.
    pub fn publish_pending_trap(&mut self, pid: &Pid) -> bool {
        self.backend.publish_pending_trap(
            self.current.as_mut().map(|current| &mut *current.process),
            pid,
        )
    }

    /// Publish one ordered process-liveness reply through caller ingress.
    #[doc(hidden)]
    pub fn publish_process_liveness_reply(
        &mut self,
        reply: crate::PreparedResidentSignalDelivery,
        alive: bool,
    ) -> std::thread::Result<bool> {
        self.backend.publish_process_liveness_reply(
            self.current.as_mut().map(|current| &mut *current.process),
            reply,
            alive,
        )
    }

    /// Publish the exact preadmitted group-leader status reply.
    #[doc(hidden)]
    pub fn publish_group_leader_reply(
        &mut self,
        reply: crate::PreparedResidentSignalDelivery,
        changed: bool,
    ) -> std::thread::Result<bool> {
        self.backend.publish_group_leader_reply(
            self.current.as_mut().map(|current| &mut *current.process),
            reply,
            changed,
        )
    }

    /// Publish one canonical internal code check and retain its caller wait.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn request_internal_system_code_check(
        &mut self,
        requester: &Pid,
        target: &Pid,
        module: AtomIndex,
    ) -> Result<dreamvm_resources::ProcessLivenessWait, ()> {
        self.backend.request_internal_system_code_check(
            self.current.as_mut().map(|current| &mut *current.process),
            requester,
            target,
            module,
        )
    }

    /// Publish one allocation-complete batch of selected hard-purge kills.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn publish_hard_purge_kills(&mut self, residents: &[Pid]) -> Result<bool, ()> {
        self.backend.publish_hard_purge_kills(
            self.current.as_mut().map(|current| &mut *current.process),
            residents,
        )
    }

    /// Whether one resident owns a parked purge scan.
    #[must_use]
    pub fn has_pending_purge_scan(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.pending_purge_scan.is_some())
            })
        })
    }

    /// Observe the interpreter actor's pending purge scan.
    #[doc(hidden)]
    #[must_use]
    pub fn actor_has_pending_purge_scan(&self, pid: &Pid) -> bool {
        self.read_actor_process(pid, |process| {
            process.is_some_and(|process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.pending_purge_scan.is_some())
            })
        })
    }

    /// Whether one resident owns a parked hard-purge scan.
    #[must_use]
    pub fn has_pending_hard_purge(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.pending_purge_scan.as_ref())
                    .is_some_and(|scan| scan.is_hard)
            })
        })
    }

    /// Install a parked code-purge scan on its coordinating resident.
    pub fn install_pending_purge_scan(&mut self, pid: &Pid, scan: crate::PendingPurgeScan) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().pending_purge_scan = Some(scan);
            true
        })
    }

    /// Install the interpreter actor's coordinating purge scan.
    #[doc(hidden)]
    pub fn install_actor_pending_purge_scan(
        &mut self,
        pid: &Pid,
        scan: crate::PendingPurgeScan,
    ) -> bool {
        self.write_actor_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().pending_purge_scan = Some(scan);
            true
        })
    }

    /// Take a parked code-purge scan from its coordinating resident.
    pub fn take_pending_purge_scan(&mut self, pid: &Pid) -> Option<crate::PendingPurgeScan> {
        self.write_process(pid, |process| {
            process?.rare_opt_mut()?.pending_purge_scan.take()
        })
    }

    /// Take the interpreter actor's coordinating purge scan.
    #[doc(hidden)]
    pub fn take_actor_pending_purge_scan(&mut self, pid: &Pid) -> Option<crate::PendingPurgeScan> {
        self.write_actor_process(pid, |process| {
            process?.rare_opt_mut()?.pending_purge_scan.take()
        })
    }

    /// Request self-GC and arm the interpreter's immediate-yield obligation.
    pub fn request_self_gc(&mut self, pid: &Pid, request: crate::GcRequest) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.request_gc(request);
            }
        });
        self.slot_requests.requests().request_self_gc();
    }

    /// Subscribe a resident to one native kernel signal source.
    pub fn subscribe_signal(&mut self, pid: Pid, signal: &str) {
        self.backend.subscribe_signal(pid, signal);
    }

    /// Read or cancel a native timer.
    pub fn access_native_timer(&mut self, timer_ref: &DreamRef, cancel: bool) -> Option<u64> {
        self.backend.access_native_timer(timer_ref, cancel)
    }

    /// Whether this scheduler has a due timer.
    #[must_use]
    pub fn has_due_timer(&self) -> bool {
        self.backend.has_due_timer()
    }

    /// Whether this scheduler has a pending trap candidate.
    #[must_use]
    pub fn has_pending_trap_candidates(&self) -> bool {
        self.backend
            .has_pending_trap_candidates(self.current.as_ref().map(|current| &*current.process))
    }

    /// Whether this scheduler has exact resident owner actions to settle.
    #[must_use]
    pub fn has_pending_resident_actions(&self) -> bool {
        self.backend
            .has_pending_resident_actions(self.current.as_ref().map(|current| &*current.process))
    }

    /// Select the next original owner-local instruction action.
    /// GC precedes system tasks, which precede signal drain. A yield consumes
    /// neither a later system-task request nor a later signal request. Selected
    /// self-signal work remains pending until its original Service completes.
    #[doc(hidden)]
    pub fn take_instruction_action(&mut self, preemptible: bool) -> ResidentInstructionAction {
        self.slot_requests
            .requests()
            .take_instruction_action(preemptible, self.slot_requests.prefix_service_is_retained())
    }

    /// Clear slot-local one-shot yield obligations before a resident runs.
    pub fn clear_slot_entry_one_shots(&mut self) {
        let prefix_needs_service = self.backend.slot_entry_prefix_needs_service(
            self.current.as_ref().map(|current| &*current.process),
        );
        let requests = self.slot_requests.requests();
        requests.reset_one_shots_at_slot_entry();
        requests.set_required_prefix_service_pending(prefix_needs_service);
    }

    /// Arm the immediate system-task yield obligation.
    pub fn arm_pending_self_system_task(&mut self) {
        self.slot_requests.requests().request_self_system_task();
    }

    pub(super) fn request_pending_self_signal_drain(&mut self) {
        self.backend.arm_pending_self_signal_drain(
            self.current.as_mut().map(|current| &mut *current.process),
        );
        self.slot_requests.requests().request_self_signal_drain();
    }

    /// Whether a resident traps exit signals.
    #[must_use]
    pub fn traps_exit(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.flags.trap_exit)
        })
    }

    /// Whether a timer's encoded arming home differs from this scheduler.
    #[must_use]
    pub fn timer_is_sibling_owned(&self, arming_home: usize) -> bool {
        self.backend.timer_is_sibling_owned(arming_home)
    }

    /// Read or cancel one scheduler-local timer.
    pub fn access_local_timer(
        &mut self,
        timer_ref: &DreamRef,
        now: u64,
        cancel: bool,
    ) -> Option<u64> {
        self.backend.access_local_timer(timer_ref, now, cancel)
    }

    /// Replace `trap_exit` and return its prior value.
    pub fn set_trap_exit(&mut self, pid: &Pid, value: bool) -> Option<bool> {
        self.write_process(pid, |process| {
            Some(SignalDispatch::process_flag_trap_exit(process?, value))
        })
    }

    /// Arm the native kernel-signal classifier for one resident.
    pub fn arm_kernel_signals(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .flags
                .arm_kernel(dreamvm_bif_traits::KernelMask::SIGNALS);
            true
        })
    }

    /// Arm the exact current resident to drain a selected self-originated port
    /// exit before another BEAM instruction executes.
    ///
    /// The stable publication terminal reports this duty only after the
    /// signal is visible. The scheduler-owned lexical port frame calls this
    /// immediately after that commit; no arbitrary pid or signal body crosses
    /// this narrow owner-local capability.
    #[doc(hidden)]
    pub fn arm_exact_current_port_self_signal_drain(&mut self) {
        assert!(
            self.current_pid().is_some(),
            "a selected port self-drain requires one exact current resident"
        );
        self.request_pending_self_signal_drain();
    }

    /// Accept one resident-rooted scheduler system task.
    #[doc(hidden)]
    pub fn accept_system_task(
        &mut self,
        pid: &Pid,
        requester: Pid,
        request_id: crate::signal_queue::ResidentSignalRoot,
        kind: crate::SystemTaskKind,
    ) {
        let accepted = self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            match kind {
                crate::SystemTaskKind::GarbageCollect { mode } => {
                    process.request_gc(mode);
                    process.push_pending_system_gc(crate::PendingSystemGc {
                        requester,
                        request_id: request_id.into(),
                        mode,
                        deferred_collection: false,
                    });
                }
                crate::SystemTaskKind::CheckProcessCode { module } => {
                    process.push_pending_system_code_check(crate::PendingSystemCodeCheck {
                        requester,
                        request_id: request_id.into(),
                        module,
                    });
                }
            }
            true
        });
        if accepted {
            self.slot_requests.requests().request_self_system_task();
        }
    }

    /// Charge reductions built by one taskless deferred-message slice.
    pub fn charge_reductions(&mut self, pid: &Pid, reductions: u32) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.reductions = process.reductions.saturating_add(u64::from(reductions));
            }
        });
    }

    /// Discard one already-drained arrival slot.
    pub fn discard_signal_slot(&mut self, pid: &Pid, index: usize) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.discard_signal_slot(index);
            }
        });
    }
}
