//! Live selected distribution-send backpressure through a real peer.
//!
//! # What this proves (beyond the unit tests)
//!
//! `dist_out_queue`'s unit tests prove the watermark math; the scheduler's
//! `busy_dist_port_suspend` tests prove `SuspendDistSender`/`ResumeDistSenders`
//! park and resume a real process. This test joins the live resident producer,
//! owned scheduler batch, prepared node FIFO, and plaintext peer:
//!
//! 1. **fast peer** (continuously drained): sub-limit frames flush in the single
//!    inline `try_flush`, so the queue never accumulates and no park is
//!    recorded. The wall time of the burst is asserted nonblocking.
//! 2. **never-reading peer**: an oversized frame accumulates past `+zdbbl`, the
//!    send path records a TRUE park (`SuspendDistSender`) WITHOUT blocking (the
//!    old synchronous `write_all` would have deadlocked on the full socket), and
//!    once the peer drains, the serve-loop backstop (`backstop_flush_dist`)
//!    reconciles the watermark below `+zdbbl / 2` and records the resume
//!    (`ResumeDistSenders`).
//!
//! The sender remains resident at its send acknowledgement. The stalled-peer
//! case checks its exact busy-port hold and proves the Rust continuation stays
//! blocked until the peer drains below half the watermark.
//!
//! Uses the in-process EPMD daemon (no external `epmd`). Run:
//!   cargo test -p dreamvm-node --test daemon_busy_dist_live_suspend

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, selected_normal_completion};
use dreamvm_nif::Bytes;
use dreamvm_node::{DreamNode, PendingDistSendBatch};
use dreamvm_resources::{DistEvent, DistInbox};
use dreamvm_sched::Scheduler;
use dreamvm_sched::fiber::spawn_fiber;
use dreamvm_term::{Pid as DreamPid, Port as DreamPort, VmIdentityDomain};
use erly_erldist_tokio::{ConnectOptions, DistConnection, DistMessage, connect};
use erly_etf::Term as EtfTerm;
use erly_symbols::{NodeName, Pid as ErlPid};

use common::{EpmdGuard, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "busydistlivecookie";
const BUSY_LIMIT: u64 = 1024 * 1024;

/// Accept one inbound erly initiator into the DREAM pool. Mirrors
/// `daemon_busy_dist_drain.rs::accept_one_initiator`.
async fn accept_one_initiator(
    node_name: &str,
    peer_node: &str,
    epmd_addr: SocketAddr,
    atom_table: Arc<AtomTable>,
    identity_domain: VmIdentityDomain,
    controller_port_ids: dreamvm_port::PortIdGenerator,
) -> (DreamNode, DistConnection) {
    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(node_name).unwrap(),
        COOKIE,
        atom_table,
        epmd_addr,
        identity_domain,
        controller_port_ids,
    )
    .expect("valid node name")
    .with_visibility(true);

    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen must succeed");

    let acceptor = node
        .detach_acceptor()
        .expect("acceptor must be present after listen");

    let peer_owned = peer_node.to_string();
    let target = node_name.to_string();
    let conn_task = tokio::spawn(async move {
        let id = initiator_identity(&peer_owned);
        let peer = NodeName::parse(&target).unwrap();
        let opts = ConnectOptions {
            epmd_address: epmd_addr,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &opts)
            .await
            .expect("initiator handshake must complete")
    });

    let (acceptor, accept_result) = acceptor.accept().await;
    node.reattach_acceptor(acceptor)
        .expect("acceptor returns to its source node");
    let (peer_name, peer_conn) = accept_result.expect("accept must succeed");
    node.register_inbound_peer(peer_name, peer_conn)
        .await
        .expect("register_inbound_peer must succeed");

    let initiator_conn = conn_task.await.expect("initiator task must not panic");
    (node, initiator_conn)
}

/// Keep a real fiber resident after its sends, with a scalar observation of
/// how many send acknowledgements its Rust body has consumed.
fn spawn_sender(
    scheduler: &mut Scheduler,
    target: DreamPid,
    payload: Vec<u8>,
    sends: usize,
) -> (DreamPid, Arc<AtomicUsize>) {
    let completed = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&completed);
    let fiber = FiberFuture::from_body(
        FiberBuild {
            label: "busy-dist-live-sender".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            for _ in 0..sends {
                fiber
                    .send(target.clone(), Bytes::from(payload.clone()))
                    .expect("the selected remote send must be routable");
                observed.fetch_add(1, Ordering::Relaxed);
            }
            // The process must outlive the send and its busy-port hold.
            let _ = fiber.recv::<u64>();
            selected_normal_completion()
        },
    )
    .expect("the live sender fiber stack must allocate");
    (spawn_fiber(scheduler, fiber), completed)
}

