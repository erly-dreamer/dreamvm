//! Two embedded host-runtime VMs run as a distributed full mesh in one process.

use std::time::Duration;

use dreamvm_host_runtime::{Delivery, ProcessSpec, ShutdownOutcome, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_node::embedded::{VmCluster, VmClusterConfig};
use erly_symbols::{Atom, NodeName, Pid};

const TIMEOUT: Duration = Duration::from_secs(10);

fn name(text: &str) -> NodeName {
    NodeName::parse(text).expect("valid node name")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_named_vms_form_a_mesh_and_deliver_across_it() {
    let a = name("embedded_a@127.0.0.1");
    let b = name("embedded_b@127.0.0.1");
    let cluster = VmCluster::start(
        VmClusterConfig::new("embedded-cluster-cookie")
            .node(a.clone(), VmConfig::new())
            .node(b.clone(), VmConfig::new()),
    )
    .await
    .expect("cluster starts");

    let vm_a = cluster.member(&a).expect("member a");
    let vm_b = cluster.member(&b).expect("member b");
    assert!(vm_a.connected_nodes().contains(&b));
    assert!(vm_b.connected_nodes().contains(&a));
    assert!(vm_a.creation() > 0);

    // BEAM code on each VM sees its distributed name.
    let node_a: Atom = vm_a
        .node()
        .eval("erlang", "node", Vec::<i64>::new(), TIMEOUT)
        .await
        .expect("erlang:node/0 on a");
    assert_eq!(node_a.as_str(), a.as_str());

    // A Rust process on b receives what BEAM code on a sends to its pid.
    let (got_tx, got_rx) = std::sync::mpsc::channel();
    let receiver = vm_b
        .node()
        .spawn_process(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                if let Some(Delivery::Info(value)) = ctx.recv::<u64>().await {
                    got_tx.send(value).expect("test listens");
                }
                Ok(())
            })
            .registered(Atom::known("embedded_echo")),
        )
        .await
        .expect("receiver on b");
    let target: Pid = receiver.pid();
    assert_eq!(target.node().as_str(), b.as_str());

    // BEAM code on a sends to the name registered on b, through a's
    // distribution hooks.
    let sent: u64 = vm_a
        .node()
        .eval(
            "erlang",
            "send",
            vec![
                OwnedTerm::encode(&(Atom::known("embedded_echo"), b.as_atom().clone()))
                    .expect("encode {embedded_echo, b}"),
                OwnedTerm::from_i64(42),
            ],
            TIMEOUT,
        )
        .await
        .expect("erlang:send/2 on a");
    assert_eq!(sent, 42);
    let value = tokio::task::spawn_blocking(move || got_rx.recv_timeout(TIMEOUT))
        .await
        .expect("join")
        .expect("b receives a's message");
    assert_eq!(value, 42);

    for (member, outcome) in cluster.stop().await {
        assert_eq!(
            outcome.expect("member stops"),
            ShutdownOutcome::Drained,
            "{member}"
        );
    }
}
