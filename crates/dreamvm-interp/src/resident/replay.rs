//! Resident replay of retained requests.

use crate::*;

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl<P: SchedulingPolicy> ProcessImpl<P> {
    pub(crate) fn prepare_selected_init_get_argument(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        answer: InitGetArgumentAnswer,
    ) -> Result<(), InterpError> {
        self.reserve_resident_stateless_bif(
            ResidentBifTarget::InitGetArgument,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some(answer),
        )
    }

    pub(crate) fn selected_init_get_argument_request_retained(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &Arc<ExecutionModuleOwnerRecord>,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::InitGetArgument
                    && holder.site == site
                    && holder.destination == Register::X(0)
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && Arc::ptr_eq(&holder.owner.0, owner)
                    && holder.arguments.is_empty()
                    && holder.init_get_argument.is_some()
            })
    }

    pub(crate) fn selected_init_get_argument_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &Arc<ExecutionModuleOwnerRecord>,
    ) -> bool {
        self.selected_init_get_argument_request_retained(site, tail, owner)
            && self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_some_and(|holder| holder.terminal.is_some())
    }

    pub(crate) fn replay_selected_init_get_argument(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        self.reserve_resident_stateless_bif(
            ResidentBifTarget::InitGetArgument,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    pub(crate) fn selected_system_info_sequential_tracer_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &Arc<ExecutionModuleOwnerRecord>,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::SystemInfoSequentialTracer
                    && holder.site == site
                    && holder.destination == Register::X(0)
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && Arc::ptr_eq(&holder.owner.0, owner)
                    && holder.arguments.is_empty()
                    && holder.system_info_sequential_tracer.is_some()
                    && holder.terminal.is_some()
            })
    }

    pub(crate) fn prepare_selected_system_info_sequential_tracer(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        answer: SystemInfoSequentialTracerAnswer,
    ) -> Result<(), InterpError> {
        let result = self.reserve_resident_stateless_bif(
            ResidentBifTarget::SystemInfoSequentialTracer,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the sequential tracer request installs its holder")
                .system_info_sequential_tracer = Some(answer);
        }
        result
    }

    pub(crate) fn replay_selected_system_info_sequential_tracer(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        self.reserve_resident_stateless_bif(
            ResidentBifTarget::SystemInfoSequentialTracer,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    pub(crate) fn selected_system_logger_swap_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::SystemLoggerSwap
                    && holder.site == site
                    && holder.destination == Register::X(0)
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && holder.owner.same_dispatch_owner(owner)
                    && holder.arguments.is_empty()
                    && holder.system_logger_next.is_some()
                    && holder.terminal.is_some()
            })
    }

    pub(crate) fn prepare_selected_system_logger_swap(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        next: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
    ) -> Result<(), InterpError> {
        let result = self.reserve_resident_stateless_bif(
            ResidentBifTarget::SystemLoggerSwap,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("system logger request installs its holder")
                .system_logger_next = Some(next);
        }
        result
    }

    /// Read the rootless target of one validated system-logger swap request.
    #[doc(hidden)]
    pub fn prepared_system_logger_next(
        &self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<
        dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
        ResidentStatelessBifFailure,
    > {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.target != ResidentBifTarget::SystemLoggerSwap
            || holder.terminal.is_some()
            || !holder.arguments.is_empty()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder
            .system_logger_next
            .clone()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    pub(crate) fn selected_net_kernel_result_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::NetKernelStartStopResult
                    && holder.site == site
                    && holder.destination == Register::X(0)
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && holder.owner.same_dispatch_owner(owner)
                    && holder.arguments.is_empty()
                    && holder.net_kernel_result.is_some()
                    && holder.terminal.is_some()
            })
    }

    pub(crate) fn prepare_selected_net_kernel_result(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        answer: NetKernelResultAnswer,
    ) -> Result<(), InterpError> {
        let result = self.reserve_resident_stateless_bif(
            ResidentBifTarget::NetKernelStartStopResult,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the net-kernel result request installs its holder")
                .net_kernel_result = Some(answer);
        }
        result
    }

    pub(crate) fn replay_selected_net_kernel_result(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        self.reserve_resident_stateless_bif(
            ResidentBifTarget::NetKernelStartStopResult,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    pub(crate) fn selected_compatibility_build_request_retained(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &Arc<ExecutionModuleOwnerRecord>,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::CompatibilityBuild
                    && holder.site == site
                    && holder.destination == Register::X(0)
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && Arc::ptr_eq(&holder.owner.0, owner)
                    && holder.arguments.is_empty()
                    && holder.compatibility_build.is_some()
            })
    }

    pub(crate) fn selected_compatibility_build_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &Arc<ExecutionModuleOwnerRecord>,
    ) -> bool {
        self.selected_compatibility_build_request_retained(site, tail, owner)
            && self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_some_and(|holder| holder.terminal.is_some())
    }

    /// Whether this exact completed return retains an unpublished stop action.
    ///
    /// # Errors
    ///
    /// Returns `StaleRequest` if the retained request changed.
    #[doc(hidden)]
    pub fn completed_init_stop_pending(
        &self,
        request: &ResidentStatelessBifRequest,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        if request.target() != ResidentBifTarget::CompatibilityBuild {
            return Ok(false);
        }
        let Some(holder) = self.gates.resident_stateless_bif().as_ref() else {
            return Ok(false);
        };
        if !matches!(
            holder.compatibility_build,
            Some(ResidentCompatibilityBuildAnswer::InitStop(Some(_)))
        ) {
            return Ok(false);
        }
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.resume_ip != self.ip
            || !matches!(holder.terminal, Some(ResidentStatelessBifTerminal::Return))
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(true)
    }

    /// Withdraw the root-free stop action only after its exact return is installed.
    ///
    /// # Errors
    ///
    /// Returns `StaleRequest` if the request or installed terminal changed.
    #[doc(hidden)]
    pub fn take_completed_init_stop_action(
        &mut self,
        request: &ResidentStatelessBifRequest,
    ) -> Result<Option<SelectedInitStopPublication>, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.resume_ip != self.ip
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        if !matches!(holder.terminal, Some(ResidentStatelessBifTerminal::Return)) {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let Some(ResidentCompatibilityBuildAnswer::InitStop(action)) =
            holder.compatibility_build.as_mut()
        else {
            return Ok(None);
        };
        Ok(action.take())
    }

    pub(crate) fn prepare_selected_compatibility_build(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        answer: ResidentCompatibilityBuildAnswer,
    ) -> Result<(), InterpError> {
        let result = self.reserve_resident_stateless_bif(
            ResidentBifTarget::CompatibilityBuild,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the compatibility request installs its holder")
                .compatibility_build = Some(answer);
        }
        result
    }

    pub(crate) fn replay_selected_compatibility_build(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        self.reserve_resident_stateless_bif(
            ResidentBifTarget::CompatibilityBuild,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    pub(crate) fn selected_release_install_mismatch_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::ReleaseInstallMismatch
                    && holder.site == site
                    && holder.destination == Register::X(0)
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && holder.owner.same_dispatch_owner(owner)
                    && holder.arguments.is_empty()
                    && holder.terminal.is_some()
            })
    }

    pub(crate) fn prepare_selected_release_install_mismatch(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        self.reserve_resident_stateless_bif(
            ResidentBifTarget::ReleaseInstallMismatch,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    pub(crate) fn selected_runtime_debugger_notify_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::RuntimeDebuggerNotify
                    && holder.site == site
                    && holder.destination == Register::X(0)
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && holder.owner.same_dispatch_owner(owner)
                    && holder.arguments.len() == 3
                    && holder.terminal.is_some()
            })
    }

    pub(crate) fn prepare_selected_runtime_debugger_notify(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        answer: RuntimeDebuggerNotifyAnswer,
    ) -> Result<(), InterpError> {
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(3)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        if arguments.capacity() != 3 || self.x_regs.len() < 3 {
            return Err(ResidentStatelessBifFailure::HolderAllocation.into());
        }
        arguments.extend_from_slice(&self.x_regs[..3]);
        let result = self.reserve_resident_stateless_bif(
            ResidentBifTarget::RuntimeDebuggerNotify,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            arguments,
            Vec::new(),
            Vec::new(),
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the runtime debugger request installs its holder")
                .runtime_debugger_notify = Some(answer);
        }
        result
    }

    pub(crate) fn selected_erl_debugger_breakpoint_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::ErlDebuggerBreakpointVerdict
                    && holder.site == site
                    && holder.destination == Register::X(0)
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && holder.owner.same_dispatch_owner(owner)
                    && holder.arguments.is_empty()
                    && holder
                        .erl_debugger_breakpoint
                        .as_ref()
                        .is_some_and(ErlDebuggerBreakpointVerdict::is_erl_debugger_verdict)
                    && holder.terminal.is_some()
            })
    }

    pub(crate) fn prepare_selected_erl_debugger_breakpoint_verdict(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        verdict: ErlDebuggerBreakpointVerdict,
    ) -> Result<(), InterpError> {
        let result = self.reserve_resident_stateless_bif(
            ResidentBifTarget::ErlDebuggerBreakpointVerdict,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the debugger verdict request installs its holder")
                .erl_debugger_breakpoint = Some(verdict);
        }
        result
    }

    pub(crate) fn replay_selected_erl_debugger_breakpoint_verdict(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        self.reserve_resident_stateless_bif(
            ResidentBifTarget::ErlDebuggerBreakpointVerdict,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    pub(crate) fn selected_erts_debug_breakpoint_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::ErlDebuggerBreakpointVerdict
                    && holder.site == site
                    && holder.destination == Register::X(0)
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && holder.owner.same_dispatch_owner(owner)
                    && holder.arguments.is_empty()
                    && holder
                        .erl_debugger_breakpoint
                        .as_ref()
                        .is_some_and(ErlDebuggerBreakpointVerdict::is_match_count)
                    && holder.terminal.is_some()
            })
    }

    pub(crate) fn prepare_selected_erts_debug_breakpoint_verdict(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        verdict: ErlDebuggerBreakpointVerdict,
    ) -> Result<(), InterpError> {
        debug_assert!(verdict.is_match_count());
        let result = self.reserve_resident_stateless_bif(
            ResidentBifTarget::ErlDebuggerBreakpointVerdict,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the debugger count request installs its holder")
                .erl_debugger_breakpoint = Some(verdict);
        }
        result
    }

    pub(crate) fn replay_selected_erts_debug_breakpoint_verdict(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        self.reserve_resident_stateless_bif(
            ResidentBifTarget::ErlDebuggerBreakpointVerdict,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    pub(crate) fn selected_erl_debugger_reroute_args_replay_ready(
        &self,
        site: ResidentStatelessBifSite,
        destination: Register,
        tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
        arity: usize,
    ) -> bool {
        self.gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                holder.resume_ip == self.ip
                    && holder.target == ResidentBifTarget::ErlDebuggerRerouteArgs
                    && holder.site == site
                    && holder.destination == destination
                    && holder.fail == Label::NO_FAIL
                    && holder.tail == tail
                    && holder.owner.same_dispatch_owner(owner)
                    && holder.arguments.len() == arity
                    && holder.terminal.is_some()
            })
    }

    pub(crate) fn reserve_selected_erl_debugger_reroute_args(
        &mut self,
        site: ResidentStatelessBifSite,
        destination: Register,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        arity: usize,
    ) -> Result<(), InterpError> {
        if arity > self.x_regs.len() {
            return Err(ResidentStatelessBifFailure::ForeignOperand.into());
        }
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(arity)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        if arguments.capacity() != arity {
            return Err(ResidentStatelessBifFailure::HolderAllocation.into());
        }
        arguments.extend_from_slice(&self.x_regs[..arity]);
        self.reserve_resident_stateless_bif(
            ResidentBifTarget::ErlDebuggerRerouteArgs,
            site,
            destination,
            Label::NO_FAIL,
            tail,
            owner,
            arguments,
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    pub(crate) fn finish_selected_erl_debugger_reroute_args(
        &mut self,
        destination: Register,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let mut holder = self
            .gates
            .resident_stateless_bif_mut()
            .take()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.target != ResidentBifTarget::ErlDebuggerRerouteArgs
            || holder.destination != destination
            || !matches!(
                holder.terminal.take(),
                Some(ResidentStatelessBifTerminal::Return)
            )
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        self.write_process_word(holder.destination, holder.result)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }
}
