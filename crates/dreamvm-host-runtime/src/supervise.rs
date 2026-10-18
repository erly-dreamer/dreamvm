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

#[cfg(feature = "beam")]
use dreamvm_node_substrate::HostOpSender;
use dreamvm_node_substrate::{
    ResidentHostEffects, SupervisedHostTaskOutcome, SupervisedHostTaskRole,
};
use std::any::Any;
use std::future::Future;
use tokio::runtime::Handle;

// Retain the original future and scope its polling and cancellation retirement.
pub(crate) struct AccountedFuture<F> {
    future: Option<std::pin::Pin<Box<F>>>,
    context: Option<dreamvm_alloc::AccountingContext>,
}
impl<F> AccountedFuture<F> {
    pub(crate) fn new(future: F, context: Option<dreamvm_alloc::AccountingContext>) -> Self {
        let future = match context.as_ref() {
            Some(context) => context.with_scope(|| Box::pin(future)),
            None => Box::pin(future),
        };
        Self {
            future: Some(future),
            context,
        }
    }
}
impl<F: Future> Future for AccountedFuture<F> {
    type Output = F::Output;
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = self.get_mut();
        let _scope = this
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        this.future
            .as_mut()
            .expect("original supervised future remains until retirement")
            .as_mut()
            .poll(cx)
    }
}
impl<F> Drop for AccountedFuture<F> {
    fn drop(&mut self) {
        let _scope = self
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        drop(self.future.take());
    }
}

/// Exact resident authority and lifecycle role for one supervised host task.
///
/// A task with no BEAM-visible pid passes no route and keeps log-only behavior.
pub(crate) struct HostExitRoute {
    /// Exact resident-generation effect authority captured after admission.
    effects: ResidentHostEffects,
    accounting: Option<dreamvm_alloc::AccountingContext>,
    /// Whether this task owns the service's terminal completion producer.
    role: SupervisedHostTaskRole,
}

impl HostExitRoute {
    #[cfg(feature = "beam")]
    pub(crate) fn terminal_producer(pid: dreamvm_term::Pid, host_op_tx: HostOpSender) -> Self {
        Self {
            accounting: host_op_tx.allocation_context(),
            effects: ResidentHostEffects::try_bind_current(host_op_tx, pid)
                .expect("a supervised host task starts after exact resident publication"),
            role: SupervisedHostTaskRole::TerminalProducer,
        }
    }

    pub(crate) fn terminal_producer_for_resident(effects: ResidentHostEffects) -> Self {
        Self {
            accounting: effects.allocation_context(),
            effects,
            role: SupervisedHostTaskRole::TerminalProducer,
        }
    }

    pub(crate) fn auxiliary(effects: ResidentHostEffects) -> Self {
        Self {
            accounting: effects.allocation_context(),
            effects,
            role: SupervisedHostTaskRole::Auxiliary,
        }
    }

    pub(crate) fn with_accounting(
        mut self,
        accounting: Option<dreamvm_alloc::AccountingContext>,
    ) -> Self {
        self.accounting = accounting;
        self
    }

