//! Fiber TLS infrastructure, stack recycling, `!Send` locals across yields,
//! panic containment, and `ADR 0033` wrong-thread drop safety.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use dreamvm_alloc::{AllocationCategory, Allocator, VmAccounting};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use dreamvm_fiber::{
    DEFAULT_STACK_BYTES, Delivery, FiberBuild, FiberDesire, FiberHostContext, FiberResume,
    FiberStepOutcome, FiberTerminal, PinnedCoroutine, ProcessExit,
};
use dreamvm_nif::core_codec::encode_to_detached_slab;
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwnerRegistry};
use erly_symbols::Atom;

#[global_allocator]
static GLOBAL: Allocator<std::alloc::System> = Allocator::system();

fn make_host_ctx() -> (FiberHostContext, Arc<CoreResourceOwnerRegistry>) {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let resources = Arc::new(SharedColdResourceTable::new());
    let nodes = Arc::new(NodeIdentityTable::new());
    let owners = Arc::new(CoreResourceOwnerRegistry::new());
    let cpid = CorePid::new(0, 1);
    let local_node = Atom::known("nonode@nohost");
    let ctx = FiberHostContext {
        vm_id: 1,
        raw_pid: cpid.raw(),
        resource_owner: owners.owner_for(cpid),
        atoms,
        resources,
        nodes,
        local_node,
        creation: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        beam_enabled: false,
        timers: None,
        signals: None,
    };
    (ctx, owners)
}

fn assert_fiber_allocation_lifetime(complete: bool) {
    for _ in 0..2 {
        let (host_ctx, _owners) = make_host_ctx();
        let accounting = VmAccounting::new();
        accounting.certify_complete_contexts(GLOBAL.observe_global().unwrap());
        accounting
            .context(AllocationCategory::Processes)
            .with_scope(|| {
                let mut fibers = Vec::new();
                for _ in 0..12 {
                    let coro = PinnedCoroutine::from_body(
                        FiberBuild {
                            label: "allocation-lifetime".to_owned(),
                            stack_bytes: DEFAULT_STACK_BYTES,
                        },
                        |_fiber| Ok(()),
                    )
                    .unwrap();
                    coro.set_host_context(host_ctx.clone());
                    fibers.push(coro);
                }
                for mut fiber in fibers {
                    if complete {
                        let out = fiber.step(FiberResume::Start);
                        assert!(matches!(
                            out,
                            FiberStepOutcome::Completed(FiberTerminal::Normal)
                        ));
                    }
                    drop(fiber);
                }
            });
        drop(host_ctx);
        let released = accounting.snapshot().unwrap();
        assert_eq!(released.total, 0, "fiber VM fully retires: {released:?}");
    }
}

#[test]
fn completed_fibers_release_original_vm_allocations() {
    assert_fiber_allocation_lifetime(true);
}

#[test]
fn unstarted_fibers_release_original_vm_allocations() {
    assert_fiber_allocation_lifetime(false);
}

