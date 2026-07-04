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

use std::any::Any;
use std::future::Future;

use tokio::runtime::Handle;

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
pub(crate) fn spawn_supervised<F>(runtime: &Handle, service: &'static str, fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let handle = runtime.spawn(fut);
    runtime.spawn(async move {
        match handle.await {
            Ok(()) => {}
            Err(join_err) if join_err.is_panic() => report(&HostTaskPanic {
                service,
                // P4: bound the payload so a runaway panic message cannot bloat
                // the log line (the same 256-byte cap the native-process tier's
                // `{rust_panic, Msg}` exit reason applies).
                payload: dreamvm_resources::truncate_panic_message(&payload_string(
                    join_err.into_panic(),
                ))
                .to_owned(),
            }),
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
    pub(crate) fn install(hook: impl Fn(&HostTaskPanic) + Send + Sync + 'static) {
        *HOOK.lock().unwrap() = Some(Box::new(hook));
    }

    /// Remove any installed hook.
    pub(crate) fn clear() {
        *HOOK.lock().unwrap() = None;
    }

    pub(super) fn notify(panic: &HostTaskPanic) {
        if let Some(hook) = HOOK.lock().unwrap().as_ref() {
            hook(panic);
        }
    }
}
