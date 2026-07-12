//! Embedded mode (v0.8 E7): the `gateway`-shaped example under test.
//!
//! The whole `14-embedding.md` product frame, exercised through the PUBLIC
//! embedding surface only -- `Dream::start` / `DreamConfig` / `Dream::node` /
//! `Dream::stop`, no `HeadlessVm`, no raw `Scheduler`. This is what a Rust binary
//! that links DREAM "the way SQLite links into an app" actually writes:
//!
//! 1. Boot the headless VM (rung 1: embedded logic + native supervision, no
//!    distribution) from a Rust `main`.
//! 2. Spawn a native gen_server on the running VM through the `Node`.
//! 3. Serve a typed call end-to-end, off the VM thread, and decode the reply.
//! 4. Stop gracefully.
//!
//! Plus the lifecycle guarantees the contract makes: a clean start/stop leaves no
//! running scheduler thread, the two runtime-ownership modes both serve calls, and
//! the one-`Dream`-per-process rule refuses a concurrent second boot.

use dreamvm_host_runtime::{
    BootError, Dream, DreamConfig, ProcessSpec, ShutdownOutcome, SpawnProcessError,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::Atom;

fn exclusive_vm() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn int_of(t: &EtfTerm) -> i64 {
    match t {
        EtfTerm::SmallInteger(n) => i64::from(*n),
        EtfTerm::Integer(n) => i64::from(*n),
        other => panic!("expected an integer, got {other:?}"),
    }
}

/// The embedded business logic: a native gen_server answering `{A, B}` with
/// `A + B`. In a real embedder this is the hot-reloadable supervised service; here
/// it stands in for "the gateway's request handler".
struct Sum;

impl GenServer for Sum {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        match &envelope.request {
            EtfTerm::Tuple(els)
                if els.len() == 3
                    && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "sum_req") =>
            {
                CallReply::Reply {
                    reply_term: EtfTerm::Integer((int_of(&els[1]) + int_of(&els[2])) as i32),
                    state,
                }
            }
            _ => CallReply::Reply {
                reply_term: EtfTerm::Atom(atom("bad_request")),
                state,
            },
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

/// `{sum_req, A, B}` -- the codec tuple `Sum` matches; the reply decodes as `i64`.
#[derive(Encode, Decode, Request, Clone)]
#[term(tuple)]
#[reply(i64)]
struct SumReq {
    a: i64,
    b: i64,
}

/// The flagship rung-1 example: boot, spawn a native service through the `Node`,
/// serve a typed call end-to-end, stop -- entirely through the `Dream` surface.
#[test]
fn embedded_dream_serves_a_native_gen_server_call_end_to_end() {
    let _vm = exclusive_vm();
    let dream = Dream::start(DreamConfig::headless()).expect("headless boot");

    // Spawn the service on the running VM off the caller thread, through the Node.
    dream
        .node()
        .spawn_gen_server::<Sum>(atom("sum"), EtfTerm::Nil)
        .expect("spawn sum");

    // Serve the typed call end-to-end and decode the reply.
    let reply: i64 = dream
        .node()
        .call_blocking(atom("sum"), SumReq { a: 20, b: 22 })
        .expect("call sum");
    assert_eq!(reply, 42, "the embedded gen_server answered 20 + 22");

    // A second call on the same running VM (a fresh reply alias each time).
    let again: i64 = dream
        .node()
        .call_blocking(atom("sum"), SumReq { a: 1, b: 2 })
        .expect("call sum again");
    assert_eq!(again, 3);

    assert_eq!(dream.stop(), ShutdownOutcome::Drained);
}

#[test]
fn explicit_zero_shutdown_budget_reports_timeout() {
    let _vm = exclusive_vm();
    let dream = Dream::start(DreamConfig::headless().shutdown_timeout(std::time::Duration::ZERO))
        .expect("headless boot");

    assert_eq!(dream.stop(), ShutdownOutcome::TimedOut);
}

/// The host-lends-a-runtime mode: DREAM's tasks ride the caller's tokio runtime
/// (`.tokio_handle(...)`) instead of DREAM building its own. Same call, served.
#[test]
fn embedded_dream_on_a_lent_runtime_serves_a_call() {
    let _vm = exclusive_vm();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");

    runtime.block_on(async {
        let dream =
            Dream::start(DreamConfig::headless().tokio_handle(tokio::runtime::Handle::current()))
                .expect("headless boot on a lent runtime");

        // Spawning + call_blocking park the calling thread, so run them off the
        // async worker while the lent runtime keeps driving the VM.
        let reply = tokio::task::spawn_blocking(move || {
            dream
                .node()
                .spawn_gen_server::<Sum>(atom("sum"), EtfTerm::Nil)
                .expect("spawn sum");
            let reply: i64 = dream
                .node()
                .call_blocking(atom("sum"), SumReq { a: 40, b: 2 })
                .expect("call sum");
            dream.stop();
            reply
        })
        .await
        .expect("blocking task joins");

        assert_eq!(reply, 42);
    });
}

#[test]
fn lent_runtime_honors_the_configured_thread_ceiling() {
    let _vm = exclusive_vm();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");

    runtime.block_on(async {
        let dream = Dream::start(
            DreamConfig::headless()
                .tokio_handle(tokio::runtime::Handle::current())
                .thread_ceiling(1),
        )
        .expect("headless boot on a lent runtime");

        tokio::task::spawn_blocking(move || {
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let first = ProcessSpec::thread(atom("first"), move |mut ctx| {
                ctx.ready();
                let _ = release_rx.recv();
                Ok(())
            });
            dream
                .node()
                .spawn_process(first)
                .expect("first thread starts");

            let overflow = ProcessSpec::thread(atom("overflow"), |mut ctx| {
                ctx.ready();
                Ok(())
            });
            assert!(matches!(
                dream.node().spawn_process(overflow),
                Err(SpawnProcessError::PoolSaturated)
            ));

            release_tx.send(()).expect("release first thread");
            dream.stop();
        })
        .await
        .expect("blocking task joins");
    });
}

/// Clean teardown: [`Dream::stop`] joins the scheduler thread synchronously, so
/// no `dreamvm-headless` thread survives a start/stop round trip. Counting live
/// threads by name is exact here -- the scheduler thread is deterministically
/// joined (unlike the owned runtime's workers, which tear down in the background).
#[cfg(target_os = "linux")]
#[test]
fn start_stop_round_trip_leaks_no_scheduler_thread() {
    let _vm = exclusive_vm();

    fn headless_scheduler_threads() -> usize {
        // Linux caps a thread's `comm` at 15 chars, so the "dreamvm-headless"
        // thread name (16) is stored truncated to "dreamvm-headles".
        const COMM: &str = "dreamvm-headles";
        let Ok(entries) = std::fs::read_dir("/proc/self/task") else {
            return 0;
        };
        entries
            .flatten()
            .filter(|e| {
                std::fs::read_to_string(e.path().join("comm"))
                    .map(|c| c.trim() == COMM)
                    .unwrap_or(false)
            })
            .count()
    }

    assert_eq!(
        headless_scheduler_threads(),
        0,
        "no scheduler thread should exist before boot"
    );

    for _ in 0..3 {
        let dream = Dream::start(DreamConfig::headless()).expect("boot");
        // The scheduler thread sets its name shortly after spawn; wait bounded for
        // it to appear (the naming races `start`'s return, but the join at stop is
        // deterministic).
        let mut came_up = false;
        for _ in 0..200 {
            if headless_scheduler_threads() == 1 {
                came_up = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(came_up, "the scheduler thread came up and is named");

        dream.stop();
        // Same physics as the come-up wait: `stop()` JOINED the thread (that
        // part is deterministic), but its /proc entry can linger a few ms
        // under load. Wait bounded for convergence to zero -- a REAL leak
        // never converges, so the assertion still catches it.
        let mut went_down = false;
        for _ in 0..200 {
            if headless_scheduler_threads() == 0 {
                went_down = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            went_down,
            "stop() joined the scheduler thread -- none leaked (count never \
             converged to zero)"
        );
    }
}

/// The one-`Dream`-per-process rule: a second `start` while one is live is refused
/// with [`BootError::AlreadyRunning`]; once the first stops, a fresh start
/// succeeds (the per-VM statics are quiescent again).
#[test]
fn second_concurrent_start_is_refused_then_permitted_after_stop() {
    let _vm = exclusive_vm();
    let first = Dream::start(DreamConfig::headless()).expect("first boot");

    match Dream::start(DreamConfig::headless()) {
        Err(BootError::AlreadyRunning) => {}
        Err(other) => panic!("expected AlreadyRunning, got a different BootError: {other:?}"),
        Ok(_) => panic!("a second concurrent Dream::start must be refused, but it succeeded"),
    }

    first.stop();

    // Sequential start-after-stop is permitted.
    let second = Dream::start(DreamConfig::headless()).expect("boot after the first stopped");
    second.stop();
}

#[test]
fn teardown_keeps_the_process_guard_until_the_scheduler_joins() {
    let _vm = exclusive_vm();
    let dream = Dream::start(DreamConfig::headless()).expect("first boot");
    let node = dream.node().clone();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    let blocker = ProcessSpec::fiber(atom("teardown_blocker"), move |fiber| {
        let _ = fiber.recv::<i64>();
        entered_tx.send(()).expect("report scheduler entry");
        release_rx.recv().expect("release scheduler");
        Ok(())
    });
    let pid = node.spawn_process(blocker).expect("spawn blocking fiber");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    runtime
        .block_on(node.send(pid, 1_i64))
        .expect("wake blocking fiber");
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("fiber entered scheduler");

    let teardown = std::thread::spawn(move || drop(dream));
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
    let mut overlapping = None;
    while std::time::Instant::now() < deadline {
        match Dream::start(DreamConfig::headless()) {
            Err(BootError::AlreadyRunning) => std::thread::yield_now(),
            Err(other) => panic!("unexpected boot error during teardown: {other:?}"),
            Ok(second) => {
                overlapping = Some(second);
                break;
            }
        }
    }

    release_tx.send(()).expect("release scheduler");
    teardown.join().expect("teardown thread joins");
    if let Some(second) = overlapping {
        second.stop();
        panic!("a second Dream started before the first scheduler joined");
    }

    let next = Dream::start(DreamConfig::headless()).expect("boot after teardown");
    next.stop();
}
