//! Internal composition seams for runtime crates above `dreamvm-host-runtime`.
//!
//! Application code uses subsystem-specific configuration such as
//! `dreamvm_node::VmConfigNodeExt`. This module is public only so a higher
//! workspace layer can attach that subsystem without putting type-erased
//! assembly methods on [`VmConfig`](crate::VmConfig) or [`Node`](crate::Node).

#[cfg(feature = "beam")]
use crate::{Node, SchedulerRuntimeService, ThreadTierPool, VmConfig};

/// Attach a VM-local runtime service factory.
///
/// The factory runs on the scheduler thread after the VM substrate is wired
/// and before OTP applications start. Its error becomes
/// [`BootError::Beam`](crate::BootError::Beam) with
/// [`BeamBootStage::RuntimeService`](crate::BeamBootStage::RuntimeService).
/// Factories run in attachment order. If one fails, DREAM aborts the services
/// which were already constructed in reverse order. The failing factory owns
/// cleanup of resources it created before returning its error.
#[cfg(feature = "beam")]
pub fn attach_runtime_service<F, S, E>(config: VmConfig, factory: F) -> VmConfig
where
    F: Fn(&mut dreamvm_sched::Scheduler, &tokio::runtime::Handle) -> Result<S, E>
        + Send
        + Sync
        + 'static,
    S: SchedulerRuntimeService,
    E: std::error::Error + Send + Sync + 'static,
{
    config.attach_runtime_service(factory)
}

/// Attach a VM-foundation service before every ordinary runtime service.
///
/// Foundation services start and drive first, then finish and abort last under
/// the runtime's reverse teardown order. Higher layers use this for ownership
/// services, such as named distribution, which must remain available while
/// sibling services publish their final shutdown work. Multiple foundation
/// services are inserted at the front, so callers composing more than one
/// foundation owner must choose that nesting order deliberately.
#[cfg(feature = "beam")]
pub fn prepend_runtime_service<F, S, E>(config: VmConfig, factory: F) -> VmConfig
where
    F: Fn(&mut dreamvm_sched::Scheduler, &tokio::runtime::Handle) -> Result<S, E>
        + Send
        + Sync
        + 'static,
    S: SchedulerRuntimeService,
    E: std::error::Error + Send + Sync + 'static,
{
    config.prepend_runtime_service(factory)
}

/// Attach a VM-local runtime service with a topology preflight.
///
/// `preflight` runs before DREAM constructs a scheduler, Tokio runtime, or
/// service resource. Higher runtime layers use it when their current routing
/// implementation cannot honor every otherwise-valid scheduler topology.
#[cfg(feature = "beam")]
pub fn attach_checked_runtime_service<P, F, S, E>(
    config: VmConfig,
    preflight: P,
    factory: F,
) -> VmConfig
where
    P: Fn(crate::SchedulerTopology) -> Result<(), E> + Send + Sync + 'static,
    F: Fn(&mut dreamvm_sched::Scheduler, &tokio::runtime::Handle) -> Result<S, E>
        + Send
        + Sync
        + 'static,
    S: SchedulerRuntimeService,
    E: std::error::Error + Send + Sync + 'static,
{
    config.attach_checked_runtime_service(preflight, factory)
}

/// Assemble a node handle from one scheduler's runtime parts.
///
/// This supports focused integration tests for bounded ingress and manual
/// scheduler driving. Production runtime construction stays inside
/// [`SchedulerRuntime`](crate::SchedulerRuntime).
#[cfg(feature = "beam")]
pub fn node_from_runtime_parts(
    eval: dreamvm_node_substrate::EvalHandle,
    query: dreamvm_node_substrate::QueryHandle,
    spawn_child: std::sync::mpsc::Sender<dreamvm_sched::SpawnChildRequest>,
    atom_table: std::sync::Arc<dreamvm_atom_table::AtomTable>,
    thread_pool: std::sync::Arc<ThreadTierPool>,
) -> Node {
    Node::assemble(
        eval,
        query,
        spawn_child,
        atom_table,
        thread_pool,
        tokio::runtime::Handle::try_current().ok(),
    )
}
