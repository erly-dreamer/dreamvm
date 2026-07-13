//! Panic-surfacing for the supervised host tasks.
//!
//! Every host in this crate runs its event loop as a tokio task
//! (`runtime.spawn(drive(...))` / `runtime.spawn(task::run(...))`). A raw
//! `spawn` returns a `JoinHandle` that the call sites dropped, so a panicked
//! host task vanished silently: the task's channels closed and peers saw only a
//! closed channel with no reason. [`spawn_supervised`] owns that handle in a
//! sibling watcher task and surfaces a panic loudly (a structured
//! `tracing::error!` with the service name + payload) instead of letting it
//! disappear.
//!
//! This is deliberately *not* a restart supervisor: the crate's supervision
//! shape ties a host task's lifetime to its `RustProcess` (the `Supervised*`
//! wrappers' `Drop`), and there is no tokio-side restart loop to hook. The
//! failure signal the host tasks support today is "the task is gone and its
//! channels closed"; this module makes that failure *observable* rather than
//! silent. A restart policy folds into the v0.6 cluster-ops hardening pass.
//!
//! ## P2 exit-to-peers (v0.8 A1)
//!
//! Loud logging alone still leaves a host's BEAM *peers* seeing only a closed
//! channel, not a reason. When a call site knows the BEAM pid its task backs (a
//! host minted via `spawn_rust_process` before the task starts -- the mint-pid-
//! first hosts), it hands [`spawn_supervised`] a [`HostExitRoute`]. On a task
//! panic the watcher then pushes a widened
//! [`dreamvm_node_substrate::HostOp::TerminateLocal`] carrying a `{rust_panic,
//! Msg}` reason, so the scheduler's drain exits the pid ABNORMALLY: linked
//! peers receive `{'EXIT', HostPid, {rust_panic, Msg}}` and monitors a matching
//! `{'DOWN', ..}`. The structured `error!` log (and the test hook) still fire --
//! the exit signal is *in addition* to the loud log, not a replacement. A call
//! site whose task has no BEAM-visible pid passes `None` and keeps today's
//! log-only behaviour (we never invent a pid).

use dreamvm_node_substrate::{HostOp, HostOpSender};
use erly_symbols::Pid;
use std::any::Any;
use std::future::Future;
use tokio::runtime::Handle;

/// How a supervised host task's watcher reaches the scheduler to translate a
/// panic into a BEAM exit signal (P2 exit-to-peers).
///
/// Carries the BEAM pid the task backs plus the host-op channel the scheduler
/// drains. Only call sites that mint their pid BEFORE starting the task can
/// build one; a task with no BEAM-visible pid passes `None` to
/// [`spawn_supervised`] and keeps the log-only behaviour.
pub(crate) struct HostExitRoute {
    /// The BEAM pid to exit abnormally on a panic.
    pub pid: Pid,
    /// The scheduler's host-op effect channel (ADR 0015 C2).
    pub host_op_tx: HostOpSender,
}

/// A panic that escaped a supervised host task.
#[derive(Debug, Clone)]
pub(crate) struct HostTaskPanic {
    /// The service label passed at the spawn site (`"pg"`, `"file_server_2"`,
    /// `"global_name_server"`, ...).
    pub service: &'static str,
    /// The panic payload rendered to a string (the `&str` / `String` a
    /// `panic!` carried, or a placeholder for a non-string payload), truncated
    /// to `dreamvm_resources::MAX_PANIC_MSG_BYTES` (P4).
    pub payload: String,
}

/// Spawn `fut` on `runtime` as a supervised host task.
///
/// Owns the task's `JoinHandle` in a sibling watcher task: when the task ends
/// in a panic, [`report`] fires (a structured `error!` log, plus the test hook)
/// rather than the panic vanishing into a dropped handle. Normal completion and
/// runtime-shutdown cancellation stay quiet.
///
/// When `exit_route` is `Some`, a panic ALSO pushes a widened
/// [`HostOp::TerminateLocal`] carrying `{rust_panic, Msg}`, so the scheduler
/// exits the backing BEAM pid abnormally and its linked / monitoring peers see
/// a reason (P2 exit-to-peers). `None` keeps the log-only behaviour. Normal
/// completion and cancellation never push an exit op regardless of the route.
pub(crate) fn spawn_supervised<F>(
    runtime: &Handle,
    service: &'static str,
    exit_route: Option<HostExitRoute>,
    fut: F,
) where
    F: Future<Output = ()> + Send + 'static,
{
    let handle = runtime.spawn(fut);
    runtime.spawn(async move {
        match handle.await {
            Ok(()) => {}
            Err(join_err) if join_err.is_panic() => {
                // P4: bound the payload so a runaway panic message cannot bloat
                // the log line OR the exit reason (the same 256-byte cap the
                // native-process tier's `{rust_panic, Msg}` exit applies).
                let payload = dreamvm_resources::truncate_panic_message(&payload_string(
                    join_err.into_panic(),
                ))
                .to_owned();
                report(&HostTaskPanic {
                    service,
                    payload: payload.clone(),
                });
                // P2: translate the panic into a real BEAM exit signal when the
                // call site handed us the backing pid. `rust_panic_reason`
                // builds the same `{rust_panic, Msg}` tuple the native-process
                // tier (P1) routes through `exit_process`. A closed channel
                // means the scheduler is already gone -- the host is inert
                // anyway, so the failed push is a benign no-op.
                if let Some(route) = exit_route {
                    let reason = dreamvm_resources::rust_panic_reason(&payload);
                    let _ = route.host_op_tx.send(HostOp::TerminateLocal {
                        pid: route.pid,
                        reason: Some(dreamvm_term::OffHeapTerm::detach(&reason)),
                    });
                }
            }
            // Cancelled: the task was aborted (runtime shutdown). Not a fault.
            Err(_cancelled) => {}
        }
    });
}

/// Surface a host-task panic loudly: a structured error log, plus the test hook
/// (in test builds) so the observable is assertable without a tracing
/// subscriber.
fn report(panic: &HostTaskPanic) {
    tracing::error!(
        service = panic.service,
        payload = %panic.payload,
        "supervised host task panicked; the host is down and its channels closed"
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
