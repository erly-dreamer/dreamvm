//! Application-facing embedding behavior through the public `Dream` API.
//!
//! These tests use `Dream::start`, `DreamConfig`, `Dream::node`, and
//! `Dream::stop` without reaching into `SchedulerRuntime` or the scheduler.
//!
//! The main path boots an embedded VM, spawns a native gen server through its
//! `Node`, serves a typed call, and stops gracefully. The remaining cases cover
//! runtime ownership, concurrent VMs, thread admission, and scheduler teardown.
//!
//! Plus the lifecycle guarantees the contract makes: a clean start/stop leaves no
//! running scheduler thread, both runtime-ownership modes serve calls, and
//! concurrent starts produce independent VMs.

use dreamvm_host_runtime::{Dream, DreamConfig, ProcessSpec, ShutdownOutcome, SpawnProcessError};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::Atom;

fn serial_embed_test() -> std::sync::MutexGuard<'static, ()> {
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

/// Boot, spawn a native service through the `Node`, serve a typed call, and
/// stop entirely through the public `Dream` surface.
#[test]
fn embedded_dream_serves_a_native_gen_server_call_end_to_end() {
    let _serial = serial_embed_test();
    let dream = Dream::start_blocking(DreamConfig::new()).expect("embedded boot");

    // Spawn the service on the running VM off the caller thread, through the Node.
    dream
        .node()
        .spawn_gen_server_blocking::<Sum>(atom("sum"), EtfTerm::Nil)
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

    assert_eq!(dream.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn explicit_zero_shutdown_budget_reports_timeout() {
    let _serial = serial_embed_test();
    let dream =
        Dream::start_blocking(DreamConfig::new().shutdown_timeout(std::time::Duration::ZERO))
            .expect("embedded boot");

    assert_eq!(dream.stop_blocking(), ShutdownOutcome::TimedOut);
}

/// The host-lends-a-runtime mode: DREAM's tasks ride the caller's tokio runtime
/// (`.tokio_handle(...)`) instead of DREAM building its own. Same call, served.
#[test]
fn embedded_dream_on_a_lent_runtime_serves_a_call() {
    let _serial = serial_embed_test();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");

    runtime.block_on(async {
        let dream_a = Dream::start_blocking(
            DreamConfig::new().tokio_handle(tokio::runtime::Handle::current()),
        )
        .expect("first embedded boot on a lent runtime");
        let dream_b = Dream::start_blocking(
            DreamConfig::new().tokio_handle(tokio::runtime::Handle::current()),
        )
        .expect("second embedded boot on the same lent runtime");

        // Spawning + call_blocking park the calling thread, so run them off the
        // async worker while the lent runtime keeps driving the VM.
        let reply = tokio::task::spawn_blocking(move || {
            let sum_a = dream_a
                .node()
                .spawn_gen_server_blocking::<Sum>(atom("sum"), EtfTerm::Nil)
                .expect("spawn sum A");
            let sum_b = dream_b
                .node()
                .spawn_gen_server_blocking::<Sum>(atom("sum"), EtfTerm::Nil)
                .expect("spawn sum B");
            assert_eq!(sum_a.pid(), sum_b.pid());
            assert_eq!(
                sum_a
                    .call_blocking(SumReq { a: 40, b: 2 })
                    .expect("call sum A"),
                42
            );

            assert_eq!(dream_a.stop_blocking(), ShutdownOutcome::Drained);
            let reply = sum_b
                .call_blocking(SumReq { a: 20, b: 22 })
                .expect("sum B remains live after A stops");
            assert_eq!(dream_b.stop_blocking(), ShutdownOutcome::Drained);
            reply
        })
        .await
        .expect("blocking task joins");

        assert_eq!(reply, 42);
    });
}

#[test]
fn lent_runtime_honors_the_configured_thread_ceiling() {
    let _serial = serial_embed_test();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");

    runtime.block_on(async {
        let dream = Dream::start_blocking(
            DreamConfig::new()
                .tokio_handle(tokio::runtime::Handle::current())
                .thread_ceiling(1),
        )
        .expect("embedded boot on a lent runtime");

        tokio::task::spawn_blocking(move || {
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let first = ProcessSpec::thread(atom("first"), move |mut ctx| {
                ctx.ready();
                let _ = release_rx.recv();
                Ok(())
            });
            dream
                .node()
                .spawn_process_blocking(first)
                .expect("first thread starts");

            let overflow = ProcessSpec::thread(atom("overflow"), |mut ctx| {
                ctx.ready();
                Ok(())
            });
            assert!(matches!(
                dream.node().spawn_process_blocking(overflow),
                Err(SpawnProcessError::PoolSaturated)
            ));

            release_tx.send(()).expect("release first thread");
            dream.stop_blocking();
        })
        .await
        .expect("blocking task joins");
    });
}

/// Clean teardown: [`Dream::stop_blocking`] joins the scheduler thread before it
/// returns, so no `dreamvm-scheduler` thread survives a start/stop round trip.
/// Counting live threads by name is exact here. The owned runtime's workers may
/// still tear down in the background.
#[cfg(target_os = "linux")]
#[test]
fn start_stop_round_trip_leaks_no_scheduler_thread() {
    let _serial = serial_embed_test();

    fn scheduler_threads() -> usize {
        // Linux caps a thread's `comm` at 15 chars, so the thread name is
        // stored without its final two characters.
        const COMM: &str = "dreamvm-schedul";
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

    // Other VMs may already exist in the embedding process. This VM must add
    // exactly one scheduler thread and return to the observed baseline.
    let baseline = scheduler_threads();

    for _ in 0..3 {
        let dream = Dream::start_blocking(DreamConfig::new()).expect("boot");
        // The scheduler thread sets its name shortly after spawn; wait bounded for
        // it to appear (the naming races `start`'s return, but the join at stop is
        // deterministic).
        let mut came_up = false;
        for _ in 0..200 {
            if scheduler_threads() == baseline + 1 {
                came_up = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(came_up, "the scheduler thread came up and is named");

        dream.stop_blocking();
        // `stop_blocking()` joined the thread, but its /proc entry can linger briefly
        // under load. Wait for the observed count to return to baseline.
        let mut went_down = false;
        for _ in 0..200 {
            if scheduler_threads() == baseline {
                went_down = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            went_down,
            "stop_blocking() did not restore the scheduler-thread baseline"
        );
    }
}

#[test]
fn racing_starts_both_produce_live_vms() {
    let _serial = serial_embed_test();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let start = |barrier: std::sync::Arc<std::sync::Barrier>| {
        std::thread::spawn(move || {
            barrier.wait();
            Dream::start_blocking(DreamConfig::new()).expect("racing embedded boot")
        })
    };
    let first = start(barrier.clone());
    let second = start(barrier.clone());
    barrier.wait();

    let first = first.join().expect("first boot thread joins");
    let second = second.join().expect("second boot thread joins");
    first
        .node()
        .spawn_gen_server_blocking::<Sum>(atom("sum"), EtfTerm::Nil)
        .expect("first racing VM serves work");
    second
        .node()
        .spawn_gen_server_blocking::<Sum>(atom("sum"), EtfTerm::Nil)
        .expect("second racing VM serves work");
    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
}
