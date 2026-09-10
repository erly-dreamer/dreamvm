//! Executable scheduler-safety checks for attributed dirty BIF shims.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use dreamvm_bif_macro::bif;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::blocking_pool::BlockingPoolAccounting;
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::Term;
use erly_symbols::Atom;

static CURRENT_THREAD_ENTERED: AtomicBool = AtomicBool::new(false);
static CURRENT_THREAD_RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
static NO_RUNTIME_ENTERED: AtomicBool = AtomicBool::new(false);
static NO_RUNTIME_RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
static CANCEL_ENTERED: AtomicBool = AtomicBool::new(false);
static CANCEL_OBSERVED: AtomicBool = AtomicBool::new(false);
static FALLBACK_TEST_LOCK: Mutex<()> = Mutex::new(());
static QUEUED_NATIVE_RAN: AtomicBool = AtomicBool::new(false);
static QUEUED_NATIVE_HARNESS: Mutex<Option<Arc<QueuedNativeHarness>>> = Mutex::new(None);
static PANIC_CONTAINMENT_OBSERVED: AtomicBool = AtomicBool::new(false);

const FALLBACK_WORKERS: usize = 4;

struct QueuedNativeHarness {
    blocker_entered: mpsc::Sender<()>,
    blocker_release: Mutex<mpsc::Receiver<()>>,
    fence_entered: mpsc::Sender<()>,
    fence_release: Mutex<mpsc::Receiver<()>>,
}

struct QueuedNativeCleanup {
    blocker_release: mpsc::Sender<()>,
    fence_release: mpsc::Sender<()>,
}

impl Drop for QueuedNativeCleanup {
    fn drop(&mut self) {
        for _ in 0..FALLBACK_WORKERS {
            let _ = self.blocker_release.send(());
            let _ = self.fence_release.send(());
        }
        dreamvm_resources::blocking_pool::clear_current();
        dreamvm_resources::async_bif::clear_current_pid();
        *QUEUED_NATIVE_HARNESS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

#[bif(
    module = "dirty_runtime_test",
    name = "current_thread",
    arity = 1,
    cost = 1,
    schedule = "dirty_cpu"
)]
fn current_thread_dirty(value: i64, _cancel: CancelToken) -> i64 {
    CURRENT_THREAD_ENTERED.store(true, Ordering::SeqCst);
    CURRENT_THREAD_RELEASE
        .lock()
        .expect("current-thread release lock")
        .take()
        .expect("current-thread release receiver")
        .recv()
        .expect("release current-thread dirty body");
    value + 1
}

#[bif(
    module = "dirty_runtime_test",
    name = "no_runtime",
    arity = 1,
    cost = 1,
    schedule = "dirty_io"
)]
fn no_runtime_dirty(value: i64, _cancel: CancelToken) -> i64 {
    NO_RUNTIME_ENTERED.store(true, Ordering::SeqCst);
    NO_RUNTIME_RELEASE
        .lock()
        .expect("no-runtime release lock")
        .take()
        .expect("no-runtime release receiver")
        .recv()
        .expect("release no-runtime dirty body");
    value + 1
}

#[bif(
    module = "dirty_runtime_test",
    name = "off_slot",
    arity = 1,
    cost = 1,
    schedule = "dirty_cpu"
)]
fn off_slot_dirty(value: i64, cancel: CancelToken) -> i64 {
    assert!(!cancel.is_cancelled(), "off-slot token never cancels");
    value + 1
}

#[bif(
    module = "dirty_runtime_test",
    name = "cancel",
    arity = 0,
    cost = 1,
    schedule = "dirty_cpu"
)]
fn cancellable_dirty(cancel: CancelToken) -> i64 {
    CANCEL_ENTERED.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if cancel.is_cancelled() {
            CANCEL_OBSERVED.store(true, Ordering::SeqCst);
            return 0;
        }
        std::hint::spin_loop();
    }
    1
}

#[bif(
    module = "dirty_runtime_test",
    name = "panic",
    arity = 0,
    cost = 1,
    schedule = "dirty_io"
)]
fn panicking_dirty(_cancel: CancelToken) -> i64 {
    PANIC_CONTAINMENT_OBSERVED.store(dreamvm_resources::in_caught_dispatch(), Ordering::SeqCst);
    panic!("injected dirty worker panic")
}

fn detached_dirty_exception() -> Exception {
    Exception::error_3(Term::int(71), Term::int(72), Term::int(73)).with_synthetic_top_frame(
        Term::int(74),
        Term::int(75),
        Term::int(76),
    )
}

