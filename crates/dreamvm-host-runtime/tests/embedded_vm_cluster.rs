//! Two embedded host-runtime VMs run as a distributed full mesh in one process.

#![cfg(feature = "cluster")]

use std::time::Duration;

use dreamvm_host_runtime::embedded::{VmCluster, VmClusterConfig, VmClusterError};
use dreamvm_host_runtime::{Delivery, NodeDest, ProcessSpec, ShutdownOutcome, VmConfig};
#[cfg(feature = "beam-core")]
use dreamvm_nif::core_codec::OwnedTerm;
#[cfg(feature = "beam-core")]
use erly_symbols::Pid;
use erly_symbols::{Atom, NodeName};

const TIMEOUT: Duration = Duration::from_secs(10);

fn name(text: &str) -> NodeName {
    NodeName::parse(text).expect("valid node name")
}

// BEAM code on each member reads its node name and sends across the mesh.
#[cfg(feature = "beam-core")]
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

    // A term a returns that holds b's pid displays it as pid_to_list/1 on a
    // spells it: `<Channel.Number.Serial>`, not `#External<>`.
    let remote: OwnedTerm = vm_a
        .node()
        .eval(
            "erlang",
            "hd",
            vec![OwnedTerm::encode(&vec![target.clone()]).expect("encode [Pid]")],
            TIMEOUT,
        )
        .await
        .expect("erlang:hd/1 on a");
    let listed: OwnedTerm = vm_a
        .node()
        .eval(
            "erlang",
            "pid_to_list",
            vec![OwnedTerm::encode(&target).expect("encode b's pid")],
            TIMEOUT,
        )
        .await
        .expect("erlang:pid_to_list/1 on a");
    assert_eq!(format!("\"{remote}\""), listed.to_string());
    assert!(!remote.to_string().contains("External"), "{remote}");

    for (member, outcome) in cluster.stop().await {
        assert_eq!(
            outcome.expect("member stops"),
            ShutdownOutcome::Drained,
            "{member}"
        );
    }
}

