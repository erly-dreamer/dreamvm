//! The code purge intercepts.

use crate::*;

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    /// Orchestrate a `soft_purge/1` / `purge/1` over a per-process live-frame
    /// scan. This avoids using `spawn_intent` as a proxy for old-code frames.
    ///
    /// `is_hard` selects hard `purge` (kill processes with live old frames) vs
    /// soft `soft_purge` (refuse if any live old frame exists). Returns:
    /// - `None`: not orchestratable here (non-atom arg, or no code server);
    ///   the caller falls through to the legacy synchronous path.
    /// - `Some(Ok(DispatchStep))`: consumed, with either a synchronous answer
    ///   (no old generation -> nothing to scan) or a TRAP that fans the scan
    ///   out and resumes to collect.
    ///
    /// # Phases
    ///
    /// **Pass 1 (fan-out)**: `pending_purge_scan` is `None`. Resolve the old
    /// generation; if absent, answer synchronously (`soft_purge` -> `true`,
    /// `purge` -> `false`, matching OTP "nothing to purge"). Otherwise selected
    /// execution publishes a canonical internal `CheckProcessCode` system task
    /// to every other live process, retains stable caller-ingress Boolean waits
    /// in `pending_purge_scan`, and traps once on their shared barrier. Trap
    /// completion installs a private `ok` resume recipe at the already advanced
    /// post-call IP. The slot-entry finisher below consumes the scan exactly
    /// once; neither the call instruction nor this body is dispatched again.
    /// The default path retains its legacy reply-cell transport.
    ///
    /// **Collect + act**: `pending_purge_scan` is `Some` (all waits ready).
    /// Aggregate the verdicts (self + every candidate). `soft_purge` refuses
    /// (`false`) iff any process holds a live old frame, else removes the old
    /// generation (`true`). Hard purge enters the completion phase below.
    ///
    /// **Hard-purge completion**: route untrappable kills in batches of at
    /// most ten and re-trap until every pid in the current batch has left the
    /// VM live set. Remove old code only after the last non-self victim is
    /// reaped; if the caller itself holds old code, queue its kill last. This
    /// mirrors OTP's bounded monitor/`DOWN` loop without blocking a scheduler
    /// thread (`erts_code_purger.erl::check_proc_code/4`).
    pub(crate) fn try_purge_orchestrate(
        &mut self,
        is_hard: bool,
        return_shape: dreamvm_process::PurgeReturnShape,
        arity: u32,
        site: DispatchSite,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let is_tail = site.is_tail();

        let module_name = {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            }) {
                Ok(module) => module,
                Err(()) => return None,
            }
        };
        let module = AtomIndex::pack(module_name.clone(), 0, 0);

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
                return Some(
                    self.process
                        .replay_selected_compatibility_build(stateless_site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
        }
        let operation = ModuleActivationRetryOperation::OrdinaryPurge {
            is_hard,
            return_shape,
        };
        self.process
            .consume_module_activation_replay(operation, &module_name);
        let purpose = dreamvm_process::PendingPurgePurpose::Return(return_shape);
        match self.begin_purge_orchestration(
            module,
            is_hard,
            purpose,
            PurgePreparation::OldGeneration,
        )? {
            PurgeStart::NoOldGeneration => {
                let answer = if is_hard {
                    PurgeAnswer::from_shape(return_shape, false, false)
                } else {
                    PurgeAnswer::Boolean(true)
                };
                Some(self.finish_purge_answer(answer, site))
            }
            PurgeStart::Busy => Some(
                self.finish_purge_answer(PurgeAnswer::from_shape(return_shape, true, false), site),
            ),
            PurgeStart::FailedTerminal => Some(Err(self
                .process
                .request_bif_badarg_materialization("code", "purge", 1)
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))),
            PurgeStart::ActivationReserved(retry) => {
                self.process
                    .park_module_activation_retry(retry, operation, module_name);
                self.save_dispatch_module();
                Some(Err(InterpError::ModuleActivationPending {
                    resume_ip: self.process.ip,
                }))
            }
            PurgeStart::PermissionBusy(retry) => {
                self.process
                    .park_code_permission_retry(retry, operation, module_name);
                self.save_dispatch_module();
                Some(Err(InterpError::ModuleActivationPending {
                    resume_ip: self.process.ip,
                }))
            }
            PurgeStart::ExistingPurge(_) => Some(
                self.finish_purge_answer(PurgeAnswer::from_shape(return_shape, true, false), site),
            ),
            PurgeStart::Trapped(future) => {
                Some(self.bif_trap_step(future, is_tail, arity as usize))
            }
        }
    }

    pub(crate) fn finish_purge_answer(
        &mut self,
        answer: PurgeAnswer,
        site: DispatchSite,
    ) -> Result<DispatchStep, InterpError> {
        let is_tail = site.is_tail();
        let stateless_site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        self.process
            .prepare_selected_compatibility_build(
                stateless_site,
                is_tail,
                owner,
                answer.into_compatibility(),
            )
            .and_then(|()| self.finish_resident_stateless_bif_replay())
    }

    pub(crate) fn begin_purge_orchestration(
        &mut self,
        module: AtomIndex,
        is_hard: bool,
        purpose: dreamvm_process::PendingPurgePurpose,
        preparation: PurgePreparation,
    ) -> Option<PurgeStart> {
        let module_name = module.atom().clone();
        let ctx = self.proc_ctx.as_deref_mut()?;
        let server_arc = ctx.code_server.cloned()?;
        if self.process.cold.callable_purge_token.is_some() {
            return Some(PurgeStart::Busy);
        }
        let prepared = {
            let mut guard = server_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let permission = match guard
                .try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation)
            {
                dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
                dreamvm_code_server::CodePermissionAdmission::Busy(retry) => {
                    return Some(PurgeStart::PermissionBusy(retry));
                }
                dreamvm_code_server::CodePermissionAdmission::Closed => {
                    return Some(PurgeStart::FailedTerminal);
                }
            };
            self.process.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::Permission(permission),
            );
            let Some(ResidentCodeMutationRetirement::Permission(permission)) = self
                .process
                .gates
                .resident_code_mutation_retirement()
                .as_deref()
            else {
                unreachable!("purge preparation owns its mutation permission")
            };
            match preparation {
                PurgePreparation::OldGeneration => {
                    match guard.prepare_old_callable_purge(permission, &module_name) {
                        Ok(prepared) => prepared,
                        Err(_) => return Some(PurgeStart::FailedTerminal),
                    }
                }
                PurgePreparation::FailedOnLoad => {
                    return match guard.prepare_failed_on_load_purge(permission, &module_name) {
                        Ok(token) => {
                            drop(guard);
                            self.install_callable_purge_scan(
                                module,
                                token,
                                is_hard,
                                purpose,
                            )
                        }
                        Err(
                            dreamvm_code_server::PrepareFailedOnLoadPurgeError::Permission(_)
                            | dreamvm_code_server::PrepareFailedOnLoadPurgeError::CodeServerClosed
                            | dreamvm_code_server::PrepareFailedOnLoadPurgeError::NoModule {
                                ..
                            }
                            | dreamvm_code_server::PrepareFailedOnLoadPurgeError::NoCandidate {
                                ..
                            }
                            | dreamvm_code_server::PrepareFailedOnLoadPurgeError::NoOnLoad {
                                ..
                            }
                            | dreamvm_code_server::PrepareFailedOnLoadPurgeError::NotFailed {
                                ..
                            }
                            | dreamvm_code_server::PrepareFailedOnLoadPurgeError::AttemptIdentityExhausted,
                        ) => Some(PurgeStart::FailedTerminal),
                        Err(
                            dreamvm_code_server::PrepareFailedOnLoadPurgeError::ActivationReserved {
                                retry,
                                ..
                            },
                        ) => Some(PurgeStart::ActivationReserved(retry)),
                        Err(
                            dreamvm_code_server::PrepareFailedOnLoadPurgeError::NifLoadInFlight {
                                ..
                            }
                            | dreamvm_code_server::PrepareFailedOnLoadPurgeError::PurgeInProgress {
                                ..
                            },
                        ) => Some(PurgeStart::Busy),
                    };
                }
            }
        };
        let token = match prepared {
            PrepareCallablePurge::NoOldGeneration => {
                return Some(PurgeStart::NoOldGeneration);
            }
            PrepareCallablePurge::ActivationReserved(retry) => {
                return Some(PurgeStart::ActivationReserved(retry));
            }
            PrepareCallablePurge::AlreadyPending(retry)
            | PrepareCallablePurge::AlreadyKilling(retry)
                if purpose == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary =>
            {
                return Some(PurgeStart::ExistingPurge(retry));
            }
            PrepareCallablePurge::AlreadyPending(_)
            | PrepareCallablePurge::AlreadyKilling(_)
            | PrepareCallablePurge::AttemptIdentityExhausted => return Some(PurgeStart::Busy),
            PrepareCallablePurge::Prepared(token) => token,
        };
        self.install_callable_purge_scan(module, token, is_hard, purpose)
    }

    fn install_callable_purge_scan(
        &mut self,
        module: AtomIndex,
        token: CallablePurgeToken,
        is_hard: bool,
        purpose: dreamvm_process::PendingPurgePurpose,
    ) -> Option<PurgeStart> {
        let ctx = self.proc_ctx.as_deref_mut()?;
        self.process.cold.ensure_mut().callable_purge_token = Some(token);
        let self_erl = self.process.pid.clone();
        let requester = self.process.pid.clone();
        let mut candidate_pids = ctx.resident_ops.vm_live_pids();
        candidate_pids.retain(|pid| pid != &requester);
        let mut replies = Vec::new();
        if replies.try_reserve_exact(candidate_pids.len()).is_err() {
            if let Some(cold) = self.process.cold.as_mut_opt() {
                cold.callable_purge_token.take();
            }
            return Some(PurgeStart::Busy);
        }
        let mut poll_cells = Vec::new();
        if poll_cells.try_reserve_exact(candidate_pids.len()).is_err() {
            if let Some(cold) = self.process.cold.as_mut_opt() {
                cold.callable_purge_token.take();
            }
            return Some(PurgeStart::Busy);
        }
        for pid in candidate_pids {
            let wait = match ctx.resident_ops.request_internal_system_code_check(
                &requester,
                &pid,
                module.clone(),
            ) {
                Ok(wait) => wait,
                Err(()) => {
                    if let Some(cold) = self.process.cold.as_mut_opt() {
                        cold.callable_purge_token.take();
                    }
                    return Some(PurgeStart::Busy);
                }
            };
            poll_cells.push(wait.clone());
            replies.push((pid, wait));
        }

        let installed = ctx.resident_ops.install_actor_pending_purge_scan(
            &self_erl,
            dreamvm_process::PendingPurgeScan {
                module,
                is_hard,
                purpose,
                had_old: true,
                replies,
                completion: None,
            },
        );
        if !installed {
            if let Some(cold) = self.process.cold.as_mut_opt() {
                cold.callable_purge_token.take();
            }
            return Some(PurgeStart::Busy);
        }
        let mut next_pending = 0usize;
        let future: dreamvm_process::TrapFuture = Box::pin(async move {
            std::future::poll_fn(move |context| {
                use std::future::Future;
                while next_pending < poll_cells.len() {
                    let wait = &mut poll_cells[next_pending];
                    if Future::poll(std::pin::Pin::new(wait), context).is_pending() {
                        return std::task::Poll::Pending;
                    }
                    next_pending += 1;
                }
                std::task::Poll::Ready(())
            })
            .await;
            dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(|builder| {
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(ok)
            }))
        });
        Some(PurgeStart::Trapped(future))
    }

    /// Collect the per-process verdicts and advance the purge lifecycle.
    /// See [`Self::try_purge_orchestrate`].
    ///
    /// Called from the slot-entry finisher [`Self::finish_pending_purge_scan`]
    /// once the trap future has gated resume on every exact cross-process CPC
    /// completion. Selected execution uses canonical internal system tasks and
    /// stable caller-ingress Boolean waits; the default path retains its legacy
    /// reply cells. Returns the `code:purge` / `soft_purge` return value (the
    /// shaped Boolean / `{WasOld, DidKill}` tuple) or another trap future while
    /// hard-purge victims remain. The finisher writes a completed value into
    /// `X[0]` at the post-call IP left by the trap convention. It does not
    /// advance the IP or dispatch the BIF body again.
    fn apply_purge_scan_verdict(&mut self) -> Result<PurgeAnswer, dreamvm_process::TrapFuture> {
        let self_erl = self.process.pid.clone();
        let server_arc = self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| ctx.code_server.cloned());
        if let Some(server) = server_arc.as_ref() {
            let admission = server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation);
            match admission {
                dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => {
                    self.process.retain_resident_code_mutation_retirement(
                        ResidentCodeMutationRetirement::Permission(permission),
                    );
                }
                dreamvm_code_server::CodePermissionAdmission::Busy(retry) => {
                    // The exact scan and its completed verdicts stay resident.
                    return Err(Self::purge_permission_retry_future(retry));
                }
                dreamvm_code_server::CodePermissionAdmission::Closed => {
                    if let Some(cold) = self.process.cold.as_mut_opt() {
                        cold.callable_purge_token.take();
                    }
                    if let Some(scan) = self
                        .proc_ctx
                        .as_deref_mut()
                        .and_then(|ctx| ctx.resident_ops.take_actor_pending_purge_scan(&self_erl))
                    {
                        return self.failed_purge_scan_result(&scan);
                    }
                    return Ok(PurgeAnswer::Boolean(false));
                }
            }
        }

        // Take the parked scan state off this process.
        let mut scan = match self
            .proc_ctx
            .as_deref_mut()
            .and_then(|ctx| ctx.resident_ops.take_actor_pending_purge_scan(&self_erl))
        {
            Some(s) => s,
            // Defensive: lost the state (should not happen). Degrade to the safe
            // answer rather than panic on user-facing infrastructure.
            None => {
                self.abort_callable_purge_token(None);
                return Ok(PurgeAnswer::Boolean(false));
            }
        };
        // Resolve the old-instance Arc once for the self scan.
        // The module name comes from the PARKED scan, NOT `x_regs[0]`: on trap
        // resume `x_regs[0]` holds the trap future's placeholder result (`ok`),
        // not the original `soft_purge(Mod)` argument. `scan.module` was captured
        // at fan-out time.
        let name = scan.module.atom().clone();

        // The resident CPC snapshot and the process-owned terminal token are
        // parallel suspension state. Validate their exact module, server,
        // generation, attempt, and control identity before consuming any CPC
        // reply. A stale or mismatched scan must not act on another attempt.
        let scan_is_current = if scan.is_hard && scan.completion.is_some() {
            self.callable_purge_killing_is_current(&name, server_arc.as_ref())
        } else {
            self.callable_purge_scan_is_current(&name, server_arc.as_ref())
        };
        if !scan_is_current {
            self.abort_callable_purge_token(server_arc.as_ref());
            return self.failed_purge_scan_result(&scan);
        }

        // A hard purge re-enters this finisher after each bounded kill batch.
        // CPC verdicts were consumed only on the first entry; subsequent entries
        // advance the retained lifecycle state until every victim is reaped.
        if scan.is_hard && scan.completion.is_some() {
            return self.advance_hard_purge_completion(scan, server_arc);
        }

        let old_scan = match &server_arc {
            Some(server) => {
                let guard = server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.old_code_scan_identity(&name)
            }
            None => None,
        };

        // Does the CALLING process itself hold a live old frame? (OTP includes
        // the caller; its frames are in hand here.)
        let self_in_old = if let Some(old) = old_scan.as_ref() {
            let scan = scan_process_code(
                self.process,
                self.cur_module.owner().references_scan_identity(old),
                old,
            );
            self.process.charge_raw_reductions(scan.reductions);
            scan.has_live_frame
        } else {
            self.process
                .charge_raw_reductions(process_code_lookup_reductions());
            false
        };

        if scan.is_hard {
            // Hard purge retains every positive pid for its later kill batches,
            // so reserve that complete destination before consuming any exact
            // wait result. A capacity failure aborts the token while `scan`
            // still owns every source.
            let mut pids_in_old: Vec<dreamvm_term::Pid> = Vec::new();
            if pids_in_old.try_reserve_exact(scan.replies.len()).is_err() {
                self.abort_callable_purge_token(server_arc.as_ref());
                return self.failed_purge_scan_result(&scan);
            }
            for (pid, reply) in &scan.replies {
                let is_true = reply
                    .result()
                    .expect("a completed purge wait retains its exact CPC verdict");
                if is_true {
                    pids_in_old.push(pid.clone());
                }
            }
            if !self.claim_hard_callable_purge(&name, server_arc.as_ref()) {
                self.abort_callable_purge_token(server_arc.as_ref());
                return self.failed_purge_scan_result(&scan);
            }
            // OTP caps monitored hard-purge kills at ten. Retain the caller's
            // orchestration state and let `advance_hard_purge_completion` route
            // one bounded batch at a time, trapping until every pid in that
            // batch has left the VM live set. The caller, when it is itself an
            // old-code holder, is deliberately the final victim: killing the
            // coordinator earlier would strand the sibling completion barrier.
            let did_kill = self_in_old || !pids_in_old.is_empty();
            scan.replies.clear();
            scan.completion = Some(dreamvm_process::PendingPurgeCompletion {
                waiting: pids_in_old.into(),
                in_flight: Vec::new(),
                kill_self: self_in_old,
                did_kill,
            });
            return self.advance_hard_purge_completion(scan, server_arc);
        }

        // Soft purge only needs the aggregate Boolean. Read every exact reply
        // (rather than stopping at the first positive result) without cloning
        // pids or reserving a hard-purge victim buffer.
        let mut any_in_old = self_in_old;
        for (_, reply) in &scan.replies {
            let is_true = reply
                .result()
                .expect("a completed purge wait retains its exact CPC verdict");
            any_in_old |= is_true;
        }
        // Refuse (`false`) iff any process holds a live old frame; otherwise
        // remove the old generation and return `true`.
        if any_in_old {
            self.abort_callable_purge_token(server_arc.as_ref());
            Ok(PurgeAnswer::Boolean(false))
        } else {
            let completed = self.complete_callable_purge_token(server_arc.as_ref());
            Ok(PurgeAnswer::Boolean(completed))
        }
    }

    fn abort_callable_purge_token(
        &mut self,
        server: Option<&Arc<Mutex<dreamvm_code_server::CodeServer>>>,
    ) {
        if self.process.cold.callable_purge_token.is_none() {
            return;
        }
        let Some(server) = server else {
            if let Some(cold) = self.process.cold.as_mut_opt() {
                cold.callable_purge_token.take();
            }
            return;
        };
        let mut guard = server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(ResidentCodeMutationRetirement::Permission(permission)) = self
            .process
            .gates
            .resident_code_mutation_retirement()
            .as_deref()
        else {
            unreachable!("purge settlement owns its mutation permission")
        };
        if let Some(cold) = self.process.cold.as_mut_opt() {
            let _ = guard.abort_old_callable_purge(permission, &mut cold.callable_purge_token);
        }
    }

    fn complete_callable_purge_token(
        &mut self,
        server: Option<&Arc<Mutex<dreamvm_code_server::CodeServer>>>,
    ) -> bool {
        if self.process.cold.callable_purge_token.is_none() {
            return false;
        }
        let Some(server) = server else {
            if let Some(cold) = self.process.cold.as_mut_opt() {
                cold.callable_purge_token.take();
            }
            return false;
        };
        let mut guard = server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(ResidentCodeMutationRetirement::Permission(permission)) = self
            .process
            .gates
            .resident_code_mutation_retirement()
            .as_deref()
        else {
            unreachable!("purge settlement owns its mutation permission")
        };
        let Some(cold) = self.process.cold.as_mut_opt() else {
            return false;
        };
        guard
            .complete_old_callable_purge(permission, &mut cold.callable_purge_token)
            .is_ok()
    }

    fn callable_purge_scan_is_current(
        &self,
        module: &erly_symbols::Atom,
        server: Option<&Arc<Mutex<dreamvm_code_server::CodeServer>>>,
    ) -> bool {
        let Some(token) = self.process.cold.callable_purge_token.as_ref() else {
            return false;
        };
        if !token.matches_module(module) {
            return false;
        }
        let Some(server) = server else {
            return false;
        };
        let guard = server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.validate_pending_callable_purge(token).is_ok()
    }

    fn claim_hard_callable_purge(
        &self,
        module: &erly_symbols::Atom,
        server: Option<&Arc<Mutex<dreamvm_code_server::CodeServer>>>,
    ) -> bool {
        let Some(token) = self.process.cold.callable_purge_token.as_ref() else {
            return false;
        };
        if !token.matches_module(module) {
            return false;
        }
        let Some(server) = server else {
            return false;
        };
        let mut guard = server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(ResidentCodeMutationRetirement::Permission(permission)) = self
            .process
            .gates
            .resident_code_mutation_retirement()
            .as_deref()
        else {
            unreachable!("purge settlement owns its mutation permission")
        };
        guard.claim_hard_callable_purge(permission, token).is_ok()
    }

    fn purge_permission_retry_future(
        retry: dreamvm_code_server::CodePermissionRetry,
    ) -> dreamvm_process::TrapFuture {
        Box::pin(async move {
            retry.wait().await;
            dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(|builder| {
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(ok)
            }))
        })
    }

    fn callable_purge_killing_is_current(
        &self,
        module: &erly_symbols::Atom,
        server: Option<&Arc<Mutex<dreamvm_code_server::CodeServer>>>,
    ) -> bool {
        let Some(token) = self.process.cold.callable_purge_token.as_ref() else {
            return false;
        };
        if !token.matches_module(module) {
            return false;
        }
        let Some(server) = server else {
            return false;
        };
        let guard = server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.validate_killing_callable_purge(token).is_ok()
    }

    fn failed_purge_scan_result(
        &mut self,
        scan: &dreamvm_process::PendingPurgeScan,
    ) -> Result<PurgeAnswer, dreamvm_process::TrapFuture> {
        match scan.purpose {
            dreamvm_process::PendingPurgePurpose::Return(return_shape) => {
                if scan.is_hard {
                    Ok(PurgeAnswer::from_shape(return_shape, scan.had_old, false))
                } else {
                    Ok(PurgeAnswer::Boolean(false))
                }
            }
            dreamvm_process::PendingPurgePurpose::ResumeLoadBinary => {
                Err(self.settle_load_binary_purge(false, scan.is_hard))
            }
        }
    }

    /// Advance the no-timeout hard-purge victim barrier by one bounded batch.
    ///
    /// OTP's `erts_code_purger` allows at most ten outstanding monitored kills
    /// and waits indefinitely for their `DOWN`s. DREAM uses lifecycle removal
    /// from the shared VM live set as the equivalent terminal observation. A
    /// process that exits naturally after CPC but before its kill is therefore
    /// complete just like an OTP monitor that receives any terminal `DOWN`.
    fn advance_hard_purge_completion(
        &mut self,
        mut scan: dreamvm_process::PendingPurgeScan,
        server_arc: Option<Arc<Mutex<dreamvm_code_server::CodeServer>>>,
    ) -> Result<PurgeAnswer, dreamvm_process::TrapFuture> {
        const MAX_OUTSTANDING_KILLS: usize = 10;

        let name = scan.module.atom().clone();
        if !self.callable_purge_killing_is_current(&name, server_arc.as_ref()) {
            self.abort_callable_purge_token(server_arc.as_ref());
            return self.failed_purge_scan_result(&scan);
        }

        let self_erl = self.process.pid.clone();
        let exit_watch = self
            .proc_ctx
            .as_deref()
            .expect("pending purge completion must retain its process context")
            .resident_ops
            .resident_exit_watch();

        let completion = scan
            .completion
            .as_mut()
            .expect("hard purge completion phase must carry lifecycle state");
        exit_watch.retain_live(&mut completion.in_flight);

        if completion.in_flight.is_empty() && !completion.waiting.is_empty() {
            let mut batch = std::mem::take(&mut completion.in_flight);
            if batch.capacity() < MAX_OUTSTANDING_KILLS {
                batch.reserve(MAX_OUTSTANDING_KILLS - batch.len());
            }
            while batch.len() < MAX_OUTSTANDING_KILLS {
                let Some(pid) = completion.waiting.pop_front() else {
                    break;
                };
                batch.push(pid);
            }
            if let Some(ctx) = self.proc_ctx.as_deref_mut() {
                match ctx.resident_ops.publish_hard_purge_kills(&batch) {
                    Ok(retirement_incident) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_interp::purge",
                                "hard-purge kill publication completed after a contained retirement panic"
                            );
                        }
                    }
                    Err(()) => {
                        while let Some(pid) = batch.pop() {
                            completion.waiting.push_front(pid);
                        }
                        completion.in_flight = batch;
                        assert!(
                            ctx.resident_ops
                                .install_actor_pending_purge_scan(&self_erl, scan)
                        );
                        return Err(Self::selected_purge_retry_future());
                    }
                };
            }
            completion.in_flight = batch;
        }

        if !completion.in_flight.is_empty() {
            let victims = completion.in_flight.clone();
            let ctx = self
                .proc_ctx
                .as_deref_mut()
                .expect("pending purge completion must retain its process context");
            assert!(
                ctx.resident_ops
                    .install_actor_pending_purge_scan(&self_erl, scan)
            );

            let future: dreamvm_process::TrapFuture = Box::pin(async move {
                std::future::poll_fn(move |_cx| {
                    if exit_watch.all_absent(&victims) {
                        std::task::Poll::Ready(())
                    } else {
                        std::task::Poll::Pending
                    }
                })
                .await;
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    |builder| {
                        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                        builder.select_result(ok)
                    },
                ))
            });
            return Err(future);
        }

        let completion = scan
            .completion
            .take()
            .expect("hard purge completion state disappeared");

        // The coordinator cannot wait for its own DOWN. Queue its untrappable
        // kill only after all other victims are gone, then complete the registry
        // mutation in this same slot. The process retains its exact structural
        // execution owner and callable-generation lease until exit cleanup, so
        // removing the registry's old slot is memory-safe.
        if completion.kill_self
            && let Some(ctx) = self.proc_ctx.as_deref_mut()
        {
            match ctx
                .resident_ops
                .publish_hard_purge_kills(std::slice::from_ref(&self_erl))
            {
                Ok(retirement_incident) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_interp::purge",
                            "self hard-purge kill publication completed after a contained retirement panic"
                        );
                    }
                }
                Err(()) => {
                    scan.completion = Some(completion);
                    assert!(
                        ctx.resident_ops
                            .install_actor_pending_purge_scan(&self_erl, scan)
                    );
                    return Err(Self::selected_purge_retry_future());
                }
            }
        }
        let completed = self.complete_callable_purge_token(server_arc.as_ref());
        match scan.purpose {
            dreamvm_process::PendingPurgePurpose::Return(return_shape) => {
                Ok(PurgeAnswer::from_shape(
                    return_shape,
                    scan.had_old,
                    completion.did_kill && completed,
                ))
            }
            dreamvm_process::PendingPurgePurpose::ResumeLoadBinary => {
                Err(self.settle_load_binary_purge(completed, true))
            }
        }
    }

    pub(crate) fn finish_pending_purge_scan(&mut self) -> Option<dreamvm_process::TrapFuture> {
        match self.apply_purge_scan_verdict() {
            Ok(answer) => Some(Box::pin(async move {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    move |builder| {
                        let answer = answer.build(builder)?;
                        builder.select_result(answer)
                    },
                ))
            })),
            Err(future) => Some(future),
        }
    }

    fn selected_purge_retry_future() -> dreamvm_process::TrapFuture {
        Box::pin(async move {
            dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(|builder| {
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(ok)
            }))
        })
    }

    /// Consume the private load-binary marker or final retained-operation
    /// completion before BEAM bytecode can observe either intermediate state.
    pub(crate) fn finish_pending_load_binary_purge(
        &mut self,
    ) -> Option<dreamvm_process::TrapFuture> {
        let pending = self
            .process
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_load_binary_purge.take())?;
        match pending {
            PendingLoadBinaryPurge::AwaitingFinal { control, .. } => {
                // Trap completion has already installed the retained code
                // operation's final value or exception. Dropping the client
                // after Continue cannot cancel publication.
                drop(control);
                None
            }
            PendingLoadBinaryPurge::Initial(control) => {
                if control.final_delivered() {
                    drop(control);
                    return None;
                }
                if control.independently_waiting() {
                    let future = control.service_owned_existing_purge_future();
                    self.process.cold.ensure_mut().pending_load_binary_purge =
                        Some(PendingLoadBinaryPurge::Initial(control));
                    return Some(future);
                }
                if control.continued() {
                    self.process.cold.ensure_mut().pending_load_binary_purge =
                        Some(PendingLoadBinaryPurge::Initial(control));
                    return Some(self.settle_load_binary_purge(true, false));
                }
                if !control.needs_purge() {
                    // The service completed without requesting a purge. Its
                    // ordinary trap result or exception is already installed.
                    drop(control);
                    return None;
                }

                let module = AtomIndex::pack(control.module().clone(), 0, 0);
                self.process.cold.ensure_mut().pending_load_binary_purge =
                    Some(PendingLoadBinaryPurge::Initial(control));
                match self.begin_purge_orchestration(
                    module,
                    true,
                    dreamvm_process::PendingPurgePurpose::ResumeLoadBinary,
                    PurgePreparation::OldGeneration,
                ) {
                    Some(PurgeStart::NoOldGeneration) => {
                        Some(self.settle_load_binary_purge(true, false))
                    }
                    Some(PurgeStart::ExistingPurge(retry)) => {
                        let pending = self
                            .process
                            .cold
                            .as_mut_opt()
                            .and_then(|cold| cold.pending_load_binary_purge.take())
                            .expect("existing hard purge retains load-binary client");
                        let PendingLoadBinaryPurge::Initial(control) = pending else {
                            unreachable!("only an initial handshake observes hard purge")
                        };
                        assert!(
                            control.wait_for_existing_purge(retry),
                            "existing exact purge takes terminal ownership once"
                        );
                        let future = control.service_owned_existing_purge_future();
                        self.process.cold.ensure_mut().pending_load_binary_purge =
                            Some(PendingLoadBinaryPurge::Initial(control));
                        Some(future)
                    }
                    Some(PurgeStart::Trapped(future)) => Some(future),
                    Some(PurgeStart::PermissionBusy(retry)) => {
                        Some(Self::purge_permission_retry_future(retry))
                    }
                    Some(
                        PurgeStart::Busy
                        | PurgeStart::FailedTerminal
                        | PurgeStart::ActivationReserved(_),
                    )
                    | None => Some(self.settle_load_binary_purge(false, false)),
                }
            }
        }
    }

    /// Settle one retained load-binary operation and wait for its final result.
    fn settle_load_binary_purge(
        &mut self,
        continue_after_purge: bool,
        drain_deferred_hard_signals: bool,
    ) -> dreamvm_process::TrapFuture {
        let pending = self
            .process
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_load_binary_purge.take())
            .expect("load-binary purge settlement retains its client");
        let PendingLoadBinaryPurge::Initial(control) = pending else {
            unreachable!("only an initial load-binary handshake can settle purge")
        };
        if continue_after_purge {
            assert!(
                control.continued() || control.continue_after_purge(),
                "completed hard purge authorizes retained load publication once"
            );
        } else {
            let _ = control.abort();
        }
        let future = control.completion_future();
        self.process.cold.ensure_mut().pending_load_binary_purge =
            Some(PendingLoadBinaryPurge::AwaitingFinal {
                control,
                drain_deferred_hard_signals,
            });
        future
    }
}
