//! Panic containment for VM-owned Tokio tasks.
//!
//! Host event loops and typed deferred replies run outside the scheduler on
//! Tokio. Dropping their raw `JoinHandle` would make a panic disappear, leaving
//! peers with a closed channel or a caller waiting for its timeout.
//! [`spawn_supervised`] owns that handle in a watcher task, records a structured
//! error, and can turn panic or cancellation into the backing process's
//! ordinary lifecycle exit.
//!
//! This is not a restart supervisor. Restart policy remains with the ordinary
//! BEAM supervision tree. When a task has a backing pid, [`HostExitRoute`]
//! lets the watcher ask the scheduler to terminate that process, so links,
//! monitors, and supervisors observe the same structured failure as other
//! native process boundaries. Tasks without a BEAM-visible pid remain
//! log-only; DREAM does not invent an owner for them.

use dreamvm_node_substrate::{HostOp, HostOpSender, ResidentHostEffects, ResidentHostOp};
use std::any::Any;
use std::future::Future;
use tokio::runtime::Handle;

/// How a supervised task's watcher translates a panic into a BEAM exit signal.
///
/// Carries the BEAM pid the task backs plus the scheduler's host-effect channel.
/// A task with no BEAM-visible pid passes `None` and keeps log-only behavior.
pub(crate) struct HostExitRoute {
    /// The BEAM pid to exit abnormally on a panic.
    pub pid: dreamvm_term::Pid,
    /// The scheduler's host-op effect channel.
    effect: HostExitEffect,
}

enum HostExitEffect {
    Trusted(HostOpSender),
    Resident(ResidentHostEffects),
}

impl HostExitRoute {
    pub(crate) fn new(pid: dreamvm_term::Pid, host_op_tx: HostOpSender) -> Self {
        Self {
            pid,
            effect: HostExitEffect::Trusted(host_op_tx),
        }
    }

    pub(crate) fn for_resident(effects: ResidentHostEffects) -> Self {
        Self {
            pid: effects.pid().clone(),
            effect: HostExitEffect::Resident(effects),
        }
    }

    fn terminate(self, reason: Option<dreamvm_term::OffHeapTerm>) {
        match self.effect {
            HostExitEffect::Trusted(host_op_tx) => {
                let _ = host_op_tx.send(HostOp::TerminateLocal {
                    pid: self.pid,
                    reason,
                });
            }
            HostExitEffect::Resident(effects) => {
                let _ = effects.send(ResidentHostOp::TerminateSelf { reason });
            }
        }
    }
}

/// A panic that escaped a supervised host task.
#[derive(Debug, Clone)]
pub(crate) struct HostTaskPanic {
    /// The service or operation label passed at the spawn site.
    pub service: &'static str,
    /// The panic payload rendered to a string (the `&str` / `String` a
    /// `panic!` carried, or a placeholder for a non-string payload), truncated
    /// to `dreamvm_resources::MAX_PANIC_MSG_BYTES`.
    pub payload: String,
}

/// Spawn `fut` on `runtime` as a supervised VM-owned task.
///
/// Owns the task's `JoinHandle` in a sibling watcher task: when the task ends
/// in a panic, [`report`] fires (a structured `error!` log, plus the test hook)
/// rather than the panic vanishing into a dropped handle. Normal completion and
/// runtime-shutdown cancellation stays log-quiet.
///
/// When `exit_route` is `Some`, a panic also pushes
/// [`HostOp::TerminateLocal`] carrying `{rust_panic, Msg}`, so the scheduler
/// exits the backing BEAM pid abnormally and its linked or monitoring peers see
/// a reason. `None` keeps the log-only behaviour. Normal completion never
/// pushes an exit op. Cancellation with a backing pid requests immediate
/// normal teardown because no future remains that could finish an orderly
/// completion fence.
pub(crate) fn spawn_supervised<F>(
    runtime: &Handle,
    service: &'static str,
    exit_route: Option<HostExitRoute>,
    fut: F,
) where
    F: Future<Output = ()> + Send + 'static,
{
    drop(spawn_supervised_tracked(runtime, service, exit_route, fut));
}

