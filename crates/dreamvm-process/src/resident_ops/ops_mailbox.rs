//! `ResidentOps` mailbox and receive methods.

use super::*;

impl<'a, 'heap> ResidentOps<'a, 'heap> {
    /// Begin or acknowledge the original instruction's outer-queue fetch.
    /// Prefix progress belongs to the existing resident Service owner.
    #[doc(hidden)]
    pub fn begin_exact_current_inbox_fetch(
        &mut self,
        kind: ResidentInboxFetchKind,
    ) -> ResidentInboxFetchStep {
        let current = self
            .current
            .as_mut()
            .expect("an inbox fetch requires the exact current resident");
        let step =
            self.backend
                .begin_current_inbox_fetch(Some(&mut *current.process), current.key, kind);
        self.slot_requests
            .requests()
            .set_required_prefix_service_pending(matches!(
                step,
                ResidentInboxFetchStep::Service { .. }
            ));
        step
    }

    /// Consume only the completed fetch retained for this original opcode.
    #[doc(hidden)]
    pub fn acknowledge_exact_current_inbox_fetch(&mut self, kind: ResidentInboxFetchKind) -> bool {
        let acknowledged = self.backend.acknowledge_current_inbox_fetch(
            self.current.as_mut().map(|current| &mut *current.process),
            kind,
        );
        if acknowledged {
            self.slot_requests
                .requests()
                .set_required_prefix_service_pending(false);
        }
        acknowledged
    }

    /// Inspect the existing BEAM cursor inside its owner-fetched prefix.
    #[doc(hidden)]
    pub fn exact_current_has_private_receive_candidate(&self) -> bool {
        self.read_current_process(|process| {
            process.is_some_and(|process| process.inbox.has_private_receive_candidate())
        })
    }

    /// Retain local signal work without fetching a later outer suffix.
    #[doc(hidden)]
    pub fn begin_exact_current_private_signal_drain(&mut self) -> bool {
        let pending = self.read_current_process(|process| {
            process.is_some_and(|process| {
                !process.inbox.has_private_receive_candidate()
                    && (process.inbox.has_middle_receive_entries()
                        || process.inbox.has_private_receive_signal())
            })
        });
        let current = self
            .current
            .as_mut()
            .expect("private receive service requires the exact resident");
        let pending = self.backend.begin_current_private_signal_drain(
            Some(&mut *current.process),
            current.key,
            pending,
        );
        self.slot_requests
            .requests()
            .set_required_prefix_service_pending(pending);
        pending
    }

    /// Try the original slot's non-suspending same-owner send consumer.
    /// A miss publishes nothing and leaves owning settlement available.
    #[doc(hidden)]
    pub fn try_fitting_owner_local_send(
        &mut self,
        target: FittingOwnerLocalSendTarget<'_>,
        message: ExecutionWord,
        priority: bool,
    ) -> (FittingOwnerLocalEffectResult, Option<u32>) {
        let Some(current) = self.current.as_mut() else {
            return (FittingOwnerLocalEffectResult::Miss, None);
        };
        let Some(source) = self.current_heap else {
            return (FittingOwnerLocalEffectResult::Miss, None);
        };
        let mut copy_debit = None;
        let result = source.with_current_scope(|scope| {
            self.backend.try_fitting_owner_local_effect(
                &mut *current.process,
                scope,
                current.pid,
                FittingOwnerLocalEffect::Send {
                    target,
                    message,
                    priority,
                    copy_debit: &mut copy_debit,
                },
            )
        });
        (result, copy_debit)
    }

    /// Try the non-suspending same-owner send consumer using an already-open
    /// [`dreamvm_gc::ProcessTermScope`] from the packed interpreter loop.
    #[doc(hidden)]
    pub fn try_fitting_owner_local_send_with_scope(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        target: FittingOwnerLocalSendTarget<'_>,
        message: ExecutionWord,
        priority: bool,
    ) -> (FittingOwnerLocalEffectResult, Option<u32>) {
        let Some(current) = self.current.as_mut() else {
            return (FittingOwnerLocalEffectResult::Miss, None);
        };
        let mut copy_debit = None;
        let result = self.backend.try_fitting_owner_local_effect(
            &mut *current.process,
            scope,
            current.pid,
            FittingOwnerLocalEffect::Send {
                target,
                message,
                priority,
                copy_debit: &mut copy_debit,
            },
        );
        (result, copy_debit)
    }

