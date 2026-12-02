//! The supervision tree that keeps webhook workers running.

use std::time::Duration;

use dreamvm::prelude::*;
use dreamvm::process::{
    RestartType, Shutdown, SpecError, SupervisorChildStatus, SupervisorHandle,
    SupervisorOperationError, SupervisorStrategy,
};

use crate::webhook_worker::WebhookWorker;

/// The name callers use to reach the shared webhook worker.
pub const WEBHOOK_WORKER: &str = "webhook_worker";

/// The name of the dynamic worker for a high-priority tenant.
pub const PRIORITY_WORKER: &str = "priority_webhook_worker";

/// How long to wait for the supervisor to replace a crashed worker.
const REPLACEMENT_TIMEOUT: Duration = Duration::from_secs(5);

/// Starts `webhook_supervisor` with one shared webhook worker.
///
/// - `OneForOne`: a crash restarts only the worker that crashed.
/// - `intensity(3, 60s)`: up to 3 restarts per minute heal transient glitches.
///   A fourth crash inside that minute means something is persistently broken,
///   so the supervisor stops its children and exits instead of looping.
pub fn start_webhook_supervisor(node: &Node) -> Result<SupervisorHandle, SpecError> {
    node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .registered(atom("webhook_supervisor"))
            .strategy(SupervisorStrategy::OneForOne)
            .intensity(3, Duration::from_secs(60))
            .child(worker_child(WEBHOOK_WORKER)),
    )
}

/// A child entry for a worker registered under `name`.
///
/// - `Transient`: restart after an abnormal exit such as a crash, but leave the
///   worker stopped after a normal shutdown.
/// - `Shutdown::Timeout`: on shutdown, give the worker 5 seconds to finish
///   its current delivery before it is killed.
pub fn worker_child(name: &'static str) -> Child {
    // The supervisor calls this factory for the first worker and again for
    // every restart, so each instance starts from fresh state. The counter
    // lives in the factory and numbers the instances.
    let mut generation = 0;
    let spec = ServiceSpec::typed(move || {
        generation += 1;
        WebhookWorker::new(generation)
    })
    .named(name);

    Child::service(atom(name), spec)
        .restart(RestartType::Transient)
        .shutdown(Shutdown::Timeout(Duration::from_secs(5)))
}

/// The pid currently running under child `id`, as the supervisor reports it.
pub fn running_pid(
    supervisor: &SupervisorHandle,
    id: &str,
) -> Result<Option<Pid>, SupervisorOperationError> {
    let children = supervisor.children_blocking()?;
    Ok(children.into_iter().find_map(|child| match child.status {
        SupervisorChildStatus::Running(handle) if child.id.as_str() == id => Some(handle.pid()),
        _ => None,
    }))
}

/// Waits until the supervisor reports a running `id` worker other than
/// `crashed`, and returns its pid. The supervisor answers only after the
/// replacement has finished starting, so the worker is ready for calls.
pub fn wait_for_replacement(
    supervisor: &SupervisorHandle,
    id: &'static str,
    crashed: &Pid,
) -> Result<Pid, SupervisorOperationError> {
    let replacement =
        supervisor.wait_for_restart_blocking(atom(id), crashed, REPLACEMENT_TIMEOUT)?;
    Ok(replacement.pid())
}
