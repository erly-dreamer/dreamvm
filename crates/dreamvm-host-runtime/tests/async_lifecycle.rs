//! Async embedding lifecycle and spawn-cancellation regressions.

use std::time::Duration;

use dreamvm_host_runtime::{
    Child, Dream, DreamConfig, Node, ProcessHandle, ProcessSpec, ShutdownOutcome, SupervisorSpec,
};
use erly_symbols::Atom;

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

async fn wait_until_reaped(node: Node, process: ProcessHandle) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let node = node.clone();
            let process = process.clone();
            let summary = tokio::task::spawn_blocking(move || node.process_summary(&process))
                .await
                .expect("query task runs")
                .expect("process belongs to this VM");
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
    let dream = Dream::start(DreamConfig::new().tokio_handle(tokio::runtime::Handle::current()))
        .await
        .expect("DREAM starts from async Rust");
    let node = dream.node().clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();

    let spawn = tokio::spawn({
        let node = node.clone();
        async move {
            node.spawn_process(ProcessSpec::fiber(
                atom("cancelled_fiber_init"),
                move |fiber| {
                    let _drop_signal = DropSignal(Some(dropped_tx));
                    let _ = started_tx.send(fiber.self_pid());
                    // Sleeping does not acknowledge initialization. The spawn
                    // future therefore retains its cleanup lease here.
                    fiber.sleep(60_000);
                    Ok(())
                },
            ))
            .await
        }
    });

    let pid = tokio::time::timeout(Duration::from_secs(5), started_rx)
        .await
        .expect("fiber starts")
        .expect("fiber reports its pid");
    spawn.abort();
    assert!(
        spawn
            .await
            .expect_err("spawn task is cancelled")
            .is_cancelled()
    );

    wait_until_reaped(node.clone(), node.bind_pid(pid)).await;
    tokio::time::timeout(Duration::from_secs(5), dropped_rx)
        .await
        .expect("cancelled fiber stack is dropped")
        .expect("drop signal reaches the test");

    assert_eq!(dream.stop().await, ShutdownOutcome::Drained);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_supervisor_initialization_reaps_the_in_flight_child() {
    let dream = Dream::start(DreamConfig::new().tokio_handle(tokio::runtime::Handle::current()))
        .await
        .expect("DREAM starts from async Rust");
    let node = dream.node().clone();
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();

    let child = Child::process(atom("slow_child"), move || {
        let started_tx = started_tx.clone();
        ProcessSpec::fiber(atom("slow_child"), move |fiber| {
            let _ = started_tx.send(fiber.self_pid());
            fiber.sleep(60_000);
            Ok(())
        })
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

    wait_until_reaped(node.clone(), node.bind_pid(pid)).await;

    assert_eq!(dream.stop().await, ShutdownOutcome::Drained);
}
