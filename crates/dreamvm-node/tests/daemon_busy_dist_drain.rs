//! Selected daemon-path `busy_dist_port` suspend drain.
//!
//! # What this proves
//!
//! The selected prepared-send commit records a
//! `(SusPid, DistPort)` on a peer's `DistOutQueue` whenever an outbound
//! message frame crosses `+zdbbl` (`erlang:system_info(dist_buf_busy_limit)`,
//! default 1 MiB), proven in `dreamvm_distribution::dist_out_queue`'s unit
//! tests. The scheduler's distribution inbox consumer turns a
//! `DistEvent::BusyDistPort` into `{monitor, SusPid, busy_dist_port, DistPort}`
//! for the `system_monitor` process, proven in
//! `dreamvm_sched`'s `busy_dist_port_monitor` tests.
//!
//! This test joins the live-daemon drain that carries the recorded
//! crossings from the peer's queue to the scheduler inbox. It drives
//! that drain (`DreamNode::drain_busy_dist_suspends`, the call the daemon serve
//! loop makes after advancing its prepared send head) against a real loopback
//! peer, using one oversized frame as the queue-size trigger:
//!
//! 1. DREAM listens (EPMD-registered) and accepts one inbound erly initiator,
//!    holding a real `PeerConnection` in the unified pool.
//! 2. A local process sends a > 1 MiB binary to a pid on the peer via
//!    `Fiber::send`. Its owned scheduler batch enters the node's prepared FIFO.
//!    The selected commit accounts for the complete queued frame before any
//!    socket flush; the single oversized frame crosses
//!    the busy limit (OTP's "one oversized message trips busy" case) and the
//!    send path records the suspend for the local sender pid.
//! 3. `DreamNode::drive_scheduler_boot_once` commits the frame and drains one
//!    `DistEvent::BusyDistPort { sus_pid, dist_port }` into the scheduler inbox.
//!    A resident Rust monitor observes the exact monitor tuple. The real peer
//!    also receives the complete binary.
//!
//! A control case (a small, sub-limit send) asserts the drain emits nothing, so
//! the trigger is genuinely the queue crossing and not merely "any send".
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary). Run:
//!   cargo test -p dreamvm-node --test daemon_busy_dist_drain
//!
//! # OTP reference
//!
//! - `dist.h:213`: `ERTS_DE_BUSY_LIMIT (1024*1024)`, the default `+zdbbl`.
//! - `dist.c:3649-3651`: set `ERTS_DE_QFLG_BUSY` when `qsize >=
//!   erts_dist_buf_busy_limit` after enqueuing the frame.
//! - `dist.c:3746`: `monitor_busy_dist_port(ctx->c_p, cid)` on the busy
//!   up-crossing (the suspend/monitor is attributed to the sending process).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, selected_normal_completion};
use dreamvm_nif::Bytes;
use dreamvm_node::DreamNode;
use dreamvm_resources::DistInbox;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::fiber::spawn_fiber;
use dreamvm_sched::{RootRustHostConfig, RunResult, Scheduler};
use dreamvm_term::{
    OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid, Port as DreamPort,
    VmIdentityDomain,
};
use erly_erldist_tokio::{ConnectOptions, DistConnection, DistMessage, connect};
use erly_etf::Term as EtfTerm;
use erly_symbols::{NodeName, Pid as ErlPid};

use common::{EpmdGuard, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "busydistdraincookie";

type BusyMessages = Arc<Mutex<Vec<(DreamPid, DreamPort)>>>;

struct BusyMonitor(BusyMessages);

struct MonitorVisitor(Vec<OwnedTermVisitEvent>);

impl OwnedTermVisitor for MonitorVisitor {
    type Error = ();

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        self.0.push(event);
        Ok(())
    }
}

