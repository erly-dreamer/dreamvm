//! Fiber TLS infrastructure, stack recycling, `!Send` locals across yields,
//! panic containment, and `ADR 0033` wrong-thread drop safety.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_alloc::{AllocationCategory, Allocator, VmAccounting};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use dreamvm_fiber::{
    DEFAULT_STACK_BYTES, Delivery, FiberBuild, FiberDesire, FiberExit, FiberHostContext,
    FiberResume, FiberStepOutcome, FiberTerminal, PinnedCoroutine,
};
use dreamvm_nif::core_codec::encode_to_detached_slab;
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwnerRegistry};
use erly_symbols::{Atom, Pid as ErlPid};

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
        raw_pid: cpid.raw(),
        self_pid: ErlPid::new(local_node.clone(), 1, 0, 1),
        resource_owner: owners.owner_for(cpid),
        atoms,
        resources,
        nodes,
        local_node,
        creation: 1,
        beam_enabled: false,
        timers: None,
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
fn cancelled_pending_fibers_release_original_vm_allocations() {
    assert_fiber_allocation_lifetime(false);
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
        Err(FiberExit::stop("done_42"))
    })
    .unwrap();
    coro.set_host_context(host_ctx.clone());

    let step1 = coro.step(FiberResume::Start);
    assert!(matches!(
        step1,
        FiberStepOutcome::Yielded(ref d) if matches!(**d, FiberDesire::Recv { deadline: None })
    ));

    let msg_slab = encode_to_detached_slab(&32_u64, atoms, None).unwrap();
    let step2 = coro.step(FiberResume::Message(Box::new(msg_slab)));
    assert_eq!(
        match step2 {
            FiberStepOutcome::Completed(t) => t,
            other => panic!("expected completion, got {other:?}"),
        },
        FiberTerminal::Stopped("done_42".to_owned()),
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

    // 1. Panic inside coroutine is caught and truncated cleanly.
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

    // 2. Wrong-thread drop leaks stack rather than running thread-affine `!Send` destructors!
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
        let _ = fiber.recv_raw();
        Ok(())
    })
    .unwrap();
    started.set_host_context(host_ctx);
    let _ = started.step(FiberResume::Start);

    std::thread::spawn(move || {
        drop(started);
    })
    .join()
    .expect("wrong-thread drop must not panic or run !Send destructors");
    assert_eq!(foreign_drop_ran.load(Ordering::SeqCst), 0);
}