async fn install_next_send(node: &mut DreamNode, scheduler: &mut Scheduler) {
    for _ in 0..200 {
        let batch = PendingDistSendBatch::take_from(scheduler);
        if !batch.is_empty() {
            node.flush_dist_send_batch(batch).await;
            return;
        }
        let _ = scheduler.run_one();
    }
    panic!("the resident fiber must publish its next owned distribution batch");
}

fn busy_ports(scheduler: &Scheduler, sender: &DreamPid) -> Vec<DreamPort> {
    scheduler
        .test_with_resident(sender, |process| {
            process
                .rare_opt()
                .into_iter()
                .flat_map(|rare| rare.dist_busy_ports.iter().cloned())
                .collect()
        })
        .expect("the exact distribution sender must remain resident")
}

/// A continuously drained peer never parks the sender across sub-limit
/// selected frames, and the complete send burst remains nonblocking.
#[tokio::test]
async fn fast_peer_never_parks_and_stays_fast() {
    let daemon = EpmdGuard::start();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let node_name = "dream_fast@127.0.0.1";
    let peer_node = "peer_fast@127.0.0.1";
    let peer = NodeName::parse(peer_node).unwrap();
    let (mut node, mut initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        scheduler.arc_atom_table(),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .await;

    const N: usize = 200;
    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 100, 0, 0));
    let target_on_wire = target.to_erly();
    let payload = vec![0x42u8; 8 * 1024];
    let expected = payload.clone();
    let (sender, completed) = spawn_sender(&mut scheduler, target, payload, N);

    let received = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&received);
    let mut reader = tokio::spawn(async move {
        while observed.load(Ordering::Relaxed) < N {
            let events = initiator
                .poll_with_timeout(Duration::from_millis(20))
                .await
                .expect("the fast peer must remain connected");
            for event in events {
                if let erly_erldist_tokio::DistEvent::Message(message) = event
                    && let DistMessage::Send { to, message, .. }
                    | DistMessage::SendSender { to, message, .. } = *message
                {
                    assert_eq!(to, target_on_wire);
                    assert_eq!(message, EtfTerm::Binary(expected.clone()));
                    observed.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        initiator
    });

    let start = Instant::now();
    for expected in 1..=N {
        install_next_send(&mut node, &mut scheduler).await;
        let mut delivered = false;
        for _ in 0..100 {
            node.drive_scheduler_boot_once(&mut scheduler)
                .await
                .expect("the fast peer's selected send must advance");
            let queued = node.dist_peer_queue_size(&peer).expect("the peer is live");
            assert!(
                queued < BUSY_LIMIT,
                "one sub-limit prepared frame must never accumulate past +zdbbl"
            );
            tokio::task::yield_now().await;
            if received.load(Ordering::Relaxed) >= expected {
                delivered = true;
                break;
            }
        }
        assert!(delivered, "the fast peer must receive each complete frame");
        // Finish the installed head before accepting the next owned batch.
        for _ in 0..4 {
            node.drive_scheduler_boot_once(&mut scheduler)
                .await
                .expect("the delivered prepared head must retire");
        }
        let _ = scheduler.run_one();
        assert!(
            busy_ports(&scheduler, &sender).is_empty(),
            "a fast peer must never install a busy-port hold on the live sender"
        );
    }
    let elapsed = start.elapsed();
    let initiator = tokio::time::timeout(Duration::from_secs(5), &mut reader)
        .await
        .expect("the fast peer must receive the complete burst")
        .expect("the fast peer reader must not panic");
    for _ in 0..32 {
        let _ = scheduler.run_one();
    }
    assert_eq!(completed.load(Ordering::Relaxed), N);
    assert!(busy_ports(&scheduler, &sender).is_empty());

    let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
    node.drain_busy_dist_suspends(&tx);
    let parks = rx
        .drain()
        .into_iter()
        .filter(|event| matches!(event, DistEvent::SuspendDistSender { .. }))
        .count();
    assert_eq!(parks, 0, "a fast peer must record no residual park events");

    let per_send = elapsed / N as u32;
    println!(
        "fast-path: {N} sends in {elapsed:?} ({:.1} us/send)",
        per_send.as_secs_f64() * 1e6
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the selected send burst must not block on a fast peer; took {elapsed:?}"
    );
    let _ = initiator.close().await;
}

/// A never-reading peer retains the sender's exact busy-port hold and blocks
/// its Rust continuation. A below-half queue crossing releases that same
/// resident and allows the send acknowledgement to complete.
#[tokio::test]
async fn slow_peer_parks_then_resumes_end_to_end() {
    let daemon = EpmdGuard::start();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let node_name = "dream_slow@127.0.0.1";
    let peer_node = "peer_slow@127.0.0.1";
    let peer = NodeName::parse(peer_node).unwrap();
    let (mut node, mut initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        scheduler.arc_atom_table(),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .await;

    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 200, 0, 0));
    // Exceed the default busy limit and the loopback kernel socket buffers,
    // ensuring that the prepared frame retains a real queued suffix.
    let (sender, completed) =
        spawn_sender(&mut scheduler, target, vec![0xC3u8; 8 * 1024 * 1024], 1);
    let send_start = Instant::now();
    install_next_send(&mut node, &mut scheduler).await;
    assert_eq!(
        completed.load(Ordering::Relaxed),
        0,
        "the sender must remain at its selected send acknowledgement"
    );

    let mut queued = 0;
    // The peer remains completely unread throughout frame preparation and
    // commit. Drive the coordinator without polling the sender continuation.
    for _ in 0..200 {
        node.drive_scheduler_boot_once(&mut scheduler)
            .await
            .expect("the stalled peer's selected send must not block");
        queued = node.dist_peer_queue_size(&peer).expect("the peer is live");
        if queued >= BUSY_LIMIT {
            break;
        }
    }
    let send_elapsed = send_start.elapsed();
    assert!(
        queued >= BUSY_LIMIT,
        "the stalled peer must retain a real above-limit queue, got {queued}"
    );
    println!("slow-path: nonblocking oversized send returned in {send_elapsed:?}");
    assert!(
        send_elapsed < Duration::from_secs(5),
        "the selected send must not block on a never-reading peer; took {send_elapsed:?}"
    );

    // The actual daemon drain feeds the park to the actual scheduler. The
    // fiber must remain resident and must not consume its ready send ack.
    for _ in 0..4 {
        let _ = scheduler.run_one();
    }
    let parks = busy_ports(&scheduler, &sender);
    assert_eq!(
        parks.len(),
        1,
        "the oversized queued frame must park its exact resident sender once"
    );
    assert_eq!(parks[0].node_atom().as_str(), node_name);
    assert_eq!(
        completed.load(Ordering::Relaxed),
        0,
        "a true busy-dist park must block the sender's ready Rust continuation"
    );

    // Now the peer reads. Capture the real backstop's resume event before
    // feeding it into the same scheduler, retaining its exact port identity.
    let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
    let mut resumes = 0;
    let mut rounds = 0;
    for i in 0..600 {
        rounds = i + 1;
        let _ = initiator.poll_with_timeout(Duration::from_millis(20)).await;
        node.backstop_flush_dist();
        node.drain_busy_dist_resumes(&tx);
        let queued = node.dist_peer_queue_size(&peer).expect("the peer is live");
        let events = rx.drain();
        if queued >= BUSY_LIMIT / 2 {
            assert!(events.is_empty(), "an above-half queue must not resume");
        }
        for event in events {
            if let DistEvent::ResumeDistSenders { dist_port } = &event {
                assert_eq!(dist_port, &parks[0]);
                assert!(queued < BUSY_LIMIT / 2);
                resumes += 1;
            }
            scheduler.dist_inbox_sender().push(event);
        }
        for _ in 0..4 {
            let _ = scheduler.run_one();
        }
        if resumes > 0 {
            break;
        }
        assert_eq!(busy_ports(&scheduler, &sender), parks);
        assert_eq!(completed.load(Ordering::Relaxed), 0);
    }
    println!(
        "slow-path: below-half queue resumed after {rounds} read/backstop rounds (final qsize={:?})",
        node.dist_peer_queue_size(&peer)
    );
    assert_eq!(resumes, 1, "the below-half crossing must record one resume");
    for _ in 0..32 {
        let _ = scheduler.run_one();
    }
    assert!(
        busy_ports(&scheduler, &sender).is_empty(),
        "the below-half resume must release the sender's exact busy-port hold"
    );
    assert_eq!(
        completed.load(Ordering::Relaxed),
        1,
        "the resumed resident must consume its retained send acknowledgement once"
    );
    node.drain_busy_dist_resumes(&tx);
    assert!(rx.drain().is_empty(), "a second resume drain must be empty");
    let _ = initiator.close().await;
}