#[test]
fn cancelled_parked_fibers_release_original_vm_allocations() {
    for _ in 0..2 {
        let (host_ctx, _owners) = make_host_ctx();
        let accounting = VmAccounting::new();
        accounting.certify_complete_contexts(GLOBAL.observe_global().unwrap());
        let dropped = Arc::new(AtomicUsize::new(0));
        struct DropCounter(Arc<AtomicUsize>, #[expect(dead_code)] Rc<()>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        accounting
            .context(AllocationCategory::Processes)
            .with_scope(|| {
                let mut fibers = Vec::new();
                for _ in 0..12 {
                    let dropped_clone = Arc::clone(&dropped);
                    let mut coro = PinnedCoroutine::from_body(
                        FiberBuild {
                            label: "parked-allocation-lifetime".to_owned(),
                            stack_bytes: DEFAULT_STACK_BYTES,
                        },
                        move |fiber| {
                            let _guard = DropCounter(dropped_clone, Rc::new(()));
                            let _ = fiber.recv_raw();
                            Ok(())
                        },
                    )
                    .unwrap();
                    coro.set_host_context(host_ctx.clone());
                    assert!(matches!(
                        coro.step(FiberResume::Start),
                        FiberStepOutcome::Yielded(ref d)
                            if matches!(**d, FiberDesire::Recv { deadline: None })
                    ));
                    fibers.push(coro);
                }
                drop(fibers);
            });
        drop(host_ctx);
        assert_eq!(dropped.load(Ordering::SeqCst), 12);
        let released = accounting.snapshot().unwrap();
        assert_eq!(
            released.total, 0,
            "cancelled parked fiber VM fully retires: {released:?}"
        );
    }
}

#[test]
fn default_stack_is_recycled_on_same_thread() {
    std::thread::spawn(|| {
        let (host_ctx, _owners) = make_host_ctx();
        let run_and_sample_sp = |stack_bytes: usize| -> usize {
            let sp = Arc::new(AtomicUsize::new(0));
            let sp_clone = Arc::clone(&sp);
            let mut coro = PinnedCoroutine::from_body(
                FiberBuild {
                    label: "stack-reuse".to_owned(),
                    stack_bytes,
                },
                move |_fiber| {
                    let local = 0_u64;
                    let addr = std::hint::black_box(&local as *const u64 as usize);
                    sp_clone.store(addr, Ordering::SeqCst);
                    Ok(())
                },
            )
            .unwrap();
            coro.set_host_context(host_ctx.clone());
            assert!(matches!(
                coro.step(FiberResume::Start),
                FiberStepOutcome::Completed(FiberTerminal::Normal)
            ));
            drop(coro);
            sp.load(Ordering::SeqCst)
        };

        let first = run_and_sample_sp(DEFAULT_STACK_BYTES);
        let second = run_and_sample_sp(DEFAULT_STACK_BYTES);
        assert_ne!(first, 0);
        assert_eq!(
            first, second,
            "sequential default-stack fibers on the same thread should reuse the pooled stack"
        );
    })
    .join()
    .unwrap();
}

#[test]
fn completed_fiber_dropped_on_foreign_thread_recycles_stack_on_owning_thread() {
    std::thread::spawn(|| {
        let (host_ctx, _owners) = make_host_ctx();
        let first_sp = Arc::new(AtomicUsize::new(0));
        let first_sp_clone = Arc::clone(&first_sp);
        let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), move |_fiber| {
            let local = 0_u64;
            first_sp_clone.store(
                std::hint::black_box(&local as *const u64 as usize),
                Ordering::SeqCst,
            );
            Ok(())
        })
        .unwrap();
        coro.set_host_context(host_ctx.clone());
        assert!(matches!(
            coro.step(FiberResume::Start),
            FiberStepOutcome::Completed(FiberTerminal::Normal)
        ));

        // Move the already-completed coroutine to another thread and drop it there.
        std::thread::spawn(move || drop(coro)).join().unwrap();

        // The owning thread should already have recycled the completed stack.
        let second_sp = Arc::new(AtomicUsize::new(0));
        let second_sp_clone = Arc::clone(&second_sp);
        let mut coro2 = PinnedCoroutine::from_body(FiberBuild::default(), move |_fiber| {
            let local = 0_u64;
            second_sp_clone.store(
                std::hint::black_box(&local as *const u64 as usize),
                Ordering::SeqCst,
            );
            Ok(())
        })
        .unwrap();
        coro2.set_host_context(host_ctx);
        assert!(matches!(
            coro2.step(FiberResume::Start),
            FiberStepOutcome::Completed(FiberTerminal::Normal)
        ));
        assert_eq!(
            first_sp.load(Ordering::SeqCst),
            second_sp.load(Ordering::SeqCst),
            "completed stack should be recycled on owning thread before foreign-thread drop"
        );
    })
    .join()
    .unwrap();
}

