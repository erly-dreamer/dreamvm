//! Application-facing embedding behavior through the public `Vm` API.
//!
//! These tests use `Vm::start`, `VmConfig`, `Vm::node`, and
//! `Vm::stop` without reaching into `SchedulerRuntime` or the scheduler.
//!
//! The main path boots an embedded VM, spawns a native gen server through its
//! `Node`, serves a typed call, and stops gracefully. The remaining cases cover
//! runtime ownership, concurrent VMs, thread admission, and scheduler teardown.
//!
//! Lifecycle coverage verifies that clean and failed starts leave no scheduler
//! threads behind, both runtime-ownership modes serve calls, and concurrent
//! starts produce independent VMs.

#[cfg(feature = "beam")]
use std::io::{Cursor, Write};

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

#[cfg(feature = "beam")]
use dreamvm_host_runtime::AtomLimit;
use dreamvm_host_runtime::raw_gen_server::{Call, CallReply, CastReply, GenServer, InfoReply};
#[cfg(feature = "beam")]
use dreamvm_host_runtime::{
    ApplicationBundle, EmbeddedApplication, RuntimeBundle, SchedulerRuntimeService,
    SchedulerTopology, runtime_assembly,
};
use dreamvm_host_runtime::{ProcessSpec, ServiceSpec, ShutdownOutcome, SpawnError, Vm, VmConfig};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
#[cfg(feature = "beam")]
use sha2::{Digest, Sha256};

#[cfg(feature = "beam")]
use dreamvm_code_server::{APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER};

fn serial_embed_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

#[cfg(all(target_os = "linux", feature = "beam"))]
fn scheduler_task_paths() -> Vec<std::path::PathBuf> {
    std::fs::read_dir("/proc/self/task")
        .expect("read Linux tasks")
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let name = std::fs::read_to_string(path.join("comm")).ok()?;
            name.starts_with("dreamvm-sched").then_some(path)
        })
        .collect()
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

#[cfg(feature = "beam")]
fn probe_runtime_bundle() -> RuntimeBundle {
    let app = b"{application, node_eval_probe, [{vsn, \"1.0.0\"}, {modules, [node_eval_probe]}]}.";
    let beam = dreamvm_test_fixtures::fixture_bytes("node_eval_probe");
    // spawn/1 and apply/2 are ordinary pinned OTP wrappers.
    let erlang = dreamvm_test_fixtures::otp_fixture_bytes("erlang")
        .expect("committed pinned erlang wrapper");
    let mut index = format!("{APPLICATION_INDEX_HEADER}\nname=node_eval_probe\nversion=1.0.0\n");
    for (path, bytes) in [
        ("ebin/node_eval_probe.app", app.as_slice()),
        ("ebin/node_eval_probe.beam", beam),
        ("ebin/erlang.beam", erlang),
    ] {
        let digest: String = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        index.push_str(&format!(
            "file={path}\t{}\t{:o}\t{digest}\n",
            bytes.len(),
            APPLICATION_FILE_MODE,
        ));
    }

    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut archive));
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(APPLICATION_FILE_MODE);
        for (path, bytes) in [
            (".dreamvm/index", index.as_bytes()),
            ("ebin/node_eval_probe.app", app.as_slice()),
            ("ebin/node_eval_probe.beam", beam),
            ("ebin/erlang.beam", erlang),
        ] {
            zip.start_file(path, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    let application =
        EmbeddedApplication::from_zip_bytes("node_eval_probe", "1.0.0", archive).unwrap();
    RuntimeBundle::minimal(ApplicationBundle::new([application]).unwrap())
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
#[cfg(feature = "beam")]
fn embedded_vm_reports_and_stops_its_scheduler_topology() {
    let _serial = serial_embed_test();
    let topology = SchedulerTopology::with_online(3, 2).expect("valid topology");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .scheduler_topology(topology)
            .runtime_bundle(probe_runtime_bundle()),
    )
    .expect("multi-scheduler embedded boot");

    let (schedulers, online): (i64, i64) = vm
        .node()
        .eval_blocking(
            "node_eval_probe",
            "scheduler_info",
            &[] as &[i64],
            std::time::Duration::from_secs(2),
        )
        .expect("scheduler topology");
    let scheduler_mask: i64 = vm
        .node()
        .eval_blocking(
            "node_eval_probe",
            "scheduler_mask",
            &[32_i64, 50_000_i64],
            std::time::Duration::from_secs(10),
        )
        .expect("parallel scheduler probe");

    assert_eq!(schedulers, 3);
    assert_eq!(online, 2);
    assert_eq!(
        scheduler_mask, 0b1,
        "fresh descendants remain pinned to their admission owner"
    );
    let parked_mask: i64 = vm
        .node()
        .eval_blocking(
            "node_eval_probe",
            "park_scheduler_workers",
            &[32_i64, 50_000_i64],
            std::time::Duration::from_secs(10),
        )
        .expect("park work across schedulers");
    assert_eq!(
        parked_mask, 0b1,
        "parked descendants retain their fixed admission owner"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "beam")]
fn configured_atom_limit_is_visible_in_a_multi_scheduler_vm() {
    let _serial = serial_embed_test();
    let atom_limit = AtomLimit::new(65_536).expect("supported atom limit");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .atom_limit(atom_limit)
            .scheduler_topology(SchedulerTopology::new(3).expect("valid topology"))
            .runtime_bundle(probe_runtime_bundle()),
    )
    .expect("multi-scheduler embedded boot");

    let reported: i64 = vm
        .node()
        .eval_blocking(
            "node_eval_probe",
            "atom_limit",
            &[] as &[i64],
            std::time::Duration::from_secs(2),
        )
        .expect("real system_info(atom_limit)");

    assert_eq!(reported, i64::from(atom_limit.get()));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "beam")]