impl RustProcess for BusyMonitor {
    fn handle_message_owned(&mut self, message: OwnedTerm) {
        let mut visitor = MonitorVisitor(Vec::new());
        message
            .visit_consuming(&mut visitor)
            .unwrap_or_else(|_| panic!("the selected monitor tuple must project"));
        let [
            OwnedTermVisitEvent::BeginTuple { arity: 4 },
            OwnedTermVisitEvent::Atom(monitor),
            OwnedTermVisitEvent::Pid(sender),
            OwnedTermVisitEvent::Atom(tag),
            OwnedTermVisitEvent::Port(port),
            OwnedTermVisitEvent::End,
        ] = visitor.0.as_slice()
        else {
            panic!("busy_dist_port must deliver {{monitor, SusPid, busy_dist_port, DistPort}}");
        };
        assert_eq!(monitor.as_str(), "monitor");
        assert_eq!(tag.as_str(), "busy_dist_port");
        self.0
            .lock()
            .expect("monitor observations")
            .push((sender.clone(), port.clone()));
    }
}

fn make_scheduler() -> (Scheduler, BusyMessages) {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    let messages = Arc::new(Mutex::new(Vec::new()));
    let monitor = scheduler
        .admit_root_rust_host(
            BusyMonitor(Arc::clone(&messages)),
            RootRustHostConfig::new(
                dreamvm_process::SpawnOpts::default(),
                "busy-dist-drain-monitor",
            ),
        )
        .expect("the busy distribution monitor must have a resident mailbox");
    // Use the real provider so the session snapshot and its feature mask are
    // published together, as they are for an ordinary BEAM system_monitor call.
    let mut route = None;
    for name in ["otp/erlang", "runtime_authority_routes"] {
        let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse committed system monitor route");
        let module =
            dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                .expect("lower real system monitor route");
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate real system monitor route");
        if name == "runtime_authority_routes" {
            route = Some(module);
        }
    }
    let entry = scheduler
        .prepare_selected_direct_entry(
            scheduler
                .atom_table()
                .intern("monitor")
                .expect("monitor entry atom"),
            &[
                EtfTerm::Pid(monitor.to_erly()),
                EtfTerm::Atom(erly_symbols::Atom::known("busy_dist_port")),
            ],
        )
        .expect("prepare real monitor registration");
    let caller = scheduler.spawn_activated_module(
        route.expect("the committed monitor route is activated"),
        entry,
        dreamvm_process::SpawnOpts::default(),
    );
    let mut completed = false;
    for _ in 0..2_000 {
        match scheduler.run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, _)
                if pid == caller =>
            {
                completed = true;
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == caller => {
                panic!("system monitor registration exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == caller => {
                panic!("system monitor registration raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated during system monitor registration")
            }
            _ => {}
        }
    }
    assert!(
        completed,
        "system monitor registration completes within its slot budget"
    );
    assert!(dreamvm_bif_erlang::trace::system_monitor_busy_dist_port_on(
        &scheduler.vm_registries()
    ));
    (scheduler, messages)
}

