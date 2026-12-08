//! Rust processes link to, monitor, unlink, demonitor, and send exit signals to
//! processes on another node as BEAM processes do: a link carries exits both
//! ways, a monitor's `DOWN` names the remote pid, and `unlink` or `demonitor`
//! before the target exits means no signal arrives.

#![cfg(feature = "cluster")]

use std::time::Duration;

use dreamvm_host_runtime::embedded_node::{VmCluster, VmClusterConfig};
use dreamvm_host_runtime::{Delivery, Node, ProcessExit, ProcessSpec, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::{Atom, NodeName, Pid};
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(10);
/// How long a test waits to be sure a signal does not arrive.
const QUIET: Duration = Duration::from_millis(300);

fn name(text: &str) -> NodeName {
    NodeName::parse(text).expect("valid node name")
}

/// A process on `node` that waits until an exit signal stops it.
async fn victim(node: &Node) -> Pid {
    node.spawn_process(ProcessSpec::thread(|mut ctx| {
        ctx.ready();
        while ctx.recv::<OwnedTerm>().is_some() {}
        Ok(())
    }))
    .await
    .expect("victim starts")
    .pid()
}

/// What a process saw, as a comparable line.
fn describe(delivery: Option<Delivery<OwnedTerm>>) -> String {
    match delivery {
        Some(Delivery::Exit {
            pid, reason_atom, ..
        }) => format!(
            "exit {} {}",
            pid.node().as_str(),
            reason_atom.unwrap_or_default()
        ),
        Some(Delivery::Down { reason_atom, .. }) => {
            format!("down {}", reason_atom.unwrap_or_default())
        }
        Some(Delivery::Info(_)) => "info".to_owned(),
        Some(_) => "other".to_owned(),
        None => "closed".to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_processes_link_monitor_and_exit_across_nodes() {
    let a = name("effects_a@127.0.0.1");
    let b = name("effects_b@127.0.0.1");
    let cluster = VmCluster::start(
        VmClusterConfig::new("remote-effects-cookie")
            .node(a.clone(), VmConfig::new())
            .node(b.clone(), VmConfig::new()),
    )
    .await
    .expect("cluster starts");
    let node_a = cluster.member(&a).expect("member a").node().clone();
    let node_b = cluster.member(&b).expect("member b").node().clone();

    let linked = victim(&node_b).await;
    let monitored = victim(&node_b).await;
    let demonitored = victim(&node_b).await;
    let unlinked = victim(&node_b).await;
    #[cfg(feature = "fiber")]
    let fiber_monitored = victim(&node_b).await;

    let (tx, mut rx) = mpsc::unbounded_channel::<(&'static str, String)>();

    // A link carries the remote target's exit back, and exit/2 reaches it.
    let report = tx.clone();
    let target = linked.clone();
    node_a
        .spawn_process(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                ctx.link(&target).expect("link");
                ctx.exit(&target, Atom::known("boom")).expect("exit");
                let seen = describe(ctx.recv_timeout(TIMEOUT).await.ok());
                let _ = report.send(("link", seen));
                Ok(())
            })
            .trap_exit(true),
        )
        .await
        .expect("linker starts");

    // A monitor's DOWN carries the reason the remote process died with.
    let report = tx.clone();
    let target = monitored.clone();
    node_a
        .spawn_process(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let _monitor = ctx.monitor(&target).expect("monitor");
            ctx.exit(&target, Atom::known("kill")).expect("exit");
            let seen = describe(ctx.recv_timeout(TIMEOUT).await.ok());
            let _ = report.send(("monitor", seen));
            Ok(())
        }))
        .await
        .expect("monitor starts");

    // A demonitor sent before the kill means no DOWN.
    let report = tx.clone();
    let target = demonitored.clone();
    node_a
        .spawn_process(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let monitor = ctx.monitor(&target).expect("monitor");
            ctx.demonitor(&monitor).expect("demonitor");
            ctx.exit(&target, Atom::known("kill")).expect("exit");
            let seen = describe(ctx.recv_timeout(QUIET).await.ok());
            let _ = report.send(("demonitor", seen));
            Ok(())
        }))
        .await
        .expect("demonitor starts");

    // An unlink sent before the exit means no EXIT.
    let report = tx.clone();
    let target = unlinked.clone();
    node_a
        .spawn_process(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                ctx.link(&target).expect("link");
                ctx.unlink(&target).expect("unlink");
                ctx.exit(&target, Atom::known("boom")).expect("exit");
                let seen = describe(ctx.recv_timeout(QUIET).await.ok());
                let _ = report.send(("unlink", seen));
                Ok(())
            })
            .trap_exit(true),
        )
        .await
        .expect("unlinker starts");

    // A fiber monitors a remote process the same way.
    #[cfg(feature = "fiber")]
    {
        let report = tx.clone();
        let target = fiber_monitored.clone();
        node_a
            .spawn_process(ProcessSpec::fiber(move |fiber| {
                let _monitor = fiber.monitor(&target).expect("monitor");
                fiber.exit(&target, Atom::known("kill")).expect("exit");
                let seen = describe(fiber.recv_timeout::<OwnedTerm>(TIMEOUT).ok());
                let _ = report.send(("fiber monitor", seen));
                Ok(())
            }))
            .await
            .expect("fiber starts");
    }

    // The other way: a Rust process on a that links to a trapping watcher on b
    // and then exits sends its exit reason over the link.
    let report = tx.clone();
    let watcher = node_b
        .spawn_process(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                let seen = describe(ctx.recv_timeout::<OwnedTerm>(TIMEOUT).ok());
                let _ = report.send(("exit over link", seen));
                Ok(())
            })
            .trap_exit(true),
        )
        .await
        .expect("watcher starts")
        .pid();
    node_a
        .spawn_process(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            ctx.link(&watcher).expect("link");
            // Let the link reach b before this process exits.
            ctx.sleep(Duration::from_millis(100)).await;
            Err(ProcessExit::stop("bye"))
        }))
        .await
        .expect("leaver starts");

    // A node nobody runs answers a link with a `noconnection` exit and a monitor
    // with a `noconnection` DOWN.
    let nowhere = Pid::new(Atom::known("nowhere@127.0.0.1"), 1, 0, 1);
    let report = tx.clone();
    let target = nowhere.clone();
    node_a
        .spawn_process(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                ctx.link(&target).expect("link");
                let seen = describe(ctx.recv_timeout(TIMEOUT).await.ok());
                let _ = report.send(("unreachable link", seen));
                Ok(())
            })
            .trap_exit(true),
        )
        .await
        .expect("unreachable linker starts");
    let report = tx.clone();
    node_a
        .spawn_process(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let _monitor = ctx.monitor(&nowhere).expect("monitor");
            let seen = describe(ctx.recv_timeout(TIMEOUT).await.ok());
            let _ = report.send(("unreachable monitor", seen));
            Ok(())
        }))
        .await
        .expect("unreachable monitor starts");
    drop(tx);

    // Every reporter drops its sender when it finishes, which closes the channel.
    let mut seen = Vec::new();
    loop {
        match tokio::time::timeout(TIMEOUT, rx.recv()).await {
            Ok(Some(row)) => seen.push(row),
            Ok(None) => break,
            Err(_) => panic!("every process finishes; so far {seen:?}"),
        }
    }
    seen.sort();
    let b_node = b.as_str();
    let a_node = a.as_str();
    let mut expected = vec![
        ("demonitor", "closed".to_owned()),
        ("exit over link", format!("exit {a_node} bye")),
        ("link", format!("exit {b_node} boom")),
        ("monitor", "down killed".to_owned()),
        ("unlink", "closed".to_owned()),
        (
            "unreachable link",
            "exit nowhere@127.0.0.1 noconnection".to_owned(),
        ),
        ("unreachable monitor", "down noconnection".to_owned()),
    ];
    #[cfg(feature = "fiber")]
    expected.push(("fiber monitor", "down killed".to_owned()));
    expected.sort();
    assert_eq!(seen, expected);

    for (_name, outcome) in cluster.stop().await {
        let _ = outcome.expect("member stops");
    }
}
