//! Application-facing embedding behavior through the public `Vm` API.
//!
//! These tests use `Vm::start`, `VmConfig`, `Vm::node`, and
//! `Vm::stop` without reaching into `SchedulerRuntime` or the scheduler.
//!
//! The main path boots an embedded VM, spawns a native gen server through its
//! `Node`, serves a typed call, and stops gracefully. The remaining cases cover
//! runtime ownership, concurrent VMs, thread admission, and scheduler teardown.
//!
//! Plus the lifecycle guarantees the contract makes: a clean start/stop leaves no
//! running scheduler thread, both runtime-ownership modes serve calls, and
//! concurrent starts produce independent VMs.

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use dreamvm_host_runtime::raw_gen_server::{Call, CallReply, CastReply, GenServer, InfoReply};
use dreamvm_host_runtime::{ProcessSpec, ServiceSpec, ShutdownOutcome, SpawnError, Vm, VmConfig};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn serial_embed_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

#[cfg(target_os = "linux")]
fn current_task_path() -> std::path::PathBuf {
    std::fs::canonicalize("/proc/thread-self").expect("current Linux task path")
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

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        match &call.request {
            EtfTerm::Tuple(els)
                if els.len() == 3
                    && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "sum_req") =>
            {
                let reply = EtfTerm::Integer((int_of(&els[1]) + int_of(&els[2])) as i32);
                call.reply(reply, state)
            }
            _ => call.reply(EtfTerm::Atom(atom("bad_request")), state),
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

fn registered_sum() -> ServiceSpec {
    ServiceSpec::gen_server::<Sum>(EtfTerm::Nil).registered(atom("sum"))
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
/// stop entirely through the public `Vm` surface.
#[test]
fn embedded_vm_serves_a_native_gen_server_call_end_to_end() {
    let _serial = serial_embed_test();
    let vm = Vm::start_blocking(VmConfig::new()).expect("embedded boot");

    // Spawn the service on the running VM off the caller thread, through the Node.
    vm.node()
        .spawn_service_blocking(registered_sum())
        .expect("spawn sum");

    // Serve the typed call end-to-end and decode the reply.
    let reply: i64 = vm
        .node()
        .call_blocking(
            atom("sum"),
            SumReq { a: 20, b: 22 },
            std::time::Duration::from_secs(2),
        )
        .expect("call sum");
    assert_eq!(reply, 42, "the embedded gen_server answered 20 + 22");

    // A second call on the same running VM (a fresh reply alias each time).
    let again: i64 = vm
        .node()
        .call_blocking(
            atom("sum"),
            SumReq { a: 1, b: 2 },
            std::time::Duration::from_secs(2),
        )
        .expect("call sum again");
    assert_eq!(again, 3);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn explicit_zero_shutdown_budget_reports_timeout() {
    let _serial = serial_embed_test();
    let vm = Vm::start_blocking(VmConfig::new().shutdown_timeout(std::time::Duration::ZERO))
        .expect("embedded boot");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::TimedOut);
}

/// The host-lends-a-runtime mode: DREAM's tasks ride the caller's tokio runtime
/// (`.tokio_handle(...)`) instead of DREAM building its own. Same call, served.
#[test]
fn embedded_vm_on_a_lent_runtime_serves_a_call() {
    let _serial = serial_embed_test();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");

    runtime.block_on(async {
        let dream_a =
            Vm::start_blocking(VmConfig::new().tokio_handle(tokio::runtime::Handle::current()))
                .expect("first embedded boot on a lent runtime");
        let dream_b =
            Vm::start_blocking(VmConfig::new().tokio_handle(tokio::runtime::Handle::current()))
                .expect("second embedded boot on the same lent runtime");

        // Spawning + call_blocking park the calling thread, so run them off the
        // async worker while the lent runtime keeps driving the VM.
        let reply = tokio::task::spawn_blocking(move || {
            let sum_a = dream_a
                .node()
                .spawn_service_blocking(registered_sum())
                .expect("spawn sum A");
            let sum_b = dream_b
                .node()
                .spawn_service_blocking(registered_sum())
                .expect("spawn sum B");
            assert_eq!(sum_a.pid(), sum_b.pid());
            assert_eq!(
                sum_a
                    .call_blocking(SumReq { a: 40, b: 2 }, std::time::Duration::from_secs(2))
                    .expect("call sum A"),
                42
            );

            assert_eq!(dream_a.stop_blocking(), ShutdownOutcome::Drained);
            let reply = sum_b
                .call_blocking(SumReq { a: 20, b: 22 }, std::time::Duration::from_secs(2))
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
fn blocking_lifecycle_hands_off_a_multi_thread_runtime_worker() {
    let _serial = serial_embed_test();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("test runtime");

    runtime.block_on(async {
        let vm =
            Vm::start_blocking(VmConfig::new().tokio_handle(tokio::runtime::Handle::current()))
                .expect("blocking boot hands off the only worker");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    });
}

#[test]
fn current_thread_runtime_uses_async_lifecycle_instead_of_blocking_directly() {
    let _serial = serial_embed_test();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");

    let direct = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.block_on(async { Vm::start_blocking(VmConfig::new()) })
    }));
    assert!(
        direct.is_err(),
        "a current-thread runtime cannot hand off its only worker"
    );

    runtime.block_on(async {
        let vm = Vm::start(VmConfig::new().tokio_handle(tokio::runtime::Handle::current()))
            .await
            .expect("async boot uses Tokio's blocking pool");
        assert_eq!(
            vm.stop().await.expect("shutdown task completes"),
            ShutdownOutcome::Drained
        );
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
        let vm = Vm::start_blocking(
            VmConfig::new()
                .tokio_handle(tokio::runtime::Handle::current())
                .thread_ceiling(1),
        )
        .expect("embedded boot on a lent runtime");

        tokio::task::spawn_blocking(move || {
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let first = ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                let _ = release_rx.recv();
                Ok(())
            })
            .registered(atom("first"));
            vm.node()
                .spawn_process_blocking(first)
                .expect("first thread starts");

            let overflow = ProcessSpec::thread(|mut ctx| {
                ctx.ready();
                Ok(())
            })
            .registered(atom("overflow"));
            assert!(matches!(
                vm.node().spawn_process_blocking(overflow),
                Err(SpawnError::ThreadPoolSaturated { ceiling: 1 })
            ));

            release_tx.send(()).expect("release first thread");
            assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        })
        .await
        .expect("blocking task joins");
    });
}

/// Clean teardown: [`Vm::stop_blocking`] joins this VM's scheduler thread
/// before it returns. The owned runtime's workers may still tear down in the
/// background.
#[cfg(target_os = "linux")]
#[test]
fn start_stop_round_trip_leaks_no_scheduler_thread() {
    let _serial = serial_embed_test();

    for _ in 0..3 {
        let vm = Vm::start_blocking(VmConfig::new()).expect("boot");
        let (task_tx, task_rx) = std::sync::mpsc::sync_channel(1);
        vm.node()
            .spawn_process_blocking(
                ProcessSpec::fiber(move |_fiber| {
                    task_tx
                        .send(current_task_path())
                        .expect("test receives this VM's scheduler task");
                    Ok(())
                })
                .registered(atom("scheduler_task_probe")),
            )
            .expect("scheduler task probe starts");
        let task = task_rx.recv().expect("probe reported its Linux task path");
        assert!(task.exists(), "this VM's scheduler task is live");

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        let mut went_down = false;
        for _ in 0..200 {
            if !task.exists() {
                went_down = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            went_down,
            "stop_blocking() did not join this VM's scheduler thread"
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
            Vm::start_blocking(VmConfig::new()).expect("racing embedded boot")
        })
    };
    let first = start(barrier.clone());
    let second = start(barrier.clone());
    barrier.wait();

    let first = first.join().expect("first boot thread joins");
    let second = second.join().expect("second boot thread joins");
    first
        .node()
        .spawn_service_blocking(registered_sum())
        .expect("first racing VM serves work");
    second
        .node()
        .spawn_service_blocking(registered_sum())
        .expect("second racing VM serves work");
    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
}
