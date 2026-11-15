//! Module activation retry, callable admission and the on_load coordinator.

use crate::*;

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    pub(crate) fn park_module_activation_retry(
        &mut self,
        retry: dreamvm_code_server::ModuleActivationRetry,
        operation: ModuleActivationRetryOperation,
        module: Atom,
    ) {
        assert!(
            self.cold.pending_module_activation_retry.is_none(),
            "one process owns at most one module-activation retry"
        );
        let ip = self.ip;
        let original_x0 = self.x_regs.first().cloned();
        self.cold.ensure_mut().pending_module_activation_retry = Some(
            PendingModuleActivationRetryOwner::new_boxed(PendingModuleActivationRetry {
                retry: Some(ModuleMutationRetryObservation::Activation(retry)),
                operation,
                module,
                instruction_ip: ip,
                original_x0,
            }),
        );
    }

    pub(crate) fn park_code_permission_retry(
        &mut self,
        retry: dreamvm_code_server::CodePermissionRetry,
        operation: ModuleActivationRetryOperation,
        module: Atom,
    ) {
        assert!(self.cold.pending_module_activation_retry.is_none());
        let ip = self.ip;
        let original_x0 = self.x_regs.first().cloned();
        self.cold.ensure_mut().pending_module_activation_retry = Some(
            PendingModuleActivationRetryOwner::new_boxed(PendingModuleActivationRetry {
                retry: Some(ModuleMutationRetryObservation::Permission(retry)),
                operation,
                module,
                instruction_ip: ip,
                original_x0,
            }),
        );
    }

    /// Move the exact reservation observation into the scheduler trap slot.
    #[doc(hidden)]
    pub fn take_module_activation_retry_future(&mut self) -> Option<dreamvm_process::TrapFuture> {
        let retry = self
            .cold
            .as_mut_opt()?
            .pending_module_activation_retry
            .as_mut()?
            .retry
            .take()?;

        Some(Box::pin(async move {
            match retry {
                ModuleMutationRetryObservation::Activation(retry) => {
                    let _ = retry.wait().await;
                }
                ModuleMutationRetryObservation::Permission(retry) => retry.wait().await,
            }
            dreamvm_error::TrapCompletion::Resume(Box::new(ModuleActivationRetryWake))
        }))
    }

    /// Consume a retry whose scheduler trap publication failed.
    #[doc(hidden)]
    pub fn cancel_module_activation_retry(&mut self) {
        if let Some(cold) = self.cold.as_mut_opt() {
            cold.pending_module_activation_retry = None;
        }
    }

    /// Keep a dynamic apply instruction's replay inputs in the ordinary X
    /// register inventory instead of the direct-call X0 sidecar. The caller
    /// restores its complete pre-splat register shape before returning the
    /// activation wait to the scheduler.
    pub(crate) fn rebase_module_activation_retry_on_registers(&mut self) {
        let pending = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_module_activation_retry.as_mut())
            .expect("dynamic apply rebase follows an activation reservation");
        assert!(
            pending.retry.is_some(),
            "dynamic apply rebase precedes scheduler trap installation"
        );
        pending.original_x0 = None;
    }

    /// Whether a parked trap is an internal module-activation wait.
    #[doc(hidden)]
    pub fn has_pending_module_activation_retry(&self) -> bool {
        self.cold.pending_module_activation_retry.is_some()
    }

    /// Whether a retained `code:load_binary/3` hard purge has finished its
    /// caller-owned scan but still awaits the code service's final result.
    ///
    /// The scheduler uses this root-free observation only to preserve the
    /// exact parked trap while an already-queued exit remains behind the
    /// publication barrier. The move-only control and its completion future
    /// stay owned by this process.
    #[doc(hidden)]
    pub fn has_retained_load_binary_signal_barrier(&self) -> bool {
        self.cold
            .pending_load_binary_purge
            .as_ref()
            .is_some_and(|pending| {
                matches!(
                    pending,
                    PendingLoadBinaryPurge::AwaitingFinal {
                        drain_deferred_hard_signals: true,
                        ..
                    }
                )
            })
    }

    pub(crate) fn restore_module_activation_retry_x0(&mut self) {
        let x0 = {
            let Some(pending) = self
                .cold
                .as_mut_opt()
                .and_then(|cold| cold.pending_module_activation_retry.as_mut())
            else {
                return;
            };
            if pending.retry.is_some() {
                return;
            }
            assert_eq!(
                pending.instruction_ip, self.ip,
                "module-activation retry must replay its exact instruction"
            );
            pending.original_x0.take()
        };
        if let Some(x0) = x0 {
            self.ensure_x(0);
            self.x_regs[0] = x0;
        }
    }

    pub(crate) fn consume_module_activation_replay(
        &mut self,
        operation: ModuleActivationRetryOperation,
        module: &Atom,
    ) {
        let Some(pending) = self.cold.pending_module_activation_retry.as_ref() else {
            return;
        };
        assert!(
            pending.retry.is_none(),
            "a module-activation operation cannot replay before its wait resolves"
        );
        assert!(
            pending.original_x0.is_none(),
            "module-activation replay restores X0 before redispatch"
        );
        assert_eq!(pending.instruction_ip, self.ip);
        assert_eq!(pending.operation, operation);
        assert_eq!(&pending.module, module);
        if let Some(cold) = self.cold.as_mut_opt() {
            cold.pending_module_activation_retry = None;
        }
    }

    /// Number of process words retained by the exact activation retry.
    #[doc(hidden)]
    pub fn pending_module_activation_retry_root_count(&self) -> usize {
        self.cold
            .pending_module_activation_retry
            .as_deref()
            .map_or(0, PendingModuleActivationRetry::root_count)
    }

    pub(crate) fn park_direct_callable_admission(
        &mut self,
        retry: dreamvm_code_server::CallableGenerationRetry,
    ) {
        let root = self.x_regs.first().cloned();
        let cold = self.cold.ensure_mut();
        cold.pending_callable_admission = Some(PendingCallableAdmissionRetry {
            retry: Some(retry),
            direct: true,
        });
        cold.pending_callable_admission_root = root;
    }

    /// Rebase the direct-call X0 sidecar to a dynamic apply instruction's
    /// outer replay input.
    ///
    /// Nested `apply/3 -> apply/2 -> local fun` dispatch can cross this method
    /// twice while unwinding the same pending admission. Each outer layer
    /// replaces the inner X0, so the eventual trap placeholder is overwritten
    /// by the outermost input at slot entry. The other apply inputs remain in
    /// the ordinary X-register inventory. The retry itself stays armed for
    /// scheduler trap installation.
    pub(crate) fn rebase_direct_callable_admission_retry_x0(&mut self, replay_x0: ProcessWord) {
        let cold = self
            .cold
            .as_mut_opt()
            .expect("dynamic apply callable rebase follows an admission wait");
        let pending = cold
            .pending_callable_admission
            .as_ref()
            .expect("dynamic apply callable rebase follows an admission wait");
        assert!(pending.direct, "dynamic apply callable retry is direct");
        assert!(
            pending.retry.is_some(),
            "dynamic apply callable rebase precedes scheduler trap installation"
        );
        cold.pending_callable_admission_root = Some(replay_x0);
    }

    /// Move the one pending callable-admission wait into the scheduler trap
    /// slot. The original direct X0 or higher-order fun/args remain rooted by
    /// interpreter state until the resumed slot re-resolves admission.
    #[doc(hidden)]
    pub fn take_callable_admission_future(&mut self) -> Option<dreamvm_process::TrapFuture> {
        let state = self
            .cold
            .as_mut_opt()?
            .pending_callable_admission
            .as_mut()?;
        let retry = state.retry.take()?;

        debug_assert!(state.direct, "selected callable admission is direct-only");

        Some(Box::pin(async move {
            let _ = retry.wait().await;
            dreamvm_error::TrapCompletion::Resume(Box::new(CallableAdmissionRetryWake))
        }))
    }

    pub(crate) fn restore_direct_callable_admission(&mut self) {
        let restore = self
            .cold
            .pending_callable_admission
            .as_ref()
            .is_some_and(|state| state.retry.is_none() && state.direct);
        if !restore {
            return;
        }
        let x0 = {
            let cold = self
                .cold
                .as_mut_opt()
                .expect("checked pending callable admission");
            cold.pending_callable_admission
                .take()
                .expect("checked pending callable admission");
            cold.pending_callable_admission_root.take()
        };
        if let Some(x0) = x0 {
            self.ensure_x(0);
            self.x_regs[0] = x0;
        }
    }

    /// Number of direct-call terms retained while callable admission waits.
    #[doc(hidden)]
    pub fn pending_callable_admission_root_count(&self) -> usize {
        usize::from(self.cold.pending_callable_admission_root.is_some())
    }

    /// Borrow the module that owns the current instruction pointer.
    ///
    /// Scheduler observations receive no execution-owner or callable-lease
    /// capability through this projection.
    #[doc(hidden)]
    pub fn current_dispatch_module(&self) -> Option<&DreamModule> {
        self.dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::module)
            .or_else(|| self.module.as_deref().map(ActivatedExecutionModule::module))
    }

    /// Borrow the exact activated generation owning the parked instruction.
    ///
    /// `dispatch_module` wins across callable, pending-on-load, and
    /// cross-module execution. The home module is only the fresh-entry
    /// fallback before the first typed dispatch owner has been installed.
    /// The returned shared reference cannot clone or reconstruct an execution
    /// owner or callable-generation lease.
    #[doc(hidden)]
    pub fn current_dispatch_activated_module(&self) -> Option<&ActivatedExecutionModule> {
        self.dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::activated_module)
            .or(self.module.as_deref())
    }

    /// Match the saved instruction-pointer owner against one exact old slot.
    ///
    /// Callable owners use the code-server generation identity. The activated
    /// task module is consulted only when no typed dispatch owner exists.
    #[doc(hidden)]
    pub fn current_dispatch_matches_old_code(
        &self,
        direct_fallback: &ActivatedExecutionModule,
        old: &dreamvm_code_server::OldCodeScanIdentity,
    ) -> bool {
        if let Some(owner) = self.dispatch_module.as_ref() {
            return owner.references_scan_identity(old);
        }
        if let Some(module) = self.module.as_deref() {
            return old.matches_direct_module(module);
        }
        old.matches_direct_module(direct_fallback)
    }

    /// Fill missing direct-entry owners from the borrowed task module.
    ///
    /// Existing home-module and callable/resume dispatch owners remain
    /// authoritative; each missing owner is retained independently.
    #[doc(hidden)]
    pub fn seed_activated_dispatch_module(&mut self, module: &Arc<ActivatedExecutionModule>) {
        if self.module.is_none() {
            self.module = Some(Arc::clone(module));
        }
        if self.dispatch_module.is_none() {
            self.dispatch_module = Some(ExecutionModuleOwner::activated(Arc::clone(module)));
        }
    }

    /// Seed a fresh process with its original published callable admission.
    ///
    /// # Errors
    ///
    /// Returns the original lease if it does not retain the supplied module.
    ///
    /// # Panics
    ///
    /// Panics if execution has already acquired a dispatch owner.
    #[doc(hidden)]
    pub fn seed_callable_dispatch_module(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
        lease: CallableGenerationLease,
    ) -> Result<(), CallableGenerationLease> {
        if !std::ptr::eq(module.as_ref(), lease.module()) {
            return Err(lease);
        }
        assert!(
            self.dispatch_module.is_none(),
            "callable seeding precedes execution"
        );
        assert!(
            self.module.is_none(),
            "fresh callable seeding owns its module once"
        );
        self.module = Some(module);
        self.dispatch_module = Some(ExecutionModuleOwner::callable(lease));
        Ok(())
    }

    /// Mark this freshly reserved process as the coordinator for `module`.
    ///
    /// Scheduler admission calls this before the task becomes visible.
    #[doc(hidden)]
    pub fn install_on_load_coordinator(
        &mut self,
        module: Atom,
        candidate: Arc<dreamvm_code_server::StagedModuleToken>,
    ) {
        assert!(
            self.cold.on_load_coordinator.is_none(),
            "an ordinary process coordinates at most one on-load attempt"
        );
        self.cold.ensure_mut().on_load_coordinator = Some(OnLoadCoordinatorState {
            module,
            phase: OnLoadCoordinatorPhase::CallingHook,
            candidate: Some(candidate),
        });
    }

    /// Mark a fresh hidden process as a purge-only coordinator.
    ///
    /// Scheduler recovery uses this after the hook runner has already died and
    /// CodeServer has recorded the failed pending candidate. The process never
    /// re-enters the hook.
    #[doc(hidden)]
    pub fn install_failed_on_load_coordinator(&mut self, module: Atom) {
        assert!(
            self.cold.on_load_coordinator.is_none(),
            "an ordinary process coordinates at most one on-load attempt"
        );
        self.cold.ensure_mut().on_load_coordinator = Some(OnLoadCoordinatorState {
            module,
            phase: OnLoadCoordinatorPhase::PurgingFailed,
            candidate: None,
        });
    }

    /// Borrow the root-free hidden coordinator state.
    #[doc(hidden)]
    pub fn on_load_coordinator(&self) -> Option<&OnLoadCoordinatorState> {
        self.cold.on_load_coordinator.as_ref()
    }

    /// Release an exceptional coordinator's source-free candidate loan.
    #[doc(hidden)]
    pub fn release_on_load_candidate_loan(&mut self) {
        if let Some(state) = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.on_load_coordinator.as_mut())
        {
            state.candidate.take();
        }
    }

    pub(crate) fn classify_on_load_result(&mut self, module: &Atom, keep: bool) -> bool {
        let Some(state) = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.on_load_coordinator.as_mut())
        else {
            return false;
        };
        if state.module != *module || state.phase != OnLoadCoordinatorPhase::CallingHook {
            return false;
        }
        // Hook execution has committed its result; release the token loan
        // before the scheduler consumes the original publication token.
        state.candidate.take();
        state.phase = if keep {
            OnLoadCoordinatorPhase::PublishReady
        } else {
            OnLoadCoordinatorPhase::PurgingFailed
        };
        true
    }

    pub(crate) fn resume_failed_on_load_purge(&self, module: &Atom) -> bool {
        self.cold.on_load_coordinator.as_ref().is_some_and(|state| {
            state.module == *module && state.phase == OnLoadCoordinatorPhase::PurgingFailed
        })
    }

    pub(crate) fn mark_on_load_failed_terminal(&mut self, module: &Atom) {
        let state = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.on_load_coordinator.as_mut())
            .expect("failed on-load purge retains coordinator state");
        assert_eq!(state.module, *module);
        state.phase = OnLoadCoordinatorPhase::FailedTerminal;
    }
}
