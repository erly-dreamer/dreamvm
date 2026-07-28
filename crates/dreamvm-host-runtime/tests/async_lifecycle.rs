//! Async embedding lifecycle and spawn-cancellation regressions.

use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{
    Child, ProcessHandle, ProcessSpec, ShutdownOutcome, SupervisorSpec, Vm, VmConfig,
};
use dreamvm_resources::{NifResource, OnOwnerDown, Resource, ResourceOwnerError};
use dreamvm_term::Pid;
use erly_symbols::Atom;

static LIVE_CANCEL_PROBES: AtomicUsize = AtomicUsize::new(0);

struct CancelOwnerProbe(mpsc::Sender<Pid>);

impl NifResource for CancelOwnerProbe {
    const RESOURCE_NAME: &'static str = "cancelled_native_child_owner_probe";

    fn live_count() -> &'static AtomicUsize {
        &LIVE_CANCEL_PROBES
    }
}

impl OnOwnerDown for CancelOwnerProbe {
    fn on_owner_down(&self, owner: &Pid) {
        self.0
            .send(owner.clone())
            .expect("owner-down observer remains live");
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("test atom is valid")
}

struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        if let Some(signal) = self.0.take() {
            let _ = signal.send(());
        }
    }
}

async fn wait_until_reaped(process: ProcessHandle) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let summary = process.summary().await.expect("scheduler answers");
            if summary.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("cancelled spawn is reaped");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_fiber_initialization_reaps_the_child_before_shutdown() {
    let vm = Vm::start(VmConfig::new().tokio_handle(tokio::runtime::Handle::current()))
        .await
        .expect("DREAM starts from async Rust");
    let node = vm.node().clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
    let (down_tx, down_rx) = mpsc::channel();

    let spawn = tokio::spawn({
        let node = node.clone();
        async move {
            node.spawn_process(
                ProcessSpec::fiber(move |fiber| {
                    let _drop_signal = DropSignal(Some(dropped_tx));
                    let owner = fiber.resource_owner().clone();
                    let resource = Resource::new_owned(CancelOwnerProbe(down_tx), &owner)
                        .expect("track the initializing fiber owner");
                    let pid = fiber.self_pid();
                    let _ = started_tx.send((pid, resource, owner));
                    // Sleeping does not acknowledge initialization. The spawn
                    // future therefore retains its cleanup lease here.
                    fiber.sleep(Duration::from_millis(60_000));
                    Ok(())
                })
                .registered(atom("cancelled_fiber_init")),
            )
            .await
        }
    });

    let (pid, resource, owner) = tokio::time::timeout(Duration::from_secs(5), started_rx)
        .await
        .expect("fiber starts")
        .expect("fiber reports its owned resource");
    spawn.abort();
    assert!(
        spawn
            .await
            .expect_err("spawn task is cancelled")
            .is_cancelled()
    );

    wait_until_reaped(
        node.try_assume_pid_scope(pid.to_erly())
            .expect("spawned process PID belongs to this VM"),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), dropped_rx)
        .await
        .expect("cancelled fiber stack is dropped")
        .expect("drop signal reaches the test");
    let down_pid =
        tokio::task::spawn_blocking(move || down_rx.recv_timeout(Duration::from_secs(5)))
            .await
            .expect("owner-down wait task completes")
            .expect("cancelled child fires owner-down");
    assert_eq!(down_pid, pid);
    assert_eq!(
        resource.track_owner(&owner),
        Err(ResourceOwnerError::OwnerExited),
        "an initializing child's retained owner must be revoked by Reap"
    );

    assert_eq!(
        vm.stop().await.expect("shutdown task completes"),
        ShutdownOutcome::Drained
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_supervisor_initialization_reaps_the_in_flight_child() {
    let vm = Vm::start(VmConfig::new().tokio_handle(tokio::runtime::Handle::current()))
        .await
        .expect("DREAM starts from async Rust");
    let node = vm.node().clone();
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();

    let child = Child::process(atom("slow_child"), move || {
        let started_tx = started_tx.clone();
        ProcessSpec::fiber(move |fiber| {
            let _ = started_tx.send(fiber.self_pid());
            fiber.sleep(Duration::from_millis(60_000));
            Ok(())
        })
        .registered(atom("slow_child"))
    });
    let spawn = tokio::spawn({
        let node = node.clone();
        async move {
            node.spawn_supervisor(
                SupervisorSpec::new()
                    .named(atom("cancelled_supervisor"))
                    .child(child),
            )
            .await
        }
    });

    let pid = tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .expect("supervised child starts")
        .expect("supervised child reports its pid");
    spawn.abort();
    assert!(
        spawn
            .await
            .expect_err("supervisor spawn task is cancelled")
            .is_cancelled()
    );

    wait_until_reaped(
        node.try_assume_pid_scope(pid.to_erly())
            .expect("spawned process PID belongs to this VM"),
    )
    .await;

    assert_eq!(
        vm.stop().await.expect("shutdown task completes"),
        ShutdownOutcome::Drained
    );
}
