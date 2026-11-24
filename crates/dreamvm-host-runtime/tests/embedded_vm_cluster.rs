//! Two embedded host-runtime VMs run as a distributed full mesh in one process.

#![cfg(feature = "cluster")]

use std::time::Duration;

use dreamvm_host_runtime::embedded::{VmCluster, VmClusterConfig};
use dreamvm_host_runtime::{Delivery, NodeDest, ProcessSpec, ShutdownOutcome, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;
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

    // A Rust process on b reports every number it receives.
    let (got_tx, mut got_rx) = tokio::sync::mpsc::unbounded_channel();
    let receiver = vm_b
        .node()
        .spawn_process(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                while let Some(Delivery::Info(value)) = ctx.recv::<u64>().await {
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
    let mut next = async |what: &str| {
        tokio::time::timeout(TIMEOUT, got_rx.recv())
            .await
            .unwrap_or_else(|_| panic!("b receives {what}"))
            .expect("the receiver on b is alive")
    };
    assert_eq!(next("a BEAM send to the name").await, 42);

    // A Rust send on a to b's pid, and to the name on b, goes through a's
    // distribution rather than being dropped as a dead local pid.
    vm_a.node()
        .with_process(async |ctx| ctx.send(target.clone(), 43_u64).await)
        .await
        .expect("a process on a")
        .expect("send to b's pid from a");
    assert_eq!(next("a Rust send to its pid").await, 43);
    let name_on_b = NodeDest::name_on_node(Atom::known("embedded_echo"), b.clone());
    vm_a.node()
        .send(name_on_b, 44_u64)
        .await
        .expect("send {Name, b}");
    assert_eq!(next("a Rust send to {Name, b}").await, 44);

    // b's pid encoded off-VM keeps its node: BEAM code on a reaches b with it.
    let encoded_target = OwnedTerm::encode(&target).expect("encode b's pid");
    let _: u64 = vm_a
        .node()
        .eval(
            "erlang",
            "send",
            vec![encoded_target, OwnedTerm::from_i64(45)],
            TIMEOUT,
        )
        .await
        .expect("erlang:send/2 to the encoded pid on a");
    assert_eq!(next("a BEAM send to the encoded pid").await, 45);

    for (member, outcome) in cluster.stop().await {
        assert_eq!(
            outcome.expect("member stops"),
            ShutdownOutcome::Drained,
            "{member}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_named_vms_spawn_captured_closures_with_literals_across_the_mesh() {
    let Some(otp) = dreamvm_test::toolchain::OtpInstallation::discover().ok() else {
        return;
    };
    let otp_lib = otp.root().join("lib");
    let probe_bytes =
        dreamvm_test_support::fixtures::fixture_bytes("dist_closure_spawn_probe").to_vec();
    let a = name("embedded_cls_a@127.0.0.1");
    let b = name("embedded_cls_b@127.0.0.1");
    let cluster = VmCluster::start(
        VmClusterConfig::new("embedded-closure-cookie")
            .node(
                a.clone(),
                VmConfig::new()
                    .library_dir(&otp_lib)
                    .with_beam_bytes(probe_bytes.clone()),
            )
            .node(
                b.clone(),
                VmConfig::new()
                    .library_dir(&otp_lib)
                    .with_beam_bytes(probe_bytes),
            ),
    )
    .await
    .expect("cluster starts");

    let vm_a = cluster.member(&a).expect("member a");
    let probe_ok: Atom = vm_a
        .node()
        .eval(
            "dist_closure_spawn_probe",
            "verify_outbound_probes",
            vec![
                OwnedTerm::encode(&b.as_atom()).expect("encode peer node atom"),
                OwnedTerm::from_i64(53),
            ],
            TIMEOUT,
        )
        .await
        .expect("verify_outbound_probes on embedded_cls_a -> embedded_cls_b");
    assert_eq!(probe_ok.as_str(), "ok");

    for (member, outcome) in cluster.stop().await {
        assert_eq!(
            outcome.expect("member stops"),
            ShutdownOutcome::Drained,
            "{member}"
        );
    }
}
