//! Operation-admitted live storage and immutable postlease stateless sources.
use super::*;

pub(super) struct ResidentStatelessBifOwner(Vec<ResidentStatelessBifCohort>);
impl ResidentStatelessBifOwner {
    pub(super) fn try_admit() -> Result<(Self, StatelessRetirement), ResidentStatelessBifFailure> {
        let mut live = Vec::new();
        live.try_reserve_exact(1)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        let mut cleanup = Vec::new();
        cleanup
            .try_reserve_exact(1)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        Ok((Self(live), StatelessRetirement(cleanup)))
    }
    pub(super) fn install(&mut self, holder: ResidentStatelessBifCohort) {
        assert!(self.0.is_empty() && self.0.capacity() >= 1);
        self.0.push(holder);
    }
    /// Consume only a plain lexical cohort while its exact module lender lives.
    /// A declined attempt returns the sole original owner unchanged.
    pub(super) fn try_retire_nonfinal(self, lender: &ExecutionModuleOwner) -> Result<(), Self> {
        self.try_retire_nonfinal_qualified(|owner| owner.same_owner(lender))
    }
    /// Use the independent original opcode loan after a tail return changes
    /// the current module. Exact dispatch-owner identity remains required.
    pub(super) fn try_retire_nonfinal_dispatch(
        self,
        lender: &ExecutionModuleDispatchBorrow,
    ) -> Result<(), Self> {
        self.try_retire_nonfinal_qualified(|owner| owner.same_dispatch_owner(lender))
    }
    fn try_retire_nonfinal_qualified(
        self,
        same_lender: impl FnOnce(&ExecutionModuleDispatchBorrow) -> bool,
    ) -> Result<(), Self> {
        let holder = self.0.first().expect("occupied stateless owner");
        // Exhaustive field classification makes a new owning field require an
        // explicit decision here. Words remain the original lexical seats.
        let ResidentStatelessBifCohort {
            trace_session_retirement,
            retirement_incident,
            retirement,
            generation: _,
            resume_ip: _,
            target: _,
            site: _,
            destination: _,
            fail: _,
            tail: _,
            owner,
            arguments: _,
            literals_ready: _,
            init_get_argument,
            config_fd,
            code_atomic_load,
            system_info_sequential_tracer,
            system_logger_next,
            net_kernel_result,
            compatibility_build,
            init_notification,
            runtime_debugger_notify,
            make_fun3,
            data_construction: _,
            binary_match,
            erl_debugger_breakpoint,
            result: _,
            exception,
            terminal,
            once_terminal,
        } = holder;
        if !trace_session_retirement.is_empty()
            || retirement_incident.is_some()
            || !same_lender(owner)
            || !retirement
                .as_ref()
                .is_some_and(|cleanup| cleanup.0.is_empty())
            || init_get_argument.is_some()
            || config_fd.is_some()
            || code_atomic_load.is_some()
            || system_info_sequential_tracer.is_some()
            || system_logger_next.is_some()
            || net_kernel_result.is_some()
            || compatibility_build.is_some()
            || init_notification.is_some()
            || runtime_debugger_notify.is_some()
            || make_fun3.is_some()
            || binary_match.is_some()
            || erl_debugger_breakpoint.is_some()
            || exception.is_some()
            || terminal.is_some()
            || once_terminal.is_some()
        {
            return Err(self);
        }
        // The immutable lender reference spans this complete drop. Its exact
        // Arc record remains strong, so no module/code finalizer can run here.
        // Empty cleanup backing, scalar construction metadata (Cons, Tuple
        // arity or Float value), and word arrays have no owned sources.
        drop(self);
        Ok(())
    }
    fn into_retirement(mut self) -> StatelessRetirement {
        let mut holder = self.0.pop().expect("occupied stateless owner");
        let mut cleanup = holder
            .retirement
            .take()
            .expect("operation admitted its cleanup before effects");
        let (future, yielding) = match holder.terminal.take() {
            Some(ResidentStatelessBifTerminal::Trap(future)) => (Some(future), None),
            Some(ResidentStatelessBifTerminal::Yielding(seed)) => (None, Some(seed)),
            _ => (None, None),
        };
        let init_notification = holder.init_notification.take().map(|mut notification| {
            ResidentInitNotificationRetirement {
                source: notification.source.take(),
                detach: notification
                    .detach
                    .take()
                    .map(dreamvm_gc::ProcessOwnedTermCohortDetachSession::into_cancellation),
            }
        });
        cleanup.0.push(StatelessSources {
            trace_session_retirement: core::mem::take(&mut holder.trace_session_retirement),
            retirement_incident: holder.retirement_incident.take(),
            owner: Some(holder.owner),
            init_get_argument: holder.init_get_argument.take(),
            config_fd: holder
                .config_fd
                .take()
                .map(|owner| owner.into_cancellation()),
            code_atomic_load: holder
                .code_atomic_load
                .take()
                .map(|owner| owner.into_cancellation()),
            system_info_sequential_tracer: holder.system_info_sequential_tracer.take(),
            system_logger_next: holder.system_logger_next.take(),
            net_kernel_result: holder.net_kernel_result.take(),
            compatibility_build: holder.compatibility_build.take(),
            init_notification,
            runtime_debugger_notify: holder.runtime_debugger_notify.take(),
            make_fun3: holder.make_fun3.take(),
            binary_match: holder.binary_match.take(),
            erl_debugger_breakpoint: holder.erl_debugger_breakpoint.take(),
            once_terminal: holder.once_terminal.take(),
            future,
            yielding,
        });
        // Arguments, result and exception seats disappear only with this lexical
        // holder. No execution coordinate enters StatelessSources.
        cleanup
    }
}
impl core::ops::Deref for ResidentStatelessBifOwner {
    type Target = ResidentStatelessBifCohort;
    fn deref(&self) -> &Self::Target {
        self.0.first().expect("occupied stateless owner")
    }
}
impl core::ops::DerefMut for ResidentStatelessBifOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.first_mut().expect("occupied stateless owner")
    }
}

