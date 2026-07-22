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
static PANIC_CONTAINMENT_OBSERVED: AtomicBool = AtomicBool::new(false);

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

type Trap = Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>>;

fn test_pid() -> dreamvm_term::Pid {
    let node = Atom::from_utf8(b"nonode@nohost").expect("valid node atom");
    dreamvm_term::Pid::new(erly_symbols::Pid::new(node, 1, 0, 0))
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
fn no_runtime_fallback_saturation_becomes_system_limit() {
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