#[bif(
    module = "dirty_runtime_test",
    name = "raise",
    arity = 0,
    cost = 1,
    schedule = "dirty_io"
)]
fn raising_dirty(_cancel: CancelToken) -> Result<i64, Exception> {
    Err(detached_dirty_exception())
}

#[bif(
    module = "dirty_runtime_test",
    name = "saturation",
    arity = 0,
    cost = 1,
    schedule = "dirty_io"
)]
fn saturating_dirty(cancel: CancelToken) -> i64 {
    while !cancel.is_cancelled() {
        std::thread::yield_now();
    }
    0
}

#[bif(
    module = "dirty_runtime_test",
    name = "queue_blocker",
    arity = 0,
    cost = 1,
    schedule = "dirty_cpu"
)]
fn queue_blocker_dirty(_cancel: CancelToken) -> i64 {
    let harness = Arc::clone(
        QUEUED_NATIVE_HARNESS
            .lock()
            .expect("queued-native harness lock")
            .as_ref()
            .expect("queued-native harness installed"),
    );
    harness
        .blocker_entered
        .send(())
        .expect("report queue blocker entry");
    harness
        .blocker_release
        .lock()
        .expect("queue blocker release lock")
        .recv()
        .expect("release queue blocker");
    0
}

#[bif(
    module = "dirty_runtime_test",
    name = "queued_cancel",
    arity = 0,
    cost = 1,
    schedule = "dirty_cpu"
)]
fn queued_cancel_dirty(_cancel: CancelToken) -> i64 {
    QUEUED_NATIVE_RAN.store(true, Ordering::Release);
    0
}

#[bif(
    module = "dirty_runtime_test",
    name = "queue_fence",
    arity = 0,
    cost = 1,
    schedule = "dirty_cpu"
)]
fn queue_fence_dirty(_cancel: CancelToken) -> i64 {
    let harness = Arc::clone(
        QUEUED_NATIVE_HARNESS
            .lock()
            .expect("queued-native harness lock")
            .as_ref()
            .expect("queued-native harness installed"),
    );
    harness
        .fence_entered
        .send(())
        .expect("report queue fence entry");
    harness
        .fence_release
        .lock()
        .expect("queue fence release lock")
        .recv()
        .expect("release queue fence");
    0
}

type Trap = Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>>;

fn test_pid() -> dreamvm_term::Pid {
    let node = Atom::from_utf8(b"nonode@nohost").expect("valid node atom");
    dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
}

fn block_on_without_runtime(mut future: Trap) -> Result<Term, Exception> {
    struct ThreadWake(std::thread::Thread);

    impl Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(result) => return result,
            Poll::Pending => std::thread::park(),
        }
    }
}

fn prove_attributed_shim_traps(
    shim: fn(&[Term]) -> NativeOutcome,
    entered: &'static AtomicBool,
    release_slot: &'static Mutex<Option<mpsc::Receiver<()>>>,
    current_thread_runtime: bool,
) {
    entered.store(false, Ordering::SeqCst);
    let (release_tx, release_rx) = mpsc::channel();
    *release_slot.lock().expect("release slot lock") = Some(release_rx);

    let accounting = Arc::new(BlockingPoolAccounting::with_known_pool_size(1));
    let caller_accounting = Arc::clone(&accounting);
    let (returned_tx, returned_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let caller = std::thread::spawn(move || {
        dreamvm_resources::async_bif::set_current_pid(test_pid());
        dreamvm_resources::blocking_pool::set_current(caller_accounting);

        let runtime = current_thread_runtime.then(|| {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("build current-thread runtime")
        });
        let outcome = match runtime.as_ref() {
            Some(runtime) => {
                // Entered on an ordinary host thread, not from a Tokio worker.
                let _entered = runtime.enter();
                shim(&[Term::int(41)])
            }
            None => shim(&[Term::int(41)]),
        };
        returned_tx.send(()).expect("report shim return");

        let result = match outcome {
            NativeOutcome::Trap(future) => {
                let result = match runtime.as_ref() {
                    Some(runtime) => runtime.block_on(future),
                    None => block_on_without_runtime(future),
                };
                result
                    .map_err(|error| format!("dirty trap raised: {error:?}"))
                    .and_then(|term| {
                        term.as_int()
                            .ok_or_else(|| format!("dirty trap returned {term:?}"))
                    })
            }
            other => Err(format!("attributed dirty shim returned inline: {other:?}")),
        };

        dreamvm_resources::blocking_pool::clear_current();
        dreamvm_resources::async_bif::clear_current_pid();
        result_tx.send(result).expect("report dirty result");
    });

    let returned_before_release = returned_rx.recv_timeout(Duration::from_secs(2)).is_ok();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::yield_now();
    }
    let body_started = entered.load(Ordering::SeqCst);
    let tracked_while_blocked = accounting.in_flight() == 1;

    release_tx.send(()).expect("release dirty body");
    let result = result_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("dirty body completes after release");
    caller.join().expect("dirty shim caller exits");

    assert!(
        returned_before_release,
        "dirty shim blocked its scheduler slot"
    );
    assert!(body_started, "dirty worker did not begin before release");
    assert!(
        tracked_while_blocked,
        "dirty worker bypassed VM blocking-pool accounting"
    );
    assert_eq!(result.expect("dirty trap succeeds"), 42);
    assert_eq!(accounting.in_flight(), 0);
}