// The members run a `.beam` probe on OTP's applications, which needs the BEAM runtime.
#[cfg(feature = "beam-core")]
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

    // A term holding both a local fun and b's pid: the fun prints as `#Fun<>`
    // (its code is not reachable from the term) and the pid keeps its spelling.
    let b_pid = cluster
        .member(&b)
        .expect("member b")
        .node()
        .spawn_process(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>().await;
            Ok(())
        }))
        .await
        .expect("a process on b")
        .pid();
    let rand_state: OwnedTerm = vm_a
        .node()
        .eval(
            "rand",
            "seed_s",
            vec![OwnedTerm::encode(&Atom::known("exsss")).expect("encode exsss")],
            TIMEOUT,
        )
        .await
        .expect("rand:seed_s/1 on a");
    let both: OwnedTerm = vm_a
        .node()
        .eval(
            "erlang",
            "append_element",
            vec![
                rand_state,
                OwnedTerm::encode(&b_pid).expect("encode b's pid"),
            ],
            TIMEOUT,
        )
        .await
        .expect("erlang:append_element/2 on a");
    let listed: OwnedTerm = vm_a
        .node()
        .eval(
            "erlang",
            "pid_to_list",
            vec![OwnedTerm::encode(&b_pid).expect("encode b's pid")],
            TIMEOUT,
        )
        .await
        .expect("erlang:pid_to_list/1 on a");
    let shown = both.to_string();
    let pid_text = listed.to_string();
    assert!(shown.contains("#Fun<>"), "{shown}");
    assert!(
        shown.ends_with(&format!(",{}}}", pid_text.trim_matches('"'))),
        "{shown}"
    );

    for (member, outcome) in cluster.stop().await {
        assert_eq!(
            outcome.expect("member stops"),
            ShutdownOutcome::Drained,
            "{member}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partition_drops_messages_across_the_split_until_heal() {
    let a = name("split_a@127.0.0.1");
    let b = name("split_b@127.0.0.1");
    let c = name("split_c@127.0.0.1");
    let cluster = VmCluster::start(
        VmClusterConfig::new("split-cluster-cookie")
            .node(a.clone(), VmConfig::new())
            .node(b.clone(), VmConfig::new())
            .node(c.clone(), VmConfig::new()),
    )
    .await
    .expect("cluster starts");

    // A registered Rust process on every member reports what it receives.
    let (got_tx, mut got_rx) = tokio::sync::mpsc::unbounded_channel();
    for member in cluster.members() {
        let got_tx = got_tx.clone();
        let here = member.name();
        member
            .node()
            .spawn_process(
                ProcessSpec::async_task(move |mut ctx| async move {
                    ctx.ready();
                    while let Some(Delivery::Info(value)) = ctx.recv::<u64>().await {
                        got_tx.send((here.clone(), value)).expect("test listens");
                    }
                    Ok(())
                })
                .registered(Atom::known("split_echo")),
            )
            .await
            .expect("receiver");
    }
    let send = async |from: &NodeName, to: &NodeName, value: u64| {
        cluster
            .member(from)
            .expect("member")
            .node()
            .send(
                NodeDest::name_on_node(Atom::known("split_echo"), to.clone()),
                value,
            )
            .await
            .expect("send");
    };

    let unknown = name("not_a_member@127.0.0.1");
    assert!(
        cluster
            .partition(std::slice::from_ref(&a), std::slice::from_ref(&unknown))
            .is_err(),
        "a partition naming a non-member is rejected"
    );
    // A member on both sides is rejected before anything is cut.
    assert!(matches!(
        cluster.partition(&[a.clone(), b.clone()], &[b.clone(), c.clone()]),
        Err(VmClusterError::OverlappingSides(both)) if both == b
    ));
    send(&a, &c, 0).await;
    let still_open = tokio::time::timeout(TIMEOUT, got_rx.recv())
        .await
        .expect("a still reaches c")
        .expect("receivers alive");
    assert_eq!(still_open, (c.clone(), 0));

    cluster
        .partition(std::slice::from_ref(&a), &[b.clone(), c.clone()])
        .expect("partition a from b and c");
    // The connections stay up: nobody sees a nodedown.
    assert_eq!(
        cluster.member(&a).expect("a").connected_nodes().len(),
        2,
        "a keeps its connections"
    );
    send(&a, &b, 1).await;
    send(&c, &a, 2).await;
    // b and c are on the same side and still talk.
    send(&b, &c, 3).await;
    let delivered = tokio::time::timeout(TIMEOUT, got_rx.recv())
        .await
        .expect("b reaches c")
        .expect("receivers alive");
    assert_eq!(delivered, (c.clone(), 3));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        got_rx.try_recv().is_err(),
        "nothing crosses the split while it holds"
    );

    cluster.heal();
    send(&a, &b, 4).await;
    send(&c, &a, 5).await;
    let mut healed = Vec::new();
    for _ in 0..2 {
        healed.push(
            tokio::time::timeout(TIMEOUT, got_rx.recv())
                .await
                .expect("delivery after heal")
                .expect("receivers alive"),
        );
    }
    healed.sort_by_key(|(_, value)| *value);
    assert_eq!(healed, [(b.clone(), 4), (a.clone(), 5)]);

    for (member, outcome) in cluster.stop().await {
        assert_eq!(
            outcome.expect("member stops"),
            ShutdownOutcome::Drained,
            "{member}"
        );
    }
}

/// Every member listens on `127.0.0.1`, so a member advertising
/// `127.0.0.2` cannot be dialled: start reports `Connect` with the dial's
/// own error as its source.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_dial_reports_connect_with_its_source() {
    let a = name("connect_a@127.0.0.1");
    let b = name("connect_b@127.0.0.2");
    let err = VmCluster::start(
        VmClusterConfig::new("vm-cluster-connect-cookie")
            .node(a.clone(), VmConfig::new())
            .node(b.clone(), VmConfig::new()),
    )
    .await
    .expect_err("connect_b's advertised host has no listener");
    let VmClusterError::Connect {
        from,
        to,
        source: Some(source),
    } = err
    else {
        panic!("expected Connect with a source, got {err:?}");
    };
    assert_eq!((from, to), (a, b));
    assert!(
        matches!(*source, dreamvm_cluster::DistNodeError::Io(_)),
        "expected the dial's socket error, got {source:?}"
    );
}

/// A `hub_tier` cluster without core members dials nobody, so each worker's
/// membership stays itself and start reports `Membership` with that view.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_tier_membership_timeout_reports_the_incomplete_view() {
    let a = name("member_a@127.0.0.1");
    let b = name("member_b@127.0.0.1");
    let err = VmCluster::start(
        VmClusterConfig::new("vm-cluster-membership-cookie")
            .hub_tier([], 1)
            .node(a.clone(), VmConfig::new())
            .node(b, VmConfig::new()),
    )
    .await
    .expect_err("workers without a core never converge");
    let VmClusterError::Membership { node, members } = err else {
        panic!("expected Membership, got {err:?}");
    };
    assert_eq!(node, a);
    assert_eq!(members, [a]);
}
