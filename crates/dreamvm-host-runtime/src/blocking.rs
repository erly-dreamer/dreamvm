#![forbid(unsafe_code)]

//! Shared execution boundary for synchronous application APIs.

/// Run one synchronous operation without starving a Tokio executor.
///
/// Outside Tokio this calls `operation` directly. On a multi-thread Tokio
/// worker, `block_in_place` hands the worker core to another thread for the
/// duration of the call. A `spawn_blocking` closure is already a blocking
/// region and is accepted by `block_in_place` in either runtime flavor.
///
/// On a single-threaded Tokio `current_thread` runtime, `block_in_place`
/// panics before entering the closure. This function catches that panic and
/// replaces it with an actionable DREAM message pointing to the async
/// alternative, `spawn_blocking`, or `#[tokio::test(flavor = "multi_thread")]`.
/// A user panic inside `operation()` propagates untouched.
///
/// DREAM scheduler slots and fibers cannot use this escape hatch: their VM
/// would need the same thread to make progress on the operation being awaited.
///
/// # Panics
///
/// Panics if called from a DREAM scheduler thread or while a fiber body is
/// executing on the calling thread (the fiber's installed per-step channel
/// marks it), or if called directly on a single-threaded Tokio current-thread
/// runtime (or from `tokio::spawn` on a current-thread runtime). A fiber that
/// has parked and returned to its host is outside the active step and is not
/// rejected.
#[doc(hidden)]
#[track_caller]
pub fn run<R>(operation: impl FnOnce() -> R) -> R {
    let on_fiber = {
        #[cfg(feature = "fiber")]
        {
            dreamvm_fiber::channel::is_installed()
        }
        #[cfg(not(feature = "fiber"))]
        {
            false
        }
    };
    assert!(
        !dreamvm_core_bif::scheduler_thread::is_scheduler_thread() && !on_fiber,
        "a blocking DREAM API cannot run on a DREAM scheduler or fiber; use its async or fiber counterpart"
    );
    #[cfg(feature = "tokio")]
    {
        let mut entered = false;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tokio::task::block_in_place(|| {
                entered = true;
                operation()
            })
        }));
        match result {
            Ok(value) => value,
            Err(_) if !entered => panic!(
                "cannot call a DREAM *_blocking API directly on a single-threaded Tokio \
                 runtime (such as #[tokio::test]); use the async method (e.g. \
                 Vm::start(...).await, node.eval(...).await), run inside \
                 tokio::task::spawn_blocking, or use #[tokio::test(flavor = \"multi_thread\")]"
            ),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
    #[cfg(not(feature = "tokio"))]
    {
        operation()
    }
}

#[cfg(test)]
mod tests {
    use super::run;

    #[cfg(any(feature = "tokio", feature = "fiber"))]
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

    #[cfg(feature = "tokio")]
    #[test]
    fn multi_thread_runtime_hands_off_the_worker() {
        use std::time::Duration;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build multi-thread runtime");

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocked = runtime.spawn(async move {
            run(|| {
                entered_tx.send(()).expect("signal blocking region");
                release_rx.recv().expect("wait for second task");
                7
            })
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the worker entered the blocking region within 5s");

        // The sole worker core must be handed off: a second task completes
        // while the first task is blocked on this thread.
        let (second_tx, second_rx) = std::sync::mpsc::channel();
        runtime.spawn(async move { second_tx.send(()).expect("report second task") });
        second_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the second task ran on the handed-off worker");

        release_tx.send(()).expect("release blocked worker");
        let joined = runtime
            .block_on(async { tokio::time::timeout(Duration::from_secs(5), blocked).await })
            .expect("the blocked task finished within 5s")
            .expect("join blocked task");
        assert_eq!(joined, 7);
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn current_thread_block_on_panics_with_dream_message() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread runtime");

        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runtime.block_on(async { run(|| 42) })
        }))
        .expect_err("current-thread runtime must reject direct blocking");
        let msg = panic_message(panic);
        assert!(
            msg.contains("DREAM") && msg.contains("*_blocking"),
            "must emit DREAM's actionable message, got: {msg}"
        );
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn current_thread_tokio_spawn_panics_with_dream_message() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread runtime");

        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runtime.block_on(async {
                tokio::spawn(async { run(|| 42) })
                    .await
                    .expect("join spawned task")
            })
        }))
        .expect_err("tokio::spawn on current-thread must reject blocking");
        let msg = panic_message(panic);
        assert!(
            msg.contains("DREAM") && msg.contains("*_blocking"),
            "must emit DREAM's actionable message, got: {msg}"
        );
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn current_thread_spawn_blocking_succeeds() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread runtime");

        let spawned = runtime.block_on(async { tokio::task::spawn_blocking(|| run(|| 42)).await });
        assert_eq!(spawned.expect("join spawn_blocking"), 42);
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn multi_thread_user_panic_propagates_untouched() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build multi-thread runtime");

        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runtime.block_on(async { run(|| panic!("user error")) })
        }))
        .expect_err("user panic must propagate");
        assert_eq!(panic_message(panic), "user error");
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn current_thread_spawn_blocking_user_panic_propagates_untouched() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread runtime");

        let panic = runtime
            .block_on(async { tokio::task::spawn_blocking(|| run(|| panic!("user error"))).await })
            .expect_err("user panic must propagate")
            .into_panic();
        let msg = panic_message(panic);
        assert_eq!(msg, "user error", "user panic must propagate untouched");
    }

    #[cfg(feature = "fiber")]
    #[test]
    fn installed_fiber_channel_is_rejected() {
        dreamvm_fiber::channel::install(dreamvm_fiber::FiberResume::Start);
        let result = std::panic::catch_unwind(|| run(|| 42));
        let _ = dreamvm_fiber::channel::take_down();

        let panic = result.expect_err("installed fiber channel must reject blocking calls");
        assert!(panic_message(panic).contains("scheduler or fiber"));
    }
}
