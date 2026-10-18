//! A caller that drives the node in a hot loop, never returning to the tokio
//! runtime, must still see inbound frames.
//!
//! The boot executor and embedders call `drive_scheduler_boot_once` back to back
//! on one task. tokio charges every socket read against a per-task cooperative
//! budget that is refilled only when the task yields. A read polled once with
//! `now_or_never` and no way to yield used to start reporting Pending after 128
//! polls, so a drive loop that never awaited anything pending went deaf and its
//! outbound traffic stalled with it. The read now runs outside that budget.
//!
//! Run: cargo test -p dreamvm-node --test boot_drive_never_yields

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, selected_normal_completion};
use dreamvm_nif::Bytes;
use dreamvm_node::DreamNode;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::fiber::spawn_fiber;
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid as DreamPid;
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DistMessage, HandshakeIdentity, HandshakeRole, connect,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{NodeName, Pid as ErlPid};
use futures_util::FutureExt;

use common::{EpmdGuard, initiator_dflags};
use dreamvm_test_epmd as common;

const COOKIE: &str = "bootdriveneveryieldscookie";

const FRAMES: usize = 20;

struct Counter(Arc<AtomicUsize>);

impl RustProcess for Counter {
    fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    }
}

/// Receives ready channel items without awaiting: each ready receive spends one
/// unit of the task's budget, and polling instead of awaiting means the task
/// never yields to have it refilled. Awaiting would suspend at the limit and
/// come back with a full budget.
fn exhaust_the_cooperative_budget() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    for _ in 0..256 {
        tx.send(()).unwrap();
    }
    while FutureExt::now_or_never(rx.recv()).is_some() {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drive_loop_that_never_yields_still_receives_frames() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let atom_table = scheduler.arc_atom_table();
    let received = Arc::new(AtomicUsize::new(0));
    let target = scheduler
        .admit_root_rust_host(
            Counter(Arc::clone(&received)),
            RootRustHostConfig::new(dreamvm_process::SpawnOpts::default(), "never-yields-target"),
        )
        .expect("the counting target must have a resident mailbox");

    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse("dream_hot@127.0.0.1").unwrap(),
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .expect("valid node name");
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("DREAM must listen and register with EPMD");

    let peer = {
        let id = HandshakeIdentity::new(
            NodeName::parse("hot_peer@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Initiator,
            initiator_dflags(),
        );
        let options = ConnectOptions {
            epmd_address: epmd_addr,
            ..ConnectOptions::default()
        };
        tokio::spawn(async move {
            connect(
                &id,
                &NodeName::parse("dream_hot@127.0.0.1").unwrap(),
                COOKIE,
                &options,
            )
            .await
            .expect("initiator must handshake with DREAM")
        })
    };
    node.accept_loop(Some(1), Some(Duration::from_secs(5)))
        .await
        .expect("accept the initiator");
    let mut peer = peer.await.expect("initiator task");

    // The frames arrive while the loop is hot, so the budget is spent by reads.
    let target_for_send = target.to_erly();
    let sender = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        for i in 0..FRAMES {
            peer.send(DistMessage::Send {
                to: target_for_send.clone(),
                message: EtfTerm::Integer(i32::try_from(i).unwrap()),
                trace_token: None,
            })
            .await
            .expect("send to DREAM");
        }
        peer
    });

    exhaust_the_cooperative_budget();

    let start = Instant::now();
    while received.load(Ordering::SeqCst) < FRAMES && start.elapsed() < Duration::from_secs(5) {
        node.drive_scheduler_boot_once(&mut scheduler)
            .await
            .expect("drive must not error");
        let _ = scheduler.run_one();
        // Hand the CPU to the socket's reader thread without ever yielding this task.
        std::thread::sleep(Duration::from_micros(100));
    }

    assert_eq!(
        received.load(Ordering::SeqCst),
        FRAMES,
        "every frame must arrive although the drive loop never yielded to the runtime"
    );
    let _ = sender.await;
    node.stop_listening();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drive_loop_that_never_yields_still_flushes_sends() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let atom_table = scheduler.arc_atom_table();
    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse("dream_hot_out@127.0.0.1").unwrap(),
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .expect("valid node name");
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("DREAM must listen and register with EPMD");

    let id = HandshakeIdentity::new(
        NodeName::parse("hot_sink@127.0.0.1").unwrap(),
        1,
        HandshakeRole::Initiator,
        initiator_dflags(),
    );
    let options = ConnectOptions {
        epmd_address: epmd_addr,
        ..ConnectOptions::default()
    };
    let dial = tokio::spawn(async move {
        connect(
            &id,
            &NodeName::parse("dream_hot_out@127.0.0.1").unwrap(),
            COOKIE,
            &options,
        )
        .await
        .expect("initiator must handshake with DREAM")
    });
    node.accept_loop(Some(1), Some(Duration::from_secs(5)))
        .await
        .expect("accept the initiator");
    let mut sink = dial.await.expect("initiator task");

    let seen = Arc::new(AtomicUsize::new(0));
    let seen_by_sink = Arc::clone(&seen);
    let reader = tokio::spawn(async move {
        loop {
            let events = sink
                .poll_with_timeout(Duration::from_millis(10))
                .await
                .expect("sink poll");
            for event in events {
                if let erly_erldist_tokio::DistEvent::Message(_) = event {
                    seen_by_sink.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    });

    let remote = DreamPid::external(ErlPid::new(
        "hot_sink@127.0.0.1".parse().expect("valid node atom"),
        100,
        0,
        0,
    ));
    let fiber = FiberFuture::from_body(
        FiberBuild {
            label: "never-yields-sender".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            for _ in 0..FRAMES {
                fiber
                    .send(remote.clone(), Bytes::from(vec![0x5A; 16]))
                    .expect("the remote pid must admit a fiber send");
            }
            selected_normal_completion()
        },
    )
    .expect("send fiber stack must allocate");
    let _sender = spawn_fiber(&mut scheduler, fiber);

    exhaust_the_cooperative_budget();

    let start = Instant::now();
    while seen.load(Ordering::SeqCst) < FRAMES && start.elapsed() < Duration::from_secs(5) {
        let _ = scheduler.run_one();
        node.drive_scheduler_boot_once(&mut scheduler)
            .await
            .expect("drive must not error");
        std::thread::sleep(Duration::from_micros(100));
    }

    assert_eq!(
        seen.load(Ordering::SeqCst),
        FRAMES,
        "every send must reach the peer although the drive loop never yielded to the runtime"
    );
    reader.abort();
    node.stop_listening();
}