    fn stopped(self, outcome: SupervisedHostTaskOutcome) {
        if let Err(rejected) = self
            .effects
            .supervised_host_task_stopped(self.role, outcome)
        {
            rejected.into_op().reject_process_gone();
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
    pub payload: dreamvm_resources::RustPanicMessage,
}

fn supervised_panic_outcome(
    message: dreamvm_resources::RustPanicMessage,
) -> SupervisedHostTaskOutcome {
    SupervisedHostTaskOutcome::Panicked { message }
}

/// Spawn `fut` on `runtime` as a supervised VM-owned task.
///
/// Owns the task's `JoinHandle` in a sibling watcher task: when the task ends
/// in a panic, [`report`] fires (a structured `error!` log, plus the test hook)
/// rather than the panic vanishing into a dropped handle. Normal completion and
/// runtime-shutdown cancellation stay log-quiet.
///
/// When `exit_route` is `Some`, a panic or cancellation also pushes
/// [`dreamvm_node_substrate::ResidentHostOp::SupervisedHostTaskStopped`] carrying the exact resident
/// generation and the task's lifecycle role. A panic carries
/// `{rust_panic, Msg}`; cancellation is a distinct typed outcome because no
/// future remains that could finish an orderly completion fence. `None` keeps
/// the log-only behaviour, and normal completion never pushes an exit op.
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
    spawn_supervised_tracked_inner(runtime, service, exit_route, fut).watcher
}

struct SpawnedSupervisedTask {
    watcher: tokio::task::JoinHandle<()>,
    #[cfg(all(test, feature = "beam"))]
    abort: tokio::task::AbortHandle,
}

fn spawn_supervised_tracked_inner<F>(
    runtime: &Handle,
    service: &'static str,
    exit_route: Option<HostExitRoute>,
    fut: F,
) -> SpawnedSupervisedTask
where
    F: Future<Output = ()> + Send + 'static,
{
    let context = match exit_route.as_ref() {
        Some(route) => route.accounting.clone(),
        None => dreamvm_alloc::capture_context(),
    };
    let _scope = context
        .as_ref()
        .map(dreamvm_alloc::AccountingContext::enter);
    let handle = runtime.spawn(AccountedFuture::new(fut, context.clone()));
    #[cfg(all(test, feature = "beam"))]
    let abort = handle.abort_handle();
    let watcher = runtime.spawn(AccountedFuture::new(
        async move {
            match handle.await {
                Ok(()) => {
                    // Tokio has retired the original future, including every
                    // state and capture, before resolving its JoinHandle.
                    if let Some(route) = exit_route
                        && route.role == SupervisedHostTaskRole::TerminalProducer
                    {
                        let _ = route.effects.complete_hosted_exit_owned();
                    }
                }
                Err(join_err) if join_err.is_panic() => {
                    // Bound the payload so a runaway panic message cannot bloat
                    // the log line or the exit reason (the same 256-byte cap the
                    // native-process tier's `{rust_panic, Msg}` exit applies).
                    let payload = dreamvm_resources::RustPanicMessage::new(&payload_string(
                        join_err.into_panic(),
                    ));
                    report(&HostTaskPanic {
                        service,
                        payload: payload.clone(),
                    });
                    // Translate the panic when the call site supplied the backing
                    // pid. Destination-scoped `{rust_panic, Msg}` construction
                    // remains with the scheduler. A closed
                    // channel means the scheduler is already gone, so the failed
                    // push is a benign no-op.
                    if let Some(route) = exit_route {
                        route.stopped(supervised_panic_outcome(payload));
                    }
                }
                // Cancellation is not a callback fault, so it stays log-quiet. A
                // BEAM-visible task still has to release its pid immediately: no
                // future remains which could send the orderly completion fence.
                Err(_cancelled) => {
                    if let Some(route) = exit_route {
                        route.stopped(SupervisedHostTaskOutcome::Cancelled);
                    }
                }
            }
        },
        context,
    ));
    SpawnedSupervisedTask {
        watcher,
        #[cfg(all(test, feature = "beam"))]
        abort,
    }
}

/// Test-only abort handle for proving the watcher translates cancellation.
#[cfg(all(test, feature = "beam"))]
pub(crate) fn spawn_supervised_abortable<F>(
    runtime: &Handle,
    service: &'static str,
    exit_route: Option<HostExitRoute>,
    fut: F,
) -> (tokio::task::JoinHandle<()>, tokio::task::AbortHandle)
where
    F: Future<Output = ()> + Send + 'static,
{
    let spawned = spawn_supervised_tracked_inner(runtime, service, exit_route, fut);
    (spawned.watcher, spawned.abort)
}

/// Surface a host-task panic loudly: a structured error log, plus the test hook
/// (in test builds) so the observable is assertable without a tracing
/// subscriber.
fn report(panic: &HostTaskPanic) {
    tracing::error!(
        service = panic.service,
        payload = panic.payload.as_str(),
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