#[test]
fn attributed_current_thread_runtime_uses_spawn_blocking_trap() {
    prove_attributed_shim_traps(
        current_thread_dirty_shim,
        &CURRENT_THREAD_ENTERED,
        &CURRENT_THREAD_RELEASE,
        true,
    );
}

#[test]
fn attributed_no_runtime_uses_bounded_worker_trap() {
    let _fallback_test_lock = FALLBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    prove_attributed_shim_traps(
        no_runtime_dirty_shim,
        &NO_RUNTIME_ENTERED,
        &NO_RUNTIME_RELEASE,
        false,
    );
}

#[test]
fn off_slot_direct_call_remains_synchronous() {
    match off_slot_dirty_shim(&[Term::int(41)]) {
        NativeOutcome::Return(term) => assert_eq!(term.as_int(), Some(42)),
        other => panic!("off-slot dirty shim must return directly, got {other:?}"),
    }
}

#[test]
fn dropping_no_runtime_trap_cancels_its_worker() {
    let _fallback_test_lock = FALLBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    CANCEL_ENTERED.store(false, Ordering::SeqCst);
    CANCEL_OBSERVED.store(false, Ordering::SeqCst);
    dreamvm_resources::async_bif::set_current_pid(test_pid());
    let outcome = cancellable_dirty_shim(&[]);
    dreamvm_resources::async_bif::clear_current_pid();

    let future = match outcome {
        NativeOutcome::Trap(future) => future,
        other => panic!("attributed dirty shim must trap, got {other:?}"),
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    while !CANCEL_ENTERED.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(CANCEL_ENTERED.load(Ordering::SeqCst));
    drop(future);

    let deadline = Instant::now() + Duration::from_secs(1);
    while !CANCEL_OBSERVED.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(
        CANCEL_OBSERVED.load(Ordering::SeqCst),
        "dropping the trap must cancel the fallback worker"
    );
}

#[test]
fn dropping_queued_native_trap_skips_its_body_before_fallback_start() {
    let _fallback_test_lock = FALLBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    QUEUED_NATIVE_RAN.store(false, Ordering::Release);
    let (blocker_entered_tx, blocker_entered_rx) = mpsc::channel();
    let (blocker_release_tx, blocker_release_rx) = mpsc::channel();
    let (fence_entered_tx, fence_entered_rx) = mpsc::channel();
    let (fence_release_tx, fence_release_rx) = mpsc::channel();
    *QUEUED_NATIVE_HARNESS
        .lock()
        .expect("queued-native harness lock") = Some(Arc::new(QueuedNativeHarness {
        blocker_entered: blocker_entered_tx,
        blocker_release: Mutex::new(blocker_release_rx),
        fence_entered: fence_entered_tx,
        fence_release: Mutex::new(fence_release_rx),
    }));

    let accounting = Arc::new(BlockingPoolAccounting::with_unknown_pool_size());
    dreamvm_resources::async_bif::set_current_pid(test_pid());
    dreamvm_resources::blocking_pool::set_current(Arc::clone(&accounting));
    let _cleanup = QueuedNativeCleanup {
        blocker_release: blocker_release_tx.clone(),
        fence_release: fence_release_tx.clone(),
    };

    let mut blockers = Vec::with_capacity(FALLBACK_WORKERS);
    for _ in 0..FALLBACK_WORKERS {
        match queue_blocker_dirty_shim(&[]) {
            NativeOutcome::Trap(trap) => blockers.push(trap),
            other => panic!("queue blocker must trap, got {other:?}"),
        }
    }
    for _ in 0..FALLBACK_WORKERS {
        blocker_entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("all fallback workers enter blockers");
    }
    assert_eq!(accounting.in_flight(), FALLBACK_WORKERS);

    let queued = match queued_cancel_dirty_shim(&[]) {
        NativeOutcome::Trap(trap) => trap,
        other => panic!("queued native body must trap, got {other:?}"),
    };
    drop(queued);

    // Keep the next complete worker wave parked. Seeing all four fence bodies
    // enter proves the earlier cancelled job has been dequeued and handled,
    // even if a worker was preempted between receiving that job and running it.
    let mut fences = Vec::with_capacity(FALLBACK_WORKERS);
    for _ in 0..FALLBACK_WORKERS {
        match queue_fence_dirty_shim(&[]) {
            NativeOutcome::Trap(trap) => fences.push(trap),
            other => panic!("queue fence must trap, got {other:?}"),
        }
    }

    for _ in 0..FALLBACK_WORKERS {
        blocker_release_tx
            .send(())
            .expect("release fallback blocker");
    }
    for _ in 0..FALLBACK_WORKERS {
        fence_entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("complete fence wave enters after cancelled job");
    }
    assert!(
        !QUEUED_NATIVE_RAN.load(Ordering::Acquire),
        "a native dirty body cancelled while queued must never start"
    );

    for _ in 0..FALLBACK_WORKERS {
        fence_release_tx.send(()).expect("release queue fence");
    }
    for trap in blockers.into_iter().chain(fences) {
        let term = block_on_without_runtime(trap).expect("control dirty body succeeds");
        assert_eq!(term.as_int(), Some(0));
    }

    assert_eq!(accounting.in_flight(), 0);
}

#[test]
fn no_runtime_fallback_saturation_becomes_system_limit() {
    let _fallback_test_lock = FALLBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    const EXPECTED_WORKERS: usize = 4;
    const EXPECTED_QUEUE_CAPACITY: usize = 64;

    let accounting = Arc::new(BlockingPoolAccounting::with_unknown_pool_size());
    dreamvm_resources::async_bif::set_current_pid(test_pid());
    dreamvm_resources::blocking_pool::set_current(Arc::clone(&accounting));

    let mut traps = Vec::with_capacity(EXPECTED_WORKERS + EXPECTED_QUEUE_CAPACITY);
    for _ in 0..EXPECTED_WORKERS {
        match saturating_dirty_shim(&[]) {
            NativeOutcome::Trap(trap) => traps.push(trap),
            other => panic!("fallback operation must trap before saturation, got {other:?}"),
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while accounting.in_flight() < EXPECTED_WORKERS && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(accounting.in_flight(), EXPECTED_WORKERS);

    for _ in 0..EXPECTED_QUEUE_CAPACITY {
        match saturating_dirty_shim(&[]) {
            NativeOutcome::Trap(trap) => traps.push(trap),
            other => panic!("fallback queue slot must admit a trap, got {other:?}"),
        }
    }

    let NativeOutcome::Except(error) = saturating_dirty_shim(&[]) else {
        panic!("one operation beyond the fallback bound must raise")
    };
    assert_eq!(
        error.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("system_limit")
    );

    drop(traps);
    dreamvm_resources::blocking_pool::clear_current();
    dreamvm_resources::async_bif::clear_current_pid();
    let deadline = Instant::now() + Duration::from_secs(2);
    while accounting.in_flight() != 0 && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(accounting.in_flight(), 0);
}

#[test]
fn no_runtime_worker_panic_becomes_rust_panic() {
    let _fallback_test_lock = FALLBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    PANIC_CONTAINMENT_OBSERVED.store(false, Ordering::SeqCst);
    dreamvm_resources::async_bif::set_current_pid(test_pid());
    let outcome = panicking_dirty_shim(&[]);
    dreamvm_resources::async_bif::clear_current_pid();

    let future = match outcome {
        NativeOutcome::Trap(future) => future,
        other => panic!("attributed dirty shim must trap, got {other:?}"),
    };
    let error = block_on_without_runtime(future).expect_err("dirty worker panic must raise");
    assert_eq!(
        error.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("rust_panic")
    );
    assert!(
        PANIC_CONTAINMENT_OBSERVED.load(Ordering::SeqCst),
        "the dirty worker must mark its joined panic as contained before the panic hook runs"
    );
}

#[test]
fn dirty_generated_raise_preserves_the_exact_detached_exception() {
    let _fallback_test_lock = FALLBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    dreamvm_resources::async_bif::set_current_pid(test_pid());
    let outcome = raising_dirty_shim(&[]);
    dreamvm_resources::async_bif::clear_current_pid();

    let future = match outcome {
        NativeOutcome::Trap(future) => future,
        other => panic!("attributed dirty raise must trap, got {other:?}"),
    };
    let exception = block_on_without_runtime(future).expect_err("dirty body must raise");

    assert_eq!(exception, detached_dirty_exception());
}
