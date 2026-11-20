//! Shared execution boundary for synchronous application APIs.

/// Run one synchronous operation without starving a Tokio executor.
///
/// Outside Tokio this calls `operation` directly. On a multi-thread Tokio
/// worker, `block_in_place` hands the worker core to another thread for the
/// duration of the call. Tokio deliberately panics on a current-thread runtime,
/// where no worker exists to take over. A `spawn_blocking` closure is already a
/// blocking region and is accepted by `block_in_place` in either runtime
/// flavor.
///
/// DREAM scheduler slots and fibers cannot use this escape hatch: their VM
/// would need the same thread to make progress on the operation being awaited.
///
/// # Panics
///
/// Panics if called from a DREAM scheduler thread or inside a parked fiber step,
/// or if called directly on a single-threaded Tokio current-thread runtime.
#[doc(hidden)]
#[track_caller]
pub fn run<R>(operation: impl FnOnce() -> R) -> R {
    assert!(
        !dreamvm_core_bif::scheduler_thread::is_scheduler_thread()
            && !dreamvm_fiber::channel::is_installed(),
        "a blocking DREAM API cannot run on a DREAM scheduler or fiber; use its async or fiber counterpart"
    );
    tokio::task::block_in_place(operation)
}

#[cfg(test)]
mod tests {
    use super::run;

    fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
        match payload.downcast::<String>() {
            Ok(message) => *message,
            Err(payload) => payload
                .downcast::<&'static str>()
                .map(|message| (*message).to_owned())
                .unwrap_or_else(|_| "non-string panic".to_owned()),
        }
    }

    #[test]
    fn ordinary_os_thread_is_allowed() {
        assert_eq!(run(|| 42), 42);
    }

    #[test]
    fn multi_thread_runtime_hands_off_the_worker() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build multi-thread runtime");

        runtime.block_on(async {
            let (tx, rx) = std::sync::mpsc::channel();
            tokio::spawn(async move {
                tx.send(42).expect("blocking caller still listening");
            });

            assert_eq!(
                run(|| rx.recv_timeout(std::time::Duration::from_secs(1))),
                Ok(42)
            );
        });
    }

    #[test]
    fn current_thread_runtime_requires_spawn_blocking() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread runtime");

        let direct = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runtime.block_on(async { run(|| 42) })
        }));
        assert!(
            direct.is_err(),
            "direct blocking must not freeze the runtime"
        );

        let offloaded =
            runtime.block_on(async { tokio::task::spawn_blocking(|| run(|| 42)).await });
        assert_eq!(offloaded.expect("blocking task completes"), 42);
    }

    #[test]
    fn scheduler_fiber_is_rejected() {
        dreamvm_fiber::channel::install(dreamvm_fiber::FiberResume::Start);
        let outcome = std::panic::catch_unwind(|| run(|| 42));
        let _ = dreamvm_fiber::channel::take_down();

        let message = panic_message(outcome.expect_err("a fiber must park instead of blocking"));
        assert!(message.contains("DREAM scheduler or fiber"), "{message}");
    }

    #[test]
    fn scheduler_thread_is_rejected_before_the_operation_runs() {
        let ran = std::cell::Cell::new(false);
        let outcome = dreamvm_core_bif::scheduler_thread::with_scheduler_thread(|| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(|| ran.set(true))))
        });

        assert!(!ran.get(), "the scheduler operation must not begin");
        let message = panic_message(outcome.expect_err("a scheduler slot must not block"));
        assert!(message.contains("DREAM scheduler or fiber"), "{message}");
    }
}