    /// Lend an original synchronous process effect and its result installer.
    /// A miss leaves the original invocation with its owning caller.
    #[doc(hidden)]
    pub fn try_fitting_process_bif_effect(
        &mut self,
        effect: FittingOwnerLocalEffect<'_>,
    ) -> FittingOwnerLocalEffectResult {
        let (Some(current), Some(source)) = (self.current.as_mut(), self.current_heap) else {
            return FittingOwnerLocalEffectResult::Miss;
        };
        source.with_current_scope(|scope| {
            self.backend.try_fitting_owner_local_effect(
                &mut *current.process,
                scope,
                current.pid,
                effect,
            )
        })
    }

    /// Lend the same fitting process effect through an already-open current
    /// heap scope. The original invocation retains every refused outcome.
    #[doc(hidden)]
    pub fn try_fitting_process_bif_effect_with_scope(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        effect: FittingOwnerLocalEffect<'_>,
    ) -> FittingOwnerLocalEffectResult {
        let Some(current) = self.current.as_mut() else {
            return FittingOwnerLocalEffectResult::Miss;
        };
        self.backend.try_fitting_owner_local_effect(
            &mut *current.process,
            scope,
            current.pid,
            effect,
        )
    }

    /// Retire canceled native receive preparation while leaving its source unread.
    ///
    /// # Panics
    /// Panics if post-loan cancellation custody is not bound.
    #[doc(hidden)]
    pub fn cancel_native_mailbox_receive(&mut self, pid: &Pid) {
        let retirement = self
            .native_mailbox_detach_retirement
            .as_deref()
            .expect("native mailbox cancellation retains post-loan custody");
        if retirement.is_some() {
            return;
        }
        let cancellation = self.write_process(pid, |process| {
            let process = process?;
            let cancellation = process
                .resident_native_mailbox_detach_request()
                .and_then(|request| process.cancel_resident_native_mailbox_detach(request));
            process.clear_selected_native_ref_scan();
            cancellation
        });
        if let Some(cancellation) = cancellation {
            *self
                .native_mailbox_detach_retirement
                .as_deref_mut()
                .expect("native cancellation retains its scheduler retirement sink") =
                Some(cancellation);
        }
    }