#[test]
fn oversized_stack_request_returns_invalid_input_error() {
    let err = match PinnedCoroutine::from_body(
        FiberBuild {
            label: "oversized".to_owned(),
            stack_bytes: usize::MAX,
        },
        |_fiber| Ok(()),
    ) {
        Ok(_) => panic!("usize::MAX stack size must return a typed io::Error"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn overlong_fiber_exit_reason_does_not_publish_invalid_atom() {
    let (host_ctx, _owners) = make_host_ctx();

    // Exact 255-char atom name is valid and publishes as Stopped.
    let valid_255 = "a".repeat(255);
    let mut ok_coro = PinnedCoroutine::from_body(FiberBuild::default(), {
        let valid = valid_255.clone();
        move |_fiber| Err(ProcessExit::stop(valid))
    })
    .unwrap();
    ok_coro.set_host_context(host_ctx.clone());
    assert_eq!(
        match ok_coro.step(FiberResume::Start) {
            FiberStepOutcome::Completed(t) => t,
            other => panic!("expected Completed, got {other:?}"),
        },
        FiberTerminal::Stopped {
            reason: valid_255,
            shutdown_detail: None
        },
    );

    // 256-char reason exceeds OTP's atom cap and must not publish as Stopped.
    let invalid_256 = "b".repeat(256);
    let mut bad_coro = PinnedCoroutine::from_body(FiberBuild::default(), move |_fiber| {
        Err(ProcessExit::stop(invalid_256))
    })
    .unwrap();
    bad_coro.set_host_context(host_ctx);
    match bad_coro.step(FiberResume::Start) {
        FiberStepOutcome::Completed(FiberTerminal::Panicked(msg)) => {
            assert!(msg.len() <= dreamvm_resources::native_panic::MAX_PANIC_MSG_BYTES);
            assert!(msg.contains("atom"));
        }
        other => panic!("expected Panicked for >255-char exit reason, got {other:?}"),
    }
}

#[test]
#[should_panic(expected = "FiberResume::Start")]
fn first_step_rejects_non_start_resume_payload() {
    let (host_ctx, _owners) = make_host_ctx();
    let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), |_fiber| Ok(())).unwrap();
    coro.set_host_context(host_ctx);
    let _ = coro.step(FiberResume::Slept);
}

#[test]
fn missing_park_desire_finalizes_coroutine_on_pinned_thread() {
    let (host_ctx, _owners) = make_host_ctx();
    let dropped = Arc::new(AtomicUsize::new(0));
    let dropped_clone = Arc::clone(&dropped);
    struct Guard(Arc<AtomicUsize>, #[expect(dead_code)] Rc<()>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), move |fiber| {
        let _guard = Guard(dropped_clone, Rc::new(()));
        // Clear the ambient channel from inside the body, then trip the
        // teardown verb limit so the coroutine suspends without recording a desire.
        let _ = dreamvm_fiber::channel::take_down();
        for _ in 0..=dreamvm_fiber::MAX_TEARDOWN_VERBS {
            let _ = fiber.send(fiber.raw_pid(), 1_u64);
        }
        Ok(())
    })
    .unwrap();
    coro.set_host_context(host_ctx);
    match coro.step(FiberResume::Start) {
        FiberStepOutcome::Completed(FiberTerminal::Panicked(msg)) => {
            assert!(msg.contains("without a park desire"));
        }
        other => panic!("expected Panicked terminal, got {other:?}"),
    }
    // The coroutine must already be finalized before `step` returns `Completed`.
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    let step_again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        coro.step(FiberResume::Slept)
    }));
    assert!(
        step_again.is_err(),
        "completed coroutine must not remain resumable after missing-desire termination"
    );
}

#[test]
fn stackful_non_send_rc_across_yield_and_same_thread_cancellation_drop() {
    let (host_ctx, _owners) = make_host_ctx();
    let atoms = Arc::clone(&host_ctx.atoms);

    // 1. `!Send` `Rc<Cell<u64>>` held across `fiber.recv::<u64>()` suspension!
    let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), |fiber| {
        let local_rc = Rc::new(Cell::new(10_u64));
        if let Delivery::Info(v) = fiber.recv::<u64>() {
            local_rc.set(local_rc.get() + v);
        }
        assert_eq!(local_rc.get(), 42);
        Err(ProcessExit::stop("done_42"))
    })
    .unwrap();
    coro.set_host_context(host_ctx.clone());

    let step1 = coro.step(FiberResume::Start);
    assert!(matches!(
        step1,
        FiberStepOutcome::Yielded(ref d) if matches!(**d, FiberDesire::Recv { deadline: None })
    ));

    let msg_slab = encode_to_detached_slab(&32_u64, atoms, None).unwrap();
    let step2 = coro.step(FiberResume::Message(Ok(Box::new(msg_slab))));
    assert_eq!(
        match step2 {
            FiberStepOutcome::Completed(t) => t,
            other => panic!("expected completion, got {other:?}"),
        },
        FiberTerminal::Stopped {
            reason: "done_42".to_owned(),
            shutdown_detail: None
        },
    );

    // 2. Same-thread cancellation drop unwinds suspended stack frames and runs `Drop`!
    let dropped_count = Arc::new(AtomicUsize::new(0));
    let dropped_clone = Arc::clone(&dropped_count);
    struct Guard(Arc<AtomicUsize>, #[expect(dead_code)] Rc<()>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let mut parked = PinnedCoroutine::from_body(FiberBuild::default(), move |fiber| {
        let _guard = Guard(dropped_clone, Rc::new(()));
        let _ = fiber.recv::<u64>();
        Ok(())
    })
    .unwrap();
    parked.set_host_context(host_ctx);
    assert!(matches!(
        parked.step(FiberResume::Start),
        FiberStepOutcome::Yielded(ref d) if matches!(**d, FiberDesire::Recv { .. })
    ));
    drop(parked);
    assert_eq!(dropped_count.load(Ordering::SeqCst), 1);
}