/// Accept one inbound erly initiator into the DREAM pool, returning the node and
/// the initiator's own connection. Mirrors the off-tick accept pattern in
/// `daemon_spawn_reply_monitor.rs` / `drain_listener.rs`.
async fn accept_one_initiator(
    node_name: &str,
    peer_node: &str,
    epmd_addr: SocketAddr,
    atom_table: Arc<AtomTable>,
    identity_domain: VmIdentityDomain,
    controller_port_ids: dreamvm_port::PortIdGenerator,
    busy_limit: Option<u64>,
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
    // A configured `+zdbbl` limit (bytes) is stamped BEFORE `listen` so the
    // acceptor and every accepted peer's `DistOutQueue` use it
    // rather than the 1 MiB default.
    if let Some(limit) = busy_limit {
        node = node.with_dist_buf_busy_limit(limit);
    }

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

/// Publish one resident fiber send, install its exact owned batch, and drive
/// the selected daemon FIFO until the real peer has received the full binary.
async fn send_binary(
    node: &mut DreamNode,
    scheduler: &mut Scheduler,
    mut initiator: DistConnection,
    target: DreamPid,
    payload: Vec<u8>,
) -> (DreamPid, DistConnection) {
    let expected = payload.clone();
    let expected_target = target.to_erly();
    let mut reader = tokio::spawn(async move {
        loop {
            let events = initiator
                .poll_with_timeout(Duration::from_millis(50))
                .await
                .expect("the real peer must remain connected while reading");
            for event in events {
                if let erly_erldist_tokio::DistEvent::Message(message) = event
                    && let DistMessage::Send { to, message, .. }
                    | DistMessage::SendSender { to, message, .. } = *message
                {
                    assert_eq!(
                        to, expected_target,
                        "the binary must reach its exact target"
                    );
                    assert_eq!(message, EtfTerm::Binary(expected));
                    return initiator;
                }
            }
        }
    });
    let fiber = FiberFuture::from_body(
        FiberBuild {
            label: "busy-dist-drain-send".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            fiber
                .send(target, Bytes::from(payload))
                .expect("the remote pid must admit one selected send");
            selected_normal_completion()
        },
    )
    .expect("the send fiber stack must allocate");
    let sender = spawn_fiber(scheduler, fiber);

    // Fiber::send parks on the scheduler's distribution outbox; the drive
    // below claims it.
    for _ in 0..200 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }

    for _ in 0..500 {
        node.drive_scheduler_boot_once(scheduler)
            .await
            .expect("the selected daemon drive must advance the prepared send");
        let _ = scheduler.run_one();
        tokio::task::yield_now().await;
        if reader.is_finished() {
            break;
        }
    }
    let initiator = tokio::time::timeout(Duration::from_secs(5), &mut reader)
        .await
        .expect("the prepared send must reach the real peer within the drive budget")
        .expect("the peer reader must not panic");
    // The selected monitor publication can require several scheduler slots.
    for _ in 0..32 {
        let _ = scheduler.run_one();
    }
    (sender, initiator)
}

/// An oversized (> 1 MiB) send crosses `+zdbbl`; `drain_busy_dist_suspends`
/// pushes a `BusyDistPort` event naming the sending process onto the inbox.
#[tokio::test]
async fn oversized_dist_send_drains_a_busy_dist_port_event() {
    let daemon = EpmdGuard::start();

    let (mut scheduler, messages) = make_scheduler();
    let atom_table = scheduler.arc_atom_table();
    let node_name = "dream_bdd@127.0.0.1";
    let peer_node = "peer_bdd@127.0.0.1";
    let (mut node, initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
        None,
    )
    .await;

    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 100, 0, 0));

    // A single frame comfortably above the 1 MiB default `+zdbbl` (OTP's "one
    // oversized message trips busy" case). 1.5 MiB of payload => a > 1 MiB wire
    // frame after ETF framing.
    let (sender, initiator) = send_binary(
        &mut node,
        &mut scheduler,
        initiator,
        target,
        vec![0xABu8; 1536 * 1024],
    )
    .await;
    let busy = messages.lock().expect("monitor observations").clone();

    assert_eq!(
        busy.len(),
        1,
        "one oversized send crossing +zdbbl must drain exactly one BusyDistPort event, got {busy:?}"
    );
    assert_eq!(
        busy[0].0, sender,
        "the BusyDistPort event must name the sending process as SusPid"
    );
    // The DistPort is the peer's synthesised distribution controller port (OTP
    // `dep->cid`), minted on the local node identity, present for a registered
    // node, and its node half must be the local node.
    assert_eq!(
        busy[0].1.node_atom().as_str(),
        node_name,
        "the DistPort (cid) is minted on the local node identity"
    );

    // The selected drive has consumed the crossing log exactly once.
    let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
    node.drain_busy_dist_suspends(&tx);
    assert!(
        rx.drain().is_empty(),
        "the per-peer suspend log is drained once; a second drain yields nothing"
    );
    node.drive_scheduler_boot_once(&mut scheduler)
        .await
        .expect("a repeated daemon drain must succeed");
    for _ in 0..32 {
        let _ = scheduler.run_one();
    }
    assert_eq!(
        messages.lock().expect("monitor observations").len(),
        1,
        "a repeated daemon drive must not deliver the crossing twice"
    );
    let _ = initiator.close().await;
}