    /// Reserve one exact current-process mailbox publication and mint its
    /// inert destination slots under the already-bound heap controller.
    ///
    /// The returned transaction exposes no word or slot. Its only fill
    /// terminal consumes a prepared GC installer for this same process.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns exact move-only publication owners without another allocation"
    )]
    pub fn prepare_exact_current_resident_message(
        &mut self,
        message: ResidentStagedMessage,
    ) -> Result<PreparedResidentInboxPublication, ResidentInboxPublicationPreparationError> {
        let placeholder = self
            .current_heap
            .expect("resident mailbox preparation requires the exact current heap controller")
            .nil();
        self.write_current_process(|process| {
            process
                .expect("the exact current resident remains seated during mailbox preparation")
                .prepare_resident_message_publication(placeholder, message)
        })
    }

    /// Whether the exact current resident retains a delivered monitor `DOWN`.
    ///
    /// This reads only purpose-specific scalar metadata. It never opens the
    /// process term heap or exposes the resident message word.
    #[doc(hidden)]
    pub fn has_exact_current_delivered_monitor_down(&self, monitor_ref: &DreamRef) -> bool {
        self.read_current_process(|process| {
            process.is_some_and(|process| {
                process.inbox.has_delivered_monitor_down(monitor_ref)
                    || process.has_deferred_monitor_down(monitor_ref)
            })
        })
    }

    /// Remove one materialized monitor `DOWN` from the exact current resident.
    ///
    /// The terminal is allocation-free and operates only on the inbox's
    /// private scalar DOWN identity. A wrong ref leaves every mailbox cursor,
    /// message count, and resident root count unchanged.
    #[doc(hidden)]
    pub fn remove_exact_current_delivered_monitor_down(&mut self, monitor_ref: &DreamRef) -> bool {
        self.write_current_process(|process| {
            process.is_some_and(|process| process.inbox.remove_delivered_monitor_down(monitor_ref))
        })
    }

    /// Seat one already reserved runtime mailbox as a taskless resident.
    ///
    /// The nonresident file-device bridge is the only host that mints its PID
    /// before its mailbox is seated, so the reservation arrives already
    /// armed and private and this call is what makes it resident. Answers
    /// `false`, consuming the reservation, when the supposedly fresh pid is
    /// already resident.
    ///
    /// The process record is built by the owner rather than the caller: the
    /// spawn defaults and identity domain it needs live in the owner's
    /// resident-independent half, and a caller that has neither half cannot
    /// reach them.
    pub fn publish_runtime_mailbox(&mut self, pid: &Pid, reservation: FreshPidReservation) -> bool {
        self.backend.publish_runtime_mailbox(
            self.current.as_mut().map(|current| &mut *current.process),
            pid,
            reservation,
        )
    }

    /// Whether the exact current selected receive cursor has an unread entry.
    ///
    /// The result is scalar and read-only. The mailbox payload, token, lane,
    /// and save position remain private to the resident owner; LoopRec is the
    /// sole operation that may install an exact candidate into a Task root.
    #[doc(hidden)]
    #[must_use]
    pub fn exact_current_has_unscanned_message(&self) -> bool {
        self.read_current_process(|process| {
            process.is_some_and(|process| process.inbox.has_unscanned_message())
        })
    }

    /// Take a pending I/O reply slot after its monitor reports DOWN.
    pub fn take_io_reply_waiter(
        &mut self,
        pid: &Pid,
        monitor_ref: &DreamRef,
    ) -> Option<IoReplyCell> {
        self.write_process(pid, |process| {
            process?.take_io_reply_waiter_for_resident_down(monitor_ref)
        })
    }

    /// Settle the one-shot observer half of a DOWN signal.
    ///
    /// Returns `(priority, deactivate_alias)`.
    pub fn settle_monitor_down(&mut self, pid: &Pid, monitor_ref: &DreamRef) -> (bool, bool) {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return (false, false);
            };
            let rare = process.rare_mut();
            rare.monitors_out.remove(monitor_ref);
            let priority = rare.priority_monitors_out.remove(monitor_ref);
            let deactivate_alias = rare.alias_monitors_out.remove(monitor_ref).is_some();
            (priority, deactivate_alias)
        })
    }

    /// Step the exact current resident through one BEAM selective-receive `loop_rec`.
    ///
    /// Combines outer-queue fetch acknowledgment, private signal drain, optional
    /// outer fetch with reduction charge tracking, and candidate installation
    /// into one atomic resident transaction.
    ///
    /// # Errors
    /// Returns rejection if the resident is missing, or the inbox candidate was modified.
    #[doc(hidden)]
    pub fn step_exact_current_beam_loop_rec(
        &mut self,
        target: &mut ExecutionWord,
    ) -> Result<LoopRecResidentStep, crate::ResidentReceiveCandidateRejection> {
        let current = self
            .current
            .as_mut()
            .ok_or(crate::ResidentReceiveCandidateRejection::Stale)?;

        let fetched = self.backend.acknowledge_current_inbox_fetch(
            Some(&mut *current.process),
            ResidentInboxFetchKind::Receive,
        );
        if fetched {
            self.slot_requests
                .requests()
                .set_required_prefix_service_pending(false);
        }

        let has_candidate = current.process.inbox.has_private_receive_candidate();
        let pending = !has_candidate
            && (current.process.inbox.has_middle_receive_entries()
                || current.process.inbox.has_private_receive_signal());
        let drain_pending = self.backend.begin_current_private_signal_drain(
            Some(&mut *current.process),
            current.key,
            pending,
        );
        self.slot_requests
            .requests()
            .set_required_prefix_service_pending(drain_pending);
        if drain_pending {
            return Ok(LoopRecResidentStep::SignalService {
                charge_fetch: false,
            });
        }

        let mut charge_fetch = false;
        if !fetched && !has_candidate {
            let step = self.backend.begin_current_inbox_fetch(
                Some(&mut *current.process),
                current.key,
                ResidentInboxFetchKind::Receive,
            );
            let (charge, service) = match step {
                ResidentInboxFetchStep::Complete { charge } => (charge, false),
                ResidentInboxFetchStep::Service { charge } => (charge, true),
            };
            self.slot_requests
                .requests()
                .set_required_prefix_service_pending(service);
            if service {
                return Ok(LoopRecResidentStep::SignalService {
                    charge_fetch: charge,
                });
            }
            charge_fetch = charge;

            let second_pending = !current.process.inbox.has_private_receive_candidate()
                && (current.process.inbox.has_middle_receive_entries()
                    || current.process.inbox.has_private_receive_signal());
            let second_drain_pending = self.backend.begin_current_private_signal_drain(
                Some(&mut *current.process),
                current.key,
                second_pending,
            );
            self.slot_requests
                .requests()
                .set_required_prefix_service_pending(second_drain_pending);
            if second_drain_pending {
                return Ok(LoopRecResidentStep::SignalService { charge_fetch });
            }
        }

        let candidate = current
            .process
            .inbox
            .install_current_resident_receive_candidate(target)?;
        crate::observe_selective_receive_scan!(self, candidate.is_some());
        Ok(LoopRecResidentStep::Ready {
            candidate,
            charge_fetch,
        })
    }

    /// Lend the current BEAM candidate into the resident receiver's
    /// reserved interpreter root slot.
    #[doc(hidden)]
    pub fn install_exact_current_receive_candidate(
        &self,
        target: &mut ExecutionWord,
    ) -> Result<Option<crate::ResidentReceiveCandidate>, crate::ResidentReceiveCandidateRejection>
    {
        self.read_current_process(|process| {
            process
                .ok_or(crate::ResidentReceiveCandidateRejection::Stale)?
                .inbox
                .install_current_resident_receive_candidate(target)
        })
    }

    /// Qualify the current BEAM cursor after a completed implicit receive.
    /// This lends no payload and changes neither cursor nor message.
    #[doc(hidden)]
    pub fn qualify_exact_current_beam_receive_cursor(
        &self,
    ) -> Result<Option<crate::ResidentReceiveCandidate>, crate::ResidentReceiveCandidateRejection>
    {
        self.read_current_process(|process| {
            process
                .ok_or(crate::ResidentReceiveCandidateRejection::Stale)?
                .inbox
                .current_beam_receive_candidate()
        })
    }

    /// Advance past one exact selected receive candidate without allocation.
    #[doc(hidden)]
    pub fn advance_exact_current_receive_candidate(
        &mut self,
        candidate: &crate::ResidentReceiveCandidate,
    ) -> Result<(), crate::ResidentReceiveCandidateRejection> {
        self.write_current_process(|process| {
            process
                .ok_or(crate::ResidentReceiveCandidateRejection::Stale)?
                .inbox
                .advance_resident_receive_candidate(candidate)
        })
    }

    /// Remove the exact current tokenless candidate inside its original loan.
    ///
    /// Traced candidates and armed timers retain owning settlement. A refusal
    /// changes neither the candidate nor its process-local timeout bookkeeping.
    ///
    /// # Panics
    /// Panics if the canonical commit loses its prevalidated candidate despite
    /// the exclusive current-process loan.
    #[doc(hidden)]
    pub fn try_remove_tokenless_current_receive(
        &mut self,
        candidate: &crate::ResidentReceiveCandidate,
    ) -> TokenlessReceiveRemoval {
        self.write_current_process(|process| {
            let Some(process) = process else {
                return TokenlessReceiveRemoval::NotRemoved;
            };
            if process.receive_timer.is_some() || process.has_selected_seq_trace_token() {
                return TokenlessReceiveRemoval::NotRemoved;
            }
            let prepared =
                process
                    .inbox
                    .with_resident_receive_candidate_words(candidate, |_, live_trace| {
                        live_trace.is_none().then(|| {
                            PreparedResidentReceiveRemoval::tokenless(candidate.generation())
                        })
                    });
            let Ok(Some(prepared)) = prepared else {
                return TokenlessReceiveRemoval::NotRemoved;
            };
            // The original candidate loan has ended; the sole process remains
            // exclusively borrowed through canonical removal and timer reset.
            commit_prepared_resident_receive_payload_from(process, prepared);
            let timer = process.take_armed_receive_timer();
            debug_assert!(timer.is_none());
            if process.flags.gc_request.is_none() && process.inbox.received_fragment_words() == 0 {
                TokenlessReceiveRemoval::RemovedNoGcPressure
            } else {
                TokenlessReceiveRemoval::RemovedCheckGc
            }
        })
    }

    /// Remove a tokenless candidate under the packed loop's existing heap loan.
    /// An exact local receive deadline can cancel through the same selected owner;
    /// unavailable entries and traced candidates retain ordinary settlement.
    #[doc(hidden)]
    pub fn try_remove_tokenless_current_receive_with_scope(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        candidate: &crate::ResidentReceiveCandidate,
    ) -> TokenlessReceiveRemoval {
        let removed = self.try_remove_tokenless_current_receive(candidate);
        if removed.is_removed() {
            return removed;
        }
        let Some(current) = self.current.as_mut() else {
            return TokenlessReceiveRemoval::NotRemoved;
        };
        let mut result = TokenlessReceiveRemoval::NotRemoved;
        let outcome = self.backend.try_fitting_owner_local_effect(
            &mut *current.process,
            scope,
            current.pid,
            FittingOwnerLocalEffect::TimedReceiveRemoval {
                candidate,
                result: &mut result,
            },
        );
        debug_assert_eq!(
            outcome == FittingOwnerLocalEffectResult::Published,
            result.is_removed()
        );
        result
    }

    /// Commit one trace-settled selected receive without allocation.
    #[doc(hidden)]
    pub fn commit_exact_current_receive_removal(
        &mut self,
        prepared: PreparedResidentReceiveRemoval,
    ) -> Option<DreamRef> {
        self.write_current_process(|process| {
            let process = process.expect("the exact current resident remains installed");
            commit_prepared_resident_receive_removal_from(process, prepared)
        })
    }

    /// Commit one trace-settled selected BEAM-fiber receive without allocating.
    #[doc(hidden)]
    pub fn commit_exact_current_fiber_receive_removal(
        &mut self,
        prepared: PreparedResidentFiberReceiveRemoval,
    ) -> Option<DreamRef> {
        self.write_current_process(|process| {
            let process = process.expect("the exact current resident remains installed");
            commit_prepared_resident_fiber_receive_removal_from(process, prepared)
        })
    }

    /// Reserve one original inbox terminal for the selected fiber receive and
    /// every deferred notification canceled by its complete reference cohort.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "refusal keeps the original receive and notification owners intact"
    )]
    pub fn prepare_exact_current_fiber_receive_monitor_flush(
        &mut self,
        receive: &PreparedResidentFiberReceiveRemoval,
        references: &[DreamRef],
    ) -> Result<
        (
            crate::PreparedDeferredMonitorFlush,
            crate::DeferredMonitorFlushRetirement,
        ),
        (),
    > {
        self.write_current_process(|process| {
            let process = process.ok_or(())?;
            let candidate = process
                .inbox
                .current_resident_receive_candidate(receive.removal.generation)
                .map_err(|_| ())?;
            process.prepare_deferred_monitor_flushes_with_receive(
                references,
                Some(crate::inbox::DeferredMonitorReceive::Fiber(candidate)),
            )
        })
    }

    /// Consume the selected receive and its cancellation from the same inbox
    /// snapshot. The caller seats the retirement carrier before this terminal.
    #[doc(hidden)]
    pub fn commit_exact_current_fiber_receive_monitor_flush(
        &mut self,
        receive: PreparedResidentFiberReceiveRemoval,
        flush: crate::PreparedDeferredMonitorFlush,
        retirement: &mut crate::DeferredMonitorFlushRetirement,
    ) -> Option<DreamRef> {
        self.write_current_process(|process| {
            let process = process.expect("the exact current resident remains installed");
            assert_eq!(
                process.fiber_wake_timer(),
                receive.fiber_wake_timer.as_ref(),
                "the fused terminal retains the original fiber timer"
            );
            let token = process
                .commit_deferred_monitor_flush_with_receive(flush, retirement)
                .expect("the fused cancellation retains its original receive");
            commit_prepared_resident_receive_token_from(process, receive.removal, token);
            process.take_fiber_wake_timer()
        })
    }

    /// Reserve the original selected await and all matching converted sources.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "refusal keeps the original receive and notification owners intact"
    )]
    pub fn prepare_exact_current_mailbox_await_monitor_flush(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Result<
        (
            crate::PreparedDeferredMonitorFlush,
            crate::DeferredMonitorFlushRetirement,
        ),
        (),
    > {
        self.write_current_process(|process| {
            process
                .ok_or(())?
                .prepare_selected_mailbox_await_monitor_flush(generation)
        })
    }

    /// Commit the original await and deferred cancellation under one snapshot.
    #[doc(hidden)]
    pub fn commit_exact_current_mailbox_await_monitor_flush(
        &mut self,
        generation: core::num::NonZeroU64,
        flush: crate::PreparedDeferredMonitorFlush,
        retirement: &mut crate::DeferredMonitorFlushRetirement,
    ) -> Option<crate::SelectedMailboxAwaitCleanup> {
        self.write_current_process(|process| {
            let process = process.expect("the original selected await remains installed");
            let (cleanup, token) = process.commit_selected_mailbox_await_terminal_with_flush(
                generation,
                Some((flush, retirement)),
            )?;
            if let Some((token, live_token)) = token {
                commit_selected_mailbox_await_token(process, token, live_token, &cleanup.monitor);
            }
            Some(cleanup)
        })
    }

    /// Commit the exact selected mailbox-await terminal after its return,
    /// cleanup, and optional receive tracing have been prepared.
    ///
    /// This removes the nil placeholder, applies the retained sequential-trace
    /// token, clears the process holder, and returns only rootless cleanup
    /// identities. It performs no allocation.
    #[doc(hidden)]
    pub fn commit_exact_current_selected_mailbox_await(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Option<crate::SelectedMailboxAwaitCleanup> {
        self.write_current_process(|process| {
            let process = process.expect("the exact mailbox-await resident remains installed");
            let (cleanup, token) = process
                .commit_selected_mailbox_await_terminal(generation)
                .expect("one selected mailbox terminal remains exact through commit");
            if let Some((token, live_token)) = token {
                commit_selected_mailbox_await_token(process, token, live_token, &cleanup.monitor);
            }
            Some(cleanup)
        })
    }

    /// Commit one selected inet mailbox forwarding removal without changing
    /// the old owner's unrelated receive timer.
    #[doc(hidden)]
    pub fn commit_exact_current_inet_control_forward(
        &mut self,
        prepared: PreparedResidentInetControlForward,
    ) {
        self.write_current_process(|process| {
            let process = process.expect("the exact inet old owner remains installed");
            commit_prepared_resident_receive_payload_from(process, prepared.removal);
        });
    }

    /// Detach and remove one exact current native-resident mailbox message.
    ///
    /// The payload and optional live sequential-trace label become immutable
    /// owners before the inbox entry, save pointers, root accounting, or
    /// receiver token changes. A detach rejection leaves all of those source
    /// fields unchanged. The resident label moves directly from the removed
    /// entry into the receiver's active token; only an owned copy paired with
    /// rootless scalar metadata can cross this call.
    ///
    /// # Panics
    /// Panics if the current resident and heap lack post-loan cancellation custody.
    #[doc(hidden)]
    pub fn take_native_mailbox_message_owned(
        &mut self,
        pid: &Pid,
    ) -> ResidentNativeMailboxTakeOutcome<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>>
    {
        self.take_native_mailbox_message_with_selection(
            pid,
            NativeMailboxTakeMode::Any,
            NativeMailboxOutput::Message(None),
            None,
            false,
        )
    }

    /// Detach one correlated reply or DOWN from the frozen ordinary cleanup prefix.
    ///
    /// # Panics
    /// Panics if the current resident and heap lack post-loan cancellation custody.
    #[doc(hidden)]
    pub fn take_native_request_cleanup_message_owned(
        &mut self,
        pid: &Pid,
        request_ref: DreamRef,
    ) -> ResidentNativeMailboxTakeOutcome<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>>
    {
        self.take_native_mailbox_message_with_selection(
            pid,
            NativeMailboxTakeMode::Any,
            NativeMailboxOutput::Message(None),
            Some(request_ref),
            true,
        )
    }

    /// Freeze the original resident inbox prefix for finite request retirement.
    #[doc(hidden)]
    pub fn begin_native_request_cleanup(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.begin_native_request_cleanup()
        })
    }

    /// Whether an accepted deferred publication remains in the frozen prefix.
    #[doc(hidden)]
    pub fn native_request_cleanup_has_deferred(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(Process::native_request_cleanup_has_deferred)
        })
    }

    /// Release the finite prefix after request cleanup and receive settlement.
    #[doc(hidden)]
    pub fn finish_native_request_cleanup(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.finish_native_request_cleanup();
            true
        })
    }

    /// Detach one service message with its original-parent classification.
    /// Suspended services select only system envelopes and that exact exit.
    ///
    /// # Panics
    /// Panics if the current resident and heap lack post-loan cancellation custody.
    #[doc(hidden)]
    pub fn take_native_service_message_owned(
        &mut self,
        pid: &Pid,
        suspended: bool,
    ) -> ResidentNativeMailboxTakeOutcome<
        Option<(
            OwnedTerm,
            Option<crate::OwnedSeqTraceToken>,
            ResidentNativeMessageKind,
        )>,
    > {
        let mut kind = ResidentNativeMessageKind::Message;
        let mode = if suspended {
            NativeMailboxTakeMode::System
        } else {
            NativeMailboxTakeMode::Service
        };
        let step = self.take_native_mailbox_message_with_selection(
            pid,
            mode,
            NativeMailboxOutput::Message(Some(&mut kind)),
            None,
            false,
        );
        ResidentNativeMailboxTakeOutcome {
            work_performed: step.work_performed,
            result: step
                .result
                .map(|message| message.map(|(message, token)| (message, token, kind))),
        }
    }

    /// Detach the original native dictionary without withdrawing inbox mail.
    ///
    /// # Panics
    /// Panics if the current resident and heap lack post-loan cancellation custody.
    #[doc(hidden)]
    pub fn take_native_sys_metadata_owned(
        &mut self,
        pid: &Pid,
    ) -> ResidentNativeMailboxTakeOutcome<Option<ResidentNativeSysMetadata>> {
        let mut metadata = None;
        let step = self.take_native_mailbox_message_with_selection(
            pid,
            NativeMailboxTakeMode::Metadata,
            NativeMailboxOutput::Metadata(&mut metadata),
            None,
            false,
        );
        ResidentNativeMailboxTakeOutcome {
            work_performed: step.work_performed,
            result: step.result.map(|_| metadata),
        }
    }

    fn take_native_mailbox_message_with_selection<'call>(
        &'call mut self,
        pid: &Pid,
        purpose: NativeMailboxTakeMode<'static>,
        output: NativeMailboxOutput<'call>,
        request_ref: Option<DreamRef>,
        request_cleanup: bool,
    ) -> ResidentNativeMailboxTakeOutcome<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>>
    {
        if !self.addresses_current(pid) {
            return ResidentNativeMailboxTakeOutcome {
                work_performed: 0,
                result: Ok(None),
            };
        }
        let Some(heap) = self.current_heap else {
            return ResidentNativeMailboxTakeOutcome {
                work_performed: 0,
                result: Ok(None),
            };
        };
        let retirement = self
            .native_mailbox_detach_retirement
            .as_deref_mut()
            .expect("a native mailbox take retains cancellation custody beyond the resident loan");
        self.backend.take_native_mailbox_message_owned(
            &mut *self
                .current
                .as_mut()
                .expect("a checked current resident remains bound")
                .process,
            pid,
            ResidentNativeMailboxTermScope {
                heap,
                purpose,
                request_ref,
                request_cleanup,
                output,
            },
            retirement,
        )
    }

    /// Advance a resident's selective-receive save position.
    pub fn advance_receive_save(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.inbox.advance_save();
            true
        })
    }

    /// Reset a resident's selective-receive cursor to the inbox head.
    pub fn reset_receive_save(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.inbox.reset_save();
            true
        })
    }

    /// Reset the interpreter actor's selective cursor.
    #[doc(hidden)]
    pub fn reset_actor_receive_save(&mut self, pid: &Pid) -> bool {
        self.write_actor_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.inbox.reset_save();
            true
        })
    }

    /// Finish the original receive timeout and reset its selective cursor.
    pub fn finish_receive_timeout(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.inbox.reset_save();
            process.flags.receive_timeout_started = false;
            true
        })
    }

    /// Finish the interpreter actor's timeout and reset its cursor.
    #[doc(hidden)]
    pub fn finish_actor_receive_timeout(&mut self, pid: &Pid) -> bool {
        self.write_actor_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.inbox.reset_save();
            process.flags.receive_timeout_started = false;
            true
        })
    }

    /// Retain the original receive's classified finite or infinity timeout.
    pub fn mark_receive_timeout_started(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.flags.receive_timeout_started = true;
            true
        })
    }

    /// Retain the interpreter actor's classified receive timeout.
    #[doc(hidden)]
    pub fn mark_actor_receive_timeout_started(&mut self, pid: &Pid) -> bool {
        self.write_actor_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.flags.receive_timeout_started = true;
            true
        })
    }

    /// Whether the original receive has already classified its timeout.
    #[must_use]
    pub fn receive_timeout_started(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.flags.receive_timeout_started)
        })
    }

    /// Observe the interpreter actor's classified receive timeout.
    #[doc(hidden)]
    #[must_use]
    pub fn actor_receive_timeout_started(&self, pid: &Pid) -> bool {
        self.read_actor_process(pid, |process| {
            process.is_some_and(|process| process.flags.receive_timeout_started)
        })
    }

    /// Whether one resident owns unfinished deferred message builders.
    #[must_use]
    pub fn has_deferred_message_builders(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(Process::has_deferred_message_builders)
        })
    }

    /// Apply one exact receive-after expiry and publish its wake obligation.
    pub fn fire_receive_timeout(&mut self, pid: &Pid, timer_ref: &DreamRef) -> bool {
        let wake = self.write_process(pid, |process| {
            let process = process?;
            if process.receive_timer.as_ref() != Some(timer_ref) {
                return None;
            }
            process.receive_timer = None;
            process.receive_timed_out = process.receive_timeout_ip.take();
            if process.wake_eligible() {
                process.status = ProcessStatus::Runnable;
            }
            Some(process.pid.clone())
        });
        let Some(wake) = wake else {
            return false;
        };

        drop(wake);
        true
    }

    /// Republish one exact native-fiber trap after its deadline expires.
    pub fn fire_fiber_wake(&mut self, pid: &Pid, timer_ref: &DreamRef) -> bool {
        let accepted = self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            if process.fiber_wake_timer() != Some(timer_ref) {
                return false;
            }
            process.take_fiber_wake_timer();
            process.flags.is_fiber && process.pending_trap.is_some()
        });
        accepted
            && self.backend.publish_pending_trap(
                self.current.as_mut().map(|current| &mut *current.process),
                pid,
            )
    }

    /// Register a one-shot I/O reply completion slot on a process.
    pub fn register_io_reply_waiter(
        &mut self,
        pid: &Pid,
        reply_ref: DreamRef,
        slot: IoReplyCell,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().io_reply_waiters.insert(reply_ref, slot);
            true
        })
    }

    /// Cancel an exact receive timer reference.
    pub fn cancel_receive_timer_ref(&mut self, timer_ref: &DreamRef) {
        self.backend.cancel_receive_timer_ref(
            self.current.as_mut().map(|current| &mut *current.process),
            timer_ref,
        );
    }

    /// Record one selective-receive scan when observability is enabled.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_selective_receive_scan(&mut self, found: bool) {
        self.backend.record_selective_receive_scan(found);
    }

    /// Record one selective-receive removal when observability is enabled.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_selective_receive_removal(&mut self) {
        self.backend.record_selective_receive_removal();
    }

    /// Restore a deferred-message signal to its original arrival slot.
    pub fn restore_deferred_message_signal(&mut self, pid: &Pid, index: usize, id: u64) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.inbox.restore_signal_in_place(
                    index,
                    Signal::DeferredMessage {
                        id,
                        publication: None,
                    },
                );
            }
        });
    }

    /// Reserve a receive marker slot at current watermarks on the current process.
    pub fn reserve_exact_current_recv_marker(&mut self) -> Option<i64> {
        self.write_current_process(|process| process.and_then(|p| p.inbox.reserve_recv_marker()))
    }

    /// Bind a reserved receive marker token to reference words on the current process.
    pub fn bind_exact_current_recv_marker(&mut self, token: i64, ref_words: Option<[u32; 3]>) {
        self.write_current_process(|process| {
            if let Some(process) = process {
                process.inbox.bind_recv_marker(token, ref_words);
            }
        });
    }

    /// Activate a bound receive marker on the current process.
    pub fn use_exact_current_recv_marker(&mut self, ref_words: Option<[u32; 3]>) -> bool {
        self.write_current_process(|process| {
            process.is_some_and(|p| p.inbox.use_recv_marker(ref_words))
        })
    }

    /// Clear receive marker slots on the current process.
    pub fn clear_exact_current_recv_marker(
        &mut self,
        ref_words: Option<[u32; 3]>,
        token: Option<i64>,
    ) {
        self.write_current_process(|process| {
            if let Some(process) = process {
                process.inbox.clear_recv_marker(ref_words, token);
            }
        });
    }
}