fn concurrent_vms_report_independent_atom_limits() {
    let _serial = serial_embed_test();
    let first_limit = AtomLimit::new(32_768).expect("supported atom limit");
    let second_limit = AtomLimit::new(65_536).expect("supported atom limit");
    let first = Vm::start_blocking(
        VmConfig::new()
            .atom_limit(first_limit)
            .runtime_bundle(probe_runtime_bundle()),
    )
    .expect("first VM");
    let second = Vm::start_blocking(
        VmConfig::new()
            .atom_limit(second_limit)
            .runtime_bundle(probe_runtime_bundle()),
    )
    .expect("second VM");

    let read_limit = |vm: &Vm| -> i64 {
        vm.node()
            .eval_blocking(
                "node_eval_probe",
                "atom_limit",
                &[] as &[i64],
                std::time::Duration::from_secs(2),
            )
            .expect("real system_info(atom_limit)")
    };
    assert_eq!(read_limit(&first), i64::from(first_limit.get()));
    assert_eq!(read_limit(&second), i64::from(second_limit.get()));
    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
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

#[cfg(feature = "beam")]
#[test]
fn multi_scheduler_vm_can_borrow_the_host_tokio_runtime() {
    let _serial = serial_embed_test();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .scheduler_topology(SchedulerTopology::with_online(3, 2).unwrap())
            .tokio_handle(runtime.handle().clone()),
    )
    .expect("multi-scheduler boot on a lent runtime");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(
        runtime.block_on(async { tokio::spawn(async { 42 }).await.unwrap() }),
        42,
        "stopping the VM leaves the lent runtime running"
    );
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

/// Clean teardown: explicit stop and `Drop` join all of this VM's scheduler threads
/// before it returns. The owned runtime's workers may still tear down in the
/// background.
#[cfg(all(target_os = "linux", feature = "beam"))]
#[test]
fn stop_and_drop_leak_no_scheduler_threads() {
    let _serial = serial_embed_test();

    for graceful in [true, false] {
        let baseline = scheduler_task_paths();
        let vm = Vm::start_blocking(
            VmConfig::new().scheduler_topology(SchedulerTopology::new(3).unwrap()),
        )
        .expect("boot");
        let tasks: Vec<_> = scheduler_task_paths()
            .into_iter()
            .filter(|task| !baseline.contains(task))
            .collect();
        assert_eq!(tasks.len(), 3, "the VM owns every configured worker");

        if graceful {
            assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        } else {
            drop(vm);
        }
        for _ in 0..200 {
            if tasks.iter().all(|task| !task.exists()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            tasks.iter().all(|task| !task.exists()),
            "VM teardown did not join every scheduler thread"
        );
    }
}

#[cfg(feature = "beam")]
struct NeverStartedService;

#[cfg(feature = "beam")]
impl SchedulerRuntimeService for NeverStartedService {
    fn drive(
        &mut self,
        _scheduler: &mut dreamvm_sched::Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }

    fn begin_shutdown(
        &mut self,
        _scheduler: &mut dreamvm_sched::Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut dreamvm_sched::Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }
}

#[cfg(all(target_os = "linux", feature = "beam"))]
#[test]
fn failed_boot_rolls_back_every_scheduler_thread() {
    let _serial = serial_embed_test();
    let baseline = scheduler_task_paths();
    let config = runtime_assembly::attach_runtime_service(
        VmConfig::new().scheduler_topology(SchedulerTopology::new(3).unwrap()),
        |_, _| {
            Err::<NeverStartedService, _>(std::io::Error::other("injected service boot failure"))
        },
    );

    assert!(Vm::start_blocking(config).is_err());
    // The runtime has joined its Rust thread handles before returning. Linux
    // can retain a just-exited task directory briefly under load, so use the
    // same bounded OS-level observation window as the normal teardown test.
    for _ in 0..200 {
        if scheduler_task_paths()
            .iter()
            .all(|task| baseline.contains(task))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        scheduler_task_paths()
            .iter()
            .all(|task| baseline.contains(task)),
        "failed boot left a scheduler worker behind"
    );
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