/// Spawn a supervised task and return a handle which completes after panic or
/// cancellation translation has also settled.
///
/// Most host tasks use [`spawn_supervised`] and need no completion fence.
/// Restartable lifecycle owners retain this watcher so they can prove that no
/// task-side effect can arrive after an incarnation reset.
pub(crate) fn spawn_supervised_tracked<F>(
    runtime: &Handle,
    service: &'static str,
    exit_route: Option<HostExitRoute>,
    fut: F,
) -> tokio::task::JoinHandle<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let handle = runtime.spawn(fut);
    runtime.spawn(async move {
        match handle.await {
            Ok(()) => {}
            Err(join_err) if join_err.is_panic() => {
                // Bound the payload so a runaway panic message cannot bloat
                // the log line or the exit reason (the same 256-byte cap the
                // native-process tier's `{rust_panic, Msg}` exit applies).
                let payload = dreamvm_resources::truncate_panic_message(&payload_string(
                    join_err.into_panic(),
                ))
                .to_owned();
                report(&HostTaskPanic {
                    service,
                    payload: payload.clone(),
                });
                // Translate the panic into a real BEAM exit signal when the
                // call site supplied the backing pid. `rust_panic_reason`
                // builds the same `{rust_panic, Msg}` tuple the native-process
                // tier routes through `exit_process`. A closed channel
                // means the scheduler is already gone -- the host is inert
                // anyway, so the failed push is a benign no-op.
                if let Some(route) = exit_route {
                    let reason = dreamvm_resources::rust_panic_reason(&payload);
                    route.terminate(Some(dreamvm_term::OffHeapTerm::detach(&reason)));
                }
            }
            // Cancellation is not a callback fault, so it stays log-quiet. A
            // BEAM-visible task still has to release its pid immediately: no
            // future remains which could send the orderly completion fence.
            Err(_cancelled) => {
                if let Some(route) = exit_route {
                    route.terminate(None);
                }
            }
        }
    })
}

/// Surface a host-task panic loudly: a structured error log, plus the test hook
/// (in test builds) so the observable is assertable without a tracing
/// subscriber.
fn report(panic: &HostTaskPanic) {
    tracing::error!(
        service = panic.service,
        payload = %panic.payload,
        "supervised VM task panicked"
    );
    #[cfg(test)]
    test_hook::notify(panic);
}

/// Render a caught panic payload to a `String`. Rust panic payloads are
/// `&'static str` or `String` for the common `panic!` macros; anything else
/// gets a placeholder.
fn payload_string(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_owned()
    }
}

/// A process-global sink that lets a test observe [`report`] without installing
/// a tracing subscriber (which, on a multi-thread runtime, would not reach the
/// watcher task spawned on another worker). Mirrors `std::panic::set_hook`.
#[cfg(test)]
pub(crate) mod test_hook {
    use std::sync::Mutex;

    use super::HostTaskPanic;

    type Hook = Box<dyn Fn(&HostTaskPanic) + Send + Sync>;

    static HOOK: Mutex<Option<Hook>> = Mutex::new(None);

    /// Install the observation hook. One test installs it at a time; call
    /// [`clear`] at the end so a later test starts clean.
    #[cfg(feature = "beam")]
    pub(crate) fn install(hook: impl Fn(&HostTaskPanic) + Send + Sync + 'static) {
        *HOOK.lock().unwrap() = Some(Box::new(hook));
    }

    /// Remove any installed hook.
    #[cfg(feature = "beam")]
    pub(crate) fn clear() {
        *HOOK.lock().unwrap() = None;
    }

    pub(super) fn notify(panic: &HostTaskPanic) {
        if let Some(hook) = HOOK.lock().unwrap().as_ref() {
            hook(panic);
        }
    }
}