impl Process {
    /// Commit a tokenless timed receive through its exact cancellation owner.
    ///
    /// The cancellation closure must remove only the original local receive
    /// deadline, and leave its wheel unchanged on refusal. Every candidate and
    /// token check precedes that cancellation; the remaining commit is infallible.
    ///
    /// # Panics
    /// Panics if the exclusive owner loses its prevalidated candidate or timer.
    #[doc(hidden)]
    pub fn try_remove_timed_tokenless_receive(
        &mut self,
        candidate: &crate::ResidentReceiveCandidate,
        cancel: impl FnOnce(&DreamRef) -> bool,
    ) -> TokenlessReceiveRemoval {
        if self.has_selected_seq_trace_token() {
            return TokenlessReceiveRemoval::NotRemoved;
        }
        let Some(timer) = self.receive_timer.as_ref() else {
            return TokenlessReceiveRemoval::NotRemoved;
        };
        let prepared =
            self.inbox
                .with_resident_receive_candidate_words(candidate, |_, live_trace| {
                    live_trace
                        .is_none()
                        .then(|| PreparedResidentReceiveRemoval::tokenless(candidate.generation()))
                });
        let Ok(Some(prepared)) = prepared else {
            return TokenlessReceiveRemoval::NotRemoved;
        };
        if !cancel(timer) {
            return TokenlessReceiveRemoval::NotRemoved;
        }
        commit_prepared_resident_receive_payload_from(self, prepared);
        self.take_armed_receive_timer()
            .expect("the prevalidated timed receive clears its original deadline");
        if self.flags.gc_request.is_none() && self.inbox.received_fragment_words() == 0 {
            TokenlessReceiveRemoval::RemovedNoGcPressure
        } else {
            TokenlessReceiveRemoval::RemovedCheckGc
        }
    }
}