#[test]
fn panic_containment_and_wrong_thread_drop_containment() {
    let (host_ctx, _owners) = make_host_ctx();

    // 1. Panic inside coroutine is caught and over-limit UTF-8 messages are truncated cleanly.
    let mut panicking = PinnedCoroutine::from_body(FiberBuild::default(), |_fiber| {
        panic!("deliberate stackful fiber panic")
    })
    .unwrap();
    panicking.set_host_context(host_ctx.clone());
    match panicking.step(FiberResume::Start) {
        FiberStepOutcome::Completed(FiberTerminal::Panicked(msg)) => {
            assert!(msg.contains("deliberate stackful fiber panic"));
        }
        other => panic!("expected Panicked terminal, got {other:?}"),
    }

    let long_utf8 = "é".repeat(200);
    let mut long_panicking =
        PinnedCoroutine::from_body(FiberBuild::default(), move |_fiber| panic!("{long_utf8}"))
            .unwrap();
    long_panicking.set_host_context(host_ctx.clone());
    match long_panicking.step(FiberResume::Start) {
        FiberStepOutcome::Completed(FiberTerminal::Panicked(msg)) => {
            assert!(
                msg.len() <= dreamvm_resources::native_panic::MAX_PANIC_MSG_BYTES,
                "panic message must be capped at {} bytes, got {}",
                dreamvm_resources::native_panic::MAX_PANIC_MSG_BYTES,
                msg.len()
            );
            assert_eq!(msg.len(), 256);
            assert!(msg.chars().all(|c| c == 'é'));
        }
        other => panic!("expected Panicked terminal, got {other:?}"),
    }

    // 2. Wrong-thread drop leaks stack rather than running thread-affine `!Send` destructors!
    let entered = Arc::new(AtomicUsize::new(0));
    let entered_clone = Arc::clone(&entered);
    let foreign_drop_ran = Arc::new(AtomicUsize::new(0));
    let foreign_drop_clone = Arc::clone(&foreign_drop_ran);
    struct NonSendGuard(Arc<AtomicUsize>, #[expect(dead_code)] Rc<()>);
    impl Drop for NonSendGuard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let mut started = PinnedCoroutine::from_body(FiberBuild::default(), move |fiber| {
        let _g = NonSendGuard(foreign_drop_clone, Rc::new(()));
        entered_clone.fetch_add(1, Ordering::SeqCst);
        let _ = fiber.recv_raw();
        Ok(())
    })
    .unwrap();
    started.set_host_context(host_ctx);
    assert!(matches!(
        started.step(FiberResume::Start),
        FiberStepOutcome::Yielded(ref d) if matches!(**d, FiberDesire::Recv { deadline: None })
    ));
    assert_eq!(entered.load(Ordering::SeqCst), 1);

    std::thread::spawn(move || {
        drop(started);
    })
    .join()
    .expect("wrong-thread drop must not panic or run !Send destructors");
    assert_eq!(foreign_drop_ran.load(Ordering::SeqCst), 0);
}

#[test]
fn failed_channel_admission_does_not_pin_unstarted_coroutine() {
    let (host_ctx, _owners) = make_host_ctx();
    let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), |_fiber| Ok(())).unwrap();
    coro.set_host_context(host_ctx);

    // Occupy the thread's ambient fiber channel so `coro.step` fails admission.
    dreamvm_fiber::channel::install(FiberResume::Start);
    let admission_err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        coro.step(FiberResume::Start)
    }));
    let _ = dreamvm_fiber::channel::take_down();
    assert!(
        admission_err.is_err(),
        "step must fail when a fiber channel is already installed on this thread"
    );

    // Because the first step never entered the coroutine, it must remain unpinned
    // and runnable on another thread.
    let outcome = std::thread::spawn(move || coro.step(FiberResume::Start))
        .join()
        .expect("unstarted coroutine must not stay pinned after channel admission failure");
    assert!(matches!(
        outcome,
        FiberStepOutcome::Completed(FiberTerminal::Normal)
    ));
}