/// Preadmitted cleanup backing; no execution seat or resume operation.
pub struct StatelessRetirement(Vec<StatelessSources>);
#[derive(Default)]
struct StatelessSources {
    trace_session_retirement: Vec<dreamvm_trace::registry::SelectedTraceSessionRetirementSource>,
    retirement_incident: Option<Box<dyn core::any::Any + Send>>,
    owner: Option<ExecutionModuleDispatchBorrow>,
    init_get_argument: Option<InitGetArgumentAnswer>,
    config_fd: Option<selected_config_fd::ConfigFdCancellation>,
    code_atomic_load: Option<selected_atomic_load::AtomicLoadCancellation>,
    system_info_sequential_tracer: Option<SystemInfoSequentialTracerAnswer>,
    system_logger_next: Option<dreamvm_bif_erlang::vm_registries::SystemLoggerDestination>,
    net_kernel_result: Option<NetKernelResultAnswer>,
    compatibility_build: Option<ResidentCompatibilityBuildAnswer>,
    init_notification: Option<ResidentInitNotificationRetirement>,
    runtime_debugger_notify: Option<RuntimeDebuggerNotifyAnswer>,
    make_fun3: Option<ResidentMakeFun3Answer>,
    binary_match: Option<ResidentBinaryMatchAnswer>,
    erl_debugger_breakpoint: Option<ErlDebuggerBreakpointVerdict>,
    once_terminal: Option<ResidentStatelessBifOnceTerminal>,
    future: Option<dreamvm_error::TrapFuture>,
    yielding: Option<dreamvm_error::YieldingBifStart>,
}
impl StatelessRetirement {
    // Admit an empty original source before any session upgrade or removal.
    pub(super) fn try_admit_trace_sources() -> Result<Self, NativeCallBackendRejection> {
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(1)
            .map_err(|_| NativeCallBackendRejection::Allocation)?;
        sources.push(StatelessSources::default());
        Ok(Self(sources))
    }

    pub(super) fn trace_sources_mut(&mut self) -> TraceSessionSourceSlots<'_> {
        let source = self.0.first_mut().expect("admitted direct process source");
        (
            &mut source.trace_session_retirement,
            &mut source.retirement_incident,
        )
    }

    pub(super) fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        macro_rules! keep {
            ($result:expr) => {
                if let Err(incident) = $result {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        contain_inline_owned_drop(incident);
                    }
                }
            };
        }
        macro_rules! retire {
            ($value:expr) => {
                keep!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop($value)
                )));
            };
        }
        for sources in self.0 {
            if let Some(incident) = sources.retirement_incident {
                keep!(Err::<(), _>(incident));
            }
            for source in sources.trace_session_retirement {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| source.retire())) {
                    Ok(result) => keep!(result),
                    Err(incident) => keep!(Err::<(), _>(incident)),
                }
            }
            retire!(sources.owner);
            retire!(sources.init_get_argument);
            if let Some(owner) = sources.config_fd {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.retire())) {
                    Ok(result) => {
                        keep!(result);
                    }
                    Err(incident) => {
                        keep!(Err::<(), _>(incident));
                    }
                }
            }
            if let Some(owner) = sources.code_atomic_load {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.retire())) {
                    Ok(result) => {
                        keep!(result);
                    }
                    Err(incident) => {
                        keep!(Err::<(), _>(incident));
                    }
                }
            }
            retire!(sources.system_info_sequential_tracer);
            retire!(sources.system_logger_next);
            retire!(sources.net_kernel_result);
            retire!(sources.compatibility_build);
            if let Some(owner) = sources.init_notification {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.retire())) {
                    Ok(result) => {
                        keep!(result);
                    }
                    Err(incident) => {
                        keep!(Err::<(), _>(incident));
                    }
                }
            }
            retire!(sources.runtime_debugger_notify);
            retire!(sources.make_fun3);
            retire!(sources.binary_match);
            retire!(sources.erl_debugger_breakpoint);
            retire!(sources.once_terminal);
            retire!(sources.future);
            retire!(sources.yielding);
        }
        first.map_or(Ok(()), Err)
    }
}
impl<P: SchedulingPolicy> ProcessImpl<P> {
    pub(super) fn retire_stateless_owner(&mut self, owner: ResidentStatelessBifOwner) {
        self.retain_resident_code_mutation_retirement(ResidentCodeMutationRetirement::Stateless(
            owner.into_retirement(),
        ));
    }
    pub(super) fn clear_resident_stateless_bif(&mut self) {
        if let Some(owner) = self.resident_stateless_bif.take() {
            self.retire_stateless_owner(owner);
        }
    }
}