/// A small, sub-limit send records no crossing; the drain emits nothing. Guards
/// against the drain firing on any send rather than only a `+zdbbl` crossing.
#[tokio::test]
async fn sub_limit_dist_send_drains_no_event() {
    let daemon = EpmdGuard::start();

    let (mut scheduler, messages) = make_scheduler();
    let atom_table = scheduler.arc_atom_table();
    let node_name = "dream_bds@127.0.0.1";
    let peer_node = "peer_bds@127.0.0.1";
    let (mut node, initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
        None,
    )
    .await;

    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 101, 0, 0));

    // Well under the 1 MiB default `+zdbbl`.
    let (_, initiator) = send_binary(
        &mut node,
        &mut scheduler,
        initiator,
        target,
        vec![0x01u8; 4096],
    )
    .await;

    let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
    node.drain_busy_dist_suspends(&tx);
    assert!(
        rx.drain().is_empty() && messages.lock().expect("monitor observations").is_empty(),
        "a sub-limit send crosses no busy watermark, so the drain must emit nothing"
    );
    let _ = initiator.close().await;
}

/// A node booted with a small `+zdbbl` limit trips busy on a send that stays
/// under the 1 MiB default, proving the configured `+zdbbl` value flows into
/// the per-peer `DistOutQueue` watermark rather than the hard-coded default.
///
/// This is the behavioural companion to the two default-limit cases above:
/// they prove the default is 1 MiB (a 4 KiB send stays quiet, a 1.5 MiB send
/// trips); this proves a *configured* `+zdbbl 128` (128 KiB) lowers the
/// watermark so a mid-size 256 KiB send crosses. With the 1 MiB default it
/// would not produce a `BusyDistPort` event.
///
/// OTP: `erl +zdbbl N` sets `erts_dist_buf_busy_limit = N * 1024`
/// (`erl_init.c:2379`; the flag is in KiB).
#[tokio::test]
async fn configured_zdbbl_lowers_the_per_peer_busy_watermark() {
    let daemon = EpmdGuard::start();

    let (mut scheduler, messages) = make_scheduler();
    let atom_table = scheduler.arc_atom_table();
    let node_name = "dream_zdc@127.0.0.1";
    let peer_node = "peer_zdc@127.0.0.1";

    // +zdbbl 128 => a 128 KiB (128 * 1024 bytes) busy watermark, well under the
    // 1 MiB default.
    let busy_limit = 128 * 1024;
    let (mut node, initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
        Some(busy_limit),
    )
    .await;

    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 200, 0, 0));

    // 256 KiB of payload => a > 128 KiB wire frame: above the configured limit
    // but comfortably BELOW the 1 MiB default. With the flag wired this crosses
    // the busy watermark; without it (the default) it would not.
    let (sender, initiator) = send_binary(
        &mut node,
        &mut scheduler,
        initiator,
        target,
        vec![0x5Au8; 256 * 1024],
    )
    .await;
    let busy: Vec<_> = messages
        .lock()
        .expect("monitor observations")
        .iter()
        .map(|(sender, _)| sender.clone())
        .collect();

    assert_eq!(
        busy.len(),
        1,
        "a 256 KiB send must cross the configured 128 KiB +zdbbl watermark and drain exactly one \
         BusyDistPort event; got {busy:?} (a miss means +zdbbl did not flow into the per-peer \
         DistOutQueue and the peer used the 1 MiB default)"
    );
    assert_eq!(
        busy[0], sender,
        "the BusyDistPort event must name the sending process as SusPid"
    );
    let _ = initiator.close().await;
}