#[test]
fn same_thread_teardown_while_channel_installed_unwinds_without_corrupting_outer_channel() {
    let (host_ctx, _owners) = make_host_ctx();
    let dropped = Arc::new(AtomicUsize::new(0));
    let dropped_clone = Arc::clone(&dropped);
    struct Guard(Arc<AtomicUsize>, #[expect(dead_code)] Rc<()>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let mut parked = PinnedCoroutine::from_body(FiberBuild::default(), move |fiber| {
        let _guard = Guard(dropped_clone, Rc::new(()));
        let _ = fiber.recv_raw();
        Ok(())
    })
    .unwrap();
    parked.set_host_context(host_ctx);
    assert!(matches!(
        parked.step(FiberResume::Start),
        FiberStepOutcome::Yielded(ref d) if matches!(**d, FiberDesire::Recv { deadline: None })
    ));

    // Simulate another fiber's active channel on the same thread when `parked` drops.
    dreamvm_fiber::channel::install(FiberResume::Slept);
    drop(parked);

    assert_eq!(
        dropped.load(Ordering::SeqCst),
        1,
        "parked fiber must unwind its stack on same-thread drop even if another channel is active"
    );
    assert!(
        dreamvm_fiber::channel::is_installed(),
        "outer channel must remain installed after dropping another fiber"
    );
    assert!(
        matches!(dreamvm_fiber::channel::take_resume(), FiberResume::Slept),
        "outer channel's resume payload must remain untouched"
    );
    let _ = dreamvm_fiber::channel::take_down();
}

#[test]
fn panicking_panic_payload_drop_is_contained_in_step_and_teardown() {
    struct BombPayload;
    impl Drop for BombPayload {
        fn drop(&mut self) {
            panic!("panic payload destructor exploded");
        }
    }

    let (host_ctx, _owners) = make_host_ctx();

    // 1. Custom panic payload whose Drop panics during `step`.
    let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), |_fiber| {
        std::panic::panic_any(BombPayload);
    })
    .unwrap();
    coro.set_host_context(host_ctx.clone());
    match coro.step(FiberResume::Start) {
        FiberStepOutcome::Completed(FiberTerminal::Panicked(msg)) => {
            assert_eq!(msg, "non-string panic payload");
        }
        other => panic!("expected Panicked terminal, got {other:?}"),
    }

    // 2. Same-thread cancellation drop where the resumed fiber catches cancellation
    //    and then panics with BombPayload (returned from `catch_unwind` in teardown).
    let mut parked = PinnedCoroutine::from_body(FiberBuild::default(), |fiber| {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = fiber.recv_raw();
        }));
        std::panic::panic_any(BombPayload);
    })
    .unwrap();
    parked.set_host_context(host_ctx);
    assert!(matches!(
        parked.step(FiberResume::Start),
        FiberStepOutcome::Yielded(ref d) if matches!(**d, FiberDesire::Recv { deadline: None })
    ));
    drop(parked);
}

#[test]
fn unstarted_fiber_drop_contains_panicking_capture_destructor() {
    struct PanickingCapture {
        caught_flag: Arc<AtomicBool>,
    }
    impl Drop for PanickingCapture {
        fn drop(&mut self) {
            self.caught_flag.store(
                dreamvm_resources::native_panic::in_caught_dispatch(),
                Ordering::Release,
            );
            panic!("unstarted fiber capture destructor exploded");
        }
    }

    let caught_flag = Arc::new(AtomicBool::new(false));
    let capture = PanickingCapture {
        caught_flag: Arc::clone(&caught_flag),
    };
    let coro = PinnedCoroutine::from_body(FiberBuild::default(), move |_fiber| {
        let _keep = &capture;
        Ok(())
    })
    .unwrap();
    // Dropping an unstarted fiber must contain panics from its captured
    // closure state, inside a marked caught-dispatch region so the daemon
    // panic hook stays quiet.
    drop(coro);
    assert!(
        caught_flag.load(Ordering::Acquire),
        "capture destructor must observe an active caught-dispatch region \
         before panicking"
    );
}
