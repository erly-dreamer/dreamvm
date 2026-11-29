//! The supervision tree that keeps webhook workers running.

use std::time::{Duration, Instant};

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

/// Starts `webhook_supervisor` with one shared webhook worker.
///
/// - `OneForOne`: a crash restarts only the worker that crashed.
/// - `intensity(3, 60s)`: up to 3 restarts per minute heal transient glitches.
///   A fourth crash inside that minute means something is persistently broken,
///   so the supervisor stops its children and exits instead of looping.
pub fn start_webhook_supervisor(node: &Node) -> Result<SupervisorHandle, SpecError> {
    node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .named(atom("webhook_supervisor"))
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

/// Why no replacement worker was found.
#[derive(Debug, PartialEq, Eq)]
pub enum ReplacementError {
    /// The supervisor exited, for example because its restart budget ran out.
    SupervisorStopped,
    /// No replacement was running before the deadline.
    TimedOut(Duration),
}

impl std::fmt::Display for ReplacementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SupervisorStopped => write!(f, "the supervisor stopped"),
            Self::TimedOut(limit) => write!(f, "no replacement started within {limit:?}"),
        }
    }
}

impl std::error::Error for ReplacementError {}

/// Asks the supervisor until it reports a running child `id` other than
/// `crashed`. The supervisor starts a replacement and waits for it to finish
/// initializing before it answers the next question, so the returned worker
/// is ready for calls.
///
/// The deadline is checked between questions. Each question waits for the
/// supervisor's answer, which a supervisor busy starting a slow child can
/// delay past the deadline.
pub fn wait_for_replacement(
    supervisor: &SupervisorHandle,
    id: &str,
    crashed: &Pid,
) -> Result<Pid, ReplacementError> {
    let limit = Duration::from_secs(5);
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        match running_pid(supervisor, id) {
            Ok(Some(pid)) if &pid != crashed => return Ok(pid),
            Ok(_) => {}
            Err(_) => return Err(ReplacementError::SupervisorStopped),
        }
    }
    Err(ReplacementError::TimedOut(limit))
}
