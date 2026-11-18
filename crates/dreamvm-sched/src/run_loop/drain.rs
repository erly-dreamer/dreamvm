//! Scheduler drains for wakeups, distribution, async I/O, traps, host ingress,
//! and process spawning.

use std::sync::Arc;

use dreamvm_error::Class as ExceptionClass;

use dreamvm_error::{
    ResumeContext, ResumeContextTerminal, ResumeDestination, ResumeDisposition, ResumeFailure,
    ResumeRecipe, TrapCompletion,
};

use dreamvm_etf::{SelectedOwnedEtfEncodeProgress, SelectedOwnedEtfEncodeSession};
use dreamvm_fiber::{Desire, Resume, TimerDeadline};
use dreamvm_interp::LatencyPolicy;
use dreamvm_node_substrate::{
    BreakInfoKind, HostMonitorTarget, HostOp, ProcessEffectAck, ProcessEffectError,
    ProcessEffectOutcome, SpawnReplyResponse, SubstrateQuery,
};
#[cfg(test)]
use dreamvm_node_substrate::{ResidentHostOp, SendDest};
use dreamvm_port::PortMessage;
use dreamvm_process::signal_queue::MonitorObject;
use dreamvm_process::{
    DistMonitorTarget, DistSpawnReplyResult, ExitReason, FiberDeliver, FiberPark,
    OffVmRemoteAction, OffVmRemoteChannelTarget, OutgoingMonitorTarget, PendingDistLink,
    PendingDistMonitor, PendingDistSpawnReply, PendingDistUnlink, PendingOffVmRemoteChannelMonitor,
    PidRouteRelation, ProcessStatus, RegName, ResolvedPidRoute, ResolvedPidRouteState,
    RoutedPidSignal, SpawnOpts,
};

use dreamvm_resources::cross_sched::CrossSchedSignal;
use dreamvm_resources::{DistEvent, DistMonitorObject, DistMonitorRecipient, socket_delivery};
use dreamvm_term::{AtomIndex, Pid as DreamPid, Port as DreamPort, Ref as DreamRef};

use dreamvm_term::{OwnedTerm, PreparedTermBuildPlan, RegionSetTermBuildRejection};
#[cfg(test)]
use erly_symbols::Pid as ErlPid;
use erly_symbols::{Atom, NodeName};

use crate::Scheduler;

#[cfg(feature = "beam")]
type SelectedPortHomeExitSettlement = (
    dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult,
    Option<Box<dyn std::any::Any + Send>>,
    Option<crate::process_kernel::PreparedSelectedPortCloseTrace>,
);

fn restore_routed_port_monitor_down(down: dreamvm_port::PortMonitorDown) -> CrossSchedSignal {
    CrossSchedSignal::PortMonitorDown(dreamvm_resources::CrossSchedPortMonitorDown::new(
        down.observer,
        down.mref,
        match down.object {
            dreamvm_port::PortDownObject::Handle(port) => {
                dreamvm_resources::CrossSchedPortMonitorObject::Handle(port)
            }
            dreamvm_port::PortDownObject::Name(name) => {
                dreamvm_resources::CrossSchedPortMonitorObject::Name(name)
            }
        },
        down.reason,
    ))
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PendingSpawnActivationFailpoint {
    AfterPrivateSeat,
    AfterDirectoryActivation,
}

#[allow(
    clippy::large_enum_variant,
    reason = "node-up preparation transfers its retained plan directly without another allocation"
)]
enum SelectedNodeUpPlanPreparation {
    Ready(PreparedTermBuildPlan),
    Retry,
    Fatal,
}

enum SelectedDeviceApplySettlement {
    Settled,
    Retry,
}

enum SelectedNativeApplySettlement {
    Settled,
    Pending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SelectedTrapCompletionSettlement {
    Terminal,
    RetryParked,
}

const SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET: usize = 64;

fn retire_selected_device_apply_value<T>(value: T) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))) {
        Ok(()) => false,
        Err(incident) => {
            crate::host_attachment::retire_panic_contained(incident);
            true
        }
    }
}

struct SelectedDeviceApplyMessage<'a> {
    token: u64,
    outcome: &'a crate::io::SelectedDeviceApplyOutcome,
}

impl dreamvm_nif::Encode for SelectedDeviceApplyMessage<'_> {
    fn owned_role_count(&self) -> usize {
        1
    }

    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let tag = context.atom(Atom::known("$file_io_apply_result"))?;
        let token = context.signed(self.token as i64)?;
        let source = context.owned_role(self.outcome.result().clone())?;
        let result = if self.outcome.is_raised() {
            let exit = context.atom(Atom::known("EXIT"))?;
            context.tuple(&[exit, source])?
        } else {
            source
        };
        context.tuple(&[tag, token, result])
    }
}

/// Canonical `undef` stacktrace for one selected off-VM eval target.
///
/// The argument owners stay in the eval request. Encoding borrows them into
/// shared roles so a recoverable build can retain its own exact source while
/// admission retry still restores the original request unchanged.
struct SelectedOffVmEvalUndefStack<'a> {
    module: &'a Atom,
    function: &'a Atom,
    arguments: &'a [OwnedTerm],
}

impl dreamvm_nif::Encode for SelectedOffVmEvalUndefStack<'_> {
    fn owned_role_count(&self) -> usize {
        self.arguments.len()
    }

    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut args = context.nil()?;
        for argument in self.arguments.iter().rev() {
            let argument = context.owned_role(argument.clone())?;
            args = context.cons(argument, args)?;
        }
        let module = context.atom(self.module.clone())?;
        let function = context.atom(self.function.clone())?;
        let info = context.nil()?;
        let frame = context.tuple(&[module, function, args, info])?;
        let nil = context.nil()?;
        context.cons(frame, nil)
    }
}

fn settle_selected_nodedown_monitor_exit(
    outcome: crate::process_kernel::SelectedInboundMonitorExitPublication,
) -> bool {
    match outcome {
        crate::process_kernel::SelectedInboundMonitorExitPublication::Retry => false,
        crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
            retirement_incident,
            incident,
        }
        | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
            retirement_incident,
            incident,
        } => {
            if let Some(incident) = incident {
                crate::host_attachment::retire_panic_contained(incident);
            }
            if retirement_incident {
                tracing::error!(
                    target: "dreamvm_sched::distribution",
                    "selected node-down monitor retirement contained a panic"
                );
            }
            true
        }
    }
}

fn prepare_selected_nodeup_message_plan(
    node: &NodeName,
    connection_id: Option<u64>,
    is_hidden: bool,
    opts: dreamvm_process::MonitorNodesOpts,
) -> SelectedNodeUpPlanPreparation {
    let node = node.as_atom().clone();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let nodeup = builder.atom(Atom::known("nodeup"))?;
        let node = builder.atom(node)?;
        let message = if opts.is_bare() {
            builder.tuple(&[nodeup, node])?
        } else {
            let node_type = opts
                .node_type
                .include_key()
                .then(|| builder.atom(Atom::known(if is_hidden { "hidden" } else { "visible" })));
            let connection_id = opts.conn_id.then(|| match connection_id {
                Some(connection_id) => builder.unsigned_integer(connection_id),
                None => builder.atom(Atom::known("undefined")),
            });
            let info = if opts.info_map {
                match (connection_id, node_type) {
                    (None, None) => builder.ordered_atom_map(&[])?,
                    (Some(connection_id), None) => builder
                        .ordered_atom_map(&[(Atom::known("connection_id"), connection_id?)])?,
                    (None, Some(node_type)) => {
                        builder.ordered_atom_map(&[(Atom::known("node_type"), node_type?)])?
                    }
                    (Some(connection_id), Some(node_type)) => builder.ordered_atom_map(&[
                        (Atom::known("connection_id"), connection_id?),
                        (Atom::known("node_type"), node_type?),
                    ])?,
                }
            } else {
                let mut info = builder.nil()?;
                if let Some(node_type) = node_type {
                    let key = builder.atom(Atom::known("node_type"))?;
                    let pair = builder.tuple(&[key, node_type?])?;
                    info = builder.cons(pair, info)?;
                }
                if let Some(connection_id) = connection_id {
                    let key = builder.atom(Atom::known("connection_id"))?;
                    let pair = builder.tuple(&[key, connection_id?])?;
                    info = builder.cons(pair, info)?;
                }
                info
            };
            builder.tuple(&[nodeup, node, info])?
        };
        builder.select_result(message)
    });
    match plan {
        Ok(plan) => SelectedNodeUpPlanPreparation::Ready(plan),
        Err(RegionSetTermBuildRejection::Allocation) => SelectedNodeUpPlanPreparation::Retry,
        Err(_) => SelectedNodeUpPlanPreparation::Fatal,
    }
}

fn prepare_selected_nodeup_host_plan(node: &NodeName) -> SelectedNodeUpPlanPreparation {
    let node = node.as_atom().clone();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let tag = builder.atom(Atom::known(dreamvm_node_substrate::NODEUP_FORWARD_SENTINEL))?;
        let node = builder.atom(node)?;
        let message = builder.tuple(&[tag, node])?;
        builder.select_result(message)
    });
    match plan {
        Ok(plan) => SelectedNodeUpPlanPreparation::Ready(plan),
        Err(RegionSetTermBuildRejection::Allocation) => SelectedNodeUpPlanPreparation::Retry,
        Err(_) => SelectedNodeUpPlanPreparation::Fatal,
    }
}

fn prepare_selected_nodedown_message_plan(
    node: &NodeName,
    cause: dreamvm_resources::DistInboxNodeDownCause,
    is_hidden: bool,
    opts: dreamvm_process::MonitorNodesOpts,
) -> SelectedNodeUpPlanPreparation {
    let node = node.as_atom().clone();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let nodedown = builder.atom(Atom::known("nodedown"))?;
        let node = builder.atom(node)?;
        let message = if opts.is_bare() {
            builder.tuple(&[nodedown, node])?
        } else {
            let connection_id = opts.conn_id.then(|| builder.atom(Atom::known("undefined")));
            let node_type = opts
                .node_type
                .include_key()
                .then(|| builder.atom(Atom::known(if is_hidden { "hidden" } else { "visible" })));
            let reason = opts
                .reason
                .then(|| builder.atom(Atom::known(cause.nodedown_reason_atom())));
            let info = if opts.info_map {
                match (connection_id, node_type, reason) {
                    (None, None, None) => builder.ordered_atom_map(&[])?,
                    (connection_id, node_type, reason) => {
                        let mut pairs = Vec::new();
                        pairs
                            .try_reserve_exact(
                                usize::from(connection_id.is_some())
                                    + usize::from(node_type.is_some())
                                    + usize::from(reason.is_some()),
                            )
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        if let Some(connection_id) = connection_id {
                            pairs.push((Atom::known("connection_id"), connection_id?));
                        }
                        if let Some(node_type) = node_type {
                            pairs.push((Atom::known("node_type"), node_type?));
                        }
                        if let Some(reason) = reason {
                            pairs.push((Atom::known("nodedown_reason"), reason?));
                        }
                        builder.ordered_atom_map(&pairs)?
                    }
                }
            } else {
                let mut info = builder.nil()?;
                if let Some(node_type) = node_type {
                    let key = builder.atom(Atom::known("node_type"))?;
                    let pair = builder.tuple(&[key, node_type?])?;
                    info = builder.cons(pair, info)?;
                }
                if let Some(reason) = reason {
                    let key = builder.atom(Atom::known("nodedown_reason"))?;
                    let pair = builder.tuple(&[key, reason?])?;
                    info = builder.cons(pair, info)?;
                }
                if let Some(connection_id) = connection_id {
                    let key = builder.atom(Atom::known("connection_id"))?;
                    let pair = builder.tuple(&[key, connection_id?])?;
                    info = builder.cons(pair, info)?;
                }
                info
            };
            builder.tuple(&[nodedown, node, info])?
        };
        builder.select_result(message)
    });
    match plan {
        Ok(plan) => SelectedNodeUpPlanPreparation::Ready(plan),
        Err(RegionSetTermBuildRejection::Allocation) => SelectedNodeUpPlanPreparation::Retry,
        Err(_) => SelectedNodeUpPlanPreparation::Fatal,
    }
}

fn prepare_selected_nodedown_host_plan(
    node: &NodeName,
    cause: dreamvm_resources::DistInboxNodeDownCause,
) -> SelectedNodeUpPlanPreparation {
    let node = node.as_atom().clone();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let tag = builder.atom(Atom::known(
            dreamvm_node_substrate::NODEDOWN_FORWARD_SENTINEL,
        ))?;
        let node = builder.atom(node)?;
        let reason = builder.atom(Atom::known(cause.nodedown_reason_atom()))?;
        let message = builder.tuple(&[tag, node, reason])?;
        builder.select_result(message)
    });
    match plan {
        Ok(plan) => SelectedNodeUpPlanPreparation::Ready(plan),
        Err(RegionSetTermBuildRejection::Allocation) => SelectedNodeUpPlanPreparation::Retry,
        Err(_) => SelectedNodeUpPlanPreparation::Fatal,
    }
}

#[cfg(test)]
type PendingSpawnActivationProbe =
    Box<dyn FnMut(PendingSpawnActivationFailpoint, &DreamPid, ProcessStatus)>;

#[cfg(test)]
thread_local! {
    static PENDING_SPAWN_ACTIVATION_PROBE:
        std::cell::RefCell<Option<PendingSpawnActivationProbe>> =
        const { std::cell::RefCell::new(None) };
    static FORCE_PENDING_PLACEMENT_CAPACITY_FAILURE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct PendingSpawnActivationProbeGuard;

#[cfg(test)]
impl Drop for PendingSpawnActivationProbeGuard {
    fn drop(&mut self) {
        PENDING_SPAWN_ACTIVATION_PROBE.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

#[cfg(test)]
pub(crate) fn arm_pending_spawn_activation_probe(
    probe: impl FnMut(PendingSpawnActivationFailpoint, &DreamPid, ProcessStatus) + 'static,
) -> PendingSpawnActivationProbeGuard {
    PENDING_SPAWN_ACTIVATION_PROBE.with(|slot| {
        assert!(
            slot.borrow_mut().replace(Box::new(probe)).is_none(),
            "pending-spawn activation probe already armed"
        );
    });
    PendingSpawnActivationProbeGuard
}

#[cfg(test)]
struct PendingPlacementCapacityFailureGuard;

#[cfg(test)]
impl Drop for PendingPlacementCapacityFailureGuard {
    fn drop(&mut self) {
        FORCE_PENDING_PLACEMENT_CAPACITY_FAILURE.set(false);
    }
}

#[cfg(test)]
fn force_pending_placement_capacity_failure() -> PendingPlacementCapacityFailureGuard {
    FORCE_PENDING_PLACEMENT_CAPACITY_FAILURE.set(true);
    PendingPlacementCapacityFailureGuard
}

#[cfg(test)]
fn pending_placement_capacity_failure_is_forced() -> bool {
    FORCE_PENDING_PLACEMENT_CAPACITY_FAILURE.get()
}

#[cfg(test)]
fn pending_spawn_activation_failpoint(
    point: PendingSpawnActivationFailpoint,
    pid: &DreamPid,
    status: ProcessStatus,
) {
    PENDING_SPAWN_ACTIVATION_PROBE.with(|slot| {
        if let Some(probe) = slot.borrow_mut().as_mut() {
            probe(point, pid, status);
        }
    });
}

/// How an off-slot signal fold for a parked resident ended.
///
/// See [`Scheduler::fold_parked_signals_with_progress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParkedFoldOutcome {
    /// Every queued signal was folded and the resident is still parked. The
    /// caller owns whatever it was going to do next.
    Drained,
    /// A bounded deferred-message build slice ran and published its own
    /// continuation turn. Signals remain queued behind the placeholder.
    Yielded,
    /// The selected signal handler consumed its original Task allowance.
    BudgetYield,
    /// A fatal signal terminated the resident through the auxiliary teardown
    /// path. It is no longer resident in the Store.
    Terminated,
}

impl Scheduler {
    /// The open Task owns the logical allowance, including prior virtual
    /// work. Native homes and closed turns supply no BEAM quota.
    #[cfg(feature = "beam")]
    fn selected_signal_invocation_limit(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::SignalInvocationLimit> {
        let remaining = self.kernel.with_beam_task(pid, |task| {
            task.reduction_accounting
                .open
                .then_some(task.interp.fcalls.max(0) as u32)
        })??;
        let receive_fetch = matches!(
            self.kernel
                .residents
                .resident_required_inbox_prefix(pid)
                .ok()
                .flatten(),
            Some(crate::resident_store::RequiredInboxPrefix::Draining {
                reason: crate::resident_store::RequiredInboxPrefixReason::Fetch {
                    kind: dreamvm_process::ResidentInboxFetchKind::Receive,
                    ..
                } | crate::resident_store::RequiredInboxPrefixReason::PrivateSignals,
                ..
            })
        );
        let preferred_reductions = if receive_fetch {
            (LatencyPolicy::SLOT_BUDGET as u32) / 40
        } else {
            remaining
        };
        Some(dreamvm_process::SignalInvocationLimit {
            preferred_reductions,
            absolute_reductions: if receive_fetch {
                remaining.max(preferred_reductions)
            } else {
                remaining
            },
            receive_fetch,
        })
    }

    #[cfg(feature = "beam")]
    fn service_message_queue_data_conversion_before_staged_front(
        &mut self,
        pid: &DreamPid,
        service_progress: &mut bool,
    ) -> crate::process_kernel::SelectedSignalDrainOutcome {
        let limit = self.selected_signal_invocation_limit(pid);
        let outcome = self.kernel.drain_selected_signals_with_budget(
            pid,
            &mut self.io.port_table,
            &self.env.socket_delivery_registry,
            service_progress,
            limit,
        );
        if matches!(
            outcome,
            crate::process_kernel::SelectedSignalDrainOutcome::BudgetYield
                | crate::process_kernel::SelectedSignalDrainOutcome::Drained
                | crate::process_kernel::SelectedSignalDrainOutcome::Terminated
        ) {
            self.settle_parked_signal_count_units(pid);
        }
        outcome
    }
}

fn module_activation_wake_requires_cancel(
    pending_module_activation_retry: bool,
    terminal: ResumeContextTerminal,
) -> bool {
    pending_module_activation_retry && !matches!(terminal, ResumeContextTerminal::Returned)
}

/// Exact parked-resident destination for one consumed native resume recipe.
///
/// The capability owns no process, heap, root, atom, or register handle. Each
/// terminal delegates immediately to the ProcessKernel transaction that joins
/// the exact resident and its complete mutable RootInventory.
struct ParkedTrapResumeDestination<'kernel> {
    kernel: &'kernel mut crate::process_kernel::ProcessKernel,
    pid: &'kernel DreamPid,
    port_table: &'kernel dreamvm_port::PortTable,
}

/// Typed direct-exit cancellation result for one still-pending native trap.
struct InterruptedTrapClosed;

impl ResumeRecipe for InterruptedTrapClosed {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            let error = builder.atom(erly_symbols::Atom::known("error"))?;
            let closed = builder.atom(erly_symbols::Atom::known("closed"))?;
            let result = builder.tuple(&[error, closed])?;
            builder.select_result(result)
        })
    }
}

impl ResumeDestination for ParkedTrapResumeDestination<'_> {
    fn install_return_detached_term(
        &mut self,
        value: dreamvm_term::DetachedTerm,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_detached_return(self.pid, value)
    }

    fn install_return_term(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel.install_parked_trap_return(self.pid, plan)
    }

    fn install_prim_file_list_dir_return(
        &mut self,
        request: dreamvm_error::PrimFileListDirResumeRequest,
    ) -> Result<(), dreamvm_error::PrimFileListDirResumeRejection> {
        self.kernel
            .install_parked_prim_file_list_dir_return(self.pid, request)
    }

    fn install_loader_file_return(
        &mut self,
        request: dreamvm_error::LoaderFileResumeRequest,
    ) -> Result<(), dreamvm_error::LoaderFileResumeRejection> {
        self.kernel
            .install_parked_loader_file_return(self.pid, self.port_table, request)
    }

    fn install_pg_demonitor_return(
        &mut self,
        reference: dreamvm_term::Ref,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_pg_demonitor_return(self.pid, reference, plan)
    }

    fn install_return_owned_term(&mut self, value: OwnedTerm) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_owned_return(self.pid, value)
    }

    fn install_return_owned_term_build(
        &mut self,
        value: OwnedTerm,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_owned_return_build(self.pid, value, plan)
    }

    fn install_return_owned_terms_build(
        &mut self,
        values: Vec<OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_owned_returns_build(self.pid, values, plan)
    }

    fn install_raise_term(
        &mut self,
        class: ExceptionClass,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_fresh_exception(self.pid, class, plan)
    }

    fn install_raise_owned_terms_build(
        &mut self,
        class: ExceptionClass,
        values: Vec<OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_owned_fresh_exception(self.pid, class, values, plan)
    }

    fn install_rustler_call_completion(
        &mut self,
        request: dreamvm_error::RustlerCallResumeRequest,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_rustler_call_completion(self.pid, request)
    }

    fn install_busy_port_send_retry(
        &mut self,
        request: dreamvm_error::BusyPortSendResumeRequest,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_busy_port_send_retry(self.pid, request)
    }

    fn install_busy_port_command_retry(
        &mut self,
        request: dreamvm_error::BusyPortCommandResumeRequest,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_busy_port_command_retry(self.pid, request)
    }

    fn install_trace_admission_ready(&mut self) -> Result<(), dreamvm_error::ResumeFailure> {
        self.kernel.install_parked_trace_admission_ready(self.pid)
    }

    fn install_regex_continuation(
        &mut self,
        continuation: Box<dyn dreamvm_error::YieldingBifContinuation + Send>,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_regex_continuation(self.pid, continuation)
    }

    fn install_display_string_completion(
        &mut self,
        completion: dreamvm_error::DisplayStringCompletion,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_display_string_completion(self.pid, completion)
    }

    fn install_raise_owned_exception(
        &mut self,
        exception: dreamvm_error::OwnedException,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_exception(self.pid, exception)
    }
}

/// Retire one consumed native-resume owner without letting its destructor
/// unwind the scheduler thread.
///
/// A panic payload may itself have a hostile destructor. Catch that second
/// unwind and forget its replacement payload so the terminal remains final.
fn retire_native_resume_owner<T>(owner: T) -> bool {
    let Err(panic_payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owner)))
    else {
        return false;
    };
    if let Err(second_payload) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(panic_payload)))
    {
        core::mem::forget(second_payload);
    }
    true
}

fn selected_inbound_dist_spawn_options(
    options: &dreamvm_resources::SelectedInboundDistSpawnOptions,
    defaults: &dreamvm_process::SpawnDefaults,
    scheduler_count: usize,
) -> Result<dreamvm_process::DistSpawnOptions, Atom> {
    use dreamvm_process::ProcessPriority;
    use dreamvm_resources::SelectedInboundDistSpawnPriority as Priority;

    if options
        .scheduler
        .is_some_and(|scheduler| scheduler > scheduler_count)
    {
        return Err(Atom::known("badopt"));
    }
    let effective_min = options
        .min_heap_size
        .unwrap_or(0)
        .max(defaults.min_heap_size);
    if options.max_heap_size.is_some_and(|max| max < effective_min) {
        return Err(Atom::known("badopt"));
    }
    Ok(dreamvm_process::DistSpawnOptions {
        link: options.link,
        monitor: options.monitor,
        spawn_opts: SpawnOpts {
            scheduler_binding: options.scheduler.and_then(core::num::NonZeroUsize::new),
            min_heap_size: options.min_heap_size,
            priority: options.priority.map(|priority| match priority {
                Priority::Max => ProcessPriority::Max,
                Priority::High => ProcessPriority::High,
                Priority::Normal => ProcessPriority::Normal,
                Priority::Low => ProcessPriority::Low,
            }),
            max_heap_size: options.max_heap_size,
            max_heap_size_kill: options.max_heap_size_kill,
            max_heap_size_error_logger: options.max_heap_size_error_logger,
            max_heap_size_include_shared_binaries: None,
            fullsweep_after: options.fullsweep_after,
            min_bin_vheap_size: options.min_bin_vheap_size,
            message_queue_data_off_heap: options.message_queue_data_off_heap,
            async_dist: options.async_dist,
            pending_work_limits: dreamvm_process::PendingWorkLimits::default(),
        },
    })
}

fn selected_spawn_terminal_plan(
    header: &crate::resident_store::PendingBeamIntentHeader,
) -> Result<PreparedTermBuildPlan, ()> {
    use crate::resident_store::PendingBeamIntentHeader;

    match header {
        PendingBeamIntentHeader::Mfa {
            module,
            function,
            arity,
        } => {
            let module = module.atom().clone();
            let function = function.atom().clone();
            let arity = *arity;
            PreparedTermBuildPlan::build(arity, move |builder, roots| {
                let mut arguments = builder.nil()?;
                for ordinal in (0..arity).rev() {
                    let root = roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let argument = builder.existing(root)?;
                    arguments = builder.cons(argument, arguments)?;
                }
                let module = builder.atom(module)?;
                let function = builder.atom(function)?;
                let info = builder.nil()?;
                let frame = builder.tuple(&[module, function, arguments, info])?;
                let nil = builder.nil()?;
                let stacktrace = builder.cons(frame, nil)?;
                let undef = builder.atom(Atom::known("undef"))?;
                let reason = builder.tuple(&[undef, stacktrace])?;
                builder.select_result(reason)
            })
            .map_err(|_| ())
        }
        PendingBeamIntentHeader::BadArityFun => {
            PreparedTermBuildPlan::build(1, |builder, roots| {
                let closure = builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let nil = builder.nil()?;
                let application = builder.tuple(&[closure, nil])?;
                let badarity = builder.atom(Atom::known("badarity"))?;
                let reason = builder.tuple(&[badarity, application])?;
                builder.select_result(reason)
            })
            .map_err(|_| ())
        }
        PendingBeamIntentHeader::BadFunTuple => {
            PreparedTermBuildPlan::build(1, |builder, roots| {
                let tuple = builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let badfun = builder.atom(Atom::known("badfun"))?;
                let cause = builder.tuple(&[badfun, tuple])?;
                let erlang = builder.atom(Atom::known("erlang"))?;
                let apply = builder.atom(Atom::known("apply"))?;
                let arity = builder.small(2)?;
                let nil = builder.nil()?;
                let frame = builder.tuple(&[erlang, apply, arity, nil])?;
                let nil = builder.nil()?;
                let stacktrace = builder.cons(frame, nil)?;
                let reason = builder.tuple(&[cause, stacktrace])?;
                builder.select_result(reason)
            })
            .map_err(|_| ())
        }
    }
}

enum SelectedMailboxAwaitServiceOutcome {
    Complete,
    Progress,
    Retry,
}

impl Scheduler {
    /// Enforce queue backstops for fiber process homes before their poller can
    /// consume a delivery. Fibers do not pass through the ordinary bytecode
    /// slot epilogue or the Rust-host registry, so this is their corresponding
    /// scheduler boundary.
    pub(super) fn enforce_fiber_pending_work_limits(&mut self) {
        let defaults = self.kernel.state().cached_pending_work_defaults();
        if defaults.is_empty() && !self.kernel.has_pending_work_limited_residents() {
            return;
        }
        let candidates: Vec<_> = if defaults.is_empty() {
            self.kernel.pending_work_limited_pids()
        } else {
            self.kernel.resident_pids()
        };
        let fibers: Vec<_> = candidates
            .into_iter()
            .filter(|pid| {
                self.kernel
                    .with_resident(pid, |process| process.flags.is_fiber)
                    .unwrap_or(false)
            })
            .collect();
        for pid in fibers {
            let overflow = self
                .kernel
                .with_resident(&pid, |process| {
                    let limits = defaults.tightened_with(process.pending_work_limits());
                    let signal_limit = limits.pending_signals();
                    let message_limit = limits.pending_messages();
                    signal_limit
                        .filter(|limit| process.pending_signal_len() as u64 >= limit.get())
                        .map(|limit| (dreamvm_process::PendingWorkKind::PendingSignals, limit))
                        .or_else(|| {
                            message_limit
                                .filter(|limit| process.pending_message_len() as u64 >= limit.get())
                                .map(|limit| {
                                    (dreamvm_process::PendingWorkKind::PendingMessages, limit)
                                })
                        })
                })
                .flatten();
            let Some((kind, cap)) = overflow else {
                continue;
            };
            // Re-read residency here rather than trusting the candidate list:
            // an earlier iteration's termination can have retired this pid.
            let Some(pid) = self.kernel.resident_pid(&pid) else {
                continue;
            };

            self.terminate_pending_work_overflow_immediately(&pid, kind, cap);
        }
    }

    /// Total wedge-sentinel detections on this scheduler in debug builds.
    ///
    /// A nonzero value means some producer flipped a process `Runnable` without
    /// enqueueing it and the sentinel had to recover it. A correct slot leaves
    /// this unchanged. Used by the wakeup-loss-wedge regression test; the
    /// sentinel and this counter are both `#[cfg(debug_assertions)]`.
    #[cfg(debug_assertions)]
    pub fn wedge_detection_count(&self) -> u64 {
        self.wedge_detections
    }

    /// Route a generic event wake for a fiber without scheduling its synthetic
    /// bytecode tail. Returns `true` when `pid` is a live fiber trap and the
    /// ordinary process-wakeup path must stop.
    pub(crate) fn route_fiber_trap_wake(&mut self, pid: &DreamPid) -> bool {
        self.route_fiber_trap_wake_with_service(pid, false, &mut false)
            .is_some()
    }

    /// A Fiber wake owns its existing Service until its canonical prefix settles.
    /// `None` leaves non-Fiber wake policy with the caller.
    fn route_fiber_trap_wake_with_service(
        &mut self,
        pid: &DreamPid,
        service_authority: bool,
        service_progress: &mut bool,
    ) -> Option<ParkedFoldOutcome> {
        let (fiber_trap, runnable) = self
            .kernel
            .with_resident(pid, |process| {
                (
                    process.flags.is_fiber && process.pending_trap.is_some(),
                    process.status == ProcessStatus::Runnable,
                )
            })
            .unwrap_or((false, false));
        if !fiber_trap {
            return None;
        }

        if runnable
            && self
                .kernel
                .with_beam_task(pid, crate::Task::has_pending_fiber_slot_work)
                .unwrap_or(false)
        {
            // The queued Task owns the fiber's issued effect until its
            // materialization, relationship or collection settles. Preserve
            // that exact run-lane receipt:
            // parking it here would strand the effect, and publishing the
            // body trap could resume the coroutine before its result exists.
            // Arriving signals remain retained for their ordinary owner turn.
            return Some(ParkedFoldOutcome::Drained);
        }

        if service_authority {
            if self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_pending_signals)
                .unwrap_or(false)
            {
                match self.fold_parked_signals_with_progress(pid, service_progress) {
                    ParkedFoldOutcome::Drained => {}
                    outcome => return Some(outcome),
                }
                if self.kernel.resident_has_pending_relationship_trace(pid) {
                    return Some(ParkedFoldOutcome::Yielded);
                }
            }
            if !self.service_selected_parked_system_tasks(pid, service_progress) {
                return Some(ParkedFoldOutcome::Yielded);
            }
            if self.kernel.resident_has_pending_owner_exit(pid)
                || !self.kernel.resident_is_alive(pid)
            {
                return Some(ParkedFoldOutcome::Terminated);
            }
            let effect_ready = self
                .kernel
                .with_resident(pid, |process| {
                    matches!(
                        process.fiber_park(),
                        Some(FiberPark::Deliver(FiberDeliver::EffectDone))
                    )
                })
                .unwrap_or(false);
            if effect_ready {
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    if matches!(
                        process.status,
                        ProcessStatus::Waiting | ProcessStatus::Runnable
                    ) {
                        process.status = ProcessStatus::TrapWaiting;
                    }
                });
                // The original effect poll rechecks retained arrivals before
                // consuming this delivery or entering the coroutine body.
                assert!(
                    self.kernel.publish_pending_trap(pid),
                    "a retained fiber effect keeps its original notification"
                );
                return Some(ParkedFoldOutcome::Drained);
            }
        }

        let (wake_eligible, runnable, observable_exit) = self
            .kernel
            .with_resident(pid, |process| {
                (
                    process.wake_eligible(),
                    process.status == ProcessStatus::Runnable,
                    process.has_pending_observable_exit(),
                )
            })
            .unwrap_or((false, false, false));

        // A fiber's synthetic bytecode tail must never be scheduled while its
        // body trap is live. Events make the trap pollable; they do not make the
        // process bytecode-runnable. Some delivery paths pre-flip a mailbox wait,
        // so restore the authoritative state before publishing the trap.
        if observable_exit {
            self.interrupt_trap_with_exit_signal(pid, service_progress);
        } else if wake_eligible || runnable {
            // Monitor DOWN and trapping-link EXIT arrive as signals. A fiber
            // has no interpreter receive loop to fold them before its parked
            // operation scans the mailbox, so do that owner-thread work at
            // the wake boundary. Without this step a gen_call or multi_call
            // awakened by its server's real exit polls once against an empty
            // mailbox and becomes event-idle forever with the DOWN still
            // queued as a signal.
            self.drain_native_process_signals(pid);
            self.kernel.with_rescheduled_resident_mut(pid, |process| {
                process.status = ProcessStatus::TrapWaiting;
            });
            if self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_deferred_message_builders)
                .unwrap_or(false)
            {
                // Do not let the fiber inspect messages that arrived after the
                // placeholder. The wrapper queued the next bounded build turn.
                return Some(ParkedFoldOutcome::Drained);
            }
            if self.kernel.with_resident(pid, |_| ()).is_some() {
                self.kernel
                    .with_resident_ops(|residents| residents.publish_pending_trap(pid));
            }
        }
        Some(ParkedFoldOutcome::Drained)
    }

    #[cfg(test)]
    pub(crate) fn test_drain_resident_signal_wakeups(&mut self) {
        self.drain_resident_signal_wakeups();
    }

    /// Drive at most one exact-generation resident action under its owner.
    /// Preserve an accepted process-DOWN prefix before a later direct Port DOWN.
    /// The original Port source stays in its existing table/raw FIFO on refusal.
    pub(super) fn drain_older_port_down_arrivals(&mut self, observer: &DreamPid) -> bool {
        if !self.kernel.contains_resident(observer)
            || !self.kernel.resident_has_staged_ingress(observer)
        {
            return true;
        }
        match self
            .kernel
            .drain_selected_resident_staging_with_tracer_context(
                observer,
                Some(&mut self.io.port_table),
                &crate::selected_tracer_event::SelectedTracerEventContext::new(&self.env),
                self.id.0,
            ) {
            crate::process_kernel::ResidentStagedDrainOutcome::Missing => true,
            crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                retirement_incident,
            } => {
                if retirement_incident {
                    tracing::error!(target: "dreamvm_sched::port_delivery",
                        "older Port-DOWN arrival prefix contains a retirement incident");
                }
                true
            }
            crate::process_kernel::ResidentStagedDrainOutcome::Fatal(fatal) => {
                self.kernel.finish_resident_staged_fatal(observer, fatal);
                false
            }
            crate::process_kernel::ResidentStagedDrainOutcome::Parked
            | crate::process_kernel::ResidentStagedDrainOutcome::PendingSpawn
            | crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary { .. } => false,
            #[cfg(feature = "beam")]
            crate::process_kernel::ResidentStagedDrainOutcome::MessageQueueDataConversionRequired => false,
        }
    }

    pub(super) fn drain_resident_signal_wakeups(&mut self) {
        let frontier = self.kernel.pending_resident_action_len();
        for _ in 0..frontier {
            let Some(pid) = self.kernel.pending_resident_action_front() else {
                break;
            };
            if self.kernel.resident_has_pending_owner_exit(&pid) {
                break;
            }
            if self.kernel.resident_has_pending_service(&pid)
                && !(self.kernel.resident_has_staged_high_priority_signal(&pid)
                    || self.kernel.resident_has_staged_system_task_work(&pid))
            {
                break;
            }
            let outcome = self
                .kernel
                .drain_selected_resident_staging_with_tracer_context(
                    &pid,
                    Some(&mut self.io.port_table),
                    &crate::selected_tracer_event::SelectedTracerEventContext::new(&self.env),
                    self.id.0,
                );
            match outcome {
                crate::process_kernel::ResidentStagedDrainOutcome::Missing => {}
                crate::process_kernel::ResidentStagedDrainOutcome::PendingSpawn
                | crate::process_kernel::ResidentStagedDrainOutcome::Parked => {
                    break;
                }
                crate::process_kernel::ResidentStagedDrainOutcome::Fatal(fatal) => {
                    self.kernel.finish_resident_staged_fatal(&pid, fatal);
                }
                crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::staged_delivery",
                            "staged delivery committed after contained owner retirement panic"
                        );
                    }
                    let (special, converted_count) = self
                        .kernel
                        .with_resident(&pid, |process| {
                            (
                                process.has_pending_system_task_signal()
                                    || process.has_pending_primitive_port_connect_grant(),
                                process.has_unsettled_signal_count_units()
                                    && !process.has_pending_signals()
                                    && process.resident_signal_fold_request().is_none(),
                            )
                        })
                        .unwrap_or((false, false));
                    if converted_count {
                        // Direct publication can finish conversion before an
                        // incident retains only Action. A fully drained Action
                        // still owns that receipt before receiver dispatch.
                        self.settle_parked_signal_count_units(&pid);
                    }
                    if special {
                        self.nominate_selected_resident_service(&pid, 0);
                    }
                }
                crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::staged_delivery",
                            "signal prefix committed after contained owner retirement panic"
                        );
                    }
                    break;
                }
                #[cfg(feature = "beam")]
                crate::process_kernel::ResidentStagedDrainOutcome::MessageQueueDataConversionRequired => {
                    if self.kernel.resident_has_pending_owner_exit(&pid)
                        || self.kernel.with_resident(&pid, |process| {
                            matches!(process.status, ProcessStatus::Exiting(_) | ProcessStatus::Exited)
                        }).unwrap_or(true)
                    {
                        break;
                    }
                    let mut service_progress = false;
                    self.service_message_queue_data_conversion_before_staged_front(
                        &pid,
                        &mut service_progress,
                    );
                    // One bounded pass advances the existing conversion. The
                    // restored FIFO front is reconsidered on a later turn.
                    break;
                }
            }
        }
    }

    #[cfg(not(feature = "fault-inject"))]
    fn finish_ordinary_beam_signal_service(&mut self, pid: &DreamPid, progress: &mut bool) -> bool {
        // A retained event batch can outlive its Process trace holder. Keep
        // that kernel-owned continuation on the original trace-service path.
        if self.kernel.has_selected_receive_trace_batch(pid) {
            return false;
        }
        let Ok(Some(charge)) = self.kernel
            .finish_ordinary_beam_signal_service(pid, progress)
        else {
            return false;
        };
        #[cfg(feature = "test-observability")]
        crate::effect_counters::record_fitting_signal_service();
        if charge != 0 {
            self.env.vm_registries.runtime_metrics
                .add_reductions(u64::from(charge));
        }
        true
    }

    /// Apply the full holder and status wake policy after arrival is drained.
    /// `false` retains selected signal-fold or system-task work behind its
    /// purpose-bound service retry rather than an allocating ordinary wake.
    fn finish_drained_resident_signal_wakeup(
        &mut self,
        pid: &DreamPid,
        service_authority: bool,
        service_progress: &mut bool,
    ) -> bool {
        #[cfg(not(feature = "fault-inject"))]
        if service_authority && self.finish_ordinary_beam_signal_service(pid, service_progress) {
            return true;
        }
        if !self.kernel.settle_suspension_timer_release(pid) {
            return false;
        }
        if let Some((status, may_service_selected_tasks)) = self.kernel.residents
            .ordinary_beam_signal_wakeup(pid, service_authority)
            .ok().flatten()
        {
            return self.finish_beam_signal_wakeup(
                pid, service_authority, may_service_selected_tasks, status, service_progress,
            );
        }
        if self.kernel.has_required_inbox_prefix(pid) {
            let control_fetch = self.kernel.is_control_signal_fetch(pid);
            if !self.kernel.required_inbox_prefix_ready(pid) {
                let limit = self.selected_signal_invocation_limit(pid);
                let outcome = self.kernel.drain_selected_signals_with_budget(
                    pid,
                    &mut self.io.port_table,
                    &self.env.socket_delivery_registry,
                    service_progress,
                    limit,
                );
                if matches!(
                    outcome,
                    crate::process_kernel::SelectedSignalDrainOutcome::BudgetYield
                ) {
                    self.settle_parked_signal_count_units(pid);
                    return false;
                }
                if matches!(
                    outcome,
                    crate::process_kernel::SelectedSignalDrainOutcome::Drained
                        | crate::process_kernel::SelectedSignalDrainOutcome::Terminated
                ) {
                    self.settle_parked_signal_count_units(pid);
                }
            }
            if self.kernel.resident_has_pending_owner_exit(pid)
                || !self.kernel.resident_is_alive(pid)
            {
                return true;
            }
            // An accepted selected task may still own a slot in this captured
            // prefix. Serve its existing scheduler authority before testing
            // completion. A literal release retires its Inbox continuation
            // only after its unread semantic check, and an admitted query
            // builds its reply before later fronts change the observation.
            if self
                .kernel
                .with_resident(
                    pid,
                    dreamvm_process::Process::has_pending_selected_system_tasks,
                )
                .unwrap_or(false)
                && (!self.service_selected_parked_system_tasks(pid, service_progress)
                    || self
                        .kernel
                        .with_resident(pid, |process| !process.pending_introspect_is_empty())
                        .unwrap_or(false))
            {
                // One bounded pass can complete only the first query. Every
                // admitted successor retains this same Service.
                return false;
            }
            if !self.kernel.complete_required_inbox_prefix(pid) {
                return false;
            }
            if !control_fetch {
                return self.wake_lexical_semantic_service(pid);
            }
            // Background service keeps the ordinary wait/suspension policy;
            // only an original opcode or self producer requires lexical wake.
        }
        if self
            .kernel
            .with_beam_task(pid, |task| {
                task.interp.has_active_resident_receive_candidate()
            })
            .unwrap_or(false)
            && !self
                .kernel
                .with_resident(pid, |process| process.inbox.has_high_priority_signal())
                .unwrap_or(false)
        {
            // The original task owns the selected coordinate. Resume it before
            // ordinary signal folds can shift seats or advance the generation.
            return self.wake_lexical_semantic_service(pid);
        }
        // The relationship source is attached to this same Service membership.
        // Advance it outside the owner lease before later ordinary arrivals.
        match self
            .kernel
            .advance_target_relationship_trace(pid, Some(&mut self.io.port_table))
        {
            None => {}
            Some(Ok(false)) => return false,
            Some(Ok(true)) => {}
            Some(Err(incident)) => {
                self.kernel.exit_process_with_contained_incident(
                    pid,
                    ExitReason::SystemLimit,
                    incident,
                );
                return true;
            }
        }
        let service_already_pending = self.kernel.resident_has_pending_service(pid);

        let may_service_selected_tasks = service_authority || !service_already_pending;
        let Some(status) = self
            .kernel
            .with_resident(pid, |process| process.status.clone())
        else {
            return true;
        };
        let execution_kind = self.kernel.resident_execution_kind(pid);
        if matches!(
            execution_kind,
            Some(crate::resident_store::ResidentExecutionKind::PendingSpawn)
        ) {
            return false;
        }

        if !matches!(
            execution_kind,
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        ) {
            self.drain_taskless_process_work_with_service(pid, may_service_selected_tasks);
            let _ = self.route_fiber_trap_wake(pid);

            // One taskless fold advances at most one deferred builder slice.
            // Keep the exact Service marker until the remaining FIFO builders
            // settle, including when this slice already published a message.
            let pending = self.kernel.with_resident(pid, |process| {
                (
                    process.has_deferred_message_builders(),
                    process.has_pending_selected_system_tasks(),
                )
            });
            let relationship_pending = self.kernel.resident_has_pending_relationship_trace(pid);
            return !relationship_pending
                && !pending.is_some_and(|(builders, system_tasks)| {
                    builders || (may_service_selected_tasks && system_tasks)
                });
        }

        let encode_fenced = self.kernel.resident_encode_fenced(pid) == Some(true);
        // Deferred GC and CPC retain their original seats while the encoder
        // runs. Their moving service cannot delay a later control or the
        // original body that must release this claim.
        let may_service_selected_tasks = may_service_selected_tasks && !encode_fenced;

        if self.kernel.native_crash_report_pending(pid) {
            // The original uncaught settlement is still alive for its target
            // replies. Fold controls before advancing it, so kill/VM close
            // can withdraw that same source without waiting for diagnostics.
            match self.fold_parked_signals_with_progress(pid, service_progress) {
                ParkedFoldOutcome::Drained => {}
                ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => return false,
                ParkedFoldOutcome::Terminated => return true,
            }
            if !self.service_selected_parked_system_tasks(pid, service_progress) {
                return false;
            }
            let (complete, advanced) = self.kernel.advance_native_crash_report(pid);
            *service_progress |= advanced;
            if self.start_native_crash_rpc(pid) {
                return true;
            }
            if complete {
                self.kernel.restore_process_apply_parent(pid);
            }
            return complete;
        }

        if self.kernel.has_settled_fiber_apply_return(pid) {
            // The original child has returned, but its boot Task still roots
            // the Fiber while the ordered queue-mode marker needs a moving
            // copy. Service that prefix before restoring the opaque future.
            if self
                .kernel
                .with_resident(pid, |process| {
                    process.has_pending_signals()
                        || process.has_pending_message_queue_data_conversion()
                })
                .unwrap_or(false)
            {
                match self.fold_parked_signals_with_progress(pid, service_progress) {
                    ParkedFoldOutcome::Drained => {}
                    ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => return false,
                    ParkedFoldOutcome::Terminated => return true,
                }
            }
            if self
                .kernel
                .with_resident(
                    pid,
                    dreamvm_process::Process::has_pending_message_queue_data_conversion,
                )
                .unwrap_or(false)
            {
                return false;
            }
            if !self.service_selected_parked_system_tasks(pid, service_progress) {
                return false;
            }
            if self.kernel.resident_has_pending_owner_exit(pid)
                || !self.kernel.resident_is_alive(pid)
            {
                return true;
            }
            return self.kernel.restore_process_apply_parent(pid);
        }

        // A fiber remains trap-parked while it waits. Message, DOWN, and
        // timer producers use the ordinary wakeup queue, but waking a
        // fiber means publishing its trap for one readiness check, not
        // putting its synthetic bytecode entry back on the run queue.
        // Some delivery paths pre-flip a wake-eligible process to
        // `Runnable`; restore the fiber's authoritative `TrapWaiting`
        // state before publishing it.
        if let Some(outcome) =
            self.route_fiber_trap_wake_with_service(pid, service_authority, service_progress)
        {
            return !matches!(
                outcome,
                ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield
            );
        }

        // The accepted hard-load candidate owns publication independently of
        // its caller. Use its existing reply-fence interrupt path before any
        // generic parked signal fold can consume the retained fatal signal.
        let retained_load_binary_barrier = self
            .kernel
            .with_resident(pid, |process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.pending_purge_scan.as_ref())
                    .is_some_and(|scan| {
                        scan.is_hard
                            && scan.purpose
                                == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary
                    })
            })
            .unwrap_or(false)
            || self
                .kernel
                .with_beam_task(pid, |task| {
                    task.interp.has_retained_load_binary_signal_barrier()
                })
                .unwrap_or(false);
        // A failed on-load coordinator can ask this original trapped code
        // client to scan its saved frames. Polling the load result cannot
        // settle that request: the coordinator awaits this exact CPC reply.
        // Use the existing parked SystemTask consumer when no interrupting
        // exit is being retained; preserve the original exit barrier otherwise.
        let retained_load_system_task = retained_load_binary_barrier
            && self
                .kernel
                .with_resident(pid, |process| {
                    !process.has_pending_trap_interrupt_exit()
                        && (process.has_pending_system_task_signal()
                            || process.has_pending_selected_system_tasks())
                })
                .unwrap_or(false);
        if retained_load_binary_barrier && !retained_load_system_task {
            self.interrupt_trap_with_exit_signal(pid, service_progress);
            // The ordered reply fold can capture a ControlSignals prefix whose
            // staged suffix still belongs to this same General Service. Action
            // intake cannot advance that prefix; keep its existing retry owner.
            return !self.kernel.has_required_inbox_prefix(pid);
        }

        if self.kernel.has_pending_gc_purpose(pid)
            && self.kernel.resident_execution_kind(pid)
                == Some(crate::resident_store::ResidentExecutionKind::Taskless)
        {
            let terminal = self.kernel.resident_has_staged_high_priority_signal(pid)
                || self.kernel.with_resident(pid, |process| {
                    process.has_high_priority_signal() || process.has_pending_fatal_exit()
                }).unwrap_or(false);
            if !terminal {
                let native_release = self.kernel.with_gc_seat(pid, |seat| {
                    seat.as_ref().and_then(|seat| seat[0].as_ref())
                        .is_some_and(crate::run_loop::PendingGc::is_native_literal_release)
                }).unwrap_or(false);
                if native_release {
                    return self.kernel.complete_native_persistent_literal_release_with_ports(
                        pid, Some(&mut self.io.port_table),
                    ).unwrap_or(false);
                }
                return match self.kernel.complete_taskless_selected_system_tasks_with_ports(
                    pid, Some(&mut self.io.port_table),
                ) {
                    crate::process_kernel::SelectedSystemTaskService::Completed => !self
                        .kernel
                        .with_resident(pid, dreamvm_process::Process::has_pending_system_gc)
                        .unwrap_or(false),
                    crate::process_kernel::SelectedSystemTaskService::Retry => false,
                    crate::process_kernel::SelectedSystemTaskService::Contained(incident) => {
                        self.terminate_process_immediately_with_incident(pid, ExitReason::SystemLimit, incident);
                        true
                    }
                };
            }
        }

        if self.kernel.has_pending_gc_purpose(pid)
            && self.kernel.resident_execution_kind(pid)
                == Some(crate::resident_store::ResidentExecutionKind::RustHost)
        {
            let terminal = self.kernel.resident_has_staged_high_priority_signal(pid)
                || self.kernel.with_resident(pid, |process| {
                    process.has_high_priority_signal() || process.has_pending_fatal_exit()
                }).unwrap_or(false);
            if !terminal {
                let (progressed, exits, retry) = self.kernel.drive_rust_host_with_ports(
                    pid, |_, _, _| {}, Some(&mut self.io.port_table),
                );
                for (pid, reason) in exits {
                    self.terminate_process_immediately(&pid, reason);
                }
                *service_progress |= progressed;
                return !retry && !self.kernel.has_pending_gc_purpose(pid);
            }
        }

        if self.kernel.has_pending_gc_purpose(pid) {
            // This task already owns a GC continuation. Fold the canonical
            // signal prefix, including fatal cancellation,
            // but do not start another collector or introspection transaction.
            if self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_pending_signals)
                .unwrap_or(false)
            {
                match self.fold_parked_signals_with_progress(pid, service_progress) {
                    ParkedFoldOutcome::Drained => {
                        if self.kernel.resident_has_pending_relationship_trace(pid) {
                            return false;
                        }
                    }
                    ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => return false,
                    ParkedFoldOutcome::Terminated => return true,
                }
            }
            let status = self
                .kernel
                .with_resident(pid, |process| process.status.clone());
            if matches!(
                status,
                Some(ProcessStatus::Waiting | ProcessStatus::Runnable)
            ) {
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Runnable;
                });
                self.kernel.ensure_beam_queued(pid, false);
            }
            return true;
        }

        let hibernating = self
            .kernel
            .with_beam_task(pid, |task| task.interp.hibernate_park.is_some())
            .unwrap_or(false);
        if hibernating {
            // Arrival publication can pre-flip Waiting to Runnable for a
            // control request. The existing hibernate continuation is still
            // parked until a user message is present; restore that lifecycle
            // before folding and observing request-position process status.
            let mailbox_empty = self
                .kernel
                .with_resident(pid, |process| process.inbox.message_is_empty())
                .unwrap_or(true);
            if mailbox_empty && matches!(status, ProcessStatus::Waiting | ProcessStatus::Runnable) {
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Waiting
                });
            }
            match self.fold_parked_signals_with_progress(pid, service_progress) {
                ParkedFoldOutcome::Drained => {
                    if self.kernel.resident_has_pending_relationship_trace(pid) {
                        return false;
                    }
                }
                ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => return false,
                ParkedFoldOutcome::Terminated => return true,
            }
            if !self.service_selected_parked_system_tasks(pid, service_progress) {
                return false;
            }
            let wake = self
                .kernel
                .with_resident(pid, |process| {
                    !process.inbox.message_is_empty()
                        && matches!(
                            process.status,
                            ProcessStatus::Waiting | ProcessStatus::Runnable
                        )
                })
                .unwrap_or(false);
            if wake {
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Runnable
                });
                self.kernel.ensure_beam_queued(pid, false);
            }
            return true;
        }

        if status == ProcessStatus::TrapWaiting
            && self
                .kernel
                .with_resident(pid, |process| {
                    process.selected_mailbox_await_status().is_some()
                })
                .unwrap_or(false)
        {
            self.nominate_selected_receive_removal_service(pid, 0);
            return true;
        }

        if may_service_selected_tasks
            && self
                .kernel
                .with_resident(pid, |process| {
                    process.has_pending_selected_introspect_signal()
                        || process.has_pending_system_task_signal()
                        || process.has_pending_owned_system_task_ids()
                })
                .unwrap_or(false)
        {
            match self.fold_parked_signals_with_progress(pid, service_progress) {
                ParkedFoldOutcome::Drained => {
                    if self.kernel.resident_has_pending_relationship_trace(pid) {
                        return false;
                    }
                }
                ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => return false,
                ParkedFoldOutcome::Terminated => return true,
            }
            if self
                .kernel
                .with_resident(
                    pid,
                    dreamvm_process::Process::has_pending_selected_system_tasks,
                )
                .unwrap_or(false)
                && !self.service_selected_parked_system_tasks(pid, service_progress)
            {
                return false;
            }
        }

        if may_service_selected_tasks
            && self
                .kernel
                .with_resident(
                    pid,
                    dreamvm_process::Process::has_pending_selected_system_tasks,
                )
                .unwrap_or(false)
            && !self.service_selected_parked_system_tasks(pid, service_progress)
        {
            return false;
        }

        self.finish_beam_signal_wakeup(
            pid, service_authority, may_service_selected_tasks, status, service_progress,
        )
    }

    // Both ordinary and retained service paths reach this same signal fold and
    // wake policy. The resulting process state is observed after folding.
    fn finish_beam_signal_wakeup(
        &mut self,
        pid: &DreamPid,
        service_authority: bool,
        may_service_selected_tasks: bool,
        status: ProcessStatus,
        service_progress: &mut bool,
    ) -> bool {
        let parked_signal_prefix = status == ProcessStatus::TrapWaiting
            && self
                .kernel
                .with_resident(pid, |process| {
                    process.pending_trap.is_none() || !process.has_pending_trap_interrupt_exit()
                })
                .unwrap_or(false);
        if service_authority
            && (matches!(status, ProcessStatus::Waiting | ProcessStatus::Runnable)
                || parked_signal_prefix)
        {
            // `ResidentSignalServiceBoundary` parks a running interpreter at
            // the same instruction and nominates this exact General service.
            // Arrival draining alone only folds an `ArrivalOwnerClaim` into
            // the resident Inbox; it cannot consume a signal that was already
            // resident when a completed tail continuation reached its return
            // boundary. Settle that resident prefix before waking the same IP,
            // or the interpreter and General service can hand the unchanged
            // signal back and forth forever. Arrival publication can already
            // have changed Waiting to Runnable; the same Service still owns
            // that prefix and must fold it before ordinary dispatch resumes.
            // A trap wait also needs this fold before a later staged control
            // can enter its Inbox. Folding does not poll its native body or
            // resume bytecode. A live future with an interrupting exit keeps
            // the existing trap interruption path below; a no-future wait
            // retains its continuation while trappable exits become messages.
            // An already converted direct message can retain raw fold work
            // after postpublication containment. The same canonical drained
            // pass settles that receipt even with no control left in Inbox.
            match self.fold_parked_signals_with_progress(pid, service_progress) {
                ParkedFoldOutcome::Drained => {
                    if self.kernel.resident_has_pending_relationship_trace(pid) {
                        return false;
                    }
                }
                ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => return false,
                ParkedFoldOutcome::Terminated => return true,
            }
        }
        // The FIFO fold can install a suspension hold, restore a trap wait,
        // or select exit. Wake selection must observe that committed state.
        let semantic_resume = self
            .kernel
            .with_beam_task(pid, |task| {
                task.has_active_lexical_semantic_workspace()
                    || task.pending_resident_materialization.is_some()
            })
            .unwrap_or(false);
        let Some((status, wake_eligible, receive_wake, pending_input)) =
            self.kernel.with_resident(pid, |process| {
                (
                    process.status.clone(),
                    process.wake_eligible(),
                    process.synchronous_port_call
                        || process.inbox.has_unscanned_message()
                        || process.receive_timed_out.is_some(),
                    process.has_pending_signals() || process.has_staged_arrival(),
                )
            })
        else {
            return true;
        };
        match status {
            ProcessStatus::Waiting if !receive_wake && !semantic_resume => {
                // A system task services a blocked receive without starting a
                // new receive_helper attempt. Typed instruction prefixes wake
                // lexically above; later input keeps its own Service turn.
                return !pending_input;
            }
            // Wake-eligible: a plain `Waiting` (Category B producer) OR a
            // mailbox-aware trap (`TrapWaiting` + `trap_wants_mailbox`). The
            // guard catches the latter before the `TrapWaiting` arm below so a
            // mailbox-aware trap wakes on message/DOWN like `Waiting` rather
            // than being confined to the EXIT-only trap arm.
            _ if wake_eligible => {
                // Status not pre-flipped. Flip here so Store queuing sees
                // Runnable and can link the resident.
                self.kernel.with_rescheduled_resident_mut(pid, |proc| {
                    proc.status = ProcessStatus::Runnable;
                });
                // Fault-injection seam (test-only, compiled OUT in the default
                // build via the `fault-inject` feature): stall between the
                // Waiting -> Runnable flip and Store lane linking, so a
                // concurrent thread can observe the Runnable status while the pid
                // is still absent from the run queue (the wedge TOCTOU), or
                // re-home the target in the gap.
                #[cfg(feature = "fault-inject")]
                dreamvm_resources::fault_inject::point(
                    dreamvm_resources::fault_inject::Point::AfterStatusFlipBeforeWake,
                );
                // If this wakeup came from a `receive ... after` timer
                // firing, advance the IP to the `after` clause before
                // re-enqueueing (timer expiry records the resume IP on
                // the process before pushing to pending_wakeups).
                self.resume_after_timeout(pid);
            }
            ProcessStatus::Runnable => {
                // Category A producer already flipped status. Just enqueue.
                // resume_after_timeout is still needed: the ReceiveTimeout
                // arm of expire_timers sets receive_timed_out before pushing.
                self.resume_after_timeout(pid);
                self.kernel.ensure_beam_queued(pid, false);
            }
            ProcessStatus::Exiting(_) => {
                // Exit cascade: the process is dying and needs the scheduler
                // to drive its exit_process sweep.
                self.kernel.ensure_beam_queued(pid, false);
            }
            ProcessStatus::Suspended => {
                // OTP keeps a suspended process off the ordinary run queue,
                // but its owning scheduler still handles process signals and
                // system tasks. This path never dispatches the saved BEAM
                // task or scans ordinary mailbox messages.

                if !self.service_suspended_process_signals_with_service(
                    pid,
                    may_service_selected_tasks,
                    service_progress,
                ) {
                    return false;
                }

                if self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::has_pending_selected_system_tasks,
                    )
                    .unwrap_or(false)
                {
                    return !may_service_selected_tasks;
                }
            }
            ProcessStatus::TrapWaiting => {
                // A trap-parked process must not wake on an ordinary
                // message or DOWN signal. It resumes only when its trap
                // future resolves (`resume_completed_traps`). Fatal exits
                // interrupt immediately. DREAM also interrupts a direct
                // `exit/2` so a supervised accept loop can shut down
                // promptly. A trapped linked exit stays queued until the I/O
                // completes, matching OTP ordering. For example, this lets
                // an HTTP callback finish sending its final body chunk
                // before observing its linked parent's exit.
                let interrupt = self
                    .kernel
                    .with_resident(pid, |p| p.has_pending_trap_interrupt_exit())
                    .unwrap_or(false);
                if interrupt {
                    self.interrupt_trap_with_exit_signal(pid, service_progress);
                    // A surviving trap fold can capture the accepted control
                    // suffix. Only this same Service can finish that prefix;
                    // ordinary Action cannot advance it while the trap waits.
                    if self.kernel.has_required_inbox_prefix(pid) {
                        return false;
                    }
                } else {
                    if self
                        .kernel
                        .with_resident(pid, |process| {
                            process.has_pending_system_task_signal()
                                || process.has_pending_primitive_port_connect_grant()
                        })
                        .unwrap_or(false)
                    {
                        // The target of port_connect/2 can be this same parked
                        // caller. Serve its grant through the original FIFO;
                        // the accepted Home result alone resumes bytecode.
                        match self.fold_parked_signals_with_progress(pid, service_progress) {
                            ParkedFoldOutcome::Drained => {
                                if self.kernel.resident_has_pending_relationship_trace(pid) {
                                    return false;
                                }
                            }
                            ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => {
                                return false;
                            }
                            ParkedFoldOutcome::Terminated => return true,
                        }
                    }
                    if self
                        .kernel
                        .with_resident(pid, |process| {
                            process.has_pending_process_liveness_barrier()
                        })
                        .unwrap_or(false)
                    {
                        self.service_parked_process_liveness(pid, service_progress);
                    }
                }

                if self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::has_pending_selected_system_tasks,
                    )
                    .unwrap_or(false)
                {
                    return !may_service_selected_tasks
                        || self.service_selected_parked_system_tasks(pid, service_progress);
                }
                // With no interrupting exit, the I/O continuation stays parked
                // even when General Service has converted signals to messages.
            }
            ProcessStatus::Hibernated => {
                if self
                    .kernel
                    .with_resident(pid, |process| {
                        process.has_high_priority_signal()
                            || process.has_pending_system_task_signal()
                    })
                    .unwrap_or(false)
                {
                    match self.fold_parked_signals_with_progress(pid, service_progress) {
                        ParkedFoldOutcome::Drained => {
                            if self.kernel.resident_has_pending_relationship_trace(pid) {
                                return false;
                            }
                        }
                        ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => {
                            return false;
                        }
                        ParkedFoldOutcome::Terminated => return true,
                    }
                }
                let has_pending_process_liveness = self
                    .kernel
                    .with_resident(pid, |process| {
                        process.has_pending_process_liveness_barrier()
                    })
                    .unwrap_or(false);
                if has_pending_process_liveness {
                    self.service_parked_process_liveness(pid, service_progress);
                }

                if self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::has_pending_selected_system_tasks,
                    )
                    .unwrap_or(false)
                {
                    return !may_service_selected_tasks
                        || self.service_selected_parked_system_tasks(pid, service_progress);
                }
            }
            // Running: already in a slot -- signal will be drained at its
            //   next LoopRec boundary; no re-enqueue needed.
            // Created: spawn-intent drain handles this.
            // Exited: already removed from the Store, so wake is a no-op.
            _ => {}
        }
        true
    }

    pub(super) fn nominate_selected_resident_service(&mut self, pid: &DreamPid, attempt: u8) {
        let delay = if attempt == 0 {
            0
        } else {
            crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt)
        };
        let deadline = dreamvm_timer::now_ms().saturating_add(delay);
        match self
            .kernel
            .nominate_pending_resident_service(pid, attempt, deadline)
        {
            Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
            Err(error) => {
                panic!("a live resident service nomination was pre-reserved: {error:?}")
            }
        }
        self.schedule_timer_wake(delay);
    }

    pub(super) fn nominate_selected_lexical_semantic_service(
        &mut self,
        pid: &DreamPid,
        attempt: u8,
    ) {
        let delay = if attempt == 0 {
            0
        } else {
            crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt)
        };
        let deadline = dreamvm_timer::now_ms().saturating_add(delay);
        match self
            .kernel
            .nominate_pending_lexical_semantic_service(pid, attempt, deadline)
        {
            Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
            Err(error) => {
                panic!("a lexical semantic Service nomination was pre-reserved: {error:?}")
            }
        }
        self.schedule_timer_wake(delay);
    }

    pub(super) fn nominate_selected_receive_removal_service(
        &mut self,
        pid: &DreamPid,
        attempt: u8,
    ) {
        let delay = if attempt == 0 {
            0
        } else {
            crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt)
        };
        let deadline = dreamvm_timer::now_ms().saturating_add(delay);
        match self
            .kernel
            .nominate_pending_receive_removal_service(pid, attempt, deadline)
        {
            Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
            Err(error) => {
                panic!("a receive-removal Service nomination was pre-reserved: {error:?}")
            }
        }
        self.schedule_timer_wake(delay);
    }

    fn wake_lexical_semantic_service(&mut self, pid: &DreamPid) -> bool {
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return true;
        }
        if !matches!(
            self.kernel.resident_execution_kind(pid),
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        ) {
            return true;
        }
        if self
            .kernel
            .with_resident(pid, |process| process.flags.is_fiber)
            .unwrap_or(false)
        {
            return self.kernel.publish_pending_trap(pid);
        }
        let Some(status) = self
            .kernel
            .with_resident(pid, |process| process.status.clone())
        else {
            return true;
        };
        match status {
            ProcessStatus::Waiting => {
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Runnable;
                    process.synchronous_port_call = false;
                });
                self.kernel.ensure_beam_queued(pid, false)
            }
            ProcessStatus::Runnable | ProcessStatus::Exiting(_) => {
                self.kernel.ensure_beam_queued(pid, false)
            }
            ProcessStatus::Exited => true,
            ProcessStatus::Created
            | ProcessStatus::Running
            | ProcessStatus::TrapWaiting
            | ProcessStatus::Hibernated
            | ProcessStatus::Suspended => false,
        }
    }

    fn service_selected_mailbox_await(
        &mut self,
        pid: &DreamPid,
    ) -> SelectedMailboxAwaitServiceOutcome {
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return SelectedMailboxAwaitServiceOutcome::Complete;
        }
        // The exact await holder retains this rootless selection if folding
        // yields after converting the observable EXIT. Fatal folding still
        // retires the process before its interruption recipe can run.
        if self
            .kernel
            .with_resident(pid, |process| process.has_pending_observable_exit())
            .unwrap_or(false)
        {
            self.kernel
                .with_resident_mut(pid, |process| process.select_mailbox_await_interruption());
        }
        let mut service_progress = false;
        match self.fold_parked_signals_with_progress(pid, &mut service_progress) {
            ParkedFoldOutcome::Terminated => {
                return SelectedMailboxAwaitServiceOutcome::Complete;
            }
            ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => {
                return if service_progress {
                    SelectedMailboxAwaitServiceOutcome::Progress
                } else {
                    SelectedMailboxAwaitServiceOutcome::Retry
                };
            }
            ParkedFoldOutcome::Drained => {}
        }
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return SelectedMailboxAwaitServiceOutcome::Complete;
        }
        if self
            .kernel
            .with_resident(
                pid,
                dreamvm_process::Process::has_pending_selected_system_tasks,
            )
            .unwrap_or(false)
            && !self.service_selected_parked_system_tasks(pid, &mut service_progress)
        {
            return if service_progress {
                SelectedMailboxAwaitServiceOutcome::Progress
            } else {
                SelectedMailboxAwaitServiceOutcome::Retry
            };
        }
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return SelectedMailboxAwaitServiceOutcome::Complete;
        }
        let mailbox_holder = self
            .kernel
            .with_resident(pid, |process| {
                process.selected_mailbox_await_status().is_some()
                    && process.trap_wants_mailbox
                    && process.pending_trap.is_none()
                    && matches!(
                        process.status,
                        ProcessStatus::TrapWaiting | ProcessStatus::Runnable
                    )
            })
            .unwrap_or(false);
        if !mailbox_holder {
            return SelectedMailboxAwaitServiceOutcome::Complete;
        }
        self.kernel.with_rescheduled_resident_mut(pid, |process| {
            process.status = ProcessStatus::TrapWaiting;
        });
        match self.kernel.drive_selected_mailbox_await_for(pid) {
            crate::process_kernel::SelectedMailboxAwaitDrive::Absent
            | crate::process_kernel::SelectedMailboxAwaitDrive::Parked => {
                SelectedMailboxAwaitServiceOutcome::Complete
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Progress => {
                SelectedMailboxAwaitServiceOutcome::Progress
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Retry => {
                if service_progress {
                    SelectedMailboxAwaitServiceOutcome::Progress
                } else {
                    SelectedMailboxAwaitServiceOutcome::Retry
                }
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Installed => {
                let _ = self.kernel.ensure_beam_queued(pid, false);
                SelectedMailboxAwaitServiceOutcome::Complete
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Fatal { incident: None } => {
                self.terminate_process_immediately(pid, ExitReason::SystemLimit);
                SelectedMailboxAwaitServiceOutcome::Complete
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Fatal {
                incident: Some(incident),
            } => {
                self.terminate_process_immediately_with_incident(
                    pid,
                    ExitReason::SystemLimit,
                    incident,
                );
                SelectedMailboxAwaitServiceOutcome::Complete
            }
        }
    }

    // Resume the actual resident GC purpose while its source stays frozen.
    fn resume_frozen_gc_service(&mut self, pid: &DreamPid, progress: &mut bool) -> bool {
        use crate::resident_store::ResidentExecutionKind;
        let native_literal = self.kernel.with_gc_seat(pid, |seat| {
            seat.as_ref().and_then(|seat| seat[0].as_ref())
                .map(crate::run_loop::PendingGc::is_native_literal_release)
        }).flatten().unwrap_or_else(|| {
            self.kernel.with_resident(pid, |process| process.has_pending_persistent_literal_release()).unwrap_or(false)
        });
        match self.kernel.resident_execution_kind(pid) {
            Some(ResidentExecutionKind::Taskless) if native_literal => self.kernel
                .complete_native_persistent_literal_release_with_ports(pid, Some(&mut self.io.port_table))
                .unwrap_or(false),
            Some(ResidentExecutionKind::RustHost) if native_literal => self.kernel
                .complete_rust_host_persistent_literal_release_with_ports(pid, Some(&mut self.io.port_table))
                .unwrap_or(false),
            Some(ResidentExecutionKind::Taskless) => match self.kernel
                .complete_taskless_selected_system_tasks_with_ports(pid, Some(&mut self.io.port_table)) {
                crate::process_kernel::SelectedSystemTaskService::Completed => !self.kernel
                    .with_resident(pid, dreamvm_process::Process::has_pending_system_gc).unwrap_or(false),
                crate::process_kernel::SelectedSystemTaskService::Retry => false,
                crate::process_kernel::SelectedSystemTaskService::Contained(incident) => {
                    self.terminate_process_immediately_with_incident(pid, ExitReason::SystemLimit, incident);
                    true
                }
            },
            Some(ResidentExecutionKind::RustHost) => {
                let (advanced, exits, retry) = self.kernel.drive_rust_host_with_ports(pid, |_, _, _| {}, Some(&mut self.io.port_table));
                for (pid, reason) in exits { self.terminate_process_immediately(&pid, reason); }
                *progress |= advanced;
                !retry && !self.kernel.has_pending_gc_purpose(pid)
            }
            _ => self.service_selected_parked_system_tasks(pid, progress),
        }
    }

    fn service_selected_parked_system_tasks(
        &mut self,
        pid: &DreamPid,
        service_progress: &mut bool,
    ) -> bool {
        if self
            .kernel
            .with_resident(
                pid,
                dreamvm_process::Process::has_pending_owned_system_task_ids,
            )
            .unwrap_or(false)
        {
            return false;
        }
        if self
            .kernel
            .with_gc_seat(pid, |seat| {
                matches!(
                    seat
                        .as_ref()
                        .and_then(|seat| seat[0].as_ref()),
                    Some(crate::run_loop::PendingGc::PostDispatch(_))
                )
            })
            .unwrap_or(false)
        {
            return false;
        }
        let pending_gc = self
            .kernel
            .with_resident(pid, dreamvm_process::Process::has_pending_system_gc)
            .unwrap_or(false);
        let literal_gc = self
            .kernel
            .with_gc_seat(pid, |seat| {
                seat
                    .as_ref()
                    .and_then(|seat| seat[0].as_ref())
                    .is_some_and(crate::run_loop::PendingGc::is_literal_release)
            })
            .unwrap_or(false);
        if pending_gc || literal_gc {
            let requested = self
                .kernel
                .with_gc_seat(pid, |seat| {
                    match seat
                        .as_ref()
                        .and_then(|seat| seat[0].as_ref())
                    {
                        Some(crate::run_loop::PendingGc::SystemTask(pending)) => {
                            Some(pending.requested_mode)
                        }
                        _ => None,
                    }
                })
                .flatten()
                .or_else(|| {
                    self.kernel
                        .with_resident(pid, |process| process.flags.gc_request)
                        .flatten()
                });
            if let Some(mode) = requested {
                let outcome = if literal_gc {
                    self.kernel
                        .collect_parked_persistent_literals(pid, &mut self.io.port_table)
                } else {
                    self.kernel
                        .collect_parked_beam_process(pid, mode, &mut self.io.port_table)
                };
                let Ok(Some((gc_reductions, kill, incident))) = outcome else {
                    return false;
                };
                self.charge_parked_gc_reductions(pid, gc_reductions);
                if kill {
                    if let Some(incident) = incident {
                        self.terminate_process_immediately_with_incident(
                            pid,
                            ExitReason::Killed,
                            incident,
                        );
                    } else {
                        self.terminate_process_immediately(pid, ExitReason::Killed);
                    }
                    return true;
                }
                if let Some(incident) = incident {
                    self.terminate_process_immediately_with_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return true;
                }
            } else {
                match self.kernel.complete_parked_selected_system_gc(pid) {
                    Ok(crate::process_kernel::SelectedSystemTaskService::Completed) => {}
                    Ok(crate::process_kernel::SelectedSystemTaskService::Contained(incident)) => {
                        self.terminate_process_immediately_with_incident(
                            pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        return true;
                    }
                    Ok(crate::process_kernel::SelectedSystemTaskService::Retry) | Err(_) => {
                        return false;
                    }
                }
            }
        }

        let pending_code = self
            .kernel
            .with_resident(
                pid,
                dreamvm_process::Process::has_pending_system_code_checks,
            )
            .unwrap_or(false);
        if pending_code {
            let Ok(Some(completion)) = self
                .kernel
                .complete_parked_selected_system_code_checks(pid, &self.env.code_server)
            else {
                return false;
            };
            self.charge_parked_system_reductions(pid, completion.reductions);
            if let Some(incident) = completion.publication_incident {
                self.terminate_process_immediately_with_incident(
                    pid,
                    ExitReason::SystemLimit,
                    incident,
                );
                return true;
            }
        }

        let generation = self
            .kernel
            .with_beam_task(pid, |task| {
                task.interp.resident_persistent_term_generation()
            })
            .flatten();
        let literal_ready = self
            .kernel
            .with_resident_mut(pid, |process| {
                process.advance_persistent_literal_release_dependency(generation)
            })
            .unwrap_or(false);
        if literal_ready {
            let Ok(Some((reductions, kill, incident))) = self
                .kernel
                .collect_parked_persistent_literals(pid, &mut self.io.port_table)
            else {
                return false;
            };
            self.charge_parked_gc_reductions(pid, reductions);
            if let Some(incident) = incident {
                self.terminate_process_immediately_with_incident(
                    pid,
                    if kill {
                        ExitReason::Killed
                    } else {
                        ExitReason::SystemLimit
                    },
                    incident,
                );
                return true;
            }
            if kill {
                self.terminate_process_immediately(pid, ExitReason::Killed);
                return true;
            }
        } else if generation.is_some_and(|generation| {
            self.kernel
                .with_resident(pid, |process| {
                    process.persistent_literal_release_waits_for(generation)
                })
                .unwrap_or(false)
        }) {
            // The release is accepted and unmarked. Let exactly its captured
            // continuation finish its original rooted result or capacity GC.
            self.kernel.with_rescheduled_resident_mut(pid, |process| {
                if process.status == ProcessStatus::Waiting {
                    process.status = ProcessStatus::Runnable;
                }
            });
            self.kernel.ensure_beam_queued(pid, false);
        }

        let pending_introspect = self
            .kernel
            .with_resident(pid, |process| !process.pending_introspect_is_empty())
            .unwrap_or(false);
        if pending_introspect {
            let trap_parked_requester = self
                .kernel
                .with_resident(pid, |process| {
                    process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_some()
                })
                .unwrap_or(false);
            let in_flight_synchronous_port_call = self
                .kernel
                .with_resident(pid, |process| {
                    process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_none()
                })
                .unwrap_or(false);
            let hibernating = self
                .kernel
                .with_beam_task(pid, |task| task.interp.hibernate_park.is_some())
                .unwrap_or(false);
            let resume_target = !hibernating
                && self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::pending_selected_introspect_requires_resume,
                    )
                    .unwrap_or(false);
            match self.kernel.complete_parked_selected_introspect(
                &self.env.bifs.process_bif_table,
                pid,
                Some(&self.io.port_table),
            ) {
                Ok(true) => {
                    *service_progress = true;
                    if resume_target && !trap_parked_requester && !in_flight_synchronous_port_call {
                        self.kernel.with_rescheduled_resident_mut(pid, |process| {
                            process.status = ProcessStatus::Waiting;
                        });
                    }
                    if trap_parked_requester {
                        let _ = self.kernel.publish_pending_trap(pid);
                    }
                    // General service may also own an interrupted semantic
                    // instruction. Completing introspection must publish the
                    // saved executable continuation before that coalesced
                    // service retires; restoring Waiting alone loses its wake.
                    // A mailbox/future trap keeps its existing trap publisher.
                    let semantic_resume = self
                        .kernel
                        .with_beam_task(pid, |task| task.has_active_lexical_semantic_workspace())
                        .unwrap_or(false);
                    if !trap_parked_requester
                        && !in_flight_synchronous_port_call
                        && (resume_target || semantic_resume)
                        && !self.wake_lexical_semantic_service(pid)
                    {
                        return false;
                    }
                }
                Ok(false) => {}
                Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Retry) => {
                    return false;
                }
                Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Fatal) => {
                    self.terminate_process_immediately(pid, ExitReason::SystemLimit);
                    return true;
                }
                Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Contained(
                    incident,
                )) => {
                    self.terminate_process_immediately_with_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return true;
                }
            }
        }
        true
    }

    /// Drive one bounded FIFO pass over due stable-ingress and system-task
    /// service nominations. Observations remain indexed throughout service, so
    /// unwind or a retryable destination build cannot erase discoverability.
    pub(super) fn drain_pending_resident_services(&mut self) {
        if self.kernel.drive_persistent_literal_releases() {
            self.schedule_timer_wake(crate::process_kernel::selected_owner_exit_retry_delay_ms(1));
        }
        let candidates = self.kernel.pending_resident_service_len();
        if candidates == 0 {
            return;
        }
        let now = dreamvm_timer::now_ms();
        for _ in 0..candidates {
            let Some(observed) = self.kernel.pending_resident_service_due(now) else {
                break;
            };
            let pid = observed.pid();
            let mut service_progress = false;
            #[cfg(not(feature = "fault-inject"))]
            if observed.retry.kind == crate::resident_store::PendingResidentServiceKind::General
                && self.finish_ordinary_beam_signal_service(pid, &mut service_progress)
            {
                let _ = self.kernel.complete_pending_resident_service(&observed);
                continue;
            }

            if observed.retry.kind
                == crate::resident_store::PendingResidentServiceKind::ReceiveRemoval
                && self
                    .kernel
                    .with_resident(pid, |process| {
                        process.selected_mailbox_await_status().is_some()
                    })
                    .unwrap_or(false)
            {
                let (next_attempt, delay) = match self.service_selected_mailbox_await(pid) {
                    SelectedMailboxAwaitServiceOutcome::Complete => {
                        let _ = self.kernel.complete_pending_resident_service(&observed);
                        continue;
                    }
                    SelectedMailboxAwaitServiceOutcome::Progress => (0, 0),
                    SelectedMailboxAwaitServiceOutcome::Retry => {
                        let next_attempt = observed.retry.attempt.saturating_add(1);
                        let delay =
                            crate::process_kernel::selected_owner_exit_retry_delay_ms(next_attempt);
                        (next_attempt, delay)
                    }
                };
                let deadline = now.saturating_add(delay);
                match self
                    .kernel
                    .renew_pending_resident_service(&observed, next_attempt, deadline)
                {
                    Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
                    Err(error) => {
                        panic!("a mailbox-await Service retained Store authority: {error:?}")
                    }
                }
                self.schedule_timer_wake(delay);
                continue;
            }
            // ReceiveRemoval also serves mailbox-aware trap waits. Its
            // coalesced nomination can remain after that holder completes,
            // while an ordinary arrival still needs its destination fold.
            // Drain that exact prefix before applying the existing trap wake
            // policy rather than trying to queue a plain TrapWaiting process.
            let receive_arrival_pending = observed.retry.kind
                == crate::resident_store::PendingResidentServiceKind::ReceiveRemoval
                && self
                    .kernel
                    .with_resident(pid, dreamvm_process::Process::has_staged_arrival)
                    .unwrap_or(false);
            if matches!(
                observed.retry.kind,
                crate::resident_store::PendingResidentServiceKind::LexicalSemantic
                    | crate::resident_store::PendingResidentServiceKind::ReceiveRemoval
            ) && !(receive_arrival_pending
                || self.kernel.has_required_inbox_prefix(pid)
                || self.kernel.resident_has_staged_high_priority_signal(pid)
                || self.kernel.resident_has_staged_system_task_work(pid))
            {
                if self.wake_lexical_semantic_service(pid) {
                    let _ = self.kernel.complete_pending_resident_service(&observed);
                    continue;
                }
                let next_attempt = observed.retry.attempt.saturating_add(1);
                let delay = crate::process_kernel::selected_owner_exit_retry_delay_ms(next_attempt);
                let deadline = now.saturating_add(delay);
                match self
                    .kernel
                    .renew_pending_resident_service(&observed, next_attempt, deadline)
                {
                    Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
                    Err(error) => {
                        panic!("a semantic Service retained Store authority: {error:?}")
                    }
                }
                self.schedule_timer_wake(delay);
                continue;
            }
            let mut completed = if self.kernel.gc_source_is_frozen(pid)
                && !self.kernel.resident_has_staged_high_priority_signal(pid)
                && !self
                    .kernel
                    .with_resident(pid, |process| {
                        process.has_high_priority_signal() || process.has_pending_fatal_exit()
                    })
                    .unwrap_or(false)
            {
                let completed = self.resume_frozen_gc_service(pid, &mut service_progress);
                // A thawed source still belongs to this Service until its
                // captured prefix and later staged arrivals are drained.
                completed
                    && !self.kernel.has_required_inbox_prefix(pid)
                    && !self.kernel.resident_has_staged_ingress(pid)
            } else {
                match self.kernel.drain_selected_resident_staging_with_intent(
                    pid,
                    Some(&mut self.io.port_table),
                    if self.kernel.has_required_inbox_prefix(pid) {
                        crate::process_kernel::ResidentStagedDrainIntent::RequiredInboxPrefix
                    } else {
                        crate::process_kernel::ResidentStagedDrainIntent::Service
                    },
                    Some(&crate::selected_tracer_event::SelectedTracerEventContext::new(&self.env)),
                    Some(self.id.0),
                ) {
                    crate::process_kernel::ResidentStagedDrainOutcome::Missing => true,
                    crate::process_kernel::ResidentStagedDrainOutcome::PendingSpawn
                    | crate::process_kernel::ResidentStagedDrainOutcome::Parked => false,
                    #[cfg(feature = "beam")]
                    crate::process_kernel::ResidentStagedDrainOutcome::MessageQueueDataConversionRequired => {
                        if self.kernel.resident_has_pending_owner_exit(pid)
                            || self.kernel.with_resident(pid, |process| {
                                matches!(process.status, ProcessStatus::Exiting(_) | ProcessStatus::Exited)
                            }).unwrap_or(true)
                        {
                            false
                        } else {
                            self.service_message_queue_data_conversion_before_staged_front(
                                pid,
                                &mut service_progress,
                            );
                            false
                        }
                    }
                    crate::process_kernel::ResidentStagedDrainOutcome::Fatal(fatal) => {
                        let _ = self.kernel.complete_pending_resident_service(&observed);
                        self.kernel.finish_resident_staged_fatal(pid, fatal);
                        continue;
                    }
                    crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                        retirement_incident,
                    } => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::staged_delivery",
                                "resident service committed after contained owner retirement panic"
                            );
                        }
                        if self
                            .kernel
                            .with_resident(pid, |process| {
                                process.selected_mailbox_await_status().is_some()
                            })
                            .unwrap_or(false)
                        {
                            match self.service_selected_mailbox_await(pid) {
                                SelectedMailboxAwaitServiceOutcome::Complete => true,
                                SelectedMailboxAwaitServiceOutcome::Retry => false,
                                SelectedMailboxAwaitServiceOutcome::Progress => {
                                    match self
                                    .kernel
                                    .renew_pending_resident_service(&observed, 0, now)
                                {
                                    Ok(())
                                    | Err(
                                        crate::resident_store::ResidentSeatError::StaleDirectory,
                                    ) => {}
                                    Err(error) => panic!(
                                        "a progressing mailbox-await Service retained Store authority: {error:?}"
                                    ),
                                }
                                    self.schedule_timer_wake(0);
                                    continue;
                                }
                            }
                        } else {
                            self.finish_drained_resident_signal_wakeup(
                                pid,
                                true,
                                &mut service_progress,
                            )
                        }
                    }
                    crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary {
                        retirement_incident,
                    } => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::staged_delivery",
                                "resident signal prefix committed after contained owner retirement panic"
                            );
                        }
                        if self
                            .kernel
                            .with_resident(pid, |process| {
                                process.selected_mailbox_await_status().is_some()
                            })
                            .unwrap_or(false)
                        {
                            match self.service_selected_mailbox_await(pid) {
                                SelectedMailboxAwaitServiceOutcome::Complete => true,
                                SelectedMailboxAwaitServiceOutcome::Retry => false,
                                SelectedMailboxAwaitServiceOutcome::Progress => {
                                    match self
                                    .kernel
                                    .renew_pending_resident_service(&observed, 0, now)
                                {
                                    Ok(())
                                    | Err(
                                        crate::resident_store::ResidentSeatError::StaleDirectory,
                                    ) => {}
                                    Err(error) => panic!(
                                        "a progressing mailbox-await Service retained Store authority: {error:?}"
                                    ),
                                }
                                    self.schedule_timer_wake(0);
                                    continue;
                                }
                            }
                        } else {
                            self.finish_drained_resident_signal_wakeup(
                                pid,
                                true,
                                &mut service_progress,
                            )
                        }
                    }
                }
            };

            if (completed
                || self
                    .kernel
                    .with_resident(pid, |process| {
                        process.ready_persistent_literal_release().is_some()
                    })
                    .unwrap_or(false))
                && matches!(
                    self.kernel.resident_execution_kind(pid),
                    Some(crate::resident_store::ResidentExecutionKind::RustHost)
                )
            {
                let started = std::time::Instant::now();
                let ledger = &mut self.drive_ledger;
                let (progressed, fatal_exits, retry) = self
                    .kernel
                    .drive_rust_host_with_ports(pid, |kind, messages, elapsed| {
                        ledger.record_driver(kind, messages, elapsed)
                    }, Some(&mut self.io.port_table));
                ledger.record_pass(started.elapsed());
                for (pid, reason) in fatal_exits {
                    self.terminate_process_immediately(&pid, reason);
                }
                service_progress |= progressed;
                completed = !progressed && !retry;
            }

            if completed {
                let _ = self.kernel.complete_pending_resident_service(&observed);
                continue;
            }

            let next_attempt = if service_progress {
                0
            } else {
                observed.retry.attempt.saturating_add(1)
            };
            let delay = if service_progress {
                0
            } else {
                crate::process_kernel::selected_owner_exit_retry_delay_ms(next_attempt)
            };
            let deadline = now.saturating_add(delay);
            match self
                .kernel
                .renew_pending_resident_service(&observed, next_attempt, deadline)
            {
                Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
                Err(error) => {
                    panic!("a due resident service retained Store authority: {error:?}")
                }
            }
            self.schedule_timer_wake(delay);
        }
    }

    /// Handle typed signal work for one suspended BEAM resident without
    /// publishing its execution task.
    ///
    /// OTP's suspended bit prevents ordinary process execution, not signal
    /// handling. The owner therefore folds signals at this scheduler boundary:
    /// fatal exits take the normal auxiliary teardown path, converting signals
    /// retain their arrival slot, and accepted system tasks run against saved
    /// scheduler-owned state. The process remains `Suspended` unless it dies.
    ///
    /// OTP: `erl_process.c` `schedule()` -- `ERTS_PSFLG_ACTIVE_SYS` overrides
    /// `ERTS_PSFLG_SUSPENDED` in the run decision, so a suspended process is
    /// still picked for `RUNNING_SYS`, runs `erts_proc_sig_handle_incoming`
    /// and `execute_sys_tasks`, and schedules back out without touching
    /// Erlang code.
    pub(crate) fn service_suspended_process_signals(&mut self, pid: &DreamPid) {
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return;
        }

        let may_service = !self.kernel.resident_has_pending_service(pid);

        let mut service_progress = false;
        if !self.service_suspended_process_signals_with_service(
            pid,
            may_service,
            &mut service_progress,
        ) {
            self.nominate_selected_resident_service(pid, 0);
        }
    }

    fn service_suspended_process_signals_with_service(
        &mut self,
        pid: &DreamPid,
        may_service_selected_tasks: bool,
        service_progress: &mut bool,
    ) -> bool {
        if !self
            .kernel
            .with_resident(pid, |process| process.status == ProcessStatus::Suspended)
            .unwrap_or(false)
        {
            return true;
        }
        if !matches!(
            self.kernel.resident_execution_kind(pid),
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        ) {
            // A suspended resident with no interpreter task (a native host or
            // lifecycle-only record) keeps its pre-existing owner-thread
            // service: the taskless drain converts and applies the same signal
            // stream without any run-queue publication.

            self.drain_taskless_process_work_with_service(pid, may_service_selected_tasks);

            return !may_service_selected_tasks
                || !self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::has_pending_selected_system_tasks,
                    )
                    .unwrap_or(false);
        }

        match self.fold_parked_signals_with_progress(pid, service_progress) {
            ParkedFoldOutcome::Drained => {}
            ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => return false,
            ParkedFoldOutcome::Terminated => return true,
        }

        if !self
            .kernel
            .with_resident(pid, |process| process.status == ProcessStatus::Suspended)
            .unwrap_or(false)
        {
            return true;
        }

        if may_service_selected_tasks
            && !self.service_selected_parked_system_tasks(pid, service_progress)
        {
            return false;
        }
        true
    }

    /// Serve an ordered liveness barrier for a process whose continuation must
    /// remain parked.
    ///
    /// The target's arrival owner has already folded the accepted prefix. The
    /// ordinary signal fold therefore observes every prior message and signal
    /// before the barrier. It neither polls nor cancels a pending trap and it
    /// never enters bytecode. A bounded deferred-message build republishes its
    /// own wake, retaining the barrier for the next owner-service turn.
    // An ordinary purge may first need to fold a nonfatal prefix so its
    // following reply can enter from the original retained arrival suffix.
    fn service_parked_process_liveness(&mut self, pid: &DreamPid, service_progress: &mut bool) {
        let should_serve = self
            .kernel
            .with_resident(pid, |process| {
                matches!(
                    process.status,
                    ProcessStatus::TrapWaiting | ProcessStatus::Hibernated
                ) && (process.has_pending_process_liveness_barrier()
                    || (process.has_pending_signals()
                        && !process.has_pending_fatal_exit()
                        && process
                            .rare_opt()
                            .and_then(|rare| rare.pending_purge_scan.as_ref())
                            .is_some_and(|scan| {
                                !(scan.is_hard
                                    && scan.purpose
                                        == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary)
                            })))
            })
            .unwrap_or(false);
        if !should_serve {
            return;
        }
        let _ = self.fold_parked_signals_with_progress(pid, service_progress);
    }

    /// Fold every signal queued for the off-slot resident `pid` through the
    /// interpreter's own reduction-boundary signal fold.
    ///
    /// One fold serves residents held by an explicit `suspend` and residents
    /// waiting on an asynchronous operation, so a signal means the same thing
    /// in both. Every variant keeps its arrival
    /// slot and its documented conversion: trappable exits and monitor DOWNs
    /// become mailbox messages, relationship operations apply to the resident,
    /// and the first fatal exit or port exit selects the canonical owner-exit
    /// terminal. A retained resident awaiting terminal preparation cannot
    /// resume bytecode. The owner-exit service keeps the complete auxiliary
    /// teardown (owned ports, ETS tables, resource owners, exit trace) that an
    /// off-slot death needs.
    ///
    /// The fold never enters the dispatch loop: no bytecode runs between a
    /// fatal signal and the death.
    ///
    /// OTP: `erl_proc_sig_queue.c::erts_proc_sig_handle_incoming` folds each
    /// signal it reaches and stops at the one that starts the exit;
    /// `erts_proc_sig_handle_exit` then drains what is left.
    fn fold_parked_signals_with_progress(
        &mut self,
        pid: &DreamPid,
        progress: &mut bool,
    ) -> ParkedFoldOutcome {
        let limit = self.selected_signal_invocation_limit(pid);
        self.kernel
            .with_resident_mut(pid, |process| process.begin_signal_invocation(limit));
        // The first fold admits a literal release behind its retained Inbox
        // continuation before the unread scan freezes its source. Serve that
        // accepted task before the continuation can make this fold yield again.
        if (self.kernel.gc_source_is_frozen(pid)
            || self
                .kernel
                .with_resident(
                    pid,
                    dreamvm_process::Process::has_pending_persistent_literal_release,
                )
                .unwrap_or(false))
            && !self.kernel.literal_release_signal_check_complete(pid)
            && !self.kernel.resident_has_staged_high_priority_signal(pid)
            && !self
                .kernel
                .with_resident(pid, |process| {
                    process.has_high_priority_signal() || process.has_pending_fatal_exit()
                })
                .unwrap_or(false)
        {
            let completed = self.resume_frozen_gc_service(pid, progress);
            if !completed {
                if self
                    .kernel
                    .with_resident_mut(pid, |process| process.signal_invocation_yield(false, false))
                    .unwrap_or(false)
                {
                    self.settle_parked_signal_count_units(pid);
                    return ParkedFoldOutcome::BudgetYield;
                }
                return ParkedFoldOutcome::Yielded;
            }
            if !self.kernel.resident_is_alive(pid)
                || self.kernel.resident_has_pending_owner_exit(pid)
            {
                self.settle_parked_signal_count_units(pid);
                return ParkedFoldOutcome::Terminated;
            }
        }
        {
            // Selected signal payloads and live tokens never cross back into
            // the interpreter. The ProcessKernel owns their exact resident
            // fold and any secondary wake publication under Store authority.
            let signal_outcome = self.kernel.drain_selected_signals_with_budget(
                pid,
                &mut self.io.port_table,
                &self.env.socket_delivery_registry,
                progress,
                limit,
            );
            if let crate::process_kernel::SelectedSignalDrainOutcome::BudgetYield = signal_outcome {
                self.settle_parked_signal_count_units(pid);
                return ParkedFoldOutcome::BudgetYield;
            }
            // A selected owner exit can retain the resident while terminal
            // preparation retries. Terminal selection prevents bytecode
            // resumption; physical presence must not publish an ordinary wake.
            if self.kernel.resident_has_pending_owner_exit(pid)
                || !self.kernel.resident_is_alive(pid)
            {
                self.settle_parked_signal_count_units(pid);
                return ParkedFoldOutcome::Terminated;
            }
            if self
                .kernel
                .with_resident(pid, |process| {
                    !process.has_pending_signals()
                        && process.resident_signal_fold_request().is_none()
                })
                .unwrap_or(false)
            {
                // The selected OTP signal pass is complete even though a
                // signal-owned operation may retain a separate continuation.
                self.settle_parked_signal_count_units(pid);
            }
            // The signal fold may have admitted a query before this captured
            // prefix finishes. Its reply owns that exact request position.
            if self.kernel.resident_execution_kind(pid)
                == Some(crate::resident_store::ResidentExecutionKind::Beam)
                && self
                    .kernel
                    .with_resident(pid, |process| !process.pending_introspect_is_empty())
                    .unwrap_or(false)
                && (!self.service_selected_parked_system_tasks(pid, progress)
                    || self
                        .kernel
                        .with_resident(pid, |process| !process.pending_introspect_is_empty())
                        .unwrap_or(false))
            {
                return ParkedFoldOutcome::Yielded;
            }
            if self.kernel.is_control_signal_fetch(pid)
                && !self.kernel.complete_required_inbox_prefix(pid)
            {
                return ParkedFoldOutcome::Yielded;
            }
            let Some(encode_fenced) = self.kernel.resident_encode_fenced(pid) else {
                return ParkedFoldOutcome::Yielded;
            };
            if self
                .kernel
                .with_resident(pid, |process| {
                    if encode_fenced {
                        process.has_pending_control_signals()
                    } else {
                        process.has_pending_signals() || process.has_pending_owned_system_task_ids()
                    }
                })
                .unwrap_or(false)
            {
                return ParkedFoldOutcome::Yielded;
            }
            self.settle_parked_signal_count_units(pid);
            ParkedFoldOutcome::Drained
        }
    }

    fn charge_parked_gc_reductions(&mut self, pid: &DreamPid, reductions: u32) {
        self.charge_parked_system_reductions(pid, reductions);
        self.kernel.with_beam_task_mut(pid, |task| {
            if task.reduction_accounting.open {
                task.charge_published_reductions(reductions);
            }
        });
    }

    /// Settle one combined OTP raw-count receipt at a fully drained signal
    /// invocation. A refused Service leaves the raw suffix on ProcessRareState.
    fn settle_parked_signal_count_units(&mut self, pid: &DreamPid) {
        if let Ok(Some(charge)) = self.kernel.residents.settle_signal_count_units(pid)
            && charge != 0
        {
            self.env.vm_registries.runtime_metrics.add_reductions(u64::from(charge));
        }
    }

    fn charge_parked_system_reductions(&mut self, pid: &DreamPid, reductions: u32) {
        let reductions = u64::from(reductions);
        if reductions == 0 {
            return;
        }
        self.env
            .vm_registries
            .runtime_metrics
            .add_reductions(reductions);
        self.kernel.with_resident_mut(pid, |process| {
            process.reductions = process.reductions.saturating_add(reductions);
        });
    }

    /// Reclaim transient BEAM apply runners whose owning fiber has exited.
    pub(super) fn drain_fiber_apply_cancels(&mut self) {
        for runner in self.kernel.take_pending_fiber_apply_cancels() {
            if let Some(key) = self.apply_result_route_key(&runner) {
                self.io.apply_result_routes.remove(&key);
            }
            self.terminate_process_immediately(&runner, ExitReason::Kill);
        }
    }

    /// Drain the persistent [`DistInbox`] and apply queued events.
    ///
    /// Called at slot entry from [`Self::run_one`], after
    /// `resume_completed_traps` and before the next Store lease. The default
    /// runtime swaps out the complete pending batch. The selected
    /// runtime withdraws one exact FIFO head and restores it when destination
    /// publication needs another scheduler pass. Later distribution effects
    /// therefore cannot overtake an unpublished message.
    ///
    /// The inbox uses a short critical section to swap out the pending batch.
    /// Event handling happens after the lock has been released.
    #[inline]
    pub(super) fn drain_dist_inbox(&mut self) {
        if self.io.dist_inbox_rx.is_empty() {
            return;
        }
        self.drain_dist_inbox_slow();
    }

    #[cold]
    #[inline(never)]
    fn drain_dist_inbox_slow(&mut self) {
        if let Some(event) = self.io.dist_inbox_rx.take_front()
            && let Err(event) = self.apply_selected_dist_event(event)
        {
            self.io.dist_inbox_rx.restore_front(event);
        }
    }

    /// Drain selected arrival notices, exact PID controls, and raw controls.
    ///
    /// Arrival notices and exact controls are coherently re-resolved before any
    /// resident action. Raw records retain default compatibility and the
    /// scheduler controls which intentionally remain outside PID ingress.
    ///
    /// Called at slot entry from [`Self::run_one`], ordered alongside
    /// [`Self::drain_dist_inbox`] / [`Self::drain_host_ops`] and before
    /// Store lease selection, so a signal that unparks a target this slot is on
    /// a run lane before the `Drained` check. Draining swaps out the pending
    /// batch under a short lock and applies it after releasing the lock. A
    /// single-scheduler VM has no sibling producer, so the inbox stays empty.
    ///
    /// Returns whether any signal was applied. The caller uses that to decide
    /// whether this slot must re-poll trap completions: several arms here
    /// (`IntrospectReply`, the `{io_reply, Ref, _}` intercept a staged delivery
    /// runs) resolve a trapped process's reply slot, and the slot's earlier
    /// `resume_completed_traps` pass has already run by the time they do.
    pub(super) fn drain_scheduler_inbox(&mut self) -> bool {
        const ARRIVAL_NOTICE_BATCH_BOUND: usize = 64;

        let mut applied = false;

        for _ in 0..ARRIVAL_NOTICE_BATCH_BOUND {
            let Some(notice) = self.io.arrival_inbox_rx.take_front() else {
                break;
            };
            #[cfg(feature = "test-observability")]
            self.work_observation.record_cross_home_process_signal();
            if !self.apply_arrival_notice(notice) {
                break;
            }
            applied = true;
        }
        if !self.io.arrival_inbox_rx.is_empty() {
            self.io.doorbell.ring();
        }
        if let Some(signal) = self.io.routed_pid_inbox_rx.take_front() {
            applied = true;
            #[cfg(feature = "test-observability")]
            self.authority_observation.record_wake_drain();
            #[cfg(feature = "test-observability")]
            self.work_observation.record_cross_home_process_signal();
            self.apply_routed_pid_signal(signal);
        }

        if let Some(signal) = self.io.sched_inbox_rx.take_front() {
            applied = true;
            #[cfg(feature = "test-observability")]
            if Self::is_forwardable_cross_sched(&signal) {
                self.work_observation.record_cross_home_process_signal();
            }
            self.apply_cross_sched_signal(signal);
        }
        applied
    }

    fn apply_arrival_notice(&mut self, notice: dreamvm_process::ArrivalWakeNotice) -> bool {
        let notice = match self.kernel.state().re_resolve_pid_route(notice.route()) {
            PidRouteRelation::Current => notice,
            PidRouteRelation::Superseded { current } => match notice.restamp(current) {
                Ok(notice) => notice,
                Err(notice) => {
                    self.io.arrival_inbox_rx.restore_front(notice);
                    return false;
                }
            },
            PidRouteRelation::UnexpectedMoving => {
                self.io.arrival_inbox_rx.restore_front(notice);
                return false;
            }
            PidRouteRelation::NotLive
            | PidRouteRelation::StaleGeneration
            | PidRouteRelation::StaleProducer
            | PidRouteRelation::FutureEpoch
            | PidRouteRelation::CorruptTransition => {
                self.retire_arrival_notice(notice);
                return true;
            }
        };
        let Some(home) = Self::resolved_route_home(notice.route()) else {
            self.io.arrival_inbox_rx.restore_front(notice);
            return false;
        };
        if self
            .kernel
            .state()
            .cross_sched_home()
            .is_some_and(|local| local != home)
        {
            if let Err(notice) = self
                .kernel
                .state()
                .repost_arrival_notice_recovering(home, notice)
            {
                self.io.arrival_inbox_rx.restore_front(notice);
                return false;
            }
            return true;
        }
        if !self.kernel.contains_resident(notice.route().key().pid()) {
            self.io.arrival_inbox_rx.restore_front(notice);
            return false;
        }
        let claim = match notice.into_owner_claim_recover() {
            Ok(claim) => claim,
            Err(notice) => {
                self.io.arrival_inbox_rx.restore_front(notice);
                return false;
            }
        };
        self.kernel.with_resident_owner(|owner| {
            dreamvm_process::ResidentOwner::commit_arrival_owner_claim(owner, claim)
        });
        true
    }

    fn retire_arrival_notice(&mut self, notice: dreamvm_process::ArrivalWakeNotice) {
        let target = notice.route().key().pid().clone();
        let retired = notice.retire_for_shutdown();
        if retired.is_empty() {
            return;
        }
        // Signals that arrived after the target stopped listening still owe
        // their sender a noproc DOWN, EXIT, or unlink acknowledgement.
        let (retired, settled) = self.kernel.with_resident_owner(|owner| {
            dreamvm_process::settle_retired_staged_relationships(owner, &target, retired)
        });
        if let Err(incident) = settled {
            crate::host_attachment::retire_panic_contained(incident);
        }
        if retired.is_empty() {
            return;
        }
        let mut containment =
            crate::process_kernel::contain_failed_resident_staged_front(&target, retired, None);
        if let Err(incident) = self.kernel.with_resident_owner(|owner| {
            crate::process_kernel::commit_contained_staged_failures(owner, &mut containment)
        }) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    pub(crate) fn retire_arrival_notices_for_shutdown(&mut self) {
        let notices = self.io.arrival_inbox_rx.close_and_drain_owned();
        for notice in notices {
            self.retire_arrival_notice(notice);
        }
    }

    /// Settle scheduler-owned effects from a completed distribution
    /// incarnation without dispatching an ordinary BEAM process.
    ///
    /// The distribution owner calls this after peer node-down events have been
    /// emitted and worker ingress is quiescent. Node-down application may route
    /// relationship signals to sibling owners, so each scheduler performs both
    /// drains before the shared identity domain completes its reset.
    #[doc(hidden)]
    pub fn reset_distribution_incarnation(&mut self) {
        let _vm_global_guard = self.install_vm_globals();
        // A fenced native owner may have deposited its final reply or
        // termination effect. Apply those before node-down, then discard any
        // remote output they produced after the old peer pool is gone.
        self.drain_host_ops();
        self.drain_dist_inbox();
        let _ = self.drain_scheduler_inbox();
        self.drain_resident_signal_wakeups();
        self.kernel
            .state_mut()
            .clear_pending_distribution_incarnation();
    }

    /// Serve owner-thread work for a process with no interpreter task.
    ///
    /// Native lifecycle signals are consumed from the unified inbox in their
    /// ordinary drain order. System tasks therefore cannot overtake an older
    /// exit or be acknowledged before their work. Frame introspection uses its
    /// established frame-less fallback after the signal stream is settled.
    /// Queue limits are checked on both sides of the fold because a trapped
    /// signal can become a mailbox message.
    pub(crate) fn drain_taskless_process_work(&mut self, pid: &DreamPid) {
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return;
        }

        let may_service = !self.kernel.resident_has_pending_service(pid);

        self.drain_taskless_process_work_with_service(pid, may_service);
    }

    fn drain_taskless_process_work_with_service(
        &mut self,
        pid: &DreamPid,
        may_service_selected_tasks: bool,
    ) {
        if let Some(limit) =
            self.taskless_queue_limit_reached(pid, dreamvm_process::PendingWorkKind::PendingSignals)
        {
            self.terminate_pending_work_overflow_immediately(
                pid,
                dreamvm_process::PendingWorkKind::PendingSignals,
                limit,
            );
            return;
        };

        if may_service_selected_tasks {
            self.kernel.drain_selected_process_signals_with_ports(
                pid,
                Some(true),
                &mut self.io.port_table,
                &self.env.socket_delivery_registry,
            );
        } else {
            self.kernel.drain_selected_process_signals_with_ports(
                pid,
                Some(false),
                &mut self.io.port_table,
                &self.env.socket_delivery_registry,
            );
        }

        if self
            .kernel
            .with_resident(pid, |process| {
                !process.has_pending_signals() && process.resident_signal_fold_request().is_none()
            })
            .unwrap_or(false)
        {
            self.settle_parked_signal_count_units(pid);
        }

        if self
            .kernel
            .with_resident(
                pid,
                dreamvm_process::Process::has_pending_selected_system_tasks,
            )
            .unwrap_or(false)
        {
            if may_service_selected_tasks {
                self.nominate_selected_resident_service(pid, 0);
            }
            return;
        }
        if let Some(limit) = self
            .taskless_queue_limit_reached(pid, dreamvm_process::PendingWorkKind::PendingMessages)
        {
            self.terminate_pending_work_overflow_immediately(
                pid,
                dreamvm_process::PendingWorkKind::PendingMessages,
                limit,
            );
        }
    }

    fn taskless_queue_limit_reached(
        &self,
        pid: &DreamPid,
        kind: dreamvm_process::PendingWorkKind,
    ) -> Option<dreamvm_process::PendingWorkLimit> {
        let limit = self.kernel.effective_pending_work_limit(pid, kind)?;
        let pending = self.kernel.with_resident(pid, |process| match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => process.pending_message_len(),
            dreamvm_process::PendingWorkKind::PendingSignals => process.pending_signal_len(),
        })?;
        (pending as u64 >= limit.get()).then_some(limit)
    }

    /// Apply the production taskless pending-work observation for selected
    /// integration evidence without first folding resident arrival work.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_taskless_pending_limit_reached(
        &mut self,
        pid: &DreamPid,
        kind: dreamvm_process::PendingWorkKind,
    ) -> Option<dreamvm_process::PendingWorkLimit> {
        self.claim_test_resident_home();
        self.taskless_queue_limit_reached(pid, kind)
    }

    fn apply_routed_pid_signal(&mut self, routed: RoutedPidSignal) {
        match self.kernel.state().re_resolve_pid_route(routed.route()) {
            PidRouteRelation::Current => {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_current();
                self.route_classified_pid_signal(routed, false);
            }
            PidRouteRelation::Superseded { current } => {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_superseded();
                let (_, signal) = routed.into_parts();
                let restamped = RoutedPidSignal::new(current, signal)
                    .expect("a classified route advance retains the exact target");
                self.route_classified_pid_signal(restamped, false);
            }
            PidRouteRelation::NotLive => {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_not_live();
            }
            PidRouteRelation::StaleGeneration => {
                #[cfg(feature = "test-observability")]
                self.authority_observation
                    .record_routed_wake_stale_generation();
            }
            PidRouteRelation::StaleProducer => {
                #[cfg(feature = "test-observability")]
                self.authority_observation
                    .record_routed_wake_stale_producer();
            }
            PidRouteRelation::FutureEpoch => {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_future_epoch();
            }
            PidRouteRelation::CorruptTransition => {
                #[cfg(feature = "test-observability")]
                self.authority_observation
                    .record_routed_wake_corrupt_transition();
            }
            PidRouteRelation::UnexpectedMoving => {
                #[cfg(feature = "test-observability")]
                self.authority_observation
                    .record_routed_wake_unexpected_moving();
                self.io.routed_pid_inbox_rx.restore_front(routed);
            }
        }
    }

    /// Route or apply a record whose observation was just classified.
    fn route_classified_pid_signal(&mut self, routed: RoutedPidSignal, force_repost: bool) {
        if self.kernel.contains_resident(routed.target()) {
            if force_repost {
                let Some(home) = Self::resolved_route_home(routed.route()) else {
                    #[cfg(feature = "test-observability")]
                    self.authority_observation.record_routed_wake_unroutable();
                    return;
                };
                let result = self
                    .kernel
                    .state()
                    .repost_routed_pid_signal_recovering(home, routed);
                self.record_routed_wake_repost_result(result.is_ok());
                if let Err(routed) = result {
                    self.io.routed_pid_inbox_rx.restore_front(routed);
                }
            } else {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_applied();
                self.apply_local_routed_pid_signal(routed);
            }
            return;
        }

        let Some(local_home) = self.kernel.state().cross_sched_home() else {
            #[cfg(feature = "test-observability")]
            self.authority_observation.record_routed_wake_unroutable();
            return;
        };
        let Some(observed_home) = Self::resolved_route_home(routed.route()) else {
            #[cfg(feature = "test-observability")]
            self.authority_observation.record_routed_wake_unroutable();
            return;
        };
        if observed_home != local_home {
            let result = self
                .kernel
                .state()
                .repost_routed_pid_signal_recovering(observed_home, routed);
            self.record_routed_wake_repost_result(result.is_ok());
            if let Err(routed) = result {
                self.io.routed_pid_inbox_rx.restore_front(routed);
            }
        } else {
            self.io.routed_pid_inbox_rx.restore_front(routed);
        }
    }

    fn record_routed_wake_repost_result(&mut self, posted: bool) {
        #[cfg(feature = "test-observability")]
        if posted {
            self.authority_observation.record_routed_wake_repost();
        } else {
            self.authority_observation.record_routed_wake_unroutable();
        }
        #[cfg(not(feature = "test-observability"))]
        let _ = posted;
    }

    fn resolved_route_home(route: &ResolvedPidRoute) -> Option<usize> {
        match route.state() {
            ResolvedPidRouteState::PendingSpawn { home }
            | ResolvedPidRouteState::Active { home } => Some(home),
            ResolvedPidRouteState::Moving { .. } => None,
        }
    }

    fn apply_local_routed_pid_signal(&mut self, routed: RoutedPidSignal) {
        let (route, signal) = routed.into_parts();
        match signal {
            CrossSchedSignal::ReleaseSuspend { target, suspender } => {
                if self.local_pid_key(&target).is_none() {
                    return;
                }
                let _ = self.kernel.commit_routed_resident_action(
                    dreamvm_process::PreparedResidentPostleaseReconcile::release_suspend(
                        route, suspender,
                    ),
                );
            }
            CrossSchedSignal::AutoloadReady { target: _ } => {
                let _ = self.kernel.commit_routed_resident_action(
                    dreamvm_process::PreparedResidentPostleaseReconcile::autoload_ready(route),
                );
            }
            _ => {
                debug_assert!(false, "the exact delivery lane carried another record");
            }
        }
    }

    /// Apply one raw scheduler-control or compatibility record.
    ///
    /// Production staged delivery reaches the typed exact lane instead. The raw
    /// delivery arms remain compatibility consumers for explicitly injected
    /// records and external-completion wakes until the later control cutover.
    /// A record whose target has already exited is a silent no-op.
    pub(crate) fn apply_cross_sched_signal(&mut self, signal: CrossSchedSignal) {
        // The original arming wheel handles timer access. Every other control
        // follows the canonical current PID route and retains custody in Moving.
        if Self::is_forwardable_cross_sched(&signal) {
            match self
                .kernel
                .state()
                .pid_directory_handle()
                .resolve_route(signal.target())
            {
                Ok(route) => match route.state() {
                    ResolvedPidRouteState::Moving { .. } => {
                        self.io.sched_inbox_rx.restore_front(signal);
                        return;
                    }
                    ResolvedPidRouteState::PendingSpawn { home }
                    | ResolvedPidRouteState::Active { home } => {
                        if self
                            .kernel
                            .state()
                            .cross_sched_home()
                            .is_some_and(|local| local != home)
                        {
                            match self
                                .kernel
                                .state()
                                .route_control_to_home_recovering(home, signal)
                            {
                                Ok(()) => {
                                    #[cfg(feature = "test-observability")]
                                    self.authority_observation.record_stale_home_forward(false);
                                }
                                Err(signal) => self.io.sched_inbox_rx.restore_front(signal),
                            }
                            return;
                        }
                        if !self.kernel.contains_resident(signal.target()) {
                            self.io.sched_inbox_rx.restore_front(signal);
                            return;
                        }
                    }
                },
                Err(dreamvm_process::PidMigrationError::RoutesDisabled) => {
                    if signal
                        .target()
                        .local_parts(self.kernel.state().identity_domain())
                        .is_none()
                    {
                        return;
                    }
                    if !self.kernel.home_is_local(signal.target()) {
                        let Some(home) =
                            self.kernel.state().coordination_owner_home(signal.target())
                        else {
                            return;
                        };
                        match self
                            .kernel
                            .state()
                            .route_control_to_home_recovering(home, signal)
                        {
                            Ok(()) => {
                                #[cfg(feature = "test-observability")]
                                self.authority_observation.record_stale_home_forward(false);
                            }
                            Err(signal) => self.io.sched_inbox_rx.restore_front(signal),
                        }
                        return;
                    }
                }
                Err(
                    dreamvm_process::PidMigrationError::NotLive
                    | dreamvm_process::PidMigrationError::StaleGeneration
                    | dreamvm_process::PidMigrationError::ForeignPid,
                ) => return,
                Err(_) => {
                    self.io.sched_inbox_rx.restore_front(signal);
                    return;
                }
            }
        }

        let signal = match self.apply_selected_cross_sched_delivery(signal) {
            Ok(None) => return,
            Ok(Some(signal)) => signal,
            Err(signal) => {
                self.io.sched_inbox_rx.restore_front(signal);
                return;
            }
        };
        self.apply_local_cross_sched_signal(signal);
    }

    /// Publish one selected cross-scheduler delivery through its exact
    /// destination recipe. `Ok(Some(_))` returns a rootless scheduler control
    /// to the legacy control switch; `Err(_)` preserves the exact FIFO head for
    /// a later capacity retry.
    // Restore the original ingress owner on refusal without allocating.
    #[allow(clippy::result_large_err)]
    fn apply_selected_cross_sched_delivery(
        &mut self,
        signal: CrossSchedSignal,
    ) -> Result<Option<CrossSchedSignal>, CrossSchedSignal> {
        let settle_relationship = |outcome| match outcome {
            crate::process_kernel::SelectedInboundRelationshipPublication::Retry => false,
            crate::process_kernel::SelectedInboundRelationshipPublication::Settled { incident } => {
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                true
            }
        };
        match signal {
            CrossSchedSignal::SelectedPortDemonitorAck(ack) => {
                self.kernel.accept_port_demonitor_ack(ack);
                Ok(None)
            }
            CrossSchedSignal::SelectedTimerInfo {
                target,
                timer_ref,
                cancel,
                remaining,
            } => {
                let reference = timer_ref.clone();
                let plan = match PreparedTermBuildPlan::build(0, move |builder, roots| {
                    if !roots.is_empty() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let tag = builder.atom(Atom::known(if cancel {
                        "cancel_timer"
                    } else {
                        "read_timer"
                    }))?;
                    let reference = builder.reference(reference)?;
                    let result = match remaining {
                        Some(ms) => builder.unsigned_integer(ms)?,
                        None => builder.atom(Atom::known("false"))?,
                    };
                    let message = builder.tuple(&[tag, reference, result])?;
                    builder.select_result(message)
                }) {
                    Ok(plan) => plan,
                    Err(_) => {
                        return Err(CrossSchedSignal::SelectedTimerInfo {
                            target,
                            timer_ref,
                            cancel,
                            remaining,
                        });
                    }
                };
                match self.kernel.publish_selected_message_build_plan(&target, plan, true) {
                    Ok(_) => Ok(None),
                    Err(
                        crate::process_kernel::ResidentMailboxPublicationFailure::UnsupportedExecution
                        | crate::process_kernel::ResidentMailboxPublicationFailure::UnsupportedToken,
                    ) => Ok(None),
                    Err(_) => Err(CrossSchedSignal::SelectedTimerInfo {
                        target,
                        timer_ref,
                        cancel,
                        remaining,
                    }),
                }
            }
            CrossSchedSignal::Send { target, message } => {
                match self
                    .kernel
                    .publish_selected_message_envelope(&target, message.clone(), true)
                {
                    Ok(outcome) => {
                        if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                            tracing::error!(
                                target: "dreamvm_sched::cross_sched",
                                "cross-scheduler message publication contained a retirement panic"
                            );
                        }
                        Ok(None)
                    }
                    Err(
                        crate::process_kernel::ResidentMailboxPublicationFailure::UnsupportedExecution
                        | crate::process_kernel::ResidentMailboxPublicationFailure::UnsupportedToken,
                    ) => {
                        tracing::error!(
                            target: "dreamvm_sched::cross_sched",
                            "cross-scheduler message failed after source qualification"
                        );
                        Ok(None)
                    }
                    Err(_) => Err(CrossSchedSignal::Send { target, message }),
                }
            }
            CrossSchedSignal::Link { target, from } => {
                if settle_relationship(self.kernel.publish_selected_dist_link(&target, &from)) {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::Link { target, from })
                }
            }
            CrossSchedSignal::Unlink { target, from, id } => {
                if settle_relationship(self.kernel.publish_selected_dist_unlink(&target, &from, id))
                {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::Unlink { target, from, id })
                }
            }
            CrossSchedSignal::UnlinkAck { target, from, id } => {
                if settle_relationship(
                    self.kernel
                        .publish_selected_dist_unlink_ack(&target, &from, id),
                ) {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::UnlinkAck { target, from, id })
                }
            }
            CrossSchedSignal::Monitor {
                target,
                from,
                mref,
                registered_name,
            } => {
                let outcome = self.kernel.publish_selected_cross_sched_monitor(
                    &target,
                    &from,
                    &mref,
                    registered_name.clone(),
                );
                let settled = match outcome {
                    Ok(outcome) => settle_relationship(outcome),
                    Err(outcome) => settle_selected_nodedown_monitor_exit(outcome),
                };
                if settled {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::Monitor {
                        target,
                        from,
                        mref,
                        registered_name,
                    })
                }
            }
            CrossSchedSignal::Demonitor { target, mref } => {
                if settle_relationship(self.kernel.publish_selected_dist_demonitor(&target, &mref))
                {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::Demonitor { target, mref })
                }
            }
            CrossSchedSignal::MonitorDown {
                target,
                mref,
                object,
                reason,
            } => {
                let settled = settle_selected_nodedown_monitor_exit(
                    self.kernel.publish_selected_cross_sched_monitor_down(
                        &target,
                        &mref,
                        &object,
                        reason.clone(),
                    ),
                );
                if settled {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::MonitorDown {
                        target,
                        mref,
                        object,
                        reason,
                    })
                }
            }
            CrossSchedSignal::PortMonitorDown(down) => {
                let (target, mref, object, reason) = down.into_parts();
                let down = dreamvm_port::PortMonitorDown {
                    owner_exit_receipt: None,
                    observer: target,
                    mref,
                    object: match object {
                        dreamvm_resources::CrossSchedPortMonitorObject::Handle(port) => {
                            dreamvm_port::PortDownObject::Handle(port)
                        }
                        dreamvm_resources::CrossSchedPortMonitorObject::Name(name) => {
                            dreamvm_port::PortDownObject::Name(name)
                        }
                    },
                    reason,
                };
                if !self.drain_older_port_down_arrivals(&down.observer) {
                    return Err(restore_routed_port_monitor_down(down));
                }
                let prepared = dreamvm_port::prepare_selected_port_monitor_down_plan(
                    &down,
                    &self.kernel.state().local_node(),
                );
                let (plan, owned) = match prepared {
                    Ok(prepared) => prepared,
                    Err(_) => return Err(restore_routed_port_monitor_down(down)),
                };
                let publication = match self.kernel.publish_selected_port_monitor_down_plan(
                    &down.observer,
                    down.mref.clone(),
                    plan,
                    owned,
                ) {
                    Ok(publication) => publication,
                    Err(_) => return Err(restore_routed_port_monitor_down(down)),
                };
                if publication.is_some() {
                    let _ = self.kernel.with_resident_mut(&down.observer, |process| {
                        process.take_selected_port_monitor_origin(&down.mref)
                    });
                }
                if publication
                    .as_ref()
                    .is_some_and(|outcome| outcome.retirement_incident)
                {
                    tracing::error!(
                        target: "dreamvm_sched::port_delivery",
                        "routed port-monitor DOWN contained a destination retirement panic"
                    );
                }
                if let Err(incident) = down.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                Ok(None)
            }
            CrossSchedSignal::Exit {
                target,
                from,
                reason,
                link_exit,
                priority,
            } => match self.kernel.publish_selected_cross_sched_exit(
                &target,
                &from,
                reason.clone(),
                link_exit,
                priority,
            ) {
                crate::process_kernel::SelectedInboundExitPublication::Retry => {
                    Err(CrossSchedSignal::Exit {
                        target,
                        from,
                        reason,
                        link_exit,
                        priority,
                    })
                }
                crate::process_kernel::SelectedInboundExitPublication::Settled {
                    retirement_incident,
                    incident,
                }
                | crate::process_kernel::SelectedInboundExitPublication::Fatal {
                    retirement_incident,
                    incident,
                } => {
                    if let Some(incident) = incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::cross_sched",
                            "cross-scheduler exit publication contained a retirement panic"
                        );
                    }
                    Ok(None)
                }
            },
            CrossSchedSignal::GroupLeader {
                target,
                group_leader,
            } => {
                if settle_relationship(
                    self.kernel
                        .publish_selected_dist_group_leader(&target, &group_leader),
                ) {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::GroupLeader {
                        target,
                        group_leader,
                    })
                }
            }
            control => Ok(Some(control)),
        }
    }

    /// Whether a cross-scheduler signal targets a process and can be reposted.
    /// Timer access is routed by the arming scheduler's home, so its
    /// requester pid must not redirect it.
    pub(super) fn is_forwardable_cross_sched(signal: &CrossSchedSignal) -> bool {
        !matches!(
            signal,
            CrossSchedSignal::SelectedTimerAccess { .. }
                | CrossSchedSignal::SelectedTimerPause { .. }
        )
    }

    /// Validate an in-VM pid before using it as a scheduler-local resident
    /// identity.
    fn local_pid_key<'pid>(&self, pid: &'pid DreamPid) -> Option<&'pid DreamPid> {
        pid.local_parts(self.kernel.state().identity_domain())?;
        Some(pid)
    }

    /// Whether a reference belongs to this VM.
    fn is_local_ref(&self, ref_: &DreamRef) -> bool {
        ref_.local_parts(self.kernel.state().identity_domain())
            .is_some()
    }

    /// Derive a scheduler-local registry key for a VM-owned reference.
    fn local_ref_registry_key(&self, ref_: &DreamRef) -> Option<Vec<u32>> {
        ref_.local_parts(self.kernel.state().identity_domain())
            .map(<[u32]>::to_vec)
    }

    /// Whether a port belongs to this VM.
    fn is_local_port(&self, port: &DreamPort) -> bool {
        port.local_parts(self.kernel.state().identity_domain())
            .is_some()
    }

    /// Derive the scheduler-local key for a VM-owned apply runner.
    pub(super) fn apply_result_route_key(&self, pid: &DreamPid) -> Option<(u32, u32)> {
        pid.local_parts(self.kernel.state().identity_domain())
    }

    /// Apply a cross-scheduler signal whose target is owned by this Store.
    /// The forward-on-miss guard in
    /// [`Self::apply_cross_sched_signal`] has already re-routed any signal for a
    /// sibling-owned pid, so every arm here either delivers locally or no-ops
    /// on a genuinely dead pid.
    fn apply_local_cross_sched_signal(&mut self, signal: CrossSchedSignal) {
        match signal {
            CrossSchedSignal::SelectedSchedulerOnlineComplete { target, operation } => {
                #[cfg(feature = "beam")]
                if !self
                    .kernel
                    .settle_selected_scheduler_online_completion(&target, &operation)
                {
                    self.io.sched_inbox_rx.restore_front(
                        CrossSchedSignal::SelectedSchedulerOnlineComplete { target, operation },
                    );
                }
                #[cfg(not(feature = "beam"))]
                let _ = (target, operation);
            }
            CrossSchedSignal::SelectedReceiveTimeout { target, timer_ref } => {
                if !self
                    .kernel
                    .settle_selected_receive_timeout(&target, &timer_ref)
                {
                    self.io.sched_inbox_rx.restore_front(
                        CrossSchedSignal::SelectedReceiveTimeout { target, timer_ref },
                    );
                }
            }
            CrossSchedSignal::SelectedFiberWake { target, timer_ref } => {
                if !self.kernel.settle_selected_fiber_wake(&target, &timer_ref) {
                    self.io
                        .sched_inbox_rx
                        .restore_front(CrossSchedSignal::SelectedFiberWake { target, timer_ref });
                }
            }
            CrossSchedSignal::SelectedMailboxAwaitTimeout { target, timer_ref } => {
                if !self
                    .kernel
                    .settle_selected_mailbox_await_timeout(&target, &timer_ref)
                {
                    self.io.sched_inbox_rx.restore_front(
                        CrossSchedSignal::SelectedMailboxAwaitTimeout { target, timer_ref },
                    );
                }
            }
            CrossSchedSignal::SelectedTimerInfo { .. } => {
                unreachable!("selected timer info is consumed by the mailbox publication lane")
            }

            CrossSchedSignal::SelectedTimerPause {
                recipient,
                arming_home,
                timer_ref,
                ack,
            } => {
                assert_eq!(
                    self.kernel.state().cross_sched_home(),
                    Some(arming_home),
                    "a pause request is admitted only to its original wheel"
                );
                let timer = self
                    .kernel
                    .state_mut()
                    .timers_mut()
                    .take_selected_for_pause(&timer_ref, &recipient, dreamvm_timer::now_ms());
                ack.complete(timer);
            }

            CrossSchedSignal::SelectedTimerAccess {
                requester,
                arming_home,
                timer_ref,
                cancel,
                completion,
            } => {
                let remaining = if self.kernel.state().cross_sched_home() == Some(arming_home) {
                    let now = dreamvm_timer::now_ms();
                    if cancel {
                        self.kernel.state_mut().timers_mut().cancel(&timer_ref, now)
                    } else {
                        self.kernel.state().timers().read(&timer_ref, now)
                    }
                } else {
                    None
                };
                match completion {
                    dreamvm_resources::SelectedTimerAccessCompletion::Sync(ack) => {
                        ack.complete(remaining);
                    }
                    dreamvm_resources::SelectedTimerAccessCompletion::Async { info: true } => {
                        self.apply_cross_sched_signal(CrossSchedSignal::SelectedTimerInfo {
                            target: requester,
                            timer_ref,
                            cancel,
                            remaining,
                        });
                    }
                    dreamvm_resources::SelectedTimerAccessCompletion::Async { info: false } => {}
                }
            }

            // The async-unlink-id ack routed back to the initiator's home
            // scheduler (multi-scheduler K-A 5b). The initiator clears its own
            // link half iff the id matches its in-flight `links_unlinking` entry
            // (a stale id is discarded). Mirrors the interp `Signal::UnlinkAck`
            // drain, but delivered across schedulers as a signal so the wakeup
            // fires.
            CrossSchedSignal::Send { .. }
            | CrossSchedSignal::Link { .. }
            | CrossSchedSignal::Unlink { .. }
            | CrossSchedSignal::UnlinkAck { .. }
            | CrossSchedSignal::Monitor { .. }
            | CrossSchedSignal::Demonitor { .. }
            | CrossSchedSignal::MonitorDown { .. }
            | CrossSchedSignal::PortMonitorDown(..)
            | CrossSchedSignal::SelectedPortDemonitorAck(..)
            | CrossSchedSignal::Exit { .. }
            | CrossSchedSignal::GroupLeader { .. } => {
                unreachable!("selected deliveries settle before the control switch")
            }

            // The wakeup half of ADR-0022 decoupled delivery. Entries were staged
            // directly into `target`'s stable producer by the sender;
            // this hint says "ingest and schedule it." `ingest` folds the staged
            // messages/signals into the inbox in arrival order and runs the
            // io_reply intercept; then `target` is marked runnable. Idempotent and
            // order-free: a redundant or stale `Wake` just re-ingests an (empty)
            // producer, so it can never reorder the delivered stream. The
            // forward-on-miss guard above already re-routed a `Wake` whose target
            // belongs to another fixed owner, so here the target is resident (or a genuinely dead
            // pid, for which `ingest` is a no-op and the wakeup harmlessly finds
            // no process).
            CrossSchedSignal::AutoloadReady { target } => {
                let _ = self.kernel.publish_selected_autoload_ready(&target);
            }

            // A cross-process introspection request cannot be answered here:
            // the snapshot values
            // (call_stack / pdict / ip) live in the layer-7 `ProcessImpl`,
            // materialised only when the interpreter runs the target's slot.
            // Park it onto the target `Process`'s `pending_introspect` field and
            // wake the target; the interpreter drains it at its next slot,
            // snapshots its own state, and delivers the reply through the
            // request's reply cell. This is a *two-phase deferred signal*, the
            // one variant that parks-not-applies (mirroring how OTP queues the
            // process-info request signal for the target to self-serve).
            //
            // The local path parks the request directly. This arm carries the
            // same request across schedulers, and the reply returns through the
            // requester's reply slot.

            // For a cross-scheduler introspection reply, the target's
            // owning scheduler computed the snapshot/boolean and routed it back to
            // the requester's home (here). Fill the requester's per-`req_ref`
            // reply slot directly -- the EXACT mechanism the `{io_reply, Ref, _}`
            // intercept uses (`io_reply_waiters`), applied to introspection. No
            // mailbox push: the slot is the rendezvous for the requester's trap
            // future, which polls it on the next `resume_completed_traps` pass.
            // A reply whose requester has since exited (its slot is gone) is a
            // silent no-op -- the requester is no longer trapped on it. At N=1 this
            // arm is never reached (the reply rides the in-process poll-cell).
            CrossSchedSignal::IntrospectReply {
                target,
                req_ref,
                result,
            } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                if req_ref
                    .local_parts(self.kernel.state().identity_domain())
                    .is_none()
                {
                    return;
                }
                let slot = self
                    .kernel
                    .with_resident_mut(key, |proc| {
                        proc.rare_opt_mut()
                            .and_then(|r| r.introspect_reply_waiters.remove(&req_ref))
                    })
                    .flatten();
                if let Some(slot) = slot
                    && let Ok(mut guard) = slot.lock()
                {
                    *guard = Some(result);
                    // Wake the requester so `resume_completed_traps` polls its
                    // now-resolvable trap promptly (the requester is `TrapWaiting`).
                    let _ = self.kernel.publish_pending_trap(&target);
                }
            }

            // A cross-process `check_process_code` live-frame request
            // (`soft_purge` / `purge`). This has the same park-not-apply
            // shape as `IntrospectRequest` -- the per-process op is a frame scan
            // that needs the layer-7 `ProcessImpl`, served at the target's next
            // slot. The carried `module` becomes a `CheckProcessCode` introspect
            // item; the boolean verdict rides the same reply cell.

            // A suspender on another scheduler routed `suspend_process` for a
            // target owned here. The
            // per-suspender suspend count lives on our `Process` record, so we
            // apply it here under mutable owner access, matching the local
            // suspend BIF does against its own resident owner, then ack the boolean result
            // to the trapped requester via the shared `IntrospectReply` reply leg.
            //
            // `unless_suspending` is resolved here because its count is owner
            // state): ack `false` without incrementing when the requester already
            // suspends the target. A dead / raced-away target acks `badarg` (the
            // sync default's noproc; an async caller has already returned `true`
            // on its own scheduler, and its missing reply slot drops the ack
            // harmlessly).
            // A trace-flag write for a process this scheduler owns. Trace flags
            // live on the PCB, so only the owner may apply them; the calling
            // scheduler has already counted the match and recorded the tracee
            // in the VM-global session registry. Mirrors `apply_trace_to_pid`'s
            // resident path exactly, so a sibling-owned target ends up in the
            // same PCB state a self-owned one would.
            //
            // A target that exited between the caller's liveness check and this
            // drain is simply gone: the write is dropped, which is the same
            // outcome OTP reaches when its trace-change signal arrives after
            // the process is dead.
            CrossSchedSignal::SetTraceFlags {
                target,
                flags,
                tracer,
                how,
            } => {
                self.kernel.with_resident_mut(&target, |process| {
                    if how {
                        process.flags.trace_flags |= flags;
                        if flags != 0 {
                            process.flags.tracer = Some(tracer);
                        }
                    } else {
                        process.flags.trace_flags &= !flags;
                        if process.flags.trace_flags == 0 {
                            process.flags.tracer = None;
                        }
                    }
                });
            }
            // A suspender that held a suspend on `target` has exited on another
            // scheduler; its exit path routed this fire-and-forget release. Drop
            // the dead suspender's whole nested count on `target` under our `&mut`
            // with the same `release_suspend_of` operation as the local exit path,
            // resuming
            // `target` if its total thereby reaches zero. No ack (the suspender is
            // gone); idempotent (a target that no longer carries the suspender is a
            // no-op). This is OTP's suspend-monitor DOWN auto-resume for a target
            // on a sibling scheduler.
            CrossSchedSignal::ReleaseSuspend { target, suspender } => {
                if self.local_pid_key(&target).is_none() {
                    return;
                }

                {
                    let _ = self
                        .kernel
                        .commit_selected_release_suspend(&target, suspender);
                };
            }
        }
    }

    /// Drain the [`HostOp`] effect channel under scheduler ownership.
    ///
    /// Host drive tasks cannot hold mutable resident state. Each queued
    /// effect is therefore applied here at the slot boundary, before dequeue.
    /// The channel is non-blocking when no host work is pending.
    #[inline(never)]
    pub(super) fn drain_host_ops(&mut self) {
        {
            let mut external_taken = 0usize;
            'host_ops: loop {
                let mut progressed = false;
                if self.kernel.drive_selected_port_close_trace(
                    &mut self.io.port_table,
                    &self.env.socket_delivery_registry,
                ) {
                    if self.kernel.selected_host_op_cutoff_active() {
                        self.arm_selected_native_continuation_retry();
                        break;
                    }
                    progressed = true;
                }
                if let Some(op) = self.kernel.take_pending_host_relationship() {
                    self.apply_host_op(op);
                    if self.kernel.selected_host_op_cutoff_active() {
                        break;
                    }
                    progressed = true;
                }
                // A ready Device FIFO is one ordered cutoff. Consume its finite
                // installed prefix before any native or external HostOp can
                // activate a different cutoff. A refusal retains the exact
                // head, schedules its retry, and admits no later work.
                loop {
                    match self.drive_one_pending_selected_device_apply_result() {
                        Some(SelectedDeviceApplySettlement::Retry) => break 'host_ops,
                        Some(SelectedDeviceApplySettlement::Settled) => progressed = true,
                        None => break,
                    }
                }
                if self.io.pending_selected_native_apply_result_head.is_some() {
                    let _ = self.drive_one_pending_selected_native_apply_result();
                    if self.io.pending_selected_native_apply_result_head.is_some() {
                        self.arm_selected_native_continuation_retry();
                        break;
                    }
                    progressed = true;
                }
                if self.io.pending_selected_apply_mfa.is_some() {
                    if self.drive_pending_selected_apply_mfa() {
                        continue;
                    }
                    if self.io.pending_selected_apply_mfa.is_some() {
                        self.arm_selected_native_continuation_retry();
                    }
                    break;
                }
                if self.io.pending_selected_native_apply_fun.is_some() {
                    if self.drive_pending_selected_native_apply_fun() {
                        continue;
                    }
                    if self.io.pending_selected_native_apply_fun.is_some() {
                        self.arm_selected_native_continuation_retry();
                    }
                    break;
                }
                if self.kernel.selected_off_vm_eval_pending() {
                    if let Some(request) = self.kernel.drive_selected_off_vm_eval() {
                        self.admit_selected_off_vm_eval(request);
                    }
                    progressed = true;
                }
                if self.kernel.drive_selected_off_vm_send() {
                    progressed = true;
                }
                match self.kernel.drive_selected_off_vm_call() {
                    crate::process_kernel::SelectedOffVmCallDrive::PhaseAdvanced => continue,
                    crate::process_kernel::SelectedOffVmCallDrive::Attempted => progressed = true,
                    crate::process_kernel::SelectedOffVmCallDrive::Idle => {}
                }
                if self.kernel.selected_host_op_cutoff_active() {
                    break;
                }
                if let Some(op) = self.kernel.take_one_trusted_host_op() {
                    self.apply_host_op(op);
                    progressed = true;
                }
                if self.io.pending_selected_apply_mfa.is_some() {
                    continue;
                }
                if self.io.pending_selected_native_apply_fun.is_some() {
                    continue;
                }
                if self.kernel.selected_host_op_cutoff_active() {
                    if self.kernel.selected_off_vm_operation_pending() {
                        continue;
                    }
                    break;
                }
                if external_taken < crate::process_kernel::EXTERNAL_INGRESS_BOUND
                    && let Some(op) = self.kernel.take_one_bounded_host_op()
                {
                    self.apply_host_op(op);
                    external_taken += 1;
                    if external_taken == crate::process_kernel::EXTERNAL_INGRESS_BOUND {
                        // A bounded pass may leave an accepted channel suffix.
                        self.io.doorbell.ring();
                    }
                    progressed = true;
                }
                if self.io.pending_selected_apply_mfa.is_some() {
                    continue;
                }
                if self.io.pending_selected_native_apply_fun.is_some() {
                    continue;
                }
                if !progressed || (self.kernel.selected_host_op_cutoff_active()
                    && !self.kernel.selected_off_vm_operation_pending()) {
                    break;
                }
            }
        }
    }

    /// Fold queued signals into the mailbox of a native process that has no
    /// interpreter loop of its own. Rust hosts and fibers share this path.
    fn drain_native_process_signals(&mut self, pid: &DreamPid) {
        self.kernel.drain_selected_process_signals_with_ports(
            pid,
            None,
            &mut self.io.port_table,
            &self.env.socket_delivery_registry,
        );

        if self.kernel.resident_has_pending_relationship_trace(pid)
            || self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_deferred_message_builders)
                .unwrap_or(false)
        {
            // One native drain advances one bounded builder slice. Publish a
            // fresh owner-thread turn instead of looping through an unbounded
            // charlist in this one.
            let _ = self
                .kernel
                .nominate_pending_resident_service(pid, 0, dreamvm_timer::now_ms());
        }
    }

    /// Drive native-host mailboxes and the nonresident file-device service.
    ///
    /// A call to a native host first enters its process mailbox. Driving the
    /// host forwards that message to its asynchronous handler, whose resulting
    /// [`HostOp`] is applied by [`Self::drain_host_ops`]. This runs alongside the
    /// host-op drain in the slot prologue and is a no-op when no native driver
    /// is installed.
    #[inline]
    pub(super) fn drive_rust_hosts(&mut self) {
        if self.kernel.native_drivers_are_empty() {
            return;
        }
        self.drive_rust_hosts_slow();
    }

    #[inline(never)]
    fn drive_rust_hosts_slow(&mut self) {
        let pending_work_defaults = self.kernel.state().cached_pending_work_defaults();
        let queue_checks_armed =
            !pending_work_defaults.is_empty() || self.kernel.has_pending_work_limited_residents();

        // A native host has no interpreter slot where the ordinary queue-cap
        // checks can run. Enforce the same owner-termination policy around its
        // signal fold and mailbox drive, using the process-owned pending counts
        // so work already handed to an async/thread/service bridge remains
        // visible. No individual message or signal is dropped.
        let signal_candidates = if pending_work_defaults.pending_signals().is_some() {
            self.kernel.rust_host_pids()
        } else if queue_checks_armed {
            self.kernel.pending_work_limited_rust_host_pids()
        } else {
            Vec::new()
        };
        let overloaded: Vec<_> = signal_candidates
            .into_iter()
            .filter_map(|pid| {
                let defaults = self.kernel.state().cached_pending_work_defaults();
                self.kernel
                    .with_resident(&pid, |process| {
                        let limit = defaults
                            .tightened_with(process.pending_work_limits())
                            .pending_signals()?;
                        (process.pending_signal_len() as u64 >= limit.get()).then_some(limit)
                    })
                    .flatten()
                    .map(|limit| (pid, limit))
            })
            .collect();
        for (pid, limit) in overloaded {
            self.terminate_pending_work_overflow_immediately(
                &pid,
                dreamvm_process::PendingWorkKind::PendingSignals,
                limit,
            );
        }

        if self.kernel.native_drivers_are_empty() {
            return;
        }
        let message_candidates = if pending_work_defaults.pending_messages().is_some() {
            self.kernel.rust_host_pids()
        } else if queue_checks_armed {
            self.kernel.pending_work_limited_rust_host_pids()
        } else {
            Vec::new()
        };
        let overloaded: Vec<_> = message_candidates
            .into_iter()
            .filter_map(|pid| {
                let defaults = self.kernel.state().cached_pending_work_defaults();
                self.kernel
                    .with_resident(&pid, |process| {
                        let limit = defaults
                            .tightened_with(process.pending_work_limits())
                            .pending_messages()?;
                        (process.pending_message_len() as u64 >= limit.get()).then_some(limit)
                    })
                    .flatten()
                    .map(|limit| (pid, limit))
            })
            .collect();
        for (pid, limit) in overloaded {
            self.terminate_pending_work_overflow_immediately(
                &pid,
                dreamvm_process::PendingWorkKind::PendingMessages,
                limit,
            );
        }

        if self.kernel.native_drivers_are_empty() {
            return;
        }
        self.kernel
            .advance_selected_rust_host_operations(Some(&mut self.io.port_table));
    }

    /// Drive device mailboxes after their staged arrivals have been folded.
    #[inline(never)]
    pub(super) fn drive_file_devices(&mut self) {
        let ledger = &mut self.drive_ledger;
        let _service_progressed =
            self.kernel
                .drive_file_device_service_with(|kind, messages, elapsed| {
                    ledger.record_driver(kind, messages, elapsed);
                });
    }

    /// Service nominated native work for the diagnostic drive-pass bench.
    ///
    /// This hidden helper runs the scheduler's retained host operations and
    /// existing resident service queue, excluding the rest of [`Self::run_one`].
    /// Idle hosts without a nomination are not polled.
    #[doc(hidden)]
    pub fn drive_rust_hosts_for_bench(&mut self) {
        self.drive_rust_hosts();
        self.drain_pending_resident_services();
        self.drive_file_devices();
    }

    fn finish_claimed_owner_child_close(
        &mut self,
        pid: &dreamvm_term::Pid,
        generation: dreamvm_process::DirectoryGeneration,
        close: crate::spawn_child::OwnerChildClose,
    ) {
        let (reason, ticket) = close.into_parts();
        let reason = match reason {
            crate::spawn_child::ChildCloseReason::Source(source) => {
                self.kernel.accept_selected_native_exit_source(
                    pid.clone(),
                    generation,
                    source,
                    Some((None, ticket)),
                );
                self.reap_pending_fiber_bootstrap(pid);
                return;
            }
            reason => reason,
        };
        let terminal = self
            .kernel
            .select_claimed_startup_close_request(pid, generation, reason, &ticket)
            .expect("an exact claimed child close retains terminal authority");
        match terminal {
            crate::process_kernel::ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_process_immediately(selected, 0);
            }
            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                let _ = self.finish_prepared_selected_process_immediately(prepared);
            }
            crate::process_kernel::ResidentTerminalStart::Deferred
            | crate::process_kernel::ResidentTerminalStart::Missing => {}
        }
        self.reap_pending_fiber_bootstrap(pid);
    }

    /// Run queued child factories and cleanup requests under `&mut Scheduler`.
    ///
    /// Rust hosts cannot borrow the scheduler, so they enqueue a
    /// [`crate::SpawnChildRequest`] and wait off-thread. The default drain takes
    /// the complete queued batch before invoking a factory. The selected drain
    /// releases the receiver borrow after each dequeue and consumes a FIFO
    /// prefix until a source installs the HostOp cutoff.
    ///
    /// Spawn requests run in queue order and return an armed child lease. A
    /// factory panic becomes [`crate::ChildFactoryPanic`] for the waiting host;
    /// it does not unwind through the scheduler thread. Reap requests cancel a
    /// pending fiber bootstrap before terminating the unclaimed child.
    #[inline(never)]
    pub(super) fn drain_spawn_child_requests(&mut self) {
        let cleanup = std::cell::OnceCell::new();
        loop {
            // A selected source close may install the bounded off-VM build
            // cutoff. Consume the FIFO prefix request by request until the
            // channel is empty or a source installs that cutoff. In the
            // latter case every suffix remains in channel order for the
            // bounded continuation retry.
            let Some(req) = (!self.kernel.selected_host_op_cutoff_active())
                .then(|| self.kernel.take_one_spawn_child_request())
                .flatten()
            else {
                break;
            };
            let cleanup = cleanup.get_or_init(|| self.kernel.spawn_child_sender());
            match req.into_kind() {
                crate::spawn_child::SpawnChildRequestKind::BeamBirthRelease {
                    pid,
                    generation,
                    drive_gate,
                    acknowledgement,
                } => {
                    let mut acknowledgement = Some(acknowledgement);
                    self.kernel.release_selected_beam_birth(
                        &pid,
                        generation,
                        &drive_gate,
                        &mut acknowledgement,
                    );
                    // Stale/missing target sources retire here, outside a lease.
                    drop(acknowledgement);
                }
                crate::spawn_child::SpawnChildRequestKind::BeamBirth(request) => {
                    let crate::spawn_child::BeamBirthRequest { source, reply } = *request;
                    if reply.is_closed() {
                        // No target process exists yet. The detached source
                        // cohort is withdrawn without a resident lease.
                        drop(source);
                        continue;
                    }
                    let result = self
                        .kernel
                        .admit_selected_beam_birth(source, cleanup.clone());
                    // An abandoned accepted receipt closes that exact gated
                    // child through the existing startup cleanup lane.
                    let _ = reply.send(result);
                }
                crate::spawn_child::SpawnChildRequestKind::Admit(admit) => {
                    let crate::spawn_child::AdmitChildRequest {
                        opts,
                        builder,
                        runtime_receiver,
                        ready_link,
                        ready_link_witness,
                        requester,
                        reply,
                    } = *admit;
                    let Ok(reply) = reply.try_accept() else {
                        continue;
                    };
                    let ready_link = match crate::spawn_child::resolve_child_request_link(
                        &self.kernel,
                        requester.as_deref(),
                        ready_link,
                        ready_link_witness,
                    ) {
                        Ok(ready_link) => ready_link,
                        Err(error) => {
                            let _ = reply.send(Err(Box::new(error)));
                            continue;
                        }
                    };
                    let mut admission = match crate::ChildAdmission::new(
                        self,
                        opts,
                        ready_link,
                        requester.as_deref(),
                    ) {
                        Ok(admission) => admission,
                        Err(error) => {
                            let _ = reply.send(Err(Box::new(error)));
                            continue;
                        }
                    };
                    let built = {
                        let _caught = dreamvm_resources::CaughtDispatch::new();
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            builder(&mut admission, runtime_receiver)
                        }))
                    };
                    let result = match built {
                        Ok(Ok(seat)) => admission.accept(seat, cleanup.clone()),
                        Ok(Err(error)) => {
                            admission.abort();
                            drop(admission);
                            Err(error)
                        }
                        Err(payload) => {
                            admission.abort();
                            drop(admission);
                            let raw = payload
                                .downcast_ref::<&str>()
                                .copied()
                                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                                .unwrap_or("non-string panic payload");
                            let message = dreamvm_resources::truncate_panic_message(raw).to_owned();
                            Err(Box::new(crate::ChildFactoryPanic::new(message))
                                as crate::ChildSpawnError)
                        }
                    };
                    if let Err(result) = reply.send(result)
                        && let Ok(receipt) = *result
                    {
                        let (pid, generation, close) = receipt.disarm_for_immediate_close();
                        let current = self
                            .kernel
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation);

                        if current {
                            self.finish_claimed_owner_child_close(&pid, generation, close);
                        } else {
                            close.complete();
                        }
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::Close {
                    retired_release,
                    pid,
                    generation,
                    kind,
                    reason,
                    ticket,
                } => {
                    let _retired_release = retired_release;
                    let terminal = match reason {
                        crate::spawn_child::ChildCloseReason::Kill => {
                            self.kernel.select_owned_startup_close_request(
                                &pid,
                                generation,
                                kind,
                                dreamvm_process::SelectedStartupCloseReason::from_owned(
                                    OwnedTerm::portable_atom(Atom::known("killed")),
                                ),
                                &ticket,
                            )
                        }
                        crate::spawn_child::ChildCloseReason::Owned(reason) => {
                            self.kernel.select_owned_startup_close_request(
                                &pid, generation, kind, reason, &ticket,
                            )
                        }
                        crate::spawn_child::ChildCloseReason::Source(source) => {
                            self.kernel.accept_selected_native_exit_source(
                                pid,
                                generation,
                                source,
                                Some((Some(kind), Arc::clone(&ticket))),
                            );
                            continue;
                        }
                    }
                    .expect("a matching startup close retains its exact terminal authority");
                    match terminal {
                        crate::process_kernel::ResidentTerminalStart::Ready(selected) => {
                            self.finish_selected_process_immediately(selected, 0);
                        }
                        crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                            let _ = self.finish_prepared_selected_process_immediately(prepared);
                        }
                        crate::process_kernel::ResidentTerminalStart::Deferred
                        | crate::process_kernel::ResidentTerminalStart::Missing => {}
                    }
                    self.reap_pending_fiber_bootstrap(&pid);
                }
                crate::spawn_child::SpawnChildRequestKind::Activate {
                    pid,
                    generation,
                    kind,
                    drive_gate,
                    runtime_slot,
                    reply,
                } => {
                    let mut owner_close = if reply.is_closed() {
                        runtime_slot
                            .claim_close_for_owner(crate::spawn_child::ChildCloseReason::Kill)
                    } else {
                        let result = match runtime_slot.run_while_armed(|| {
                            crate::spawn_child::activate_child(
                                self,
                                &pid,
                                generation,
                                kind,
                                &drive_gate,
                            )
                        }) {
                            Some(Ok(())) => Ok(crate::spawn_child::ChildActivationClaim::new(
                                pid.clone(),
                                generation,
                                kind,
                                drive_gate,
                                runtime_slot.clone(),
                            )),
                            Some(Err(_)) => Err(crate::ChildReadyError::ActivationFailed),
                            None => Err(crate::ChildReadyError::StartupTerminated),
                        };
                        let mut close = result
                            .is_err()
                            .then(|| {
                                runtime_slot.claim_close_for_owner(
                                    crate::spawn_child::ChildCloseReason::Kill,
                                )
                            })
                            .flatten();
                        match reply.send(result) {
                            Ok(()) => {}
                            Err(Ok(mut claim)) => {
                                close = claim.disarm_for_immediate_close().or(close);
                            }
                            Err(Err(_)) => {}
                        }
                        close
                    };
                    if let Some(close) = owner_close.take() {
                        let current = self
                            .kernel
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation);

                        if current {
                            self.finish_claimed_owner_child_close(&pid, generation, close);
                        } else {
                            close.complete();
                        }
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::ReleaseDrive {
                    pid,
                    generation,
                    kind,
                    drive_gate,
                } => {
                    if drive_gate.is_released() {
                        let _ = crate::spawn_child::release_child_drive(
                            self,
                            &pid,
                            generation,
                            kind,
                            &drive_gate,
                        );
                    } else if crate::spawn_child::child_drive_gate_matches(
                        self,
                        &pid,
                        generation,
                        kind,
                        &drive_gate,
                    ) {
                        let _ = cleanup.send(crate::SpawnChildRequest::release_drive(
                            pid, generation, kind, drive_gate,
                        ));
                    }
                }
                release @ crate::spawn_child::SpawnChildRequestKind::ReleaseStartupWait {
                    ..
                } => {
                    let _ = crate::spawn_child::serve_child_startup_release(
                        self,
                        crate::SpawnChildRequest::from_kind(release),
                    );
                }
                crate::spawn_child::SpawnChildRequestKind::FinishReady {
                    pid,
                    generation,
                    link_to,
                    runtime_slot,
                    reply,
                } => {
                    let current = self
                        .kernel
                        .state()
                        .pid_directory_handle()
                        .directory_generation(&pid)
                        == Some(generation);
                    if reply.is_closed() {
                        if let Some(close) = runtime_slot
                            .claim_close_for_owner(crate::spawn_child::ChildCloseReason::Kill)
                        {
                            if current {
                                self.finish_claimed_owner_child_close(&pid, generation, close);
                            } else {
                                close.complete();
                            }
                        }
                        continue;
                    }
                    let mut terminal = crate::spawn_child::finish_child_ready(
                        self,
                        pid.clone(),
                        generation,
                        link_to,
                        runtime_slot,
                    );
                    if let Some(close) = terminal.take_failure_close() {
                        let current = self
                            .kernel
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation);

                        if current {
                            self.finish_claimed_owner_child_close(&pid, generation, close);
                        } else {
                            close.complete();
                        }
                    }
                    if let Some(close) = terminal.acknowledge(reply) {
                        let current = self
                            .kernel
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation);

                        if current {
                            self.finish_claimed_owner_child_close(&pid, generation, close);
                        } else {
                            close.complete();
                        }
                    }
                }
            }
        }
    }

    /// Answer queued substrate queries under scheduler-owned state.
    ///
    /// Host tasks cannot read ProcessState or the resident Store directly. They enqueue a
    /// [`SubstrateQuery`] with a reply channel, and this drain applies it on the
    /// scheduler thread after [`Self::drain_host_ops`]. That order makes an
    /// earlier host effect visible to a later query when both resolve to this
    /// worker. Cross-worker ordering requires the scheduler-set quiescence
    /// fence.
    ///
    /// Pid-scoped queries use the same fixed-home resolver as process signals.
    /// A query routed to another owner leaves this scheduler's batch. Node-wide
    /// query variants perform their own sibling fan-out and merge. A dropped
    /// reply receiver is benign because the caller no longer needs the answer.
    #[inline(never)]
    pub(super) fn drain_substrate_queries(&mut self) {
        for mut query in self.kernel.take_queries() {
            if let Some(pid) = query.process_target().filter(|pid| {
                pid.local_parts(self.kernel.state().identity_domain())
                    .is_some()
            }) && !self.kernel.home_is_local(pid)
            {
                let Some(home) = self.kernel.state().coordination_owner_home(pid) else {
                    // A live Moving precursor has no production coordination
                    // owner. Drop the query fail-closed rather than applying it
                    // against this sibling's absent resident.
                    continue;
                };
                let Some(local_query) = self.kernel.route_substrate_query(home, query) else {
                    continue;
                };
                query = local_query;
            }
            self.apply_substrate_query(query);
        }
    }

    fn apply_substrate_query(&mut self, query: SubstrateQuery) {
        match query {
            SubstrateQuery::ProcessInfoProbe(request) => {
                self.kernel.complete_process_info_probe(request, &self.env.bifs.process_bif_table, Some(&self.io.port_table));
            }
            SubstrateQuery::BindDistSpawnConnection {
                requester,
                request_ref,
                epoch,
                reply,
            } => {
                let binding = self.kernel.bind_selected_dist_spawn_connection_epoch(
                    &requester,
                    &request_ref,
                    &epoch,
                );
                let _ = reply.send(binding);
            }
            SubstrateQuery::RustlerNifSend {
                caller,
                target,
                msg,
                reply,
            } => {
                self.kernel
                    .admit_rustler_nif_send(caller, target, msg, reply);
            }
            SubstrateQuery::IsProcessAlive { pid, reply } => {
                let alive = pid
                    .local_parts(self.kernel.services.identity_domain())
                    .is_none()
                    || self
                        .kernel
                        .with_resident_ops(|residents| residents.is_alive(&pid));
                // A dropped receiver means the host stopped waiting; ignore.
                let _ = reply.send(alive);
            }
            SubstrateQuery::CanonicalLocalPid { pid, reply } => {
                let canonical = self.kernel.services.canonical_local_pid(&pid);
                let _ = reply.send(canonical);
            }
            SubstrateQuery::Whereis { name, reply } => {
                let resolved = match self
                    .kernel
                    .services
                    .whereis_name(&AtomIndex::pack(name, 0, 0))
                {
                    Some(dreamvm_process::RegName::Pid(p)) => Some(p),
                    _ => None,
                };
                let _ = reply.send(resolved);
            }
            SubstrateQuery::BreakInfo {
                kind: BreakInfoKind::ProcInfo,
                reply,
            } => {
                if let Some(SubstrateQuery::BreakInfo { kind, reply }) = self
                    .kernel
                    .fanout_process_list_query(SubstrateQuery::BreakInfo {
                        kind: BreakInfoKind::ProcInfo,
                        reply,
                    })
                {
                    let _ = reply.send(self.render_break_info(kind));
                }
            }
            SubstrateQuery::BreakInfo {
                kind: BreakInfoKind::SystemInfo,
                reply,
            } => {
                let shared = self.break_system_info_shared();
                if let Some((reply, shared)) = self.kernel.fanout_system_info_query(reply, shared) {
                    let _ = reply.send(shared.render(self.break_system_info_process_stats()));
                }
            }
            SubstrateQuery::BreakInfo {
                kind: BreakInfoKind::DbTables,
                reply,
            } => {
                // ETS lives in the Environment shared by every scheduler. Take
                // one snapshot, then use the fan-out as an all-scheduler
                // availability barrier so shutdown cannot produce a plausible
                // partial node view.
                let entries = self.render_break_db_table_entries();
                if let Some((kind, reply)) =
                    self.kernel
                        .fanout_break_info_query(BreakInfoKind::DbTables, reply, entries)
                {
                    let _ = reply.send(self.render_break_info(kind));
                }
            }
            SubstrateQuery::BreakInfo {
                kind: BreakInfoKind::PortInfo,
                reply,
            } => {
                // Port tables are scheduler-owned. Every scheduler contributes
                // its records, and the aggregate restores OTP's ascending
                // node-wide port-table order.
                if let Some((kind, reply)) =
                    self.kernel
                        .fanout_break_info_query(BreakInfoKind::PortInfo, reply, Vec::new())
                {
                    let _ = reply.send(self.render_break_info(kind));
                }
            }
            SubstrateQuery::BreakInfo { kind, reply } => {
                // The centrally owned break-menu state dumps (`l`/`d`): the
                // SIGINT handler cannot reach the live tables, so it round-
                // trips here and we render under `&self` on the scheduler
                // thread. See `break_info.rs`. A dropped reply (handler timed
                // out / shell exited) is a benign no-op.
                let _ = reply.send(self.render_break_info(kind));
            }
            SubstrateQuery::ProcessKillerList { reply } => {
                // `k` sub-loop: hand the break handler the whole process
                // listing (newest-first, each entry carrying its resolved pid
                // + pre-rendered info block) so it can drive the interactive
                // `(k)ill (n)ext (r)eturn:` navigation over the tty. See
                // `break_info.rs`.
                if let Some(SubstrateQuery::ProcessKillerList { reply }) = self
                    .kernel
                    .fanout_process_list_query(SubstrateQuery::ProcessKillerList { reply })
                {
                    let mut entries = self.render_break_process_entries();
                    entries.sort_by_key(|e| std::cmp::Reverse(e.pid.id()));
                    let _ = reply.send(entries);
                }
            }
            SubstrateQuery::ProcessListPart { aggregation } => {
                aggregation.contribute(self.render_break_process_entries());
            }

            SubstrateQuery::SchedulerBindChange {
                domain,
                home,
                generation,
                core,
                reply,
            } => {
                let _ = reply.send(
                    self.kernel
                        .service_selected_scheduler_binding(domain, home, generation, core),
                );
            }

            SubstrateQuery::ProcessHeapAllocatedBytes {
                domain,
                home,
                reply,
            } => {
                let _ = reply.send(
                    self.kernel
                        .service_process_heap_allocated_bytes(&domain, home),
                );
            }
            SubstrateQuery::ProcessSnapshots {
                domain,
                home,
                reply,
            } => {
                let _ = reply.send(self.kernel.service_process_snapshots(&domain, home));
            }
            SubstrateQuery::AllocatorObservation {
                domain,
                home,
                delivery,
                reply,
            } => {
                let _ = reply.send(
                    self.kernel
                        .service_selected_allocator_observation(domain, home, *delivery),
                );
            }
            SubstrateQuery::SystemInfoPart { aggregation } => {
                aggregation.contribute(self.break_system_info_process_stats());
            }
            SubstrateQuery::BreakInfoPart { kind, aggregation } => match kind {
                BreakInfoKind::DbTables => aggregation.contribute(Vec::new()),
                BreakInfoKind::PortInfo => {
                    aggregation.contribute(self.render_break_port_entries());
                }
                _ => unreachable!("break-info parts are only ETS or ports"),
            },
            SubstrateQuery::KillProcess { pid, reply } => {
                // `k` sub-loop kill action: deliver an untrappable `kill`
                // exit signal to the selected process (OTP `break.c` sends
                // `am_kill` from init). Reply whether the target was alive.
                let _ = reply.send(self.kill_process_from_break(&pid));
            }
            // Typed introspection reads for off-VM callers.
            //
            // An off-VM caller cannot read scheduler-owned ProcessState
            // in place, so it round-trips here; we answer under `&mut self`
            // on the scheduler thread. Each mirrors the on-scheduler `Env`
            // read of the same name (`dreamvm_bif_traits::Env`), reading the
            // same state and node-substrate sources as their on-scheduler counterparts.
            SubstrateQuery::Registered { reply } => {
                let _ = reply.send(self.kernel.services.registered_atoms());
            }
            SubstrateQuery::Nodes { reply } => {
                // The same connected-node snapshot `erlang:nodes/0` and the
                // Env `nodes()` read use; an unparseable name is dropped.
                let names = dreamvm_bif_erlang::lifecycle::connected_node_names()
                    .iter()
                    .filter_map(|n| erly_symbols::NodeName::parse(n).ok())
                    .collect();
                let _ = reply.send(names);
            }
            SubstrateQuery::ProcessSummary { pid, reply } => {
                let summary = self
                    .kernel
                    .with_resident_ops(|residents| residents.process_summary(&pid));
                let _ = reply.send(summary);
            }
            SubstrateQuery::LargestProcessMemory { reply } => {
                self.kernel.fanout_largest_process_memory_query(
                    SubstrateQuery::LargestProcessMemory { reply },
                );
            }
            SubstrateQuery::LargestProcessMemoryPart { aggregation } => {
                aggregation.contribute(self.kernel.largest_local_process_memory());
            }
            SubstrateQuery::Memory { reply } => {
                self.kernel
                    .fanout_memory_query(SubstrateQuery::Memory { reply });
            }
            SubstrateQuery::MemoryPart { aggregation } => {
                aggregation.contribute(self.kernel.resident_memory_stats());
            }
        }
    }

    /// Close on the original Port home after admitting its complete link cohort.
    /// Refusal returns the original operation; acceptance returns its executed
    /// terminal and contained incident without authorizing effect replay.
    #[allow(
        dead_code,
        clippy::result_large_err,
        reason = "original Home dispatch joins next and refusal retains the same operation source"
    )]
    fn settle_original_home_port_exit(
        &mut self,
        call: dreamvm_port::ResidentPortCall,
        broken_link: Option<&DreamPid>,
        driver: bool,
    ) -> Result<SelectedPortHomeExitSettlement, dreamvm_port::ResidentPortCall> {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeResult, SelectedPortHomeTerminal,
        };
        use dreamvm_port::{ResidentPortCall, ResidentPortCallError, ResidentPortSettlementPlan};

        let (port, reason, is_close) = match call {
            ResidentPortCall::Close { port } => {
                (port, OwnedTerm::portable_atom(Atom::known("normal")), true)
            }
            ResidentPortCall::Exit { port, reason } => (port, reason, false),
            other => return Err(other),
        };
        let restore = |reason| {
            if is_close {
                ResidentPortCall::Close { port: port.clone() }
            } else {
                ResidentPortCall::Exit {
                    port: port.clone(),
                    reason,
                }
            }
        };
        let terminal = || {
            SelectedPortHomeResult::Call(Ok(SelectedPortHomeTerminal::try_new(
                ResidentPortSettlementPlan::Bool(true),
            )
            .unwrap_or_else(|_| unreachable!("an executed close has no deferred effect"))))
        };
        let mut prepared = match dreamvm_port::prepare_port_exit_owned(
            port.clone(),
            reason,
            &mut self.io.port_table,
        ) {
            Ok(dreamvm_port::SelectedPortExitPreparation::Live(prepared)) => prepared,
            Ok(dreamvm_port::SelectedPortExitPreparation::Missing(reason)) => {
                let incident =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reason))).err();
                let result = if is_close {
                    SelectedPortHomeResult::Call(Err(ResidentPortCallError::Badarg))
                } else {
                    terminal()
                };
                return Ok((result, incident, None));
            }
            Err(rejected) => {
                let (error, reason) = rejected.into_parts();
                if error == dreamvm_port::PortIdentityError::Storage {
                    return Err(restore(reason));
                }
                let incident =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reason))).err();
                return Ok((
                    SelectedPortHomeResult::Call(Err(ResidentPortCallError::Badarg)),
                    incident,
                    None,
                ));
            }
        };
        if let Some(subject) = broken_link {
            prepared.prepare_broken_link(subject);
        }
        let deliveries = match crate::process_kernel::prepare_selected_port_link_cohort(
            self.kernel.state(),
            &prepared,
            &self.runtime_helper_pid,
        ) {
            Ok(deliveries) => deliveries,
            Err(()) => return Err(restore(prepared.withdraw_original_reason())),
        };
        let mut deliveries = Some(deliveries);
        let mut sessions = self
            .env
            .vm_registries
            .trace_write();
        let mut trace =
            {
                let (table, reason) = prepared.trace_source();
                let domain = table.identity_domain().clone();
                let identity =
                    dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(&port, &domain)
                        .expect("the original Home close has qualified its Port");
                if driver || sessions.has_selected_port_trace(&identity, &domain) {
                    match self.kernel.prepare_port_close_trace(
                        table,
                        &mut sessions,
                        &port,
                        reason,
                        self.id.0,
                    ) {
                        Ok(trace) => Some(trace),
                        outcome => {
                            let Err(source) = outcome else {
                                unreachable!("the successful original trace header was retained");
                            };
                            let call = restore(prepared.withdraw_original_reason());
                            drop(sessions);
                            if let Some(source) = source
                                && let Err(incident) = source.retire()
                            {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            if let Some(deliveries) = deliveries.take() {
                                for delivery in deliveries {
                                    if let Err(incident) = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| drop(delivery)),
                                    ) {
                                        crate::host_attachment::retire_panic_contained(incident);
                                    }
                                }
                            }
                            return Err(call);
                        }
                    }
                } else {
                    None
                }
            };
        let domain = prepared.trace_source().0.identity_domain().clone();
        let down_checkpoint = prepared.trace_source().0.monitor_down_checkpoint();
        let mut committed = if driver {
            match prepared.commit_driver(broken_link.expect("driver connected owner")) {
                Ok(committed) => committed,
                Err(prepared) => {
                    let call = restore(prepared.withdraw_original_reason());
                    drop(sessions);
                    if let Some(trace) = trace
                        && let Err(incident) = trace.retire()
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if let Some(deliveries) = deliveries.take() {
                        for delivery in deliveries {
                            if let Err(incident) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop(delivery)
                                }))
                            {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                        }
                    }
                    return Err(call);
                }
            }
        } else {
            prepared.commit_canonical()
        };
        if let Some(trace) = &mut trace {
            trace.commit_retirement(&mut sessions, &domain);
        }
        drop(sessions);
        if let Some(trace) = &mut trace {
            trace.retain_notifications(
                &mut self.io.port_table,
                down_checkpoint,
                deliveries.take().expect("original complete link cohort"),
            );
        }
        if let Some(source) = trace.as_mut() {
            source.retain_committed_close(committed);
            return Ok((terminal(), None, trace));
        }
        committed.finish_close_callbacks();
        committed.retain_classic_flush(&mut self.io.port_table);
        let (closed, reason, replaced_reason) = committed.into_parts();

        let mut first = None;
        macro_rules! contain {
            ($result:expr) => {
                if let Err(incident) = $result {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            };
        }

        contain!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || {
                let _ = self.kernel.services.unregister_port(&port);
            }
        )));

        contain!(closed.retire_port_data());

        if let Some(deliveries) = deliveries {
            for delivery in deliveries {
                contain!(self.kernel.commit_selected_natural_port_exit(delivery));
            }
        }
        contain!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(reason)
        )));
        contain!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(replaced_reason)
        )));

        Ok((terminal(), first, None))
    }

    /// Settle the original classic driver independently of its command caller.
    /// Reserve the complete link cohort before withdrawing the live driver.
    fn apply_classic_driver_failure(
        &mut self,
        port: DreamPort,
        reason: Option<Atom>,
        emit_closed: bool,
        mut closed_receipt: Option<socket_delivery::ClosedSocketNoticeReceipt>,
        mut closed_notice: Option<socket_delivery::PreparedSocketNotice>,
    ) {
        let deliveries = match self.io.port_table.classic_driver_delivery_route(&port) {
            Ok(Some(route)) => route,
            _ => return,
        };
        let owner = match self.io.port_table.owner_snapshot(&port) {
            Ok(Some(owner)) => owner,
            _ => return,
        };
        // A target grant can win before terminal acceptance. Retire only the
        // unpublished stale recipient and prepare again for this same event.
        if closed_notice.is_some()
            && closed_receipt
                .as_ref()
                .is_some_and(|receipt| receipt.owner() != &owner)
        {
            let notice = closed_notice.take();
            let receipt = closed_receipt.take();
            for result in [
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(notice))),
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receipt))),
            ] {
                if let Err(incident) = result {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
        if emit_closed && closed_receipt.is_none() {
            match deliveries.prepare_tcp_closed_notice(owner.clone(), port.clone()) {
                Ok((notice, receipt)) => {
                    closed_notice = Some(notice);
                    closed_receipt = Some(receipt);
                }
                Err(_) => {
                    self.kernel.retain_pending_classic_driver_failure(
                        port,
                        reason,
                        emit_closed,
                        None,
                        None,
                    );
                    self.arm_selected_native_continuation_retry();
                    return;
                }
            }
        }
        let Some(close_reason) = reason.clone() else {
            // Descriptor-only closure leaves the original Port and its owner
            // transfer semantics live. It authors no terminal graph frontier.
            if let Some(notice) = closed_notice
                && let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notice.commit()))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            if let Some(receipt) = closed_receipt.as_ref()
                && !receipt.is_published()
            {
                if matches!(
                    self.kernel
                        .state()
                        .prepare_resident_delivery_route(receipt.owner()),
                    Ok(None)
                ) && let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.env
                            .socket_delivery_registry
                            .complete_missing_tcp_closed_notice(receipt)
                    }))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if !receipt.is_published() {
                    self.kernel.retain_pending_classic_driver_failure(
                        port,
                        reason,
                        emit_closed,
                        closed_receipt,
                        None,
                    );
                    self.arm_selected_native_continuation_retry();
                }
            }
            return;
        };
        let operation = dreamvm_port::ResidentPortCall::Exit {
            port: port.clone(),
            reason: OwnedTerm::portable_atom(close_reason),
        };
        match self.settle_original_home_port_exit(operation, Some(&owner), true) {
            Err(operation) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(operation)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.kernel.retain_pending_classic_driver_failure(
                    port,
                    reason,
                    emit_closed,
                    closed_receipt,
                    closed_notice,
                );
                self.arm_selected_native_continuation_retry();
            }
            Ok((result, incident, trace)) => {
                // The graph is now Closing. No selected target grant can
                // change the captured recipient before this notice commits.
                if let Some(notice) = closed_notice.take()
                    && let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notice.commit()))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                // This driver source owns no caller result or acknowledgement.
                let mut first = incident;
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(result)))
                {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                if let Some(trace) = trace {
                    self.kernel
                        .retain_selected_driver_close_trace(trace, first, closed_receipt);
                    self.arm_selected_native_continuation_retry();
                } else {
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop(closed_receipt)
                        }))
                    {
                        if first.is_none() {
                            first = Some(incident);
                        } else {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    if let Some(incident) = first {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            }
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original opaque data source without allocation"
    )]
    fn settle_original_home_port_data(
        &mut self,
        call: dreamvm_port::ResidentPortCall,
    ) -> Result<
        (
            dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult,
            Option<Box<dyn std::any::Any + Send>>,
        ),
        dreamvm_port::ResidentPortCall,
    > {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeResult, SelectedPortHomeTerminal,
        };
        use dreamvm_port::{ResidentPortCall, ResidentPortCallError, ResidentPortSettlementPlan};
        let ResidentPortCall::SetData { port, source } = call else {
            return Err(call);
        };
        enum Prepared {
            Committed(dreamvm_port::SelectedPortDataUpdate),
            Refused(dreamvm_port::PortIdentityError, dreamvm_term::OwnedTerm),
            Missing(dreamvm_term::OwnedTerm),
        }
        let prepared = match self.io.port_table.prepare_port_data_owned(&port, source) {
            Ok(dreamvm_port::SelectedPortDataPreparation::Prepared(prepared)) => {
                Prepared::Committed(prepared.commit())
            }
            Ok(dreamvm_port::SelectedPortDataPreparation::Missing(source)) => {
                Prepared::Missing(source)
            }
            Err((error, source)) => Prepared::Refused(error, source),
        };
        // The borrowing preparation guard is gone before any opaque source retires.
        let (result, incident) = match prepared {
            Prepared::Committed(displaced) => {
                let result =
                    SelectedPortHomeTerminal::try_new(ResidentPortSettlementPlan::Bool(true))
                        .unwrap_or_else(|_| {
                            unreachable!("a Boolean terminal has no deferred effect")
                        });
                (
                    SelectedPortHomeResult::Call(Ok(result)),
                    displaced.retire().err(),
                )
            }
            Prepared::Refused(dreamvm_port::PortIdentityError::Storage, source) => {
                return Err(ResidentPortCall::SetData { port, source });
            }
            Prepared::Refused(_, source) | Prepared::Missing(source) => {
                let incident =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))).err();
                (
                    SelectedPortHomeResult::Call(Err(ResidentPortCallError::Badarg)),
                    incident,
                )
            }
        };
        Ok((result, incident))
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original Home FIFO head"
    )]
    #[allow(
        clippy::type_complexity,
        reason = "the original event and independent incident retire separately"
    )]
    fn finish_original_home_port_connect_trace(
        &mut self,
        mut trace: Option<crate::process_kernel::PreparedSelectedPortCloseTrace>,
        accepted: bool,
        linked: Option<bool>,
        mut incident: Option<Box<dyn std::any::Any + Send>>,
    ) -> (
        Option<Box<dyn std::any::Any + Send>>,
        Option<crate::process_kernel::PreparedSelectedPortCloseTrace>,
    ) {
        use crate::process_kernel::retain_first_panic;
        // A suspended grant can retain an earlier scheduling-input incident.
        // Move it into the same result before appending later driver/retirement incidents.
        incident =
            crate::process_kernel::ProcessKernel::port_receive_input_incident(&mut trace, incident);
        if !accepted {
            if trace
                .as_ref()
                .is_some_and(|trace| trace.has_queued_schedule())
            {
                retain_first_panic(
                    trace
                        .as_mut()
                        .expect("original grant header")
                        .discard_unaccepted_connect_events(),
                    &mut incident,
                );
            } else if let Some(trace) = trace.take() {
                retain_first_panic(trace.retire(), &mut incident);
            }
        } else {
            if linked == Some(false)
                && let Some(trace) = trace.as_mut()
            {
                retain_first_panic(trace.discard_connect_link_event(), &mut incident);
            }
            if trace.as_ref().is_some_and(|trace| trace.is_builtin()) {
                let mut trace = trace.take().expect("original builtin getting_linked event");
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        trace.publish_builtin(&mut self.kernel, &mut self.io.port_table)
                    }))
                    .and_then(|result| result),
                    &mut incident,
                );
                retain_first_panic(
                    trace.publish_notifications(&mut self.kernel, &mut self.io.port_table),
                    &mut incident,
                );
                retain_first_panic(trace.retire(), &mut incident);
            }
        }
        (incident, trace)
    }

    fn apply_original_home_port_name(
        &mut self,
        request: dreamvm_node_substrate::selected_port_home::SelectedPortNameRequest,
    ) {
        use crate::process_kernel::retain_first_panic;
        use dreamvm_node_substrate::selected_port_home::SelectedPortNameCompletion;
        use dreamvm_process::name_registry::{
            SelectedNameRegistryOperation as Operation, SelectedNameRegistryRejection as Rejection,
        };
        let matches_source = request
            .port
            .local_parts(request.completion.identity_domain())
            .is_some()
            && match &request.operation {
                Operation::Register { target, .. } => {
                    matches!(target, RegName::Port(port) if port == &request.port)
                }
                Operation::Unregister { .. } => true,
            };
        if !matches_source
            || !self
                .io
                .port_table
                .selected_port_name_home(&request.port)
                .is_ok_and(|home| {
                    home.is_none_or(|home| home == self.io.port_table.original_home())
                })
        {
            if let Err(incident) = request.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            panic!("admitted name source must retain its exact original Port Home");
        }
        let sessions = self
            .env
            .vm_registries
            .trace_write();
        let registry = self.kernel.state().name_registry_handle();
        let mut registry = registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let alive = self
            .io
            .port_table
            .is_port_open(&request.port)
            .unwrap_or(false);
        let (name, registered) = match &request.operation {
            Operation::Register { name, .. } => (name.atom(), true),
            Operation::Unregister { name } => (name.atom(), false),
        };
        let domain = self.io.port_table.identity_domain().clone();
        let identity =
            dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(&request.port, &domain);
        let mut trace = None;
        let mut refused = false;
        let mut changed = false;
        let mut rejection = None;
        let mut terminal = |adjudication: Result<RegName, Rejection>| {
            let target = match adjudication {
                Ok(target) => target,
                Err(error) => {
                    rejection = Some(error);
                    return false;
                }
            };
            if !matches!(target, RegName::Port(ref port) if port == &request.port) {
                changed = true;
                return false;
            }
            if let Some(identity) = identity.as_ref()
                && sessions.has_selected_port_trace(identity, &domain)
            {
                match self.kernel.prepare_port_name_trace(
                    &mut self.io.port_table,
                    &sessions,
                    &request.port,
                    &Atom::known(if registered { "register" } else { "unregister" }),
                    name,
                    self.id.0,
                ) {
                    Ok(source) => trace = Some(source),
                    Err(source) => {
                        trace = source;
                        refused = true;
                        return false;
                    }
                }
            }
            true
        };
        let committed = match &request.operation {
            Operation::Register { name, target } => {
                registry.selected_register(name.clone(), target.clone(), alive, &mut terminal)
            }
            Operation::Unregister { name } => registry.selected_unregister(name, &mut terminal),
        };
        #[allow(
            clippy::drop_non_drop,
            reason = "end callback borrower before releasing either registry guard"
        )]
        drop(terminal);
        drop(registry);
        drop(sessions);
        if refused {
            if let Some(trace) = trace
                && let Err(incident) = trace.retire()
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            self.kernel.retain_pending_port_name(request);
            self.arm_selected_native_continuation_retry();
            return;
        }
        let dreamvm_node_substrate::selected_port_home::SelectedPortNameRequest {
            port,
            operation,
            resume_ip,
            completion,
        } = request;
        let mut incident = None;
        if committed
            && let Some(source) = trace.as_mut()
            && source.is_builtin()
        {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    source.publish_builtin(&mut self.kernel, &mut self.io.port_table)
                }))
                .and_then(|result| result),
                &mut incident,
            );
        }
        if trace.as_ref().is_some_and(|source| source.is_builtin()) {
            retain_first_panic(
                trace.take().expect("same builtin name event").retire(),
                &mut incident,
            );
        }
        let retry = if changed {
            Some(operation)
        } else {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(operation))),
                &mut incident,
            );
            None
        };
        let result = SelectedPortNameCompletion {
            port,
            resume_ip,
            retry,
            rejection,
            incident,
        };
        if let Some(trace) = trace {
            self.kernel
                .retain_selected_port_name_trace(trace, completion, result);
            self.arm_selected_native_continuation_retry();
            return;
        }
        if let Err(rejected) = completion.send_recovering(
            dreamvm_node_substrate::ResidentHostOp::PortNameCompleted(result),
        ) {
            rejected.into_op().reject_process_gone();
        }
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(completion)))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original Home FIFO head"
    )]
    fn settle_original_home_port_connect(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        call: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    ) -> Result<
        SelectedPortHomeExitSettlement,
        dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    > {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall as Call, SelectedPortHomeResult as ResultCall,
            SelectedPortHomeTerminal,
        };
        use dreamvm_port::{ResidentPortCall, ResidentPortCallError, ResidentPortSettlementPlan};
        use dreamvm_resources::inet_control::{
            SelectedPrimitivePortConnectAck as Ack, SelectedPrimitivePortConnectOutcome as Outcome,
        };
        use std::future::Future;
        let terminal = || {
            ResultCall::Call(Ok(SelectedPortHomeTerminal::try_new(
                ResidentPortSettlementPlan::Bool(true),
            )
            .unwrap_or_else(|_| unreachable!("executed connect has no deferred effect"))))
        };
        let call = match call {
            Call::Call(ResidentPortCall::Connect {
                port: original,
                new_owner,
            }) => {
                let restore = || {
                    Call::Call(ResidentPortCall::Connect {
                        port: original.clone(),
                        new_owner: new_owner.clone(),
                    })
                };
                let mut prepared = match self
                    .io
                    .port_table
                    .prepare_port_connect(&original, new_owner.clone())
                {
                    Ok(Some(prepared)) => prepared,
                    Ok(None) => {
                        return Ok((
                            ResultCall::Call(Err(ResidentPortCallError::Badarg)),
                            None,
                            None,
                        ));
                    }
                    Err(dreamvm_port::PortIdentityError::Storage) => return Err(restore()),
                    Err(_) => {
                        return Ok((
                            ResultCall::Call(Err(ResidentPortCallError::Badarg)),
                            None,
                            None,
                        ));
                    }
                };
                let sessions = self
                    .env
                    .vm_registries
                    .trace_write();
                let domain = self.io.port_table.identity_domain().clone();
                let identity =
                    dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(&original, &domain)
                        .expect("prepared original connect qualifies its Port");
                let trace = if sessions.has_selected_port_trace(&identity, &domain) {
                    match self.kernel.prepare_port_connect_trace(
                        &mut self.io.port_table,
                        &sessions,
                        &original,
                        &new_owner,
                        caller,
                        self.id.0,
                    ) {
                        Ok(trace) => Some(trace),
                        Err(source) => {
                            drop(sessions);
                            drop(prepared);
                            if let Some(source) = source
                                && let Err(incident) = source.retire()
                            {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            return Err(restore());
                        }
                    }
                } else {
                    None
                };
                if !prepared.requires_target_service() {
                    match prepared.commit_canonical(&mut self.io.port_table) {
                        Ok(committed) => {
                            drop(sessions);
                            let outcome = committed.finish_callbacks();
                            let (incident, trace) = self.finish_original_home_port_connect_trace(
                                trace,
                                true,
                                Some(outcome.linked),
                                outcome.incident,
                            );
                            return Ok((terminal(), incident, trace));
                        }
                        Err(prepared) => {
                            drop(sessions);
                            drop(prepared);
                            if let Some(trace) = trace
                                && let Err(incident) = trace.retire()
                            {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            return Err(restore());
                        }
                    }
                }
                drop(sessions);
                let (ack, wait) = Ack::channel();
                let grant = match prepared.prepare_target_grant(ack) {
                    Ok(grant) => grant,
                    Err(ack) => {
                        drop(ack);
                        drop(wait);
                        drop(prepared);
                        if let Some(trace) = trace
                            && let Err(incident) = trace.retire()
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        return Err(restore());
                    }
                };
                if let Some(trace) = trace {
                    self.kernel
                        .retain_selected_port_connect_trace(trace, original, new_owner);
                }
                Call::ConnectAwait {
                    prepared,
                    grant: Some(grant),
                    wait,
                    outcome: None,
                    incident: None,
                }
            }
            Call::BangConnect {
                connected,
                new_owner,
            } => {
                let restore = || Call::BangConnect {
                    connected: connected.clone(),
                    new_owner: new_owner.clone(),
                };
                let owner = match self.io.port_table.owner_snapshot(port) {
                    Ok(Some(owner)) => owner,
                    Ok(None) => return Ok((terminal(), None, None)),
                    Err(_) => return Ok((terminal(), None, None)),
                };
                if owner != connected {
                    let reason = OwnedTerm::portable_atom(Atom::known("badsig"));
                    let delivery = match self.kernel.state().prepare_resident_port_exit(
                        &owner,
                        &connected,
                        port,
                        dreamvm_process::PreparedResidentPortExitReason::Abnormal(&reason),
                    ) {
                        dreamvm_process::PreparedResidentPortExit::Ready(delivery) => {
                            Some(delivery)
                        }
                        dreamvm_process::PreparedResidentPortExit::Missing => None,
                        dreamvm_process::PreparedResidentPortExit::Retry => return Err(restore()),
                    };
                    let incident = delivery.and_then(|delivery| {
                        self.kernel
                            .commit_selected_natural_port_exit(delivery)
                            .err()
                    });
                    return Ok((terminal(), incident, None));
                }
                let mut prepared = match self.io.port_table.prepare_port_bang_connect(
                    port,
                    &connected,
                    new_owner.clone(),
                ) {
                    Ok(Some(prepared)) => prepared,
                    Ok(None) => return Ok((terminal(), None, None)),
                    Err(dreamvm_port::PortIdentityError::Storage) => return Err(restore()),
                    Err(_) => return Ok((terminal(), None, None)),
                };
                let sessions = self
                    .env
                    .vm_registries
                    .trace_write();
                let domain = self.io.port_table.identity_domain().clone();
                let identity =
                    dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, &domain)
                        .expect("prepared bang retains its original Port");
                let mut trace = if sessions.has_selected_port_trace(&identity, &domain) {
                    match self.kernel.prepare_port_connected_trace(
                        &mut self.io.port_table,
                        &sessions,
                        port,
                        &connected,
                        self.id.0,
                    ) {
                        Ok(trace) => Some(trace),
                        Err(trace) => {
                            drop(sessions);
                            drop(prepared);
                            if let Some(trace) = trace
                                && let Err(incident) = trace.retire()
                            {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            return Err(restore());
                        }
                    }
                } else {
                    None
                };
                let committed = prepared.commit_bang_canonical(&mut self.io.port_table);
                drop(sessions);
                let outcome = committed
                    .map_or_else(Outcome::default, |committed| committed.finish_callbacks());
                prepared.finish_target_outcome(&outcome);
                if outcome.accepted {
                    if let Some(trace) = trace.as_mut() {
                        trace.retain_connected_delivery(
                            prepared
                                .take_connected_delivery()
                                .expect("accepted bang retains its ACK"),
                        );
                    }
                    prepared.finish_target_publication(&mut self.io.port_table);
                }
                let mut incident = outcome.incident;
                if let Err(later) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(prepared)))
                {
                    if incident.is_none() {
                        incident = Some(later);
                    } else {
                        crate::host_attachment::retire_panic_contained(later);
                    }
                }
                let (incident, trace) = self.finish_original_home_port_connect_trace(
                    trace,
                    outcome.accepted,
                    None,
                    incident,
                );
                return Ok((terminal(), incident, trace));
            }
            call => call,
        };
        let Call::ConnectAwait {
            mut prepared,
            mut grant,
            mut wait,
            mut outcome,
            mut incident,
        } = call
        else {
            return Err(call);
        };
        if let Some(original_grant) = grant.take() {
            match self
                .kernel
                .state()
                .prepare_resident_delivery_route(prepared.target())
            {
                Err(_) => {
                    return Err(Call::ConnectAwait {
                        prepared,
                        grant: Some(original_grant),
                        wait,
                        outcome,
                        incident,
                    });
                }
                Ok(None) => {
                    outcome = Some(Outcome::default());
                    drop(original_grant);
                }
                Ok(Some(route)) => match route.prepare_primitive_port_connect_grant(original_grant)
                {
                    Err((route, original_grant)) => {
                        drop(route);
                        return Err(Call::ConnectAwait {
                            prepared,
                            grant: Some(original_grant),
                            wait,
                            outcome,
                            incident,
                        });
                    }
                    Ok(delivery) => {
                        let publication = self.kernel.with_resident_owner(|owner| {
                            dreamvm_process::commit_prepared_resident_signal_delivery(
                                owner, delivery,
                            )
                        });
                        if let Err(later) = publication {
                            if incident.is_none() {
                                incident = Some(later);
                            } else {
                                crate::host_attachment::retire_panic_contained(later);
                            }
                        }
                    }
                },
            }
        }
        if outcome.is_none() {
            let mut context = std::task::Context::from_waker(&self.io.sched_inbox_waker);
            match std::pin::Pin::new(&mut wait).poll(&mut context) {
                std::task::Poll::Pending => {
                    return Err(Call::ConnectAwait {
                        prepared,
                        grant,
                        wait,
                        outcome,
                        incident,
                    });
                }
                std::task::Poll::Ready(result) => outcome = Some(result),
            }
        }
        let result = outcome.as_ref().expect("same wait produced an outcome");
        let accepted = result.accepted;
        let linked = accepted && result.linked;
        let trace = self
            .kernel
            .take_selected_port_connect_trace(prepared.port(), prepared.target());
        if accepted {
            prepared.finish_target_outcome(result);
            prepared.finish_target_publication(&mut self.io.port_table);
        }
        let sources = Call::ConnectAwait {
            prepared,
            grant,
            wait,
            outcome,
            incident: None,
        };
        if let Err(later) = sources.retire() {
            if incident.is_none() {
                incident = Some(later);
            } else {
                crate::host_attachment::retire_panic_contained(later);
            }
        }
        let (incident, trace) =
            self.finish_original_home_port_connect_trace(trace, accepted, Some(linked), incident);
        Ok((
            if accepted {
                terminal()
            } else {
                ResultCall::Call(Err(ResidentPortCallError::Badarg))
            },
            incident,
            trace,
        ))
    }

    /// Admit the complete byte reply before executing one original driver
    /// callback. Once accepted, destination refusal cannot replay this effect.
    #[allow(
        clippy::result_large_err,
        reason = "retry returns the original control source without allocation"
    )]
    #[allow(
        clippy::type_complexity,
        reason = "the executed result and independent first incident remain separate from the original refused bytes"
    )]
    fn settle_original_home_port_control(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        operation: u32,
        data: Vec<u8>,
    ) -> Result<
        (
            dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult,
            Option<Box<dyn std::any::Any + Send>>,
        ),
        Vec<u8>,
    > {
        use dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult as ResultSource;
        use dreamvm_port::ResidentPortControlError as Error;
        let terminal = |result, binary_reply| ResultSource::Control {
            result,
            binary_reply,
        };
        fn retain_incident(
            first: &mut Option<Box<dyn std::any::Any + Send>>,
            payload: Box<dyn std::any::Any + Send>,
        ) {
            if first.is_none() {
                *first = Some(payload);
            } else {
                crate::host_attachment::retire_panic_contained(payload);
            }
        }
        if matches!(
            operation,
            0x03f1_a303
                | 0x03f1_a307
                | 0x03f1_a32a
                | 0x03f1_a33c
                | 0x03f1_a306
                | 0x03f1_a31b
                | 0x03f1_a30d
        ) || (operation == 0x03f1_a302 && data.is_empty())
        {
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                return Ok((terminal(Err(Error::Badarg), false), None));
            };
            let directory = self.kernel.state().pid_directory_handle();
            let prepared = match operation {
                0x03f1_a307 => self.io.port_table.prepare_linked_setopts(port, &data),
                0x03f1_a30d => self
                    .io
                    .port_table
                    .prepare_linked_fdopen(port, caller, &data, directory, handle),
                0x03f1_a303 | 0x03f1_a302 => match self.io.port_table.prepare_linked_tcp_connect(
                    port,
                    caller,
                    &data,
                    Arc::clone(&directory),
                    handle.clone(),
                ) {
                    Ok(None) => self
                        .io
                        .port_table
                        .prepare_linked_udp_setup(port, caller, &data, true, directory, handle),
                    result => result,
                },
                0x03f1_a32a | 0x03f1_a33c => self.io.port_table.prepare_linked_receive(
                    port,
                    caller,
                    &data,
                    directory,
                    handle,
                    if operation == 0x03f1_a32a {
                        dreamvm_bif_inet::InetDriverProtocol::Tcp
                    } else {
                        dreamvm_bif_inet::InetDriverProtocol::Udp
                    },
                ),
                0x03f1_a306 => self
                    .io
                    .port_table
                    .prepare_linked_udp_setup(port, caller, &data, false, directory, handle),
                _ => self
                    .io
                    .port_table
                    .prepare_linked_tcp_listen(port, caller, &data, directory, handle),
            };
            match prepared {
                Ok(Some(mut prepared)) => {
                    // Original activity may reenter. No table loan exists here.
                    let mut incident =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            prepared.activate()
                        }))
                        .err();
                    let result = if incident.is_none() {
                        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            prepared.execute(&mut self.io.port_table)
                        })) {
                            Ok(Ok(())) => terminal(Ok(prepared.take_reply()), false),
                            Ok(Err(error)) => terminal(Err(error), false),
                            Err(payload) => {
                                retain_incident(&mut incident, payload);
                                ResultSource::IncidentOnly
                            }
                        }
                    } else {
                        ResultSource::IncidentOnly
                    };
                    // Host sources and the active token retire after the loan.
                    if let Err(payload) = prepared.retire() {
                        retain_incident(&mut incident, payload);
                    }
                    return Ok((result, incident));
                }
                Ok(None) => {}
                Err(Error::SystemLimit) => return Err(data),
                Err(error) => return Ok((terminal(Err(error), false), None)),
            }
        }
        if operation == 0x03f1_a31a {
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                return Ok((terminal(Err(Error::Badarg), false), None));
            };
            let (prepared, retirement) = self.io.port_table.prepare_classic_async_accept(
                port,
                caller,
                &data,
                self.kernel.state().pid_directory_handle(),
                handle,
            );
            // The table borrow has ended before original preparation sources retire.
            let incident = retirement.retire().err();
            match prepared {
                Ok(Some(reply)) => return Ok((terminal(Ok(reply), false), incident)),
                Ok(None) => {
                    if let Some(incident) = incident {
                        return Ok((ResultSource::IncidentOnly, Some(incident)));
                    }
                }
                Err(Error::SystemLimit) => {
                    if let Some(incident) = incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(data);
                }
                Err(error) => return Ok((terminal(Err(error), false), incident)),
            }
        }
        if operation == 0x03f1_a318 {
            let prepared = match self
                .io
                .port_table
                .prepare_classic_output_subscriptions(port, caller, &data)
            {
                Ok(prepared) => prepared,
                Err(Error::SystemLimit) => return Err(data),
                Err(Error::Badarg) => return Ok((terminal(Err(Error::Badarg), false), None)),
            };
            if let Some(prepared) = prepared {
                // The response and duplicate notice credits are already admitted.
                // No table/heap loan exists while quantity and notices commit.
                return Ok(
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        prepared.commit()
                    })) {
                        Ok(reply) => (terminal(Ok(reply), false), None),
                        Err(incident) => (ResultSource::IncidentOnly, Some(incident)),
                    },
                );
            }
        }
        if operation == u32::from(b'p') || operation == u32::from(b'f') {
            let prepared = match self.io.port_table.prepare_tracer_control(port, operation) {
                Ok(prepared) => prepared,
                Err(Error::SystemLimit) => return Err(data),
                Err(Error::Badarg) => return Ok((terminal(Err(Error::Badarg), false), None)),
            };
            if let Some(prepared) = prepared {
                let mut reply = Vec::new();
                if reply
                    .try_reserve_exact(prepared.reply_bytes().len())
                    .is_err()
                {
                    return Err(data);
                }
                reply.extend_from_slice(prepared.reply_bytes());
                let binary_reply = prepared.binary_reply();
                let activity = prepared.into_profile_activity();
                let mut incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = activity.activate();
                }))
                .err();
                if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
                {
                    retain_incident(&mut incident, payload);
                }
                return Ok((terminal(Ok(reply), binary_reply), incident));
            }
        }
        if operation == 0x03f1_a306 || operation == 0x03f1_a31b {
            let parsed_bind = if operation == 0x03f1_a306 {
                match self.io.port_table.prepare_inet_bind_request(port, &data) {
                    Ok(parsed) => parsed,
                    Err(Error::SystemLimit) => return Err(data),
                    Err(Error::Badarg) => return Ok((terminal(Err(Error::Badarg), false), None)),
                }
            } else {
                None
            };
            let parsed_listen = if operation == 0x03f1_a31b {
                match self.io.port_table.prepare_inet_listen_request(port, &data) {
                    Ok(parsed) => parsed,
                    Err(Error::SystemLimit) => return Err(data),
                    Err(Error::Badarg) => return Ok((terminal(Err(Error::Badarg), false), None)),
                }
            } else {
                None
            };
            if parsed_bind.is_some() || parsed_listen.is_some() {
                // The fixed reply representation bounds every host errno encoding.
                // Destination storage exists before the one-shot host callback.
                let mut reply = Vec::new();
                if reply.try_reserve_exact(32).is_err() {
                    return Err(data);
                }
                let activity = match self
                    .io
                    .port_table
                    .prepare_inet_driver_callback_activity(port)
                {
                    Ok(Some(activity)) => activity,
                    Err(Error::SystemLimit) => return Err(data),
                    Ok(None) | Err(Error::Badarg) => {
                        return Ok((terminal(Err(Error::Badarg), false), None));
                    }
                };
                let activity = activity.into_profile_activity();
                let mut incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = activity.activate();
                }))
                .err();
                let executed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let saved = if let Some(bind) = parsed_bind {
                        let result = match bind {
                            Err(error) => Err(error),
                            Ok(request) => match self
                                .io
                                .port_table
                                .bind_inet_driver_after_admission(port, &request)
                            {
                                Ok(Some(
                                    dreamvm_bif_inet::InetDriverBindEffectResult::Finished(result),
                                )) => result,
                                Ok(Some(dreamvm_bif_inet::InetDriverBindEffectResult::Stale))
                                | Ok(None)
                                | Err(_) => Err(dreamvm_bif_inet::InetDriverBindError::BadPort),
                            },
                        };
                        crate::process_kernel::SelectedInetControlReply::Bind(
                            dreamvm_port::SelectedInetBindReply::from_result(result),
                        )
                    } else {
                        let result = match parsed_listen.expect("one parsed callback") {
                            Err(error) => Err(error),
                            Ok(request) => match self
                                .io
                                .port_table
                                .listen_inet_driver_after_admission(port, &request)
                            {
                                Ok(Some(
                                    dreamvm_bif_inet::InetDriverListenEffectResult::Finished(
                                        result,
                                    ),
                                )) => result,
                                Ok(Some(dreamvm_bif_inet::InetDriverListenEffectResult::Stale))
                                | Ok(None)
                                | Err(_) => Err(dreamvm_bif_inet::InetDriverListenError::BadPort),
                            },
                        };
                        crate::process_kernel::SelectedInetControlReply::listen_result(result)
                    };
                    reply.extend_from_slice(saved.as_bytes());
                }));
                let result = match executed {
                    Ok(()) => terminal(Ok(reply), false),
                    Err(payload) => {
                        retain_incident(&mut incident, payload);
                        ResultSource::IncidentOnly
                    }
                };
                if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
                {
                    retain_incident(&mut incident, payload);
                }
                return Ok((result, incident));
            }
        }
        let shutdown = match self
            .io
            .port_table
            .prepare_classic_control_shutdown(port, operation, &data)
        {
            Ok(prepared) => prepared,
            Err(Error::SystemLimit) => return Err(data),
            Err(Error::Badarg) => return Ok((terminal(Err(Error::Badarg), false), None)),
        };
        if let Some(shutdown) = shutdown {
            let (callback, activity) = shutdown.into_parts();
            let mut incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = activity.activate();
            }))
            .err();
            let result =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback.execute()))
                {
                    Ok(reply) => terminal(Ok(reply), false),
                    Err(payload) => {
                        retain_incident(&mut incident, payload);
                        ResultSource::IncidentOnly
                    }
                };
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            {
                retain_incident(&mut incident, payload);
            }
            return Ok((result, incident));
        }
        let descriptor = match self
            .io
            .port_table
            .prepare_classic_descriptor_control(port, operation, &data)
        {
            Ok(prepared) => prepared,
            Err(Error::SystemLimit) => return Err(data),
            Err(Error::Badarg) => return Ok((terminal(Err(Error::Badarg), false), None)),
        };
        if let Some(callback) = descriptor {
            let activity = Arc::clone(callback.activity());
            let mut incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = activity.activate();
            }))
            .err();
            let result =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback.execute()))
                {
                    Ok(reply) => terminal(Ok(reply), false),
                    Err(payload) => {
                        retain_incident(&mut incident, payload);
                        ResultSource::IncidentOnly
                    }
                };
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            {
                retain_incident(&mut incident, payload);
            }
            return Ok((result, incident));
        }
        let setter = match self
            .io
            .port_table
            .prepare_classic_control_setopts(port, operation, &data)
        {
            Ok(prepared) => prepared,
            Err(Error::SystemLimit) => return Err(data),
            Err(Error::Badarg) => return Ok((terminal(Err(Error::Badarg), false), None)),
        };
        if let Some(setter) = setter {
            let (callback, activity) = setter.into_parts();
            let mut incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = activity.activate();
            }))
            .err();
            let result =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback.execute()))
                {
                    Ok((reply, input)) => {
                        if let Some(input) = input {
                            self.io
                                .port_table
                                .admit_classic_tcp_setopts_input(port, input);
                        }
                        terminal(Ok(reply), false)
                    }
                    Err(payload) => {
                        retain_incident(&mut incident, payload);
                        ResultSource::IncidentOnly
                    }
                };
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            {
                retain_incident(&mut incident, payload);
            }
            return Ok((result, incident));
        }
        let query = match self
            .io
            .port_table
            .prepare_classic_control_query(port, operation, &data)
        {
            Ok(prepared) => prepared,
            Err(Error::SystemLimit) => return Err(data),
            Err(Error::Badarg) => return Ok((terminal(Err(Error::Badarg), false), None)),
        };
        if let Some(query) = query {
            let (reply, activity) = query.into_parts();
            let mut incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = activity.activate();
            }))
            .err();
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            {
                retain_incident(&mut incident, payload);
            }
            if operation == 0x03f1_a32b && reply.as_slice() == [1] {
                self.io.port_table.notify_classic_tcp_wake(port);
            }
            return Ok((terminal(Ok(reply), false), incident));
        }
        let prepared = match self
            .io
            .port_table
            .prepare_inet_driver_control(port, operation, &data)
        {
            Ok(prepared) => prepared,
            Err(Error::SystemLimit) => return Err(data),
            Err(Error::Badarg) => return Ok((terminal(Err(Error::Badarg), false), None)),
        };
        let Some(mut prepared) = prepared else {
            return Ok((terminal(Err(Error::Badarg), false), None));
        };
        let reply = prepared.take_reply();
        let activity = prepared.take_profile_activity();
        let executed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = prepared.commit();
        }));
        let mut incident = None;
        let result = match executed {
            Ok(()) => terminal(Ok(reply), false),
            Err(payload) => {
                retain_incident(&mut incident, payload);
                ResultSource::IncidentOnly
            }
        };
        // The borrowing effect guard is gone before observer or source retirement.
        if let Some(activity) = activity {
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = activity.activate();
            })) {
                retain_incident(&mut incident, payload);
            }
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            {
                retain_incident(&mut incident, payload);
            }
        }
        Ok((result, incident))
    }

    #[allow(
        clippy::result_large_err,
        reason = "retry retains the original bang source"
    )]
    fn settle_original_home_port_bang(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        operation: dreamvm_port::ResidentPortBang,
        data: Option<OwnedTerm>,
        policy: dreamvm_port::ResidentPortCommandPolicy,
    ) -> Result<
        SelectedPortHomeExitSettlement,
        dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    > {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall as Call, SelectedPortHomeResult as ResultSource,
            SelectedPortHomeTerminal,
        };
        use dreamvm_port::{ResidentPortBang as Bang, ResidentPortSettlementPlan as Plan};
        fn retain_first_panic(
            result: std::thread::Result<()>,
            first: &mut Option<Box<dyn std::any::Any + Send>>,
        ) {
            if let Err(incident) = result {
                if first.is_none() {
                    *first = Some(incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
        let terminal = || {
            ResultSource::Call(Ok(SelectedPortHomeTerminal::try_new(Plan::Bool(true))
                .unwrap_or_else(|_| {
                    unreachable!("bang callback marker has no deferred effect")
                })))
        };
        // OTP erts_port_output checks BUSY before inspecting command iodata
        // or entering its output callback. No driver queue head is retained.
        if matches!(operation, Bang::Command { .. }) {
            use dreamvm_port::SelectedPortSendBusyAdmission as Busy;
            let admission = self
                .io
                .port_table
                .prepare_port_send_busy(port, policy.nosuspend);
            let result = match admission {
                Ok(Busy::NotBusy) => None,
                Ok(Busy::NoSuspend) => Some(ResultSource::Call(Ok(
                    SelectedPortHomeTerminal::try_new(Plan::Bool(false))
                        .unwrap_or_else(|_| unreachable!("busy refusal has no table effect")),
                ))),
                Ok(Busy::Drain(wait)) => Some(ResultSource::BusySend(
                    dreamvm_node_substrate::selected_port_home::SelectedPortSendBusyWait::Drain(
                        wait,
                    ),
                )),
                Err(_) => {
                    return Err(Call::Bang {
                        operation,
                        data,
                        policy,
                    });
                }
            };
            if let Some(result) = result {
                let incident =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data))).err();
                return Ok((result, incident, None));
            }
        }
        let owner = match self.io.port_table.owner_snapshot(port) {
            Ok(Some(owner)) => owner,
            Err(dreamvm_port::PortIdentityError::Storage) => {
                return Err(Call::Bang {
                    operation,
                    data,
                    policy,
                });
            }
            Ok(None) | Err(_) => {
                let incident =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data))).err();
                return Ok((terminal(), incident, None));
            }
        };
        let connected = match &operation {
            Bang::Command { connected }
            | Bang::Close { connected }
            | Bang::Connect { connected, .. } => Some(connected),
            Bang::BadSignal => None,
        };
        if connected != Some(&owner) {
            let reason = OwnedTerm::portable_atom(Atom::known("badsig"));
            let delivery = match self.kernel.state().prepare_resident_port_exit(
                &owner,
                caller,
                port,
                dreamvm_process::PreparedResidentPortExitReason::Abnormal(&reason),
            ) {
                dreamvm_process::PreparedResidentPortExit::Ready(delivery) => Some(delivery),
                dreamvm_process::PreparedResidentPortExit::Missing => None,
                dreamvm_process::PreparedResidentPortExit::Retry => {
                    return Err(Call::Bang {
                        operation,
                        data,
                        policy,
                    });
                }
            };
            let mut incident = delivery.and_then(|delivery| {
                self.kernel
                    .commit_selected_natural_port_exit(delivery)
                    .err()
            });
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data))),
                &mut incident,
            );
            return Ok((terminal(), incident, None));
        }
        match operation {
            Bang::Command { .. } => {
                let Some(data) = data else {
                    return Ok((terminal(), None, None));
                };
                self.settle_original_home_port_command(
                    port,
                    caller,
                    dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
                    Call::BangCommandSource {
                        data,
                        policy,
                        return_role: dreamvm_port::ResidentPortReturnRole::True,
                    },
                )
            }
            Bang::Connect {
                connected,
                new_owner,
            } => {
                let mut executed = self.settle_original_home_port_connect(
                    port,
                    caller,
                    Call::BangConnect {
                        connected,
                        new_owner,
                    },
                );
                if let Ok((_, incident, _trace)) = &mut executed {
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data))),
                        incident,
                    );
                }
                executed
            }
            Bang::Close { connected } => {
                let mut prepared =
                    match self.io.port_table.prepare_port_bang_close(port, &connected) {
                        Ok(Some(prepared)) => prepared,
                        _ => {
                            return Err(Call::Bang {
                                operation: Bang::Close { connected },
                                data,
                                policy,
                            });
                        }
                    };
                let mut deliveries = Vec::new();
                if deliveries
                    .try_reserve_exact(prepared.links().len())
                    .is_err()
                {
                    drop(prepared);
                    return Err(Call::Bang {
                        operation: Bang::Close { connected },
                        data,
                        policy,
                    });
                }
                for linked in prepared.links() {
                    match self.kernel.state().prepare_resident_port_exit(
                        linked,
                        caller,
                        port,
                        dreamvm_process::PreparedResidentPortExitReason::Normal,
                    ) {
                        dreamvm_process::PreparedResidentPortExit::Ready(delivery) => {
                            deliveries.push(delivery)
                        }
                        dreamvm_process::PreparedResidentPortExit::Missing => {}
                        dreamvm_process::PreparedResidentPortExit::Retry => {
                            drop(prepared);
                            for delivery in deliveries {
                                if let Err(incident) =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        drop(delivery)
                                    }))
                                {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                            }
                            return Err(Call::Bang {
                                operation: Bang::Close { connected },
                                data,
                                policy,
                            });
                        }
                    }
                }
                let normal = OwnedTerm::portable_atom(Atom::known("normal"));
                let mut sessions = self
                    .env
                    .vm_registries
                    .trace_write();
                let domain = prepared.table_for_traces().identity_domain().clone();
                let identity =
                    dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, &domain)
                        .expect("the original bang close qualifies its Port");
                let mut trace =
                    if sessions.has_selected_port_trace(&identity, &domain) {
                        match self.kernel.prepare_port_close_trace(
                            prepared.table_for_traces(),
                            &mut sessions,
                            port,
                            &normal,
                            self.id.0,
                        ) {
                            Ok(trace) => Some(trace),
                            Err(source) => {
                                drop(sessions);
                                drop(prepared);
                                if let Some(source) = source
                                    && let Err(incident) = source.retire()
                                {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                for delivery in deliveries {
                                    if let Err(incident) = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| drop(delivery)),
                                    ) {
                                        crate::host_attachment::retire_panic_contained(incident);
                                    }
                                }
                                return Err(Call::Bang {
                                    operation: Bang::Close { connected },
                                    data,
                                    policy,
                                });
                            }
                        }
                    } else {
                        None
                    };
                let send_refused = trace.as_mut().is_some_and(|trace| {
                    self.kernel
                        .prepare_port_closed_send_trace(
                            trace,
                            prepared.table_for_traces(),
                            &sessions,
                            port,
                            &connected,
                            self.id.0,
                        )
                        .is_err()
                });
                if send_refused {
                    drop(sessions);
                    drop(prepared);
                    if let Some(source) = trace.take()
                        && let Err(incident) = source.retire()
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    for delivery in deliveries {
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(delivery)
                            }))
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    return Err(Call::Bang {
                        operation: Bang::Close { connected },
                        data,
                        policy,
                    });
                }
                if let Some(trace) = &mut trace {
                    trace.retain_closed_delivery(prepared.defer_closed_delivery());
                }
                let checkpoint = prepared.table_for_traces().monitor_down_checkpoint();
                let mut closed = prepared.commit_canonical(&normal);
                if let Some(trace) = &mut trace {
                    trace.commit_retirement(&mut sessions, &domain);
                }
                drop(sessions);
                if let Some(trace) = &mut trace {
                    trace.retain_notifications(
                        &mut self.io.port_table,
                        checkpoint,
                        std::mem::take(&mut deliveries),
                    );
                }
                if let Some(source) = trace.as_mut() {
                    source.retain_bang_close(closed, normal);
                    let incident =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data))).err();
                    return Ok((terminal(), incident, trace));
                }
                let _profiled = closed.finish_close_callbacks(&normal, &normal);
                closed.retain_classic_flush(&mut self.io.port_table);

                let mut incident = None;

                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _ = self.kernel.services.unregister_port(port);
                    })),
                    &mut incident,
                );

                retain_first_panic(closed.retire_port_data(), &mut incident);

                for delivery in deliveries {
                    retain_first_panic(
                        self.kernel.commit_selected_natural_port_exit(delivery),
                        &mut incident,
                    );
                }
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data))),
                    &mut incident,
                );

                Ok((terminal(), incident, None))
            }
            Bang::BadSignal => unreachable!("malformed bang selects badsig above"),
        }
    }

    /// Qualify driver capability before original iodata traversal, then retain
    /// the same UDP preparation at the original Home FIFO head until admitted.
    #[allow(
        clippy::result_large_err,
        reason = "retry preserves the original command source without allocation"
    )]
    fn settle_original_home_flat_command(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        execution: dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution,
        call: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    ) -> Result<
        SelectedPortHomeExitSettlement,
        dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    > {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall as Call, SelectedPortHomeResult as ResultSource,
            SelectedPortHomeTerminal,
        };
        use dreamvm_port::{
            ResidentPortCallError as Error, ResidentPortSettlementPlan as Plan,
            SelectedFlatPortCommandDriver as Driver,
        };
        let Call::FlatCommandPreparing {
            driver,
            bytes,
            policy,
            return_role,
            source,
        } = call
        else {
            return Err(call);
        };
        let retry = |driver, bytes, source| Call::FlatCommandPreparing {
            driver,
            bytes,
            policy,
            return_role,
            source,
        };
        let terminal = |plan: Result<Plan, Error>| {
            ResultSource::Call(plan.map(|plan| {
                SelectedPortHomeTerminal::try_new(plan).unwrap_or_else(|_| {
                    unreachable!("a completed flat command has no deferred table effect")
                })
            }))
        };
        let mut incident = None;
        let plan = match driver {
            Driver::PacketOverflow => {
                let exit = dreamvm_port::ResidentPortCall::Exit {
                    port: port.clone(),
                    reason: OwnedTerm::portable_atom(Atom::known("einval")),
                };
                return match self.settle_original_home_port_exit(exit, None, false) {
                    Err(_) => Err(retry(Driver::PacketOverflow, bytes, source)),
                    Ok((result, incident, trace)) => {
                        let result = match result {
                            ResultSource::Call(Ok(_)) => terminal(Ok(match return_role {
                                dreamvm_port::ResidentPortReturnRole::True => Plan::Bool(true),
                                dreamvm_port::ResidentPortReturnRole::False => Plan::Bool(false),
                                dreamvm_port::ResidentPortReturnRole::Argument(ordinal) => {
                                    Plan::Argument(ordinal)
                                }
                                dreamvm_port::ResidentPortReturnRole::Atom => {
                                    unreachable!("OS commands have no fixed-atom return")
                                }
                            })),
                            result => result,
                        };
                        let (result, incident, _) =
                            Self::retire_flat_command_result(result, bytes, source, incident)?;
                        Ok((result, incident, trace))
                    }
                };
            }
            Driver::Os(mut commands) => {
                let mut prepared = commands.pop().expect("one admitted original OS command");
                assert!(commands.is_empty(), "one original command source seat");
                let future = prepared.take_trap();
                let suspended = prepared.suspended();
                let (delivered, sources) = prepared.commit(&mut self.io.port_table);
                let outcome = match future {
                    Some(future) => {
                        dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(future)
                    }
                    None => dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                        if delivered {
                            dreamvm_port::PortWriteCompletion::Success
                        } else {
                            dreamvm_port::PortWriteCompletion::Error
                        },
                    ),
                };
                let plan = Ok(Plan::Write {
                    outcome: dreamvm_port::SelectedPortWriteOutcome::Command(outcome),
                    suspended,
                    return_role,
                });
                crate::process_kernel::retain_first_panic(sources.retire(), &mut incident);
                plan
            }
            Driver::Ram => {
                let exclusive = execution
                    == dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Immediate;
                if exclusive && !self.pending_profile_events.can_admit_profile_events(2) {
                    return Err(retry(Driver::Ram, bytes, source));
                }
                let prepared = match self.io.port_table.prepare_ram_file_command(port, &bytes) {
                    Ok(Some(prepared)) => prepared,
                    Ok(None) => {
                        return Self::retire_flat_command_result(
                            terminal(Err(Error::Badarg)),
                            bytes,
                            source,
                            incident,
                        );
                    }
                    Err(dreamvm_port::ResidentPortCommandError::Badarg) => {
                        return Self::retire_flat_command_result(
                            terminal(Err(Error::Badarg)),
                            bytes,
                            source,
                            incident,
                        );
                    }
                    Err(dreamvm_port::ResidentPortCommandError::Notsup) => {
                        return Self::retire_flat_command_result(
                            terminal(Err(Error::Notsup)),
                            bytes,
                            source,
                            incident,
                        );
                    }
                    Err(dreamvm_port::ResidentPortCommandError::SystemLimit) => {
                        return Err(retry(Driver::Ram, bytes, source));
                    }
                };
                let prepared = prepared.into_callback(port);
                let profile_mfa = if exclusive {
                    self.kernel
                        .with_beam_task(caller, |task| {
                            let Some(crate::task::PendingResidentMaterialization::PortHome(
                                pending,
                            )) = task.pending_resident_materialization.as_ref()
                            else {
                                return None;
                            };
                            if &pending.port != port
                                || !pending.validates(&task.interp)
                                || !matches!(
                                    pending.phase,
                                    crate::port_home_operation::PortHomePhase::Running
                                )
                            {
                                return None;
                            }
                            let module = task
                                .interp
                                .current_dispatch_activated_module()
                                .unwrap_or(task.module.as_ref());
                            super::selected_profile_mfa_at_ip(module, task.interp.ip)
                        })
                        .flatten()
                } else {
                    None
                };
                if exclusive
                    && let Some(event) =
                        dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                            &self.env.vm_registries,
                            caller.clone(),
                            false,
                            profile_mfa.clone(),
                        )
                {
                    self.pending_profile_events.push(event);
                }
                crate::process_kernel::retain_first_panic(
                    prepared.activate().map(|_| ()),
                    &mut incident,
                );
                let committed = prepared.commit_body(&mut self.io.port_table);
                // Dropping the original activity offloan emits the Port inactive
                // edge before the original immediate caller becomes active.
                crate::process_kernel::retain_first_panic(committed.retire(), &mut incident);
                if exclusive
                    && let Some(event) =
                        dreamvm_bif_erlang::system_profile::selected_exclusive_process_event(
                            &self.env.vm_registries,
                            caller.clone(),
                            true,
                            profile_mfa,
                        )
                {
                    self.pending_profile_events.push(event);
                }
                Ok(Plan::Bool(true))
            }
            Driver::Tracer => {
                let mut owned = Vec::new();
                if owned.try_reserve_exact(bytes.len()).is_err() {
                    return Err(retry(Driver::Tracer, bytes, source));
                }
                owned.extend_from_slice(&bytes);
                let prepared = match self
                    .io
                    .port_table
                    .prepare_port_command_owned(port, owned, policy)
                {
                    Ok(dreamvm_port::SelectedPortCommandPreparation::Tracer(prepared)) => prepared,
                    Err(dreamvm_port::ResidentPortCommandError::SystemLimit) => {
                        return Err(retry(Driver::Tracer, bytes, source));
                    }
                    Err(_) => {
                        return Self::retire_flat_command_result(
                            terminal(Err(Error::Badarg)),
                            bytes,
                            source,
                            incident,
                        );
                    }
                    Ok(_) => unreachable!("original Home retains the exact IP callback kind"),
                };
                let plan = Ok(Plan::Bool(true));
                let (_, sources) = prepared.commit(&mut self.io.port_table);
                crate::process_kernel::retain_first_panic(sources.retire(), &mut incident);
                plan
            }
        };
        Self::retire_flat_command_result(terminal(plan), bytes, source, incident)
    }

    #[allow(
        clippy::result_large_err,
        reason = "the caller returns its original Home request without reallocating it"
    )]
    fn retire_flat_command_result(
        result: dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult,
        bytes: Vec<u8>,
        source: OwnedTerm,
        mut incident: Option<Box<dyn std::any::Any + Send>>,
    ) -> Result<
        SelectedPortHomeExitSettlement,
        dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    > {
        crate::process_kernel::retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(bytes))),
            &mut incident,
        );
        crate::process_kernel::retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
            &mut incident,
        );
        Ok((result, incident, None))
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original command source without another owner"
    )]
    fn settle_original_home_port_command(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        execution: dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution,
        call: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    ) -> Result<
        SelectedPortHomeExitSettlement,
        dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    > {
        use dreamvm_node_substrate::selected_port_home::{
            ClassicDatagramPreparation, ClassicDatagramPreparationProgress as Progress,
            SelectedPortHomeCall as Call, SelectedPortHomeResult as ResultSource,
            SelectedPortHomeTerminal,
        };
        use dreamvm_port::{ResidentPortCallError as Error, ResidentPortSettlementPlan as Plan};
        let terminal = |result: Result<Plan, Error>| {
            ResultSource::Call(result.map(|plan| {
                SelectedPortHomeTerminal::try_new(plan).unwrap_or_else(|_| {
                    unreachable!("a completed command has no deferred table effect")
                })
            }))
        };
        let retire_source = |result, source: OwnedTerm| {
            let incident =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))).err();
            (result, incident, None)
        };
        let (mut preparation, return_role, source) = match call {
            call @ (Call::CommandSource { .. } | Call::BangCommandSource { .. }) => {
                let bang = matches!(&call, Call::BangCommandSource { .. });
                let (data, policy, return_role) = match call {
                    Call::CommandSource {
                        data,
                        policy,
                        return_role,
                    }
                    | Call::BangCommandSource {
                        data,
                        policy,
                        return_role,
                    } => (data, policy, return_role),
                    _ => unreachable!("qualified original command source"),
                };
                let restore = |data| {
                    if bang {
                        Call::BangCommandSource {
                            data,
                            policy,
                            return_role,
                        }
                    } else {
                        Call::CommandSource {
                            data,
                            policy,
                            return_role,
                        }
                    }
                };

                if !self.io.port_table.is_port_open(port).unwrap_or(false) {
                    return Ok(retire_source(terminal(Err(Error::Badarg)), data));
                }
                if policy.force {
                    return Ok(retire_source(terminal(Err(Error::Notsup)), data));
                }
                // Both command entry points preserve busy-before-iodata order.
                match self
                    .io
                    .port_table
                    .prepare_port_send_busy(port, policy.nosuspend)
                {
                    Ok(dreamvm_port::SelectedPortSendBusyAdmission::NotBusy) => {}
                    Ok(dreamvm_port::SelectedPortSendBusyAdmission::NoSuspend) => {
                        return Ok(retire_source(terminal(Ok(Plan::Bool(false))), data));
                    }
                    Ok(dreamvm_port::SelectedPortSendBusyAdmission::Drain(wait)) => {
                        let wait = dreamvm_node_substrate::selected_port_home::SelectedPortSendBusyWait::Drain(wait);
                        if bang {
                            return Ok(retire_source(ResultSource::BusySend(wait), data));
                        }
                        return Ok((
                            ResultSource::BusyCommand {
                                wait,
                                call: Box::new(restore(data)),
                            },
                            None,
                            None,
                        ));
                    }
                    Err(_) => return Err(restore(data)),
                }
                let classic = match self.io.port_table.classic_driver_delivery_route(port) {
                    Ok(route) => route.is_some(),
                    Err(_) => return Ok(retire_source(terminal(Err(Error::Badarg)), data)),
                };
                if !classic
                    && !self
                        .io
                        .port_table
                        .selected_flat_command_callback_available(port)
                {
                    return Ok(retire_source(terminal(Err(Error::Badarg)), data));
                }
                // The table selects actual UDP flat or TCP outputv grammar
                // from the same canonical source. Other drivers remain flat.
                let decoded = if classic {
                    Vec::new()
                } else {
                    match dreamvm_port::decode_owned_port_iodata(data.clone()) {
                        Ok(decoded) => decoded,
                        Err(Error::SystemLimit) => return Err(restore(data)),
                        Err(_error) if bang => {
                            return self.settle_original_home_port_bang(
                                port,
                                caller,
                                dreamvm_port::ResidentPortBang::BadSignal,
                                Some(data),
                                policy,
                            );
                        }
                        Err(error) => return Ok(retire_source(terminal(Err(error)), data)),
                    }
                };
                match self.io.port_table.classic_driver_delivery_route(port) {
                    Ok(Some(_)) => {
                        let has_port_trace = self
                            .env
                            .vm_registries
                            .active_port_trace_sessions
                            .load(std::sync::atomic::Ordering::Acquire)
                            != 0;
                        let command = match self
                            .io
                            .port_table
                            .prepare_classic_driver_command_owned_with_trace(
                                port,
                                data.clone(),
                                has_port_trace,
                            ) {
                            Ok(command) => command,
                            Err(Error::SystemLimit) => return Err(restore(data)),
                            Err(_error) if bang => {
                                return self.settle_original_home_port_bang(
                                    port,
                                    caller,
                                    dreamvm_port::ResidentPortBang::BadSignal,
                                    Some(data),
                                    policy,
                                );
                            }
                            Err(error) => return Ok(retire_source(terminal(Err(error)), data)),
                        };
                        let preparation = ClassicDatagramPreparation::new(
                            command,
                            self.io.port_table.identity_domain().clone(),
                        );
                        // OTP io.c traces flat output before the driver decodes
                        // its caller envelope, including truncated commands.
                        // Restore this exact prepared source to the Home head
                        // so queued In and input callbacks complete before driver entry.
                        let needs_input = has_port_trace
                            && (preparation.flat_receive_command_bytes().is_some()
                                || preparation.outputv_receive_command().is_some())
                            && {
                                let sessions = self
                                    .env
                                    .vm_registries
                                    .trace
                                    .read()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                let identity =
                                    dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(
                                        port,
                                        self.io.port_table.identity_domain(),
                                    )
                                    .expect("the original classic table seat qualified this Port");
                                sessions.has_selected_port_control_trace(
                                    &identity,
                                    self.io.port_table.identity_domain(),
                                )
                            };
                        if needs_input {
                            return Err(Call::DatagramPreparing {
                                preparation,
                                return_role,
                                source: data,
                            });
                        }
                        (preparation, return_role, data)
                    }
                    Ok(None) => {
                        let _attribution = super::ProcessSlotAttributionGuard::install(
                            &self.async_bif_vm_state,
                            caller,
                        );
                        let driver = match self
                            .io
                            .port_table
                            .prepare_flat_port_command(port, &decoded, policy, bang)
                        {
                            Ok(Some(driver)) => driver,
                            Ok(None) => {
                                return Ok(retire_source(terminal(Ok(Plan::Bool(false))), data));
                            }
                            Err(dreamvm_port::ResidentPortCommandError::SystemLimit) => {
                                return Err(restore(data));
                            }
                            Err(dreamvm_port::ResidentPortCommandError::Notsup) => {
                                return Ok(retire_source(terminal(Err(Error::Notsup)), data));
                            }
                            Err(dreamvm_port::ResidentPortCommandError::Badarg) => {
                                return Ok(retire_source(terminal(Err(Error::Badarg)), data));
                            }
                        };
                        // Restore the SAME pre-effect input even without tracing.
                        // The next Home turn admits RECEIVE, then executes this
                        // exact dormant worker or original flat driver bytes.
                        return Err(Call::FlatCommandPreparing {
                            driver,
                            bytes: decoded,
                            policy,
                            return_role,
                            source: data,
                        });
                    }
                    Err(_) => return Ok(retire_source(terminal(Err(Error::Badarg)), data)),
                }
            }
            call @ Call::FlatCommandPreparing { .. } => {
                return self.settle_original_home_flat_command(port, caller, execution, call);
            }
            Call::DatagramPreparing {
                preparation,
                return_role,
                source,
            } => (preparation, return_role, source),
            call => return Err(call),
        };
        macro_rules! retry {
            ($preparation:expr) => {
                Call::DatagramPreparing {
                    preparation: $preparation,
                    return_role,
                    source,
                }
            };
        }
        const HOME_CALLER_TAG_STEP_BUDGET: usize = 64;
        const HOME_CALLER_TAG_BYTE_BUDGET: usize = 4_096;
        let mut tag_ready = false;
        for _ in 0..HOME_CALLER_TAG_STEP_BUDGET {
            match preparation.advance(HOME_CALLER_TAG_BYTE_BUDGET) {
                Progress::Retry { .. } => return Err(retry!(preparation)),
                Progress::Pending { .. } => {}
                Progress::Effect { .. } => {
                    use dreamvm_etf::{
                        SelectedEtfDecodeEffect as Effect,
                        SelectedEtfDecodeEffectResolution as Resolution,
                    };
                    let resolution = match preparation
                        .effect()
                        .expect("one original pending decode effect")
                    {
                        Effect::Atom { atom, .. } => {
                            if self.atom_table().intern(atom.as_str()).is_err() {
                                return Err(retry!(preparation));
                            }
                            Resolution::Accepted
                        }
                        Effect::Export {
                            module,
                            function,
                            arity,
                            ..
                        } => {
                            if let Some(exports) = self.kernel.state().export_lookup() {
                                exports.stage_etf_export_entries(&[(
                                    module.clone(),
                                    function.clone(),
                                    *arity,
                                )]);
                            }
                            Resolution::Accepted
                        }
                        Effect::RecoverMagic { .. } => Resolution::Recovered(None),
                    };
                    preparation.resolve_effect(resolution);
                }
                Progress::Ready { .. } => {
                    tag_ready = true;
                    break;
                }
            }
        }
        if !tag_ready {
            return Err(retry!(preparation));
        }
        if preparation.prepare_payload().is_err() {
            return Err(retry!(preparation));
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return Err(retry!(preparation));
        };
        let activity = match preparation
            .activity_source()
            .expect("canonical classic driver has original profile source")
            .reserve()
        {
            Ok(activity) => activity,
            Err(()) => return Err(retry!(preparation)),
        };
        let deliveries = match self.io.port_table.classic_driver_delivery_route(port) {
            Ok(Some(deliveries)) => deliveries,
            _ => return Ok(retire_source(terminal(Err(Error::Badarg)), source)),
        };
        let notice = if let Some(tag) = preparation.caller_tag() {
            match deliveries.prepare_inet_reply_notice(
                caller.clone(),
                port.clone(),
                Arc::clone(tag),
            ) {
                Ok(notice) => Some(notice),
                Err(_) => return Err(retry!(preparation)),
            }
        } else {
            None
        };
        let result = match return_role {
            dreamvm_port::ResidentPortReturnRole::True => Plan::Bool(true),
            dreamvm_port::ResidentPortReturnRole::False => Plan::Bool(false),
            dreamvm_port::ResidentPortReturnRole::Argument(ordinal) => Plan::Argument(ordinal),
            dreamvm_port::ResidentPortReturnRole::Atom => {
                unreachable!("raw classic driver has no lower fixed-atom return")
            }
        };
        let callback = crate::classic_datagram::prepare_classic_datagram_callback(
            preparation,
            notice,
            activity,
            &runtime,
            self.host_op_sender(),
            port.clone(),
        );
        let incident =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback.commit())).err();
        let (result, later, _) = retire_source(terminal(Ok(result)), source);
        let incident = match (incident, later) {
            (None, later) => later,
            (Some(first), None) => Some(first),
            (Some(first), Some(later)) => {
                crate::host_attachment::retire_panic_contained(later);
                Some(first)
            }
        };
        Ok((result, incident, None))
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original Home observation"
    )]
    fn settle_original_home_port_observation(
        &mut self,
        port: &DreamPort,
        actor: &DreamPid,
        call: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
        completion: &dreamvm_node_substrate::selected_port_home::SelectedPortHomeDestination,
    ) -> Result<
        SelectedPortHomeExitSettlement,
        dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    > {
        use crate::process_kernel::retain_first_panic;
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall as Call, SelectedPortHomeResult as ResultSource,
            SelectedPortHomeTerminal,
        };
        use dreamvm_port::{
            ResidentPortCall, ResidentPortCallError as Error, ResidentPortSettlementPlan as Plan,
        };
        let terminal = |plan| {
            ResultSource::Call(Ok(SelectedPortHomeTerminal::try_new(plan).unwrap_or_else(
                |_| unreachable!("an observed Home result has no deferred effect"),
            )))
        };
        if matches!(&call, Call::Call(ResidentPortCall::Link { .. })) {
            let mut prepared = match self.io.port_table.prepare_port_link(port, actor) {
                Ok(Some(prepared)) => prepared,
                Ok(None) => return Ok((ResultSource::Call(Err(Error::NoProc)), None, None)),
                Err(dreamvm_port::PortIdentityError::Storage) => return Err(call),
                Err(_) => return Ok((ResultSource::Call(Err(Error::Badarg)), None, None)),
            };
            let sessions = self
                .env
                .vm_registries
                .trace_write();
            // Prepare before commit, but use the actual insertion outcome:
            // another original producer may already hold its own graph credit.
            let mut trace = match self.kernel.prepare_port_process_trace(
                prepared.table_for_traces(),
                &sessions,
                port,
                &Atom::known("getting_linked"),
                actor,
                self.id.0,
            ) {
                Ok(trace) => Some(trace),
                Err(source) => {
                    drop(sessions);
                    drop(prepared);
                    if let Some(source) = source
                        && let Err(incident) = source.retire()
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(call);
                }
            };
            let mut original = Some(prepared);
            let committed = completion.with_port_link_publication(|| {
                original
                    .take()
                    .expect("the admitted callback owns its reservation")
                    .commit()
            });
            // Closing rejects before endpoint insertion. Retire the unused
            // reservation and target event only after the PID guards end.
            drop(original);
            drop(sessions);
            if committed != Some(true) {
                let incident = trace.take().and_then(|trace| trace.retire().err());
                return Ok((terminal(Plan::Bool(true)), incident, None));
            }
            let mut incident = None;
            if let Some(trace) = &mut trace
                && trace.is_builtin()
            {
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        trace.publish_builtin(&mut self.kernel, &mut self.io.port_table)
                    }))
                    .and_then(|result| result),
                    &mut incident,
                );
            }
            if trace.as_ref().is_some_and(|trace| trace.is_builtin()) {
                retain_first_panic(
                    trace.take().expect("one builtin link event").retire(),
                    &mut incident,
                );
            }
            return Ok((terminal(Plan::Bool(true)), incident, trace));
        }
        if matches!(&call, Call::Call(ResidentPortCall::Unlink { .. })) {
            let mut prepared = match self.io.port_table.prepare_port_unlink(port, actor) {
                Ok(prepared) => prepared,
                Err(dreamvm_port::PortIdentityError::Storage) => return Err(call),
                Err(_) => return Ok((ResultSource::Call(Err(Error::Badarg)), None, None)),
            };
            let sessions = self
                .env
                .vm_registries
                .trace_write();
            let domain = prepared.table_for_traces().identity_domain().clone();
            let identity =
                dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, &domain)
                    .expect("the original Home unlink qualifies its Port");
            let mut trace = if prepared.removes_link()
                && sessions.has_selected_port_trace(&identity, &domain)
            {
                match self.kernel.prepare_port_process_trace(
                    prepared.table_for_traces(),
                    &sessions,
                    port,
                    &Atom::known("getting_unlinked"),
                    actor,
                    self.id.0,
                ) {
                    Ok(trace) => Some(trace),
                    Err(source) => {
                        drop(sessions);
                        drop(prepared);
                        if let Some(source) = source
                            && let Err(incident) = source.retire()
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        return Err(call);
                    }
                }
            } else {
                None
            };
            let committed = prepared.commit_canonical();
            drop(sessions);
            let (_, sources) = committed.finish_callbacks();
            let mut incident = sources.retire().err();
            if let Some(trace) = &mut trace
                && trace.is_builtin()
            {
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        trace.publish_builtin(&mut self.kernel, &mut self.io.port_table)
                    }))
                    .and_then(|result| result),
                    &mut incident,
                );
            }
            if trace.as_ref().is_some_and(|trace| trace.is_builtin()) {
                retain_first_panic(
                    trace.take().expect("one builtin unlink event").retire(),
                    &mut incident,
                );
            }
            return Ok((terminal(Plan::Bool(true)), incident, trace));
        }
        let activity = match self.io.port_table.prepare_port_info_activity(port) {
            Ok(activity) => activity,
            Err(dreamvm_port::PortIdentityError::Storage) => return Err(call),
            Err(_) => return Ok((ResultSource::Call(Err(Error::Badarg)), None, None)),
        };
        let plan = match &call {
            Call::InfoInvalidItem => {
                if activity.is_none() {
                    Plan::Atom(Atom::known("undefined"))
                } else {
                    Plan::Atom(Atom::known("badarg"))
                }
            }
            Call::Call(ResidentPortCall::Info { item, .. }) => {
                let name = self.kernel.services.name_of_port(port);
                match self
                    .io
                    .port_table
                    .selected_port_info_plan(port, *item, name)
                {
                    Ok(plan) => Plan::Build(plan),
                    Err(dreamvm_port::PortIdentityError::Storage) => return Err(call),
                    Err(_) => return Ok((ResultSource::Call(Err(Error::Badarg)), None, None)),
                }
            }
            Call::Call(ResidentPortCall::GetData { .. }) => {
                match self.io.port_table.selected_port_data_plan(port) {
                    Ok(Some(plan)) => Plan::Build(plan),
                    Ok(None) => return Ok((ResultSource::Call(Err(Error::Badarg)), None, None)),
                    Err(dreamvm_port::PortIdentityError::Storage) => return Err(call),
                    Err(_) => return Ok((ResultSource::Call(Err(Error::Badarg)), None, None)),
                }
            }
            _ => return Err(call),
        };
        // Activation and inactive token retirement are independent. No table
        // snapshot loan remains, and the immutable result source stays retained.
        let mut incident = None;
        if let Some(activity) = activity {
            if let Err(first) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| activity.activate()))
            {
                incident = Some(first);
            }
            if let Err(later) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            {
                if incident.is_none() {
                    incident = Some(later);
                } else {
                    crate::host_attachment::retire_panic_contained(later);
                }
            }
        }
        Ok((terminal(plan), incident, None))
    }

    #[allow(
        clippy::result_large_err,
        reason = "admission refusal returns the unchanged original monitor"
    )]
    fn settle_original_home_port_monitor(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        call: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    ) -> Result<
        (
            dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult,
            Option<Box<dyn std::any::Any + Send>>,
        ),
        dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall,
    > {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall as Call, SelectedPortHomeResult as ResultSource,
            SelectedPortHomeTerminal,
        };
        use dreamvm_port::{PortIdentityError as Error, ResidentPortSettlementPlan as Plan};
        match call {
            Call::Monitor {
                reference,
                registered_name,
            } => {
                let live = self
                    .io
                    .port_table
                    .selected_port_home(port)
                    .expect("original monitor has its exact domain")
                    .is_some();
                if live {
                    let target = match self
                        .io
                        .port_table
                        .prepare_port_monitor(port, caller, &reference)
                    {
                        Ok(Some(target)) => target,
                        Ok(None) => {
                            unreachable!("canonical Live membership retains its original home seat")
                        }
                        Err(Error::Storage) => {
                            return Err(Call::Monitor {
                                reference,
                                registered_name,
                            });
                        }
                        Err(failure) => {
                            panic!("original monitor carries exact VM identities: {failure:?}")
                        }
                    };
                    target.commit(dreamvm_port::PortMonitor {
                        mref: reference.clone(),
                        observer: caller.clone(),
                        name: registered_name,
                    });
                } else {
                    let object = match &registered_name {
                        Some(name) => dreamvm_port::PortDownObject::Name(name.clone()),
                        None => dreamvm_port::PortDownObject::Handle(port.clone()),
                    };
                    let pending = match self.io.port_table.prepare_port_monitor_noproc(
                        caller.clone(),
                        reference.clone(),
                        object,
                    ) {
                        Ok(pending) => pending,
                        Err(Error::Storage) => {
                            return Err(Call::Monitor {
                                reference,
                                registered_name,
                            });
                        }
                        Err(failure) => panic!(
                            "original absent monitor carries exact VM identities: {failure:?}"
                        ),
                    };
                    pending.commit();
                }
                let terminal = SelectedPortHomeTerminal::try_new(Plan::Ref(reference))
                    .unwrap_or_else(|_| {
                        unreachable!("monitor acknowledgment has no callback effect")
                    });
                Ok((ResultSource::Call(Ok(terminal)), None))
            }
            Call::Demonitor { reference, options } => {
                let prepared = match self.io.port_table.prepare_port_demonitor_for_observer(
                    port,
                    caller,
                    &reference,
                    options.flush,
                ) {
                    Ok(prepared) => prepared,
                    Err(Error::Storage) => return Err(Call::Demonitor { reference, options }),
                    Err(failure) => {
                        panic!("original demonitor carries exact VM identities: {failure:?}")
                    }
                };
                let was_active = prepared.was_active();
                let incident = prepared.commit().and_then(|down| down.retire().err());
                Ok((
                    ResultSource::Demonitor {
                        reference,
                        options,
                        was_active,
                    },
                    incident,
                ))
            }
            call => Err(call),
        }
    }

    fn apply_original_home_port_trace(
        &mut self,
        mut frame: dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame,
    ) {
        use dreamvm_port::SelectedTracePortBatchError as Failure;
        if !frame.domain.same_vm(self.io.port_table.identity_domain())
            || !self
                .io
                .port_table
                .accepts_original_port_home(&frame.port)
                .unwrap_or(false)
        {
            if let Err(incident) = frame.retire(false) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            panic!("original trace frame requires its exact VM and Port home");
        }
        let payload = frame
            .payload
            .take()
            .expect("one original encoded trace payload");
        let mut payloads = Vec::new();
        if payloads.try_reserve_exact(1).is_err() {
            frame.payload = Some(payload);
            self.kernel.retain_pending_port_trace(frame);
            self.arm_selected_native_continuation_retry();
            return;
        }
        payloads.push((frame.port.clone(), payload));
        let mut batch = match self
            .io
            .port_table
            .prepare_selected_trace_port_batch(payloads)
        {
            Ok(batch) => batch,
            Err((failure, mut sources)) => {
                frame.payload = Some(sources.pop().expect("one original frame source").1);
                if failure == Failure::Storage {
                    self.kernel.retain_pending_port_trace(frame);
                    self.arm_selected_native_continuation_retry();
                } else if let Err(incident) = frame.retire(false) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return;
            }
        };
        let mut outcome = batch
            .commit_next_contained(&mut self.io.port_table)
            .expect("one original trace route commits once");
        // The table loan ends before source and incident retirement. The actual
        // accepted queue disposition survives receiver wake incidents.
        let delivered = outcome.delivered;
        let activation_incident = outcome.incidents[0].take();
        let wake_incident = outcome.incidents[1].take();
        let frame_retirement = frame.retire(delivered);
        let outcome_retirement = outcome.retire();
        let batch_drop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(batch)));
        for incident in [
            activation_incident,
            wake_incident,
            frame_retirement.err(),
            outcome_retirement.err(),
            batch_drop.err(),
        ]
        .into_iter()
        .flatten()
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    fn apply_original_home_port_trace_mutation(
        &mut self,
        mut source: dreamvm_node_substrate::selected_port_trace_mutation::SelectedPortTraceMutation,
    ) {
        use dreamvm_error::SelectedTraceChangeOutcome as Outcome;
        let settlement = if source.domain.same_vm(self.io.port_table.identity_domain()) {
            self.kernel.advance_original_home_port_trace_change(
                &self.io.port_table,
                &source.actor.clone(),
                source.request_mut(),
            )
        } else {
            Some((Outcome::Badarg, None))
        };
        let Some((outcome, incident)) = settlement else {
            self.kernel.retain_pending_port_trace_mutation(source);
            self.arm_selected_native_continuation_retry();
            return;
        };
        let retirement = source.into_request().finish(outcome);
        for incident in [incident, retirement.err()].into_iter().flatten() {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    pub(super) fn apply_original_home_port_request(
        &mut self,
        request: dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest,
    ) {
        // ConnectAwait retains the original grant and lifecycle in that SAME
        // head. Its final consumer withdraws the complete header exactly once.
        let mut input = if matches!(
            &request.call,
            dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall::ConnectAwait { .. }
        ) {
            None
        } else {
            self.kernel.take_ready_port_receive_input(&request.port)
        };
        if input.is_none() {
            let prepared = self.prepare_original_home_port_receive(&request).and_then(|input| {
                if matches!(&request.call, dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall::Control { .. })
                    && self.io.port_table.selected_control_callback_available(&request.port).unwrap_or(false)
                {
                    self.kernel.prepare_port_control_send_input(
                        &mut self.io.port_table, &request.port, request.completion.pid(), input,
                    )
                } else { Ok(input) }
            });
            match prepared {
                Ok(Some(trace)) => {
                    self.kernel.retain_port_receive_input(trace, request);
                    self.arm_selected_native_continuation_retry();
                    return;
                }
                Ok(None) => {}
                Err(trace) => {
                    if let Some(trace) = trace
                        && let Err(incident) = trace.retire()
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    self.kernel.retain_pending_port_home(request);
                    self.arm_selected_native_continuation_retry();
                    return;
                }
            }
        }
        let effect = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.apply_original_home_port_request_after_input(request, &mut input)
        }));
        let mut first = effect.err();
        if let Some(input) = input {
            crate::process_kernel::retain_first_panic(
                self.kernel.finish_port_receive_input(input),
                &mut first,
            );
        }
        if let Some(incident) = first {
            std::panic::resume_unwind(incident);
        }
    }

    // This is the actual callback-input shape, not the original bang message or
    // a flattened substitute for an outputv vector. TCP commands and target-
    // granted BIF connect retain their separate callback-admission boundaries.
    fn prepare_original_home_port_receive(
        &mut self,
        request: &dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest,
    ) -> Result<
        Option<crate::process_kernel::PreparedSelectedPortCloseTrace>,
        Option<crate::process_kernel::PreparedSelectedPortCloseTrace>,
    > {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall as Call, SelectedPortHomeDestination,
        };
        use dreamvm_port::{ResidentPortBang as Bang, ResidentPortCall};
        enum Input<'a> {
            Close,
            Connect(DreamPid),
            Control(u32, Vec<u8>),
            FlatCommand(Vec<u8>),
            VectorCommand(&'a [dreamvm_term::RetainedBinaryRange]),
        }
        if request
            .port
            .local_parts(self.io.port_table.identity_domain())
            .is_none()
        {
            return Ok(None);
        }
        if !self
            .io
            .port_table
            .is_port_open(&request.port)
            .unwrap_or(false)
        {
            return Ok(None);
        }
        let identity = dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(
            &request.port,
            self.io.port_table.identity_domain(),
        )
        .ok_or(None)?;
        let has_trace = if self
            .env
            .vm_registries
            .active_port_trace_sessions
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
        {
            false
        } else {
            let sessions = self
                .env
                .vm_registries
                .trace
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(request.call, Call::Call(ResidentPortCall::Connect { .. })) {
                sessions.has_selected_port_schedule_trace(
                    &identity,
                    self.io.port_table.identity_domain(),
                )
            } else if matches!(
                request.call,
                Call::Control { .. }
                    | Call::FlatCommandPreparing { .. }
                    | Call::DatagramPreparing { .. }
                    | Call::Call(ResidentPortCall::Close { .. } | ResidentPortCall::Exit { .. })
                    | Call::Bang {
                        operation: Bang::Close { .. },
                        ..
                    }
                    | Call::BangConnect { .. }
            ) {
                sessions.has_selected_port_control_trace(
                    &identity,
                    self.io.port_table.identity_domain(),
                )
            } else {
                sessions.has_selected_port_receive_trace(
                    &identity,
                    self.io.port_table.identity_domain(),
                )
            }
        };
        if !has_trace {
            return Ok(None);
        }
        if let Call::Call(ResidentPortCall::Connect { new_owner, .. }) = &request.call {
            if new_owner
                .local_parts(self.io.port_table.identity_domain())
                .is_none()
            {
                return Ok(None);
            }
            return self
                .kernel
                .prepare_port_queued_input(&mut self.io.port_table, &request.port, None, self.id.0)
                .map(Some);
        }
        let (caller, input) = match &request.call {
            Call::Call(ResidentPortCall::Close { .. }) => {
                (request.completion.pid().clone(), Input::Close)
            }
            Call::Call(ResidentPortCall::Exit { .. }) => {
                if let SelectedPortHomeDestination::OwnerExit { subject, .. } = &request.completion
                    && !self.io.port_table.port_linked_to(&request.port, subject)
                {
                    return Ok(None);
                }
                (request.completion.pid().clone(), Input::Close)
            }
            Call::Bang {
                operation: Bang::Close { connected },
                ..
            } => {
                if self
                    .io
                    .port_table
                    .owner_snapshot(&request.port)
                    .ok()
                    .flatten()
                    .as_ref()
                    != Some(connected)
                {
                    return Ok(None);
                }
                (connected.clone(), Input::Close)
            }
            Call::BangConnect {
                connected,
                new_owner,
            } => {
                if new_owner
                    .local_parts(self.io.port_table.identity_domain())
                    .is_none()
                    || self
                        .io
                        .port_table
                        .owner_snapshot(&request.port)
                        .ok()
                        .flatten()
                        .as_ref()
                        != Some(connected)
                {
                    return Ok(None);
                }
                (connected.clone(), Input::Connect(new_owner.clone()))
            }
            Call::FlatCommandPreparing { bytes, .. } => {
                let mut copy = Vec::new();
                copy.try_reserve_exact(bytes.len()).map_err(|_| None)?;
                copy.extend_from_slice(bytes);
                (request.completion.pid().clone(), Input::FlatCommand(copy))
            }
            Call::DatagramPreparing { preparation, .. } => {
                if let Some((_bytes, windows)) = preparation.outputv_receive_command() {
                    (
                        request.completion.pid().clone(),
                        Input::VectorCommand(windows),
                    )
                } else {
                    let Some(bytes) = preparation.flat_receive_command_bytes() else {
                        return Ok(None);
                    };
                    let mut copy = Vec::new();
                    copy.try_reserve_exact(bytes.len()).map_err(|_| None)?;
                    copy.extend_from_slice(bytes);
                    (request.completion.pid().clone(), Input::FlatCommand(copy))
                }
            }
            Call::Control { operation, data } => {
                if !self
                    .io
                    .port_table
                    .selected_control_callback_available(&request.port)
                    .unwrap_or(false)
                {
                    return Ok(None);
                }
                let mut copy = Vec::new();
                copy.try_reserve_exact(data.len()).map_err(|_| None)?;
                copy.extend_from_slice(data);
                (
                    request.completion.pid().clone(),
                    Input::Control(*operation, copy),
                )
            }
            _ => return Ok(None),
        };
        // OTP erl_trace.c trace_port_session_receive builds this message before
        // calling the driver: {Caller,close}, {Caller,{connect,Pid}}, or
        // {Caller,{control,{UnsignedCommand,Binary}}}.
        let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
            let caller = builder.pid(caller)?;
            let payload = match input {
                Input::Close => builder.atom(Atom::known("close"))?,
                Input::Connect(owner) => {
                    let tag = builder.atom(Atom::known("connect"))?;
                    let owner = builder.pid(owner)?;
                    builder.tuple(&[tag, owner])?
                }
                Input::VectorCommand(vector) => {
                    let tag = builder.atom(Atom::known("command"))?;
                    let mut list = builder.nil()?;
                    for range in vector.iter().rev() {
                        let part = builder.retained_binary_range(range)?;
                        list = builder.cons(part, list)?;
                    }
                    builder.tuple(&[tag, list])?
                }
                Input::FlatCommand(data) => {
                    let tag = builder.atom(Atom::known("command"))?;
                    let data = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(data))?;
                    builder.tuple(&[tag, data])?
                }
                Input::Control(operation, data) => {
                    let tag = builder.atom(Atom::known("control"))?;
                    let operation = builder.unsigned_integer(u64::from(operation))?;
                    let data = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(data))?;
                    let value = builder.tuple(&[operation, data])?;
                    builder.tuple(&[tag, value])?
                }
            };
            let message = builder.tuple(&[caller, payload])?;
            builder.select_result(message)
        })
        .map_err(|_| None)?;
        let atoms = self.kernel.state().atom_table();
        let message = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            self.kernel.state().term_domain_lease(),
            Vec::new(),
            plan,
            |atom: Atom| atoms.intern(atom.as_str()),
        ) {
            Ok((message, retirement_incident)) => {
                if retirement_incident {
                    tracing::error!(target: "dreamvm_sched::port_receive", "input build retirement contained an incident");
                }
                message
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop((owned, plan))))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(None);
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                return Err(None);
            }
        };
        let prepared = if matches!(
            request.call,
            Call::Control { .. }
                | Call::FlatCommandPreparing { .. }
                | Call::DatagramPreparing { .. }
                | Call::Call(ResidentPortCall::Close { .. } | ResidentPortCall::Exit { .. })
                | Call::Bang {
                    operation: Bang::Close { .. },
                    ..
                }
                | Call::BangConnect { .. }
        ) {
            if matches!(
                request.call,
                Call::FlatCommandPreparing { .. } | Call::DatagramPreparing { .. }
            ) {
                self.kernel.prepare_port_command_input(
                    &mut self.io.port_table,
                    &request.port,
                    Some(&message),
                    self.id.0,
                    request.command_execution,
                )
            } else {
                self.kernel.prepare_port_control_input(
                    &mut self.io.port_table,
                    &request.port,
                    &message,
                    self.id.0,
                )
            }
        } else {
            self.kernel.prepare_port_receive_input(
                &mut self.io.port_table,
                &request.port,
                &message,
                self.id.0,
            )
        };
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(message)))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        prepared.map(Some)
    }

    fn complete_original_home_port_input(
        &mut self,
        completion: dreamvm_node_substrate::selected_port_home::SelectedPortHomeDestination,
        result: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCompletion,
        input: &mut Option<crate::process_kernel::PreparedSelectedPortCloseTrace>,
        trace: Option<crate::process_kernel::PreparedSelectedPortCloseTrace>,
    ) {
        let trace =
            crate::process_kernel::ProcessKernel::join_port_receive_completion(input.take(), trace);
        if let Some(trace) = trace {
            self.kernel
                .retain_selected_port_close_trace(trace, completion, result);
            self.arm_selected_native_continuation_retry();
            return;
        }
        if let Err(rejected) = completion.send_recovering(
            dreamvm_node_substrate::ResidentHostOp::PortHomeCompleted(result),
        ) {
            rejected.into_op().reject_process_gone();
        }
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(completion)))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    fn apply_original_home_port_request_after_input(
        &mut self,
        request: dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest,
        input: &mut Option<crate::process_kernel::PreparedSelectedPortCloseTrace>,
    ) {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall, SelectedPortHomeCompletion, SelectedPortHomeDestination,
        };
        if !self
            .io
            .port_table
            .accepts_original_port_home(&request.port)
            .unwrap_or(false)
        {
            if let Err(incident) = request.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            panic!("admitted Port source must reach its original table Home");
        }
        if let SelectedPortHomeDestination::OwnerExit { receipt, .. } = &request.completion {
            receipt.0.bind_target(self.io.port_table.data_notify());
        }
        if let SelectedPortHomeDestination::OwnerExit { subject, .. } = &request.completion
            && matches!(
                &request.call,
                SelectedPortHomeCall::Call(dreamvm_port::ResidentPortCall::Exit { .. })
            )
        {
            let linked = self.io.port_table.port_linked_to(&request.port, subject);
            let normal = matches!(&request.call,
                SelectedPortHomeCall::Call(dreamvm_port::ResidentPortCall::Exit { reason, .. })
                    if reason.as_portable_atom().is_some_and(|atom| atom.as_str() == "normal"));
            // OTP io.c:erts_deliver_port_exit ignores normal broken-link exits
            // from a process other than the current connected owner. Bang
            // connect changes that owner without adding an endpoint.
            let ignored_normal = normal
                && self
                    .io
                    .port_table
                    .owner_snapshot(&request.port)
                    .ok()
                    .flatten()
                    .as_ref()
                    != Some(subject);
            if !linked || ignored_normal {
                if linked {
                    self.io
                        .port_table
                        .withdraw_port_exit_link(&request.port, subject);
                }
                if let Err(incident) = request.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return;
            }
        }
        let dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
            command_execution,
            port,
            resume_ip,
            call,
            completion,
        } = request;
        let call = match call {
            call @ (SelectedPortHomeCall::Monitor { .. }
            | SelectedPortHomeCall::Demonitor { .. }) => {
                let ack_batch = if matches!(&call, SelectedPortHomeCall::Demonitor { .. })
                    && matches!(&completion, SelectedPortHomeDestination::Caller(_))
                {
                    match dreamvm_resources::cross_sched::PreparedOwnedBatch::try_with_capacity(1) {
                        Ok(batch) => Some(batch),
                        Err(_) => {
                            self.kernel.retain_pending_port_home(
                                dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
            command_execution,
                                    port, resume_ip, call, completion,
                                });
                            self.arm_selected_native_continuation_retry();
                            return;
                        }
                    }
                } else {
                    None
                };
                match self.settle_original_home_port_monitor(&port, completion.pid(), call) {
                    Err(call) => {
                        self.kernel.retain_pending_port_home(
                            dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                                command_execution,
                                port,
                                resume_ip,
                                call,
                                completion,
                            },
                        );
                        self.arm_selected_native_continuation_retry();
                    }
                    Ok((result, incident)) => {
                        if let (Some(mut batch),
                            dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult::Demonitor {
                                reference, options, was_active,
                            }) = (ack_batch, &result)
                        {
                            let caller = completion.pid().clone();
                            let ack = CrossSchedSignal::SelectedPortDemonitorAck(
                                dreamvm_resources::cross_sched::SelectedPortDemonitorAck::new(
                                    caller.clone(), port, reference.clone(), resume_ip,
                                    options.flush, options.info, *was_active, incident,
                                ));
                            batch.push_prepared(ack);
                            if self.kernel.contains_resident(&caller) {
                                if let Err(batch) = self.io.sched_inbox_tx.commit_prepared(batch) {
                                    drop(batch);
                                }
                                self.io.sched_inbox_notify.notify_one();
                            } else if let Some(home) = self.kernel.state().coordination_owner_home(&caller) {
                                if let Err(batch) = self.kernel.state().route_prepared_control_to_home(home, batch) {
                                    drop(batch);
                                }
                            } else { drop(batch); }
                            return;
                        }
                        let result = SelectedPortHomeCompletion {
                            port,
                            resume_ip,
                            result,
                            incident:
                                crate::process_kernel::ProcessKernel::port_receive_input_incident(
                                    input, incident,
                                ),
                        };
                        self.complete_original_home_port_input(completion, result, input, None);
                    }
                }
                return;
            }
            call @ (SelectedPortHomeCall::InfoInvalidItem
            | SelectedPortHomeCall::Call(
                dreamvm_port::ResidentPortCall::Info { .. }
                | dreamvm_port::ResidentPortCall::GetData { .. }
                | dreamvm_port::ResidentPortCall::Link { .. }
                | dreamvm_port::ResidentPortCall::Unlink { .. },
            )) => {
                match self.settle_original_home_port_observation(
                    &port,
                    completion.pid(),
                    call,
                    &completion,
                ) {
                    Err(call) => {
                        self.kernel.retain_pending_port_home(
                            dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                                command_execution,
                                port,
                                resume_ip,
                                call,
                                completion,
                            },
                        );
                        self.arm_selected_native_continuation_retry();
                    }
                    Ok((result, incident, trace)) => {
                        let result = SelectedPortHomeCompletion {
                            port,
                            resume_ip,
                            result,
                            incident:
                                crate::process_kernel::ProcessKernel::port_receive_input_incident(
                                    input, incident,
                                ),
                        };
                        if let Some(trace) = trace {
                            self.complete_original_home_port_input(
                                completion,
                                result,
                                input,
                                Some(trace),
                            );
                            self.arm_selected_native_continuation_retry();
                            return;
                        }
                        self.complete_original_home_port_input(completion, result, input, None);
                    }
                }
                return;
            }
            SelectedPortHomeCall::Bang {
                operation,
                data,
                policy,
            } => {
                match self.settle_original_home_port_bang(
                    &port,
                    completion.pid(),
                    operation,
                    data,
                    policy,
                ) {
                    Err(call) => {
                        self.kernel.retain_pending_port_home(
                            dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                                command_execution,
                                port,
                                resume_ip,
                                call,
                                completion,
                            },
                        );
                        self.arm_selected_native_continuation_retry();
                    }
                    Ok((result, incident, trace)) => {
                        let result = SelectedPortHomeCompletion {
                            port,
                            resume_ip,
                            result,
                            incident:
                                crate::process_kernel::ProcessKernel::port_receive_input_incident(
                                    input, incident,
                                ),
                        };
                        if let Some(trace) = trace {
                            self.complete_original_home_port_input(
                                completion,
                                result,
                                input,
                                Some(trace),
                            );
                            self.arm_selected_native_continuation_retry();
                            return;
                        }
                        self.complete_original_home_port_input(completion, result, input, None);
                    }
                }
                return;
            }
            call @ (SelectedPortHomeCall::CommandSource { .. }
            | SelectedPortHomeCall::BangCommandSource { .. }
            | SelectedPortHomeCall::FlatCommandPreparing { .. }
            | SelectedPortHomeCall::DatagramPreparing { .. }) => {
                match self.settle_original_home_port_command(
                    &port,
                    completion.pid(),
                    command_execution,
                    call,
                ) {
                    Err(call) => {
                        self.kernel.retain_pending_port_home(
                            dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                                command_execution,
                                port,
                                resume_ip,
                                call,
                                completion,
                            },
                        );
                        self.arm_selected_native_continuation_retry();
                    }
                    Ok((result, incident, trace)) => {
                        let result = SelectedPortHomeCompletion {
                            port,
                            resume_ip,
                            result,
                            incident:
                                crate::process_kernel::ProcessKernel::port_receive_input_incident(
                                    input, incident,
                                ),
                        };
                        self.complete_original_home_port_input(completion, result, input, trace);
                    }
                }
                return;
            }
            SelectedPortHomeCall::DatagramConnect {
                mut prepared,
                mut incident,
            } => {
                let polled = if incident.is_some() {
                    None
                } else {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        prepared.poll_host(&self.io.port_table)
                    })) {
                        Ok(std::task::Poll::Pending) => {
                            let incident =
                                crate::process_kernel::ProcessKernel::port_receive_input_incident(
                                    input, incident,
                                );
                            self.kernel.retain_pending_port_home(
                                dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                                    command_execution, port, resume_ip,
                                    call: SelectedPortHomeCall::DatagramConnect { prepared, incident }, completion,
                                },
                            );
                            self.arm_selected_native_continuation_retry();
                            return;
                        }
                        Ok(std::task::Poll::Ready(())) => Some(prepared.take_reply()),
                        Err(payload) => {
                            incident = Some(payload);
                            None
                        }
                    }
                };
                if let Err(later) = prepared.retire() {
                    crate::process_kernel::retain_first_panic(Err(later), &mut incident);
                }
                let result = SelectedPortHomeCompletion {
                    port, resume_ip,
                    result: match polled {
                        Some(reply) => dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult::Control { result: Ok(reply), binary_reply: false },
                        None => dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult::IncidentOnly,
                    },
                    incident: crate::process_kernel::ProcessKernel::port_receive_input_incident(input, incident),
                };
                self.complete_original_home_port_input(completion, result, input, None);
                return;
            }
            SelectedPortHomeCall::ControlAwaitBacking {
                operation,
                result,
                incident,
            } => {
                // This exact original control holds the HostOp cutoff until
                // its admitted first descriptor attempt finishes. Advance its
                // same bank before testing readiness; the unrelated nominated
                // scan and actual reply publication remain behind the cutoff.
                if matches!(
                    operation,
                    0x03f1_a307 | 0x03f1_a31a | 0x03f1_a32a | 0x03f1_a32b
                ) && self
                    .io
                    .port_table
                    .linked_setup_is_pending(&port, operation, &result)
                    && let Some(work) = self.io.port_table.take_classic_operation_cohort(&port)
                {
                    self.drive_original_classic_tcp_cohort(work);
                }
                let ready = self
                    .io
                    .port_table
                    .linked_setup_is_ready(&port, operation, &result);
                if matches!(ready, Ok(false)) {
                    self.kernel.retain_pending_port_home(
                        dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                            command_execution,
                            port,
                            resume_ip,
                            call: SelectedPortHomeCall::ControlAwaitBacking {
                                operation,
                                result,
                                incident,
                            },
                            completion,
                        },
                    );
                    self.arm_selected_native_continuation_retry();
                    return;
                }
                let result = match ready {
                    Ok(true) => Ok(result),
                    Err(error) => {
                        drop(result);
                        Err(error)
                    }
                    Ok(false) => unreachable!("pending backing retains its original head"),
                };
                let result = SelectedPortHomeCompletion {
                    port, resume_ip,
                    result: dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult::Control {
                        result, binary_reply: false,
                    },
                    incident: crate::process_kernel::ProcessKernel::port_receive_input_incident(input, incident),
                };
                self.complete_original_home_port_input(completion, result, input, None);
                return;
            }
            SelectedPortHomeCall::Control { operation, data } => {
                if operation == 0x03f1_a303 || (operation == 0x03f1_a302 && data.is_empty()) {
                    let prepared = tokio::runtime::Handle::try_current().ok().map(|handle| {
                        self.io
                            .port_table
                            .prepare_linked_datagram_connect(&port, &data, handle)
                    });
                    match prepared {
                        Some(Ok(Some(prepared))) => {
                            let incident =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    prepared.activate()
                                }))
                                .err();
                            self.apply_original_home_port_request_after_input(
                                dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                                    command_execution, port, resume_ip,
                                    call: SelectedPortHomeCall::DatagramConnect { prepared, incident }, completion,
                                }, input,
                            );
                            return;
                        }
                        Some(Err(dreamvm_port::ResidentPortControlError::SystemLimit)) => {
                            self.kernel.retain_pending_port_home(
                                dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                                    command_execution, port, resume_ip,
                                    call: SelectedPortHomeCall::Control { operation, data }, completion,
                                },
                            );
                            self.arm_selected_native_continuation_retry();
                            return;
                        }
                        _ => {}
                    }
                }

                let (result, incident) =
                    match self.settle_original_home_port_control(
                        &port,
                        completion.pid(),
                        operation,
                        data,
                    ) {
                        Ok(executed) => executed,
                        Err(data) => {
                            self.kernel.retain_pending_port_home(
                            dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
            command_execution,
                                port, resume_ip,
                                call: SelectedPortHomeCall::Control { operation, data },
                                completion,
                            });
                            self.arm_selected_native_continuation_retry();
                            return;
                        }
                    };
                let result = match result {
                    dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult::Control {
                        result: Ok(result), binary_reply: false,
                    } if self.io.port_table.linked_setup_is_pending(&port, operation, &result) => {
                        let incident = crate::process_kernel::ProcessKernel::port_receive_input_incident(input, incident);
                        self.kernel.retain_pending_port_home(
                            dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                                command_execution, port, resume_ip,
                                call: SelectedPortHomeCall::ControlAwaitBacking { operation, result, incident },
                                completion,
                            },
                        );
                        self.arm_selected_native_continuation_retry();
                        return;
                    }
                    result => result,
                };
                let result = SelectedPortHomeCompletion {
                    port,
                    resume_ip,
                    result,
                    incident: crate::process_kernel::ProcessKernel::port_receive_input_incident(
                        input, incident,
                    ),
                };
                self.complete_original_home_port_input(completion, result, input, None);
                return;
            }
            call @ (SelectedPortHomeCall::Call(dreamvm_port::ResidentPortCall::Connect {
                ..
            })
            | SelectedPortHomeCall::ConnectAwait { .. }
            | SelectedPortHomeCall::BangConnect { .. }) => {
                match self.settle_original_home_port_connect(&port, completion.pid(), call) {
                    Err(call) => {
                        self.kernel.retain_pending_port_home(
                            dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                                command_execution,
                                port,
                                resume_ip,
                                call,
                                completion,
                            },
                        );
                        self.arm_selected_native_continuation_retry();
                    }
                    Ok((result, incident, trace)) => {
                        let result = SelectedPortHomeCompletion {
                            port,
                            resume_ip,
                            result,
                            incident:
                                crate::process_kernel::ProcessKernel::port_receive_input_incident(
                                    input, incident,
                                ),
                        };
                        if let Some(trace) = trace {
                            self.complete_original_home_port_input(
                                completion,
                                result,
                                input,
                                Some(trace),
                            );
                            self.arm_selected_native_continuation_retry();
                            return;
                        }
                        self.complete_original_home_port_input(completion, result, input, None);
                    }
                }
                return;
            }
            SelectedPortHomeCall::Call(
                call @ (dreamvm_port::ResidentPortCall::Close { .. }
                | dreamvm_port::ResidentPortCall::Exit { .. }
                | dreamvm_port::ResidentPortCall::SetData { .. }),
            ) => call,
            call => {
                self.kernel.retain_pending_port_home(
                    dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                        command_execution,
                        port,
                        resume_ip,
                        call,
                        completion,
                    },
                );
                // Other operation branches remain inactive until their original
                // source and executed terminal joins are installed.
                self.arm_selected_native_continuation_retry();
                return;
            }
        };
        let down_checkpoint = self.io.port_table.monitor_down_checkpoint();
        let executed = if matches!(&call, dreamvm_port::ResidentPortCall::SetData { .. }) {
            self.settle_original_home_port_data(call)
                .map(|(result, incident)| (result, incident, None))
        } else {
            let broken_link = match &completion {
                SelectedPortHomeDestination::OwnerExit { subject, .. } => Some(subject),
                SelectedPortHomeDestination::Caller(_) => None,
            };
            self.settle_original_home_port_exit(call, broken_link, false)
        };
        let (result, incident, mut close_trace) = match executed {
            Ok(executed) => executed,
            Err(call) => {
                self.kernel.retain_pending_port_home(
                    dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                        command_execution,
                        port,
                        resume_ip,
                        call: SelectedPortHomeCall::Call(call),
                        completion,
                    },
                );
                self.arm_selected_native_continuation_retry();
                return;
            }
        };
        if let SelectedPortHomeDestination::OwnerExit { receipt, .. } = &completion {
            self.io
                .port_table
                .fence_owner_exit_downs(down_checkpoint, &receipt.0);
            if let Some(trace) = &mut close_trace {
                trace.fence_owner_exit_downs(&receipt.0);
            }
        }
        let result = SelectedPortHomeCompletion {
            port,
            resume_ip,
            result,
            incident: crate::process_kernel::ProcessKernel::port_receive_input_incident(
                input, incident,
            ),
        };
        if let Some(trace) = close_trace {
            self.complete_original_home_port_input(completion, result, input, Some(trace));
            self.arm_selected_native_continuation_retry();
            return;
        }
        self.complete_original_home_port_input(completion, result, input, None);
    }

    fn apply_host_op(&mut self, op: HostOp) {
        let op = match op {
            HostOp::Resident {
                subject,
                generation,
                op,
            } => {
                let Some(op) =
                    self.kernel
                        .defer_resident_effect_until_idle(subject.clone(), generation, *op)
                else {
                    return;
                };
                let op = match op {
                    dreamvm_node_substrate::ResidentHostOp::Service => {
                        self.kernel.accept_native_service_wake(&subject, generation);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::PrimitivePortConnectCompleted {
                        resume_ip,
                        port,
                        outcome,
                    } => {
                        self.kernel.accept_primitive_port_connect_completion(
                            subject, generation, resume_ip, port, outcome,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::PortNameCompleted(completion) => {
                        self.kernel
                            .accept_port_name_completion(subject, generation, completion);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ProcessInfoProbeCompleted(completion) => {
                        if self.kernel.accept_process_info_probe_completion(subject, generation, completion) {
                            self.arm_selected_native_continuation_retry();
                        }
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::PortHomeCompleted(completion) => {
                        self.kernel
                            .accept_port_home_completion(subject, generation, completion);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::NativeChildReady { resume_ip } => {
                        self.kernel
                            .accept_selected_native_child_wake(subject, generation, resume_ip);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ClassicBirthCompleted {
                        resume_ip,
                        port,
                        result,
                    } => {
                        self.kernel.accept_classic_birth_completion(
                            subject, generation, resume_ip, port, result,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::CompleteHostedExitOwned => {
                        if self
                            .kernel
                            .hosted_terminal_effect_matches(&subject, generation, false)
                        {
                            self.apply_host_op(HostOp::CompleteHostedExitOwned { pid: subject });
                        }
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::SupervisedHostTaskStopped {
                        role,
                        outcome,
                    } => {
                        if self
                            .kernel
                            .hosted_terminal_effect_matches(&subject, generation, true)
                        {
                            self.apply_host_op(HostOp::SupervisedHostTaskStopped {
                                pid: subject,
                                role,
                                outcome,
                            });
                        }
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::HostedCallbackSendSource {
                        dest,
                        source,
                    } => {
                        self.kernel
                            .accept_hosted_callback_send_source(subject, generation, dest, source);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::SendSource { dest, source } => {
                        self.kernel.accept_selected_rust_host_send_source(
                            subject, generation, dest, source,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ExitSource { to, source, ack } => {
                        self.kernel
                            .accept_selected_host_exit_source(subject, generation, to, source, ack);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ReplySource { target, source } => {
                        self.kernel.accept_selected_rust_host_reply_source(
                            subject, generation, target, source,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::TerminateSelfSource { envelope } => {
                        self.kernel.accept_selected_native_exit_source(
                            subject,
                            generation,
                            envelope.into_source(),
                            None,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ArmNativeTimerSource {
                        ref_,
                        destination,
                        after_ms,
                        source,
                        wrapped,
                        deferred,
                        ack,
                    } => {
                        self.kernel.accept_selected_native_timer_source(
                            subject,
                            generation,
                            ref_,
                            destination,
                            after_ms,
                            source,
                            wrapped,
                            deferred,
                            ack,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::CommitNativeTimer { ref_ } => {
                        self.kernel
                            .commit_selected_native_timer(subject, generation, ref_);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::HostedCallbackCancelNativeTimer {
                        ref_,
                    } => {
                        self.kernel
                            .cancel_hosted_callback_timer(subject, generation, ref_);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::CancelNativeTimer { ref_, ack } => {
                        self.kernel
                            .access_selected_native_timer(subject, generation, ref_, true, ack);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ReadNativeTimer { ref_, ack } => {
                        self.kernel.access_selected_native_timer(
                            subject,
                            generation,
                            ref_,
                            false,
                            Some(ack),
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::BeginHostedExitSource {
                        source,
                        ack,
                    } => {
                        self.kernel.accept_selected_rust_host_exit_source(
                            subject, generation, source, ack,
                        );
                        return;
                    }
                    op => op,
                };
                if self
                    .kernel
                    .state()
                    .pid_directory_handle()
                    .directory_generation(&subject)
                    != Some(generation)
                    || !self.kernel.contains_resident(&subject)
                {
                    op.reject_process_gone();
                    return;
                }
                self.apply_host_op(op.into_host_op(subject));
                return;
            }
            op => op,
        };
        let Some(op) = self.kernel.route_substrate_timer_op(op) else {
            return;
        };
        match op {
            HostOp::SelectedPortName(request) => self.apply_original_home_port_name(*request),
            HostOp::SelectedPortHome(request) => self.apply_original_home_port_request(*request),
            HostOp::SelectedPortTraceMutation(source) => {
                self.apply_original_home_port_trace_mutation(source)
            }
            HostOp::SelectedPortTraceFrame(frame) => self.apply_original_home_port_trace(*frame),
            HostOp::ClassicDriverFailed(failed) => self.apply_classic_driver_failure(
                failed.port,
                failed.reason,
                failed.emit_closed,
                failed.closed_receipt,
                failed.closed_notice,
            ),
            // Fire-and-forget send (OTP `!`). Local targets land in a mailbox +
            // wakeup; remote targets route onto the existing `pending_dist_sends`
            // queue the daemon already flushes.
            HostOp::OffVmSendSource { from, dest, source } => {
                self.kernel.accept_selected_off_vm_send(from, dest, source)
            }

            // Bind `name` to `pid` in the scheduler's name table. A duplicate
            // registration (name taken / pid already named) is a host-side
            // logic error; the table returns Err and we drop it -- the host's
            // `spawn_local_named` already recorded the name in its snapshot, so
            // the table is the authority on conflict. Admit the host-supplied
            // atom into this VM's atom table before registering it. Inbound
            // distribution deliberately resolves registered names through that
            // admission table without interning peer-supplied bytes.
            HostOp::Register { name, pid } => {
                if let Ok(name) = self.env.atom_table.intern(name.as_str()) {
                    let _ = self
                        .kernel
                        .with_resident_ops(|residents| residents.register_name(name, pid));
                }
            }

            HostOp::Unregister { name } => {
                self.kernel
                    .state_mut()
                    .unregister_name(&AtomIndex::pack(name, 0, 0));
            }

            // Terminate a host-spawned process and reclaim its slot: the full
            // exit sequence (unregister name, EXIT to links, DOWN to monitors,
            // free slot). Idempotent on an unknown pid.
            //
            // `reason` selects the exit semantics: `None` is the orderly
            // `Normal` teardown (the trait-driven `terminate_local` path, byte-
            // identical to before this field existed -- a non-trapping linked
            // peer is undisturbed); `Some(term)` is the P2 exit-to-peers panic
            // path, an abnormal exit carrying `term` (a `{rust_panic, Msg}`
            // tuple) so links see `{'EXIT', .., term}` and monitors see
            // `{'DOWN', .., term}`. `from_exit_term` (via `term_to_exit_reason_
            // sched`) maps any non-sentinel term to `Abnormal`.
            HostOp::BeginHostedExitSource { source, ack, .. } => {
                if let Some(ack) = ack {
                    ack.complete(dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected);
                }
                drop(source);
            }

            HostOp::CompleteHostedExitOwned { pid } => {
                if self.local_pid_key(&pid).is_some() {
                    self.complete_hosted_exit_owned_immediately(&pid);
                }
            }

            HostOp::SupervisedHostTaskStopped { pid, role, outcome } => {
                if self.local_pid_key(&pid).is_some() {
                    self.fail_supervised_host_immediately(&pid, role, outcome);
                }
            }

            HostOp::Monitor {
                from,
                target,
                ref_,
                deferred,
                ack,
            } => {
                if deferred {
                    let outcome = self.validate_host_monitor(&from, &target);
                    if let Some(ack) = ack {
                        ack.complete(outcome);
                    }
                } else {
                    if self.host_monitor_older_prefix_pending(&target) {
                        self.kernel.retain_pending_host_monitor(HostOp::Monitor {
                            from,
                            target,
                            ref_,
                            deferred,
                            ack,
                        });
                        return;
                    }
                    self.apply_host_monitor(from, target, ref_, ack);
                }
            }

            HostOp::CommitMonitor { from, target, ref_ } => {
                if self.host_monitor_older_prefix_pending(&target) {
                    self.kernel
                        .retain_pending_host_monitor(HostOp::CommitMonitor { from, target, ref_ });
                    return;
                }
                self.apply_host_monitor(from, target, ref_, None)
            }
            HostOp::Demonitor { from, ref_, ack } => self.apply_host_demonitor(from, ref_, ack),

            // Link and unlink use the same local, cross-scheduler, and
            // distribution paths as their BEAM BIF counterparts.
            HostOp::Link {
                from,
                to,
                deferred,
                ack,
            } => {
                let outcome = if deferred {
                    self.validate_process_link(&from, &to)
                } else {
                    self.apply_process_link(&from, &to)
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }

            HostOp::CommitLink { from, to } => self.commit_process_link(&from, &to),

            HostOp::Unlink { from, to, ack } => {
                if self.kernel.owner_route_is_moving(&to) {
                    self.kernel.retain_pending_host_unlink(from, to, ack);
                    self.arm_selected_native_continuation_retry();
                    return;
                }
                let outcome = self.apply_process_unlink(&from, &to);
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }

            HostOp::MonitorNodes { subscriber, ack } => {
                let Some(subscriber) = self.local_pid_key(&subscriber) else {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                    return;
                };
                let nodes = self.kernel.with_resident_mut(subscriber, |process| {
                    process
                        .flags
                        .monitor_nodes_subscribe(dreamvm_process::MonitorNodesOpts::NATIVE_FULL);
                    process.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                    dreamvm_bif_erlang::lifecycle::connected_node_names()
                        .iter()
                        .filter_map(|name| erly_symbols::NodeName::parse(name).ok())
                        .collect()
                });
                match nodes {
                    Some(nodes) => {
                        ack.complete(Ok(ProcessEffectOutcome::NodeSnapshot(nodes)));
                    }
                    None => ack.complete(Err(ProcessEffectError::ProcessGone)),
                }
            }

            HostOp::TrapSignal {
                subscriber,
                signal,
                ack,
            } => {
                let Some(subscriber_key) = self.local_pid_key(&subscriber) else {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                    return;
                };
                if self
                    .kernel
                    .with_resident_mut(subscriber_key, |process| {
                        process
                            .flags
                            .arm_kernel(dreamvm_process::KernelMask::SIGNALS);
                    })
                    .is_some()
                {
                    self.kernel
                        .state_mut()
                        .subscribe_signal(subscriber, signal.atom_name());
                    ack.complete(Ok(ProcessEffectOutcome::Done));
                } else {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                }
            }

            // Deliver an exit SIGNAL to `to` (the `exit/2` path): push
            // `Signal::Exit` into the target's queue + a wakeup, so a trapping
            // target converts it to `{'EXIT', From, Reason}` and a
            // non-trapping target dies. Distinct from `TerminateLocal`, which
            // unconditionally reclaims the slot. Mirrors `do_exit_2` in
            // `dreamvm-bif-erlang`, including the self-exit `normal_kills`
            // quirk when a native host exits its own backing process.

            // Reply to an inbound SPAWN_REQUEST (erpc): route onto the existing
            // `pending_dist_spawn_req_replies` queue the daemon flushes as a
            // DOP_SPAWN_REPLY wire frame.
            //
            // The requester pid is threaded through
            // `NodeSubstrate::reply_spawn_request(request_ref, requester, ...)`
            // (erly ADR 0035): it is the OTP `{DOP_SPAWN_REPLY, Ref, To, ...}`
            // `To`, not recoverable from `request_ref` alone. `peer_node`
            // independently retains the connection that carried the request;
            // deriving it from the semantic requester would misroute a request
            // that names a pid from another node. This is exactly the authority
            // split the BEAM-native `DistEvent::SpawnRequest` path retains, and
            // what `DreamNode::send_spawn_reply` + the daemon flush
            // (`flush_pending_dist_spawn_req_replies`) expect.
            HostOp::SpawnReply {
                peer_node,
                request_ref,
                requester,
                response,
            } => {
                let to = requester;
                let reply = match response {
                    SpawnReplyResponse::Accepted { pid } => PendingDistSpawnReply {
                        peer_node,
                        to,
                        request_id: request_ref,
                        result: Some(pid),

                        error_reason: Atom::known("undefined"),
                        link_setup: false,
                        monitor_setup: false,
                        trace_token: None,
                    },
                    SpawnReplyResponse::Refused { reason } => PendingDistSpawnReply {
                        peer_node,
                        to,
                        request_id: request_ref,
                        result: None,

                        error_reason: reason,
                        link_setup: false,
                        monitor_setup: false,
                        trace_token: None,
                    },
                };
                self.kernel.state_mut().queue_dist_spawn_reply(reply);
            }

            // Native file-device get_until VM-apply trampoline (KA-3): spawn a
            // transient process to evaluate one `catch module:function(args)`
            // tokenizer step. See `apply_host_apply_mfa`.
            HostOp::ApplyMfa {
                device_pid,
                token,
                source,
            } => self.apply_host_apply_mfa(device_pid, token, source),

            // Native-callback-into-BEAM (dist coordinator / TLS hook / socket
            // op): evaluate `catch module:function(args)` and hand the outcome
            // back through a native one-shot channel. See `apply_host_apply_mfa_native`.
            HostOp::ApplyInProcess { pid, request } => {
                if let Some(request) = self
                    .kernel
                    .defer_process_apply_until_idle(pid.clone(), request)
                {
                    self.apply_in_process(pid, request);
                }
            }
            HostOp::RequestInProcess { pid, request } => {
                self.kernel.apply_process_request(pid, request)
            }
            HostOp::CancelProcessApply { pid, generation } => {
                self.kernel.cancel_rust_apply(&pid, generation)
            }
            HostOp::ApplyMfaNative { token, source } => {
                self.apply_host_apply_mfa_native(token, source)
            }

            // Native-callback-into-BEAM, fun form (a TLS `sni_fun` / `verify_fun`
            // -- a closure value, not an `M:F`): enter the closure body and hand
            // the outcome back through a native one-shot channel. See
            // `apply_host_apply_fun_native`.
            HostOp::ApplyFunNative { token, source } => {
                self.apply_host_apply_fun_native(token, source)
            }

            // Arm a native timer in this scheduler's wheel under the ref minted
            // by the caller. Process-home calls receive the result through
            // `ack`; the older substrate bridge is push-only and omits it.
            HostOp::ArmSubstrateTimer {
                owner: _,
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            } => {
                match self
                    .kernel
                    .arm_selected_substrate_timer(dest, after_ms, msg, wrapped)
                {
                    Some(ref_) => {
                        ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Armed(ref_))
                    }
                    None => ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Rejected),
                }
            }

            // Cancel a timer under its caller-minted ref. The push-only
            // substrate bridge omits `ack`; process homes return the remaining
            // duration to their caller.
            HostOp::CancelSubstrateTimer {
                owner: _,
                ref_,
                ack,
            } => {
                let remaining = self.kernel.state_mut().access_native_timer(&ref_, true);
                ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Cancelled(
                    remaining,
                ));
            }

            // Off-VM `eval`: register the channel alias and spawn a
            // crash-isolated, BEAM-visible runner. See `apply_host_eval`.
            HostOp::Eval {
                alias,
                module,
                function,
                args,
            } => {
                self.kernel
                    .accept_selected_off_vm_eval(alias, module, function, args);
            }

            // Cancel a timed-out eval: unregister the alias and kill the runner.
            // See `apply_host_cancel_channel_alias`.
            HostOp::CancelChannelAlias { alias } => self.apply_host_cancel_channel_alias(alias),

            // Off-VM gen_call: register the reply channel alias and send
            // the '$gen_call' envelope to the server. See `apply_host_call`.
            HostOp::MaterializeCallRequest {
                alias,
                from,
                source,
            } => {
                self.kernel
                    .accept_selected_off_vm_materialize(alias, from, source);
            }
            HostOp::Call {
                alias,
                from,
                dest,
                envelope,
            } => {
                self.kernel
                    .accept_selected_off_vm_call(alias, from, dest, envelope);
            }
            HostOp::Wait {
                alias,
                watcher,
                target,
            } => self.apply_host_wait(alias, watcher, target),
            HostOp::QuiescenceFence { ack } => self.kernel.accept_quiescence_fence(ack),
            HostOp::Resident { .. } => {
                unreachable!("resident effects are generation-validated before lowering")
            }
        }
    }

    fn apply_host_wait(&mut self, alias: DreamRef, watcher: DreamPid, target: DreamPid) {
        let Some(sender) = self.kernel.take_pending_eval(&alias) else {
            return;
        };
        if !self.is_local_ref(&alias) {
            return;
        }
        if self.local_pid_key(&watcher).is_none() {
            return;
        }
        if target
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            self.kernel
                .state_mut()
                .insert_channel_alias(alias.clone(), sender);
            self.kernel.state_mut().queue_off_vm_remote_channel_monitor(
                PendingOffVmRemoteChannelMonitor {
                    ref_: alias,
                    wire_watcher: watcher,
                    target: OffVmRemoteChannelTarget::Pid(target),
                    action: OffVmRemoteAction::MonitorOnly,
                },
            );
            return;
        }
        match self
            .kernel
            .state_mut()
            .insert_monitored_channel_alias(alias, target, sender)
        {
            Ok(()) => {}
            Err(sender) => {
                sender.server_down_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "noproc",
                )));
            }
        }
    }

    /// Admit one fully built selected off-VM eval without losing either the
    /// reply sender or any canonical argument owner on capacity rejection.
    fn admit_selected_off_vm_eval(
        &mut self,
        request: crate::process_kernel::PreparedSelectedOffVmEval,
    ) {
        if request.undef_stacktrace.is_some() {
            let crate::process_kernel::PreparedSelectedOffVmEval {
                alias,
                module: _,
                function: _,
                arguments,
                undef_stacktrace,
            } = request;
            let stacktrace =
                undef_stacktrace.expect("an absent-target eval carries one completed stacktrace");
            drop(arguments);
            if let Some(sender) = self.kernel.take_pending_eval(&alias) {
                sender.complete_eval(dreamvm_process::SelectedEvalCompletion::Raise {
                    class: ExceptionClass::Error,
                    reason: OwnedTerm::portable_atom(Atom::known("undef")),
                    stacktrace,
                });
            }
            return;
        }

        if !self.is_local_ref(&request.alias)
            || self.io.apply_result_routes.try_reserve(1).is_err()
            || self.io.eval_runners.try_reserve(1).is_err()
            || self.io.module_load_intents.try_reserve(1).is_err()
        {
            self.kernel.restore_selected_off_vm_eval(request);
            return;
        }
        let Some(sender) = self.kernel.take_pending_eval(&request.alias) else {
            drop(request);
            return;
        };
        if let Err(sender) = self
            .kernel
            .state_mut()
            .try_insert_channel_alias(request.alias.clone(), sender)
        {
            self.kernel
                .restore_pending_eval(request.alias.clone(), sender);
            self.kernel.restore_selected_off_vm_eval(request);
            return;
        }
        self.continue_selected_off_vm_eval(request, true);
    }

    fn continue_selected_off_vm_eval(
        &mut self,
        mut request: crate::process_kernel::PreparedSelectedOffVmEval,
        allow_autoload: bool,
    ) {
        debug_assert!(request.undef_stacktrace.is_none());
        let arity = match u32::try_from(request.arguments.len()) {
            Ok(arity) => arity,
            Err(_) => {
                self.complete_selected_eval_alias(
                    request.alias,
                    dreamvm_process::SelectedEvalCompletion::SystemLimit,
                );
                drop(request.arguments);
                return;
            }
        };
        let module_idx = AtomIndex::pack(request.module.clone(), 0, 0);
        if allow_autoload
            && !self
                .env
                .contains_native_entry(module_idx.atom(), &request.function, arity)
            && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && !self.env.modules.contains(&module_idx)
        {
            let operation = crate::io::PendingHostApply::Mfa {
                module: request.module,
                function: request.function,
                args: request.arguments,
                route: crate::io::ApplyResultRoute::EvalAlias {
                    alias: request.alias,
                },
            };
            let Some(operation) = self.park_host_apply_for_autoload(&module_idx, operation) else {
                return;
            };
            let crate::io::PendingHostApply::Mfa {
                module,
                function,
                args,
                route: crate::io::ApplyResultRoute::EvalAlias { alias },
            } = operation
            else {
                unreachable!("a selected eval autoload retains its typed MFA operation")
            };
            request = crate::process_kernel::PreparedSelectedOffVmEval {
                alias,
                module,
                function,
                arguments: args,
                undef_stacktrace: None,
            };
        }

        let eval = crate::task::PreparedResidentFiberEval {
            module: request.module,
            function: request.function,
            deadline_ms: u64::MAX,
            arguments: request.arguments,
        };
        match self.spawn_selected_fiber_eval_runner(eval) {
            super::SelectedFiberEvalAdmission::Ready(runner) => {
                let route = crate::io::ApplyResultRoute::EvalAlias {
                    alias: request.alias,
                };
                let key = self
                    .apply_result_route_key(&runner)
                    .expect("a selected off-VM eval runner belongs to this VM");
                self.register_apply_runner_for_route(&route, &runner);
                self.io.apply_result_routes.insert(key, route);
            }
            super::SelectedFiberEvalAdmission::Retry(eval) => {
                let request = crate::process_kernel::PreparedSelectedOffVmEval {
                    alias: request.alias,
                    module: eval.module,
                    function: eval.function,
                    arguments: eval.arguments,
                    undef_stacktrace: None,
                };
                self.restore_selected_off_vm_eval_after_admission(request);
            }
            super::SelectedFiberEvalAdmission::Unavailable(eval) => {
                let request = crate::process_kernel::PreparedSelectedOffVmEval {
                    alias: request.alias,
                    module: eval.module,
                    function: eval.function,
                    arguments: eval.arguments,
                    undef_stacktrace: None,
                };
                self.stage_selected_off_vm_eval_undef(request);
            }
            super::SelectedFiberEvalAdmission::Fatal => {
                self.complete_selected_eval_alias(
                    request.alias,
                    dreamvm_process::SelectedEvalCompletion::SystemLimit,
                );
            }
        }
    }

    fn restore_selected_off_vm_eval_after_admission(
        &mut self,
        request: crate::process_kernel::PreparedSelectedOffVmEval,
    ) {
        let Some(sender) = self.kernel.state_mut().take_channel_alias(&request.alias) else {
            drop(request);
            return;
        };
        self.kernel
            .restore_pending_eval(request.alias.clone(), sender);
        self.kernel.restore_selected_off_vm_eval(request);
    }

    fn stage_selected_off_vm_eval_undef(
        &mut self,
        request: crate::process_kernel::PreparedSelectedOffVmEval,
    ) {
        let recipe =
            match dreamvm_nif::EncodeRecipe::try_from_borrowed(&SelectedOffVmEvalUndefStack {
                module: &request.module,
                function: &request.function,
                arguments: &request.arguments,
            }) {
                Ok(recipe) => recipe,
                Err(failure) => {
                    drop(failure);
                    self.complete_selected_eval_alias(
                        request.alias,
                        dreamvm_process::SelectedEvalCompletion::SystemLimit,
                    );
                    drop(request.arguments);
                    return;
                }
            };
        let Some(sender) = self.kernel.state_mut().take_channel_alias(&request.alias) else {
            drop((request, recipe));
            return;
        };
        let alias = request.alias.clone();
        let (owned, plan) = recipe.into_parts();
        self.kernel.restore_pending_eval(alias, sender);
        self.kernel
            .restore_selected_off_vm_eval_undef(request, owned, plan);
    }

    /// Dispatch a [`HostOp::CancelChannelAlias`].
    ///
    /// Unregisters the channel alias (a late reply then hits a spent alias and
    /// drops silently) and, if the runner is still alive, removes its transient
    /// result route and kills it (`exit(runner, kill)`): an abandoned eval must
    /// not run forever. OTP's `erpc` kills the runner on timeout too. Also drops
    /// any reply sender still in `eval_pending` (a cancel that raced ahead of the
    /// `Eval` op's drain), which closes the caller's reply route.
    fn apply_host_cancel_channel_alias(&mut self, alias: DreamRef) {
        if !self.is_local_ref(&alias) {
            return;
        }
        let _ = self.kernel.state_mut().take_channel_alias(&alias);
        self.kernel.cancel_pending_eval(&alias);
        self.cancel_pending_eval_autoload(&alias);
        let alias_parts = alias
            .local_parts(self.kernel.state().identity_domain())
            .expect("a cancellable eval alias belongs to this VM");
        if let Some(runner) = self.io.eval_runners.remove(alias_parts) {
            // Drop the runner's result route first so its teardown cannot try to
            // deliver a (now-unregistered) reply, then reclaim the slot with an
            // untrappable kill (`ExitReason::Kill` -> `killed`).
            if let Some(key) = self.apply_result_route_key(&runner) {
                self.io.apply_result_routes.remove(&key);
            }
            self.terminate_process_immediately(&runner, ExitReason::Kill);
        }
    }

    /// Prepare the same original-heap entry for opaque Rust and Fiber homes.
    pub(super) fn prepare_same_pid_apply_task(
        &mut self,
        pid: &DreamPid,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
    ) -> Result<
        (crate::Task, dreamvm_gc::ProcessLiteralAreaAdmissionCustody),
        crate::process_kernel::ProcessApplyAdmissionFailure,
    > {
        use crate::process_kernel::ProcessApplyAdmissionFailure as Failure;
        use dreamvm_node_substrate::ProcessApplyArguments as Arguments;
        let arity = match &arguments {
            Arguments::Owned(arguments) => arguments.len(),
            Arguments::Encoded { arity, .. } | Arguments::Prepared { arity, .. } => *arity,
            Arguments::PreparedOne { .. } => 1,
        };
        if matches!(&target, dreamvm_messaging::ProcessApplyTarget::Fun(_))
            && matches!(
                &arguments,
                Arguments::Encoded { .. }
                    | Arguments::Prepared { .. }
                    | Arguments::PreparedOne { .. }
            )
        {
            if let Some(incident) =
                crate::process_kernel::retire_selected_send_values((target, arguments))
            {
                return Err(Failure::Incident(Some(incident)));
            }
            return Err(Failure::Arguments);
        }
        if matches!(&target, dreamvm_messaging::ProcessApplyTarget::Mfa { .. })
            && u32::try_from(arity).is_err()
        {
            if let Some(incident) =
                crate::process_kernel::retire_selected_send_values((target, arguments))
            {
                return Err(Failure::Incident(Some(incident)));
            }
            return Err(Failure::Arguments);
        }
        let (direct, target) = match target {
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function } => {
                let module = AtomIndex::pack(module, 0, 0);
                let arity = u32::try_from(arity).expect("original MFA arity is admitted");
                // The canonical native entry re-enters ordinary dispatch;
                // loaded OTP wrappers contain stubs, not BIF implementations.
                let direct = self
                    .env
                    .native_entry(module.atom(), &function, arity)
                    .or_else(|| {
                        self.acquire_current_dispatch_module(&module)
                            .and_then(|activated| {
                                let entry = activated
                                    .module()
                                    .resolve_exported_function(&function, arity)?;
                                Some((activated, entry))
                            })
                    });
                let target = if direct.is_none() {
                    Some(dreamvm_messaging::ProcessApplyTarget::Mfa {
                        module: module.atom().clone(),
                        function,
                    })
                } else {
                    None
                };
                (direct, target)
            }
            dreamvm_messaging::ProcessApplyTarget::Fun(fun) => {
                (None, Some(dreamvm_messaging::ProcessApplyTarget::Fun(fun)))
            }
        };
        let (activated, entry, bridge_target) = if let Some((activated, entry)) = direct {
            (activated, entry, None)
        } else {
            let target = target.expect("an unresolved original target remains owned");
            // The real support caller seats original arguments before ordinary
            // apply dispatch selects an error handler or starts code loading.
            let arity = match &target {
                dreamvm_messaging::ProcessApplyTarget::Mfa { .. } => 3,
                dreamvm_messaging::ProcessApplyTarget::Fun(_) => 2,
            };
            let activated = self.acquire_current_dispatch_module(&AtomIndex::pack(
                erly_symbols::Atom::known("dreamvm_native_apply"),
                0,
                0,
            ));
            let entry = activated.as_ref().and_then(|owner| {
                owner
                    .module()
                    .resolve_exported_function(&erly_symbols::Atom::known("apply"), arity)
            });
            let (Some(activated), Some(entry)) = (activated, entry) else {
                if let Some(incident) =
                    crate::process_kernel::retire_selected_send_values((target, arguments))
                {
                    return Err(Failure::Incident(Some(incident)));
                }
                return Err(Failure::Unavailable);
            };
            (activated, entry, Some(target))
        };
        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Processes, || {
            let accounting = self.kernel.process_accounting_context();
            let _scope = accounting
                .as_ref()
                .map(dreamvm_alloc::AccountingContext::enter);
            let (mut interp, literal_area_admissions) = match arguments {
                Arguments::Owned(arguments) => match bridge_target {
                    Some(target) => self
                        .kernel
                        .prepare_process_bridge_apply_interp(pid, target, arguments),
                    None => self.kernel.prepare_process_apply_interp(pid, arguments),
                },
                Arguments::Encoded { arity, source } => {
                    let bridge = match bridge_target {
                        Some(dreamvm_messaging::ProcessApplyTarget::Mfa { module, function }) => {
                            Some((module, function))
                        }
                        None => None,
                        Some(dreamvm_messaging::ProcessApplyTarget::Fun(_)) => {
                            unreachable!("encoded arguments enter MFA calls only")
                        }
                    };
                    self.kernel
                        .prepare_process_encoded_apply_interp(pid, arity, source, bridge)
                }
                Arguments::Prepared { arity, recipe } => {
                    let bridge = match bridge_target {
                        Some(dreamvm_messaging::ProcessApplyTarget::Mfa { module, function }) => {
                            Some((module, function))
                        }
                        None => None,
                        Some(dreamvm_messaging::ProcessApplyTarget::Fun(_)) => {
                            unreachable!("encoded arguments enter MFA calls only")
                        }
                    };
                    self.kernel
                        .prepare_process_prepared_apply_interp(pid, arity, *recipe, bridge)
                }
                Arguments::PreparedOne { recipe } => {
                    let [recipe] = *recipe;
                    let (owned, plan) = recipe.restore().into_parts();
                    let atom_table = self.kernel.state().arc_atom_table();
                    let built = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                        self.kernel.state().term_domain_lease(),
                        owned,
                        plan,
                        |atom: Atom| atom_table.intern(atom.as_str()),
                    );
                    let (argument, retirement_incident) = match built {
                        Ok(result) => result,
                        Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                            owned,
                            plan,
                        }) => {
                            return Err(crate::process_kernel::retire_selected_send_values((
                                owned, plan,
                            ))
                            .map_or(Failure::Resources, |incident| {
                                Failure::Incident(Some(incident))
                            }));
                        }
                        Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                            retirement_incident,
                        }) => {
                            return Err(if retirement_incident {
                                Failure::Incident(None)
                            } else {
                                Failure::Resources
                            });
                        }
                    };
                    if retirement_incident {
                        return Err(crate::process_kernel::retire_selected_send_values(argument)
                            .map_or(Failure::Incident(None), |incident| {
                                Failure::Incident(Some(incident))
                            }));
                    }
                    let mut arguments = Vec::new();
                    if arguments.try_reserve_exact(1).is_err() {
                        return Err(crate::process_kernel::retire_selected_send_values(argument)
                            .map_or(Failure::Resources, |incident| {
                                Failure::Incident(Some(incident))
                            }));
                    }
                    arguments.push(argument);
                    match bridge_target {
                        Some(target) => self
                            .kernel
                            .prepare_process_bridge_apply_interp(pid, target, arguments),
                        None => self.kernel.prepare_process_apply_interp(pid, arguments),
                    }
                }
            }?;
            interp.ip = entry;
            let mut task = crate::Task::new(pid.clone(), interp, activated);
            task.try_prepare_terminal_cleanup()
                .map_err(|_| Failure::Resources)?;
            Ok((task, literal_area_admissions))
        })
    }

    /// Enter an ordinary interpreter child under its original opaque Rust home.
    #[cfg(feature = "beam")]
    pub(crate) fn start_process_callback_apply(
        &mut self,
        pid: DreamPid,
        request: dreamvm_process::SelectedProcessApply,
    ) {
        if matches!(
            request.disposition,
            dreamvm_process::process_bif::SelectedProcessApplyDisposition::Rejected { .. }
        ) {
            let mut pending = Some(dreamvm_process::SelectedProcessBifEffect::Apply(request));
            let mut first = None;
            while let Some(effect) = pending {
                let dreamvm_process::SelectedProcessBifEffect::Apply(request) = effect else {
                    if let Some(incident) =
                        crate::process_kernel::retire_selected_send_values(effect)
                    {
                        if first.is_none() {
                            first = Some(incident);
                        } else {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    break;
                };
                let dreamvm_process::SelectedProcessApply {
                    target,
                    arguments,
                    resume,
                    disposition,
                } = request;
                let (incident, outcome, prior) = match disposition {
                    dreamvm_process::process_bif::SelectedProcessApplyDisposition::Ready => {
                        (None, None, None)
                    }
                    dreamvm_process::process_bif::SelectedProcessApplyDisposition::Rejected {
                        incident,
                        outcome,
                        prior,
                    } => (incident, outcome, prior),
                };
                // Take the earlier owner before containing each independent
                // source. No destructor recursively walks the rejected chain.
                pending = prior.map(|prior| *prior);
                for incident in [
                    incident,
                    crate::process_kernel::retire_selected_send_values(outcome),
                    crate::process_kernel::retire_selected_send_values(target),
                    crate::process_kernel::retire_selected_send_values(arguments),
                    crate::process_kernel::retire_selected_send_values(resume),
                ]
                .into_iter()
                .flatten()
                {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            }
            if let Some(incident) = first {
                self.terminate_process_immediately_with_incident(
                    &pid,
                    ExitReason::SystemLimit,
                    incident,
                );
            } else {
                self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
            }
            return;
        }
        let dreamvm_process::SelectedProcessApply {
            target,
            arguments,
            resume,
            disposition: _,
        } = request;
        match self.prepare_same_pid_apply_task(
            &pid,
            target,
            dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
        ) {
            Ok((task, literal_area_admissions)) => {
                let entered = self.kernel.enter_callback_apply(&pid, task, resume);
                drop(literal_area_admissions);
                match entered {
                    Ok(()) => {}
                    Err((dreamvm_messaging::ProcessApplyError::Closed, resume)) => {
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resume)))
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    Err((error, resume)) => {
                        self.kernel
                            .finish_process_callback_apply(&pid, Err(error), resume)
                    }
                }
            }
            Err(crate::process_kernel::ProcessApplyAdmissionFailure::Incident(incident)) => {
                let retirement =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resume))).err();
                let incident = match (incident, retirement) {
                    (Some(first), Some(later)) => {
                        crate::host_attachment::retire_panic_contained(later);
                        Some(first)
                    }
                    (first, later) => first.or(later),
                };
                if let Some(incident) = incident {
                    self.terminate_process_immediately_with_incident(
                        &pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                } else {
                    self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                }
            }
            Err(crate::process_kernel::ProcessApplyAdmissionFailure::Closed) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resume)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            Err(failure) => self.kernel.finish_process_callback_apply(
                &pid,
                Err(failure.into_public_error()),
                resume,
            ),
        }
    }

    fn apply_in_process(
        &mut self,
        pid: DreamPid,
        request: dreamvm_node_substrate::ProcessApplyRequest,
    ) {
        let dreamvm_node_substrate::ProcessApplyRequest {
            generation,
            target,
            arguments,
            caught,
            ack,
        } = request;
        if !self.kernel.begin_process_apply(&pid, generation) {
            ack.complete(Err(dreamvm_messaging::ProcessApplyError::Closed));
            return;
        }
        let (task, literal_area_admissions) =
            match self.prepare_same_pid_apply_task(&pid, target, arguments) {
                Ok(prepared) => prepared,
                Err(crate::process_kernel::ProcessApplyAdmissionFailure::Incident(incident)) => {
                    self.terminate_process_apply_admission_incident(&pid, ack, incident);
                    return;
                }
                Err(failure) => {
                    ack.complete(Err(failure.into_public_error()));
                    return;
                }
            };
        let _ = self
            .kernel
            .enter_rust_apply(&pid, task, generation, caught, ack);
        drop(literal_area_admissions);
    }

    fn apply_host_apply_mfa(
        &mut self,
        device_pid: DreamPid,
        token: u64,
        source: dreamvm_node_substrate::SelectedApplyMfaSource,
    ) {
        if self.local_pid_key(&device_pid).is_none() {
            drop(source);
            return;
        }
        self.retain_selected_apply_mfa(
            source,
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: None,
                pending_next: None,
            },
        );
    }

    /// Retain one selected native-callback MFA source and its exact reply route.
    fn apply_host_apply_mfa_native(
        &mut self,
        token: u64,
        source: dreamvm_node_substrate::SelectedApplyMfaSource,
    ) {
        let reply = self
            .io
            .native_apply_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&token);
        let Some(reply) = reply else {
            drop(source);
            return;
        };
        self.retain_selected_apply_mfa(
            source,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(reply),
            },
        );
    }

    /// Install one selected MFA continuation before another HostOp may dequeue.
    fn retain_selected_apply_mfa(
        &mut self,
        source: dreamvm_node_substrate::SelectedApplyMfaSource,
        route: crate::io::ApplyResultRoute,
    ) {
        assert!(
            self.io.pending_selected_apply_mfa.is_none(),
            "one selected MFA owns the HostOp FIFO head"
        );
        self.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
            state: crate::io::PendingSelectedApplyMfaState::Source(source),
            route,
        });
    }

    /// Advance one selected MFA state transition without admitting later work.
    fn drive_pending_selected_apply_mfa(&mut self) -> bool {
        use crate::io::{PendingSelectedApplyMfa, PendingSelectedApplyMfaState};

        let Some(pending) = self.io.pending_selected_apply_mfa.take() else {
            return false;
        };
        let PendingSelectedApplyMfa { state, route } = pending;
        let mut progressed = true;
        match state {
            PendingSelectedApplyMfaState::Source(source) => {
                #[cfg(test)]
                if std::mem::take(&mut self.io.selected_apply_mfa_capacity_fault) {
                    self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                        state: PendingSelectedApplyMfaState::Source(source),
                        route,
                    });
                    return false;
                }
                let mut arguments = Vec::new();
                if arguments.try_reserve_exact(source.value_count()).is_err() {
                    self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                        state: PendingSelectedApplyMfaState::Source(source),
                        route,
                    });
                    return false;
                }
                let (module, function, mut remaining) = source.into_parts();
                remaining.reverse();
                self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                    state: PendingSelectedApplyMfaState::Build {
                        module,
                        function,
                        remaining,
                        current: None,
                        arguments,
                    },
                    route,
                });
            }
            PendingSelectedApplyMfaState::Build {
                module,
                function,
                mut remaining,
                mut current,
                mut arguments,
            } => {
                if current.is_none() {
                    let Some(source) = remaining.pop() else {
                        self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                            state: PendingSelectedApplyMfaState::Ready {
                                module,
                                function,
                                arguments,
                            },
                            route,
                        });
                        return true;
                    };
                    match source.prepare_plan() {
                        Ok(plan) => current = Some((Vec::new(), plan)),
                        Err(RegionSetTermBuildRejection::Allocation) => {
                            remaining.push(source);
                            self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                                state: PendingSelectedApplyMfaState::Build {
                                    module,
                                    function,
                                    remaining,
                                    current: None,
                                    arguments,
                                },
                                route,
                            });
                            return false;
                        }
                        Err(_) => {
                            drop((source, remaining, arguments));
                            self.fail_selected_apply_result_route(route);
                            return false;
                        }
                    }
                }
                let (owned, plan) = current
                    .take()
                    .expect("one selected MFA argument build is current");
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.kernel.state().term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| {
                        self.kernel.state().atom_table().intern(atom.as_str())
                    },
                ) {
                    Ok((argument, retirement_incident)) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::apply_mfa",
                                "selected MFA argument retirement contained a panic"
                            );
                        }
                        arguments.push(argument);
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => {
                        current = Some((owned, plan));
                        progressed = false;
                    },
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    }) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::apply_mfa",
                                "selected MFA argument publication contained a panic"
                            );
                        }
                        drop((remaining, arguments));
                        self.fail_selected_apply_result_route(route);
                        return false;
                    }
                }
                self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                    state: PendingSelectedApplyMfaState::Build {
                        module,
                        function,
                        remaining,
                        current,
                        arguments,
                    },
                    route,
                });
            }
            PendingSelectedApplyMfaState::Ready {
                module,
                function,
                arguments,
            } => {
                self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                    state: PendingSelectedApplyMfaState::Spawn(
                        crate::task::PreparedResidentFiberEval {
                            module,
                            function,
                            deadline_ms: u64::MAX,
                            arguments,
                        },
                    ),
                    route,
                });
            }
            PendingSelectedApplyMfaState::Spawn(request) => {
                self.admit_selected_apply_mfa(request, route, true);
                progressed = self.io.pending_selected_apply_mfa.as_ref()
                    .is_none_or(|pending| !matches!(&pending.state, PendingSelectedApplyMfaState::Spawn(_)));
            }
            PendingSelectedApplyMfaState::Unresolved => {
                if let Some(route) = self.finish_selected_unresolved_apply(route) {
                    self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                        state: PendingSelectedApplyMfaState::Unresolved,
                        route,
                    });
                }
                progressed = self.io.pending_selected_apply_mfa.is_none();
            }
        }
        progressed
    }

    /// Publish one selected MFA runner only after reserving its result route.
    fn admit_selected_apply_mfa(
        &mut self,
        mut request: crate::task::PreparedResidentFiberEval,
        mut route: crate::io::ApplyResultRoute,
        allow_autoload: bool,
    ) {
        let module_idx = AtomIndex::pack(request.module.clone(), 0, 0);
        let arity = match u32::try_from(request.arguments.len()) {
            Ok(arity) => arity,
            Err(_) => {
                self.fail_selected_apply_result_route(route);
                return;
            }
        };
        if allow_autoload
            && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && !self
                .env
                .contains_native_entry(&request.module, &request.function, arity)
            && !self.env.modules.contains(&module_idx)
        {
            let operation = crate::io::PendingHostApply::Mfa {
                module: request.module,
                function: request.function,
                args: request.arguments,
                route,
            };
            let Some(operation) = self.park_host_apply_for_autoload(&module_idx, operation) else {
                return;
            };
            let crate::io::PendingHostApply::Mfa {
                module,
                function,
                args,
                route: resumed_route,
            } = operation
            else {
                unreachable!("an MFA autoload retains its typed operation")
            };
            request = crate::task::PreparedResidentFiberEval {
                module,
                function,
                deadline_ms: u64::MAX,
                arguments: args,
            };
            route = resumed_route;
        }
        if self.io.apply_result_routes.try_reserve(1).is_err() {
            self.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
                state: crate::io::PendingSelectedApplyMfaState::Spawn(request),
                route,
            });
            return;
        }
        match self.spawn_selected_fiber_eval_runner_after_join(
            request,
            route,
            move |io, runner, identity_domain, route| {
                debug_assert!(matches!(
                    &route,
                    crate::io::ApplyResultRoute::Device { .. }
                        | crate::io::ApplyResultRoute::Native { .. }
                ));
                let key = runner
                    .local_parts(identity_domain)
                    .expect("a selected MFA runner belongs to this VM");
                assert!(
                    io.apply_result_routes.insert(key, route).is_none(),
                    "a private selected MFA runner receives one result route"
                );
            },
        ) {
            super::SelectedFiberEvalJoinedAdmission::Ready(_) => {}
            super::SelectedFiberEvalJoinedAdmission::Retry(request, route) => {
                self.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
                    state: crate::io::PendingSelectedApplyMfaState::Spawn(request),
                    route,
                });
            }
            super::SelectedFiberEvalJoinedAdmission::Unavailable(request, route) => {
                drop(request);
                self.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
                    state: crate::io::PendingSelectedApplyMfaState::Unresolved,
                    route,
                });
            }
            super::SelectedFiberEvalJoinedAdmission::Fatal(route) => {
                self.fail_selected_apply_result_route(route);
            }
        }
    }

    /// Retain one selected native fun callback at the scheduler FIFO head.
    fn apply_host_apply_fun_native(
        &mut self,
        token: u64,
        source: dreamvm_node_substrate::SelectedNativeApplyFunSource,
    ) {
        let reply = self
            .io
            .native_apply_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&token);
        let Some(reply) = reply else {
            drop(source);
            return;
        };
        assert!(
            self.io.pending_selected_native_apply_fun.is_none(),
            "one selected native fun callback owns the HostOp FIFO head"
        );
        self.io.pending_selected_native_apply_fun =
            Some(crate::io::PendingSelectedNativeApplyFun {
                state: crate::io::PendingSelectedNativeApplyFunState::Source(source),
                route: crate::io::ApplyResultRoute::Native {
                    pending: crate::io::SelectedNativeApplyResult::awaiting(reply),
                },
            });
    }

    /// Advance one selected native fun state transition without allowing a
    /// later HostOp to overtake a recoverable preparation or admission retry.
    fn drive_pending_selected_native_apply_fun(&mut self) -> bool {
        use crate::io::{PendingSelectedNativeApplyFun, PendingSelectedNativeApplyFunState};

        let Some(pending) = self.io.pending_selected_native_apply_fun.take() else {
            return false;
        };
        let PendingSelectedNativeApplyFun { state, route } = pending;
        let mut progressed = true;
        match state {
            PendingSelectedNativeApplyFunState::Source(source) => {
                let mut values = Vec::new();
                if values.try_reserve_exact(source.value_count()).is_err() {
                    self.io.pending_selected_native_apply_fun =
                        Some(PendingSelectedNativeApplyFun {
                            state: PendingSelectedNativeApplyFunState::Source(source),
                            route,
                        });
                    return false;
                }
                let (target, mut remaining) = source.into_parts();
                remaining.reverse();
                self.io.pending_selected_native_apply_fun = Some(PendingSelectedNativeApplyFun {
                    state: PendingSelectedNativeApplyFunState::Build {
                        target,
                        remaining,
                        current: None,
                        values,
                    },
                    route,
                });
            }
            PendingSelectedNativeApplyFunState::Build {
                target,
                mut remaining,
                mut current,
                mut values,
            } => {
                if current.is_none() {
                    let Some(source) = remaining.pop() else {
                        self.io.pending_selected_native_apply_fun =
                            Some(PendingSelectedNativeApplyFun {
                                state: PendingSelectedNativeApplyFunState::Ready { target, values },
                                route,
                            });
                        return true;
                    };
                    match source.prepare_plan() {
                        Ok(plan) => current = Some((Vec::new(), plan)),
                        Err(RegionSetTermBuildRejection::Allocation) => {
                            remaining.push(source);
                            self.io.pending_selected_native_apply_fun =
                                Some(PendingSelectedNativeApplyFun {
                                    state: PendingSelectedNativeApplyFunState::Build {
                                        target,
                                        remaining,
                                        current: None,
                                        values,
                                    },
                                    route,
                                });
                            return false;
                        }
                        Err(_) => {
                            drop((source, target, remaining, values));
                            self.fail_selected_apply_result_route(route);
                            return false;
                        }
                    }
                }
                let (owned, plan) = current
                    .take()
                    .expect("one selected native fun value build is current");
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.kernel.state().term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| {
                        self.kernel.state().atom_table().intern(atom.as_str())
                    },
                ) {
                    Ok((value, retirement_incident)) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::native_apply_fun",
                                "selected native fun value retirement contained a panic"
                            );
                        }
                        values.push(value);
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => {
                        current = Some((owned, plan));
                        progressed = false;
                    },
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    }) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::native_apply_fun",
                                "selected native fun publication contained a panic"
                            );
                        }
                        drop((target, remaining, values));
                        self.fail_selected_apply_result_route(route);
                        return false;
                    }
                }
                self.io.pending_selected_native_apply_fun = Some(PendingSelectedNativeApplyFun {
                    state: PendingSelectedNativeApplyFunState::Build {
                        target,
                        remaining,
                        current,
                        values,
                    },
                    route,
                });
            }
            PendingSelectedNativeApplyFunState::Ready { target, values } => {
                self.continue_selected_native_apply_fun(target, values, route, true);
            }
            PendingSelectedNativeApplyFunState::Spawn(request) => {
                self.admit_selected_native_apply_fun(request, route);
                progressed = self.io.pending_selected_native_apply_fun.as_ref()
                    .is_none_or(|pending| !matches!(&pending.state, PendingSelectedNativeApplyFunState::Spawn(_)));
            }
            PendingSelectedNativeApplyFunState::Unresolved => {
                if let Some(route) = self.finish_selected_unresolved_apply(route) {
                    self.io.pending_selected_native_apply_fun =
                        Some(PendingSelectedNativeApplyFun {
                            state: PendingSelectedNativeApplyFunState::Unresolved,
                            route,
                        });
                }
                progressed = self.io.pending_selected_native_apply_fun.is_none();
            }
        }
        progressed
    }

    /// Resolve or autoload one fully owner-built selected native fun target.
    fn continue_selected_native_apply_fun(
        &mut self,
        mut target: dreamvm_node_substrate::SelectedNativeApplyFunTarget,
        mut values: Vec<OwnedTerm>,
        route: crate::io::ApplyResultRoute,
        allow_autoload: bool,
    ) {
        use dreamvm_node_substrate::SelectedNativeApplyFunTarget;

        let Some(module) = target.module().cloned() else {
            drop(values);
            self.io.pending_selected_native_apply_fun =
                Some(crate::io::PendingSelectedNativeApplyFun {
                    state: crate::io::PendingSelectedNativeApplyFunState::Unresolved,
                    route,
                });
            return;
        };
        let module_index = AtomIndex::pack(module, 0, 0);
        if allow_autoload
            && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && !self.env.modules.contains(&module_index)
        {
            let operation = crate::io::PendingHostApply::Fun {
                target,
                values,
                route,
            };
            let Some(operation) = self.park_host_apply_for_autoload(&module_index, operation)
            else {
                return;
            };
            let crate::io::PendingHostApply::Fun {
                target: ready_target,
                values: ready_values,
                route: ready_route,
            } = operation
            else {
                unreachable!("ready selected fun apply retains its typed operation")
            };
            target = ready_target;
            values = ready_values;
            return self.continue_selected_native_apply_fun(target, values, ready_route, false);
        }

        let (module, function) = match target {
            SelectedNativeApplyFunTarget::Invalid => {
                drop(values);
                self.io.pending_selected_native_apply_fun =
                    Some(crate::io::PendingSelectedNativeApplyFun {
                        state: crate::io::PendingSelectedNativeApplyFunState::Unresolved,
                        route,
                    });
                return;
            }
            SelectedNativeApplyFunTarget::External {
                module,
                function,
                arity: _,
            } => (module, function),
            SelectedNativeApplyFunTarget::Local {
                module,
                arity,
                index,
                new_uniq,
                environment_len,
            } => {
                if environment_len > values.len() {
                    drop(values);
                    self.fail_selected_apply_result_route(route);
                    return;
                }
                let Some(activated) = self.acquire_current_dispatch_module(&module_index) else {
                    drop(values);
                    self.io.pending_selected_native_apply_fun =
                        Some(crate::io::PendingSelectedNativeApplyFun {
                            state: crate::io::PendingSelectedNativeApplyFunState::Unresolved,
                            route,
                        });
                    return;
                };
                let Some(resolution) = activated
                    .module()
                    .resolve_wire_lambda(index, arity, new_uniq)
                else {
                    drop(values);
                    self.io.pending_selected_native_apply_fun =
                        Some(crate::io::PendingSelectedNativeApplyFun {
                            state: crate::io::PendingSelectedNativeApplyFunState::Unresolved,
                            route,
                        });
                    return;
                };
                let Some(function) = activated.atom(resolution.function) else {
                    drop(values);
                    self.fail_selected_apply_result_route(route);
                    return;
                };
                (module, function.atom().clone())
            }
        };
        self.io.pending_selected_native_apply_fun =
            Some(crate::io::PendingSelectedNativeApplyFun {
                state: crate::io::PendingSelectedNativeApplyFunState::Spawn(
                    crate::task::PreparedResidentFiberEval {
                        module,
                        function,
                        deadline_ms: u64::MAX,
                        arguments: values,
                    },
                ),
                route,
            });
    }

    /// Publish one private selected callback runner after reserving its route.
    fn admit_selected_native_apply_fun(
        &mut self,
        request: crate::task::PreparedResidentFiberEval,
        route: crate::io::ApplyResultRoute,
    ) {
        if self.io.apply_result_routes.try_reserve(1).is_err() {
            self.io.pending_selected_native_apply_fun =
                Some(crate::io::PendingSelectedNativeApplyFun {
                    state: crate::io::PendingSelectedNativeApplyFunState::Spawn(request),
                    route,
                });
            return;
        }
        match self.spawn_selected_fiber_eval_runner(request) {
            super::SelectedFiberEvalAdmission::Ready(runner) => {
                let key = self
                    .apply_result_route_key(&runner)
                    .expect("a selected native fun runner belongs to this VM");
                self.register_apply_runner_for_route(&route, &runner);
                self.io.apply_result_routes.insert(key, route);
            }
            super::SelectedFiberEvalAdmission::Retry(request) => {
                self.io.pending_selected_native_apply_fun =
                    Some(crate::io::PendingSelectedNativeApplyFun {
                        state: crate::io::PendingSelectedNativeApplyFunState::Spawn(request),
                        route,
                    });
            }
            super::SelectedFiberEvalAdmission::Unavailable(request) => {
                drop(request);
                self.io.pending_selected_native_apply_fun =
                    Some(crate::io::PendingSelectedNativeApplyFun {
                        state: crate::io::PendingSelectedNativeApplyFunState::Unresolved,
                        route,
                    });
            }
            super::SelectedFiberEvalAdmission::Fatal => {
                self.fail_selected_apply_result_route(route);
            }
        }
    }

    fn register_apply_runner_for_route(
        &mut self,
        route: &crate::io::ApplyResultRoute,
        runner: &DreamPid,
    ) {
        match route {
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                let alias_key = self
                    .local_ref_registry_key(alias)
                    .expect("an eval alias belongs to this VM");
                self.io.eval_runners.insert(alias_key, runner.clone());
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                self.kernel.with_resident_mut(fiber, |process| {
                    if let Some(FiberPark::EvalPending { deadline_ms, .. }) = process.fiber_park() {
                        process.set_fiber_park(FiberPark::EvalPending {
                            runner: Some(runner.clone()),
                            deadline_ms: *deadline_ms,
                        });
                    }
                });
            }

            _ => {}
        }
    }

    pub(super) fn resume_host_apply_after_autoload(
        &mut self,
        operation: crate::io::PendingHostApply,
        _completion: crate::autoload::AutoloadCompletion,
    ) {
        match operation {
            crate::io::PendingHostApply::Mfa {
                module,
                function,
                args,
                route: crate::io::ApplyResultRoute::EvalAlias { alias },
            } => self.continue_selected_off_vm_eval(
                crate::process_kernel::PreparedSelectedOffVmEval {
                    alias,
                    module,
                    function,
                    arguments: args,
                    undef_stacktrace: None,
                },
                false,
            ),
            crate::io::PendingHostApply::Mfa {
                module,
                function,
                args,
                route,
            } => self.admit_selected_apply_mfa(
                crate::task::PreparedResidentFiberEval {
                    module,
                    function,
                    deadline_ms: u64::MAX,
                    arguments: args,
                },
                route,
                false,
            ),
            crate::io::PendingHostApply::Fun {
                target,
                values,
                route,
            } => self.continue_selected_native_apply_fun(target, values, route, false),
        }
    }

    /// Route one selected transient-applier result without projecting its
    /// owner-backed value into a `Term` delivery surface.
    ///
    /// Device results remain in the route table across every prepublication
    /// refusal. Their borrowed attempt shares one immutable role into the
    /// destination owner transaction, which publishes the mailbox placeholder
    /// before committing the wake. Every other route retains its existing
    /// one-shot terminal.
    pub(super) fn route_transient_apply_result(&mut self, pid: &DreamPid, result: OwnedTerm) {
        if self.kernel.restore_process_apply_parent(pid) {
            return;
        }
        if self.io.apply_result_routes.is_empty() {
            return;
        }
        let Some(key) = self.apply_result_route_key(pid) else {
            return;
        };
        let Some(route) = self.io.apply_result_routes.remove(&key) else {
            return;
        };
        match route {
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: Some(pending),
                pending_next,
            } => {
                retire_selected_device_apply_value(result);
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(
                            key,
                            crate::io::ApplyResultRoute::Device {
                                device_pid,
                                token,
                                pending: Some(pending),
                                pending_next,
                            },
                        )
                        .is_none(),
                    "one retained device result keeps its route key"
                );
            }
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: None,
                pending_next: None,
            } => {
                let route = crate::io::ApplyResultRoute::Device {
                    device_pid,
                    token,
                    pending: Some(crate::io::SelectedDeviceApplyOutcome::returned(result)),
                    pending_next: None,
                };
                self.settle_or_retain_selected_device_apply_route(key, route);
            }
            crate::io::ApplyResultRoute::Native { mut pending } if pending.is_awaiting() => {
                pending.state = Some(crate::io::SelectedNativeApplyResultState::Encoding {
                    kind: crate::io::SelectedNativeApplyResultKind::Return,
                    session: SelectedOwnedEtfEncodeSession::new(result),
                });
                self.enqueue_selected_native_apply_result(key, pending, true);
            }
            crate::io::ApplyResultRoute::Native { pending } => {
                retire_selected_device_apply_value(result);
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(key, crate::io::ApplyResultRoute::Native { pending })
                        .is_none(),
                    "a duplicate native return restores its linked encoding route"
                );
            }
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                self.complete_selected_eval_alias(
                    alias,
                    dreamvm_process::SelectedEvalCompletion::Return(result),
                );
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                self.deliver_selected_fiber_eval_return(fiber, result);
            }
            route => {
                drop(result);
                self.fail_selected_apply_result_route(route);
            }
        }
    }

    /// Retry one retained device result before admitting later host work.
    fn drive_one_pending_selected_device_apply_result(
        &mut self,
    ) -> Option<SelectedDeviceApplySettlement> {
        let key = self.io.pending_selected_device_apply_head?;
        let route = self
            .io
            .apply_result_routes
            .remove(&key)
            .expect("one pending device route remains installed until its retry");
        let next = match &route {
            crate::io::ApplyResultRoute::Device {
                pending: Some(_),
                pending_next,
                ..
            } => *pending_next,
            _ => unreachable!("the selected Device FIFO contains only ready Device routes"),
        };
        match self.try_publish_selected_device_apply_route(&route) {
            SelectedDeviceApplySettlement::Settled => {
                self.io.pending_selected_device_apply_head = next;
                if next.is_none() {
                    self.io.pending_selected_device_apply_tail = None;
                }
                drop(route);
                Some(SelectedDeviceApplySettlement::Settled)
            }
            SelectedDeviceApplySettlement::Retry => {
                assert!(self.io.apply_result_routes.insert(key, route).is_none());
                self.schedule_timer_wake(
                    crate::process_kernel::selected_owner_exit_retry_delay_ms(1),
                );
                Some(SelectedDeviceApplySettlement::Retry)
            }
        }
    }

    fn settle_or_retain_selected_device_apply_route(
        &mut self,
        key: (u32, u32),
        route: crate::io::ApplyResultRoute,
    ) {
        if self.io.pending_selected_device_apply_head.is_some() {
            self.enqueue_selected_device_apply_retry(key, route, false);
            return;
        }
        match self.try_publish_selected_device_apply_route(&route) {
            SelectedDeviceApplySettlement::Settled => drop(route),
            SelectedDeviceApplySettlement::Retry => {
                self.enqueue_selected_device_apply_retry(key, route, true);
            }
        }
    }

    fn enqueue_selected_device_apply_retry(
        &mut self,
        key: (u32, u32),
        mut route: crate::io::ApplyResultRoute,
        schedule_wake: bool,
    ) {
        let crate::io::ApplyResultRoute::Device {
            pending: Some(_),
            pending_next,
            ..
        } = &mut route
        else {
            unreachable!("only a ready Device route can enter its retry FIFO")
        };
        assert!(
            pending_next.is_none(),
            "a Device route links into its retry FIFO exactly once"
        );
        assert!(self.io.apply_result_routes.insert(key, route).is_none());
        if let Some(tail) = self.io.pending_selected_device_apply_tail {
            let tail_route = self
                .io
                .apply_result_routes
                .get_mut(&tail)
                .expect("the Device retry tail remains installed");
            let crate::io::ApplyResultRoute::Device {
                pending: Some(_),
                pending_next,
                ..
            } = tail_route
            else {
                unreachable!("the Device retry tail names one ready Device route")
            };
            assert!(
                pending_next.replace(key).is_none(),
                "the Device retry tail has no successor before append"
            );
        } else {
            assert!(
                self.io
                    .pending_selected_device_apply_head
                    .replace(key)
                    .is_none(),
                "an empty Device retry FIFO has no head"
            );
        }
        self.io.pending_selected_device_apply_tail = Some(key);
        if schedule_wake {
            self.schedule_timer_wake(crate::process_kernel::selected_owner_exit_retry_delay_ms(1));
        }
    }

    /// Append one ready native result to the scheduler-local continuation FIFO.
    fn enqueue_selected_native_apply_result(
        &mut self,
        key: (u32, u32),
        pending: crate::io::SelectedNativeApplyResult,
        schedule_wake: bool,
    ) {
        assert!(
            pending.pending_next.is_none(),
            "a native result continuation links into its FIFO exactly once"
        );
        if let Some(tail) = self.io.pending_selected_native_apply_result_tail {
            let tail_route = self
                .io
                .apply_result_routes
                .get_mut(&tail)
                .expect("the native result FIFO tail remains installed");
            let crate::io::ApplyResultRoute::Native { pending } = tail_route else {
                unreachable!("the native result FIFO contains only Native routes")
            };
            assert!(
                pending.pending_next.replace(key).is_none(),
                "the native result FIFO tail has no successor before append"
            );
        } else {
            assert!(
                self.io
                    .pending_selected_native_apply_result_head
                    .replace(key)
                    .is_none(),
                "an empty native result FIFO has no head"
            );
        }
        self.io.pending_selected_native_apply_result_tail = Some(key);
        assert!(
            self.io
                .apply_result_routes
                .insert(key, crate::io::ApplyResultRoute::Native { pending })
                .is_none(),
            "one transient applier has one result route"
        );
        if schedule_wake {
            self.arm_selected_native_continuation_retry();
        }
    }

    /// Advance one bounded selected native-result stage at the FIFO head.
    fn drive_one_pending_selected_native_apply_result(
        &mut self,
    ) -> Option<SelectedNativeApplySettlement> {
        use crate::io::SelectedNativeApplyResultState;

        let key = self.io.pending_selected_native_apply_result_head?;
        let route = self
            .io
            .apply_result_routes
            .remove(&key)
            .expect("one native result route remains installed until terminal");
        let crate::io::ApplyResultRoute::Native { mut pending } = route else {
            unreachable!("the native result FIFO contains only Native routes")
        };
        let next = pending.pending_next;
        let receiver_closed = pending
            .reply
            .as_ref()
            .is_none_or(dreamvm_node_substrate::NativeCallbackSender::is_closed);
        let settlement = if receiver_closed {
            SelectedNativeApplySettlement::Settled
        } else {
            let state = pending
                .state
                .take()
                .expect("one native result continuation owns one state");
            match state {
                SelectedNativeApplyResultState::Awaiting => {
                    unreachable!("an awaiting native result is not in the result FIFO")
                }
                SelectedNativeApplyResultState::Encoding { kind, session } => {
                    #[cfg(test)]
                    let force_capacity_failure =
                        core::mem::take(&mut self.io.selected_native_apply_capacity_fault);
                    #[cfg(not(test))]
                    let force_capacity_failure = false;
                    if force_capacity_failure {
                        let mut session = session;
                        let error = session
                            .reserve_work_capacity(usize::MAX)
                            .expect_err("an impossible exact reserve must reject");
                        Self::settle_selected_native_apply_encoding_failure(
                            &mut pending,
                            session.into_source(),
                            dreamvm_node_substrate::NativeCallbackProjectionError::EncodingCapacity(
                                error,
                            ),
                        );
                        SelectedNativeApplySettlement::Settled
                    } else {
                        match session.resume(SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET) {
                            SelectedOwnedEtfEncodeProgress::Pending {
                                session,
                                work_charged,
                            } => {
                                debug_assert!(
                                    work_charged <= SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET
                                );
                                pending.state = Some(SelectedNativeApplyResultState::Encoding {
                                    kind,
                                    session,
                                });
                                SelectedNativeApplySettlement::Pending
                            }
                            SelectedOwnedEtfEncodeProgress::NeedCapacity {
                                mut session,
                                work_charged,
                                required,
                            } => {
                                debug_assert!(
                                    work_charged <= SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET
                                );
                                match session.reserve_work_capacity(required) {
                                    Ok(()) => {
                                        pending.state =
                                            Some(SelectedNativeApplyResultState::Encoding {
                                                kind,
                                                session,
                                            });
                                        SelectedNativeApplySettlement::Pending
                                    }
                                    Err(error) => {
                                        Self::settle_selected_native_apply_encoding_failure(
                                        &mut pending,
                                        session.into_source(),
                                        dreamvm_node_substrate::NativeCallbackProjectionError::EncodingCapacity(error),
                                    );
                                        SelectedNativeApplySettlement::Settled
                                    }
                                }
                            }
                            SelectedOwnedEtfEncodeProgress::Ready {
                                encoded,
                                work_charged,
                            } => {
                                debug_assert!(
                                    work_charged <= SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET
                                );
                                let reply = pending
                                    .reply
                                    .take()
                                    .expect("one native result owns its reply until publication");
                                let result = dreamvm_node_substrate::SelectedNativeApplyReply::new(
                                    kind.public(),
                                    encoded,
                                );
                                if let Err(result) = reply.send_selected(result) {
                                    drop(result);
                                }
                                SelectedNativeApplySettlement::Settled
                            }
                            SelectedOwnedEtfEncodeProgress::Failed {
                                source,
                                error,
                                work_charged,
                            } => {
                                debug_assert!(
                                    work_charged <= SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET
                                );
                                Self::settle_selected_native_apply_encoding_failure(
                                    &mut pending,
                                    source,
                                    dreamvm_node_substrate::NativeCallbackProjectionError::Encoding(
                                        error,
                                    ),
                                );
                                SelectedNativeApplySettlement::Settled
                            }
                        }
                    }
                }
            }
        };
        match settlement {
            SelectedNativeApplySettlement::Settled => {
                self.io.pending_selected_native_apply_result_head = next;
                if next.is_none() {
                    self.io.pending_selected_native_apply_result_tail = None;
                }
                drop(pending);
            }
            SelectedNativeApplySettlement::Pending => {
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(key, crate::io::ApplyResultRoute::Native { pending })
                        .is_none(),
                    "one pending native result retains one route key"
                );
                self.arm_selected_native_continuation_retry();
            }
        }
        Some(settlement)
    }

    fn settle_selected_native_apply_encoding_failure(
        pending: &mut crate::io::SelectedNativeApplyResult,
        source: OwnedTerm,
        error: dreamvm_node_substrate::NativeCallbackProjectionError,
    ) {
        tracing::error!(
            target: "dreamvm_sched::native_callback",
            %error,
            "selected native callback result cannot be encoded"
        );
        if retire_selected_device_apply_value(source) {
            tracing::error!(
                target: "dreamvm_sched::native_callback",
                "selected native callback source retirement panicked after the earlier encoding failure"
            );
        }
        let reply = pending
            .reply
            .take()
            .expect("one native encoding failure owns its reply until terminal");
        if let Err(rejected) = reply.send_selected_failure(error) {
            drop(rejected);
        }
    }

    /// Attempt one destination-owned file-device result publication.
    ///
    /// `Retry` is returned only before mailbox publication. The route still
    /// owns its original result while the failed attempt's shared roles retire,
    /// so a later pass can repeat the exact transaction without rebuilding the
    /// tokenizer result or waking the device early.
    fn try_publish_selected_device_apply_route(
        &mut self,
        route: &crate::io::ApplyResultRoute,
    ) -> SelectedDeviceApplySettlement {
        let crate::io::ApplyResultRoute::Device {
            device_pid,
            token,
            pending: Some(outcome),
            ..
        } = route
        else {
            unreachable!("only a ready device apply route reaches publication")
        };
        let recipe =
            match dreamvm_nif::EncodeRecipe::try_from_borrowed(&SelectedDeviceApplyMessage {
                token: *token,
                outcome,
            }) {
                Ok(recipe) => recipe,
                Err(failure) => {
                    let (roles, rejection, incident) = failure.into_parts();
                    let retry = incident.is_none()
                        && rejection.is_some_and(|rejection| {
                            matches!(
                                rejection,
                                dreamvm_nif::EncodeRejection::Storage
                                    | dreamvm_nif::EncodeRejection::Plan(
                                        RegionSetTermBuildRejection::Allocation
                                    )
                            )
                        });
                    let retirement_incident = retire_selected_device_apply_value(roles);
                    let encoder_incident = incident.is_some();
                    if let Some(incident) = incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if retirement_incident || encoder_incident {
                        return SelectedDeviceApplySettlement::Settled;
                    }
                    if retry {
                        return SelectedDeviceApplySettlement::Retry;
                    }
                    tracing::error!(
                        target: "dreamvm_sched::file_device",
                        "selected device apply-result preparation failed structurally"
                    );
                    return SelectedDeviceApplySettlement::Settled;
                }
            };
        let (owned, plan) = recipe.into_parts();
        #[cfg(test)]
        let publication_fault = self.io.selected_device_apply_publication_fault.take();
        #[cfg(test)]
        if matches!(
            publication_fault,
            Some(crate::io::SelectedDeviceApplyPublicationFault::Structural)
        ) {
            if retire_selected_device_apply_value((owned, plan)) {
                return SelectedDeviceApplySettlement::Settled;
            }
            return match publication_fault.expect("one selected fault was matched") {
                crate::io::SelectedDeviceApplyPublicationFault::Structural => {
                    tracing::error!(
                        target: "dreamvm_sched::file_device",
                        "selected device apply-result publication failed structurally"
                    );
                    SelectedDeviceApplySettlement::Settled
                }
                crate::io::SelectedDeviceApplyPublicationFault::Postcommit => {
                    unreachable!("a postcommit fault reaches the destination transaction")
                }
                crate::io::SelectedDeviceApplyPublicationFault::RootScratch => {
                    unreachable!("a root-scratch fault reaches the destination transaction")
                }
            };
        }
        let publication = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.kernel.publish_selected_device_apply_message(
                device_pid,
                plan,
                owned,
                #[cfg(test)]
                matches!(
                    publication_fault,
                    Some(crate::io::SelectedDeviceApplyPublicationFault::RootScratch)
                ),
                #[cfg(test)]
                matches!(
                    publication_fault,
                    Some(crate::io::SelectedDeviceApplyPublicationFault::Postcommit)
                ),
            )
        }));
        match publication {
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                SelectedDeviceApplySettlement::Settled
            }
            Ok(crate::process_kernel::SelectedDeviceApplyPublication::Retry) => {
                SelectedDeviceApplySettlement::Retry
            }
            Ok(crate::process_kernel::SelectedDeviceApplyPublication::Absent {
                retirement_incident,
            }) => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::file_device",
                        "absent selected Device retired a temporary apply-result role with an incident"
                    );
                }
                SelectedDeviceApplySettlement::Settled
            }
            Ok(crate::process_kernel::SelectedDeviceApplyPublication::Fatal {
                failure,
                retirement_incident,
            }) => {
                tracing::error!(
                    target: "dreamvm_sched::file_device",
                    ?failure,
                    retirement_incident,
                    "selected device apply-result publication failed structurally"
                );
                SelectedDeviceApplySettlement::Settled
            }
            Ok(crate::process_kernel::SelectedDeviceApplyPublication::Published {
                outcome,
                postcommit_failure,
            }) => {
                if outcome.retirement_incident || postcommit_failure.is_some() {
                    tracing::error!(
                        target: "dreamvm_sched::file_device",
                        retirement_incident = outcome.retirement_incident,
                        ?postcommit_failure,
                        "selected device apply-result publication completed with a contained incident"
                    );
                }
                SelectedDeviceApplySettlement::Settled
            }
        }
    }

    /// Complete the existing native callback catch shape for an absent target.
    ///
    /// The HostOp head retains the same result holder while its canonical ETF
    /// cursor advances. No runner identity or second result queue is minted for
    /// a call that never admits execution. Legacy native callbacks return
    /// `{'EXIT', undef}` for this input, distinct from a structural failure.
    fn finish_selected_unresolved_apply(
        &mut self,
        route: crate::io::ApplyResultRoute,
    ) -> Option<crate::io::ApplyResultRoute> {
        use crate::io::{SelectedNativeApplyResultKind, SelectedNativeApplyResultState};
        let crate::io::ApplyResultRoute::Native { mut pending } = route else {
            self.fail_selected_apply_result_route(route);
            return None;
        };
        if pending
            .reply
            .as_ref()
            .is_none_or(dreamvm_node_substrate::NativeCallbackSender::is_closed)
        {
            return None;
        }
        let state = pending
            .state
            .take()
            .expect("one unresolved reply owns its state");
        let session = match state {
            SelectedNativeApplyResultState::Awaiting => {
                SelectedOwnedEtfEncodeSession::new(OwnedTerm::portable_atom(Atom::known("undef")))
            }
            SelectedNativeApplyResultState::Encoding { kind, session } => {
                assert_eq!(kind, SelectedNativeApplyResultKind::CaughtExit);
                session
            }
        };
        match session.resume(SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET) {
            SelectedOwnedEtfEncodeProgress::Pending { session, .. } => {
                pending.state = Some(SelectedNativeApplyResultState::Encoding {
                    kind: SelectedNativeApplyResultKind::CaughtExit,
                    session,
                });
                Some(crate::io::ApplyResultRoute::Native { pending })
            }
            SelectedOwnedEtfEncodeProgress::NeedCapacity {
                mut session,
                required,
                ..
            } => {
                if let Err(error) = session.reserve_work_capacity(required) {
                    Self::settle_selected_native_apply_encoding_failure(
                        &mut pending,
                        session.into_source(),
                        dreamvm_node_substrate::NativeCallbackProjectionError::EncodingCapacity(
                            error,
                        ),
                    );
                    return None;
                }
                pending.state = Some(SelectedNativeApplyResultState::Encoding {
                    kind: SelectedNativeApplyResultKind::CaughtExit,
                    session,
                });
                Some(crate::io::ApplyResultRoute::Native { pending })
            }
            SelectedOwnedEtfEncodeProgress::Ready { encoded, .. } => {
                let reply = pending
                    .reply
                    .take()
                    .expect("one unresolved reply publishes once");
                let result = dreamvm_node_substrate::SelectedNativeApplyReply::new(
                    dreamvm_node_substrate::SelectedNativeApplyOutcome::CaughtExit,
                    encoded,
                );
                if let Err(result) = reply.send_selected(result) {
                    drop(result);
                }
                None
            }
            SelectedOwnedEtfEncodeProgress::Failed { source, error, .. } => {
                Self::settle_selected_native_apply_encoding_failure(
                    &mut pending,
                    source,
                    dreamvm_node_substrate::NativeCallbackProjectionError::Encoding(error),
                );
                None
            }
        }
    }

    /// Terminalize one selected apply-result route without crossing a mailbox
    /// or raw-term boundary.
    fn fail_selected_apply_result_route(&mut self, route: crate::io::ApplyResultRoute) {
        match route {
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: None,
                pending_next: None,
            } => {
                // file_io_server catches a failed tokenizer apply and sends
                // {error, Func} to the waiting io caller. Feed that same
                // caught-exit shape through the destination-owned device
                // mailbox transaction, including its retry FIFO.
                let Some(key) = self.apply_result_route_key(&device_pid) else {
                    return;
                };
                let route = crate::io::ApplyResultRoute::Device {
                    device_pid,
                    token,
                    pending: Some(crate::io::SelectedDeviceApplyOutcome::raised(
                        OwnedTerm::portable_atom(Atom::known("undef")),
                    )),
                    pending_next: None,
                };
                self.settle_or_retain_selected_device_apply_route(key, route);
            }
            crate::io::ApplyResultRoute::Device { .. } => {
                unreachable!("a completed device terminal does not fail before publication")
            }
            #[cfg(test)]
            crate::io::ApplyResultRoute::Discard => {
                // These routes have no additive caller to resume.
            }
            crate::io::ApplyResultRoute::Native { pending } => {
                // Structural source or admission failure closes an unlinked
                // receiver. Absent targets use the retained undef terminal.
                assert!(
                    pending.is_awaiting(),
                    "generic native route failure is restricted to an unlinked awaiting owner"
                );
                drop(pending);
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                self.fail_selected_fiber_eval(fiber);
            }
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                self.fail_selected_eval_alias(alias);
            }
        }
    }

    fn fail_selected_fiber_eval(&mut self, fiber: DreamPid) {
        let pending = self.kernel.with_resident_mut(&fiber, |process| {
            if !matches!(process.fiber_park(), Some(FiberPark::EvalPending { .. })) {
                return false;
            }
            process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EvalUnavailable));
            true
        }) == Some(true);
        if !pending {
            return;
        }
        self.kernel.clear_fiber_wake(&fiber);
        self.kernel
            .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
    }

    /// Cross the selected Eval postlease gate into one private child admission.
    ///
    /// This runs only after the source fiber's running owner, heap scope, and
    /// complete root inventory have ended. A retry restores the exact canonical
    /// argument owners to the same fiber Task and keeps every callback behind
    /// its EvalPending park. A published child receives its route before any
    /// later scheduler slot can execute it.
    pub(super) fn start_selected_fiber_eval(
        &mut self,
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberEval,
    ) {
        let pending = self.kernel.with_resident(&fiber, |process| {
            matches!(process.fiber_park(), Some(FiberPark::EvalPending { .. }))
        }) == Some(true);
        if !pending {
            drop(request);
            return;
        }
        if dreamvm_timer::now_ms() >= request.deadline_ms {
            drop(request);
            let pending = self.kernel.with_resident_mut(&fiber, |process| {
                if !matches!(process.fiber_park(), Some(FiberPark::EvalPending { .. })) {
                    return false;
                }
                process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EvalTimedOut));
                true
            }) == Some(true);
            if pending {
                self.kernel.clear_fiber_wake(&fiber);
                self.kernel
                    .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
            }
            return;
        }
        if self.io.apply_result_routes.try_reserve(1).is_err() {
            self.restore_selected_fiber_eval_request(fiber, request);
            return;
        }

        match self.spawn_selected_fiber_eval_runner(request) {
            super::SelectedFiberEvalAdmission::Ready(runner) => {
                let route = crate::io::ApplyResultRoute::FiberEval {
                    fiber: fiber.clone(),
                };
                let key = self
                    .apply_result_route_key(&runner)
                    .expect("a selected Eval runner belongs to this VM");
                self.register_apply_runner_for_route(&route, &runner);
                self.io.apply_result_routes.insert(key, route);
            }
            super::SelectedFiberEvalAdmission::Retry(request) => {
                self.restore_selected_fiber_eval_request(fiber, request);
            }
            super::SelectedFiberEvalAdmission::Unavailable(request) => {
                self.complete_selected_fiber_eval_undef(fiber, request);
            }
            super::SelectedFiberEvalAdmission::Fatal => {
                self.terminate_process_immediately(&fiber, ExitReason::SystemLimit);
            }
        }
    }

    fn complete_selected_fiber_eval_undef(
        &mut self,
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberEval,
    ) {
        // OTP error_handler:raise_undef_exception/3 retains the requested MFA
        // and original arguments in the first frame, even without an export.
        let recipe =
            match dreamvm_nif::EncodeRecipe::try_from_borrowed(&SelectedOffVmEvalUndefStack {
                module: &request.module,
                function: &request.function,
                arguments: &request.arguments,
            }) {
                Ok(recipe) => recipe,
                Err(failure) => {
                    drop(failure);
                    self.restore_selected_fiber_eval_request(fiber, request);
                    return;
                }
            };
        let (owned, plan) = recipe.into_parts();
        match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            self.kernel.state().term_domain_lease(),
            owned,
            plan,
            |atom: erly_symbols::Atom| self.kernel.state().atom_table().intern(atom.as_str()),
        ) {
            Ok((stacktrace, retirement_incident)) => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::fiber_eval",
                        "undefined Eval stack retirement contained a panic"
                    );
                }
                self.deliver_selected_fiber_eval_raise(
                    fiber,
                    ExceptionClass::Error,
                    OwnedTerm::portable_atom(Atom::known("undef")),
                    stacktrace,
                );
                drop(request);
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                // This fixed encoder only clones retained roles and name facts.
                // Reconstructing it has no observable encoder side effects.
                drop((owned, plan));
                self.restore_selected_fiber_eval_request(fiber, request);
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                retirement_incident,
            }) => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::fiber_eval",
                        "undefined Eval stack publication contained a panic"
                    );
                }
                drop(request);
                self.terminate_process_immediately(&fiber, ExitReason::SystemLimit);
            }
        }
    }

    fn restore_selected_fiber_eval_request(
        &mut self,
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberEval,
    ) {
        let crate::task::PreparedResidentFiberEval {
            module,
            function,
            deadline_ms,
            arguments,
        } = request;
        let pending = crate::task::PendingResidentFiberEval::from_parts(
            module,
            function,
            deadline_ms,
            Vec::new(),
            None,
            arguments,
        );
        let installed = self.kernel.with_beam_task_mut(&fiber, |task| {
            assert!(
                task.pending_resident_materialization
                    .replace(crate::task::PendingResidentMaterialization::FiberEval(
                        pending
                    ))
                    .is_none(),
                "one selected Eval retains one postlease retry"
            );
        });
        if installed.is_none() {
            return;
        }
        self.kernel
            .with_rescheduled_resident_mut(&fiber, |process| {
                process.status = ProcessStatus::Runnable;
            });
    }

    /// Resolve a destination under the original process after source preparation.
    pub(super) fn start_selected_fiber_resolver(
        &mut self,
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberResolver,
    ) {
        let pending = self.kernel.with_resident(&fiber, |process| {
            matches!(process.fiber_park(), Some(FiberPark::ResolverPending))
        }) == Some(true);
        if !pending {
            drop(request);
            return;
        }
        if self.apply_selected_fiber_as_process(
            &fiber,
            dreamvm_messaging::ProcessApplyTarget::Mfa {
                module: request.module,
                function: erly_symbols::Atom::known("whereis_name"),
            },
            dreamvm_messaging::ProcessApplyArguments::Owned(vec![request.name]),
            true,
        ) {
            self.kernel
                .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
        }
    }

    fn fail_selected_eval_alias(&mut self, alias: DreamRef) {
        self.complete_selected_eval_alias(
            alias,
            dreamvm_process::SelectedEvalCompletion::SystemLimit,
        );
    }

    fn complete_selected_eval_alias(
        &mut self,
        alias: DreamRef,
        completion: dreamvm_process::SelectedEvalCompletion,
    ) {
        if let Some(alias_parts) = alias.local_parts(self.kernel.state().identity_domain()) {
            self.io.eval_runners.remove(alias_parts);
        }
        if let Some(sender) = self.kernel.state_mut().take_channel_alias(&alias) {
            sender.complete_eval(completion);
        } else {
            drop(completion);
        }
    }

    /// Route one selected transient-applier exception through the same
    /// destination-owned device terminal as a normal return.
    pub(super) fn route_transient_apply_exception(
        &mut self,
        pid: &DreamPid,
        class: ExceptionClass,
        reason: OwnedTerm,
        stacktrace: OwnedTerm,
        caught_reason: OwnedTerm,
    ) -> bool {
        if self.io.apply_result_routes.is_empty() {
            return false;
        }
        let Some(key) = self.apply_result_route_key(pid) else {
            return false;
        };
        let Some(route) = self.io.apply_result_routes.remove(&key) else {
            return false;
        };
        match route {
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: Some(pending),
                pending_next,
            } => {
                retire_selected_device_apply_value((class, reason, stacktrace, caught_reason));
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(
                            key,
                            crate::io::ApplyResultRoute::Device {
                                device_pid,
                                token,
                                pending: Some(pending),
                                pending_next,
                            },
                        )
                        .is_none(),
                    "one retained device exception keeps its route key"
                );
            }
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: None,
                pending_next: None,
            } => {
                retire_selected_device_apply_value((class, reason, stacktrace));
                let route = crate::io::ApplyResultRoute::Device {
                    device_pid,
                    token,
                    pending: Some(crate::io::SelectedDeviceApplyOutcome::raised(caught_reason)),
                    pending_next: None,
                };
                self.settle_or_retain_selected_device_apply_route(key, route);
            }
            crate::io::ApplyResultRoute::Native { mut pending } if pending.is_awaiting() => {
                retire_selected_device_apply_value((class, reason, stacktrace));
                pending.state = Some(crate::io::SelectedNativeApplyResultState::Encoding {
                    kind: crate::io::SelectedNativeApplyResultKind::CaughtExit,
                    session: SelectedOwnedEtfEncodeSession::new(caught_reason),
                });
                self.enqueue_selected_native_apply_result(key, pending, true);
            }
            crate::io::ApplyResultRoute::Native { pending } => {
                retire_selected_device_apply_value((class, reason, stacktrace, caught_reason));
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(key, crate::io::ApplyResultRoute::Native { pending })
                        .is_none(),
                    "a duplicate native exception restores its linked encoding route"
                );
            }
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                drop(caught_reason);
                self.complete_selected_eval_alias(
                    alias,
                    dreamvm_process::SelectedEvalCompletion::Raise {
                        class,
                        reason,
                        stacktrace,
                    },
                );
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                drop(caught_reason);
                self.deliver_selected_fiber_eval_raise(fiber, class, reason, stacktrace);
            }
            route => {
                drop((class, reason, stacktrace, caught_reason));
                self.fail_selected_apply_result_route(route);
            }
        }
        true
    }

    fn deliver_selected_fiber_eval_return(&mut self, fiber: DreamPid, result: OwnedTerm) {
        let now = dreamvm_timer::now_ms();
        let delivered = self.kernel.with_resident_mut(&fiber, |process| {
            let Some(FiberPark::EvalPending { deadline_ms, .. }) = process.fiber_park() else {
                return false;
            };
            let outcome = if now >= *deadline_ms {
                drop(result);
                FiberDeliver::EvalTimedOut
            } else {
                FiberDeliver::EvalReturn(result)
            };
            process.set_fiber_park(FiberPark::Deliver(outcome));
            true
        }) == Some(true);
        if delivered {
            self.kernel.clear_fiber_wake(&fiber);
            self.kernel
                .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
        }
    }

    fn deliver_selected_fiber_eval_raise(
        &mut self,
        fiber: DreamPid,
        class: ExceptionClass,
        reason: OwnedTerm,
        stacktrace: OwnedTerm,
    ) {
        let now = dreamvm_timer::now_ms();
        let delivered = self.kernel.with_resident_mut(&fiber, |process| {
            let Some(FiberPark::EvalPending { deadline_ms, .. }) = process.fiber_park() else {
                return false;
            };
            let outcome = if now >= *deadline_ms {
                drop((reason, stacktrace));
                FiberDeliver::EvalTimedOut
            } else {
                FiberDeliver::EvalRaised {
                    class,
                    reason,
                    stacktrace,
                }
            };
            process.set_fiber_park(FiberPark::Deliver(outcome));
            true
        }) == Some(true);
        if delivered {
            self.kernel.clear_fiber_wake(&fiber);
            self.kernel
                .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
        }
    }

    fn apply_process_monitor(
        &mut self,
        watcher: &DreamPid,
        target: &DreamPid,
        ref_: DreamRef,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        let Some(watcher_key) = self.local_pid_key(watcher) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        if !self.is_local_ref(&ref_) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if target
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
        {
            if self.kernel.owner_route_is_moving(target) {
                self.kernel
                    .retain_pending_host_monitor(HostOp::CommitMonitor {
                        from: watcher.clone(),
                        target: HostMonitorTarget::Pid(target.clone()),
                        ref_,
                    });
                self.arm_selected_native_continuation_retry();
                return Ok(ProcessEffectOutcome::Done);
            }
            let routed_monitor = CrossSchedSignal::Monitor {
                target: target.clone(),
                from: watcher.clone(),
                mref: ref_.clone(),
                registered_name: None,
            };
            let routed = self.kernel.try_route_cross_sched(routed_monitor);
            if routed {
                self.kernel.with_resident_mut(watcher_key, |process| {
                    process
                        .rare_mut()
                        .monitors_out
                        .insert(ref_.clone(), OutgoingMonitorTarget::Pid(target.clone()));
                });
                return Ok(ProcessEffectOutcome::Done);
            }
            if self
                .kernel
                .with_resident_ops(|residents| residents.monitor(watcher, target, ref_.clone()))
                .is_none()
            {
                match self.kernel.publish_selected_immediate_monitor_down(
                    watcher_key,
                    &ref_,
                    MonitorObject::Pid(target.clone()),
                    Atom::known("noproc"),
                ) {
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Retry => {
                        return Err(ProcessEffectError::EncodingUnavailable);
                    }
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                        incident: None,
                        ..
                    } => {}
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                        incident: Some(incident),
                        ..
                    }
                    | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                        incident: Some(incident),
                        ..
                    } => {
                        self.terminate_process_immediately_with_incident(
                            watcher_key,
                            ExitReason::SystemLimit,
                            incident,
                        );
                    }
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                        incident: None,
                        ..
                    } => {
                        self.terminate_process_immediately(watcher_key, ExitReason::SystemLimit);
                    }
                }
            }
            return Ok(ProcessEffectOutcome::Done);
        }
        if !self.kernel.state().has_distribution_identity() {
            return Err(ProcessEffectError::RemoteUnsupported);
        }

        self.kernel.with_resident_mut(watcher_key, |process| {
            process
                .rare_mut()
                .monitors_out
                .insert(ref_.clone(), OutgoingMonitorTarget::Pid(target.clone()));
        });
        NodeName::from_atom(target.node_atom())
            .map_err(|_| ProcessEffectError::RemoteUnsupported)?;
        self.kernel
            .state_mut()
            .queue_dist_monitor(PendingDistMonitor {
                connection_epoch: None,
                watcher: watcher.clone(),
                target: DistMonitorTarget::Pid(target.clone()),
                ref_,
            });
        dreamvm_bif_erlang::lifecycle::enqueue_auto_connect(target.node_atom().as_str());
        Ok(ProcessEffectOutcome::Done)
    }

    fn apply_process_link(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        let Some(from_key) = self.local_pid_key(from) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        if !self.kernel.resident_is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if to
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
        {
            if !self.kernel.resident_is_alive_observed(to) {
                return Err(ProcessEffectError::NoProcess);
            }
            if self.kernel.owner_route_is_moving(to) {
                self.kernel
                    .retain_pending_host_link(from.clone(), to.clone());
                self.arm_selected_native_continuation_retry();
                return Ok(ProcessEffectOutcome::Done);
            }
            let routed_link = CrossSchedSignal::Link {
                target: to.clone(),
                from: from.clone(),
            };
            if self.kernel.try_route_cross_sched(routed_link) {
                self.kernel.with_resident_mut(from_key, |process| {
                    let rare = process.rare_mut();
                    rare.links.insert(to.clone());
                    rare.links_unlinking.remove(to);
                });
                return Ok(ProcessEffectOutcome::Done);
            }
            return if self
                .kernel
                .with_resident_ops(|residents| residents.link(from_key, to))
            {
                Ok(ProcessEffectOutcome::Done)
            } else {
                Err(ProcessEffectError::NoProcess)
            };
        }
        if !self.kernel.state().has_distribution_identity() {
            return Err(ProcessEffectError::RemoteUnsupported);
        }

        self.kernel.with_resident_mut(from_key, |process| {
            let rare = process.rare_mut();
            rare.links.insert(to.clone());
            rare.links_unlinking.remove(to);
        });
        self.kernel.state_mut().queue_dist_link(PendingDistLink {
            target_node: NodeName::from_atom(to.node_atom())
                .map_err(|_| ProcessEffectError::RemoteUnsupported)?,
            local: from.clone(),
            remote: to.clone(),
        });
        Ok(ProcessEffectOutcome::Done)
    }

    /// Validate an async link without publishing either half.
    fn validate_process_link(
        &self,
        from: &DreamPid,
        to: &DreamPid,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        let Some(from_key) = self.local_pid_key(from) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        if !self.kernel.resident_is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if to
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
        {
            return if self.kernel.resident_is_alive_observed(to) {
                let commit = from != to
                    && self
                        .kernel
                        .with_resident(from_key, |process| {
                            process
                                .rare_opt()
                                .is_none_or(|rare| !rare.links.contains(to))
                        })
                        .unwrap_or(true);
                Ok(ProcessEffectOutcome::LinkPrepared { commit })
            } else {
                Err(ProcessEffectError::NoProcess)
            };
        }
        if self.kernel.state().has_distribution_identity() {
            let commit = self
                .kernel
                .with_resident(from_key, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(to))
                })
                .unwrap_or(true);
            Ok(ProcessEffectOutcome::LinkPrepared { commit })
        } else {
            Err(ProcessEffectError::RemoteUnsupported)
        }
    }

    /// Publish a validated link without another fallible acknowledgement.
    fn commit_process_link(&mut self, from: &DreamPid, to: &DreamPid) {
        if self.kernel.owner_route_is_moving(to) {
            self.kernel
                .retain_pending_host_link(from.clone(), to.clone());
            self.arm_selected_native_continuation_retry();
            return;
        }
        // An earlier selected exit may still own destination staging. Fold
        // that exact local owner's signals before observing liveness, just as
        // the target handles an ordered link after its older exit in OTP.
        if self.kernel.home_is_local(to) && self.kernel.contains_resident(to) {
            self.kernel.drain_selected_process_signals_with_ports(
                to,
                None,
                &mut self.io.port_table,
                &self.env.socket_delivery_registry,
            );
            let older_prefix_pending = self
                .kernel
                .with_resident(to, |process| {
                    process.has_staged_arrival()
                        || process.has_deferred_message_builders()
                        || process.has_pending_signals()
                })
                .unwrap_or(false)
                || self.kernel.resident_has_pending_service(to);
            if older_prefix_pending && self.kernel.resident_is_alive(to) {
                let _ =
                    self.kernel
                        .nominate_pending_resident_service(to, 0, dreamvm_timer::now_ms());
                self.kernel
                    .retain_pending_host_link(from.clone(), to.clone());
                return;
            }
        }
        if to
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
            && !self
                .kernel
                .with_resident_ops(|residents| residents.is_alive_observed(to))
        {
            self.publish_link_noproc(from, to);
            return;
        }
        match self.apply_process_link(from, to) {
            Ok(ProcessEffectOutcome::Done) => {}
            Err(ProcessEffectError::NoProcess) => {
                // The target exited after validation. OTP has already created
                // the source half at this point and reports the race as a linked
                // noproc exit, not a second synchronous error.
                self.publish_link_noproc(from, to);
            }
            Err(ProcessEffectError::ProcessGone | ProcessEffectError::RemoteUnsupported) => {}
            Ok(other) => unreachable!("link commit returned {other:?}"),
            Err(other) => unreachable!("link commit returned {other:?}"),
        }
    }

    fn publish_link_noproc(&mut self, from: &DreamPid, to: &DreamPid) {
        let Some(from_key) = self.local_pid_key(from) else {
            return;
        };

        {
            let reason = OwnedTerm::portable_atom(Atom::known("noproc"));
            match self
                .kernel
                .publish_selected_cross_sched_exit(from_key, to, reason, true, false)
            {
                crate::process_kernel::SelectedInboundExitPublication::Settled {
                    incident: None,
                    ..
                } => {
                    self.kernel.with_resident_mut(from_key, |process| {
                        process.rare_mut().links.insert(to.clone());
                    });
                }
                crate::process_kernel::SelectedInboundExitPublication::Settled {
                    incident: Some(incident),
                    ..
                }
                | crate::process_kernel::SelectedInboundExitPublication::Fatal {
                    incident: Some(incident),
                    ..
                } => self.terminate_process_immediately_with_incident(
                    from_key,
                    ExitReason::SystemLimit,
                    incident,
                ),
                crate::process_kernel::SelectedInboundExitPublication::Retry
                | crate::process_kernel::SelectedInboundExitPublication::Fatal {
                    incident: None,
                    ..
                } => self.terminate_process_immediately(from_key, ExitReason::SystemLimit),
            }
        }
    }

    fn apply_process_unlink(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        let Some(from_key) = self.local_pid_key(from) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        if !self.kernel.resident_is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if to
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
        {
            if self.kernel.owner_route_is_moving(to) {
                self.kernel
                    .retain_pending_host_unlink(from.clone(), to.clone(), None);
                self.arm_selected_native_continuation_retry();
                return Ok(ProcessEffectOutcome::Done);
            }
            let (linked, unlinking) = self
                .kernel
                .with_resident(from_key, |process| {
                    process.rare_opt().map_or((false, false), |rare| {
                        (
                            rare.links.contains(to),
                            rare.links_unlinking.contains_key(to),
                        )
                    })
                })
                .unwrap_or((false, false));
            if linked && !unlinking && !self.kernel.home_is_local(to) {
                let id = self
                    .kernel
                    .with_resident(from_key, dreamvm_process::Process::next_unlink_id)
                    .expect("a linked resident retains its unlink counter");
                if self.kernel.try_route_cross_sched(CrossSchedSignal::Unlink {
                    target: to.clone(),
                    from: from.clone(),
                    id,
                }) {
                    self.kernel.with_resident_mut(from_key, |process| {
                        process.rare_mut().links_unlinking.insert(to.clone(), id);
                    });
                    return Ok(ProcessEffectOutcome::Done);
                }
            }
            let _ = self
                .kernel
                .with_resident_ops(|residents| residents.unlink(from, to));
            return Ok(ProcessEffectOutcome::Done);
        }
        if !self.kernel.state().has_distribution_identity() {
            return Err(ProcessEffectError::RemoteUnsupported);
        }

        let Some(link_state) = self.kernel.with_resident(from_key, |process| {
            process.rare_opt().map(|rare| {
                (
                    rare.links.contains(to),
                    rare.links_unlinking.contains_key(to),
                )
            })
        }) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        let Some((linked, unlinking)) = link_state else {
            return Ok(ProcessEffectOutcome::Done);
        };
        if !linked || unlinking {
            return Ok(ProcessEffectOutcome::Done);
        }
        let id = self
            .kernel
            .with_resident(from_key, dreamvm_process::Process::next_unlink_id)
            .expect("a linked resident retains its unlink counter");
        self.kernel.with_resident_mut(from_key, |process| {
            process.rare_mut().links_unlinking.insert(to.clone(), id);
        });
        self.kernel
            .state_mut()
            .queue_dist_unlink(PendingDistUnlink {
                target_node: NodeName::from_atom(to.node_atom())
                    .map_err(|_| ProcessEffectError::RemoteUnsupported)?,
                id,
                local: from.clone(),
                remote: to.clone(),
            });
        Ok(ProcessEffectOutcome::Done)
    }

    /// Validate a deferred monitor without making it observable.
    fn validate_host_monitor(
        &self,
        from: &DreamPid,
        target: &HostMonitorTarget,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        if self.local_pid_key(from).is_none() {
            return Err(ProcessEffectError::ProcessGone);
        }
        if !self.kernel.resident_is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        match target {
            HostMonitorTarget::Pid(pid)
                if pid
                    .local_parts(self.kernel.state().identity_domain())
                    .is_none()
                    && !self.kernel.state().has_distribution_identity() =>
            {
                Err(ProcessEffectError::RemoteUnsupported)
            }
            HostMonitorTarget::Pid(_) | HostMonitorTarget::Name(_) => {
                Ok(ProcessEffectOutcome::Done)
            }
        }
    }

    /// Settle the older selected prefix before admitting a local monitor.
    fn host_monitor_older_prefix_pending(&mut self, target: &HostMonitorTarget) -> bool {
        let HostMonitorTarget::Pid(target_pid) = target else {
            return false;
        };
        if self.kernel.owner_route_is_moving(target_pid) {
            self.arm_selected_native_continuation_retry();
            return true;
        }
        if !self.kernel.home_is_local(target_pid) || !self.kernel.contains_resident(target_pid) {
            return false;
        }
        self.kernel.drain_selected_process_signals_with_ports(
            target_pid,
            None,
            &mut self.io.port_table,
            &self.env.socket_delivery_registry,
        );
        let older_prefix_pending = self
            .kernel
            .with_resident(target_pid, |process| {
                process.has_staged_arrival()
                    || process.has_deferred_message_builders()
                    || process.has_pending_signals()
            })
            .unwrap_or(false)
            || self.kernel.resident_has_pending_service(target_pid);
        if older_prefix_pending && self.kernel.resident_is_alive(target_pid) {
            let _ = self.kernel.nominate_pending_resident_service(
                target_pid,
                0,
                dreamvm_timer::now_ms(),
            );
            return true;
        }
        false
    }

    /// Apply a [`HostOp::Monitor`] (local primitive or remote dist queue).
    fn apply_host_monitor(
        &mut self,
        from: DreamPid,
        target: HostMonitorTarget,
        ref_: DreamRef,
        ack: Option<ProcessEffectAck>,
    ) {
        let Some(from_key) = self.local_pid_key(&from) else {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        };
        if ref_
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        if !self.kernel.resident_is_alive(&from) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        match target {
            HostMonitorTarget::Pid(target_pid) => {
                let outcome = self.apply_process_monitor(&from, &target_pid, ref_.clone());
                match (ack, outcome) {
                    (Some(ack), outcome) => ack.complete(outcome),
                    (None, Err(ProcessEffectError::RemoteUnsupported)) => {
                        // `DreamSubstrateTx::monitor` is intentionally
                        // push-only: it has already returned the reference and
                        // has no acknowledgement channel on which to surface
                        // this scheduler-side refusal. Match monitor/2 by
                        // resolving that reference with an immediate DOWN.

                        match self.kernel.publish_selected_immediate_monitor_down(
                            from_key,
                            &ref_,
                            MonitorObject::Pid(target_pid),
                            Atom::known("noconnection"),
                        ) {
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                                incident: None,
                                ..
                            } => {}
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                                incident: Some(incident),
                                ..
                            }
                            | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                                incident: Some(incident),
                                ..
                            } => self.terminate_process_immediately_with_incident(
                                from_key,
                                ExitReason::SystemLimit,
                                incident,
                            ),
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Retry
                            | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                                incident: None,
                                ..
                            } => self.terminate_process_immediately(
                                from_key,
                                ExitReason::SystemLimit,
                            ),
                        }
                    }

                    (None, Err(ProcessEffectError::EncodingUnavailable)) => {
                        self.terminate_process_immediately(from_key, ExitReason::SystemLimit)
                    }
                    (None, _) => {}
                }
            }
            HostMonitorTarget::Name(name) => {
                // Local registered name (the seam's MonitorTarget::Name is
                // always local; remote named monitoring is a distribution op,
                // not a substrate op). The DOWN object
                // for a name-target monitor is `{Name, node()}`, not the
                // resolved pid, and an unregistered name fires a synchronous
                // `DOWN(noproc)` (OTP `erts_monitor` resolves the name at
                // monitor-creation time and delivers the noproc DOWN on a miss).
                let name_idx = AtomIndex::pack(name, 0, 0);
                let outcome = if !self.kernel.monitor_by_name(&from, &name_idx, ref_.clone()) {
                    // Unregistered (or raced-to-exit) name: deliver the
                    // synchronous noproc DOWN carrying the `{Name, node()}`
                    // object + wake the watcher.

                    {
                        let node = AtomIndex::pack(self.kernel.state().local_node(), 0, 0);
                        match self.kernel.publish_selected_immediate_monitor_down(
                            from_key,
                            &ref_,
                            MonitorObject::Name {
                                name: name_idx,
                                node,
                            },
                            Atom::known("noproc"),
                        ) {
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Retry => {
                                Err(ProcessEffectError::EncodingUnavailable)
                            }
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                                incident: None,
                                ..
                            } => Ok(ProcessEffectOutcome::Done),
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                                incident: Some(incident),
                                ..
                            }
                            | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                                incident: Some(incident),
                                ..
                            } => {
                                self.terminate_process_immediately_with_incident(
                                    from_key,
                                    ExitReason::SystemLimit,
                                    incident,
                                );
                                Ok(ProcessEffectOutcome::Done)
                            }
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                                incident: None,
                                ..
                            } => {
                                self.terminate_process_immediately(
                                    from_key,
                                    ExitReason::SystemLimit,
                                );
                                Ok(ProcessEffectOutcome::Done)
                            }
                        }
                    }
                } else {
                    Ok(ProcessEffectOutcome::Done)
                };
                match (ack, outcome) {
                    (Some(ack), outcome) => ack.complete(outcome),

                    (None, Err(ProcessEffectError::EncodingUnavailable)) => {
                        self.terminate_process_immediately(from_key, ExitReason::SystemLimit)
                    }
                    (None, _) => {}
                }
            }
        }
    }

    /// Apply a [`HostOp::Demonitor`].
    ///
    /// The host holds only the monitor `ref_` (the trait is `demonitor(from,
    /// ref)`); the local resident demonitor primitive needs the target
    /// pid. Resolve the target from the observer's `monitors_out[ref]`. If the
    /// observer no longer holds the ref (already demonitored / observer gone),
    /// it is a no-op locally. A remote target routes onto the dist-demonitor
    /// queue before the observer-side record is removed.
    fn apply_host_demonitor(
        &mut self,
        from: DreamPid,
        ref_: DreamRef,
        ack: Option<ProcessEffectAck>,
    ) {
        if self.local_pid_key(&from).is_none() {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        if !self.kernel.resident_is_alive(&from) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }

        let active = match self.kernel.commit_selected_host_demonitor(&from, &ref_) {
            Ok(active) => active,
            Err(()) => {
                if let Some(ack) = ack {
                    ack.complete(Err(ProcessEffectError::EncodingUnavailable));
                } else {
                    self.terminate_process_immediately(&from, ExitReason::SystemLimit);
                }
                return;
            }
        };
        if let Some(ack) = ack {
            ack.complete(Ok(ProcessEffectOutcome::Demonitored(active)));
        }
    }

    /// Apply one selected inbound message while retaining the exact FIFO head
    /// across destination-capacity and resident-owner retry.
    ///
    /// `Ok(())` commits or deliberately drops the front according to OTP's
    /// dead-pid, absent-name, and absent-alias rules. `Err(event)` returns the
    /// untouched front to [`dreamvm_resources::DistInboxReceiver`]. Only the
    /// live selected message family is admitted here; later event families
    /// remain durably blocked behind their original front until they acquire a
    /// selected consumer.
    // Restore the original ingress owner on refusal without allocating.
    #[allow(clippy::result_large_err)]
    fn apply_selected_dist_event(&mut self, event: DistEvent) -> Result<(), DistEvent> {
        // Select the physical birth owner before reply admission or importing
        // arguments. Invalid targets stay here for the original badopt reply;
        // zero leaves placement unbound. Offline homes still service ingress.
        let requested_home = match &event {
            DistEvent::SpawnRequest {
                request: dreamvm_resources::SelectedInboundDistSpawnRequest::Build { options, .. },
                ..
            } => options
                .scheduler
                .filter(|requested| {
                    *requested != 0 && *requested <= self.scheduler_count() as usize
                })
                .map(|requested| requested - 1),
            _ => None,
        };
        if let Some(home) = requested_home
            && self.kernel.state().scheduler_home() != Some(home)
        {
            let Some((destination, notify)) = self
                .io
                .dist_inbox_routes
                .as_ref()
                .and_then(|routes| routes.get(home))
            else {
                return Err(event);
            };
            destination.try_push_one(event)?;
            notify.notify_one();
            return Ok(());
        }
        // Registered delivery selects its recipient once. Retrying ownership or
        // forwarding to a sibling must not look up a subsequently rebound name.
        let event = match event {
            DistEvent::RegSend { to_name, message } => {
                let Some(name) = self.env.atom_table.by_name(&to_name) else {
                    return Ok(());
                };
                let Some(RegName::Pid(to)) = self.kernel.services.whereis_name(&name) else {
                    return Ok(());
                };
                DistEvent::Send { to, message }
            }
            DistEvent::RegExit {
                name,
                from,
                envelope,
            } => {
                let Some(name) = self.env.atom_table.by_name(&name) else {
                    return Ok(());
                };
                let Some(RegName::Pid(to)) = self.kernel.services.whereis_name(&name) else {
                    return Ok(());
                };
                DistEvent::Exit {
                    to,
                    from,
                    envelope,
                    link_exit: false,
                }
            }
            event => event,
        };
        match &event {
            DistEvent::NodeUp {
                node,
                connection_id,
                is_hidden,
            } => self
                .apply_selected_nodeup_event(node, *connection_id, *is_hidden, true)
                .map_err(|()| event),
            DistEvent::NodeUpShard {
                node,
                connection_id,
                is_hidden,
            } => self
                .apply_selected_nodeup_event(node, *connection_id, *is_hidden, false)
                .map_err(|()| event),
            DistEvent::NodeDown { .. } => self
                .apply_selected_nodedown_event(&event, true)
                .map_err(|()| event),
            DistEvent::NodeDownShard { .. } => self
                .apply_selected_nodedown_event(&event, false)
                .map_err(|()| event),
            DistEvent::MonitorNodeConnectFailed { primary, .. } => self
                .apply_selected_nodedown_event(&event, *primary)
                .map_err(|()| event),
            DistEvent::Send { to, message } => {
                if match self.forward_dist_event_to_owner(&event, to) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                self.publish_selected_dist_message(to, message.clone())
                    .map_err(|_| event)
            }
            DistEvent::AliasSend { alias, message } => {
                let Some(target) = self.kernel.state().resolve_alias(alias) else {
                    return match self
                        .kernel
                        .publish_selected_channel_alias_envelope(alias, message.clone())
                    {
                        crate::process_kernel::SelectedInboundChannelAliasPublication::Missing => {
                            Ok(())
                        }
                        crate::process_kernel::SelectedInboundChannelAliasPublication::Retry => {
                            Err(event)
                        }
                        crate::process_kernel::SelectedInboundChannelAliasPublication::Installed {
                            retirement_incident,
                        } => {
                            if retirement_incident {
                                tracing::error!(
                                    target: "dreamvm_sched::distribution",
                                    "inbound channel alias build contained a retirement panic"
                                );
                            }
                            Ok(())
                        }
                        crate::process_kernel::SelectedInboundChannelAliasPublication::Fatal {
                            retirement_incident,
                            incident,
                        } => {
                            if let Some(incident) = incident {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                retirement_incident,
                                "inbound channel alias publication failed after qualification"
                            );
                            Ok(())
                        }
                    };
                };
                if match self.forward_dist_event_to_owner(&event, &target) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                let priority = self.kernel.state().is_priority_alias(alias);
                self.publish_selected_dist_message(&target, message.clone().gate_priority(priority))
                    .map_err(|_| event)
            }
            DistEvent::Exit {
                to,
                from,
                envelope,
                link_exit,
            } => {
                if match self.forward_dist_event_to_owner(&event, to) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_exit(
                    to,
                    from,
                    envelope.clone(),
                    *link_exit,
                    crate::process_kernel::SelectedInboundExitTargetKind::Process,
                ) {
                    crate::process_kernel::SelectedInboundExitPublication::Settled {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound exit published with a contained wake incident"
                            );
                        }
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound exit build contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundExitPublication::Retry => Err(event),
                    crate::process_kernel::SelectedInboundExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            retirement_incident,
                            "inbound exit publication failed after source qualification"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::RegSend { .. } | DistEvent::RegExit { .. } => {
                unreachable!("registered delivery is qualified before routing")
            }
            DistEvent::AliasExit {
                alias,
                from,
                envelope,
                priority,
            } => {
                let Some(target) = self
                    .kernel
                    .state()
                    .resolve_selected_inbound_alias_exit(alias, *priority)
                else {
                    return Ok(());
                };
                let (target, priority) = target.into_parts();
                if match self.forward_dist_event_to_owner(&event, &target) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_exit(
                    &target,
                    from,
                    envelope.clone(),
                    false,
                    crate::process_kernel::SelectedInboundExitTargetKind::Alias {
                        alias: alias.clone(),
                        priority,
                    },
                ) {
                    crate::process_kernel::SelectedInboundExitPublication::Settled {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound alias exit build contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundExitPublication::Retry => Err(event),
                    crate::process_kernel::SelectedInboundExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            retirement_incident,
                            "inbound alias exit failed after source qualification"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::Link { to, from } => {
                // The typed relationship producer can admit original sibling
                // ingress directly when no dist-event forwarding lane exists.
                if self.io.dist_inbox_routes.is_some()
                    && match self.forward_dist_event_to_owner(&event, to) {
                        Ok(forwarded) => forwarded,
                        Err(()) => return Err(event),
                    }
                {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_link(to, from) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound link published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::SetGroupLeader { to, leader } => {
                if match self.forward_dist_event_to_owner(&event, to) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_group_leader(to, leader) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound group-leader signal published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::MonitorP {
                peer_node: _,
                to,
                ref_,
                by,
            } => {
                // The typed relationship producer can admit original sibling
                // ingress directly when no dist-event forwarding lane exists.
                if self.io.dist_inbox_routes.is_some()
                    && match self.forward_dist_event_to_owner(&event, to) {
                        Ok(forwarded) => forwarded,
                        Err(()) => return Err(event),
                    }
                {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_monitor(to, by, ref_) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound monitor published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::DemonitorP { to, ref_ } => {
                // The typed relationship producer can admit original sibling
                // ingress directly when no dist-event forwarding lane exists.
                if self.io.dist_inbox_routes.is_some()
                    && match self.forward_dist_event_to_owner(&event, to) {
                        Ok(forwarded) => forwarded,
                        Err(()) => return Err(event),
                    }
                {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_demonitor(to, ref_) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound demonitor published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::MonitorPName {
                peer_node,
                name,
                ref_,
                by,
            } => {
                let (name_atom, target) = match self.env.atom_table.by_name(name) {
                    Some(packed) => {
                        let target = match self.kernel.services.whereis_name(&packed) {
                            Some(dreamvm_process::RegName::Pid(target)) => Some(target),
                            _ => None,
                        };
                        (packed.into(), target)
                    }
                    None => (
                        erly_symbols::Atom::from_utf8(name.as_bytes())
                            .expect("distribution monitor names are validated atoms"),
                        None,
                    ),
                };
                match self
                    .kernel
                    .publish_selected_dist_name_monitor(peer_node, name_atom, target, by, ref_)
                {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound name monitor published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::DemonitorPName {
                peer_node,
                name: _,
                ref_,
            } => {
                match self
                    .kernel
                    .publish_selected_dist_name_demonitor(peer_node, ref_)
                {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound name demonitor published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::MonitorPExit {
                recipient,
                ref_,
                from,
                reason,
            } => {
                let outcome = match recipient {
                    DistMonitorRecipient::Process(target) => {
                        if match self.forward_dist_event_to_owner(&event, target) {
                            Ok(forwarded) => forwarded,
                            Err(()) => return Err(event),
                        } {
                            return Ok(());
                        }
                        self.kernel.publish_selected_dist_monitor_exit(
                            target,
                            ref_,
                            from,
                            reason.clone(),
                        )
                    }
                    DistMonitorRecipient::ChannelAlias => self
                        .kernel
                        .publish_selected_dist_channel_monitor_exit(ref_, reason.clone()),
                };
                match outcome {
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound monitor-exit build contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Retry => {
                        Err(event)
                    }
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            retirement_incident,
                            "inbound monitor-exit failed after source qualification"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::SpawnRequest {
                peer_node,
                request_id,
                from,
                group_leader,
                request,
                trace,
            } => {
                use dreamvm_resources::{
                    SelectedInboundDistSpawnRejection as Rejection,
                    SelectedInboundDistSpawnRequest as Request,
                };

                let admission = match self.kernel.state().prepare_selected_dist_spawn_reply() {
                    Ok(admission) => admission,
                    Err(()) => return Err(event),
                };
                let trace_roles = if let Some(trace) = trace {
                    match self.kernel.prepare_selected_inbound_dist_spawn_trace_roles(
                        trace,
                        from,
                        group_leader,
                        request_id,
                    ) {
                        Ok(roles) => Some(roles),
                        Err(crate::process_kernel::SelectedInboundExitRoleBuildFailure::Retry) => {
                            return Err(event);
                        }
                        Err(crate::process_kernel::SelectedInboundExitRoleBuildFailure::Fatal) => {
                            tracing::error!(target: "dreamvm_sched::distribution",
                                "inbound spawn trace source failed after qualification");
                            return Ok(());
                        }
                    }
                } else {
                    None
                };
                let Request::Build {
                    module,
                    function,
                    arity,
                    arguments,
                    options,
                } = request
                else {
                    let reason = match request {
                        Request::Reject(Rejection::BadOpt) => Atom::known("badopt"),
                        Request::Reject(Rejection::SystemLimit) => Atom::known("system_limit"),
                        Request::Build { .. } => unreachable!(),
                    };
                    match self.kernel.commit_selected_inbound_dist_spawn_rejection(
                        admission,
                        peer_node.clone(),
                        from.clone(),
                        request_id.clone(),
                        reason,
                        trace_roles.as_ref(),
                    ) {
                        Ok(()) => {}
                        Err(crate::process_kernel::SelectedInboundExitRoleBuildFailure::Retry) => {
                            return Err(event);
                        }
                        Err(crate::process_kernel::SelectedInboundExitRoleBuildFailure::Fatal) => {
                            tracing::error!(target: "dreamvm_sched::distribution",
                                    "inbound spawn refusal failed after trace qualification");
                            return Ok(());
                        }
                    }
                    return Ok(());
                };

                let defaults = self.kernel.state().spawn_defaults().get();
                let spawn = match selected_inbound_dist_spawn_options(
                    options,
                    &defaults,
                    self.scheduler_count() as usize,
                ) {
                    Ok(spawn) => spawn,
                    Err(reason) => {
                        match self.kernel.commit_selected_inbound_dist_spawn_rejection(
                            admission,
                            peer_node.clone(),
                            from.clone(),
                            request_id.clone(),
                            reason,
                            trace_roles.as_ref(),
                        ) {
                            Ok(()) => {}
                            Err(
                                crate::process_kernel::SelectedInboundExitRoleBuildFailure::Retry,
                            ) => return Err(event),
                            Err(
                                crate::process_kernel::SelectedInboundExitRoleBuildFailure::Fatal,
                            ) => {
                                tracing::error!(target: "dreamvm_sched::distribution",
                                    "inbound spawn refusal failed after trace qualification");
                                return Ok(());
                            }
                        }
                        return Ok(());
                    }
                };
                let module = self
                    .env
                    .atom_table
                    .intern(module.as_str())
                    .expect("the distribution producer admitted the module atom");
                let function = self
                    .env
                    .atom_table
                    .intern(function.as_str())
                    .expect("the distribution producer admitted the function atom");
                let (source, retirement_incident) = match self
                    .kernel
                    .build_selected_inbound_exit_role(arguments.as_ref())
                {
                    Ok(source) => source,
                    Err(crate::process_kernel::SelectedInboundExitRoleBuildFailure::Retry) => {
                        return Err(event);
                    }
                    Err(crate::process_kernel::SelectedInboundExitRoleBuildFailure::Fatal) => {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "inbound spawn argument build failed after source qualification"
                        );
                        return Ok(());
                    }
                };
                let trace_arguments = trace_roles.as_ref().map(|_| source.clone());
                let argument_count = usize::try_from(*arity)
                    .expect("the selected ETF recipe has a host-sized argument count");
                let arguments = if argument_count == 0 {
                    if retire_native_resume_owner(source) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "inbound zero-arity spawn source retirement panicked"
                        );
                        return Ok(());
                    }
                    Vec::new()
                } else {
                    let mut paths = Vec::new();
                    if paths.try_reserve_exact(argument_count).is_err()
                        || paths.capacity() != argument_count
                    {
                        if retire_native_resume_owner(source) {
                            return Ok(());
                        }
                        return Err(event);
                    }
                    let mut cursor = dreamvm_term::OwnedTermRolePath::root();
                    for _ in 0..argument_count {
                        let Ok(head) = cursor.cons_head() else {
                            if retire_native_resume_owner(source) {
                                return Ok(());
                            }
                            return Err(event);
                        };
                        paths.push(head);
                        let Ok(tail) = cursor.cons_tail() else {
                            if retire_native_resume_owner(source) {
                                return Ok(());
                            }
                            return Err(event);
                        };
                        cursor = tail;
                    }
                    match source.select_same_backing_roles(paths.into_boxed_slice()) {
                        Ok(selection) => selection.into_roles(),
                        Err(failure)
                            if failure.rejection
                                == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
                        {
                            if retire_native_resume_owner(failure) {
                                return Ok(());
                            }
                            return Err(event);
                        }
                        Err(failure) => {
                            let _ = retire_native_resume_owner(failure);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "validated inbound spawn argument roles failed qualification"
                            );
                            return Ok(());
                        }
                    }
                };
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "inbound spawn temporary owner retirement contained a panic"
                    );
                }
                let intent =
                    dreamvm_process::SpawnIntent::resident_mfa(module, function, arguments);
                match self.kernel.admit_selected_dist_spawn_child(
                    spawn.spawn_opts,
                    intent,
                    peer_node.clone(),
                    from.clone(),
                    group_leader.clone(),
                    request_id.clone(),
                    spawn.link,
                    spawn.monitor,
                    admission,
                    trace_roles.as_ref().zip(trace_arguments.as_ref()),
                ) {
                    Ok(_) => Ok(()),
                    Err(crate::resident_store::SelectedDistSpawnAdmissionFailure::SystemLimit(
                        admission,
                    )) => {
                        match self.kernel.commit_selected_inbound_dist_spawn_rejection(
                            admission,
                            peer_node.clone(),
                            from.clone(),
                            request_id.clone(),
                            Atom::known("system_limit"),
                            trace_roles.as_ref(),
                        ) {
                            Ok(()) => {}
                            Err(
                                crate::process_kernel::SelectedInboundExitRoleBuildFailure::Retry,
                            ) => return Err(event),
                            Err(
                                crate::process_kernel::SelectedInboundExitRoleBuildFailure::Fatal,
                            ) => {
                                tracing::error!(target: "dreamvm_sched::distribution",
                                    "inbound spawn refusal failed after trace qualification");
                                return Ok(());
                            }
                        }
                        Ok(())
                    }
                    Err(crate::resident_store::SelectedDistSpawnAdmissionFailure::Fatal) => {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "inbound spawn private publication failed"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::SpawnRequestReplyLost {
                child,
                remote_parent,
                request_id,
                link,
                monitor,
            } => {
                if match self.forward_dist_event_to_owner(&event, child) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                self.kernel.rollback_selected_dist_spawn_reply(
                    child,
                    remote_parent,
                    request_id,
                    *link,
                    *monitor,
                );
                Ok(())
            }
            DistEvent::SpawnReply {
                to,
                request_id,
                ok,
                pid,
                error_reason,
                link,
                monitor,
                trace_token,
            } => {
                if match self.forward_dist_event_to_owner(&event, to) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                let result = if *ok {
                    DistSpawnReplyResult::Accepted(pid.clone())
                } else {
                    DistSpawnReplyResult::Refused(error_reason.clone())
                };
                match self.kernel.publish_selected_dist_spawn_reply(
                    to,
                    request_id,
                    &result,
                    *link,
                    *monitor,
                    trace_token.as_ref(),
                ) {
                    crate::process_kernel::SelectedDistSpawnReplyPublication::Settled {
                        incident,
                        retirement_incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "distributed-spawn reply build contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedDistSpawnReplyPublication::Retry => Err(event),
                    crate::process_kernel::SelectedDistSpawnReplyPublication::Fatal {
                        incident,
                        retirement_incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            retirement_incident,
                            "distributed-spawn reply failed after source qualification"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::Unlink { to, from, id } => {
                if match self.forward_dist_event_to_owner(&event, to) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_unlink(to, from, *id) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound unlink published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::UnlinkAck { to, from, id } => {
                if match self.forward_dist_event_to_owner(&event, to) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_unlink_ack(to, from, *id) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound unlink acknowledgement published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::BusyDistPort { sus_pid, dist_port } => {
                if self.local_pid_key(sus_pid).is_none() || !self.is_local_port(dist_port) {
                    return Ok(());
                }
                if match self.forward_dist_event_to_owner(&event, sus_pid) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                if self
                    .kernel
                    .with_resident(sus_pid, |process| process.flags.async_dist)
                    .unwrap_or(false)
                {
                    return Ok(());
                }
                if !dreamvm_bif_erlang::trace::system_monitor_busy_dist_port_on(
                    &self.env.vm_registries,
                ) {
                    return Ok(());
                }
                let sessions = match dreamvm_bif_erlang::trace::system_monitor_sessions_on(
                    &self.env.vm_registries,
                ) {
                    Ok(sessions) => sessions,
                    Err(_) => return Err(event),
                };
                for (_, snapshot) in sessions {
                    if snapshot.busy_dist_port
                        && let Some(monitor) = snapshot.pid
                    {
                        let plan = match dreamvm_port::prepare_selected_busy_dist_port_plan(
                            sus_pid, dist_port,
                        ) {
                            Ok(plan) => plan,
                            Err(_) => return Err(event),
                        };
                        if self
                            .kernel
                            .publish_selected_system_message(&monitor, plan)
                            .is_err()
                        {
                            return Err(event);
                        }
                    }
                }
                Ok(())
            }
            DistEvent::NativeFiberSendComplete {
                sender,
                receipt,
                admitted,
            } => {
                if self.local_pid_key(sender).is_none()
                    || receipt
                        .local_parts(self.kernel.state().identity_domain())
                        .is_none()
                {
                    return Ok(());
                }
                if match self.forward_dist_event_to_owner(&event, sender) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                if !self.kernel.resident_is_alive(sender) {
                    return Ok(());
                }
                let matched = self.kernel.with_resident_mut(sender, |process| {
                    if !process.flags.is_fiber || !matches!(
                        process.fiber_park(),
                        Some(FiberPark::DistSendPending { receipt: actual }) if actual == receipt
                    ) {
                        return false;
                    }
                    process.set_fiber_park(FiberPark::Deliver(if *admitted {
                        FiberDeliver::EffectDone
                    } else {
                        FiberDeliver::EffectUnroutable
                    }));
                    true
                }).unwrap_or(false);
                if matched {
                    assert!(
                        self.kernel.publish_pending_trap(sender),
                        "an admitted send retains its original trap notification"
                    );
                }
                Ok(())
            }
            DistEvent::SuspendDistSender { sus_pid, dist_port } => {
                if self.local_pid_key(sus_pid).is_none() || !self.is_local_port(dist_port) {
                    return Ok(());
                }
                if match self.forward_dist_event_to_owner(&event, sus_pid) {
                    Ok(forwarded) => forwarded,
                    Err(()) => return Err(event),
                } {
                    return Ok(());
                }
                self.kernel
                    .settle_selected_dist_port_suspend(sus_pid, dist_port)
                    .map_err(|_| event)
            }
            DistEvent::ResumeDistSenders { dist_port } => self
                .apply_selected_dist_port_resume(dist_port, true)
                .map_err(|()| event),
            DistEvent::ResumeDistSendersShard { dist_port } => self
                .apply_selected_dist_port_resume(dist_port, false)
                .map_err(|()| event),
        }
    }

    // Retain cursor progress on refusal; the caller restores the original event.
    fn apply_selected_dist_port_resume(
        &mut self,
        dist_port: &dreamvm_term::Port,
        primary: bool,
    ) -> Result<(), ()> {
        if !self.is_local_port(dist_port) {
            return Ok(());
        }
        let mut pending = match self.io.pending_selected_dist_port_resume.take() {
            Some(pending) => {
                assert_eq!(
                    &pending.dist_port, dist_port,
                    "busy-dist resume retry changed its exact port"
                );
                pending
            }
            None => {
                let senders = match self
                    .kernel
                    .try_snapshot_selected_dist_port_parked(dist_port)
                {
                    Ok(senders) => senders,
                    Err(()) => return Err(()),
                };
                let route_end = if primary && self.kernel.state().scheduler_home() == Some(0) {
                    self.io
                        .dist_inbox_routes
                        .as_ref()
                        .map_or(0, |routes| routes.len())
                } else {
                    0
                };
                crate::io::PendingSelectedDistPortResume {
                    dist_port: dist_port.clone(),
                    next_route: usize::from(route_end != 0),
                    route_end,
                    senders,
                    next_sender: 0,
                }
            }
        };

        if pending.next_route < pending.route_end {
            let route = pending.next_route;
            let routes = self
                .io
                .dist_inbox_routes
                .as_ref()
                .expect("a retained busy-dist resume cursor keeps its route set");
            let (destination, notify) = routes
                .get(route)
                .expect("a retained busy-dist resume route remains in range");
            destination.push(DistEvent::ResumeDistSendersShard {
                dist_port: pending.dist_port.clone(),
            });
            notify.notify_one();
            pending.next_route += 1;
            self.io.pending_selected_dist_port_resume = Some(pending);
            return Err(());
        }

        if let Some(sender) = pending.senders.get(pending.next_sender) {
            if self
                .kernel
                .settle_selected_dist_port_resume_sender(sender, &pending.dist_port)
                .is_err()
            {
                self.io.pending_selected_dist_port_resume = Some(pending);
                return Err(());
            }
            pending.next_sender += 1;
            if pending.next_sender < pending.senders.len() {
                self.io.pending_selected_dist_port_resume = Some(pending);
                return Err(());
            }
        }
        Ok(())
    }

    fn prepare_selected_nodeup_fanout(
        &self,
        node: NodeName,
        connection_id: Option<u64>,
        is_hidden: bool,
        primary: bool,
    ) -> Result<crate::io::PendingSelectedNodeUpFanout, ()> {
        let mut subscriber_count = Some(0usize);
        self.kernel.visit_residents(|process| {
            for opts in process
                .flags
                .monitor_nodes
                .iter()
                .copied()
                .filter(|opts| opts.node_type.admits(is_hidden))
            {
                let _ = opts;
                subscriber_count = subscriber_count.and_then(|count| count.checked_add(1));
            }
        });
        let subscriber_count = subscriber_count.ok_or(())?;
        let mut subscribers = Vec::new();
        subscribers
            .try_reserve_exact(subscriber_count)
            .map_err(|_| ())?;
        self.kernel.visit_residents(|process| {
            for opts in process
                .flags
                .monitor_nodes
                .iter()
                .copied()
                .filter(|opts| opts.node_type.admits(is_hidden))
            {
                subscribers.push(crate::io::SelectedNodeUpSubscriber {
                    pid: process.pid.clone(),
                    opts,
                });
            }
        });
        debug_assert_eq!(subscribers.len(), subscriber_count);

        let route_end = if primary && self.kernel.state().scheduler_home() == Some(0) {
            self.io
                .dist_inbox_routes
                .as_ref()
                .map_or(0, |routes| routes.len())
        } else {
            0
        };
        let next_route = usize::from(route_end != 0);
        let net_kernel = if primary {
            self.env
                .atom_table
                .by_name("net_kernel")
                .and_then(|name| self.kernel.services.whereis_name(&name))
                .and_then(|registered| match registered {
                    RegName::Pid(pid) => Some(pid),
                    RegName::Port(_) => None,
                })
        } else {
            None
        };
        Ok(crate::io::PendingSelectedNodeUpFanout {
            node,
            connection_id,
            is_hidden,
            next_route,
            route_end,
            subscribers,
            next_subscriber: 0,
            net_kernel,
        })
    }

    fn prepare_selected_node_monitor_failure_fanout(
        &self,
        node: NodeName,
        primary: bool,
    ) -> Result<crate::io::PendingSelectedNodeDownFanout, ()> {
        let mut count = Some(0usize);
        self.kernel.visit_residents(|process| {
            if let Some(rare) = process.rare_opt() {
                for _ in rare
                    .node_monitors
                    .iter()
                    .filter(|watch| watch.as_str() == node.as_str())
                {
                    count = count.and_then(|count| count.checked_add(1));
                }
            }
        });
        let mut node_monitors = Vec::new();
        node_monitors
            .try_reserve_exact(count.ok_or(())?)
            .map_err(|_| ())?;
        self.kernel.visit_residents(|process| {
            if let Some(rare) = process.rare_opt() {
                for _ in rare
                    .node_monitors
                    .iter()
                    .filter(|watch| watch.as_str() == node.as_str())
                {
                    node_monitors.push(crate::io::SelectedNodeMonitorDown {
                        pid: process.pid.clone(),
                    });
                }
            }
        });
        let route_end = if primary && self.kernel.state().scheduler_home() == Some(0) {
            self.io
                .dist_inbox_routes
                .as_ref()
                .map_or(0, |routes| routes.len())
        } else {
            0
        };
        Ok(crate::io::PendingSelectedNodeDownFanout {
            node,
            cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
            is_hidden: false,
            notify_node_observers: false,
            primary,
            monitor_only: true,
            next_connection_link: 0,
            next_connection_monitor: 0,
            pending_monitors: Vec::new(),
            next_pending_monitor: 0,
            pending_spawn_monitors: Vec::new(),
            next_pending_spawn_monitor: 0,
            pending_spawn_replies: Vec::new(),
            next_pending_spawn_reply: 0,
            noconnection_result: DistSpawnReplyResult::Refused(String::new()),
            spawn_cleanups: Vec::new(),
            next_spawn_cleanup: 0,
            next_route: usize::from(route_end != 0),
            route_end,
            subscribers: Vec::new(),
            next_subscriber: 0,
            node_monitors,
            next_node_monitor: 0,
            net_kernel: None,
            incident: None,
        })
    }

    fn prepare_selected_nodedown_fanout(
        &self,
        node: NodeName,
        cause: dreamvm_resources::DistInboxNodeDownCause,
        is_hidden: bool,
        notify_node_observers: bool,
        primary: bool,
        connection_epoch: Option<&dreamvm_term::VmNodeConnectionEpoch>,
    ) -> Result<crate::io::PendingSelectedNodeDownFanout, ()> {
        let mut subscriber_count = Some(0usize);
        let mut node_monitor_count = Some(0usize);
        let mut pending_spawn_reply_count = Some(0usize);
        self.kernel.visit_residents(|process| {
            if let Some(rare) = process.rare_opt() {
                if notify_node_observers {
                    for watched in rare
                        .node_monitors
                        .iter()
                        .filter(|watched| watched.as_str() == node.as_str())
                    {
                        let _ = watched;
                        node_monitor_count =
                            node_monitor_count.and_then(|count| count.checked_add(1));
                    }
                }
                for state in rare.dist_spawn_reply_state.values().filter(|state| {
                    state.peer_node == node
                        && connection_epoch.is_some()
                        && state.connection_epoch.as_ref() == connection_epoch
                }) {
                    let _ = state;
                    pending_spawn_reply_count =
                        pending_spawn_reply_count.and_then(|count| count.checked_add(1));
                }
            }
            if notify_node_observers {
                for opts in process
                    .flags
                    .monitor_nodes
                    .iter()
                    .filter(|opts| opts.node_type.admits(is_hidden))
                {
                    let _ = opts;
                    subscriber_count = subscriber_count.and_then(|count| count.checked_add(1));
                }
            }
        });
        let subscriber_count = subscriber_count.ok_or(())?;
        let node_monitor_count = node_monitor_count.ok_or(())?;
        let pending_spawn_reply_count = pending_spawn_reply_count.ok_or(())?;
        let mut subscribers = Vec::new();
        let mut node_monitors = Vec::new();
        let mut pending_spawn_replies = Vec::new();
        subscribers
            .try_reserve_exact(subscriber_count)
            .map_err(|_| ())?;
        node_monitors
            .try_reserve_exact(node_monitor_count)
            .map_err(|_| ())?;
        pending_spawn_replies
            .try_reserve_exact(pending_spawn_reply_count)
            .map_err(|_| ())?;
        self.kernel.visit_residents(|process| {
            if let Some(rare) = process.rare_opt() {
                if notify_node_observers {
                    for _ in rare
                        .node_monitors
                        .iter()
                        .filter(|watched| watched.as_str() == node.as_str())
                    {
                        node_monitors.push(crate::io::SelectedNodeMonitorDown {
                            pid: process.pid.clone(),
                        });
                    }
                }
                pending_spawn_replies.extend(
                    rare.dist_spawn_reply_state
                        .iter()
                        .filter(|(_, state)| {
                            state.peer_node == node
                                && connection_epoch.is_some()
                                && state.connection_epoch.as_ref() == connection_epoch
                        })
                        .map(|(request_ref, _)| crate::io::SelectedNodeDownSpawnReply {
                            requester: process.pid.clone(),
                            request_ref: request_ref.clone(),
                        }),
                );
            }
            if notify_node_observers {
                for opts in process
                    .flags
                    .monitor_nodes
                    .iter()
                    .copied()
                    .filter(|opts| opts.node_type.admits(is_hidden))
                {
                    subscribers.push(crate::io::SelectedNodeUpSubscriber {
                        pid: process.pid.clone(),
                        opts,
                    });
                }
            }
        });
        debug_assert_eq!(subscribers.len(), subscriber_count);
        debug_assert_eq!(node_monitors.len(), node_monitor_count);
        debug_assert_eq!(pending_spawn_replies.len(), pending_spawn_reply_count);

        let state = self.kernel.state();
        let pending_spawn_monitor_count = state
            .pending_dist_spawn_monitors()
            .iter()
            .filter(|entry| {
                entry.peer_node == node
                    && connection_epoch.is_some()
                    && entry.connection_epoch.as_ref() == connection_epoch
            })
            .count();
        let mut pending_spawn_monitors = Vec::new();
        pending_spawn_monitors
            .try_reserve_exact(pending_spawn_monitor_count)
            .map_err(|_| ())?;
        pending_spawn_monitors.extend(
            state
                .pending_dist_spawn_monitors()
                .iter()
                .filter(|entry| {
                    entry.peer_node == node
                        && connection_epoch.is_some()
                        && entry.connection_epoch.as_ref() == connection_epoch
                })
                .map(|entry| dreamvm_process::PendingDistSpawnMonitor::clone(entry)),
        );
        let route_end = if primary && self.kernel.state().scheduler_home() == Some(0) {
            self.io
                .dist_inbox_routes
                .as_ref()
                .map_or(0, |routes| routes.len())
        } else {
            0
        };
        let next_route = usize::from(route_end != 0);
        let net_kernel = if primary && notify_node_observers {
            self.env
                .atom_table
                .by_name("net_kernel")
                .and_then(|name| self.kernel.services.whereis_name(&name))
                .and_then(|registered| match registered {
                    RegName::Pid(pid) => Some(pid),
                    RegName::Port(_) => None,
                })
        } else {
            None
        };
        let mut noconnection = String::new();
        noconnection
            .try_reserve_exact("noconnection".len())
            .map_err(|_| ())?;
        noconnection.push_str("noconnection");
        let noconnection_result = DistSpawnReplyResult::Refused(noconnection);
        let pending_monitors = self
            .kernel
            .state()
            .prepare_selected_nodedown_pending_monitors(connection_epoch)
            .map_err(|_| ())?;
        let spawn_cleanups = self
            .kernel
            .state()
            .take_selected_dist_spawn_cleanups_for_connection(&node, connection_epoch)?;
        Ok(crate::io::PendingSelectedNodeDownFanout {
            node,
            cause,
            is_hidden,
            notify_node_observers,
            primary,
            monitor_only: false,
            next_connection_link: 0,
            next_connection_monitor: 0,
            pending_monitors,
            next_pending_monitor: 0,
            pending_spawn_monitors,
            next_pending_spawn_monitor: 0,
            pending_spawn_replies,
            next_pending_spawn_reply: 0,
            noconnection_result,
            spawn_cleanups,
            next_spawn_cleanup: 0,
            next_route,
            route_end,
            subscribers,
            next_subscriber: 0,
            node_monitors,
            next_node_monitor: 0,
            net_kernel,
            incident: None,
        })
    }

    // Retain cursor progress on refusal; the caller restores the original event.
    fn apply_selected_nodeup_event(
        &mut self,
        node: &NodeName,
        connection_id: Option<u64>,
        is_hidden: bool,
        primary: bool,
    ) -> Result<(), ()> {
        let mut pending = match self.io.pending_selected_nodeup.take() {
            Some(pending) => {
                assert_eq!(&pending.node, node, "node-up retry changed its exact node");
                assert_eq!(
                    pending.connection_id, connection_id,
                    "node-up retry changed its connection id"
                );
                assert_eq!(
                    pending.is_hidden, is_hidden,
                    "node-up retry changed its visibility"
                );
                pending
            }
            None => {
                match self.prepare_selected_nodeup_fanout(
                    node.clone(),
                    connection_id,
                    is_hidden,
                    primary,
                ) {
                    Ok(pending) => pending,
                    Err(()) => return Err(()),
                }
            }
        };

        if pending.next_route < pending.route_end {
            let route = pending.next_route;
            let routes = self
                .io
                .dist_inbox_routes
                .as_ref()
                .expect("a retained node-up sibling cursor keeps its route set");
            let (destination, notify) = routes
                .get(route)
                .expect("a retained node-up sibling cursor remains in range");
            destination.push(DistEvent::NodeUpShard {
                node: pending.node.clone(),
                connection_id: pending.connection_id,
                is_hidden: pending.is_hidden,
            });
            notify.notify_one();
            pending.next_route += 1;
            self.io.pending_selected_nodeup = Some(pending);
            return Err(());
        }

        if let Some(subscriber) = pending.subscribers.get(pending.next_subscriber) {
            let plan = match prepare_selected_nodeup_message_plan(
                &pending.node,
                pending.connection_id,
                pending.is_hidden,
                subscriber.opts,
            ) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodeup = Some(pending);
                    return Err(());
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected node-up subscriber plan rejected its bounded scalar shape"
                    );
                    return Ok(());
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(&subscriber.pid, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected node-up publication contained a retirement panic"
                        );
                    }
                    pending.next_subscriber += 1;
                    if pending.next_subscriber < pending.subscribers.len()
                        || pending.net_kernel.is_some()
                    {
                        self.io.pending_selected_nodeup = Some(pending);
                        return Err(());
                    }
                    return Ok(());
                }
                Err(_) => {
                    self.io.pending_selected_nodeup = Some(pending);
                    return Err(());
                }
            }
        }

        if let Some(net_kernel) = pending.net_kernel.as_ref() {
            let plan = match prepare_selected_nodeup_host_plan(&pending.node) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodeup = Some(pending);
                    return Err(());
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected net_kernel node-up plan rejected its bounded scalar shape"
                    );
                    return Ok(());
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(net_kernel, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected net_kernel node-up publication contained a retirement panic"
                        );
                    }
                    pending.net_kernel = None;
                }
                Err(_) => {
                    self.io.pending_selected_nodeup = Some(pending);
                    return Err(());
                }
            }
        }
        Ok(())
    }

    // Retain cursor progress on refusal; the caller restores the original event.
    fn apply_selected_nodedown_event(
        &mut self,
        event: &DistEvent,
        primary: bool,
    ) -> Result<(), ()> {
        let (node, cause, is_hidden, notify_node_observers) = match event {
            DistEvent::MonitorNodeConnectFailed { node, .. } => (
                node,
                dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
                false,
                false,
            ),
            DistEvent::NodeDown {
                node,
                cause,
                is_hidden,
                notify_node_observers,
                ..
            }
            | DistEvent::NodeDownShard {
                node,
                cause,
                is_hidden,
                notify_node_observers,
                ..
            } => (node, *cause, *is_hidden, *notify_node_observers),
            _ => unreachable!("selected node-down service requires its retained FIFO head"),
        };
        let connection_epoch = match event {
            DistEvent::NodeDown {
                connection_epoch, ..
            }
            | DistEvent::NodeDownShard {
                connection_epoch, ..
            } => connection_epoch.as_ref(),
            DistEvent::MonitorNodeConnectFailed { .. } => None,
            _ => unreachable!("node-down retains its exact connection source"),
        };
        let monitor_only = matches!(event, DistEvent::MonitorNodeConnectFailed { .. });
        let mut pending = match self.io.pending_selected_nodedown.take() {
            Some(pending) => {
                assert_eq!(
                    &pending.node, node,
                    "node-down retry changed its exact node"
                );
                assert_eq!(
                    pending.cause, cause,
                    "node-down retry changed its exact disconnect cause"
                );
                assert_eq!(
                    pending.is_hidden, is_hidden,
                    "node-down retry changed its visibility"
                );
                assert_eq!(
                    pending.notify_node_observers, notify_node_observers,
                    "node-down retry changed its observer disposition"
                );
                assert_eq!(
                    pending.primary, primary,
                    "node-down retry changed its scheduler role"
                );
                assert_eq!(
                    pending.monitor_only, monitor_only,
                    "node-down retry changed its watch disposition"
                );
                pending
            }
            None if monitor_only => {
                match self.prepare_selected_node_monitor_failure_fanout(node.clone(), primary) {
                    Ok(pending) => pending,
                    Err(()) => return Err(()),
                }
            }
            None => match self.prepare_selected_nodedown_fanout(
                node.clone(),
                cause,
                is_hidden,
                notify_node_observers,
                primary,
                connection_epoch,
            ) {
                Ok(pending) => pending,
                Err(()) => return Err(()),
            },
        };

        if let Some(spawn_reply) = pending
            .pending_spawn_replies
            .get(pending.next_pending_spawn_reply)
        {
            let requester = spawn_reply.requester.clone();
            let request_ref = spawn_reply.request_ref.clone();
            if let Some(request) = self
                .kernel
                .state_mut()
                .take_selected_pending_dist_spawn_request(&requester, &request_ref)
                && let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(request)))
            {
                pending.retain_incident(incident);
            }
            match self.kernel.publish_selected_dist_spawn_reply(
                &requester,
                &request_ref,
                &pending.noconnection_result,
                false,
                false,
                None,
            ) {
                crate::process_kernel::SelectedDistSpawnReplyPublication::Retry => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
                crate::process_kernel::SelectedDistSpawnReplyPublication::Settled {
                    incident,
                    retirement_incident,
                }
                | crate::process_kernel::SelectedDistSpawnReplyPublication::Fatal {
                    incident,
                    retirement_incident,
                } => {
                    if let Some(incident) = incident {
                        pending.retain_incident(incident);
                    }
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected node-down spawn reply contained a retirement panic"
                        );
                    }
                }
            }
            pending.next_pending_spawn_reply += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(());
        }

        if pending.next_spawn_cleanup < pending.spawn_cleanups.len() {
            let cleanup = pending.spawn_cleanups[pending.next_spawn_cleanup]
                .take()
                .expect("one selected node-down cleanup slot is consumed once");
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cleanup)))
            {
                pending.retain_incident(incident);
            }
            pending.next_spawn_cleanup += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(());
        }

        if primary {
            let connection_link = match event {
                DistEvent::NodeDown { link_pairs, .. } => {
                    link_pairs.get(pending.next_connection_link).cloned()
                }
                _ => None,
            };
            if let Some((local, remote)) = connection_link {
                let relationship = DistEvent::Exit {
                    to: local,
                    from: remote,
                    envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                        dreamvm_resources::SelectedEtfExitReason::Noconnection,
                        None,
                    ),
                    link_exit: true,
                };
                if self.apply_selected_dist_event(relationship).is_err() {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
                pending.next_connection_link += 1;
                self.io.pending_selected_nodedown = Some(pending);
                return Err(());
            }

            let connection_monitor = match event {
                DistEvent::NodeDown { local_monitors, .. } => {
                    local_monitors.get(pending.next_connection_monitor).cloned()
                }
                _ => None,
            };
            if let Some((recipient, ref_, object)) = connection_monitor {
                let outcome = match recipient {
                    DistMonitorRecipient::Process(target) => {
                        let relationship = DistEvent::MonitorPExit {
                            recipient: DistMonitorRecipient::Process(target),
                            ref_,
                            from: object,
                            reason: dreamvm_resources::SelectedEtfExitReason::Noconnection,
                        };
                        self.apply_selected_dist_event(relationship).is_ok()
                    }
                    DistMonitorRecipient::ChannelAlias => settle_selected_nodedown_monitor_exit(
                        self.kernel.publish_selected_dist_channel_monitor_exit(
                            &ref_,
                            dreamvm_resources::SelectedEtfExitReason::Noconnection,
                        ),
                    ),
                };
                if !outcome {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
                pending.next_connection_monitor += 1;
                self.io.pending_selected_nodedown = Some(pending);
                return Err(());
            }
        }

        if let Some(original) = pending.pending_monitors.get(pending.next_pending_monitor) {
            let from = match &original.target {
                dreamvm_process::DistMonitorTarget::Pid(pid) => DistMonitorObject::Pid(pid.clone()),
                dreamvm_process::DistMonitorTarget::Name { name, .. } => {
                    let mut text = String::new();
                    if text.try_reserve_exact(name.as_str().len()).is_err() {
                        self.io.pending_selected_nodedown = Some(pending);
                        return Err(());
                    }
                    text.push_str(name.as_str());
                    DistMonitorObject::Name(text)
                }
            };
            let relationship = DistEvent::MonitorPExit {
                recipient: DistMonitorRecipient::Process(original.watcher.clone()),
                ref_: original.ref_.clone(),
                from,
                reason: dreamvm_resources::SelectedEtfExitReason::Noconnection,
            };
            if self.apply_selected_dist_event(relationship).is_err() {
                self.io.pending_selected_nodedown = Some(pending);
                return Err(());
            }
            self.kernel
                .state_mut()
                .commit_selected_nodedown_pending_monitor(original);
            pending.next_pending_monitor += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(());
        }

        if let Some(stale) = pending
            .pending_spawn_monitors
            .get(pending.next_pending_spawn_monitor)
        {
            let relationship = DistEvent::MonitorPExit {
                recipient: DistMonitorRecipient::Process(stale.watcher.clone()),
                ref_: stale.ref_.clone(),
                from: DistMonitorObject::Pid(stale.child.clone()),
                reason: dreamvm_resources::SelectedEtfExitReason::Noconnection,
            };
            if self.apply_selected_dist_event(relationship).is_err() {
                self.io.pending_selected_nodedown = Some(pending);
                return Err(());
            }
            if !self
                .kernel
                .state_mut()
                .commit_selected_nodedown_spawn_monitor(stale)
            {
                tracing::error!(
                    target: "dreamvm_sched::distribution",
                    "selected node-down spawn-monitor source changed before commit"
                );
            }
            pending.next_pending_spawn_monitor += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(());
        }

        if pending.next_route < pending.route_end {
            let route = pending.next_route;
            let routes = self
                .io
                .dist_inbox_routes
                .as_ref()
                .expect("a retained node-down sibling cursor keeps its route set");
            let (destination, notify) = routes
                .get(route)
                .expect("a retained node-down sibling cursor remains in range");
            if pending.monitor_only {
                destination.push(DistEvent::MonitorNodeConnectFailed {
                    node: pending.node.clone(),
                    primary: false,
                });
            } else {
                destination.push(DistEvent::NodeDownShard {
                    node: pending.node.clone(),
                    connection_epoch: connection_epoch.cloned(),
                    cause: pending.cause,
                    is_hidden: pending.is_hidden,
                    notify_node_observers: pending.notify_node_observers,
                });
            }
            notify.notify_one();
            pending.next_route += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(());
        }

        if let Some(subscriber) = pending.subscribers.get(pending.next_subscriber) {
            let plan = match prepare_selected_nodedown_message_plan(
                &pending.node,
                pending.cause,
                pending.is_hidden,
                subscriber.opts,
            ) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected node-down subscriber plan rejected its bounded scalar shape"
                    );
                    pending.next_subscriber += 1;
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(&subscriber.pid, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected node-down publication contained a retirement panic"
                        );
                    }
                    pending.next_subscriber += 1;
                }
                Err(_) => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
            }
            self.io.pending_selected_nodedown = Some(pending);
            return Err(());
        }

        if let Some(monitor) = pending.node_monitors.get(pending.next_node_monitor) {
            let plan = match prepare_selected_nodedown_message_plan(
                &pending.node,
                pending.cause,
                pending.is_hidden,
                dreamvm_process::MonitorNodesOpts::BARE,
            ) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected monitor_node plan rejected its bounded scalar shape"
                    );
                    pending.next_node_monitor += 1;
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(&monitor.pid, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected monitor_node publication contained a retirement panic"
                        );
                    }
                    self.kernel
                        .commit_selected_node_monitor_down(&monitor.pid, pending.node.as_atom());
                    pending.next_node_monitor += 1;
                }
                Err(_) => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
            }
            self.io.pending_selected_nodedown = Some(pending);
            return Err(());
        }

        if let Some(net_kernel) = pending.net_kernel.as_ref() {
            let plan = match prepare_selected_nodedown_host_plan(&pending.node, pending.cause) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected net_kernel node-down plan rejected its bounded scalar shape"
                    );
                    pending.net_kernel = None;
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(net_kernel, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected net_kernel node-down publication contained a retirement panic"
                        );
                    }
                    pending.net_kernel = None;
                }
                Err(_) => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(());
                }
            }
            self.io.pending_selected_nodedown = Some(pending);
            return Err(());
        }

        if pending.monitor_only {
            return Ok(());
        }
        // Every request captured by this fanout has settled.
        // Later requests can await replies queued behind this original head;
        // including them here would prevent their replies from ever draining.
        Ok(())
    }

    /// Publish one immutable selected distribution recipe under the exact
    /// destination root inventory.
    fn publish_selected_dist_message(
        &mut self,
        target: &DreamPid,
        message: dreamvm_resources::OwnedMessageEnvelope,
    ) -> Result<(), crate::process_kernel::ResidentMailboxPublicationFailure> {
        if let Some(outcome) = self
            .kernel
            .publish_selected_message_envelope(target, message, true)?
            && outcome.retirement_incident
        {
            tracing::error!(
                target: "dreamvm_sched::distribution",
                "inbound distribution publication contained a destination retirement panic"
            );
        }
        Ok(())
    }

    /// Re-resolve one known target after registered-name or alias lookup.
    fn forward_dist_event_to_owner(
        &self,
        event: &DistEvent,
        target: &DreamPid,
    ) -> Result<bool, ()> {
        if target
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return Ok(false);
        }
        let route = match self
            .kernel
            .state()
            .pid_directory_handle()
            .resolve_route(target)
        {
            Ok(route) => route,
            Err(dreamvm_process::PidMigrationError::RoutesDisabled)
            | Err(dreamvm_process::PidMigrationError::NotLive) => return Ok(false),
            Err(_) => return Err(()),
        };
        let home = match route.state() {
            dreamvm_process::ResolvedPidRouteState::Moving { .. } => return Err(()),
            dreamvm_process::ResolvedPidRouteState::Active { home }
            | dreamvm_process::ResolvedPidRouteState::PendingSpawn { home } => home,
        };
        if self.kernel.state().scheduler_home() == Some(home) {
            // A visible route can precede original arrival-fence release. The
            // original event remains at its receiver front until the body can
            // consume its owned payload; absence is not process death.
            return if self.kernel.contains_resident(target) {
                Ok(false)
            } else {
                Err(())
            };
        }
        let routes = self.io.dist_inbox_routes.as_ref().ok_or(())?;
        let (destination, notify) = routes.get(home).ok_or(())?;
        destination.push(event.clone());
        notify.notify_one();
        Ok(true)
    }

    /// Deliver asynchronous socket and port messages into owner mailboxes, then
    /// wake any parked owners.
    ///
    /// This is the scheduler-side half of the reader-task-to-mailbox pumps:
    ///
    /// - **Sockets:** `setopts({active, _})` arms a Tokio reader task that
    ///   pushes `SocketMessage`s onto a channel held by
    ///   `dreamvm_resources::socket_delivery`. `socket_delivery::drain` applies
    ///   the active-mode state machine (once / N / true) and returns the
    ///   deliveries; each becomes `{tcp|ssl, Socket, Data}` /
    ///   `{tcp|ssl_closed, Socket}` / `{tcp|ssl_error, Socket, Reason}`, with a
    ///   trailing `{tcp|ssl_passive, Socket}` when active:N reaches zero.
    /// - **Ports:** each `PortMessage` becomes `{Port, {data, Data}}` /
    ///   `{Port, eof}` / `{Port, {exit_status, N}}` / `{Port, closed}`.
    ///
    /// Delivery uses resident operations, which append to the mailbox without
    /// changing process status; the scheduler is the sole authority on the
    /// Waiting -> Runnable transition, so a parked owner is explicitly woken
    /// here. An owner that has already exited is
    /// simply skipped -- the message is dropped, matching OTP, where a message
    /// to a dead pid is silently discarded.
    ///
    /// OTP message shapes: sockets -- `erts/emulator/drivers/common/inet_drv.c`
    /// (`tcp_message`/`tcp_closed_message`/`tcp_error_message`/
    /// `packet_passive_message`); ports -- `erts/emulator/beam/io.c`
    /// `deliver_read_message`.
    fn settle_selected_os_signal_recipient(
        &mut self,
        mut pending: crate::io::PendingSelectedOsSignalFanout,
        delivery: dreamvm_resources::os_signal_inbox::SelectedOsSignalDelivery,
        prune_missing_native: bool,
    ) {
        let completed = pending
            .claim
            .as_mut()
            .expect("one selected OS-signal holder retains its front claim")
            .advance();
        if prune_missing_native && delivery.recipient().is_native() {
            self.env
                .vm_registries
                .os_signal_inbox
                .prune_subscriber(delivery.signal_name(), delivery.recipient().target());
        }
        if completed {
            pending
                .claim
                .take()
                .expect("one completed selected OS-signal holder retains its claim")
                .commit();
        } else {
            self.io.pending_selected_os_signal = Some(pending);
        }
    }

    /// Advance one bounded selected trace-delivery marker transition.
    ///
    /// Barrier fan-out and marker materialization share the origin FIFO but
    /// never a process heap. The marker route is resolved only after every
    /// physical scheduler acknowledges, so caller exit retires the completion
    /// while target exit has no effect on the already validated identity.
    fn drive_selected_trace_delivered(&mut self) {
        use crate::io::SelectedTraceDeliveredMarkerState;

        self.io.drive_trace_delivered_fanout();
        let Some(mut completion) =
            self.io
                .pending_trace_delivered_completion
                .take()
                .or_else(|| {
                    self.io
                        .trace_delivered_completion_rx
                        .take_front()
                        .map(|result| crate::io::SelectedTraceDeliveredCompletion {
                            state: Some(SelectedTraceDeliveredMarkerState::Pending(result)),
                        })
                })
        else {
            return;
        };
        let state = completion
            .state
            .take()
            .expect("one selected trace completion retains its exact stage");
        match state {
            SelectedTraceDeliveredMarkerState::Pending(result) => {
                if result.failed.load(std::sync::atomic::Ordering::Acquire) {
                    #[cfg(feature = "test-observability")]
                    {
                        self.io.trace_delivered_observation.failed_retirements += 1;
                    }
                    return;
                }
                let route = match self
                    .kernel
                    .state()
                    .prepare_resident_delivery_route(&result.caller)
                {
                    Ok(Some(route)) => route,
                    Ok(None) => {
                        #[cfg(feature = "test-observability")]
                        {
                            self.io
                                .trace_delivered_observation
                                .missing_caller_retirements += 1;
                        }
                        return;
                    }
                    Err(()) => {
                        completion.state = Some(SelectedTraceDeliveredMarkerState::Pending(result));
                        self.io.pending_trace_delivered_completion = Some(completion);
                        return;
                    }
                };
                completion.state = Some(SelectedTraceDeliveredMarkerState::Source {
                    route,
                    source: crate::io::SelectedTraceDeliveredMessage {
                        target: result.target.clone(),
                        reference: result.reference.clone(),
                    },
                });
                self.io.pending_trace_delivered_completion = Some(completion);
            }
            SelectedTraceDeliveredMarkerState::Source { route, source } => {
                match dreamvm_nif::EncodeRecipe::try_from_owned(source) {
                    Ok(recipe) => {
                        let (owned, plan) = recipe.into_parts();
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Build { route, owned, plan });
                    }
                    Err(failure) => {
                        let dreamvm_nif::EncodeFailure {
                            source,
                            owned_roles,
                            rejection: _,
                        } = failure;
                        drop(owned_roles);
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Source { route, source });
                    }
                }
                self.io.pending_trace_delivered_completion = Some(completion);
            }
            SelectedTraceDeliveredMarkerState::Build { route, owned, plan } => {
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.kernel.state().term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| {
                        self.kernel.state().atom_table().intern(atom.as_str())
                    },
                ) {
                    Ok((message, retirement_incident)) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::trace_delivered",
                                "selected trace marker build contained a retirement panic"
                            );
                        }
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Owned { route, message });
                        self.io.pending_trace_delivered_completion = Some(completion);
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => {
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Build { route, owned, plan });
                        self.io.pending_trace_delivered_completion = Some(completion);
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    }) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::trace_delivered",
                                "selected trace marker build failed after owner commit"
                            );
                        }
                    }
                }
            }
            SelectedTraceDeliveredMarkerState::Owned { route, message } => {
                match dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
                    message,
                    dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                        "system",
                    )),
                ) {
                    Ok(message) => {
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Staged { route, message });
                    }
                    Err(message) => {
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Owned { route, message });
                    }
                }
                self.io.pending_trace_delivered_completion = Some(completion);
            }
            SelectedTraceDeliveredMarkerState::Staged { route, message } => {
                completion.state = Some(match route.prepare_user_message_recover(message) {
                    Ok(publication) => SelectedTraceDeliveredMarkerState::Prepared { publication },
                    Err((route, message)) => {
                        SelectedTraceDeliveredMarkerState::Staged { route, message }
                    }
                });
                self.io.pending_trace_delivered_completion = Some(completion);
            }
            SelectedTraceDeliveredMarkerState::Prepared { publication } => {
                match self.kernel.with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, publication)
                }) {
                    Ok(true) => {
                        #[cfg(feature = "test-observability")]
                        {
                            self.io.trace_delivered_observation.markers_committed += 1;
                        }
                    }
                    Ok(false) => {}
                    Err(incident) => {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            }
        }
    }

    /// Advance one bounded selected OS-signal fan-out transition.
    fn drive_pending_selected_os_signal(&mut self) {
        use crate::io::{
            PendingSelectedOsSignalFanout, PendingSelectedOsSignalState, SelectedOsSignalMessage,
        };

        if self.io.pending_selected_os_signal.is_none() {
            if !self.env.vm_registries.os_signal_inbox.has_pending() {
                return;
            }
            let signal_server = self
                .env
                .atom_table
                .by_name("erl_signal_server")
                .and_then(|name| self.kernel.services.whereis_name(&name))
                .and_then(|registered| match registered {
                    dreamvm_process::RegName::Pid(pid) => Some(pid),
                    dreamvm_process::RegName::Port(_) => None,
                });
            let claim = match self
                .env
                .vm_registries
                .os_signal_inbox
                .claim_front(signal_server)
            {
                Ok(Some(claim)) => claim,
                Ok(None) | Err(_) => return,
            };
            self.io.pending_selected_os_signal = Some(PendingSelectedOsSignalFanout {
                claim: Some(claim),
                state: None,
            });
        }

        let mut pending = self
            .io
            .pending_selected_os_signal
            .take()
            .expect("one selected OS-signal holder was observed");
        let Some(state) = pending.state.take() else {
            let delivery = pending
                .claim
                .as_ref()
                .expect("one selected OS-signal holder retains its front claim")
                .current();
            let Some(delivery) = delivery else {
                pending
                    .claim
                    .take()
                    .expect("one empty selected OS-signal fan-out retains its claim")
                    .commit();
                return;
            };
            let signal = match self.env.atom_table.by_name(delivery.signal_name()) {
                Some(signal) => signal,
                None => match self.env.atom_table.intern(delivery.signal_name()) {
                    Ok(signal) => signal,
                    Err(_) => {
                        self.io.pending_selected_os_signal = Some(pending);
                        return;
                    }
                },
            };
            pending.state = Some(PendingSelectedOsSignalState::Source {
                delivery,
                source: SelectedOsSignalMessage {
                    signal: signal.into(),
                },
            });
            self.io.pending_selected_os_signal = Some(pending);
            return;
        };

        match state {
            PendingSelectedOsSignalState::Source { delivery, source } => {
                let route = match self
                    .kernel
                    .state()
                    .prepare_resident_delivery_route(delivery.recipient().target())
                {
                    Ok(Some(route)) => route,
                    Ok(None) => {
                        self.settle_selected_os_signal_recipient(pending, delivery, true);
                        return;
                    }
                    Err(()) => {
                        pending.state =
                            Some(PendingSelectedOsSignalState::Source { delivery, source });
                        self.io.pending_selected_os_signal = Some(pending);
                        return;
                    }
                };
                match dreamvm_nif::EncodeRecipe::try_from_owned(source) {
                    Ok(recipe) => {
                        let (owned, plan) = recipe.into_parts();
                        pending.state = Some(PendingSelectedOsSignalState::Build {
                            delivery,
                            route,
                            owned,
                            plan,
                        });
                    }
                    Err(failure) => {
                        let dreamvm_nif::EncodeFailure {
                            source,
                            owned_roles,
                            rejection: _,
                        } = failure;
                        drop(owned_roles);
                        pending.state =
                            Some(PendingSelectedOsSignalState::Source { delivery, source });
                    }
                }
                self.io.pending_selected_os_signal = Some(pending);
            }
            PendingSelectedOsSignalState::Build {
                delivery,
                route,
                owned,
                plan,
            } => match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.kernel.state().term_domain_lease(),
                owned,
                plan,
                |atom: erly_symbols::Atom| self.kernel.state().atom_table().intern(atom.as_str()),
            ) {
                Ok((message, retirement_incident)) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::os_signal",
                            "selected OS-signal build contained a retirement panic"
                        );
                    }
                    pending.state = Some(PendingSelectedOsSignalState::Owned {
                        delivery,
                        route,
                        message,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    pending.state = Some(PendingSelectedOsSignalState::Build {
                        delivery,
                        route,
                        owned,
                        plan,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
                }) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::os_signal",
                            "selected OS-signal materialization failed after owner commit"
                        );
                    }
                    self.settle_selected_os_signal_recipient(pending, delivery, false);
                }
            },
            PendingSelectedOsSignalState::Owned {
                delivery,
                route,
                message,
            } => match dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
                message,
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
            ) {
                Ok(message) => {
                    pending.state = Some(PendingSelectedOsSignalState::Staged {
                        delivery,
                        route,
                        message,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
                Err(message) => {
                    pending.state = Some(PendingSelectedOsSignalState::Owned {
                        delivery,
                        route,
                        message,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
            },
            PendingSelectedOsSignalState::Staged {
                delivery,
                route,
                message,
            } => match route.prepare_user_message_recover(message) {
                Ok(publication) => {
                    pending.state = Some(PendingSelectedOsSignalState::Prepared {
                        delivery,
                        publication,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
                Err((route, message)) => {
                    pending.state = Some(PendingSelectedOsSignalState::Staged {
                        delivery,
                        route,
                        message,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
            },
            PendingSelectedOsSignalState::Prepared {
                delivery,
                publication,
            } => {
                let outcome = self.kernel.with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, publication)
                });
                match outcome {
                    Ok(true) => self.settle_selected_os_signal_recipient(pending, delivery, false),
                    Ok(false) => self.settle_selected_os_signal_recipient(pending, delivery, true),
                    Err(incident) => {
                        // Message and routed wake commit before the only
                        // fallible callback. Do not replay an accepted signal.
                        crate::host_attachment::retire_panic_contained(incident);
                        self.settle_selected_os_signal_recipient(pending, delivery, false);
                    }
                }
            }
        }
    }

    // Advance only an already admitted original bank. Its work is restored
    // before rethrow or ordinary reply publication, including first attempts
    // required by the exact retained Home control head.
    fn drive_original_classic_tcp_cohort(
        &mut self,
        mut work: dreamvm_port::PreparedClassicOperationWork,
    ) {
        // Preserve the original one-selected-request work bound: cancel
        // or poll its source, then restore the rest for a later turn.
        let progress = if let Some(mut operation) = work.take_cancelled_accept() {
            operation
                .rollback(&mut self.io.port_table)
                .expect("caller close rolls back the exact async child admission");
            if let Err(incident) = operation.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            Ok(())
        } else {
            let progress =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work.poll_host()));
            if matches!(progress, Ok(true))
                && let Some(operation) =
                    self.io.port_table.stage_classic_operation_accept(&mut work)
                && let Err(incident) = operation.retire()
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            progress.map(|_| ())
        };
        if let Err(work) = self.io.port_table.restore_classic_operation_cohort(work)
            && let Err(incident) = work.retire_after_withdrawal(&mut self.io.port_table)
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        if let Err(incident) = progress {
            std::panic::resume_unwind(incident);
        }
    }

    #[inline(never)]
    pub(crate) fn deliver_async_io_messages(&mut self) {
        self.deliver_selected_pg_notifications();

        // Multi-scheduler correctness: the socket-delivery registry and the
        // inet_async inbox are per-VM (shared across the N scheduler threads),
        // but every socket-owning / accept-awaiting process lives in exactly
        // one scheduler's Store. Both drains are destructive, so a scheduler
        // that consumed a delivery for a process it does not own would drop the
        // message (owner absent from its local Store) and the data would be
        // lost forever. The connection would hang and never reach the app.
        //
        // Each scheduler therefore takes only the deliveries whose owner is
        // present in its own Store, leaving the rest queued for the
        // owning scheduler's next slot. We filter on resident membership
        // (actual residency) rather than `home_is_local` because a process is
        // created on the scheduler running the spawning code, which need not be
        // the home the modulo resolver names. Residency is the authoritative
        // truth; the resolver is only a routing hint that can disagree with it
        // for a locally spawned child. In a single-scheduler VM, every local pid
        // resides in the one Store, so the filter keeps every delivery.
        //
        // The table borrow lives only for the duration of each `drain_where`
        // call (it returns an owned Vec), so the loop bodies below are free to
        // re-borrow `self` mutably for mailbox delivery.

        // Socket deliveries.
        let kernel = &self.kernel;

        let mut socket_deliveries = match self.io.pending_selected_socket_deliveries.take() {
            Some(pending) => pending,
            None => crate::io::PendingSelectedSocketDeliveries::from_drained(
                self.env
                    .socket_delivery_registry
                    .drain_where_with_driver_home(
                        |owner| kernel.drain_disposition(owner),
                        Some(self.io.port_table.original_home()),
                    ),
            ),
        };

        loop {
            let Some(delivery) = socket_deliveries.next() else {
                break;
            };
            if let socket_delivery::SocketMessage::DriverFailure {
                error,
                emit_closed,
                close_port,
                ..
            } = &delivery.message
            {
                let socket_delivery::SocketIdentity::Port(port) = &delivery.socket else {
                    panic!("driver failure retains original Port")
                };
                let port = port.clone();
                let emit_closed = *emit_closed;
                let close_port = *close_port;
                if let Some(error) = error
                    && let Ok(Some(owner)) = self.io.port_table.owner_snapshot(&port)
                    && let Ok(Some(route)) = self.io.port_table.classic_driver_delivery_route(&port)
                {
                    let notice =
                        match route.prepare_tcp_error_notice(owner, port.clone(), error.clone()) {
                            Ok(notice) => notice,
                            Err(_) => {
                                socket_deliveries.restore_front(delivery);
                                self.io.pending_selected_socket_deliveries =
                                    Some(socket_deliveries);
                                break;
                            }
                        };
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notice.commit()))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                self.apply_classic_driver_failure(
                    port,
                    close_port.then(|| Atom::known("normal")),
                    emit_closed,
                    None,
                    None,
                );
                continue;
            }
            let owner = &delivery.owner;
            // Task D (active-mode owner-check): if the controlling process has
            // already exited, drop the delivery. The socket itself was closed by
            // `close_owned_sockets_for_owner` on the owner's exit path; the
            // dangling delivery is a race between the reader task queuing a
            // message and the scheduler's drain running after the exit sweep.
            // OTP drops messages to dead pids silently (matching the port loop
            // below). We do NOT attempt to close the socket here again --
            // the exit path already did it; `close_owned_sockets_for_owner` is
            // idempotent but the extra O(n) scan on every dead-owner delivery
            // is not worth it.
            //
            // OTP reference: `inet_drv.c` -- the driver's output callback
            // checks that the port's connected process is alive before sending.
            if !self.kernel.resident_is_alive(owner) {
                if let socket_delivery::SocketMessage::ClosedNotice(receipt) = &delivery.message
                    && let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            receipt.complete()
                        }))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                continue;
            }

            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::ClosedNotice(_)
                    | socket_delivery::SocketMessage::Passive
                    | socket_delivery::SocketMessage::EmptyOutQueue
                    | socket_delivery::SocketMessage::InetReply { .. }
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketPassiveBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_passive_delivery(owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if let socket_delivery::SocketMessage::ClosedNotice(receipt) =
                            &delivery.message
                            && let Err(incident) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    receipt.complete()
                                }))
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if should_wake && self.kernel.resident_is_alive(owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {
                        if let socket_delivery::SocketMessage::ClosedNotice(receipt) =
                            &delivery.message
                            && let Err(incident) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    receipt.complete()
                                }))
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            if matches!(&delivery.message, socket_delivery::SocketMessage::Data(_)) {
                let should_wake = self
                    .kernel
                    .with_resident(owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketDataBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_data_delivery(owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && self.kernel.resident_is_alive(owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::Datagram { .. }
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketDatagramBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_datagram_delivery(owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && self.kernel.resident_is_alive(owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::Sctp { .. }
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketSctpBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_sctp_delivery(owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && self.kernel.resident_is_alive(owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::PortData { .. }
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketPortDataBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_port_data_delivery(owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && self.kernel.resident_is_alive(owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::Framed { .. }
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketFramedBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_framed_delivery(owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && self.kernel.resident_is_alive(owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::FramedList(_)
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketListBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_list_delivery(owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && self.kernel.resident_is_alive(owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            // `{packet,http}` list-mode fields may be arbitrarily large. Keep
            // their parsed bytes in an owned payload and reserve this delivery's exact
            // inbox position; the owner builds at most one bounded charlist
            // slice each time it is scheduled. `http_bin` remains the direct
            // binary path below.

            if let socket_delivery::SocketMessage::FramedHttp {
                parsed,
                binary: false,
            } = &delivery.message
            {
                let should_wake = self
                    .kernel
                    .with_resident(owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                match self.kernel.install_selected_http_delivery(
                    owner,
                    parsed.clone(),
                    delivery.socket.clone(),
                    delivery.kind,
                    delivery.emit_passive,
                ) {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake {
                            // The same Service authority advances BEAM,
                            // taskless, and RustHost owners. The
                            // arrival-positioned placeholder is already
                            // visible before this wake becomes observable.
                            if self.kernel.resident_is_alive(owner) {
                                let _ = self.kernel.nominate_pending_resident_service(
                                    owner,
                                    0,
                                    dreamvm_timer::now_ms(),
                                );
                            }
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            if let socket_delivery::SocketMessage::FramedHttp {
                parsed,
                binary: true,
            } = &delivery.message
            {
                // `http_bin` has no unbounded cons spine, but it still enters
                // through the same destination-owned selected publication as
                // every other resident mailbox value. Prepare the optional
                // passive notification before the data becomes visible, then
                // defer the wake until the final adjacent publication.
                let data =
                    dreamvm_resources::http_delivery::prepare_selected_http_bin_message_plan(
                        parsed,
                        &delivery.socket,
                        delivery.kind,
                    )
                    .expect("active http_bin data plan is allocation-complete");
                let passive = delivery
                    .emit_passive
                    .then(|| {
                        dreamvm_resources::http_delivery::prepare_selected_http_passive_plan(
                            &delivery.socket,
                            delivery.kind,
                        )
                    })
                    .transpose()
                    .expect("active http_bin passive plan is allocation-complete");
                match self.kernel.publish_selected_message_build_plan(
                    owner,
                    data,
                    passive.is_none(),
                ) {
                    Ok(_) => {}
                    Err(failure) if failure.is_transient() => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                    Err(failure) => {
                        tracing::error!(
                            target: "dreamvm_sched::socket",
                            ?failure,
                            "active http_bin data refused by its destination owner"
                        );
                        continue;
                    }
                }
                // The data is visible, so a refused notice cannot restore the
                // delivery without replaying the data.
                if let Some(passive) = passive
                    && let Err(failure) = self
                        .kernel
                        .publish_selected_message_build_plan(owner, passive, true)
                {
                    tracing::error!(
                        target: "dreamvm_sched::socket",
                        ?failure,
                        "active http_bin passive notice refused after its data was published"
                    );
                }
                continue;
            }

            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::Closed
                    | socket_delivery::SocketMessage::Error(_)
                    | socket_delivery::SocketMessage::ErrorAtom(_)
            ) {
                let plan = socket_delivery::prepare_selected_socket_terminal_plan(
                    &delivery.message,
                    &delivery.socket,
                    delivery.kind,
                )
                .expect("selected socket terminal plan is allocation-complete")
                .expect("closed and error are selected socket terminal variants");
                match self
                    .kernel
                    .publish_selected_message_build_plan(owner, plan, true)
                {
                    Ok(_) => {}
                    Err(failure) if failure.is_transient() => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                    Err(failure) => {
                        tracing::error!(
                            target: "dreamvm_sched::socket",
                            ?failure,
                            "socket terminal refused by its destination owner"
                        );
                    }
                }
                continue;
            }
        }

        // `prim_inet:async_accept/2` completions.
        //
        // Each `PidMessage` carries a fully-formed
        // `{inet_async, ListenSocket, Ref, Result}` term and the destination
        // pid. Deliver it the same way as active-mode socket messages: push
        // into the mailbox and wake a parked owner. Dead-pid delivery is
        // silently skipped (same policy as sockets and ports).
        //
        // OTP shape: `inet_drv.c` `async_reply` ->
        // `{inet_async, ListenSocket, Ref, {ok, AcceptedSocket} | {error, Reason}}`.
        let kernel = &self.kernel;
        let completions = self
            .env
            .native_message_inbox
            .drain_where(|to| kernel.drain_disposition(to));
        self.io
            .pending_native_messages
            .extend(completions.into_iter().map(|c| (c.to, c.message)));

        // Emulator-service messages addressed to a local registered name.
        //
        // The producer cannot read scheduler-owned process state, so name
        // resolution happens here. Each sibling scheduler takes only messages
        // whose current registered pid it owns; this preserves per-VM and
        // multi-scheduler isolation while giving native BIFs the equivalent of
        // `enif_send` to a system process. The modern socket host uses the
        // exact OTP registry protocol (`{'$socket', add|del, Socket}`).
        let kernel = &self.kernel;
        let services = &self.kernel.services;
        let registered = self
            .env
            .native_message_inbox
            .drain_registered_where(|name| {
                matches!(
                    services.whereis_name(&AtomIndex::pack(name.clone(), 0, 0)),
                    Some(RegName::Pid(pid)) if kernel.contains_resident(&pid)
                )
            });
        for message in registered {
            let name = AtomIndex::pack(message.to, 0, 0);
            if let Some(RegName::Pid(owner)) = self.kernel.services.whereis_name(&name) {
                self.io
                    .pending_native_messages
                    .push_back((owner, message.message));
            }
        }
        self.publish_pending_native_messages();

        // The graph is already withdrawn. A Closing driver retains its exact
        // source and index token only until the original output becomes empty.
        if let Some(retired) = self.io.port_table.take_completed_classic_flush() {
            let notify = Arc::clone(self.io.port_table.data_notify());
            if let Err(incident) = retired.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            // Give another completed seat a bounded turn, without holding the
            // table loan across notification or source destruction.
            notify.notify_one();
        }

        // The accepted CONNECT keeps its original descriptor operation even
        // when its caller disappears. Only recipient publication is discarded.
        self.io.port_table.advance_linked_tcp_connect();

        // Lend the original operation bank as one cohort. Its exact vacant
        // seat prevents a second admission while host polling runs outside the
        // table loan. Every pending record returns before ordinary delivery.
        if !self.kernel.selected_host_op_cutoff_active()
            && let Some(work) = self.io.port_table.take_nominated_classic_operation_cohort()
        {
            self.drive_original_classic_tcp_cohort(work);
        }

        // Port deliveries stay in the original table FIFO through source
        // preparation. No table guard crosses destination publication or Drop.
        if self.io.port_table.has_pending_messages()
            && self.io.port_table.stage_selected_port_deliveries().is_ok()
        {
            loop {
                if self.kernel.selected_host_op_cutoff_active() {
                    break;
                }
                if self.io.port_table.classic_async_io_front().is_some() {
                    let mut operation = self
                        .io
                        .port_table
                        .take_classic_async_io_front()
                        .expect("same original async IO front");
                    if !operation.needs_reply()
                        || self.kernel.publish_classic_async_io(&mut operation)
                    {
                        let live = self.io.port_table.classic_async_io_is_live(&operation);
                        operation.activate_ready(live);
                        if let Err(incident) = operation.retire() {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        continue;
                    }
                    self.io.port_table.restore_classic_async_io_front(operation);
                    break;
                }
                if self.io.port_table.classic_async_accept_front().is_some() {
                    let mut work = self
                        .io
                        .port_table
                        .take_classic_async_accept_front()
                        .expect("same completed async source");
                    if !work.operation_mut().caller_is_live() {
                        work.operation_mut()
                            .rollback(&mut self.io.port_table)
                            .expect("exact canceled async child");
                        if let Err(incident) = work.retire() {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        continue;
                    }
                    let failure = matches!(work.operation_mut().ready(), Some(Err(_)));
                    if failure {
                        work.operation_mut()
                            .rollback(&mut self.io.port_table)
                            .expect("failed accept keeps original child rollback");
                    }
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.kernel.publish_classic_async_accept(
                            &mut self.io.port_table,
                            work.operation_mut(),
                        )
                    }));
                    match result {
                        Ok(true) => {
                            let activation =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    work.operation_mut().activate_ready()
                                }));
                            let retirement = work.retire();
                            for incident in
                                [activation.err(), retirement.err()].into_iter().flatten()
                            {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            continue;
                        }
                        Ok(false) => {
                            self.io.port_table.restore_classic_async_accept_front(work);
                            break;
                        }
                        Err(incident) => {
                            self.io.port_table.restore_classic_async_accept_front(work);
                            std::panic::resume_unwind(incident);
                        }
                    }
                }
                let Some(front) = self.io.port_table.selected_port_delivery_front() else {
                    break;
                };
                if front.is_read_episode() {
                    match self
                        .kernel
                        .prepare_port_read_episode_trace(&mut self.io.port_table, self.id.0)
                    {
                        Ok(Some(trace)) => {
                            self.kernel
                                .retain_selected_driver_close_trace(trace, None, None);
                            break;
                        }
                        Ok(None) => {
                            match self.io.port_table.prepare_selected_read_episode_front() {
                                Ok(true) => {}
                                Ok(false) => {
                                    let cancelled = self
                                        .io
                                        .port_table
                                        .take_selected_port_delivery_front()
                                        .expect("original withdrawn read source");
                                    if let Err(incident) = cancelled.retire() {
                                        crate::host_attachment::retire_panic_contained(incident);
                                    }
                                    continue;
                                }
                                Err(_) => break,
                            }
                        }
                        Err(refused) => {
                            if let Some(refused) = refused
                                && let Err(incident) = refused.retire()
                            {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            break;
                        }
                    }
                    if matches!(
                        self.io
                            .port_table
                            .selected_port_delivery_front()
                            .expect("original prepared read")
                            .parts()
                            .4,
                        PortMessage::ReadProgress
                    ) {
                        let original = self
                            .io
                            .port_table
                            .take_selected_port_delivery_front()
                            .expect("framing-only callback");
                        if let Err(incident) = original.retire_completed() {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        continue;
                    }
                }
                let front = self
                    .io
                    .port_table
                    .selected_port_delivery_front()
                    .expect("same prepared delivery");
                let (port, _owner, _binary_mode, _owner_linked, message) = front.parts();
                if matches!(message, PortMessage::Exit | PortMessage::DriverExit(_)) {
                    let port = port.clone();
                    if !self.settle_selected_natural_port_exit(&port) {
                        break;
                    }
                    continue;
                }
                match self
                    .kernel
                    .prepare_port_output_trace(&mut self.io.port_table, self.id.0)
                {
                    Ok(Some(trace)) => {
                        self.kernel
                            .retain_selected_driver_close_trace(trace, None, None);
                        break;
                    }
                    Ok(None) => {}
                    Err(trace) => {
                        if let Some(trace) = trace
                            && let Err(incident) = trace.retire()
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        break;
                    }
                }
                let (port, owner, binary_mode, _, message) = self
                    .io
                    .port_table
                    .selected_port_delivery_front()
                    .expect("original output front remains")
                    .parts();
                let plan = match dreamvm_port::prepare_selected_port_message_plan(
                    port,
                    message,
                    binary_mode,
                ) {
                    Ok(plan) => plan,
                    Err(_) => break,
                };
                if self
                    .kernel
                    .publish_selected_port_message(owner, port, plan)
                    .is_err()
                {
                    break;
                }
                if self
                    .io
                    .port_table
                    .selected_port_delivery_front_mut()
                    .expect("original callback output accepted")
                    .advance_read_episode()
                {
                    continue;
                }
                let delivery = self
                    .io
                    .port_table
                    .take_selected_port_delivery_front()
                    .expect("the prepared original FIFO front is unchanged");
                if let Err(incident) = delivery.retire_completed() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }

        // --- OS signals (os:set_signal/2 with handle) ---
        //
        // Tokio watcher tasks (spawned by the `os:set_signal/2` BIF) push the
        // signal atom name into `os_signal_inbox` whenever the OS delivers the
        // signal. Here we drain the inbox and forward each event as
        // `{notify, SignalAtom}` to the `erl_signal_server` named process.
        //
        // OTP shape: `erts/emulator/sys/unix/sys.c::signal_notify_requested`
        // sends `{notify, type}` to `erl_signal_server`. `gen_event:handle_event`
        // then fans the event out to registered handlers (e.g. `prim_tty_sighandler`).
        //
        // If `erl_signal_server` is not yet registered (early boot or no kernel
        // app), the messages are silently dropped -- matching OTP's own guard
        // in `signal_notify_requested` (`erts_whereis_name_to_id` check).
        // Arm any OS-signal watchers requested by native `Env::trap_signal`
        // subscriptions. The scheduler owns the tokio `Handle`; the
        // interpreter slot that ran the verb does not, so the verb recorded the
        // request and we arm the same `os:set_signal` producer here. Idempotent
        // per VM and signal. The pending list is empty on the overwhelming
        // common slot (a cheap `mem::take`).
        for sig_name in self.kernel.state_mut().take_pending_signal_arms() {
            dreamvm_bif_erlang::arm_signal_watcher(&sig_name, Arc::clone(&self.env.vm_registries));
        }

        self.drive_pending_selected_os_signal();

        self.drive_selected_trace_delivered();

        // Selected trace publication enqueues complete frames in the sole
        // port-owned driver queue. Service its nonblocking accept/write step
        // every slot so admitted frames reach the live client.
        if !self.kernel.selected_host_op_cutoff_active() && self.port_table_mut().has_ip_tracers() {
            match self.port_table_mut().flush_ip_tracers() {
                Ok(false) => {}
                Ok(true) | Err(_) => self.arm_selected_native_continuation_retry(),
            }
        }
    }

    fn retire_prepared_natural_port_links(
        links: Vec<dreamvm_process::PreparedResidentPortExitDelivery>,
    ) {
        for link in links {
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(link)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
    }

    // The exact EOF remains installed until every trace/name/notification
    // source is admitted. Accepted custom events use the original Home head.
    fn settle_selected_natural_port_exit(&mut self, port: &DreamPort) -> bool {
        if !self.io.port_table.is_port_open(port).unwrap_or(false) {
            let delivery = self
                .io
                .port_table
                .take_selected_port_delivery_front()
                .expect("one stale original EOF front");
            if let Err(incident) = delivery.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return true;
        }
        let failure = match self
            .io
            .port_table
            .selected_port_delivery_front()
            .map(|front| front.parts().4)
        {
            Some(PortMessage::DriverExit(reason)) => {
                Some(OwnedTerm::portable_atom(Atom::known(reason)))
            }
            _ => None,
        };
        let linked = match self.io.port_table.linked_processes(port) {
            Ok(linked) => linked,
            Err(_) => return false,
        };
        let mut links = Vec::new();
        if links.try_reserve_exact(linked.len()).is_err() {
            return false;
        }
        for target in &linked {
            match self.kernel.prepare_selected_natural_port_exit(
                target,
                port,
                true,
                failure.as_ref(),
            ) {
                Ok(Some(route)) => links.push(route),
                Ok(None) => {}
                Err(()) => {
                    Self::retire_prepared_natural_port_links(links);
                    return false;
                }
            }
        }
        let reason = failure.unwrap_or_else(|| OwnedTerm::portable_atom(Atom::known("normal")));
        let mut sessions = self
            .env
            .vm_registries
            .trace_write();
        let mut trace = match self.kernel.prepare_port_close_trace(
            &mut self.io.port_table,
            &mut sessions,
            port,
            &reason,
            self.id.0,
        ) {
            Ok(trace) => trace,
            Err(trace) => {
                drop(sessions);
                if let Some(trace) = trace
                    && let Err(incident) = trace.retire()
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                Self::retire_prepared_natural_port_links(links);
                return false;
            }
        };
        let checkpoint = self.io.port_table.monitor_down_checkpoint();
        let domain = self.io.port_table.identity_domain().clone();
        let (delivery, mut removal) = match self.io.port_table.commit_selected_natural_exit_front()
        {
            Ok(Some(outcome)) => outcome,
            Ok(None) | Err(_) => {
                drop(sessions);
                if let Err(incident) = trace.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                Self::retire_prepared_natural_port_links(links);
                return false;
            }
        };
        trace.commit_retirement(&mut sessions, &domain);
        drop(sessions);
        trace.retain_notifications(&mut self.io.port_table, checkpoint, links);
        removal.finish_callbacks();
        trace.retain_natural_sources(&mut removal);
        let (removed, sources) = removal.into_parts();
        assert!(
            removed,
            "the retained natural EOF owned its exact Live seat"
        );
        trace.retain_natural_retirement(delivery, sources);
        // Handoff precedes arbitrary removed-source retirement. The Driver
        // completion has no socket receipt or second result-channel owner.
        self.kernel
            .retain_selected_driver_close_trace(trace, None, None);
        self.arm_selected_native_continuation_retry();
        true
    }

    /// Stage classic-inet reader barriers before the old-owner delivery drain.
    ///
    /// Receiving the completion establishes that every earlier provider write
    /// is already visible to the shared delivery registry. Retaining the owned
    /// completion batch across the immediately following generic drain creates
    /// the required happens-before barrier without pausing that registry yet.
    pub(crate) fn stage_selected_inet_control_quiescence(&mut self) {
        if self.io.pending_inet_control_quiescence.is_some() {
            return;
        }
        let staged = self.io.inet_control_rx.drain_owned();
        if !staged.is_empty() {
            self.io.pending_inet_control_quiescence =
                Some(crate::io::PendingSelectedInetControlQuiescence {
                    completions: staged,
                    delivery_barrier: Default::default(),
                });
        }
    }

    /// Mark the ordinary delivery pass as the required post-quiescence drain.
    ///
    /// A retained suffix predating the barrier must finish first. Only a pass
    /// that starts with no retained suffix performs a fresh destructive drain
    /// of the live registry and therefore closes the reader cutoff.
    pub(crate) fn begin_selected_inet_control_delivery_barrier(&mut self) {
        let Some(staged) = self.io.pending_inet_control_quiescence.as_mut() else {
            return;
        };
        staged
            .delivery_barrier
            .begin_ordinary_pass(self.io.pending_selected_socket_deliveries.is_some());
    }

    /// Start the fresh registry drain after an older retained suffix clears.
    ///
    /// This second pass is necessary when the ordinary pass entered with a
    /// pre-barrier retry cursor. It cannot be folded into settlement: the
    /// quiescence completion remains owned until every delivery from this
    /// fresh drain is admitted under the old owner.
    pub(crate) fn finish_selected_inet_control_delivery_barrier(&mut self) {
        let needs_fresh_drain = self
            .io
            .pending_inet_control_quiescence
            .as_ref()
            .is_some_and(|staged| {
                staged
                    .delivery_barrier
                    .needs_followup_pass(self.io.pending_selected_socket_deliveries.is_some())
            });
        if !needs_fresh_drain {
            return;
        }
        self.io
            .pending_inet_control_quiescence
            .as_mut()
            .expect("checked staged inet quiescence")
            .delivery_barrier
            .begin_followup_pass();
        self.deliver_async_io_messages();
    }

    /// Pause and admit barriers after the post-quiescence delivery drain.
    ///
    /// A retained socket-delivery suffix means the generic drain stopped on
    /// allocation refusal, so the staged completion stays untouched. Once the
    /// suffix is empty, the quiesced reader cannot add a later write and every
    /// earlier write has materialized under the old owner. Only then may the
    /// provider registry pause and the mailbox-forwarding holder become live.
    pub(crate) fn settle_selected_inet_control_quiescence(&mut self) {
        let retained_suffix = self.io.pending_selected_socket_deliveries.is_some();
        if self
            .io
            .pending_inet_control_quiescence
            .as_ref()
            .is_some_and(|staged| !staged.delivery_barrier.allows_settlement(retained_suffix))
        {
            return;
        }
        let Some(mut staged) = self.io.pending_inet_control_quiescence.take() else {
            return;
        };
        while let Some(completion) = staged.completions.next() {
            if let Err(completion) = self
                .kernel
                .accept_selected_inet_control_quiesced(completion)
            {
                staged
                    .completions
                    .restore_front(completion)
                    .unwrap_or_else(|_| {
                        unreachable!("one claimed inet completion restores its empty front")
                    });
                self.io.pending_inet_control_quiescence = Some(staged);
                return;
            }
        }
        debug_assert!(staged.completions.is_empty());
    }

    /// Publish drained native messages to their owners in arrival order.
    ///
    /// The drains are destructive, so an owner that still holds an earlier
    /// receive-trace terminal keeps the head and everything behind it queued
    /// until its next service clears the holder. Owners that exited drop their
    /// messages, as ordinary sends to dead pids do.
    fn publish_pending_native_messages(&mut self) {
        while let Some((owner, message)) = self.io.pending_native_messages.pop_front() {
            let Some(trace_pending) = self.kernel.with_resident(&owner, |process| {
                process.has_selected_receive_trace_holder()
            }) else {
                continue;
            };
            if trace_pending {
                self.io.pending_native_messages.push_front((owner, message));
                break;
            }
            if let Err(failure) = self
                .kernel
                .publish_selected_message_envelope(&owner, message, true)
            {
                tracing::error!(
                    target: "dreamvm_sched::native_message",
                    ?failure,
                    "native message refused by its destination owner"
                );
            }
        }
    }

    /// Publish one bounded FIFO slice of installed process-group events.
    ///
    /// A failed recipe preparation or destination transaction restores the
    /// exact notification to the service head. The event routes to a subscriber
    /// homed on any scheduler, and a dead subscriber consumes it, matching
    /// ordinary send-to-dead-pid semantics.
    fn deliver_selected_pg_notifications(&mut self) {
        const PG_NOTIFICATION_PASS_BOUND: usize = 64;

        let services = &self.env.vm_registries.services;
        for _ in 0..PG_NOTIFICATION_PASS_BOUND {
            let Some(notification) = services.take_pg_notification() else {
                break;
            };
            let plan = match notification.payload.prepare_plan() {
                Ok(plan) => plan,
                Err(_) => {
                    services.restore_pg_notification(notification);
                    break;
                }
            };
            if self
                .kernel
                .publish_selected_system_message(&notification.subscriber, plan)
                .is_err()
            {
                services.restore_pg_notification(notification);
                break;
            }
        }
    }

    /// Keep the original future parked while its unconditional kill reaches
    /// the ordered signal fold. The accepted claim and Inbox are the same
    /// irrevocable authority before and after ingress publication.
    fn retain_trap_for_pending_direct_kill(&mut self, pid: &DreamPid) -> bool {
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return true;
        }
        if !self.kernel.resident_has_staged_high_priority_signal(pid)
            && !self
                .kernel
                .with_resident(pid, |process| process.inbox.has_pending_direct_kill())
                .unwrap_or(false)
        {
            return false;
        }
        // A hard load_binary purge must poll its original trap to collect
        // the live-code scan, reap old-code holders, and publish the retained
        // candidate. Its fatal exit remains queued for the interpreter's
        // post-publication signal drain. Republishing the trap through the
        // generic direct-kill path would nominate an immediate Service while
        // that Service correctly defers the kill, leaving both owners spinning.
        let retained_hard_load_scan = self
            .kernel
            .with_resident(pid, |process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.pending_purge_scan.as_ref())
                    .is_some_and(|scan| {
                        scan.is_hard
                            && scan.purpose
                                == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary
                    })
            })
            .unwrap_or(false);
        let retained_load_final = self
            .kernel
            .with_beam_task(pid, |task| task.interp.has_retained_load_binary_signal_barrier())
            .unwrap_or(false);
        if retained_hard_load_scan || retained_load_final {
            return false;
        }
        assert!(
            self.kernel.publish_pending_trap(pid),
            "an accepted direct kill retains the original trap notification"
        );
        self.nominate_selected_resident_service(pid, 0);
        true
    }

    /// Resume processes whose blocking-I/O BIF trap has completed.
    ///
    /// When a process calls a blocking I/O BIF (`gen_tcp:accept/recv/send`,
    /// `ssl:*`, `pg:*`), the BIF returns `NativeOutcome::Trap(future)` and the
    /// interpreter installs the future on `Process.pending_trap`, then parks
    /// the caller in `TrapWaiting`. This function polls every published future
    /// once per scheduler slot with its original home's readiness waker.
    /// A completion wakes the existing trap park source; the canonical pending
    /// set remains the only owner of future polling and settlement. Manual
    /// polling still cannot rely on Tokio replenishing a cooperative task
    /// budget. The usual shape is spawned work plus a direct
    /// completion-slot probe. A Tokio leaf future must be wrapped in
    /// `tokio::task::unconstrained` before it enters this manual poll path.
    ///
    /// For each ready future:
    /// - `Poll::Ready(Ok(result))` -- write `result` into `X[0]` and re-enqueue.
    /// - `Poll::Ready(Err(exc))` -- write `exc` into `task.interp.exception` and
    ///   re-enqueue (the dispatch loop consumes `pending_exception` at slot entry).
    ///
    /// OTP analogue: a trapped BIF's continuation is scheduled when its async
    /// dependency is ready (`erts_resume` / the I/O readiness path), placing the
    /// result in the process's argument registers before it runs again.
    pub(super) fn resume_completed_traps(&mut self, retry_exclusions: &mut Vec<DreamPid>) {
        // Final halt keeps the original notifications for terminal retirement.
        // Paused init-stop has not published Immediate and may still resume.
        if matches!(
            self.env.halt_cell.get(),
            Some((_, crate::environment::HaltKind::Immediate))
        ) {
            return;
        }

        for pid in self.kernel.pids_with_pending_traps() {
            // Terminal custody owns cancellation of this same pending future.
            // A retained Closing body must not enter an ordinary BEAM loan or
            // poll a late completion while its exact owner exit is pending.
            if self.retain_trap_for_pending_direct_kill(&pid) {
                continue;
            }
            if retry_exclusions.iter().any(|excluded| excluded == &pid) {
                // Inbound work between polls may cancel the retained future
                // or retire the process. Re-publish only the exact still-
                // parked owner; every other candidate continues through this
                // pass normally.
                let retry_still_parked = self
                    .kernel
                    .with_resident(&pid, |process| {
                        process.status == ProcessStatus::TrapWaiting
                            && process.pending_trap.is_some()
                    })
                    .unwrap_or(false);
                if retry_still_parked {
                    assert!(
                        self.kernel.publish_pending_trap(&pid),
                        "a live retained trap retry has allocation-complete publication storage"
                    );
                }
                continue;
            }

            // A fiber trap resumes through a dedicated branch: it
            // re-polls its `FiberFuture` under the ambient channel, gated by
            // `fiber_park`, and applies its next park desire to `Process`
            // state. `is_fiber` is set only on fiber processes, so this one
            // flag read routes it and the plain I/O trap path below is
            // untouched (zero overhead on the non-fiber path).
            if self.kernel.with_resident(&pid, |p| p.flags.is_fiber) == Some(true) {
                self.poll_fiber_trap(&pid);
                continue;
            }

            // Keep a ready off-VM completion untouched while a canonical
            // suspension hold is active. Preserve its notification for resume.
            if self.kernel.with_resident(&pid, |process| {
                process.has_suspend_hold() || process.has_suspension_timer_custody()
            }) == Some(true)
            {
                assert!(
                    self.kernel.publish_pending_trap(&pid),
                    "a held native trap retains its prepared notification"
                );
                continue;
            }

            if self.kernel.with_beam_task_mut(&pid, |task| {
                task.pending_resident_materialization.try_admit().is_ok()
            }) != Some(true)
            {
                assert!(
                    self.kernel.publish_pending_trap(&pid),
                    "a retained trap admission refusal preserves its notification"
                );
                continue;
            }

            // Poll under one scoped resident visit. The future stages effects;
            // the scheduler applies them after the visit returns.
            let trap_waker = &self.io.trap_completion_waker;
            let polled = self.kernel.with_resident_mut(&pid, |proc| {
                let fut = proc.pending_trap.as_mut()?;
                let mut context = std::task::Context::from_waker(trap_waker);
                // `TrapFuture = Pin<Box<dyn Future>>`. `as_mut()` gives
                // `Pin<&mut dyn Future>`, which implements `Future::poll`.
                Some(fut.as_mut().poll(&mut context))
            });

            let Some(Some(poll_result)) = polled else {
                continue;
            };

            match poll_result {
                std::task::Poll::Pending => {
                    self.kernel
                        .with_resident_ops(|residents| residents.publish_pending_trap(&pid));
                    continue;
                }
                std::task::Poll::Ready(outcome) => {
                    {
                        // A Ready future is removed before any destination
                        // mutation. Pending reinstalls the exact future above;
                        // Ready consumes it into one terminal and never stores
                        // recipe-owned state on the process again.
                        let can_take = self
                            .kernel
                            .with_resident_mut(&pid, |process| {
                                process.status == ProcessStatus::TrapWaiting
                                    && process.pending_trap.is_some()
                            })
                            .unwrap_or(false);
                        if !can_take || !self.take_pending_trap_for_terminal(&pid) {
                            continue;
                        }
                        if self.resolve_ready_trap_completion(&pid, outcome)
                            == SelectedTrapCompletionSettlement::RetryParked
                        {
                            retry_exclusions.push(pid);
                        }
                        continue;
                    };
                }
            }
        }
    }

    /// Resume a fiber trap through the fiber-aware branch of
    /// [`Self::resume_completed_traps`].
    ///
    /// A fiber is a `Process` whose whole execution is one `FiberFuture` in
    /// `pending_trap`. Unlike an I/O trap it does not resolve off a side
    /// channel; the scheduler owns resolution here. Before resuming the
    /// coroutine we check whether the fiber's recorded [`FiberPark`] is
    /// satisfied ([`Self::resolve_fiber_wake`]); if not, we keep the trap
    /// published and return without polling (the coroutine stays suspended at
    /// its yield -- resuming it every slot would hand it a stale payload). When
    /// it is satisfied, or on the first poll, we install the ambient
    /// channel with the resolved [`Resume`], poll the future (running the
    /// body), and either apply its next park desire to `Process` state
    /// (`Pending`) or resolve the completed body through the shared trap tail
    /// (`Ready`), exactly as an I/O trap would.
    fn poll_fiber_trap(&mut self, pid: &DreamPid) {
        const MAX_FIBER_SLOT_REDUCTIONS: u32 = 2_000;
        let mut slot_steps: u32 = 0;
        let mut consumed_installed_receive = false;

        loop {
            if self.retain_trap_for_pending_direct_kill(pid) {
                return;
            }

            // Direct mailbox wakes also reach this consumer before slot dispatch.
            // Preserve their original readiness without entering the user future.
            if matches!(
                self.env.halt_cell.get(),
                Some((_, crate::environment::HaltKind::Immediate))
            ) {
                assert!(
                    self.kernel.publish_pending_trap(pid),
                    "a halted fiber preserves its original trap notification"
                );
                return;
            }

            // Admission precedes receive/wake consumption and arbitrary future code.
            if self.kernel.with_beam_task_mut(pid, |task| {
                task.pending_resident_materialization.try_admit().is_ok()
            }) != Some(true)
            {
                assert!(
                    self.kernel.publish_pending_trap(pid),
                    "a retained fiber admission refusal preserves its notification"
                );
                return;
            }

            let effect_ready = self
                .kernel
                .with_resident(pid, |process| {
                    matches!(
                        process.fiber_park(),
                        Some(FiberPark::Deliver(FiberDeliver::EffectDone))
                    )
                })
                .unwrap_or(false);
            if effect_ready {
                // An accepted exit effect may have staged a fatal self signal.
                // Install its ordered prefix before resuming the issuing body.
                if self.kernel.resident_has_staged_ingress(pid) {
                    match self
                        .kernel
                        .drain_selected_resident_staging_with_tracer_context(
                            pid,
                            Some(&mut self.io.port_table),
                            &crate::selected_tracer_event::SelectedTracerEventContext::new(
                                &self.env,
                            ),
                            self.id.0,
                        ) {
                        crate::process_kernel::ResidentStagedDrainOutcome::Missing => return,
                        crate::process_kernel::ResidentStagedDrainOutcome::PendingSpawn
                        | crate::process_kernel::ResidentStagedDrainOutcome::Parked
                        | crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary {
                            ..
                        } => {
                            self.nominate_selected_resident_service(pid, 0);
                            return;
                        }
                        #[cfg(feature = "beam")]
                        crate::process_kernel::ResidentStagedDrainOutcome::MessageQueueDataConversionRequired => {
                            self.nominate_selected_resident_service(pid, 0);
                            return;
                        }
                        crate::process_kernel::ResidentStagedDrainOutcome::Fatal(fatal) => {
                            self.kernel.finish_resident_staged_fatal(pid, fatal);
                            return;
                        }
                        crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                            retirement_incident,
                        } => {
                            if retirement_incident {
                                tracing::error!(target: "dreamvm_sched::staged_delivery",
                                    "fiber effect prefix committed after contained owner retirement panic");
                            }
                        }
                    }
                }
                if self.kernel.resident_has_pending_owner_exit(pid) {
                    return;
                }
                if self
                    .kernel
                    .with_resident(pid, dreamvm_process::Process::has_pending_fatal_exit)
                    .unwrap_or(false)
                {
                    self.interrupt_trap_with_exit_signal(pid, &mut false);
                    return;
                }
            }
            if self
                .kernel
                .with_resident(pid, |process| {
                    process.pending_trap.is_some()
                        && (process.has_suspend_hold() || process.has_suspension_timer_custody())
                })
                .unwrap_or(false)
            {
                // The ready effect and body future stay untouched while the peer
                // is busy. Retain this notification so removing the final hold
                // cannot leave the send acknowledgement without a later poll.
                assert!(
                    self.kernel.publish_pending_trap(pid),
                    "a held fiber retains its prepared trap notification"
                );
                return;
            }

            if self
                .kernel
                .with_beam_task(pid, crate::Task::has_pending_fiber_slot_work)
                .unwrap_or(false)
            {
                // The running Task still owns the issued effect. Preserve its
                // run-lane receipt until that Task publishes the Fiber outcome.
                if !self.kernel.resident_has_pending_owner_exit(pid) {
                    let runnable = self
                        .kernel
                        .with_rescheduled_resident_mut(pid, |process| {
                            if !process.has_pending_fatal_exit()
                                && !process.has_suspend_hold()
                                && !process.has_suspension_timer_custody()
                                && matches!(
                                    process.status,
                                    ProcessStatus::Runnable
                                        | ProcessStatus::TrapWaiting
                                        | ProcessStatus::Waiting
                                )
                            {
                                process.status = ProcessStatus::Runnable;
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    if runnable {
                        self.kernel.ensure_beam_queued(pid, false);
                    }
                }
                return;
            }

            // Enqueue tracing still owns its exact mailbox entry. Complete the
            // original trace cohort before a receive can remove that entry or the
            // opaque body can resume. Refusal retains both owners for Service.
            match self.kernel.service_selected_receive_trace(
                pid,
                Some(&mut self.io.port_table),
                Some(&crate::selected_tracer_event::SelectedTracerEventContext::new(&self.env)),
                Some(self.id.0),
            ) {
                crate::process_kernel::SelectedReceiveTraceService::None
                | crate::process_kernel::SelectedReceiveTraceService::Completed => {}
                crate::process_kernel::SelectedReceiveTraceService::Pending => {
                    assert!(
                        self.kernel.publish_pending_trap(pid),
                        "a pending receive trace retains its original fiber notification"
                    );
                    self.nominate_selected_resident_service(pid, 0);
                    return;
                }
                crate::process_kernel::SelectedReceiveTraceService::Fatal(fatal) => {
                    self.kernel.finish_resident_staged_fatal(pid, fatal);
                    return;
                }
            }

            if self
                .kernel
                .with_resident(pid, |process| {
                    matches!(
                        process.fiber_park(),
                        Some(FiberPark::RecvAny { .. } | FiberPark::RecvRefs)
                    )
                })
                .unwrap_or(false)
                && !self
                    .kernel
                    .resident_has_pending_receive_removal_service(pid)
            {
                self.nominate_selected_receive_removal_service(pid, 0);
            }

            let receive_step = self
                .kernel
                .drive_selected_fiber_receive_for(pid, dreamvm_timer::now_ms());
            // Physical detach work is retained beside the receive status. It is
            // not added to the BEAM reduction count.
            let _detach_work_performed = receive_step.work_performed;
            let prepared_resume = match receive_step.result {
                crate::process_kernel::SelectedFiberReceiveDrive::Absent => None,
                crate::process_kernel::SelectedFiberReceiveDrive::Ready { resume } => {
                    let parked = self
                        .kernel
                        .with_resident_mut(pid, dreamvm_process::Process::take_fiber_park)
                        .flatten();
                    if !matches!(
                        parked,
                        Some(FiberPark::RecvAny { .. } | FiberPark::RecvRefs)
                    ) {
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resume)))
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if self.take_pending_trap_for_terminal(pid) {
                            self.finish_consumed_trap_terminal(pid, ResumeContextTerminal::Failed);
                        }
                        return;
                    }
                    Some(resume.into_inner())
                }
                crate::process_kernel::SelectedFiberReceiveDrive::Parked => return,
                crate::process_kernel::SelectedFiberReceiveDrive::Retry { attempt } => {
                    self.nominate_selected_receive_removal_service(pid, attempt);
                    return;
                }
                crate::process_kernel::SelectedFiberReceiveDrive::Installed => {
                    if !consumed_installed_receive && slot_steps < MAX_FIBER_SLOT_REDUCTIONS {
                        consumed_installed_receive = true;
                        continue;
                    }
                    self.kernel.publish_pending_trap(pid);
                    return;
                }
                crate::process_kernel::SelectedFiberReceiveDrive::Fatal { incident } => {
                    if let Some(incident) = incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if self.take_pending_trap_for_terminal(pid) {
                        self.finish_consumed_trap_terminal(pid, ResumeContextTerminal::Failed);
                    }
                    return;
                }
            };

            let resume = match prepared_resume {
                Some(resume) => resume,
                None => match self.resolve_fiber_wake(pid) {
                    Some(resume) => resume,
                    None => return,
                },
            };
            // A completed receive alone does not open another receive slice.
            // Keep its park boundary until the body yields separate work,
            // such as a decoder slice, before consuming another queued value.
            consumed_installed_receive = matches!(&resume, Resume::Message(_));

            let reply_scope = self.kernel.reply_scope();
            let polled = self.kernel.with_resident_mut(pid, |proc| {
                // Same #47 arena discipline as the I/O trap path: a body that
                // builds its result term during THIS poll cons-allocates into the
                // resuming process's young region, not off-slot.

                let fut = proc.pending_trap.as_mut()?;
                // The poller installs the ambient per-poll channel (the sibling of
                // the #47 arena mechanism): the resume payload travels IN, the
                // fiber's next park DESIRE travels OUT. The future never touches
                // the `Process`.
                dreamvm_fiber::channel::install_scoped_with_pid(resume, reply_scope, pid.clone());
                let noop_waker = futures_util::task::noop_waker_ref();
                let mut noop_cx = std::task::Context::from_waker(noop_waker);
                let poll_result = fut.as_mut().poll(&mut noop_cx);
                // Tear the channel down in a matched pair with `install`.
                // `FiberFuture::poll` catches body panics (returning `Ready(Err)`),
                // so the poll always returns normally and this always runs.
                let desire = dreamvm_fiber::channel::take_down();
                Some((poll_result, desire))
            });
            let Some(Some((poll_result, desire))) = polled else {
                return;
            };

            match poll_result {
                std::task::Poll::Pending => {
                    if let Some(desire) = desire {
                        let startup_terminal = matches!(&desire, Desire::StartupTerminal);
                        let may_continue_in_slot = matches!(
                            &desire,
                            Desire::DecodeYield
                                | Desire::MailboxAny { .. }
                                | Desire::MailboxRefs { .. }
                                | Desire::SelfPid
                                | Desire::ArmPgMask
                                | Desire::MonitorNodes
                                | Desire::TrapSignal { .. }
                                | Desire::AccessTimer { .. }
                                | Desire::Apply { .. }
                                | Desire::Eval { .. }
                                | Desire::Send { .. }
                                | Desire::ArmTimer { .. }
                        );
                        let publish_trap = self.apply_fiber_desire(pid, desire);
                        if !startup_terminal && publish_trap {
                            slot_steps += 1;
                            self.kernel.with_resident_mut(pid, |process| {
                                process.reductions = process.reductions.saturating_add(1);
                            });
                            if may_continue_in_slot && slot_steps < MAX_FIBER_SLOT_REDUCTIONS {
                                continue;
                            }
                            self.kernel
                                .with_resident_ops(|residents| residents.publish_pending_trap(pid));
                        }
                        return;
                    } else {
                        // Production fibers suspend only through `Fiber` verbs,
                        // which record their park desire before yielding. The
                        // doc-hidden raw test coroutine can violate that protocol;
                        // contain the malformed body as a native-process fault
                        // instead of unwinding the scheduler thread.

                        if self.take_pending_trap_for_terminal(pid) {
                            let _ = self.resolve_ready_trap_completion(
                                pid,
                                dreamvm_fiber::selected_protocol_fault_completion(),
                            );
                        }
                        return;
                    }
                }
                std::task::Poll::Ready(outcome) => {
                    // The body returned (a result term, or a caught panic -> the
                    // {rust_panic, Msg} exit): `resolve_ready_trap` injects
                    // `X[0]`/the exception, the ip is the synthetic `Return`, and
                    // the process exits through the existing normal/abnormal paths.

                    if self.take_pending_trap_for_terminal(pid) {
                        let _ = self.resolve_ready_trap_completion(pid, outcome);
                    }
                    return;
                }
            }
        }
    }

    /// Resolve whether a parked fiber's wake condition is satisfied: `Some`
    /// with the [`Resume`] payload to hand the coroutine, or `None` to keep it
    /// parked (its mailbox or timer event republishes it later). On the FIRST
    /// poll (no `fiber_park` yet) returns `Resume::Start`. `None` also covers a
    /// vanished process.
    fn resolve_fiber_wake(&mut self, pid: &DreamPid) -> Option<Resume> {
        if !self.kernel.resident_is_alive(pid) {
            return None;
        }
        let park = match self
            .kernel
            .with_resident_mut(pid, dreamvm_process::Process::take_fiber_park)?
        {
            None => return Some(Resume::Start),
            Some(park) => park,
        };
        let now = dreamvm_timer::now_ms();
        match park {
            FiberPark::RequestUnavailable { multiple } => Some(if multiple {
                Resume::ProcessRequestsUnavailable
            } else {
                Resume::ProcessRequest(Err(
                    dreamvm_messaging::ProcessCallError::EncodingUnavailable,
                ))
            }),
            FiberPark::RequestPending => {
                let retry = match self.kernel.drive_fiber_requests(pid) {
                    crate::process_kernel::FiberRequestDrive::Ready {
                        resume,
                        ..
                    } => return Some(resume),
                    crate::process_kernel::FiberRequestDrive::Retry { .. } => true,
                    crate::process_kernel::FiberRequestDrive::Waiting { .. } => false,
                };
                self.kernel.with_resident_mut(pid, |process| {
                    process.set_fiber_park(FiberPark::RequestPending);
                    process.trap_wants_mailbox = true;
                });
                if retry {
                    assert!(
                        self.kernel.publish_pending_trap(pid),
                        "request retries retain the original Fiber trap"
                    );
                }
                None
            }
            FiberPark::DistSendPending { receipt } => {
                self.kernel.with_resident_mut(pid, |process| {
                    process.set_fiber_park(FiberPark::DistSendPending { receipt });
                })?;
                None
            }
            FiberPark::StartupWaiting => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::StartupWaiting);
                })?;
                None
            }
            FiberPark::StartupReleased => Some(Resume::StartupReleased),
            FiberPark::Sleep { deadline_ms } => {
                let fired = self.kernel.with_resident_mut(pid, |proc| {
                    if now >= deadline_ms {
                        return true;
                    }
                    proc.set_fiber_park(FiberPark::Sleep { deadline_ms });
                    false
                })?;
                fired.then_some(Resume::TimerFired)
            }
            FiberPark::RecvAny { deadline_ms } => {
                self.kernel.with_resident_mut(pid, |process| {
                    process.set_fiber_park(FiberPark::RecvAny { deadline_ms });
                })?;
                None
            }
            FiberPark::RecvRefs => {
                self.kernel.with_resident_mut(pid, |process| {
                    process.set_fiber_park(FiberPark::RecvRefs);
                })?;
                None
            }
            FiberPark::ResolverPending => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::ResolverPending);
                })?;
                None
            }
            FiberPark::EvalPending {
                runner,
                deadline_ms,
            } if now >= deadline_ms => {
                self.kernel.clear_fiber_wake(pid);
                if let Some(runner) = runner {
                    if let Some(key) = self.apply_result_route_key(&runner) {
                        self.io.apply_result_routes.remove(&key);
                    }
                    self.terminate_process_immediately(&runner, ExitReason::Kill);
                }
                Some(Resume::EvalTimedOut)
            }
            FiberPark::EvalPending {
                runner,
                deadline_ms,
            } => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::EvalPending {
                        runner,
                        deadline_ms,
                    });
                })?;
                None
            }
            FiberPark::Deliver(deliver) => Some(match deliver {
                // A non-await effect resolved scheduler-side while the fiber
                // parked one slot: resume with its outcome.
                FiberDeliver::EffectDone => Resume::EffectDone,
                FiberDeliver::EffectUnroutable => Resume::EffectUnroutable,
                FiberDeliver::EffectNoProcess => Resume::EffectNoProcess,
                FiberDeliver::EffectRemoteUnsupported => Resume::EffectRemoteUnsupported,
                FiberDeliver::Demonitored(active) => Resume::Demonitored(active),
                FiberDeliver::TimerArmed(timer_ref) => Resume::TimerArmed(timer_ref),
                FiberDeliver::TimerAccess(remaining) => Resume::TimerAccess(remaining),
                FiberDeliver::NodeSnapshot(nodes) => Resume::NodeSnapshot(nodes),

                FiberDeliver::ApplyResult(result) => Resume::ApplyResult(result),
                FiberDeliver::EvalReturn(term) => Resume::EvalReturn(term),
                FiberDeliver::EvalRaised {
                    class,
                    reason,
                    stacktrace,
                } => Resume::EvalRaised {
                    class,

                    reason,

                    stacktrace,
                },
                FiberDeliver::EvalTimedOut => Resume::EvalTimedOut,
                FiberDeliver::EvalUnavailable => Resume::EvalUnavailable,
                FiberDeliver::SelfPid(pid) => Resume::SelfPid(pid),
            }),
        }
    }

    /// Apply the park [`Desire`] a fiber body just yielded to `Process` state:
    /// record the matching [`FiberPark`], and for `MailboxRefs` install the
    /// `mailbox_await` state (arming its deadline timer) it resolves through.
    fn apply_fiber_desire(&mut self, pid: &DreamPid, desire: Desire) -> bool {
        let now = dreamvm_timer::now_ms();
        let Some(dream_pid) = self.kernel.resident_pid(pid) else {
            return true;
        };
        match desire {
            Desire::SystemLimit => {
                self.terminate_process_immediately(pid, ExitReason::SystemLimit);
                return false;
            }

            Desire::StartupTerminal => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::StartupWaiting);
                });
            }

            Desire::DecodeYield => {
                // The bounded decoder and its sole OwnedTerm remain on the
                // suspended coroutine stack. Arm only the source-free
                // acknowledgement and let the ordinary trap publication below
                // schedule one later poll.
                self.kernel.with_resident_mut(pid, |process| {
                    process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                });
            }
            Desire::SleepMs(ms) => {
                let deadline_ms = now.saturating_add(ms);
                let _ = self.kernel.arm_fiber_wake(pid, deadline_ms);
                self.schedule_timer_wake(ms);
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::Sleep { deadline_ms });
                });
            }
            Desire::MailboxAny { deadline_ms } => {
                let deadline = super::absolute_deadline(now, deadline_ms);
                if let Some(deadline) = deadline {
                    let _ = self.kernel.arm_fiber_wake(pid, deadline);
                }
                if let Some(ms) = deadline_ms {
                    self.schedule_timer_wake(ms);
                }
                if !self
                    .kernel
                    .install_selected_fiber_receive_any_wait(pid, deadline)
                {
                    self.kernel.clear_fiber_wake(pid);
                    return false;
                }
                self.nominate_selected_receive_removal_service(pid, 0);
            }
            Desire::MailboxRefs { refs, deadline_ms } => {
                let deadline = super::absolute_deadline(now, deadline_ms);
                if let Some(deadline) = deadline {
                    let _ = self.kernel.arm_fiber_wake(pid, deadline);
                }
                if let Some(ms) = deadline_ms {
                    self.schedule_timer_wake(ms);
                }
                if !self
                    .kernel
                    .install_selected_fiber_receive_wait(pid, refs, deadline)
                {
                    self.kernel.clear_fiber_wake(pid);
                    return false;
                }
                self.nominate_selected_receive_removal_service(pid, 0);
            }
            Desire::SelfPid => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::SelfPid(dream_pid)));
                });
            }
            Desire::ArmPgMask => {
                // Arm the PG kernel-mask bit so this fiber's later
                // `{Ref, join|leave, Group, Pids}` sends classify as PgJoin/PgLeave
                // used by `monitor_nodes` and `trap_signal`.
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.flags.arm_kernel(dreamvm_process::KernelMask::PG);
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                });
            }
            Desire::MonitorNodes => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.flags
                        .monitor_nodes_subscribe(dreamvm_process::MonitorNodesOpts::NATIVE_FULL);
                    proc.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                });
                let nodes = dreamvm_bif_erlang::lifecycle::connected_node_names()
                    .iter()
                    .filter_map(|name| erly_symbols::NodeName::parse(name).ok())
                    .collect();
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::NodeSnapshot(nodes)));
                });
            }
            Desire::TrapSignal { signal } => {
                if self
                    .kernel
                    .with_resident_mut(pid, |proc| {
                        proc.flags.arm_kernel(dreamvm_process::KernelMask::SIGNALS);
                    })
                    .is_some()
                {
                    self.kernel
                        .state_mut()
                        .subscribe_signal(dream_pid, signal.atom_name());
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                    });
                }
            }
            Desire::Apply {
                target,
                arguments,
                caught,
            } => {
                return self.apply_selected_fiber_as_process(pid, target, arguments, caught);
            }

            Desire::Eval {
                module,
                function,
                args,
                deadline_ms,
            } => {
                let deadline_ms = now.saturating_add(deadline_ms);
                let pending = match crate::task::PendingResidentFiberEval::new(
                    module,
                    function,
                    deadline_ms,
                    args,
                ) {
                    Ok(pending) => pending,
                    Err(args) => {
                        drop(args);
                        self.kernel.with_resident_mut(pid, |process| {
                            process
                                .set_fiber_park(FiberPark::Deliver(FiberDeliver::EvalUnavailable));
                        });
                        return true;
                    }
                };
                let installed = self.kernel.with_beam_task_mut(pid, |task| {
                    assert!(
                        task.pending_resident_materialization.is_none(),
                        "one parked fiber retains at most one Eval transaction"
                    );
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::FiberEval(pending),
                    ));
                });
                if installed.is_none() {
                    self.kernel.with_resident_mut(pid, |process| {
                        process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EvalUnavailable));
                    });
                    return true;
                }
                let _ = self.kernel.arm_fiber_wake(pid, deadline_ms);
                self.schedule_timer_wake(deadline_ms.saturating_sub(now));
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.set_fiber_park(FiberPark::EvalPending {
                        runner: None,
                        deadline_ms,
                    });
                    process.status = ProcessStatus::Runnable;
                });
                return false;
            }
            Desire::Send { dest, msg } => {
                let pending = match dest {
                    dreamvm_messaging::Dest::Pid(target) => {
                        crate::task::PendingResidentSend::native(
                            dreamvm_messaging::runtime::ReplyTarget::Pid(target),
                            msg,
                        )
                    }
                    dreamvm_messaging::Dest::Alias(alias) => {
                        crate::task::PendingResidentSend::native(
                            dreamvm_messaging::runtime::ReplyTarget::Alias(alias),
                            msg,
                        )
                    }
                    dreamvm_messaging::Dest::Name(name) => {
                        let registered = AtomIndex::pack(name, 0, 0);
                        match self.kernel.services.whereis_name(&registered) {
                            Some(RegName::Pid(target)) => {
                                crate::task::PendingResidentSend::native_registered(
                                    registered.into(),
                                    target,
                                    msg,
                                )
                            }
                            _ => {
                                if let Err(incident) =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        drop(msg)
                                    }))
                                {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                self.kernel.with_resident_mut(pid, |proc| {
                                    proc.set_fiber_park(FiberPark::Deliver(
                                        FiberDeliver::EffectUnroutable,
                                    ));
                                });
                                return true;
                            }
                        }
                    }
                    dreamvm_messaging::Dest::NameOnNode(name, node)
                        if self.kernel.services.is_local_node(node.as_atom()) =>
                    {
                        let registered = AtomIndex::pack(name, 0, 0);
                        match self.kernel.services.whereis_name(&registered) {
                            Some(RegName::Pid(target)) => {
                                crate::task::PendingResidentSend::native_registered(
                                    registered.into(),
                                    target,
                                    msg,
                                )
                            }
                            _ => {
                                if let Err(incident) =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        drop(msg)
                                    }))
                                {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                self.kernel.with_resident_mut(pid, |proc| {
                                    proc.set_fiber_park(FiberPark::Deliver(
                                        FiberDeliver::EffectUnroutable,
                                    ));
                                });
                                return true;
                            }
                        }
                    }
                    dreamvm_messaging::Dest::NameOnNode(name, node)
                        if self.kernel.state().has_distribution_identity() =>
                    {
                        crate::task::PendingResidentSend::native_remote_registered(name, node, msg)
                    }
                    rejected => {
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop((rejected, msg))
                            }))
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        self.kernel.with_resident_mut(pid, |proc| {
                            proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectUnroutable));
                        });
                        return true;
                    }
                };
                let installed = self.kernel.with_beam_task_mut(pid, |task| {
                    assert!(
                        task.pending_resident_materialization.is_none(),
                        "one parked fiber retains at most one send transaction"
                    );
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::Send(pending),
                    ));
                });
                if installed.is_none() {
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectUnroutable));
                    });
                    return true;
                }
                self.kernel.with_rescheduled_resident_mut(pid, |proc| {
                    proc.status = dreamvm_process::ProcessStatus::Runnable;
                });
                self.kernel.ensure_beam_queued(pid, false);
                return false;
            }

            Desire::Link { target } => {
                let installed = self.kernel.with_beam_task_mut(pid, |task| {
                    assert!(
                        task.pending_resident_materialization.is_none(),
                        "one parked fiber retains at most one term transaction"
                    );
                    assert!(
                        task.pending_fiber_relationship.is_none(),
                        "one parked fiber retains at most one relationship transaction"
                    );
                    task.pending_fiber_relationship = Some(crate::task::ColdTaskBox::new_boxed(
                        crate::task::PendingResidentFiberRelationship::Link { target },
                    ));
                });
                if installed.is_none() {
                    return true;
                }
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Runnable;
                });
                return false;
            }
            Desire::Unlink { target } => {
                let installed = self.kernel.with_beam_task_mut(pid, |task| {
                    assert!(
                        task.pending_resident_materialization.is_none(),
                        "one parked fiber retains at most one term transaction"
                    );
                    assert!(
                        task.pending_fiber_relationship.is_none(),
                        "one parked fiber retains at most one relationship transaction"
                    );
                    task.pending_fiber_relationship = Some(crate::task::ColdTaskBox::new_boxed(
                        crate::task::PendingResidentFiberRelationship::Unlink {
                            target,
                            id: None,
                        },
                    ));
                });
                if installed.is_none() {
                    return true;
                }
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Runnable;
                });
                return false;
            }
            Desire::Exit { target, reason } => {
                let pending = crate::task::PendingResidentFiberExit::new(target, reason);
                let installed = self.kernel.with_beam_task_mut(pid, |task| {
                    assert!(
                        task.pending_resident_materialization.is_none(),
                        "one parked fiber retains at most one exit transaction"
                    );
                    task.pending_resident_materialization.set(Some(
                        crate::task::PendingResidentMaterialization::FiberExit(pending),
                    ));
                });
                if installed.is_none() {
                    return true;
                }
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Runnable;
                });
                return false;
            }
            Desire::Monitor { target, ref_ } => {
                let installed = self.kernel.with_beam_task_mut(pid, |task| {
                    assert!(
                        task.pending_resident_materialization.is_none(),
                        "one parked fiber retains at most one term transaction"
                    );
                    assert!(
                        task.pending_fiber_relationship.is_none(),
                        "one parked fiber retains at most one relationship transaction"
                    );
                    task.pending_fiber_relationship = Some(crate::task::ColdTaskBox::new_boxed(
                        crate::task::PendingResidentFiberRelationship::Monitor {
                            target,
                            reference: ref_,
                        },
                    ));
                });
                if installed.is_none() {
                    return true;
                }
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Runnable;
                });
                return false;
            }
            Desire::Demonitor { ref_ } => {
                let installed = self.kernel.with_beam_task_mut(pid, |task| {
                    assert!(
                        task.pending_resident_materialization.is_none(),
                        "one parked fiber retains at most one term transaction"
                    );
                    assert!(
                        task.pending_fiber_relationship.is_none(),
                        "one parked fiber retains at most one relationship transaction"
                    );
                    task.pending_fiber_relationship = Some(crate::task::ColdTaskBox::new_boxed(
                        crate::task::PendingResidentFiberRelationship::Demonitor {
                            reference: ref_,
                        },
                    ));
                });
                if installed.is_none() {
                    return true;
                }
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Runnable;
                });
                return false;
            }
            Desire::ArmTimer {
                dest,
                when,
                msg,
                wrapped,
            } => {
                return self.apply_selected_fiber_timer(pid, dest, when, msg, wrapped);
            }
            Desire::AccessTimer { ref_, cancel } => {
                let remaining = self.kernel.state_mut().access_native_timer(&ref_, cancel);
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::TimerAccess(remaining)));
                });
            }
            Desire::Request {
                server,
                req,
                deadline,
            } => {
                let mut destinations = Vec::new();
                if destinations.try_reserve_exact(1).is_err() {
                    self.kernel.with_resident_mut(pid, |process| {
                        process.set_fiber_park(FiberPark::RequestUnavailable { multiple: false })
                    });
                    return true;
                }
                destinations.push(server);
                let installed = self
                    .kernel
                    .start_fiber_requests(pid, destinations, req, deadline, false)
                    .is_ok();
                self.kernel.with_resident_mut(pid, |process| {
                    process.set_fiber_park(if installed {
                        FiberPark::RequestPending
                    } else {
                        FiberPark::RequestUnavailable { multiple: false }
                    });
                    process.trap_wants_mailbox = installed;
                });
                return true;
            }
            Desire::Requests {
                servers,
                req,
                deadline,
            } => {
                let mut destinations = Vec::new();
                if destinations.try_reserve_exact(servers.len()).is_err() {
                    self.kernel.with_resident_mut(pid, |process| {
                        process.set_fiber_park(FiberPark::RequestUnavailable { multiple: true })
                    });
                    return true;
                }
                destinations.extend(servers.into_iter().map(dreamvm_messaging::Dest::Pid));
                let installed = self
                    .kernel
                    .start_fiber_requests(pid, destinations, req, deadline, true)
                    .is_ok();
                self.kernel.with_resident_mut(pid, |process| {
                    process.set_fiber_park(if installed {
                        FiberPark::RequestPending
                    } else {
                        FiberPark::RequestUnavailable { multiple: true }
                    });
                    process.trap_wants_mailbox = installed;
                });
                return true;
            }
            Desire::ResolveName { module, name } => {
                let pending = crate::task::PendingResidentFiberResolver::new(module, name);
                let installed = self.kernel.with_beam_task_mut(pid, |task| {
                    assert!(
                        task.pending_resident_materialization
                            .replace(crate::task::PendingResidentMaterialization::FiberResolver(
                                pending,
                            ),)
                            .is_none(),
                        "one parked fiber retains at most one resolver transaction"
                    );
                });
                if installed.is_none() {
                    return true;
                }
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.set_fiber_park(FiberPark::ResolverPending);
                    process.status = ProcessStatus::Runnable;
                });
                return false;
            }
        }
        true
    }

    fn apply_selected_fiber_as_process(
        &mut self,
        pid: &DreamPid,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_messaging::ProcessApplyArguments,
        caught: bool,
    ) -> bool {
        let entered = match self.prepare_same_pid_apply_task(pid, target, arguments) {
            Ok((task, literal_area_admissions)) => {
                let entered = self.kernel.enter_fiber_apply(pid, task, caught);
                drop(literal_area_admissions);
                entered
            }
            Err(crate::process_kernel::ProcessApplyAdmissionFailure::Incident(incident)) => {
                if let Some(incident) = incident {
                    self.terminate_process_immediately_with_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                } else {
                    self.terminate_process_immediately(pid, ExitReason::SystemLimit);
                }
                return false;
            }
            Err(failure) => Err(failure.into_public_error()),
        };
        match entered {
            Ok(()) => return false,
            Err(error) => {
                self.kernel.with_resident_mut(pid, |process| {
                    process
                        .set_fiber_park(FiberPark::Deliver(FiberDeliver::ApplyResult(Err(error))))
                });
            }
        }
        true
    }

    /// Admit one selected timer arm without exposing a resident word or legacy
    /// term holder outside the active BEAM-fiber transaction.
    fn apply_selected_fiber_timer(
        &mut self,
        pid: &DreamPid,
        destination: dreamvm_messaging::Dest,
        when: TimerDeadline,
        message: dreamvm_nif::EncodeRecipe,
        wrapped: bool,
    ) -> bool {
        use crate::task::{PendingResidentFiberTimerArm, PendingResidentMaterialization};

        fn retire_rejected(
            destination: dreamvm_messaging::Dest,
            message: dreamvm_nif::EncodeRecipe,
        ) {
            fn retire_one<T>(source: T) {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            retire_one(message);
            retire_one(destination);
        }

        let destination = match destination {
            dreamvm_messaging::Dest::Pid(target)
                if target
                    .local_parts(self.kernel.state().identity_domain())
                    .is_some() =>
            {
                dreamvm_timer::SelectedTimerDestination::Pid(target)
            }
            dreamvm_messaging::Dest::Name(name) => {
                dreamvm_timer::SelectedTimerDestination::Name(name)
            }
            dreamvm_messaging::Dest::NameOnNode(name, node)
                if self.kernel.services.is_local_node(node.as_atom()) =>
            {
                dreamvm_timer::SelectedTimerDestination::Name(name)
            }
            rejected => {
                retire_rejected(rejected, message);
                self.kernel.with_resident_mut(pid, |process| {
                    process
                        .set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectRemoteUnsupported));
                });
                return true;
            }
        };
        let now = dreamvm_timer::now_ms();
        let (deadline, wake_in_ms) = match when {
            TimerDeadline::After(delay) => (now.saturating_add(delay), delay),
            TimerDeadline::At(deadline) => (deadline, deadline.saturating_sub(now)),
        };
        let timer_ref = self.kernel.state().reserve_selected_timer_ref();
        let kind = if wrapped {
            dreamvm_timer::DeliveryKind::Wrapped
        } else {
            dreamvm_timer::DeliveryKind::Bare
        };
        let pending =
            PendingResidentFiberTimerArm::new(destination, deadline, timer_ref, kind, message);
        let installed = self.kernel.with_beam_task_mut(pid, |task| {
            assert!(
                task.pending_resident_materialization.is_none(),
                "one parked fiber retains at most one timer arm transaction"
            );
            task.pending_resident_materialization
                .set(Some(PendingResidentMaterialization::FiberTimerArm(pending)));
        });
        if installed.is_none() {
            return false;
        }
        self.schedule_timer_wake(wake_in_ms);
        self.kernel.with_rescheduled_resident_mut(pid, |process| {
            process.status = ProcessStatus::Runnable;
        });
        // The Task owns the issued arm until it publishes TimerArmed. A
        // body-trap notification here would resume the suspended caller before
        // the retained timer payload and wheel entry have committed.
        false
    }

    /// justified that state, so rejection is an invariant failure.
    fn finish_consumed_trap_terminal(&mut self, pid: &DreamPid, terminal: ResumeContextTerminal) {
        if self.kernel.finish_parked_trap_resume(pid, terminal) {
            return;
        }
        assert!(
            !self.kernel.resident_is_alive(pid),
            "a live resident cannot retain TrapWaiting after its trap owner is consumed"
        );
    }

    /// Remove and retire the exact pending future before a typed terminal.
    fn take_pending_trap_for_terminal(&mut self, pid: &DreamPid) -> bool {
        let pending = self
            .kernel
            .with_resident_mut(pid, |process| process.pending_trap.take())
            .flatten();
        let Some(pending) = pending else {
            return false;
        };
        if retire_native_resume_owner(pending) {
            tracing::error!(
                target: "dreamvm_sched::trap_resume",
                "pending trap future retirement panicked"
            );
        }
        true
    }

    /// Consume one typed Ready completion through the exact parked resident.
    ///
    /// The pending future has already been removed. Arbitrary recipe code runs
    /// behind a one-shot ResumeContext and may return an error or unwind after
    /// committing. The context latch is the publication truth in every case;
    /// the scheduler inspects it after the guarded call and then settles the
    /// resident exactly once.
    fn resolve_ready_trap_completion(
        &mut self,
        pid: &DreamPid,
        completion: TrapCompletion,
    ) -> SelectedTrapCompletionSettlement {
        let module_activation_wake = self
            .kernel
            .with_beam_task(pid, |task| {
                task.interp.has_pending_module_activation_retry()
            })
            .unwrap_or(false);
        let TrapCompletion::Resume(recipe) = completion;
        let mut destination = ParkedTrapResumeDestination {
            kernel: &mut self.kernel,
            pid,
            port_table: &self.io.port_table,
        };
        let mut context = ResumeContext::new(&mut destination);
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recipe.resume(&mut context)));
        let extra_reductions = context.take_reductions();
        let terminal = context.into_terminal();
        let _ = destination;
        if extra_reductions != 0 {
            let scaled = extra_reductions
                .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
                .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
                .unwrap_or(0) as u64;
            self.env
                .vm_registries
                .runtime_metrics
                .add_reductions(scaled);
            self.kernel.with_resident_mut(pid, |process| {
                process.reductions = process.reductions.saturating_add(scaled);
            });
        }

        let mut retry = None;

        match outcome {
            Ok(Ok(disposition)) => {
                let consistent = match terminal {
                    ResumeContextTerminal::Returned => disposition.returned(),
                    ResumeContextTerminal::Continued => disposition.continued(),
                    ResumeContextTerminal::Raised => disposition.raised(),
                    ResumeContextTerminal::Unattempted => disposition.retrying(),
                    ResumeContextTerminal::Failed => false,
                };
                if !consistent {
                    tracing::error!(
                        target: "dreamvm_sched::trap_resume",
                        ?terminal,
                        "native resume returned a disposition inconsistent with its terminal latch"
                    );
                }
                if consistent && terminal == ResumeContextTerminal::Unattempted {
                    retry = disposition.into_retry();
                }
            }
            Ok(Err(failure)) => {
                tracing::warn!(
                    target: "dreamvm_sched::trap_resume",
                    kind = ?failure.kind(),
                    retirement_incident = failure.retirement_incident(),
                    ?terminal,
                    "native resume recipe reached a typed failure terminal"
                );
            }
            Err(panic_payload) => {
                // Contain both the recipe panic and a hostile panic-payload
                // destructor. The context latch still records whether a
                // destination commit happened before the unwind.
                let retirement_incident = retire_native_resume_owner(panic_payload);
                tracing::error!(
                    target: "dreamvm_sched::trap_resume",
                    ?terminal,
                    retirement_incident,
                    "native resume recipe panicked"
                );
            }
        }

        if let Some(recipe) = retry {
            let future: dreamvm_process::TrapFuture =
                Box::pin(async move { TrapCompletion::Resume(recipe) });
            match self.kernel.restore_pending_trap_retry(pid, future) {
                Ok(()) => return SelectedTrapCompletionSettlement::RetryParked,
                Err(future) => {
                    if retire_native_resume_owner(future) {
                        tracing::error!(
                            target: "dreamvm_sched::trap_resume",
                            "list_dir retry future retirement panicked"
                        );
                    }
                }
            }
        }

        if module_activation_wake_requires_cancel(module_activation_wake, terminal) {
            let _ = self.kernel.with_beam_task_mut(pid, |task| {
                task.interp.cancel_module_activation_retry();
            });
        }
        self.finish_consumed_trap_terminal(pid, terminal);
        SelectedTrapCompletionSettlement::Terminal
    }

    /// Interrupt a trap-parked process for a fatal or direct exit signal:
    /// poll its pending trap ONCE, then either deliver the completed op's real
    /// outcome or abandon the still-pending op with `{error, closed}`.
    ///
    /// A `TrapWaiting` process blocked inside an async-I/O BIF (`gen_tcp:accept`,
    /// `recv`, ...) has no Erlang-level receive boundary to absorb a signal, and
    /// its trap future may never resolve. When an exit signal lands in its queue
    /// (the supervisor-shutdown `exit(Pid, shutdown)` to a child) the only way it
    /// can ever be observed is to resume the process.
    ///
    /// Polling once distinguishes an operation that already completed from one
    /// that still needs to be abandoned. A completed operation delivers its
    /// real result or exception through the shared
    /// [`Self::resolve_ready_trap`] tail -- matching OTP, where a completed
    /// dirty NIF's result reaches a `trap_exit` survivor (`erl_nif.c`
    /// `erts_call_dirty_nif`: the result is scheduled unless the process is
    /// exiting) and a yielding BIF continuation resumes after the signal
    /// converts to a message (signals are handled at schedule-in,
    /// `erl_process.c` `erts_proc_sig_handle_incoming`). Only a STILL-PENDING
    /// op is abandoned: its future is dropped (dropping the tokio JoinHandle
    /// cancels the spawned I/O task -- the same cleanup the kill arm of
    /// `deliver_exit_signal` performs) and the BIF returns `{error, closed}`
    /// (the shape a real socket close yields), so user code on its
    /// `{error, _}` clause handles it without a special case.
    ///
    /// The abandon arm for a non-fatal DIRECT `exit/2` is a deliberate,
    /// caller-visible deviation from OTP: OTP either delivers the real result
    /// later (dirty NIFs, yielding BIFs) or never interrupts the blocking op at
    /// all (message-driven I/O like `prim_inet` accept, where a survivor's
    /// `{'EXIT',..}` sits unmatched in the mailbox while accept keeps blocking).
    /// DREAM chooses promptness: a supervisor `exit(Pid, shutdown)` must reach
    /// a process blocked in
    /// `gen_tcp:accept infinity`. Excluded from the differential suites.
    ///
    /// Either way the process re-enters its loop, hits its next `receive`, and
    /// drains the exit signal there -- where the up-to-date `trap_exit` flag
    /// decides terminate-vs-message (A.15). `Term::tuple`/`Term::atom` build
    /// heap-independent `Box`-RAII terms, so the abandon result is safe to hand
    /// to the resuming process without an arena copy.
    pub(crate) fn interrupt_trap_with_exit_signal(
        &mut self,
        pid: &DreamPid,
        service_progress: &mut bool,
    ) {
        if !self.kernel.resident_is_alive(pid) {
            return;
        }
        // OTP's `erts_code_purger` owns purge progress independently of the
        // process that made the request. DREAM retains both soft-scan waits and
        // hard-purge victim progress on the trapped caller, so a trappable exit
        // must not cancel either trap and strand the body-once continuation.
        // A fatal exit ordinarily takes the terminal path below. The one exact
        // exception is a hard scan that authorizes a retained
        // `code:load_binary/3` candidate: the code service already owns that
        // candidate independently, so the caller must keep its trap until the
        // scan decision and final publication result are both delivered. Leave
        // the signal queued in either barrier phase; the interpreter drains it
        // before any post-load BEAM instruction can run.
        let surviving_purge_in_flight = self
            .kernel
            .with_resident(pid, |process| {
                let Some(scan) = process
                    .rare_opt()
                    .and_then(|rare| rare.pending_purge_scan.as_ref())
                else {
                    return false;
                };
                !process.has_pending_fatal_exit()
                    || (scan.is_hard
                        && scan.purpose == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary)
            })
            .unwrap_or(false);
        let surviving_load_binary_final = self
            .kernel
            .with_beam_task(pid, |task| {
                task.interp.has_retained_load_binary_signal_barrier()
            })
            .unwrap_or(false);
        if surviving_purge_in_flight || surviving_load_binary_final {
            let fatal = self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_pending_fatal_exit)
                .unwrap_or(false);
            if surviving_load_binary_final
                && let Some((module, coordinator)) = self.retained_load_code_check_coordinator(pid)
            {
                // This control dependency belongs to the accepted code load,
                // not to a user SystemTask. Keep its original request installed
                // until the saved-frame scan can settle its prebuilt reply.
                // Fatal and relationship signals remain at their FIFO positions.
                let outcome = self.kernel.drain_retained_load_binary_control_staging(
                    pid,
                    &mut self.io.port_table,
                    &crate::selected_tracer_event::SelectedTracerEventContext::new(&self.env),
                    self.id.0,
                );
                match outcome {
                    crate::process_kernel::ResidentStagedDrainOutcome::Fatal(fatal) => {
                        self.kernel.finish_resident_staged_fatal(pid, fatal);
                        return;
                    }
                    crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                        retirement_incident: true,
                    } => {
                        tracing::error!(target: "dreamvm_sched::staged_delivery",
                            "retained load control prefix retired a contained owner panic");
                    }
                    _ => {}
                }
                if let Some(completion) = self.kernel.complete_retained_load_code_check(
                    pid,
                    &module,
                    &coordinator,
                    &self.env.code_server,
                ) {
                    self.charge_parked_system_reductions(pid, completion.reductions);
                    if let Some(incident) = completion.publication_incident {
                        // The existing exit selector preserves the independent
                        // code-load barrier while retaining terminal effects.
                        self.terminate_process_immediately_with_incident(
                            pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        return;
                    }
                }
            }
            if surviving_purge_in_flight && fatal {
                // The independent load candidate must settle before this
                // caller's fatal signal. Its exact CPC reply fences can
                // complete without folding that signal or unrelated FIFO
                // entries. Install the accepted prefix through the same
                // guarded arrival owner before selecting those replies.
                let outcome = self.kernel.drain_retained_load_binary_control_staging(
                    pid,
                    &mut self.io.port_table,
                    &crate::selected_tracer_event::SelectedTracerEventContext::new(&self.env),
                    self.id.0,
                );
                match outcome {
                    crate::process_kernel::ResidentStagedDrainOutcome::Fatal(fatal) => {
                        self.kernel.finish_resident_staged_fatal(pid, fatal);
                        return;
                    }
                    crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                        retirement_incident: true,
                    } => {
                        tracing::error!(target: "dreamvm_sched::staged_delivery",
                            "hard-load control prefix retired a contained owner panic");
                    }
                    _ => {}
                }
                let work = self
                    .kernel
                    .with_resident(pid, |process| {
                        let waits = process
                            .rare_opt()
                            .and_then(|rare| rare.pending_purge_scan.as_ref())
                            .map_or(0, |scan| scan.replies.len());
                        let entries = process
                            .inbox
                            .message_len()
                            .saturating_add(process.inbox.signal_len());
                        waits.saturating_mul(entries.saturating_add(1))
                    })
                    .unwrap_or(0);
                // Match work includes misses, not only completed fences. The
                // parked caller owns this conservative scalar extent charge.
                self.charge_parked_system_reductions(pid, u32::try_from(work).unwrap_or(u32::MAX));
                self.kernel.with_resident_mut(pid, |process| {
                    process.complete_retained_hard_load_liveness_replies();
                });
            } else if surviving_purge_in_flight {
                // A trapped exit cannot strand the FIFO reply completing this purge.
                // Fold the accepted prefix without resuming or cancelling its trap.
                self.service_parked_process_liveness(pid, service_progress);
            }
            self.kernel
                .with_resident_ops(|residents| residents.publish_pending_trap(pid));
            return;
        }

        // A fatal signal, such as a direct
        // `exit(Pid, kill)` (unconditional, untrappable) or an abnormal exit to
        // a non-trapping process, terminates the target with no further user
        // code. It must not take the poll-once-and-resume path below: resuming
        // hands the abandoned trap's `{error, closed}` back as the BIF's return
        // value, and the process then runs its continuation (the code after the
        // call) before finally dying at its next receive. OTP runs nothing.
        //
        // So: drop the trap and let the signal drain kill the process. The
        // poll-once resume below is for a TRAPPABLE DIRECT exit, where the
        // process legitimately survives to see an `{'EXIT', ..}` message and
        // the promptness deviation (substrate 1.5 / ADR 0030) applies. Trapped
        // linked exits never call this function; they stay queued behind I/O.
        //
        // Found by the E5 acceptance demo: a `kill` mid-dirty-BIF resumed the
        // victim, which then `send`-ed to a LiveView from beyond the grave.
        if self
            .kernel
            .with_resident(pid, |p| p.has_pending_fatal_exit())
            .unwrap_or(false)
        {
            // Drop the parked op: the process is dying and a result has no one
            // left to receive it. Do not resume it: that would re-enter the
            // interpreter after the trapping call and run the continuation.

            {
                let _ = self.take_pending_trap_for_terminal(pid);
            }
            // Apply the queued signals HERE, from the signals themselves, so no
            // bytecode can execute between the fatal one and the death. The
            // arrival-ordered PREFIX ahead of it is applied, not discarded:
            // OTP's `erts_proc_sig_handle_incoming` folds every signal it
            // reaches normally and only hands the REMAINDER to
            // `erts_proc_sig_handle_exit`. A queued `Monitor` or `Link` in that
            // prefix therefore becomes a real relationship whose observer sees
            // the dying process's own reason, and one behind the fatal signal
            // is answered `noproc` by
            // `ResidentOwner::clean_up_exit_relationship_signals`. Popping the
            // prefix here and inspecting only `Signal::Exit` destroyed both
            // halves: the observer was never answered at all, and a queued
            // `PortExit` -- fatal to a non-trapping owner per
            // `erl_proc_sig_queue.c::handle_exit_signal` -- was dropped
            // entirely, leaving the process alive with its parked op abandoned.
            //
            // This is the same fold `Self::service_suspended_process_signals`
            // runs for a suspended resident, so a signal means the same thing
            // whether its owner is parked under `suspend` or parked on I/O.
            match self.fold_parked_signals_with_progress(pid, service_progress) {
                ParkedFoldOutcome::Terminated => {
                    tracing::trace!(
                        target: "dreamvm_sched::trap_resume",
                        "fatal_exit_killed_trap_parked_process_without_resuming",
                    );
                    return;
                }
                // A bounded deferred-message slice ran and published its own
                // continuation turn. The fatal signal is still queued behind
                // the placeholder, so re-entering this path is what advances
                // it; resuming would run the continuation this arm exists to
                // prevent.
                ParkedFoldOutcome::Yielded | ParkedFoldOutcome::BudgetYield => return,
                ParkedFoldOutcome::Drained => {
                    let _ = self.resolve_ready_trap_completion(
                        pid,
                        TrapCompletion::Resume(Box::new(InterruptedTrapClosed)),
                    );
                    return;
                }
            }
            // Unreachable in practice (`has_pending_fatal_exit` just said one is
            // queued), but if the queue changed under us, fall through to the
            // ordinary resume path rather than stranding the process.
        }

        // A busy send has accepted no command or return value. A surviving
        // direct exit converts through the original signal fold while its
        // exact drain wait and authored send arguments remain parked.
        if self
            .kernel
            .with_resident(pid, |process| process.busy_port_wait.is_some())
            .unwrap_or(false)
        {
            match self.fold_parked_signals_with_progress(pid, service_progress) {
                ParkedFoldOutcome::Terminated
                | ParkedFoldOutcome::Yielded
                | ParkedFoldOutcome::BudgetYield => return,
                ParkedFoldOutcome::Drained => {
                    self.kernel.publish_pending_trap(pid);
                    return;
                }
            }
        }

        // Signal control may settle during final halt, but an interruption
        // must not poll or complete the original ordinary continuation.
        if matches!(
            self.env.halt_cell.get(),
            Some((_, crate::environment::HaltKind::Immediate))
        ) {
            assert!(
                self.kernel.publish_pending_trap(pid),
                "a halted interrupted trap preserves its original notification"
            );
            return;
        }

        // An activation reservation is an internal replay barrier, not an I/O
        // operation whose cancellation is observable as `{error, closed}`.
        // A trappable direct exit leaves that signal queued and republishes
        // the exact wait. Closing the server or completing the activation
        // claim wakes the same receiver; the process then restores X0 and
        // replays before it can observe the queued exit.
        let module_activation_wait = self
            .kernel
            .with_beam_task(pid, |task| {
                task.interp.has_pending_module_activation_retry()
            })
            .unwrap_or(false);
        if module_activation_wait {
            self.kernel.publish_pending_trap(pid);
            return;
        }

        // A fiber has no interpreter loop to turn a trapped exit signal into an
        // `{'EXIT', ...}` mailbox message. Fold its native signals first, then
        // resume through the ordinary fiber poller so the per-poll channel is
        // installed and the waiting receive gets the lifecycle delivery.
        if self
            .kernel
            .with_resident(pid, |process| process.flags.is_fiber)
            .unwrap_or(false)
        {
            self.drain_native_process_signals(pid);
            if self
                .kernel
                .with_beam_task(pid, crate::Task::has_pending_fiber_slot_work)
                .unwrap_or(false)
            {
                // Signal service cannot displace the Task's pending effect
                // from its runnable lane before that effect has an outcome.
                if !self.kernel.resident_has_pending_owner_exit(pid) {
                    let runnable = self.kernel.with_rescheduled_resident_mut(pid, |process| {
                        if !process.has_pending_fatal_exit()
                            && !process.has_suspend_hold()
                            && !process.has_suspension_timer_custody()
                            && matches!(process.status, ProcessStatus::Runnable | ProcessStatus::TrapWaiting | ProcessStatus::Waiting)
                        {
                            process.status = ProcessStatus::Runnable;
                            true
                        } else {
                            false
                        }
                    }).unwrap_or(false);
                    if runnable {
                        self.kernel.ensure_beam_queued(pid, false);
                    }
                }
                return;
            }
            // Link EXIT delivery can pre-flip a mailbox-waiting fiber to
            // `Runnable` and install lane membership. The body is still a
            // parked trap: settle that transition before polling. The same
            // exit walk may already have queued both EXIT and DOWN under one
            // nomination; a Pending poll republishes the trap so the next
            // slot can consume the second arrival in order.
            self.kernel.with_rescheduled_resident_mut(pid, |process| {
                process.status = ProcessStatus::TrapWaiting;
            });
            if self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_deferred_message_builders)
                .unwrap_or(false)
            {
                // The bounded signal fold published the builder continuation.
                // Polling now would let the fiber inspect past its
                // arrival-positioned placeholder.
                return;
            }
            self.poll_fiber_trap(pid);
            return;
        }

        // A mailbox-awaiting process (`TrapWaiting` plus `mailbox_await`,
        // no `pending_trap`) interrupted by an exit signal. Poll-once analog of
        // the trap path: scan the inbox once. A queued match delivers
        // `{ok, Msg}` (and a concurrently-fired deadline delivers `timeout`);
        // an unresolved await is abandoned with `X[0] = interrupted` (the
        // internal cancellation shape). Either way the process
        // resumes, hits its next receive, and drains the exit signal there.
        // A resolvable await delivers its real
        // result; only an unresolved one is abandoned for signal promptness.

        // Poll once under the same arena discipline as
        // `resume_completed_traps` (#47): a completed future's outer body
        // builds its result term during this poll, so it must allocate
        // into the resuming process's young region, not off-slot.
        let trap_waker = &self.io.trap_completion_waker;
        let Some(polled) = self.kernel.with_resident_mut(pid, |proc| {
            if let Some(fut) = proc.pending_trap.as_mut() {
                let mut context = std::task::Context::from_waker(trap_waker);
                fut.as_mut().poll(&mut context)
            } else {
                // No trap installed (a `TrapWaiting` park owned by the
                // apply_fun seam): nothing to poll; take the abandon arm
                // below, which resumes the process through the normal
                // abandon path.
                std::task::Poll::Pending
            }
        }) else {
            return;
        };

        let poll_result = polled;

        if let std::task::Poll::Ready(outcome) = poll_result {
            tracing::trace!(
                target: "dreamvm_sched::trap_resume",
                "trap_exit_interrupt_delivers_completed_result",
            );

            {
                if self.take_pending_trap_for_terminal(pid) {
                    let _ = self.resolve_ready_trap_completion(pid, outcome);
                }
            }
            return;
        }

        // Still pending: abandon the op and resume with `{error, closed}`.

        {
            if self.take_pending_trap_for_terminal(pid) {
                let _ = self.resolve_ready_trap_completion(
                    pid,
                    TrapCompletion::Resume(Box::new(InterruptedTrapClosed)),
                );
            }
        }
        tracing::trace!(
            target: "dreamvm_sched::trap_resume",
            "trap_interrupted_by_exit_signal",
        );
    }

    /// Drain selected move-only spawn intents through their stopped child heap.
    pub(super) fn drain_spawn_intents(&mut self) {
        use crate::process_kernel::{SelectedPendingBeamActivation, SelectedPendingBeamExit};
        use crate::resident_store::PendingBeamIntentHeader;

        while let Some((pid, header)) = self.kernel.pending_beam_intent_front() {
            let PendingBeamIntentHeader::Mfa {
                module: intent_module,
                function: intent_function,
                arity,
            } = &header
            else {
                let plan = match selected_spawn_terminal_plan(&header) {
                    Ok(plan) => plan,
                    Err(()) => return,
                };
                match self
                    .kernel
                    .build_selected_pending_beam_exit(&pid, &header, plan)
                {
                    SelectedPendingBeamExit::Ready {
                        reason,
                        literal_area_admissions,
                        retirement_incident,
                    } => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::spawn",
                                "selected spawn terminal import contained an owner panic"
                            );
                        }
                        self.terminate_process_immediately(&pid, reason);
                        drop(literal_area_admissions);
                    }
                    SelectedPendingBeamExit::Fatal => {
                        self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                    }
                    SelectedPendingBeamExit::Retry | SelectedPendingBeamExit::Stale => return,
                }
                continue;
            };
            let arity_u32 = match u32::try_from(*arity) {
                Ok(arity) => arity,
                Err(_) => {
                    self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                    continue;
                }
            };
            let native_entry =
                self.env
                    .native_entry(intent_module.atom(), intent_function.atom(), arity_u32);
            let intent_key = pid
                .local_parts(self.kernel.state().identity_domain())
                .expect("a pending spawn belongs to this VM");
            let awaiting_autoload = self.io.spawn_module_load_intents.contains_key(&intent_key);
            let needs_autoload = native_entry.is_none()
                && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
                && (awaiting_autoload || !self.env.modules.contains(intent_module));
            let mut autoload_failed = false;
            if needs_autoload {
                match self.poll_spawn_intent_autoload(&pid, intent_module) {
                    super::module_load::SpawnIntentAutoload::Parked => {
                        if !self.kernel.defer_pending_beam_intent_front(&pid) {
                            return;
                        }
                        continue;
                    }
                    super::module_load::SpawnIntentAutoload::Ready => {}
                    super::module_load::SpawnIntentAutoload::Failed => {
                        autoload_failed = true;
                    }
                }
            }
            let resolved = if autoload_failed {
                None
            } else if let Some((module, entry_ip)) = native_entry {
                Some((module, entry_ip))
            } else {
                self.acquire_current_dispatch_module(intent_module)
                    .and_then(|module| {
                        let entry_ip = module
                            .module()
                            .functions
                            .iter()
                            .find(|entry| {
                                module.module().atom(entry.name).is_some_and(|name| {
                                    name == intent_function.atom() && entry.arity == arity_u32
                                })
                            })
                            .and_then(|entry| {
                                module.module().label_offsets.get(&entry.entry).copied()
                            })?;
                        Some((module, entry_ip))
                    })
            };
            let Some((module, entry_ip)) = resolved else {
                let plan = match selected_spawn_terminal_plan(&header) {
                    Ok(plan) => plan,
                    Err(()) => return,
                };
                match self
                    .kernel
                    .build_selected_pending_beam_exit(&pid, &header, plan)
                {
                    SelectedPendingBeamExit::Ready {
                        reason,
                        literal_area_admissions,
                        retirement_incident,
                    } => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::spawn",
                                "selected undef import contained an owner panic"
                            );
                        }
                        self.terminate_process_immediately(&pid, reason);
                        drop(literal_area_admissions);
                    }
                    SelectedPendingBeamExit::Fatal => {
                        self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                    }
                    SelectedPendingBeamExit::Retry | SelectedPendingBeamExit::Stale => return,
                }
                continue;
            };
            // Retain the exact published generation through the child's private
            // birth, as direct scheduler spawn already does. A changed current
            // module leaves the previously resolved activated owner intact.
            let callable = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .admit_current_module(module.module().module_name())
                .filter(|lease| std::ptr::eq(lease.module(), module.as_ref()));

            let static_placement = self
                .kernel
                .state()
                .cross_sched_home()
                .filter(|home| self.kernel.state().resolve_home(&pid) != Some(*home));
            let pid_directory = self.kernel.state().pid_directory_handle();
            let Some(generation) = pid_directory.directory_generation(&pid) else {
                return;
            };
            let directory_activation =
                match self.kernel.residents.with_resident_mut(&pid, |process| {
                    pid_directory.prepare_pending_spawn_activation(
                        process
                            .generation_claim_mut()
                            .expect("a pending resident owns its generation"),
                        &pid,
                        generation,
                    )
                }) {
                    Ok(Some(Ok(activation))) => activation,
                    _ => return,
                };
            let mut placement_failed = false;
            let placement = if let Some(home) = static_placement {
                #[cfg(test)]
                if pending_placement_capacity_failure_is_forced() {
                    return;
                }
                let outcome = self.env.migration_override.prepare_fresh_set(&pid, home);
                match outcome {
                    Ok(placement) => Some(placement),
                    Err(
                        dreamvm_resources::cross_sched::MigrationOverrideReservationError::Capacity,
                    ) => return,
                    Err(
                        dreamvm_resources::cross_sched::MigrationOverrideReservationError::ForeignPid
                        | dreamvm_resources::cross_sched::MigrationOverrideReservationError::AlreadyPresent,
                    ) => {
                        placement_failed = true;
                        None
                    }
                }
            } else {
                None
            };
            if placement_failed {
                drop(placement);
                drop(directory_activation);
                self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                continue;
            }
            match self.kernel.activate_selected_pending_beam(
                &pid,
                intent_module,
                intent_function,
                *arity,
                module,
                callable,
                entry_ip,
                directory_activation,
                |directory_activation, _status| {
                    #[cfg(test)]
                    pending_spawn_activation_failpoint(
                        PendingSpawnActivationFailpoint::AfterPrivateSeat,
                        &pid,
                        _status.clone(),
                    );
                    if let Some(placement) = placement {
                        placement.publish();
                    }
                    directory_activation.publish();
                    #[cfg(test)]
                    pending_spawn_activation_failpoint(
                        PendingSpawnActivationFailpoint::AfterDirectoryActivation,
                        &pid,
                        _status.clone(),
                    );
                },
            ) {
                SelectedPendingBeamActivation::Activated {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::spawn",
                            "selected spawn argument import contained an owner panic"
                        );
                    }
                }
                SelectedPendingBeamActivation::Fatal => {
                    self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                }
                SelectedPendingBeamActivation::Retry | SelectedPendingBeamActivation::Stale => {
                    return;
                }
            }
        }
        self.drain_resident_signal_wakeups();
    }
}

#[cfg(test)]
mod immediate_service_wake_tests {
    use std::sync::Arc;

    use super::*;

    fn scheduler() -> Scheduler {
        Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock")
    }

    #[test]
    fn split_service_settles_an_already_converted_signal_receipt_once() {
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let mut scheduler = scheduler();
                let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                    "selected_send_destinations",
                ))
                .unwrap();
                let module = dreamvm_ir::lower(
                    &beam,
                    scheduler.arc_environment().bifs.bif_table.as_ref(),
                )
                .unwrap();
                let module = scheduler.activate_portable_module(Arc::new(module)).unwrap();
                let target = scheduler.spawn_activated_module(
                    module,
                    crate::EntryPoint {
                        function: scheduler.atom_table().intern("receive_one").unwrap(),
                        args: Vec::new(),
                    },
                    SpawnOpts::default(),
                );
                let waiting = (0..32).any(|_| {
                    matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &target)
                });
                assert!(waiting, "the receiver parks before its retained receipt is installed");
                let before = scheduler.kernel.with_resident_mut(&target, |process| {
                    // The real postpublication-panic regression establishes
                    // this state: the alias is already converted, its Action
                    // remains, and no later signal supplies another fold.
                    process.try_prepare_signal_count_units().unwrap();
                    process.add_signal_count_units(2);
                    process.reductions
                }).unwrap();
                let metrics = Arc::clone(&scheduler.env.vm_registries.runtime_metrics);
                let total = metrics.reductions_total();
                for expected in [1, 1] {
                    assert!(scheduler.finish_beam_signal_wakeup(
                        &target, true, true, ProcessStatus::Waiting, &mut false,
                    ));
                    assert_eq!(metrics.reductions_total(), total + expected);
                    assert_eq!(scheduler.kernel.with_resident(&target, |p| p.reductions), Some(before + expected));
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn due_monitor_message_suffix_runs_before_driver_idle() {
        let outcome = std::thread::Builder::new()
            .name("due-monitor-message-suffix".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(due_monitor_message_suffix_runs_before_driver_idle_on_stack)
            .expect("spawn canonical interpreter stack")
            .join();
        if let Err(incident) = outcome {
            std::panic::resume_unwind(incident);
        }
    }

    fn due_monitor_message_suffix_runs_before_driver_idle_on_stack() {
        use crate::RunResult;
        use dreamvm_term::OwnedTerm;
        use erly_symbols::Atom;

        let mut scheduler = scheduler();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .unwrap();
        let module =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        let target = scheduler.spawn_activated_module(
            module,
            crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_one").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut waiting = false;
        for _ in 0..32 {
            if matches!(scheduler.run_one(), RunResult::Waiting(ref pid) if pid == &target) {
                waiting = true;
                break;
            }
        }
        assert!(waiting, "the real receiver parks before publication");
        let observer = scheduler.kernel.spawn_resident(SpawnOpts::default());
        let reference = scheduler.kernel.state.mint_ref();
        let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
            OwnedTerm::portable_atom(Atom::known("monitor_message_suffix")),
        )
        .into_local_message(
            false,
            dreamvm_resources::SelectedMessageFrom::Process(observer.clone()),
        );
        scheduler.kernel.with_resident_owner(|owner| {
            let mut delivery = owner
                .state
                .prepare_resident_delivery_route(&target)
                .unwrap()
                .unwrap()
                .prepare_user_message(message)
                .unwrap();
            delivery
                .prepend_process_monitor(reference.clone(), observer.clone(), None)
                .unwrap();
            assert!(matches!(
                dreamvm_process::commit_prepared_resident_delivery_recover(owner, delivery),
                Ok(Ok(true))
            ));
        });
        // Intake installs MONITOR first; its Service fold retains the accepted
        // message suffix. Neither step dispatches the receive continuation.
        scheduler.drain_resident_signal_wakeups();
        scheduler.drain_pending_resident_services();
        assert!(scheduler.kernel.resident_has_staged_ingress(&target));
        assert!(
            scheduler
                .kernel
                .residents
                .pending_service_earliest_deadline()
                .is_some_and(|deadline| deadline <= dreamvm_timer::now_ms())
        );
        assert!(
            scheduler.finish_empty_run_queue(true).is_none(),
            "an already due suffix is work, not an idle Action wait"
        );
        for _ in 0..32 {
            match scheduler.run_one() {
                RunResult::Exited(pid, _, value) if pid == target => {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(value).unwrap(),
                        erly_etf::Term::Atom(Atom::known("monitor_message_suffix"))
                    );
                    return;
                }
                RunResult::ResidentActionWait(pid) => {
                    panic!("a committed due suffix must progress before driver idle: {pid:?}");
                }
                RunResult::Exception(pid, error) if pid == target => {
                    panic!("the receiver raised: {error:?}");
                }
                _ => {}
            }
        }
        panic!("the bounded receiver completes without an idle driver wait");
    }

    #[test]
    fn hard_load_reply_fold_retains_service_for_its_captured_arrival_suffix() {
        let outcome = std::thread::Builder::new()
            .name("hard-load-control-prefix".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
        use dreamvm_process::ResidentOwner;
        let mut scheduler = scheduler();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .expect("parse committed receive fixture");
        let portable = dreamvm_ir::lower(
            &beam,
            scheduler.arc_environment().bifs.bif_table.as_ref(),
        )
        .expect("lower committed receive fixture");
        let module = scheduler
            .activate_portable_module(Arc::new(portable))
            .expect("activate exact receive fixture owner");
        let requester = scheduler.spawn_activated_module(
            module,
            crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_two").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut waiting = false;
        for _ in 0..32 {
            if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &requester) {
                waiting = true;
                break;
            }
        }
        assert!(waiting, "the real fixture parks before control service");
        let first_target = scheduler.test_admit_resident(SpawnOpts::default());
        let second_target = scheduler.test_admit_resident(SpawnOpts::default());
        let (first_ack, first_wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let (second_ack, second_wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let module = scheduler.atom_table().intern("selected_send_destinations").unwrap();
        scheduler.kernel.with_resident_mut(&requester, |process| {
            process.rare_mut().pending_purge_scan = Some(dreamvm_process::PendingPurgeScan {
                module,
                is_hard: true,
                purpose: dreamvm_process::PendingPurgePurpose::ResumeLoadBinary,
                had_old: true,
                replies: vec![
                    (first_target, first_wait.clone()),
                    (second_target, second_wait.clone()),
                ],
                completion: None,
            });
        });
        assert!(scheduler.kernel.restore_pending_trap_retry(
            &requester,
            Box::pin(std::future::pending()),
        ).is_ok());

        let publish_reply = |scheduler: &mut Scheduler, ack| {
            scheduler.kernel.with_resident_owner(|owner| {
                let route = owner.state().prepare_resident_delivery_route(&requester)
                    .unwrap().unwrap();
                let reply = route.prepare_process_liveness_reply(ack).unwrap();
                assert!(dreamvm_process::commit_prepared_resident_signal_delivery(owner, reply)
                    .unwrap());
            });
        };
        publish_reply(&mut scheduler, first_ack);
        let context = crate::selected_tracer_event::SelectedTracerEventContext::new(&scheduler.env);
        assert!(matches!(
            scheduler.kernel.drain_selected_resident_staging_with_tracer_context(
                &requester,
                Some(&mut scheduler.io.port_table),
                &context,
                scheduler.id.0,
            ),
            crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        // The first fence is resident, while its accepted successor remains
        // staged. Folding the first captures that same suffix as ControlSignals.
        publish_reply(&mut scheduler, second_ack);
        assert!(!scheduler.kernel.has_required_inbox_prefix(&requester));
        scheduler.drain_pending_resident_services();
        assert_eq!(first_wait.result(), Some(false));
        assert_eq!(second_wait.result(), None);
        assert!(scheduler.kernel.has_required_inbox_prefix(&requester));
        assert!(scheduler.kernel.resident_has_pending_service(&requester),
            "the captured suffix retains its original General Service");

        // Select the retained retry directly, without a wall-clock sleep.
        scheduler.kernel.nominate_pending_resident_service(&requester, 0, 0).unwrap();
        scheduler.drain_pending_resident_services();
        assert_eq!(second_wait.result(), Some(false));
        assert!(!scheduler.kernel.has_required_inbox_prefix(&requester));
        // Prefix completion can refresh the original immediate Service, making
        // this pass's earlier observation stale. Its existing due cleanup turn
        // must quiesce without another nomination or a saved Task resumption.
        if scheduler.kernel.resident_has_pending_service(&requester) {
            scheduler.drain_pending_resident_services();
        }
        assert!(!scheduler.kernel.resident_has_pending_service(&requester));
        assert_eq!(
            scheduler.kernel.with_resident(&requester, |process| process.status.clone()),
            Some(ProcessStatus::TrapWaiting),
            "control service never resumes the saved interpreter"
        );
            })
            .expect("spawn canonical interpreter stack")
            .join();
        if let Err(incident) = outcome {
            std::panic::resume_unwind(incident);
        }
    }

    #[test]
    fn fiber_pending_limits_follow_sibling_updates_and_local_limits() {
        fn body() -> dreamvm_fiber::FiberFuture {
            dreamvm_fiber::FiberFuture::from_body(
                dreamvm_fiber::FiberBuild {
                    label: "pending-limit".to_owned(),
                    stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                |fiber| {
                    let _ = fiber.recv::<u64>();
                    dreamvm_fiber::selected_normal_completion()
                },
            )
            .expect("allocate the Fiber body")
        }

        fn park(scheduler: &mut Scheduler, pid: &DreamPid) {
            for _ in 0..32 {
                if scheduler.kernel.with_resident(pid, |process| {
                    matches!(process.fiber_park(), Some(FiberPark::RecvAny { .. }))
                }) == Some(true)
                {
                    return;
                }
                let _ = scheduler.run_one();
            }
            panic!("the Fiber body must park at its receive");
        }

        let mut scheduler = scheduler();
        let sibling = scheduler.new_sibling(crate::SchedulerId(2));
        let sender = scheduler.kernel.spawn_resident(SpawnOpts::default());
        let sender = scheduler.kernel.resident_pid(&sender).unwrap();
        sibling.set_max_signal_queue_len(2).unwrap();
        let fiber = crate::fiber::spawn_fiber(&mut scheduler, body());
        park(&mut scheduler, &fiber);
        scheduler
            .kernel
            .with_resident_mut(&fiber, |process| {
                assert!(process.flags.is_fiber);
                process.push_signal(dreamvm_process::Signal::link(sender.clone()));
            })
            .expect("fiber remains resident");
        scheduler.enforce_fiber_pending_work_limits();
        assert!(scheduler.is_alive(&fiber));
        sibling.set_max_signal_queue_len(0).unwrap();
        scheduler.enforce_fiber_pending_work_limits();
        assert!(
            scheduler.is_alive(&fiber),
            "relaxed defaults keep the fiber alive"
        );
        sibling.set_max_signal_queue_len(1).unwrap();
        scheduler.enforce_fiber_pending_work_limits();
        assert!(
            !scheduler.is_alive(&fiber),
            "sibling tightening applies to fibers"
        );

        sibling.set_max_signal_queue_len(0).unwrap();
        let local = crate::fiber::spawn_fiber_with_opts(
            &mut scheduler,
            body(),
            SpawnOpts {
                pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                    .with_pending_signals(dreamvm_process::PendingWorkLimit::new(1).unwrap()),
                ..SpawnOpts::default()
            },
        );
        park(&mut scheduler, &local);
        scheduler
            .kernel
            .with_resident_mut(&local, |process| {
                process.push_signal(dreamvm_process::Signal::link(sender));
            })
            .expect("fiber remains resident");
        scheduler.enforce_fiber_pending_work_limits();
        assert!(
            !scheduler.is_alive(&local),
            "fiber-local limit remains in force"
        );
    }

    #[test]
    fn pending_direct_kill_vetoes_ready_fiber_receive_before_and_after_intake() {
        use std::sync::atomic::{AtomicBool, Ordering};

        for install_kill in [false, true] {
            let mut scheduler = scheduler();
            let resumed = Arc::new(AtomicBool::new(false));
            let body_resumed = Arc::clone(&resumed);
            let body = dreamvm_fiber::FiberFuture::from_body(
                dreamvm_fiber::FiberBuild {
                    label: "kill-before-ready-receive".to_owned(),
                    stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                move |fiber| {
                    let _ = fiber.recv::<u64>();
                    body_resumed.store(true, Ordering::SeqCst);
                    dreamvm_fiber::selected_normal_completion()
                },
            )
            .expect("allocate the actual Fiber body");
            let pid = crate::fiber::spawn_fiber(&mut scheduler, body);
            for _ in 0..32 {
                if scheduler.kernel.with_resident(&pid, |process| {
                    matches!(process.fiber_park(), Some(FiberPark::RecvAny { .. }))
                }) == Some(true)
                {
                    break;
                }
                let _ = scheduler.run_one();
            }
            assert_eq!(
                scheduler.kernel.with_resident(&pid, |process| {
                    matches!(process.fiber_park(), Some(FiberPark::RecvAny { .. }))
                }),
                Some(true),
                "the real body parks at its receive"
            );
            let message = PreparedTermBuildPlan::build(0, |builder, _roots| {
                let value = builder.small(42)?;
                builder.select_result(value)
            })
            .unwrap();
            scheduler
                .kernel
                .publish_selected_message_build_plan(&pid, message, true)
                .expect("publish the receive's actual matching message")
                .expect("the Fiber remains live");
            let kill = scheduler
                .kernel
                .state
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap()
                .prepare_hard_purge_kill(pid.clone())
                .unwrap_or_else(|_| panic!("prepare unconditional direct kill"));
            scheduler.kernel.with_resident_owner(|owner| {
                assert!(
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, kill).unwrap()
                );
            });
            if install_kill {
                assert!(matches!(
                    scheduler.kernel.drain_selected_resident_staging(&pid, None),
                    crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary { .. }
                ));
                assert!(
                    !scheduler
                        .kernel
                        .resident_has_staged_high_priority_signal(&pid)
                );
                assert_eq!(
                    scheduler
                        .kernel
                        .with_resident(&pid, |process| { process.inbox.has_pending_direct_kill() }),
                    Some(true)
                );
            } else {
                assert!(
                    scheduler
                        .kernel
                        .resident_has_staged_high_priority_signal(&pid)
                );
            }
            scheduler.resume_completed_traps(&mut Vec::new());
            scheduler.poll_fiber_trap(&pid);
            assert!(
                !resumed.load(Ordering::SeqCst),
                "neither common nor direct polling enters the killed receive body"
            );
            assert!(scheduler.kernel.resident_has_pending_service(&pid));
            assert_eq!(
                scheduler
                    .kernel
                    .with_resident(&pid, |process| { process.inbox.message_len() }),
                Some(1),
                "the terminal gate does not consume the original message"
            );
            let mut selected_kill = false;
            for _ in 0..64 {
                scheduler.run_one();
                assert!(!resumed.load(Ordering::SeqCst));
                if scheduler.kernel.resident_has_pending_owner_exit(&pid) {
                    selected_kill = true;
                    break;
                }
            }
            assert!(
                selected_kill,
                "the original Service selects canonical kill without resuming the body (kill installed before intake: {install_kill})"
            );
            let mut killed = false;
            for _ in 0..64 {
                let due = scheduler
                    .kernel
                    .pending_owner_exit_retry_deadline()
                    .expect("the selected direct kill retains its original terminal");
                match scheduler.kernel.drive_due_pending_owner_exit(due) {
                    Some(crate::process_kernel::PendingSelectedOwnerExitDrive::Prepared(
                        prepared,
                    )) => {
                        assert_eq!(
                            prepared
                                .reason()
                                .as_portable_atom()
                                .map(|atom| atom.as_str()),
                            Some("killed")
                        );
                        scheduler.finish_prepared_selected_process_immediately(prepared);
                        killed = true;
                        break;
                    }
                    Some(crate::process_kernel::PendingSelectedOwnerExitDrive::Reparked) => {}
                    _ => panic!("the selected direct kill retains its retryable terminal"),
                }
            }
            assert!(killed, "the original direct-kill terminal completes");
            assert!(!scheduler.kernel.contains_resident(&pid));
            assert!(!resumed.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn incoming_publication_preserves_real_fiber_relationship_service() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut scheduler = scheduler();
        let peer = scheduler.test_admit_resident(dreamvm_process::SpawnOpts::default());
        let completed = Arc::new(AtomicBool::new(false));
        let body_completed = Arc::clone(&completed);
        let body = dreamvm_fiber::FiberFuture::from_body(
            dreamvm_fiber::FiberBuild {
                label: "relationship-service-publication".to_owned(),
                stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                fiber.link(peer.clone()).expect("link live peer");
                fiber.unlink(peer.clone()).expect("unlink live peer");
                let monitor = fiber.monitor(peer).expect("monitor live peer");
                assert!(fiber.demonitor(&monitor).expect("remove live monitor"));
                let dreamvm_messaging::Delivery::Info(value) = fiber.recv::<u64>() else {
                    panic!("the actual incoming message reaches the Fiber body");
                };
                assert_eq!(value, 42);
                body_completed.store(true, Ordering::SeqCst);
                dreamvm_fiber::selected_normal_completion()
            },
        )
        .expect("allocate actual Fiber stack");
        let pid = crate::fiber::spawn_fiber(&mut scheduler, body);
        for _ in 0..16 {
            if scheduler
                .kernel
                .with_resident(&pid, |process| process.pending_trap.is_some())
                == Some(true)
            {
                break;
            }
            let _ = scheduler.run_one();
        }
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&pid, |process| process.pending_trap.is_some()),
            Some(true)
        );

        // Stop at the real body's first Link desire, before its queued Task
        // can settle that relationship. No test fabricates the pending holder.
        assert_eq!(
            scheduler.kernel.pids_with_pending_traps(),
            vec![pid.clone()]
        );
        scheduler.poll_fiber_trap(&pid);
        assert_eq!(
            scheduler
                .kernel
                .with_beam_task(&pid, |task| task.pending_fiber_relationship.is_some()),
            Some(true)
        );
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&pid, |process| process.status.clone()),
            Some(ProcessStatus::Runnable)
        );
        let message = PreparedTermBuildPlan::build(0, |builder, _roots| {
            let value = builder.small(42)?;
            builder.select_result(value)
        })
        .expect("prepare incoming publication");
        scheduler
            .kernel
            .publish_selected_message_build_plan(&pid, message, true)
            .expect("publish into the actual Fiber inbox")
            .expect("the actual Fiber remains live");
        assert!(scheduler.kernel.resident_has_pending_service(&pid));
        scheduler.drain_pending_resident_services();
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&pid, |process| process.status.clone()),
            Some(ProcessStatus::Runnable),
            "owner Service preserves the relationship's original run-lane turn"
        );
        assert_eq!(scheduler.kernel.runnable_resident_count(), 1);
        assert_eq!(
            scheduler
                .kernel
                .with_beam_task(&pid, |task| task.pending_fiber_relationship.is_some()),
            Some(true)
        );
        for _ in 0..1024 {
            if completed.load(Ordering::SeqCst) {
                break;
            }
            let _ = scheduler.run_one();
        }
        assert!(
            completed.load(Ordering::SeqCst),
            "actual relationship effects settle before the queued message resumes the body"
        );
    }

    #[test]
    fn poll_fiber_trap_resolves_self_pid_without_extra_turns() {
        use std::sync::Mutex;

        let mut scheduler = scheduler();
        let observed_pid = Arc::new(Mutex::new(None));
        let observed_pid_body = Arc::clone(&observed_pid);
        let body = dreamvm_fiber::FiberFuture::from_body(
            dreamvm_fiber::FiberBuild {
                label: "beam-self-pid-zero-yield".to_owned(),
                stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                let first = fiber.self_pid();
                let second = fiber.self_pid();
                assert_eq!(first, second);
                *observed_pid_body.lock().expect("pid lock") = Some(first);
                let _ = fiber.recv::<u64>();
                dreamvm_fiber::selected_normal_completion()
            },
        )
        .expect("allocate Fiber stack");
        let pid = crate::fiber::spawn_fiber(&mut scheduler, body);

        for _ in 0..32 {
            if scheduler
                .kernel
                .with_resident(&pid, |process| process.pending_trap.is_some())
                == Some(true)
            {
                break;
            }
            let _ = scheduler.run_one();
        }
        let pending = scheduler.kernel.pids_with_pending_traps();
        assert_eq!(pending, vec![pid.clone()]);
        let before_reductions = scheduler
            .kernel
            .with_resident(&pid, |process| process.reductions)
            .expect("spawned fiber is resident");

        scheduler.poll_fiber_trap(&pid);
        assert_eq!(
            observed_pid.lock().expect("pid lock").as_ref(),
            Some(&pid),
            "self_pid must resolve inside the very first poll_fiber_trap call"
        );
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&pid, |process| matches!(
                    process.fiber_park(),
                    Some(FiberPark::RecvAny { .. })
                )),
            Some(true),
            "fiber parks on recv directly without any SelfPid trap round-trip"
        );
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&pid, |process| process.reductions),
            Some(before_reductions + 1),
            "only the recv desire charges a step; self_pid charges 0"
        );
    }

    #[test]
    fn poll_fiber_trap_loops_in_slot_and_yields_at_2000_reduction_budget() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let mut scheduler = scheduler();
        let received = Arc::new(AtomicUsize::new(0));
        let received_body = Arc::clone(&received);
        let completed = Arc::new(AtomicBool::new(false));
        let completed_body = Arc::clone(&completed);
        let body = dreamvm_fiber::FiberFuture::from_body(
            dreamvm_fiber::FiberBuild {
                label: "beam-in-slot-2000-budget".to_owned(),
                stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                let me = fiber.self_pid();
                for expected in 0..2_050_u64 {
                    assert_eq!(fiber.self_pid(), me);
                    let dreamvm_messaging::Delivery::Info(value) = fiber.recv::<u64>() else {
                        panic!("expected pre-queued message #{expected}");
                    };
                    assert_eq!(value, expected);
                    received_body.fetch_add(1, Ordering::SeqCst);
                }
                // Verify self_pid + send + recv end-to-end as well.
                fiber
                    .send(me.clone(), 9_999_u64)
                    .expect("self-send succeeds");
                let dreamvm_messaging::Delivery::Info(echoed) = fiber.recv::<u64>() else {
                    panic!("expected self-sent message");
                };
                assert_eq!(echoed, 9_999_u64);
                completed_body.store(true, Ordering::SeqCst);
                dreamvm_fiber::selected_normal_completion()
            },
        )
        .expect("allocate Fiber stack");
        let pid = crate::fiber::spawn_fiber(&mut scheduler, body);

        for _ in 0..32 {
            if scheduler.kernel.with_resident(&pid, |process| {
                matches!(process.fiber_park(), Some(FiberPark::RecvAny { .. }))
            }) == Some(true)
            {
                break;
            }
            let _ = scheduler.run_one();
        }
        assert_eq!(
            scheduler.kernel.with_resident(&pid, |process| matches!(
                process.fiber_park(),
                Some(FiberPark::RecvAny { .. })
            )),
            Some(true)
        );

        for i in 0..2_050_u64 {
            let message = PreparedTermBuildPlan::build(0, |builder, _roots| {
                let value = builder.small(i as i64)?;
                builder.select_result(value)
            })
            .expect("build message plan");
            scheduler
                .kernel
                .publish_selected_message_build_plan(&pid, message, true)
                .expect("publish pre-queued message")
                .expect("fiber remains live");
        }
        assert!(matches!(
            scheduler.kernel.drain_selected_resident_staging(&pid, None),
            crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
        ));
        let _ = scheduler.kernel.pids_with_pending_traps();
        let before_reductions = scheduler
            .kernel
            .with_resident(&pid, |process| process.reductions)
            .expect("spawned fiber is resident");

        scheduler.poll_fiber_trap(&pid);
        // Each typed `recv::<u64>()` yields `DecodeYield` + `MailboxAny` (2 desires),
        // so 1,000 receives consume the full 2,000 in-slot reduction budget.
        assert_eq!(
            received.load(Ordering::SeqCst),
            1_000,
            "single poll_fiber_trap processes 1,000 receives (2,000 in-slot desires) before yielding"
        );
        assert_eq!(
            scheduler
                .kernel
                .with_resident(&pid, |process| process.reductions),
            Some(before_reductions + 2_000),
            "in-slot loop charges the exact 2,000 reduction budget"
        );
        assert!(!completed.load(Ordering::SeqCst));
        assert_eq!(
            scheduler.kernel.pids_with_pending_traps(),
            vec![pid.clone()],
            "yielding at the 2,000-step budget preserves the trap notification"
        );

        scheduler.poll_fiber_trap(&pid);
        assert_eq!(received.load(Ordering::SeqCst), 2_000);
        scheduler.poll_fiber_trap(&pid);
        assert_eq!(received.load(Ordering::SeqCst), 2_050);

        for _ in 0..64 {
            if completed.load(Ordering::SeqCst) {
                break;
            }
            let _ = scheduler.run_one();
        }
        assert!(
            completed.load(Ordering::SeqCst),
            "trailing self_pid + send + recv completes cleanly"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn immediate_service_wake_notifies_waiter_and_retains_permit() {
        let scheduler = scheduler();
        let notify = Arc::clone(&scheduler.io.sched_inbox_notify);

        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        scheduler.schedule_timer_wake(0);
        tokio::time::timeout(std::time::Duration::from_millis(10), &mut notified)
            .await
            .expect("a registered idle waiter observes the immediate wake");

        scheduler.schedule_timer_wake(0);
        tokio::time::timeout(std::time::Duration::from_millis(10), notify.notified())
            .await
            .expect("a wake issued before polling is retained as a permit");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn timer_wakes_coalesce_later_deadlines_and_admit_earlier_wakes() {
        let scheduler = scheduler();
        let notify = Arc::clone(&scheduler.io.sched_inbox_notify);
        let owners = Arc::strong_count(&notify);
        scheduler.schedule_timer_wake(10_000);
        assert_eq!(Arc::strong_count(&notify), owners + 1);
        scheduler.schedule_timer_wake(20_000);
        scheduler.schedule_timer_wake(30_000);
        assert_eq!(Arc::strong_count(&notify), owners + 1,
            "later timers reuse the existing wake task");
        scheduler.schedule_timer_wake(1);
        assert_eq!(Arc::strong_count(&notify), owners + 2,
            "an earlier deadline must get its own wake");
        tokio::time::timeout(std::time::Duration::from_secs(1), notify.notified())
            .await.expect("the earlier deadline wakes the owner");
        scheduler.schedule_timer_wake(1);
        tokio::time::timeout(std::time::Duration::from_secs(1), notify.notified())
            .await.expect("a fired earliest wake permits the next timer to arm");
    }

    #[test]
    fn immediate_service_wake_remains_a_noop_without_runtime() {
        let scheduler = scheduler();
        assert!(tokio::runtime::Handle::try_current().is_err());
        let notify = Arc::clone(&scheduler.io.sched_inbox_notify);
        scheduler.schedule_timer_wake(0);

        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("wake test runtime")
            .block_on(async {
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(1), notify.notified(),)
                        .await
                        .is_err()
                );
            });
    }
}

#[cfg(test)]
mod selected_apply_route_fail_close_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct DropEncode(Arc<AtomicUsize>);

    impl dreamvm_nif::Encode for DropEncode {
        fn encode<'build>(
            &self,
            context: &mut dreamvm_nif::EncodeContext<'build, '_>,
        ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
            context.signed(17)
        }
    }

    impl Drop for DropEncode {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn scheduler() -> Scheduler {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        // These tests invoke owner-local publication directly, before a run
        // entry can claim the canonical Store home.
        scheduler
            .kernel
            .claim_resident_home()
            .expect("direct apply-route fixtures run on their final home thread");
        scheduler
    }

    #[test]
    fn closed_owned_callback_admission_suppresses_its_transform() {
        let mut scheduler = scheduler();
        let pid = scheduler.vm_identity_domain().mint_pid(123_456, 0).unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let resumes = Arc::new(AtomicUsize::new(0));
        let capture = DropEncode(Arc::clone(&drops));
        let called = Arc::clone(&resumes);
        scheduler.start_process_callback_apply(
            pid,
            dreamvm_process::SelectedProcessApply {
                target: dreamvm_messaging::ProcessApplyTarget::Mfa {
                    module: Atom::known("absent_callback_target"),
                    function: Atom::known("run"),
                },
                arguments: vec![],
                resume: Box::new(move |_| {
                    called.fetch_add(1, Ordering::SeqCst);
                    drop(capture);
                    dreamvm_error::resume::return_owned(OwnedTerm::portable_nil())
                }),
                disposition: dreamvm_process::process_bif::SelectedProcessApplyDisposition::Ready,
            },
        );
        assert_eq!(resumes.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn final_halt_preserves_interrupted_plain_trap_until_terminal_retirement() {
        struct CountedTrap {
            polls: Arc<AtomicUsize>,
            drops: Arc<AtomicUsize>,
        }

        impl std::future::Future for CountedTrap {
            type Output = TrapCompletion;

            fn poll(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Self::Output> {
                self.polls.fetch_add(1, Ordering::SeqCst);
                std::task::Poll::Pending
            }
        }

        impl Drop for CountedTrap {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }

        let mut scheduler = scheduler();
        let target = scheduler.test_admit_resident(SpawnOpts::default());
        let polls = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        scheduler
            .test_with_resident_mut_rescheduled(&target, |process| {
                process.status = ProcessStatus::TrapWaiting;
                process.pending_trap = Some(Box::pin(CountedTrap {
                    polls: Arc::clone(&polls),
                    drops: Arc::clone(&drops),
                }));
            })
            .expect("the original trap owner remains resident");
        scheduler.request_global_halt(0, crate::environment::HaltKind::Immediate);

        // This is the direct signal-interruption consumer, separate from the
        // completed-trap cohort drain and ordinary process dispatch.
        scheduler.interrupt_trap_with_exit_signal(&target, &mut false);
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(
            scheduler.kernel.with_resident(&target, |process| {
                process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_some()
            }),
            Some(true)
        );
        assert_eq!(
            scheduler.kernel.pids_with_pending_traps(),
            vec![target.clone()]
        );
        assert!(scheduler.kernel.publish_pending_trap(&target));

        // Final halt drives control slots without physically removing this
        // resident. Its original owner retains the future until owner drop.
        for _ in 0..64 {
            scheduler.run_one();
        }
        assert!(scheduler.test_contains_resident(&target));
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(
            scheduler.kernel.pids_with_pending_traps(),
            vec![target.clone()]
        );
        assert!(scheduler.kernel.publish_pending_trap(&target));
        drop(scheduler);
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    fn register_route(
        scheduler: &mut Scheduler,
        transient: &DreamPid,
        route: crate::io::ApplyResultRoute,
    ) {
        let key = scheduler
            .apply_result_route_key(transient)
            .expect("the transient belongs to the selected scheduler");
        assert!(
            scheduler
                .io
                .apply_result_routes
                .insert(key, route)
                .is_none()
        );
    }

    fn native_reply(
        scheduler: &mut Scheduler,
    ) -> (
        dreamvm_node_substrate::NativeCallbackSender,
        dreamvm_node_substrate::NativeCallbackReceiver,
    ) {
        let receiver = scheduler
            .native_callback_handle()
            .request(Atom::known("unused"), Atom::known("unused"), Vec::new())
            .expect("the fixture deposits one native reply");
        let sender = scheduler
            .io
            .native_apply_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .next()
            .expect("one fixture reply remains pending")
            .1;
        (sender, receiver)
    }

    #[test]
    fn deferred_host_link_retains_fifo_behind_a_yielded_http_front() {
        struct HttpSocketResource(std::sync::atomic::AtomicBool);
        impl dreamvm_term::ErasedResource for HttpSocketResource {
            fn is_closed(&self) -> bool {
                self.0.load(Ordering::Acquire)
            }
            fn force_close(&self) {
                self.0.store(true, Ordering::Release);
            }
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }
        let mut scheduler = scheduler();
        scheduler.kernel.claim_resident_home().unwrap();
        let source = scheduler.test_admit_resident(Default::default());
        let target = scheduler.test_admit_resident(Default::default());
        scheduler.kernel.with_resident_mut(&source, |process| {
            process.flags.trap_exit = true;
        });
        assert!(matches!(
            scheduler.kernel.install_selected_http_delivery(
                &target,
                dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                dreamvm_term::ResourceRef::from_erased(
                    Arc::new(HttpSocketResource(std::sync::atomic::AtomicBool::new(
                        false
                    ))),
                    "http_link_fifo_probe",
                )
                .into(),
                dreamvm_resources::socket_delivery::SocketKind::Tcp,
                true,
            ),
            crate::process_kernel::SelectedSocketDataAdmission::Installed
        ));
        assert!(matches!(
            scheduler.kernel.publish_selected_cross_sched_exit(
                &target,
                &source,
                OwnedTerm::portable_atom(Atom::known("boom")),
                false,
                false,
            ),
            crate::process_kernel::SelectedInboundExitPublication::Settled { incident: None, .. }
        ));
        scheduler.apply_host_op(HostOp::CommitLink {
            from: source.clone(),
            to: target.clone(),
        });
        assert!(scheduler.kernel.selected_host_op_cutoff_active());
        assert!(
            scheduler
                .kernel
                .with_resident(&target, |process| {
                    process.has_deferred_message_builders()
                })
                .unwrap()
        );
        assert!(
            scheduler
                .kernel
                .with_resident(&source, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&target))
                })
                .unwrap(),
            "an unfinished older front cannot publish a link half"
        );

        let fence = dreamvm_node_substrate::QuiescenceAck::new();
        scheduler
            .host_op_sender()
            .send(HostOp::QuiescenceFence { ack: fence.clone() })
            .unwrap_or_else(|_| panic!("live FIFO ingress"));
        assert!(!fence.is_acknowledged());
        for _ in 0..64 {
            scheduler.run_one();
            if fence.is_acknowledged() {
                break;
            }
        }
        assert!(
            fence.is_acknowledged(),
            "later FIFO fence waits for the retained link"
        );
        assert!(!scheduler.kernel.contains_resident(&target));
        assert!(!scheduler.kernel.selected_host_op_cutoff_active());
        scheduler.kernel.drain_selected_process_signals_with_ports(
            &source,
            None,
            &mut scheduler.io.port_table,
            &scheduler.env.socket_delivery_registry,
        );
        let messages = take_mailbox_messages(&mut scheduler, &source);
        assert!(
            messages.iter().any(|message| matches!(message,
                erly_etf::Term::Tuple(fields) if fields.len() == 3
                    && fields[0] == erly_etf::Term::Atom(Atom::known("EXIT"))
                    && fields[1] == erly_etf::Term::Pid(target.to_erly())
                    && fields[2] == erly_etf::Term::Atom(Atom::known("noproc"))
            )),
            "the original commit reports the exact linked noproc: {messages:?}"
        );
        assert!(
            scheduler
                .kernel
                .with_resident(&source, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&target))
                })
                .unwrap(),
            "the settled noproc leaves no stale source half"
        );
    }

    #[test]
    fn refused_apply_head_keeps_queued_suffix_out_of_park_readiness() {
        let mut scheduler = scheduler();
        let fence = dreamvm_node_substrate::QuiescenceAck::new();
        scheduler.host_op_sender().send(HostOp::QuiescenceFence { ack: fence.clone() })
            .unwrap_or_else(|_| panic!("live host ingress"));
        assert!(scheduler.has_queued_host_work());
        let source = dreamvm_node_substrate::SelectedApplyMfaSource::from_etf(
            Atom::known("sample"), Atom::known("run"), &[], scheduler.vm_identity_domain(),
        ).expect("rootless apply source");
        scheduler.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
            state: crate::io::PendingSelectedApplyMfaState::Source(source),
            route: crate::io::ApplyResultRoute::Discard,
        });
        scheduler.io.selected_apply_mfa_capacity_fault = true;
        scheduler.drain_host_ops();
        assert!(!scheduler.has_queued_host_work(), "a refused head needs retry backoff");
        assert!(!fence.is_acknowledged(), "the suffix cannot pass its refused head");
        scheduler.io.pending_selected_apply_mfa = None;
        assert!(scheduler.has_queued_host_work(), "the original suffix remains ready after cancellation");
    }

    #[test]
    fn selected_mfa_capacity_retry_preserves_order_without_replay() {
        let mut scheduler = scheduler();
        let source = dreamvm_node_substrate::SelectedApplyMfaSource::from_etf(
            Atom::known("sample"),
            Atom::known("run"),
            &[
                erly_etf::Term::Atom(Atom::known("first")),
                erly_etf::Term::Atom(Atom::known("second")),
            ],
            scheduler.vm_identity_domain(),
        )
        .expect("the selected MFA fixture remains rootless");
        scheduler.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
            state: crate::io::PendingSelectedApplyMfaState::Source(source),
            route: crate::io::ApplyResultRoute::Discard,
        });

        scheduler.io.selected_apply_mfa_capacity_fault = true;
        assert!(!scheduler.drive_pending_selected_apply_mfa());
        assert!(matches!(
            scheduler
                .io
                .pending_selected_apply_mfa
                .as_ref()
                .map(|pending| &pending.state),
            Some(crate::io::PendingSelectedApplyMfaState::Source(source))
                if source.value_count() == 2
        ));

        assert!(scheduler.drive_pending_selected_apply_mfa());
        let Some(crate::io::PendingSelectedApplyMfa {
            state:
                crate::io::PendingSelectedApplyMfaState::Build {
                    remaining,
                    arguments,
                    ..
                },
            ..
        }) = scheduler.io.pending_selected_apply_mfa.as_ref()
        else {
            panic!("a successful source admission advances to Build")
        };
        assert_eq!(remaining.len(), 2);
        assert!(arguments.is_empty());

        scheduler.drive_pending_selected_apply_mfa();
        scheduler.drive_pending_selected_apply_mfa();
        let Some(crate::io::PendingSelectedApplyMfa {
            state:
                crate::io::PendingSelectedApplyMfaState::Build {
                    remaining,
                    arguments,
                    ..
                },
            ..
        }) = scheduler.io.pending_selected_apply_mfa.as_ref()
        else {
            panic!("two bounded builds retain the exact argument cohort")
        };
        assert!(remaining.is_empty());
        assert_eq!(arguments.len(), 2);
        assert_eq!(
            arguments[0]
                .as_portable_atom()
                .map(erly_symbols::Atom::as_str),
            Some("first")
        );
        assert_eq!(
            arguments[1]
                .as_portable_atom()
                .map(erly_symbols::Atom::as_str),
            Some("second")
        );

        scheduler.drive_pending_selected_apply_mfa();
        assert!(matches!(
            scheduler
                .io
                .pending_selected_apply_mfa
                .as_ref()
                .map(|pending| &pending.state),
            Some(crate::io::PendingSelectedApplyMfaState::Ready { arguments, .. })
                if arguments.len() == 2
        ));
        scheduler.drive_pending_selected_apply_mfa();
        assert!(matches!(
            scheduler
                .io
                .pending_selected_apply_mfa
                .as_ref()
                .map(|pending| &pending.state),
            Some(crate::io::PendingSelectedApplyMfaState::Spawn(request))
                if request.arguments.len() == 2
        ));
    }

    fn take_mailbox_messages(scheduler: &mut Scheduler, pid: &DreamPid) -> Vec<erly_etf::Term> {
        let mut messages = Vec::new();
        for _ in 0..64 {
            match scheduler.test_take_mailbox_message(pid) {
                Ok(Some(message)) => messages.push(dreamvm_etf::owned_to_etf(message).unwrap()),
                Ok(None) => return messages,
                Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) => {}
                Err(error) => panic!("selected mailbox take failed: {error:?}"),
            }
        }
        panic!("mailbox observation exceeded the existing drain bound");
    }

    fn assert_device_apply_message(
        message: &erly_etf::Term,
        token: u64,
        result_atom: &str,
        raised: bool,
    ) {
        let erly_etf::Term::Tuple(fields) = message else {
            panic!("device apply-result publication must be one tuple")
        };
        assert_eq!(fields.len(), 3);
        assert!(matches!(
            &fields[0],
            erly_etf::Term::Atom(atom) if atom.as_str() == "$file_io_apply_result"
        ));
        assert_eq!(
            fields[1],
            erly_etf::Term::SmallInteger(u8::try_from(token).unwrap())
        );
        let result = if raised {
            let erly_etf::Term::Tuple(exit) = &fields[2] else {
                panic!("a raised tokenizer result must retain the catch tuple")
            };
            assert_eq!(exit.len(), 2);
            assert!(matches!(
                &exit[0],
                erly_etf::Term::Atom(atom) if atom.as_str() == "EXIT"
            ));
            &exit[1]
        } else {
            &fields[2]
        };
        assert!(matches!(
            result,
            erly_etf::Term::Atom(atom) if atom.as_str() == result_atom
        ));
    }

    #[test]
    fn selected_device_route_publishes_exact_return_and_raise_once() {
        for raised in [false, true] {
            let mut scheduler = scheduler();
            let device = scheduler.test_admit_resident(SpawnOpts::default());
            let transient = scheduler.test_admit_resident(SpawnOpts::default());
            let key = scheduler
                .apply_result_route_key(&transient)
                .expect("the transient belongs to the selected scheduler");
            register_route(
                &mut scheduler,
                &transient,
                crate::io::ApplyResultRoute::Device {
                    device_pid: device.clone(),
                    token: 73,
                    pending: None,
                    pending_next: None,
                },
            );

            if raised {
                assert!(scheduler.route_transient_apply_exception(
                    &transient,
                    ExceptionClass::Error,
                    OwnedTerm::portable_atom(Atom::known("ordinary_reason")),
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_atom(Atom::known("caught_reason")),
                ));
            } else {
                scheduler.route_transient_apply_result(
                    &transient,
                    OwnedTerm::portable_atom(Atom::known("tokenizer_result")),
                );
            }

            assert!(
                !scheduler.io.apply_result_routes.contains_key(&key),
                "a published device result consumes its retained route once"
            );
            let messages = take_mailbox_messages(&mut scheduler, &device);
            assert_eq!(messages.len(), 1);
            assert_device_apply_message(
                &messages[0],
                73,
                if raised {
                    "caught_reason"
                } else {
                    "tokenizer_result"
                },
                raised,
            );

            if raised {
                assert!(!scheduler.route_transient_apply_exception(
                    &transient,
                    ExceptionClass::Error,
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                ));
            } else {
                scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());
            }
            assert_eq!(
                scheduler
                    .test_with_resident(&device, |process| process.inbox.message_len())
                    .expect("the file device remains resident"),
                0,
                "a duplicate completion cannot publish a second result"
            );
        }
    }

    #[test]
    fn selected_device_unavailable_callback_replies_after_publication_retry() {
        let mut scheduler = scheduler();
        let device = scheduler.test_admit_resident(SpawnOpts::default());
        let key = scheduler
            .apply_result_route_key(&device)
            .expect("the device belongs to this scheduler");
        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::RootScratch);

        scheduler.fail_selected_apply_result_route(crate::io::ApplyResultRoute::Device {
            device_pid: device.clone(),
            token: 77,
            pending: None,
            pending_next: None,
        });
        assert_eq!(scheduler.io.pending_selected_device_apply_head, Some(key));
        assert_eq!(
            scheduler
                .test_with_resident(&device, |process| process.inbox.message_len())
                .expect("device remains resident"),
            0,
            "a refused terminal cannot wake the file device"
        );

        assert!(matches!(
            scheduler.drive_one_pending_selected_device_apply_result(),
            Some(SelectedDeviceApplySettlement::Settled)
        ));
        assert!(scheduler.io.pending_selected_device_apply_head.is_none());
        let messages = take_mailbox_messages(&mut scheduler, &device);
        assert_eq!(messages.len(), 1);
        assert_device_apply_message(&messages[0], 77, "undef", true);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn selected_device_lower_scratch_retry_drains_fifo_before_later_cutoff() {
        let mut scheduler = scheduler();
        let device = scheduler.test_admit_resident(SpawnOpts::default());
        let first = scheduler.test_admit_resident(SpawnOpts::default());
        let second = scheduler.test_admit_resident(SpawnOpts::default());
        let first_key = scheduler
            .apply_result_route_key(&first)
            .expect("the first transient belongs to the selected scheduler");
        let second_key = scheduler
            .apply_result_route_key(&second)
            .expect("the second transient belongs to the selected scheduler");
        register_route(
            &mut scheduler,
            &first,
            crate::io::ApplyResultRoute::Device {
                device_pid: device.clone(),
                token: 91,
                pending: None,
                pending_next: None,
            },
        );
        register_route(
            &mut scheduler,
            &second,
            crate::io::ApplyResultRoute::Device {
                device_pid: device.clone(),
                token: 92,
                pending: None,
                pending_next: None,
            },
        );

        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::RootScratch);
        scheduler.route_transient_apply_result(
            &first,
            OwnedTerm::portable_atom(Atom::known("first_retained")),
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_head,
            Some(first_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_tail,
            Some(first_key)
        );
        let Some(crate::io::ApplyResultRoute::Device {
            pending: Some(first_pending),
            pending_next: None,
            ..
        }) = scheduler.io.apply_result_routes.get(&first_key)
        else {
            panic!("the refused first result remains the exact FIFO head")
        };
        assert_eq!(
            first_pending
                .result()
                .as_portable_atom()
                .map(|atom| atom.as_str()),
            Some("first_retained")
        );

        scheduler.route_transient_apply_result(
            &second,
            OwnedTerm::portable_atom(Atom::known("second_ready")),
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_head,
            Some(first_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_tail,
            Some(second_key)
        );
        let Some(crate::io::ApplyResultRoute::Device {
            pending_next: Some(link),
            ..
        }) = scheduler.io.apply_result_routes.get(&first_key)
        else {
            panic!("the first route links to the later completion")
        };
        assert_eq!(*link, second_key);
        assert_eq!(
            scheduler
                .test_with_resident(&device, |process| process.inbox.message_len())
                .expect("the file device remains resident"),
            0,
            "a later completion cannot overtake a refused FIFO head"
        );
        let native_cutoff = dreamvm_node_substrate::SelectedNativeApplyFunSource::from_etf(
            &erly_etf::Term::Atom(Atom::known("not_a_fun")),
            &[],
            scheduler.vm_identity_domain(),
        )
        .expect("a scalar invalid fun remains a rootless cutoff fixture");
        scheduler.io.pending_selected_native_apply_fun =
            Some(crate::io::PendingSelectedNativeApplyFun {
                state: crate::io::PendingSelectedNativeApplyFunState::Source(native_cutoff),
                route: crate::io::ApplyResultRoute::Discard,
            });
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            scheduler.io.sched_inbox_notify.notified(),
        )
        .await
        .expect("the refused head schedules a bounded retry wake");

        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::RootScratch);
        scheduler.drain_host_ops();
        assert_eq!(
            scheduler.io.pending_selected_device_apply_head,
            Some(first_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_tail,
            Some(second_key)
        );
        let Some(crate::io::ApplyResultRoute::Device {
            pending: Some(first_pending),
            pending_next: Some(link),
            ..
        }) = scheduler.io.apply_result_routes.get(&first_key)
        else {
            panic!("the lower retry restores the exact linked FIFO head")
        };
        assert_eq!(*link, second_key);
        assert_eq!(
            first_pending
                .result()
                .as_portable_atom()
                .map(|atom| atom.as_str()),
            Some("first_retained")
        );
        assert_eq!(
            scheduler
                .test_with_resident(&device, |process| process.inbox.message_len())
                .expect("the file device remains resident"),
            0,
            "the lower retry publishes neither the head nor its suffix"
        );
        assert!(matches!(
            scheduler
                .io
                .pending_selected_native_apply_fun
                .as_ref()
                .map(|pending| &pending.state),
            Some(crate::io::PendingSelectedNativeApplyFunState::Source(_))
        ));
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            scheduler.io.sched_inbox_notify.notified(),
        )
        .await
        .expect("the drain-level refusal schedules a fresh bounded retry wake");

        scheduler.drain_host_ops();
        assert_eq!(scheduler.io.pending_selected_device_apply_head, None);
        assert_eq!(scheduler.io.pending_selected_device_apply_tail, None);
        assert!(scheduler.io.pending_selected_native_apply_fun.is_none(),
            "after the device FIFO drains, the invalid fun completes its finite local phases");
        assert!(
            scheduler
                .drive_one_pending_selected_device_apply_result()
                .is_none()
        );
        assert!(!scheduler.io.apply_result_routes.contains_key(&first_key));
        assert!(!scheduler.io.apply_result_routes.contains_key(&second_key));
        let messages = take_mailbox_messages(&mut scheduler, &device);
        assert_eq!(messages.len(), 2);
        assert_device_apply_message(&messages[0], 91, "first_retained", false);
        assert_device_apply_message(&messages[1], 92, "second_ready", false);
    }

    #[test]
    fn selected_device_structural_failure_settles_without_retry() {
        let mut scheduler = scheduler();
        let device = scheduler.test_admit_resident(SpawnOpts::default());
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        let key = scheduler
            .apply_result_route_key(&transient)
            .expect("the transient belongs to the selected scheduler");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::Device {
                device_pid: device.clone(),
                token: 93,
                pending: None,
                pending_next: None,
            },
        );
        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::Structural);

        scheduler.route_transient_apply_result(
            &transient,
            OwnedTerm::portable_atom(Atom::known("structural_result")),
        );

        assert!(!scheduler.io.apply_result_routes.contains_key(&key));
        assert_eq!(scheduler.io.pending_selected_device_apply_head, None);
        assert_eq!(scheduler.io.pending_selected_device_apply_tail, None);
        assert_eq!(
            scheduler
                .test_with_resident(&device, |process| process.inbox.message_len())
                .expect("the file device remains resident"),
            0
        );
    }

    #[test]
    fn selected_device_absence_consumes_the_route_once() {
        let mut scheduler = scheduler();
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        let absent = scheduler
            .vm_identity_domain()
            .mint_pid(999_999, 0)
            .expect("the absent Device pid belongs to this VM");
        let key = scheduler
            .apply_result_route_key(&transient)
            .expect("the transient belongs to the selected scheduler");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::Device {
                device_pid: absent,
                token: 94,
                pending: None,
                pending_next: None,
            },
        );

        scheduler.route_transient_apply_result(
            &transient,
            OwnedTerm::portable_atom(Atom::known("absent_result")),
        );

        assert!(!scheduler.io.apply_result_routes.contains_key(&key));
        assert_eq!(scheduler.io.pending_selected_device_apply_head, None);
        assert_eq!(scheduler.io.pending_selected_device_apply_tail, None);
        scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());
        assert!(scheduler.io.apply_result_routes.is_empty());
    }

    #[test]
    fn selected_device_postcommit_incident_never_replays_publication() {
        let mut scheduler = scheduler();
        let device = scheduler.test_admit_resident(SpawnOpts::default());
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        let key = scheduler
            .apply_result_route_key(&transient)
            .expect("the transient belongs to the selected scheduler");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::Device {
                device_pid: device.clone(),
                token: 95,
                pending: None,
                pending_next: None,
            },
        );
        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::Postcommit);

        scheduler.route_transient_apply_result(
            &transient,
            OwnedTerm::portable_atom(Atom::known("committed_result")),
        );

        assert!(!scheduler.io.apply_result_routes.contains_key(&key));
        assert_eq!(scheduler.io.pending_selected_device_apply_head, None);
        assert_eq!(scheduler.io.pending_selected_device_apply_tail, None);
        assert!(
            scheduler
                .drive_one_pending_selected_device_apply_result()
                .is_none()
        );
        let messages = take_mailbox_messages(&mut scheduler, &device);
        assert_eq!(messages.len(), 1);
        assert_device_apply_message(&messages[0], 95, "committed_result", false);
    }

    #[test]
    fn routed_port_down_retry_moves_the_exact_owner_then_publishes_once() {
        let mut scheduler = scheduler();
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the proof owns the exact resident home");
        let observer = scheduler.test_admit_resident(SpawnOpts::default());
        let mref = scheduler
            .vm_identity_domain()
            .mint_ref([91, 0, 0])
            .expect("fixture monitor identity");
        let port = scheduler
            .vm_identity_domain()
            .mint_port(92)
            .expect("fixture port identity");
        let reason_atom = Atom::known("routed_port_reason");
        let signal = restore_routed_port_monitor_down(dreamvm_port::PortMonitorDown {
            owner_exit_receipt: None,
            observer: observer.clone(),
            mref: mref.clone(),
            object: dreamvm_port::PortDownObject::Handle(port.clone()),
            reason: OwnedTerm::portable_atom(reason_atom.clone()),
        });

        let CrossSchedSignal::PortMonitorDown(carrier) = signal else {
            panic!("retry restoration must preserve the typed port-DOWN carrier")
        };
        let (target, restored_ref, object, reason) = carrier.into_parts();
        assert_eq!(target, observer);
        assert_eq!(restored_ref, mref);
        assert_eq!(
            object,
            dreamvm_resources::CrossSchedPortMonitorObject::Handle(port.clone())
        );
        assert_eq!(reason.as_portable_atom(), Some(&reason_atom));

        // The process owner fanout enters the original arrival producer before
        // the Port-DOWN fence releases. Its mailbox word is not installed yet.
        let process_owner = scheduler.test_admit_resident(SpawnOpts::default());
        let process_ref = scheduler.vm_identity_domain().mint_ref([93, 0, 0]).unwrap();
        scheduler
            .kernel
            .with_resident_ops(|ops| ops.monitor(&observer, &process_owner, process_ref.clone()))
            .expect("the observer retains the actual process monitor origin");
        let recipe = dreamvm_process::ResidentSignalPublicationRecipe::down(
            process_ref.clone(),
            dreamvm_process::MonitorObject::Pid(process_owner.clone()),
            dreamvm_term::OwnedTermCohort::new(vec![OwnedTerm::portable_atom(Atom::known("boom"))])
                .unwrap(),
        )
        .unwrap();
        let delivery = scheduler
            .kernel
            .state()
            .prepare_resident_delivery_route(&observer)
            .unwrap()
            .unwrap()
            .prepare_signal_recipe(recipe)
            .unwrap_or_else(|_| panic!("the earlier process DOWN is admitted before Port DOWN"));
        assert!(
            scheduler
                .kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        assert!(scheduler.kernel.resident_has_staged_ingress(&observer));
        let signal = CrossSchedSignal::PortMonitorDown(
            dreamvm_resources::CrossSchedPortMonitorDown::new(target, restored_ref, object, reason),
        );
        let signal = scheduler
            .apply_selected_cross_sched_delivery(signal)
            .expect_err("the earlier process DOWN retains the original Port DOWN for retry");
        assert!(scheduler.kernel.drain_native_process_signals(&observer));
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging(&observer, None),
            crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        ));
        assert!(!scheduler.kernel.resident_has_staged_ingress(&observer));
        assert!(
            scheduler
                .apply_selected_cross_sched_delivery(signal)
                .expect("the live destination accepts the same restored source after its prefix")
                .is_none()
        );
        // Port DOWN installs its selected mailbox plan directly. Only the
        // preceding process DOWN needs the native signal-folding owner.
        assert_eq!(
            scheduler.test_with_resident(&observer, |process| {
                (
                    process.inbox.signal_len(),
                    process.resident_signal_fold_request().is_none(),
                )
            }),
            Some((0, true))
        );
        let messages = take_mailbox_messages(&mut scheduler, &observer);
        assert_eq!(messages.len(), 2);
        let erly_etf::Term::Tuple(process_fields) = &messages[0] else {
            panic!("the earlier process DOWN must retain its first mailbox position")
        };
        assert_eq!(
            process_fields[1],
            erly_etf::Term::Reference(process_ref.to_erly())
        );
        assert!(
            matches!(&process_fields[2], erly_etf::Term::Atom(atom) if atom.as_str() == "process")
        );
        assert_eq!(
            process_fields[3],
            erly_etf::Term::Pid(process_owner.to_erly())
        );
        let erly_etf::Term::Tuple(fields) = &messages[1] else {
            panic!("port DOWN publication must produce one tuple")
        };
        assert_eq!(fields.len(), 5);
        assert!(matches!(&fields[0], erly_etf::Term::Atom(atom) if atom.as_str() == "DOWN"));
        assert_eq!(fields[1], erly_etf::Term::Reference(mref.to_erly()));
        assert!(matches!(&fields[2], erly_etf::Term::Atom(atom) if atom.as_str() == "port"));
        assert_eq!(fields[3], erly_etf::Term::Port(port.to_erly()));
        assert!(matches!(&fields[4], erly_etf::Term::Atom(atom) if atom == &reason_atom));
    }

    #[test]
    fn absent_native_targets_publish_caught_undef_and_cancel_without_admission() {
        for target in 0..3 {
            for cancelled in [false, true] {
                let mut scheduler = scheduler();
                scheduler.set_boot_mode(dreamvm_config::BootMode::Embedded);
                let (reply, mut receiver) = native_reply(&mut scheduler);
                let route = crate::io::ApplyResultRoute::Native {
                    pending: crate::io::SelectedNativeApplyResult::awaiting(reply),
                };
                match target {
                    0 => scheduler.admit_selected_apply_mfa(
                        crate::task::PreparedResidentFiberEval {
                            module: Atom::known("absent_native_target"),
                            function: Atom::known("absent"),
                            deadline_ms: u64::MAX,
                            arguments: Vec::new(),
                        },
                        route,
                        false,
                    ),
                    1 => scheduler.continue_selected_native_apply_fun(
                        dreamvm_node_substrate::SelectedNativeApplyFunTarget::Invalid,
                        Vec::new(),
                        route,
                        false,
                    ),
                    _ => scheduler.continue_selected_native_apply_fun(
                        dreamvm_node_substrate::SelectedNativeApplyFunTarget::External {
                            module: Atom::known("absent_native_target"),
                            function: Atom::known("absent"),
                            arity: 0,
                        },
                        Vec::new(),
                        route,
                        false,
                    ),
                }
                // Neither semantic rejection nor cancellation admits a runner
                // or invents a result-route key for an absent target.
                assert!(scheduler.io.apply_result_routes.is_empty());
                if cancelled {
                    drop(receiver);
                    for _ in 0..8 {
                        scheduler.drive_pending_selected_apply_mfa();
                        scheduler.drive_pending_selected_native_apply_fun();
                    }
                } else {
                    for _ in 0..8 {
                        scheduler.drive_pending_selected_apply_mfa();
                        scheduler.drive_pending_selected_native_apply_fun();
                    }
                    assert_eq!(
                        receiver
                            .try_recv()
                            .expect("the unresolved callback replies once"),
                        erly_etf::Term::Tuple(vec![
                            erly_etf::Term::Atom(Atom::known("EXIT")),
                            erly_etf::Term::Atom(Atom::known("undef")),
                        ])
                    );
                }
                assert!(scheduler.io.pending_selected_apply_mfa.is_none());
                assert!(scheduler.io.pending_selected_native_apply_fun.is_none());
                assert!(scheduler.io.apply_result_routes.is_empty());
            }
        }
    }

    // Owning result-FIFO law, not a BEAM callback-producer test. Real
    // residents and reply channels enter the original encoding continuation;
    // only production drain_host_ops may advance it or arm its retry wake.
    #[tokio::test(flavor = "current_thread")]
    async fn native_multislice_result_drain_wakes_and_preserves_fifo() {
        let mut scheduler = scheduler();
        let first = scheduler.test_admit_resident(SpawnOpts::default());
        let second = scheduler.test_admit_resident(SpawnOpts::default());
        let first_key = scheduler.apply_result_route_key(&first).unwrap();
        let second_key = scheduler.apply_result_route_key(&second).unwrap();
        let (first_reply, mut first_receiver) = native_reply(&mut scheduler);
        let (second_reply, mut second_receiver) = native_reply(&mut scheduler);
        let notify = Arc::clone(&scheduler.io.sched_inbox_notify);

        // native_reply has already taken the genuine one-shot sender. Drain
        // its now-unclaimed request carriers before installing our result FIFO.
        // No retry sleeper exists yet: these carriers cannot admit a callback.
        scheduler.drain_host_ops();
        assert!(scheduler.io.pending_selected_apply_mfa.is_none());
        assert!(scheduler.io.pending_selected_native_apply_fun.is_none());
        assert!(scheduler.io.native_apply_pending.lock().unwrap().is_empty());
        assert!(scheduler.io.apply_result_routes.is_empty());
        // Consume any coalesced request-arrival permit. This is not the retry
        // wake tested below; setup must leave neither a permit nor a sleeper.
        for _ in 0..4 {
            if tokio::time::timeout(std::time::Duration::from_millis(1), notify.notified())
                .await
                .is_err()
            {
                break;
            }
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(1), notify.notified(),)
                .await
                .is_err(),
            "setup left an unexpected notification source"
        );

        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let mut list = builder.nil()?;
            for index in (0..1024).rev() {
                let value = builder.small(10_000 + index)?;
                let pair = builder.tuple(&[value, value])?;
                list = builder.cons(pair, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            scheduler.kernel.state().term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| scheduler.atom_table().intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        let mut pending = crate::io::SelectedNativeApplyResult::awaiting(first_reply);
        pending.state = Some(crate::io::SelectedNativeApplyResultState::Encoding {
            kind: crate::io::SelectedNativeApplyResultKind::Return,
            session: SelectedOwnedEtfEncodeSession::new(source),
        });
        scheduler.enqueue_selected_native_apply_result(first_key, pending, false);
        let mut suffix = crate::io::SelectedNativeApplyResult::awaiting(second_reply);
        suffix.state = Some(crate::io::SelectedNativeApplyResultState::Encoding {
            kind: crate::io::SelectedNativeApplyResultKind::Return,
            session: SelectedOwnedEtfEncodeSession::new(OwnedTerm::portable_atom(Atom::known(
                "fifo_suffix",
            ))),
        });
        scheduler.enqueue_selected_native_apply_result(second_key, suffix, false);

        let mut pending_head_passes = 0;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            // Exact work-stack growth can request capacity once per nesting
            // level, independently of the 64-unit semantic slices. Bound both
            // kinds of progress for the full original 1024-element graph.
            for _ in 0..(8 * (1024 + 1)) {
                scheduler.drain_host_ops();
                match scheduler.io.pending_selected_native_apply_result_head {
                    Some(key) if key == first_key => {
                        pending_head_passes += 1;
                        assert!(matches!(first_receiver.try_recv(),
                            Err(dreamvm_node_substrate::NativeCallbackTryRecvError::Empty)));
                        assert!(matches!(second_receiver.try_recv(),
                            Err(dreamvm_node_substrate::NativeCallbackTryRecvError::Empty)),
                            "the suffix cannot overtake the pending original head");
                        let Some(crate::io::ApplyResultRoute::Native { pending }) =
                            scheduler.io.apply_result_routes.get(&first_key)
                        else { panic!("the original encoding head remains installed") };
                        assert_eq!(pending.pending_next, Some(second_key));
                    }
                    Some(key) => assert_eq!(key, second_key),
                    None => return,
                }
                // No run_one polling or direct continuation-helper call can
                // make progress while this real runtime awaits its retry.
                notify.notified().await;
            }
            panic!("the bounded scalar graph exceeded its result-FIFO budget after {pending_head_passes} pending head passes");
        }).await.expect("production drain must wake and finish the retained FIFO");
        assert!(
            pending_head_passes >= 2,
            "the actual encoder needed multiple slices"
        );
        let output = first_receiver.try_recv().unwrap();
        let mut remaining = &output;
        let mut index = 0;
        // LIST_EXT segments may end in another list segment. Check the full
        // proper-list value without requiring one particular wire segmentation.
        loop {
            match remaining {
                erly_etf::Term::List { elements, tail } => {
                    for pair in elements {
                        assert!(index < 1024, "the original result has no extra entries");
                        let value = erly_etf::Term::Integer(10_000 + index);
                        assert_eq!(pair, &erly_etf::Term::Tuple(vec![value.clone(), value]));
                        index += 1;
                    }
                    remaining = tail.as_ref();
                }
                erly_etf::Term::Nil => break,
                _ => panic!("the original result is a proper list"),
            }
        }
        assert_eq!(index, 1024);
        assert_eq!(
            second_receiver.try_recv().unwrap(),
            erly_etf::Term::Atom(Atom::known("fifo_suffix"))
        );
        assert!(matches!(
            first_receiver.try_recv(),
            Err(dreamvm_node_substrate::NativeCallbackTryRecvError::Closed)
        ));
        assert!(matches!(
            second_receiver.try_recv(),
            Err(dreamvm_node_substrate::NativeCallbackTryRecvError::Closed)
        ));
        assert!(scheduler.io.apply_result_routes.is_empty());
        assert!(
            scheduler
                .io
                .pending_selected_native_apply_result_head
                .is_none()
        );
        assert!(
            scheduler
                .io
                .pending_selected_native_apply_result_tail
                .is_none()
        );
        scheduler
            .kernel
            .test_shutdown_residents_contained()
            .unwrap();
        assert!(!scheduler.kernel.contains_resident(&first));
        assert!(!scheduler.kernel.contains_resident(&second));
    }

    #[test]
    fn native_route_encodes_selected_return_and_caught_exception_once() {
        for exceptional in [false, true] {
            let mut scheduler = scheduler();
            let transient = scheduler.test_admit_resident(SpawnOpts::default());
            let mut receiver = scheduler
                .native_callback_handle()
                .request(Atom::known("unused"), Atom::known("unused"), Vec::new())
                .expect("the fixture deposits one native reply");
            let reply = scheduler
                .io
                .native_apply_pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&0)
                .expect("the fixture owns the first native reply token");
            register_route(
                &mut scheduler,
                &transient,
                crate::io::ApplyResultRoute::Native {
                    pending: crate::io::SelectedNativeApplyResult::awaiting(reply),
                },
            );

            if exceptional {
                assert!(scheduler.route_transient_apply_exception(
                    &transient,
                    ExceptionClass::Error,
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                ));
            } else {
                scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());
            }

            for _ in 0..8 {
                if scheduler
                    .drive_one_pending_selected_native_apply_result()
                    .is_none()
                {
                    break;
                }
            }
            let result = receiver
                .try_recv()
                .expect("the selected result publishes once");
            if exceptional {
                assert_eq!(
                    result,
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(Atom::known("EXIT")),
                        erly_etf::Term::Nil,
                    ])
                );
            } else {
                assert_eq!(result, erly_etf::Term::Nil);
            }
            assert!(!scheduler.route_transient_apply_exception(
                &transient,
                ExceptionClass::Error,
                OwnedTerm::portable_nil(),
                OwnedTerm::portable_nil(),
                OwnedTerm::portable_nil(),
            ));
        }
    }

    #[test]
    fn duplicate_and_awaiting_failure_preserve_the_native_fifo_suffix() {
        let mut scheduler = scheduler();
        let first = scheduler.test_admit_resident(SpawnOpts::default());
        let second = scheduler.test_admit_resident(SpawnOpts::default());
        let failed = scheduler.test_admit_resident(SpawnOpts::default());
        let first_key = scheduler
            .apply_result_route_key(&first)
            .expect("the first transient belongs to this scheduler");
        let second_key = scheduler
            .apply_result_route_key(&second)
            .expect("the second transient belongs to this scheduler");
        let failed_key = scheduler
            .apply_result_route_key(&failed)
            .expect("the failed transient belongs to this scheduler");
        let (first_reply, mut first_receiver) = native_reply(&mut scheduler);
        let (second_reply, mut second_receiver) = native_reply(&mut scheduler);
        let (failed_reply, mut failed_receiver) = native_reply(&mut scheduler);
        register_route(
            &mut scheduler,
            &first,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(first_reply),
            },
        );
        register_route(
            &mut scheduler,
            &second,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(second_reply),
            },
        );
        register_route(
            &mut scheduler,
            &failed,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(failed_reply),
            },
        );

        scheduler.route_transient_apply_result(
            &first,
            OwnedTerm::portable_atom(Atom::known("first_result")),
        );
        scheduler.route_transient_apply_result(
            &second,
            OwnedTerm::portable_atom(Atom::known("second_result")),
        );
        scheduler.route_transient_apply_result(
            &first,
            OwnedTerm::portable_atom(Atom::known("duplicate_return")),
        );
        assert!(scheduler.route_transient_apply_exception(
            &second,
            ExceptionClass::Error,
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_atom(Atom::known("duplicate_exception")),
        ));
        let failed_route = scheduler
            .io
            .apply_result_routes
            .remove(&failed_key)
            .expect("the unlinked awaiting failure route remains installed");
        scheduler.fail_selected_apply_result_route(failed_route);

        assert_eq!(
            scheduler.io.pending_selected_native_apply_result_head,
            Some(first_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_native_apply_result_tail,
            Some(second_key)
        );
        let Some(crate::io::ApplyResultRoute::Native { pending }) =
            scheduler.io.apply_result_routes.get(&first_key)
        else {
            panic!("the first encoding route remains installed")
        };
        assert_eq!(pending.pending_next, Some(second_key));
        assert!(scheduler.io.apply_result_routes.contains_key(&second_key));
        assert!(matches!(
            failed_receiver.try_recv(),
            Err(dreamvm_node_substrate::NativeCallbackTryRecvError::Closed)
        ));

        for _ in 0..16 {
            if scheduler
                .drive_one_pending_selected_native_apply_result()
                .is_none()
            {
                break;
            }
        }
        assert_eq!(
            first_receiver
                .try_recv()
                .expect("the first result publishes"),
            erly_etf::Term::Atom(Atom::known("first_result"))
        );
        assert_eq!(
            second_receiver
                .try_recv()
                .expect("the FIFO suffix publishes"),
            erly_etf::Term::Atom(Atom::known("second_result"))
        );
        assert_eq!(scheduler.io.pending_selected_native_apply_result_head, None);
        assert_eq!(scheduler.io.pending_selected_native_apply_result_tail, None);
    }

    #[test]
    fn selected_native_capacity_failure_settles_head_and_drains_fifo_suffix() {
        let mut scheduler = scheduler();
        let first = scheduler.test_admit_resident(SpawnOpts::default());
        let second = scheduler.test_admit_resident(SpawnOpts::default());
        let first_key = scheduler
            .apply_result_route_key(&first)
            .expect("the first transient belongs to this scheduler");
        let second_key = scheduler
            .apply_result_route_key(&second)
            .expect("the second transient belongs to this scheduler");
        let (first_reply, mut first_receiver) = native_reply(&mut scheduler);
        let (second_reply, mut second_receiver) = native_reply(&mut scheduler);
        register_route(
            &mut scheduler,
            &first,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(first_reply),
            },
        );
        register_route(
            &mut scheduler,
            &second,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(second_reply),
            },
        );
        scheduler.route_transient_apply_result(
            &first,
            OwnedTerm::portable_atom(Atom::known("capacity_head")),
        );
        scheduler.route_transient_apply_result(
            &second,
            OwnedTerm::portable_atom(Atom::known("live_suffix")),
        );

        scheduler.io.selected_native_apply_capacity_fault = true;
        assert!(matches!(
            scheduler.drive_one_pending_selected_native_apply_result(),
            Some(SelectedNativeApplySettlement::Settled)
        ));
        assert!(matches!(
            first_receiver.try_recv(),
            Err(
                dreamvm_node_substrate::NativeCallbackTryRecvError::Projection(
                    dreamvm_node_substrate::NativeCallbackProjectionError::EncodingCapacity(
                        dreamvm_term::OwnedTermVisitCursorCapacityRejection::Storage
                    )
                )
            )
        ));
        assert_eq!(
            scheduler.io.pending_selected_native_apply_result_head,
            Some(second_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_native_apply_result_tail,
            Some(second_key)
        );
        assert!(!scheduler.io.apply_result_routes.contains_key(&first_key));

        for _ in 0..4 {
            if scheduler
                .drive_one_pending_selected_native_apply_result()
                .is_none()
            {
                break;
            }
        }
        assert_eq!(
            second_receiver
                .try_recv()
                .expect("the suffix remains live after terminal head capacity failure"),
            erly_etf::Term::Atom(Atom::known("live_suffix"))
        );
        assert_eq!(scheduler.io.pending_selected_native_apply_result_head, None);
        assert_eq!(scheduler.io.pending_selected_native_apply_result_tail, None);
    }

    #[test]
    fn selected_fiber_eval_clears_wake_and_delivers_owned_return_once() {
        let mut scheduler = scheduler();
        let fiber = scheduler.test_admit_resident(SpawnOpts::default());
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        let wake = scheduler
            .vm_identity_domain()
            .mint_ref([41, 0, 0])
            .expect("the selected VM mints one wake reference");
        scheduler
            .test_with_resident_mut_preserving_membership(&fiber, |process| {
                process.set_fiber_park(FiberPark::EvalPending {
                    runner: Some(transient.clone()),
                    deadline_ms: u64::MAX,
                });
                process.set_fiber_wake_timer(wake);
            })
            .expect("the selected fiber remains resident");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::FiberEval {
                fiber: fiber.clone(),
            },
        );

        scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());
        scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());

        scheduler
            .test_with_resident(&fiber, |process| {
                assert!(matches!(
                    process.fiber_park(),
                    Some(FiberPark::Deliver(FiberDeliver::EvalReturn(_)))
                ));
                assert!(process.fiber_wake_timer().is_none());
            })
            .expect("the selected fiber remains resident");
    }

    #[test]
    fn selected_fiber_eval_delivers_owned_exception_once() {
        let mut scheduler = scheduler();
        let fiber = scheduler.test_admit_resident(SpawnOpts::default());
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler
            .test_with_resident_mut_preserving_membership(&fiber, |process| {
                process.set_fiber_park(FiberPark::EvalPending {
                    runner: Some(transient.clone()),
                    deadline_ms: u64::MAX,
                });
            })
            .expect("the selected fiber remains resident");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::FiberEval {
                fiber: fiber.clone(),
            },
        );

        assert!(scheduler.route_transient_apply_exception(
            &transient,
            ExceptionClass::Error,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("byebye")),
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_nil(),
        ));
        assert!(!scheduler.route_transient_apply_exception(
            &transient,
            ExceptionClass::Error,
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_nil(),
        ));
        scheduler
            .test_with_resident(&fiber, |process| {
                assert!(matches!(
                    process.fiber_park(),
                    Some(FiberPark::Deliver(FiberDeliver::EvalRaised {
                        class: ExceptionClass::Error,
                        ..
                    }))
                ));
            })
            .expect("the selected fiber remains resident");
    }

    #[test]
    fn selected_fiber_eval_unavailable_reaches_the_public_resume_once() {
        let mut scheduler = scheduler();
        let fiber = scheduler.test_admit_resident(SpawnOpts::default());
        let wake = scheduler
            .vm_identity_domain()
            .mint_ref([42, 0, 0])
            .expect("the selected VM mints one wake reference");
        scheduler
            .test_with_resident_mut_preserving_membership(&fiber, |process| {
                process.set_fiber_park(FiberPark::EvalPending {
                    runner: None,
                    deadline_ms: u64::MAX,
                });
                process.set_fiber_wake_timer(wake);
            })
            .expect("the selected fiber remains resident");

        scheduler.fail_selected_fiber_eval(fiber.clone());

        assert!(matches!(
            scheduler.resolve_fiber_wake(&fiber),
            Some(Resume::EvalUnavailable)
        ));
        assert!(matches!(
            scheduler.resolve_fiber_wake(&fiber),
            Some(Resume::Start)
        ));
        scheduler
            .test_with_resident(&fiber, |process| {
                assert!(process.fiber_wake_timer().is_none());
            })
            .expect("the selected fiber remains resident");
    }

    #[test]
    fn selected_eval_alias_publishes_each_typed_terminal_once() {
        for terminal in ["return", "raise", "system_limit"] {
            let mut scheduler = scheduler();
            let transient = scheduler.test_admit_resident(SpawnOpts::default());
            let alias = scheduler
                .vm_identity_domain()
                .mint_ref([42, 0, 0])
                .expect("the selected VM mints one eval alias");
            let alias_key = scheduler
                .local_ref_registry_key(&alias)
                .expect("the eval alias belongs to the selected VM");
            let (completion_tx, completion_rx) = std::sync::mpsc::channel();
            assert!(scheduler.kernel.state_mut().insert_channel_alias(
                alias.clone(),
                dreamvm_process::CompletionSender::new_eval(move |completion| {
                    let _ = completion_tx.send(completion);
                }),
            ));
            assert!(
                scheduler
                    .io
                    .eval_runners
                    .insert(alias_key.clone(), transient.clone())
                    .is_none()
            );
            register_route(
                &mut scheduler,
                &transient,
                crate::io::ApplyResultRoute::EvalAlias {
                    alias: alias.clone(),
                },
            );

            match terminal {
                "return" => {
                    scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil())
                }
                "raise" => assert!(scheduler.route_transient_apply_exception(
                    &transient,
                    ExceptionClass::Error,
                    OwnedTerm::portable_atom(Atom::known("badarg")),
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                )),
                "system_limit" => {
                    let key = scheduler
                        .apply_result_route_key(&transient)
                        .expect("the transient remains local");
                    let route = scheduler
                        .io
                        .apply_result_routes
                        .remove(&key)
                        .expect("the terminal route is live");
                    scheduler.fail_selected_apply_result_route(route);
                }
                _ => unreachable!(),
            }

            let completion = completion_rx
                .try_recv()
                .expect("one typed completion is published");
            assert!(matches!(
                (terminal, completion),
                ("return", dreamvm_process::SelectedEvalCompletion::Return(_))
                    | (
                        "raise",
                        dreamvm_process::SelectedEvalCompletion::Raise {
                            class: ExceptionClass::Error,
                            ..
                        }
                    )
                    | (
                        "system_limit",
                        dreamvm_process::SelectedEvalCompletion::SystemLimit
                    )
            ));
            assert!(!scheduler.io.eval_runners.contains_key(&alias_key));
            assert!(
                scheduler
                    .kernel
                    .state_mut()
                    .take_channel_alias(&alias)
                    .is_none()
            );
        }
    }

    #[test]
    fn selected_eval_predrain_cancel_retires_the_exact_unsealed_source() {
        let mut scheduler = scheduler();
        let alias = scheduler
            .vm_identity_domain()
            .mint_ref([43, 0, 0])
            .expect("the selected VM mints one eval alias");
        let (completion_tx, _completion_rx) = std::sync::mpsc::channel();
        scheduler.kernel.restore_pending_eval(
            alias.clone(),
            dreamvm_process::CompletionSender::new_eval(move |completion| {
                let _ = completion_tx.send(completion);
            }),
        );
        let drops = Arc::new(AtomicUsize::new(0));
        scheduler.kernel.accept_selected_off_vm_eval(
            alias.clone(),
            Atom::known("erlang"),
            Atom::known("identity"),
            vec![dreamvm_nif::EncodeSource::from_owned(DropEncode(
                Arc::clone(&drops),
            ))],
        );
        scheduler.kernel.cancel_pending_eval(&alias);

        assert!(scheduler.kernel.drive_selected_off_vm_eval().is_none());
        assert!(!scheduler.kernel.selected_off_vm_eval_pending());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn selected_eval_admission_rejection_restores_sender_and_built_arguments() {
        let mut scheduler = scheduler();
        let alias = scheduler
            .vm_identity_domain()
            .mint_ref([44, 0, 0])
            .expect("the selected VM mints one eval alias");
        let (completion_tx, _completion_rx) = std::sync::mpsc::channel();
        assert!(scheduler.kernel.state_mut().insert_channel_alias(
            alias.clone(),
            dreamvm_process::CompletionSender::new_eval(move |completion| {
                let _ = completion_tx.send(completion);
            }),
        ));
        scheduler.restore_selected_off_vm_eval_after_admission(
            crate::process_kernel::PreparedSelectedOffVmEval {
                alias: alias.clone(),
                module: Atom::known("erlang"),
                function: Atom::known("identity"),
                arguments: vec![OwnedTerm::portable_small(17).expect("portable argument")],
                undef_stacktrace: None,
            },
        );

        assert!(
            scheduler
                .kernel
                .state_mut()
                .take_channel_alias(&alias)
                .is_none()
        );
        assert_eq!(scheduler.kernel.off_vm_eval_pending_count(), 1);
        assert!(scheduler.kernel.selected_off_vm_eval_pending());
        let restored = scheduler
            .kernel
            .drive_selected_off_vm_eval()
            .expect("the restored built request returns without re-encoding");
        assert_eq!(restored.alias, alias);
        assert_eq!(restored.arguments.len(), 1);
        assert!(restored.undef_stacktrace.is_none());
    }
}

#[cfg(test)]
mod resident_locality_tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn node_down_captures_only_original_connection_spawn_requests() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let requester = scheduler.test_admit_resident(SpawnOpts::default());
        let node = NodeName::parse("replaced@host").unwrap();
        let connect = || {
            scheduler
                .vm_identity_domain()
                .prepare_node_entry(node.as_atom().clone())
                .unwrap()
                .commit_pending()
                .publish_connection(1, dreamvm_term::VmNodeVisibility::Visible)
                .unwrap()
        };
        let original = connect();
        let replacement = connect();
        let replacement_epoch = replacement.epoch();
        let old_ref = scheduler
            .vm_identity_domain()
            .mint_ref([714, 0, 0])
            .unwrap();
        let new_ref = scheduler
            .vm_identity_domain()
            .mint_ref([715, 0, 0])
            .unwrap();
        let cold_ref = scheduler
            .vm_identity_domain()
            .mint_ref([716, 0, 0])
            .unwrap();
        scheduler
            .test_with_resident_mut_preserving_membership(&requester, |process| {
                for (request_ref, connection_epoch) in [
                    (old_ref.clone(), Some(original.epoch())),
                    (new_ref.clone(), Some(replacement.epoch())),
                    (cold_ref.clone(), None),
                ] {
                    process.rare_mut().dist_spawn_reply_state.insert(
                        request_ref,
                        dreamvm_process::DistSpawnReplyState {
                            peer_node: node.clone(),
                            connection_epoch,
                            reply_tag: OwnedTerm::portable_atom(Atom::known("spawn_reply")),
                            no_smsg: true,
                            no_emsg: false,
                            link: false,
                            monitor: true,
                            monitor_tag: None,
                        },
                    );
                }
            })
            .unwrap();
        let epoch = original.epoch();
        drop(replacement);
        assert!(
            scheduler
                .vm_identity_domain()
                .connected_node_epoch(node.as_atom())
                .is_none()
        );
        let pending = scheduler
            .prepare_selected_nodedown_fanout(
                node,
                dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
                false,
                false,
                true,
                Some(&epoch),
            )
            .unwrap();
        assert_eq!(pending.pending_spawn_replies.len(), 1);
        assert_eq!(pending.pending_spawn_replies[0].request_ref, old_ref);
        assert_eq!(
            scheduler.test_with_resident(&requester, |process| process
                .rare_opt()
                .unwrap()
                .dist_spawn_reply_state
                .len()),
            Some(3)
        );
        assert_ne!(epoch, replacement_epoch);
    }

    #[test]
    fn completed_node_down_releases_fifo_before_later_spawn_reply() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let requester = scheduler.test_admit_resident(SpawnOpts::default());
        let node = NodeName::parse("reconnected@host").unwrap();
        let request_ref = scheduler
            .vm_identity_domain()
            .mint_ref([713, 0, 0])
            .unwrap();
        let cause = dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed;
        let pending = scheduler
            .prepare_selected_nodedown_fanout(node.clone(), cause, false, false, true, None)
            .unwrap();
        scheduler.io.pending_selected_nodedown = Some(pending);
        scheduler
            .test_with_resident_mut_preserving_membership(&requester, |process| {
                process.rare_mut().dist_spawn_reply_state.insert(
                    request_ref.clone(),
                    dreamvm_process::DistSpawnReplyState {
                        peer_node: node.clone(),
                        connection_epoch: None,
                        reply_tag: OwnedTerm::portable_atom(Atom::known("spawn_reply")),
                        no_smsg: true,
                        no_emsg: false,
                        link: false,
                        monitor: true,
                        monitor_tag: None,
                    },
                );
            })
            .unwrap();
        let inbox = scheduler.dist_inbox_sender();
        inbox.push(DistEvent::NodeDown {
            node,
            connection_epoch: None,
            cause,
            is_hidden: false,
            notify_node_observers: false,
            link_pairs: Vec::new(),
            local_monitors: Vec::new(),
        });
        inbox.push(DistEvent::SpawnReply {
            to: requester.clone(),
            request_id: request_ref.clone(),
            ok: false,
            pid: requester.clone(),
            error_reason: "noconnection".to_owned(),
            link: false,
            monitor: false,
            trace_token: None,
        });
        scheduler.drain_dist_inbox();
        assert!(scheduler.io.pending_selected_nodedown.is_none());
        assert!(
            matches!(scheduler.io.dist_inbox_rx.take_front(), Some(DistEvent::SpawnReply { request_id, .. }) if request_id == request_ref)
        );
        assert_eq!(
            scheduler.test_with_resident(&requester, |process| process
                .rare_opt()
                .unwrap()
                .dist_spawn_reply_state
                .contains_key(&request_ref)),
            Some(true)
        );
    }

    #[test]
    fn caught_activation_wake_failure_cancels_only_nonreturned_sidecars() {
        assert!(!module_activation_wake_requires_cancel(
            true,
            ResumeContextTerminal::Returned,
        ));
        for terminal in [
            ResumeContextTerminal::Unattempted,
            ResumeContextTerminal::Failed,
            ResumeContextTerminal::Raised,
        ] {
            assert!(module_activation_wake_requires_cancel(true, terminal));
        }
        assert!(!module_activation_wake_requires_cancel(
            false,
            ResumeContextTerminal::Failed,
        ));
    }

    #[test]
    fn beam_scheduler_rejects_stale_generation_resident_effects() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let retired = scheduler.test_admit_resident(SpawnOpts::default());
        let retired_generation = scheduler
            .test_resident_generation(&retired)
            .expect("the retired resident has one current generation");
        scheduler.terminate_process(&retired, ExitReason::Kill);
        let replacement = scheduler.test_admit_resident(SpawnOpts::default());
        let replacement_generation = scheduler
            .test_resident_generation(&replacement)
            .expect("the replacement has one current generation");
        assert_ne!(retired_generation, replacement_generation);
        let peer = scheduler.test_admit_resident(SpawnOpts::default());
        let (link_ack, link_result) = ProcessEffectAck::channel();

        for op in [
            ResidentHostOp::SendSource {
                dest: SendDest::LocalPid(peer.clone()),
                source: dreamvm_node_substrate::SelectedHostSendSource::from_etf(
                    &erly_etf::Term::Atom(Atom::known("stale_send")),
                    scheduler.vm_identity_domain(),
                )
                .expect("canonical stale-effect source"),
            },
            ResidentHostOp::Link {
                to: peer.clone(),
                deferred: false,
                ack: Some(link_ack),
            },
        ] {
            scheduler.apply_host_op(HostOp::Resident {
                subject: replacement.clone(),
                generation: retired_generation,
                op: Box::new(op),
            });
        }

        assert!(scheduler.test_with_resident_ops(|residents| { residents.is_alive(&replacement) }));
        assert!(
            scheduler
                .test_with_resident(&peer, |process| process.inbox.message_is_empty())
                .unwrap_or(false),
            "a stale send cannot reach the replacement generation"
        );
        assert!(matches!(
            link_result.blocking_recv().expect("stale link completes"),
            Err(ProcessEffectError::ProcessGone)
        ));
        assert!(
            scheduler
                .test_with_resident(&replacement, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&peer))
                })
                .unwrap_or(false)
        );
    }

    #[test]
    fn spawn_intent_drain_reaches_both_private_publication_failpoints_before_queueing() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the direct pending-spawn drain runs on its Store home");
        let module = scheduler.atom_table().intern("erlang").unwrap();
        let function = scheduler.atom_table().intern("node").unwrap();
        let child = scheduler
            .test_admit_pending_beam(
                SpawnOpts {
                    priority: Some(dreamvm_process::ProcessPriority::Max),
                    ..SpawnOpts::default()
                },
                dreamvm_process::SpawnIntent::Mfa {
                    module,
                    function,
                    args: Vec::new(),
                },
            )
            .expect("pending child admission");
        let observations = Rc::new(RefCell::new(Vec::new()));
        let captured = Rc::clone(&observations);
        let expected = child.clone();
        let probe = arm_pending_spawn_activation_probe(move |point, pid, status| {
            assert_eq!(pid, &expected);
            captured.borrow_mut().push((point, status));
        });

        scheduler.drain_spawn_intents();
        drop(probe);

        assert_eq!(
            observations.borrow().as_slice(),
            &[
                (
                    PendingSpawnActivationFailpoint::AfterPrivateSeat,
                    ProcessStatus::Runnable,
                ),
                (
                    PendingSpawnActivationFailpoint::AfterDirectoryActivation,
                    ProcessStatus::Runnable,
                ),
            ]
        );
        assert!(scheduler.has_task(&child));
        assert_eq!(
            scheduler.test_with_resident(&child, |process| {
                process.status == ProcessStatus::Runnable
            }),
            Some(true)
        );
    }

    #[test]
    fn pending_child_placement_capacity_failure_precedes_activation() {
        let primary = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let mut schedulers = crate::SchedulerSet::build(primary, 2).into_schedulers();
        let mut scheduler = schedulers.remove(1);
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the direct placement-failure drain runs on its Store home");
        let module = scheduler.atom_table().intern("erlang").unwrap();
        let function = scheduler.atom_table().intern("node").unwrap();
        let child = loop {
            let child = scheduler
                .test_admit_pending_beam(
                    SpawnOpts::default(),
                    dreamvm_process::SpawnIntent::Mfa {
                        module: module.clone(),
                        function: function.clone(),
                        args: Vec::new(),
                    },
                )
                .expect("pending child admission");
            if crate::home_index(&child, scheduler.vm_identity_domain(), 2) != Some(1) {
                break child;
            }
            scheduler.terminate_process(&child, ExitReason::Kill);
        };
        let failure = force_pending_placement_capacity_failure();

        scheduler.drain_spawn_intents();
        drop(failure);

        {
            assert!(scheduler.test_contains_resident(&child));
            assert!(!scheduler.has_task(&child));
            assert_eq!(scheduler.migration_override().get(&child), None);
            assert!(matches!(
                scheduler
                    .test_resolve_resident_route(&child)
                    .map(|route| route.state()),
                Ok(dreamvm_process::ResolvedPidRouteState::PendingSpawn { .. })
            ));
            assert_eq!(
                scheduler
                    .kernel
                    .pending_beam_intent_front()
                    .map(|(pid, _)| pid),
                Some(child.clone())
            );

            scheduler.drain_spawn_intents();
            assert!(scheduler.has_task(&child));
            assert!(matches!(
                scheduler
                    .test_resolve_resident_route(&child)
                    .map(|route| route.state()),
                Ok(dreamvm_process::ResolvedPidRouteState::Active { .. })
            ));
        }
    }

    #[test]
    fn pending_child_with_a_stale_placement_override_exits_without_wedging_its_pid_shard() {
        let primary = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let mut schedulers = crate::SchedulerSet::build(primary, 2).into_schedulers();
        let mut scheduler = schedulers.remove(1);
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the direct placement-refusal drain runs on its Store home");
        let module = scheduler.atom_table().intern("erlang").unwrap();
        let function = scheduler.atom_table().intern("node").unwrap();
        let child = loop {
            let child = scheduler
                .test_admit_pending_beam(
                    SpawnOpts::default(),
                    dreamvm_process::SpawnIntent::Mfa {
                        module: module.clone(),
                        function: function.clone(),
                        args: Vec::new(),
                    },
                )
                .expect("pending child admission");
            if crate::home_index(&child, scheduler.vm_identity_domain(), 2) != Some(1) {
                break child;
            }
            scheduler.terminate_process(&child, ExitReason::Kill);
        };
        scheduler
            .migration_override()
            .prepare_fresh_set(&child, 0)
            .expect("the override directory starts empty")
            .publish();

        scheduler.drain_spawn_intents();
        for _ in 0..8 {
            if !scheduler.test_contains_resident(&child) {
                break;
            }
            let _ = scheduler.run_one();
        }

        assert!(!scheduler.test_contains_resident(&child));
        assert!(!scheduler.has_task(&child));
    }

    /// A receive-traced owner refuses a second publication until its first
    /// traced arrival has been serviced. Native messages drained in the same
    /// pass must wait their turn, not take the scheduler down or be dropped.
    #[test]
    fn native_messages_wait_behind_a_receive_traced_owners_pending_terminal() {
        use dreamvm_trace::flags::TRACE_RECEIVE;
        use dreamvm_trace::registry::{
            SESSION_DEFAULT, SelectedTraceDestination, SelectedTraceeAssociation,
        };

        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .unwrap();
        let portable =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(portable))
            .unwrap();
        let receiver = scheduler.spawn_activated_module(
            module,
            crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_two").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut waiting = false;
        for _ in 0..32 {
            if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &receiver)
            {
                waiting = true;
                break;
            }
        }
        assert!(waiting, "the receiver parks before any message arrives");
        let tracer = scheduler.kernel.spawn_resident(SpawnOpts::default());
        {
            let vm = scheduler.vm_registries();
            let mut sessions = vm.trace_write();
            let reservation = sessions
                .reserve_selected_tracee(SESSION_DEFAULT, 1)
                .unwrap();
            sessions
                .publish_selected_tracee(
                    &reservation,
                    receiver.clone(),
                    dreamvm_trace::registry::SelectedTraceePublication::Set {
                        flags: TRACE_RECEIVE,
                        association: SelectedTraceeAssociation::Direct(
                            SelectedTraceDestination::Process(tracer),
                        ),
                    },
                )
                .unwrap();
        }
        for value in [1, 2] {
            scheduler.env.native_message_inbox.push(
                receiver.clone(),
                dreamvm_resources::OwnedMessageEnvelope::new(
                    OwnedTerm::portable_small(value).unwrap(),
                    dreamvm_resources::StagedToken::Preserve,
                    false,
                    dreamvm_resources::SelectedMessageFrom::Atom(Atom::known("system")),
                ),
            );
        }

        scheduler.deliver_async_io_messages();

        assert_eq!(
            scheduler.test_with_resident(&receiver, |process| {
                process.has_selected_receive_trace_holder()
            }),
            Some(true),
            "the first traced arrival owns the receiver's trace terminal"
        );
        assert_eq!(
            scheduler.io.pending_native_messages.len(),
            1,
            "the second message waits its turn instead of being refused"
        );
    }

    #[test]
    fn driver_terminal_fences_an_admitted_owner_grant_before_closed_publication() {
        use dreamvm_bif_inet::{ClassicBirthPlan, ClassicBirthRegistry, ClassicTcpFamily};
        use dreamvm_bif_traits::{
            BifArgAccessRejection, BifArgs, NativeCallBrand, RegionTermRefPairVisitor,
            RegionTermRefVisitor, TermScope, TermScopeBackend,
        };
        use dreamvm_gc::{ProcessHeap, ProcessTermScope};
        use dreamvm_resources::inet_control::{
            SelectedInetControlAck, SelectedInetControlError, SelectedInetControlGrant,
            SelectedInetControlProtocol, SelectedInetControlResult,
        };
        use dreamvm_term::ExecutionWord;
        struct ListenArguments<'scope, 'heap> {
            words: [ExecutionWord; 2],
            scope: std::cell::RefCell<&'scope mut ProcessTermScope<'heap>>,
        }
        impl TermScopeBackend for ListenArguments<'_, '_> {
            fn argument_count(&self) -> usize {
                self.words.len()
            }
            fn with_argument(
                &self,
                index: usize,
                visitor: &mut dyn RegionTermRefVisitor,
            ) -> Result<(), BifArgAccessRejection> {
                let word = *self
                    .words
                    .get(index)
                    .ok_or(BifArgAccessRejection::OutOfRange {
                        index,
                        len: self.words.len(),
                    })?;
                self.scope
                    .borrow_mut()
                    .with_term_ref(word, |value| visitor.visit(value))
                    .map_err(BifArgAccessRejection::Resident)
            }
            fn with_argument_pair(
                &self,
                left: usize,
                right: usize,
                visitor: &mut dyn RegionTermRefPairVisitor,
            ) -> Result<(), BifArgAccessRejection> {
                let get = |index| {
                    self.words
                        .get(index)
                        .copied()
                        .ok_or(BifArgAccessRejection::OutOfRange {
                            index,
                            len: self.words.len(),
                        })
                };
                self.scope
                    .borrow_mut()
                    .with_term_ref_pair(get(left)?, get(right)?, |left, right| {
                        visitor.visit(left, right)
                    })
                    .map_err(BifArgAccessRejection::Resident)
            }
            fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
                let word = *self
                    .words
                    .get(index)
                    .ok_or(BifArgAccessRejection::OutOfRange {
                        index,
                        len: self.words.len(),
                    })?;
                self.scope
                    .borrow_mut()
                    .with_term_ref(word, |value| {
                        value.bounded_structural_len(dreamvm_bif_traits::BIF_COST_LIST_CELL_LIMIT)
                    })
                    .map_err(BifArgAccessRejection::Resident)?
                    .map_err(BifArgAccessRejection::Projection)
            }
        }

        enum CloseCase {
            Terminal,
            DescriptorOnly,
            StalePreparation,
        }
        for case in [
            CloseCase::Terminal,
            CloseCase::DescriptorOnly,
            CloseCase::StalePreparation,
        ] {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let mut original = Scheduler::new(
                dreamvm_atom_table::AtomTable::default(),
                dreamvm_bif_erlang::BifTable::new(),
            )
            .unwrap();
            original.kernel.claim_resident_home().unwrap();
            let mut drive = original.drive_context();
            let scheduler = drive.scheduler_mut();
            let owner = scheduler.test_admit_resident(SpawnOpts::default());
            let target = scheduler.test_admit_resident(SpawnOpts::default());
            dreamvm_resources::async_bif::set_current_pid(owner.clone());
            let mut heap =
                ProcessHeap::new_in_term_domain(scheduler.kernel.state().term_domain_lease())
                    .unwrap();
            let plan = heap.with_term_scope(|mut scope| {
                let words = [scope.small(0).unwrap(), scope.nil()];
                let brand = NativeCallBrand::new();
                let arguments = ListenArguments {
                    words,
                    scope: std::cell::RefCell::new(&mut scope),
                };
                ClassicBirthPlan::tcp_listen(
                    BifArgs::from_scope(TermScope::from_backend(&brand, &arguments)),
                    ClassicTcpFamily::Inet,
                )
                .unwrap()
            });
            dreamvm_resources::async_bif::clear_current_pid();
            let route = plan.registry().clone();
            let mut admission = scheduler
                .io
                .port_table
                .prepare_classic_port_admission(
                    owner.clone(),
                    Arc::clone(&scheduler.env.inet_monitor_registry),
                    scheduler.socket_delivery_registry(),
                )
                .unwrap();
            let port = admission.port().clone();
            let domain = scheduler.vm_identity_domain().clone();
            match &route {
                ClassicBirthRegistry::Tcp(registry) => registry
                    .prepare_classic_locator(port.clone(), &domain)
                    .unwrap(),
                ClassicBirthRegistry::Udp(registry) => registry
                    .prepare_classic_locator(port.clone(), &domain)
                    .unwrap(),
            }
            // Only the host future runs here, outside table/resident/heap loans. This
            // is the actual already-admitted plan, not a BIF body blocking its home.
            let ready = tokio::runtime::Handle::current()
                .block_on(plan.start(port.clone(), admission.activity_source().clone()))
                .unwrap();
            scheduler
                .io
                .port_table
                .prepare_classic_port_resource(
                    &mut admission,
                    ready.resource(),
                    &route,
                    ready.backend_override(),
                    ready.tcp_runtime(),
                )
                .unwrap();
            let locator = scheduler
                .io
                .port_table
                .prepared_classic_port_locator(&admission)
                .unwrap();
            route
                .with_prepared_classic_locator_publication(&port, &domain, |credit| {
                    scheduler
                        .io
                        .port_table
                        .commit_prepared_classic_port_admission(&mut admission)
                        .unwrap();
                    credit.commit(locator);
                })
                .unwrap();
            admission.retire().unwrap();
            let resource = ready.resource().clone();
            ready.activate();

            let dreamvm_bif_inet::SelectedInetControlAdmission::Transfer(source) =
                dreamvm_bif_inet::admit_selected_inet_control(
                    resource.clone(),
                    SelectedInetControlProtocol::Tcp,
                    &owner,
                    &target,
                )
            else {
                panic!("the actual canonical socket admits its owner transfer");
            };
            let source = runtime.block_on(source.begin_quiesce()).unwrap();
            let source = source.pause_registry().unwrap();
            let link = scheduler
                .io
                .port_table
                .prepare_classic_owner_link_transfer(&port, &owner, &target)
                .unwrap();
            let (ack, wait) = SelectedInetControlAck::channel();
            let grant = SelectedInetControlGrant::new(source, ack).with_owner_link(Some(link));

            if matches!(case, CloseCase::StalePreparation) {
                let dreamvm_port::SelectedPortExitPreparation::Live(mut prepared) =
                    dreamvm_port::prepare_port_exit_owned(
                        port.clone(),
                        OwnedTerm::portable_atom(Atom::known("normal")),
                        &mut scheduler.io.port_table,
                    )
                    .unwrap_or_else(|_| panic!("admit original close preparation"))
                else {
                    panic!("same live driver");
                };
                prepared.prepare_broken_link(&owner);
                grant.commit(target.clone());
                assert_eq!(runtime.block_on(wait), SelectedInetControlResult::Ok);
                let prepared = match prepared.commit_driver(&owner) {
                    Err(prepared) => prepared,
                    Ok(_) => panic!("a stale prepared owner cannot commit terminal effects"),
                };
                drop(prepared.withdraw_original_reason());
                assert_eq!(scheduler.io.port_table.is_port_open(&port), Ok(true));
                assert_eq!(
                    scheduler.io.port_table.owner_snapshot(&port),
                    Ok(Some(target))
                );
                assert!(!resource.is_closed());
                assert!(
                    scheduler
                        .socket_delivery_registry()
                        .drain_where(|_| true)
                        .is_empty()
                );
                scheduler.apply_classic_driver_failure(
                    port,
                    Some(Atom::known("normal")),
                    false,
                    None,
                    None,
                );
                scheduler.drain_host_ops();
                assert!(resource.is_closed());
                continue;
            }
            let terminal = matches!(case, CloseCase::Terminal);
            // The same original closed notice is queued, but no mailbox admission
            // has acknowledged it. The target already owns a genuine grant.
            scheduler.apply_classic_driver_failure(
                port.clone(),
                terminal.then(|| Atom::known("normal")),
                true,
                None,
                None,
            );
            assert!(scheduler.kernel.selected_host_op_cutoff_active());
            grant.commit(target);
            assert_eq!(
                runtime.block_on(wait),
                if terminal {
                    SelectedInetControlResult::Error(SelectedInetControlError::Closed)
                } else {
                    SelectedInetControlResult::Ok
                },
                "only accepted Port termination fences the independently admitted target grant"
            );
            assert!(
                !resource.is_closed(),
                "physical retirement waits for the notice"
            );
            assert_eq!(scheduler.io.port_table.is_port_open(&port), Ok(!terminal));
            let registry = scheduler.socket_delivery_registry();
            let notices = registry.drain_where(|pid| pid == &owner);
            assert_eq!(notices.len(), 1);
            let socket_delivery::SocketMessage::ClosedNotice(receipt) = &notices[0].message else {
                panic!("the original pending closed source remains intact");
            };
            assert_eq!(receipt.owner(), &owner);
            assert!(!receipt.is_published());
            receipt.complete();
            drop(notices);
            scheduler.drain_host_ops();
            assert!(!scheduler.kernel.selected_host_op_cutoff_active());
            if !terminal {
                assert!(
                    !resource.is_closed(),
                    "descriptor-only notice does not retire the Port resource"
                );
                scheduler.apply_classic_driver_failure(
                    port,
                    Some(Atom::known("normal")),
                    false,
                    None,
                    None,
                );
                scheduler.drain_host_ops();
            }
            assert!(resource.is_closed());
        }
    }

    #[test]
    fn driver_failures_drain_only_on_the_ports_original_table_home() {
        let primary = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let mut schedulers = crate::SchedulerSet::build(primary, 2).into_schedulers();
        let mut sibling = schedulers.pop().expect("second scheduler");
        let mut primary = schedulers.pop().expect("first scheduler");
        for scheduler in [&mut primary, &mut sibling] {
            scheduler.kernel.claim_resident_home().unwrap();
        }
        let owner = primary.test_admit_resident(SpawnOpts::default());
        let port = sibling
            .io
            .port_table
            .register_ram_file(true, owner.clone())
            .unwrap();
        let home = sibling.io.port_table.original_home();
        let registry = sibling.socket_delivery_registry();
        // Only routing is under test here. The failure has no close or error
        // effects; real linked TCP effects use the committed BEAM differential.
        let notice = registry
            .prepare_driver_failure_notice(owner.clone(), port.clone(), home)
            .unwrap();
        notice.commit_driver_failure(None, false, false);
        primary.deliver_async_io_messages();
        let retained = registry.drain_where_with_driver_home(|_| false.into(), Some(home));
        assert_eq!(retained.len(), 1, "another Home leaves the original notice");
        drop(retained);

        let notice = registry
            .prepare_driver_failure_notice(owner, port, home)
            .unwrap();
        notice.commit_driver_failure(None, false, false);
        sibling.deliver_async_io_messages();
        assert!(
            registry
                .drain_where_with_driver_home(|_| false.into(), Some(home))
                .is_empty(),
            "the Port Home drains even when the controlling process is elsewhere"
        );
    }

    /// The process-group notification queue is VM-wide, so whichever scheduler
    /// drains first may hold an event for a subscriber homed on a sibling. It
    /// must reach that subscriber, not be consumed as if the pid were dead.
    #[test]
    fn pg_notification_drained_by_a_sibling_scheduler_reaches_its_subscriber() {
        use std::collections::VecDeque;
        use std::sync::Mutex;

        struct QueuedPg(Mutex<VecDeque<dreamvm_resources::pg_service::SelectedPgNotification>>);

        let primary = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let mut schedulers = crate::SchedulerSet::build(primary, 2).into_schedulers();
        let mut subscriber_home = schedulers.pop().expect("second scheduler");
        let mut drainer = schedulers.pop().expect("first scheduler");
        for scheduler in [&mut drainer, &mut subscriber_home] {
            scheduler
                .kernel
                .claim_resident_home()
                .expect("each direct drain runs on its Store home");
        }
        let subscriber = subscriber_home.test_admit_resident(SpawnOpts::default());
        let domain = subscriber_home.vm_identity_domain();
        let reference = domain.mint_ref([1, 2, 3]).expect("fresh reference");
        let payload = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            &erly_etf::Term::Atom(Atom::known("pg_event")),
            domain,
            dreamvm_etf::SelectedEtfTermBuildLimits::unlimited(),
        )
        .expect("scalar payload recipe");
        let queue = Arc::new(QueuedPg(Mutex::new(VecDeque::from([
            dreamvm_resources::pg_service::SelectedPgNotification {
                subscriber: subscriber.clone(),
                reference,
                payload,
            },
        ]))));
        drainer
            .env
            .vm_registries
            .services
            .install_pg(
                queue,
                |queue| queue.0.lock().unwrap().pop_front(),
                |queue, notification| queue.0.lock().unwrap().push_front(notification),
                |_, _| {},
            )
            .unwrap_or_else(|_| panic!("the VM has no process-group host yet"));

        drainer.deliver_async_io_messages();

        let mut delivered = None;
        for _ in 0..16 {
            let _ = subscriber_home.run_one();
            delivered = subscriber_home
                .test_take_mailbox_message(&subscriber)
                .expect("mailbox take");
            if delivered.is_some() {
                break;
            }
        }
        assert!(
            delivered.is_some(),
            "the subscriber's home scheduler receives the event"
        );
    }

    /// A published BEAM child remains pending-spawn work until its
    /// `SpawnIntent` becomes a task. A wake that arrives in that window must
    /// not classify the child as a lifecycle-only taskless process and answer
    /// frame introspection with the taskless fallback.
    #[test]
    fn created_spawn_intent_child_waits_for_task_before_introspection() {
        use dreamvm_resources::cross_sched::{
            IntrospectItems, ResidentIntrospectReplyAck, ResidentIntrospectResult,
        };
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll, Waker};

        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        scheduler
            .kernel
            .claim_resident_home()
            .expect("direct pending-child service runs on its final home thread");
        let module = scheduler.atom_table().intern("erlang").unwrap();
        let function = scheduler.atom_table().intern("node").unwrap();

        // The BEAM admission API publishes a lifecycle record and exact
        // pending execution before a Task exists.
        let child = scheduler
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module,
                    function,
                    args: Vec::new(),
                },
            )
            .expect("pending BEAM child admission");
        assert_eq!(
            scheduler.test_with_resident(&child, |process| {
                process.status == ProcessStatus::Created
            }),
            Some(true)
        );
        assert!(
            !scheduler.has_task(&child),
            "the Created child must remain pending before task installation"
        );

        let requester = scheduler.test_admit_resident(SpawnOpts::default());
        let (ack, mut wait) = ResidentIntrospectReplyAck::channel();
        let reply = scheduler
            .kernel
            .state()
            .prepare_resident_delivery_route(&requester)
            .expect("requester route prepares")
            .expect("requester remains live")
            .prepare_introspect_reply(ack)
            .expect("reply fence prepares");
        let request = scheduler
            .kernel
            .state()
            .prepare_resident_delivery_route(&child)
            .expect("pending child route prepares")
            .expect("pending child remains live")
            .prepare_introspect_request(IntrospectItems::CurrentFunction, reply, false)
            .expect("introspection request prepares");
        assert!(
            scheduler
                .kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, request)
                })
                .expect("request publication does not unwind")
        );
        let mut context = Context::from_waker(Waker::noop());
        scheduler.wake_for_signal(child.clone());

        scheduler.drain_resident_signal_wakeups();

        assert!(
            matches!(Pin::new(&mut wait).poll(&mut context), Poll::Pending),
            "Created/PendingSpawn introspection must wait for execution state"
        );
        assert_eq!(
            scheduler.test_with_resident(&child, |process| {
                (
                    process.has_staged_arrival(),
                    process.pending_signal_len(),
                    process.inbox.pending_signal_len(),
                )
            }),
            Some((true, 1, 0)),
            "the sole accepted request remains in original arrival staging before task installation"
        );
        assert!(!scheduler.has_task(&child));

        scheduler.drain_spawn_intents();

        assert_eq!(
            scheduler.test_with_resident(&child, |process| {
                process.status == ProcessStatus::Runnable
            }),
            Some(true)
        );
        assert!(scheduler.has_task(&child));
        let mut completed = false;
        for _ in 0..64 {
            match scheduler.run_one() {
                crate::RunResult::Exited(ref pid, crate::SchedulerExitReason::Normal, _)
                    if pid == &child =>
                {
                    completed = true;
                    break;
                }
                crate::RunResult::Yielded(ref pid) if pid == &child => {
                    assert!(
                        scheduler.has_task(&child),
                        "the yielded continuation retains the original child task"
                    );
                }
                crate::RunResult::Waiting(ref pid) if pid == &child => {
                    assert!(
                        scheduler.kernel.resident_has_pending_owner_exit(&child)
                            || scheduler.kernel.resident_has_pending_service(&child),
                        "the child wait retains its original terminal or service purpose"
                    );
                }
                other => panic!("only the original child may progress to Normal: {other:?}"),
            }
        }
        assert!(
            completed,
            "the original child must complete normally within its stage bound"
        );
        scheduler.drain_resident_signal_wakeups();
        let Poll::Ready(ResidentIntrospectResult::Term(result)) =
            Pin::new(&mut wait).poll(&mut context)
        else {
            panic!("task-backed introspection must deliver its canonical result");
        };
        struct FunctionSnapshot;
        impl dreamvm_term::OwnedTermVisitor for FunctionSnapshot {
            type Error = ();
            fn visit(&mut self, event: dreamvm_term::OwnedTermVisitEvent) -> Result<(), ()> {
                if matches!(event, dreamvm_term::OwnedTermVisitEvent::Atom(atom)
                    if atom.as_str() == "undefined")
                {
                    return Err(());
                }
                Ok(())
            }
        }
        let result = result.into_owned().expect("share the detached snapshot");
        assert!(
            result.visit_consuming(&mut FunctionSnapshot).is_ok(),
            "task-backed current_function must not use the frameless undefined fallback"
        );
    }

    #[test]
    fn failed_spawn_intents_close_once_and_release_admission() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        scheduler
            .kernel
            .claim_resident_home()
            .expect("direct failed-spawn preparation runs on its final home thread");
        scheduler.set_boot_mode(dreamvm_config::BootMode::Embedded);
        // Scheduler construction owns one taskless runtime helper. Leave one
        // additional slot and require every failed child to return that slot.
        scheduler.set_max_processes(2);

        let module = scheduler
            .atom_table()
            .intern("missing_spawn_module")
            .unwrap();
        let function = scheduler
            .atom_table()
            .intern("missing_spawn_function")
            .unwrap();
        let closure = erly_etf::Term::Export(erly_etf::Export {
            module: Atom::known("missing_spawn_module"),
            function: Atom::known("missing_spawn_function"),
            arity: 1,
        });
        let badfun = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(Atom::known("missing_spawn_module")),
            erly_etf::Term::Atom(Atom::known("missing_spawn_function")),
        ]);
        let mut retained = scheduler
            .prepare_selected_direct_entry(function.clone(), &[closure, badfun])
            .expect("canonical retained failure arguments")
            .args;
        let tuple = retained.pop().expect("badfun tuple source");
        let closure = retained.pop().expect("arity-one fun source");
        let intents = [
            dreamvm_process::SpawnIntent::resident_mfa(module, function, Vec::new()),
            dreamvm_process::SpawnIntent::resident_bad_arity_fun(closure),
            dreamvm_process::SpawnIntent::resident_bad_fun_tuple(tuple),
        ];

        for intent in intents {
            let child = scheduler
                .test_admit_pending_beam(SpawnOpts::default(), intent)
                .expect("the previous failed child released the sole child slot");

            scheduler.drain_spawn_intents();
            scheduler.drain_spawn_intents();

            // Spawn failure selects the ordinary retained owner-exit purpose.
            // Drive its exact due carrier before checking physical admission
            // release, as the scheduler's owner-exit service does.
            for _ in 0..64 {
                if !scheduler.test_contains_resident(&child) {
                    break;
                }
                let due = scheduler
                    .kernel
                    .pending_owner_exit_retry_deadline()
                    .expect("the failed child retains its original terminal");
                match scheduler.kernel.drive_due_pending_owner_exit(due) {
                    Some(crate::process_kernel::PendingSelectedOwnerExitDrive::Prepared(
                        terminal,
                    )) => {
                        let _ = scheduler.finish_prepared_selected_process_immediately(terminal);
                    }
                    Some(crate::process_kernel::PendingSelectedOwnerExitDrive::Reparked) => {}
                    _ => panic!("the failed child terminal remains driveable"),
                }
            }

            assert!(
                !scheduler.test_contains_resident(&child),
                "a failed pending spawn must leave no lifecycle record"
            );
            assert!(!scheduler.has_task(&child));
        }
    }

    #[test]
    fn unnamed_scheduler_distinguishes_acked_and_ackless_remote_monitors() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        scheduler
            .kernel
            .claim_resident_home()
            .expect("direct host operations run on their Store home");
        let watcher = scheduler.test_admit_resident(Default::default());
        let remote = DreamPid::external(ErlPid::new(Atom::known("peer@host"), 9, 0, 1));

        let acked_ref = scheduler
            .vm_identity_domain()
            .mint_ref([81, 0, 0])
            .expect("valid local ref");
        let (ack, ack_rx) = ProcessEffectAck::channel();
        scheduler.apply_host_op(HostOp::Monitor {
            from: watcher.clone(),
            target: HostMonitorTarget::Pid(remote.clone()),
            ref_: acked_ref,
            deferred: false,
            ack: Some(ack),
        });
        assert!(matches!(
            ack_rx.blocking_recv().expect("monitor acknowledgement"),
            Err(ProcessEffectError::RemoteUnsupported)
        ));
        assert!(
            scheduler
                .test_with_resident(&watcher, |process| process.inbox.message_is_empty())
                .unwrap_or(false),
            "the typed acked API reports the error instead of synthesizing DOWN"
        );

        let ackless_ref = scheduler
            .vm_identity_domain()
            .mint_ref([82, 0, 0])
            .expect("valid local ref");
        scheduler.apply_host_op(HostOp::Monitor {
            from: watcher.clone(),
            target: HostMonitorTarget::Pid(remote.clone()),
            ref_: ackless_ref.clone(),
            deferred: false,
            ack: None,
        });
        // Ackless publication retains the original arrival, then the DOWN
        // fold. Drive both canonical owners before inspecting the mailbox.
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging(&watcher, None),
            crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false,
            }
        ));
        for _ in 0..64 {
            if scheduler
                .test_with_resident(&watcher, |process| {
                    process.inbox.signal_len() == 0
                        && process.resident_signal_fold_request().is_none()
                })
                .unwrap()
            {
                break;
            }
            scheduler.kernel.drain_native_process_signals(&watcher);
        }
        assert!(
            scheduler
                .test_with_resident(&watcher, |process| {
                    process.inbox.signal_len() == 0
                        && process.resident_signal_fold_request().is_none()
                })
                .unwrap(),
            "the original ackless DOWN fold settles"
        );
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging(&watcher, None),
            crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        ));
        assert!(!scheduler.kernel.resident_has_staged_ingress(&watcher));
        assert_eq!(
            scheduler.test_with_resident(&watcher, |process| process.inbox.message_len()),
            Some(1),
            "the ackless API delivers one DOWN message"
        );
    }
}

#[cfg(all(
    feature = "os-signal-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "os_signal_perf.rs"]
pub(crate) mod signal_perf;

#[cfg(all(
    feature = "child-request-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "child_request_perf.rs"]
pub(crate) mod child_request_perf;

#[cfg(test)]
#[path = "port_link_tests.rs"]
mod port_link_tests;

#[cfg(all(test, feature = "beam", feature = "fault-inject"))]
#[path = "linked_setup_tests.rs"]
mod linked_setup_tests;

#[cfg(all(test, feature = "beam"))]
mod monitor_unlink_order_tests {
    /// Inspect accepted signal order before the receiver executes. A later caller
    /// schedule-out may publish a missed MONITOR, but cannot repair its position.
    #[test]
    fn beam_unlink_publishes_pending_monitor_before_original_unlink() {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_process::{ResidentStagedSignal, Signal, SpawnOpts, StagedEntry};
        use std::sync::Arc;

        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let primary = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let mut homes = crate::SchedulerSet::build(primary, 2).into_schedulers();
        let mut sender = homes.remove(0);
        let mut receiver = homes.remove(0);
        // Claim the receiver home through an ordinary BEAM slot, then leave
        // the parked peer dormant throughout relationship publication.
        let parked =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("purge_live_frame"))
                .unwrap();
        let parked =
            dreamvm_ir::lower(&parked, receiver.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let parked = receiver.activate_portable_module(Arc::new(parked)).unwrap();
        let park = receiver.atom_table().intern("park").unwrap();
        let peer = receiver.spawn_activated_module(
            parked,
            crate::EntryPoint {
                function: park,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut waiting = false;
        for _ in 0..32 {
            if matches!(receiver.run_one(), crate::RunResult::Waiting(ref pid) if pid == &peer) {
                waiting = true;
                break;
            }
        }
        assert!(
            waiting,
            "the peer parks before any caller signal is published"
        );
        let repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("monitor_publication"))
                .unwrap();
        let module =
            dreamvm_ir::lower(&repr, sender.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = sender.activate_portable_module(Arc::new(module)).unwrap();
        let function = sender.atom_table().intern("unlink_order").unwrap();
        let entry = sender
            .prepare_selected_direct_entry(function, &[erly_etf::Term::Pid(peer.to_erly())])
            .unwrap();
        let caller = sender.spawn_activated_module(module, entry, SpawnOpts::default());
        let mut exited = false;
        for _ in 0..128 {
            match sender.run_one() {
                crate::RunResult::Exited(pid, _, _) if pid == caller => {
                    exited = true;
                    break;
                }
                crate::RunResult::Exception(pid, error) if pid == caller => {
                    panic!("the original unlink fixture raised: {error:?}");
                }
                _ => {}
            }
        }
        assert!(exited, "the bounded unlink sender completes");
        // Attach the accepted owner claim without executing/folding the receiver.
        assert!(receiver.drain_scheduler_inbox());
        receiver
            .kernel
            .with_resident_mut(&peer, |process| {
                let owner = process
                    .take_arrival_owner_claim()
                    .expect("the peer retains arrivals");
                let mut drain =
                    dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
                let mut signals = Vec::new();
                let front = drain
                    .claim_front()
                    .expect("the relationship prefix is queued");
                for entry in front.seal_admission_and_retire() {
                    let StagedEntry::Signal(signal) = entry else {
                        panic!("the fixture sends only relationship signals");
                    };
                    signals.push(signal.into_resident_signal());
                }
                let mut signals = signals.into_iter();
                assert!(
                    matches!(
                        signals.next(),
                        Some(ResidentStagedSignal::Identity(Signal::Link { .. }))
                    ),
                    "the original link establishes the relationship"
                );
                match signals.next() {
                    Some(ResidentStagedSignal::Identity(Signal::Monitor { by, .. })) => {
                        assert_eq!(by, caller, "MONITOR must precede the actual UNLINK");
                    }
                    _ => panic!("MONITOR must precede the actual UNLINK"),
                }
                match signals.next() {
                    Some(ResidentStagedSignal::Identity(Signal::Unlink { from, .. })) => {
                        assert_eq!(from, caller, "the original UNLINK remains next");
                    }
                    _ => panic!("the original UNLINK remains next"),
                }
                // Caller exit can append DEMONITOR cleanup. It cannot change
                // the original publication prefix inspected above.
            })
            .unwrap();
    }
}
