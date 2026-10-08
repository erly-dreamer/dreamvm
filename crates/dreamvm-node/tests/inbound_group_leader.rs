//! Real distribution coverage for inbound `DOP_GROUP_LEADER`.
//!
//! An EPMD-backed peer sends the control operation across a negotiated
//! distribution connection. DREAM must decode the exact remote leader and
//! local target, retain FIFO order in the distribution inbox, and publish one
//! `SetGroupLeader` signal to the target process.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node::DreamNode;
use dreamvm_process::SpawnOpts;
use dreamvm_resources::DistEvent as DreamDistEvent;
use dreamvm_resources::DistInbox;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::Pid as DreamPid;
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DistMessage, HandshakeIdentity, HandshakeRole, connect,
};
use erly_symbols::{NodeName, Pid as ErlPid};

use dreamvm_test_epmd::{EpmdGuard, initiator_dflags};

const COOKIE: &str = "selected_group_leader_cookie";
const PEER: &str = "group_leader_peer@127.0.0.1";
const HUB: &str = "group_leader_dream@127.0.0.1";

#[tokio::test]
async fn inbound_group_leader_reaches_the_exact_local_target() {
    let daemon = EpmdGuard::start();
    let table = BifTable::new();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
        .expect("parse pinned OTP erlang wrapper");
    let module = dreamvm_ir::lower(&repr, &table).expect("lower real erlang wrapper");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    let wrapper = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate real erlang wrapper");
    let identity_domain = scheduler.vm_identity_domain().clone();
    let atom_table = scheduler.arc_atom_table();

    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(HUB).expect("valid DREAM node"),
        COOKIE,
        Arc::clone(&atom_table),
        daemon.addr(),
        identity_domain.clone(),
        scheduler.port_id_generator(),
    )
    .expect("construct DREAM node")
    .with_visibility(true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen through private EPMD");
    let target = identity_domain
        .mint_pid(7, 0)
        .expect("mint selected group-leader target");

    let peer_task = connect_peer(daemon.addr());
    node.accept_loop(Some(1), Some(Duration::from_secs(5)))
        .await
        .expect("accept EPMD-backed peer");
    let mut peer = peer_task.await.expect("peer task");
    let leader = DreamPid::external(ErlPid::new(PEER.parse().unwrap(), 41, 0, 1));

    peer.send(DistMessage::GroupLeader {
        from: leader.to_erly(),
        to: target.to_erly(),
    })
    .await
    .expect("flush DOP_GROUP_LEADER");

    let (tx, rx) = DistInbox::new_in_domain(identity_domain.clone());
    let mut delivered = false;
    for _ in 0..100 {
        node.poll_all(&tx).await.expect("poll distribution peer");
        if let Some(event) = rx.take_front() {
            match event {
                DreamDistEvent::SetGroupLeader {
                    to,
                    leader: observed,
                } => {
                    assert_eq!(to, target);
                    assert_eq!(observed, leader);
                    delivered = true;
                    break;
                }
                DreamDistEvent::NodeUp { node, .. } => {
                    assert_eq!(node.as_str(), PEER);
                }
                other => panic!("unexpected selected inbound event: {other:?}"),
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        delivered,
        "DOP_GROUP_LEADER must reach the exact local target"
    );

    // Invoke the real wrapper so the request passes through the sole resident
    // trap holder, selected outbox FIFO, and node driver before reaching wire.
    let function = scheduler.atom_table().intern("group_leader").unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[
                erly_etf::Term::Pid(target.to_erly()),
                erly_etf::Term::Pid(leader.to_erly()),
            ],
        )
        .expect("import exact PID arguments through current scheduler owner");
    let caller = scheduler.spawn_activated_module(wrapper, entry, SpawnOpts::default());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut observed = false;
    let mut returned = false;
    while std::time::Instant::now() < deadline && !(observed && returned) {
        node.drive_scheduler_boot_once(&mut scheduler)
            .await
            .expect("drive selected group-leader FIFO");
        match scheduler.run_one() {
            RunResult::Exited(pid, _, value) if pid == caller => {
                assert_eq!(value.as_portable_atom().unwrap().as_str(), "true");
                assert!(!returned, "setter completes once");
                returned = true;
            }
            RunResult::Exception(pid, error) => panic!("setter {pid:?} failed: {error:?}"),
            _ => {}
        }
        for event in peer
            .poll_with_timeout(Duration::from_millis(10))
            .await
            .expect("poll reverse control")
        {
            if let erly_erldist_tokio::DistEvent::Message(message) = event {
                match *message {
                    DistMessage::GroupLeader { from, to } => {
                        assert!(!observed, "one setter publishes one control");
                        assert_eq!(from, target.to_erly());
                        assert_eq!(to, leader.to_erly());
                        observed = true;
                    }
                    other => panic!("unexpected reverse control: {other:?}"),
                }
            }
        }
        tokio::task::yield_now().await;
    }
    assert!(
        observed && returned,
        "reverse control and issuing return must complete"
    );

    peer.close().await.expect("close peer");
    node.stop_listening();
}

fn connect_peer(
    epmd_address: SocketAddr,
) -> tokio::task::JoinHandle<erly_erldist_tokio::DistConnection> {
    tokio::spawn(async move {
        let identity = HandshakeIdentity::new(
            NodeName::parse(PEER).expect("valid peer node"),
            1,
            HandshakeRole::Initiator,
            initiator_dflags(),
        );
        connect(
            &identity,
            &NodeName::parse(HUB).expect("valid DREAM peer"),
            COOKIE,
            &ConnectOptions {
                epmd_address,
                ..ConnectOptions::default()
            },
        )
        .await
        .expect("connect EPMD-backed peer")
    })
}
