//! Public `Node::call` behavior across a live two-VM distribution link.

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dreamvm_host_runtime::raw_gen_server::{Call, CallReply, CastReply, GenServer, InfoReply};
use dreamvm_host_runtime::{CallError, Node, ProcessSpec, ServiceSpec, ShutdownOutcome, VmConfig};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use dreamvm_node::{LocalCluster, LocalClusterConfig};
use dreamvm_term::Pid as DreamPid;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName, Pid as ErlPid};

const ALPHA: &str = "call_alpha@127.0.0.1";
const BETA: &str = "call_beta@127.0.0.1";
const COOKIE: &str = "remote_node_call_cookie";
const OPERATION_TIMEOUT: Duration = Duration::from_secs(2);
static HELD_CALLS: AtomicUsize = AtomicUsize::new(0);

fn nn(name: &str) -> NodeName {
    NodeName::parse(name).unwrap()
}

struct FixtureLibrary {
    root: tempfile::TempDir,
}

impl FixtureLibrary {
    fn remote_call_probe() -> Self {
        let root = tempfile::tempdir().expect("create fixture library");
        let ebin = root
            .path()
            .join("remote_call_probe_helper-1.0.0")
            .join("ebin");
        std::fs::create_dir_all(&ebin).expect("create fixture library");
        std::fs::write(
            ebin.join("remote_call_probe_helper.beam"),
            dreamvm_test_fixtures::fixture_bytes("remote_call_probe_helper"),
        )
        .expect("write committed remote-call probe");
        Self { root }
    }

    fn root(&self) -> &Path {
        self.root.path()
    }
}

fn atom(value: &str) -> Atom {
    Atom::from_utf8(value.as_bytes()).expect("test atom is valid")
}

fn wire_pid(internal: &DreamPid) -> DreamPid {
    DreamPid::external(internal.to_erly())
}

#[derive(Clone, Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct ProbeRequest {
    action: Atom,
}

struct ProbeServer;

impl GenServer for ProbeServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        let action = match &call.request {
            EtfTerm::Tuple(fields)
                if fields.len() == 2
                    && matches!(&fields[0], EtfTerm::Atom(tag) if tag.as_str() == "probe_request") =>
            {
                match &fields[1] {
                    EtfTerm::Atom(action) => action.as_str(),
                    _ => "bad_request",
                }
            }
            _ => "bad_request",
        };
        match action {
            "reply" => call.reply(EtfTerm::Integer(42), state),
            "hold" => {
                HELD_CALLS.fetch_add(1, Ordering::SeqCst);
                CallReply::Defer { state }
            }
            "stop" => CallReply::StopNoReply {
                reason: EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom("shutdown")),
                    EtfTerm::Atom(atom("maintenance")),
                ]),
                state,
            },
            _ => call.reply(EtfTerm::Integer(-1), state),
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
async fn wait_for_held_calls(expected: usize) {
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    loop {
        if HELD_CALLS.load(Ordering::SeqCst) >= expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "remote server did not receive held call {expected}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
async fn wait_for_monitor_state(node: &Node, pid: &DreamPid, expected: bool) {
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    loop {
        let (tag, monitors): (Atom, Vec<ErlPid>) = node
            .eval(
                "remote_call_probe_helper",
                "monitored_by",
                std::slice::from_ref(pid),
                OPERATION_TIMEOUT,
            )
            .await
            .expect("inspect the remote process's monitors");
        assert_eq!(tag.as_str(), "monitored_by");
        if monitors.is_empty() != expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected monitored_by presence to become {expected}, got {monitors:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
async fn wait_for_pid_relation(
    node: &Node,
    function: &str,
    tag: &str,
    target: &DreamPid,
    related: &DreamPid,
    expected: bool,
) {
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    loop {
        let (actual_tag, pids): (Atom, Vec<ErlPid>) = node
            .eval(
                "remote_call_probe_helper",
                function,
                std::slice::from_ref(target),
                OPERATION_TIMEOUT,
            )
            .await
            .expect("inspect the remote process relationship");
        assert_eq!(actual_tag.as_str(), tag);
        let present = pids.iter().any(|pid| {
            pid.node() == &related.node_atom()
                && pid.id() == related.id()
                && pid.serial() == related.serial()
        });
        if present == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected {tag} presence to become {expected}, got {pids:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn reason_atom(error: &CallError) -> Option<Atom> {
    let CallError::ServerDown(reason) = error else {
        return None;
    };
    reason.decode().ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
async fn remote_calls_monitor_the_exact_target_and_clean_up_every_terminal_path() {
    HELD_CALLS.store(0, Ordering::SeqCst);
    let fixture = FixtureLibrary::remote_call_probe();
    let cluster = LocalCluster::start(
        LocalClusterConfig::new(COOKIE)
            .tokio_handle(tokio::runtime::Handle::current())
            .node(nn(ALPHA), VmConfig::new().library_dir(fixture.root()))
            .node(nn(BETA), VmConfig::new().library_dir(fixture.root())),
    )
    .await
    .expect("start a connected two-VM cluster");
    let alpha = cluster.node(&nn(ALPHA)).expect("alpha").clone();
    let beta = cluster.node(&nn(BETA)).expect("beta").clone();
    let beta_node = nn(BETA);

    let named = beta
        .spawn_service_blocking(
            ServiceSpec::gen_server::<ProbeServer>(EtfTerm::Nil).registered(atom("remote_probe")),
        )
        .expect("spawn remote named server");
    let local_reply: i64 = beta
        .call(
            atom("remote_probe"),
            ProbeRequest {
                action: atom("reply"),
            },
            OPERATION_TIMEOUT,
        )
        .await
        .expect("the peer sees its local registration");
    assert_eq!(local_reply, 42);
    let local_named_reply: i64 = beta
        .call(
            (atom("remote_probe"), beta.name()),
            ProbeRequest {
                action: atom("reply"),
            },
            OPERATION_TIMEOUT,
        )
        .await
        .expect("{Name, Node::name()} resolves through the live local identity");
    assert_eq!(local_named_reply, 42);
    let reply: i64 = alpha
        .call(
            (atom("remote_probe"), beta_node.clone()),
            ProbeRequest {
                action: atom("reply"),
            },
            OPERATION_TIMEOUT,
        )
        .await
        .expect("remote registered call replies");
    assert_eq!(reply, 42);
    wait_for_monitor_state(&beta, named.pid(), false).await;

    let started = Instant::now();
    let missing: Result<i64, CallError> = alpha
        .call(
            (atom("missing_probe"), beta_node.clone()),
            ProbeRequest {
                action: atom("reply"),
            },
            Duration::from_secs(10),
        )
        .await;
    assert!(
        matches!(&missing, Err(error) if reason_atom(error).is_some_and(|reason| reason.as_str() == "noproc")),
        "a missing remote name reports noproc, got {missing:?}"
    );
    assert!(started.elapsed() < OPERATION_TIMEOUT);

    let started = Instant::now();
    let missing_peer: Result<i64, CallError> = alpha
        .call(
            (atom("remote_probe"), nn("missing_peer@127.0.0.1")),
            ProbeRequest {
                action: atom("reply"),
            },
            Duration::from_secs(10),
        )
        .await;
    assert!(
        matches!(&missing_peer, Err(error) if reason_atom(error).is_some_and(|reason| reason.as_str() == "noconnection")),
        "an unavailable peer reports noconnection, got {missing_peer:?}"
    );
    assert!(started.elapsed() < OPERATION_TIMEOUT);

    let crashing = beta
        .spawn_service_blocking(ServiceSpec::gen_server::<ProbeServer>(EtfTerm::Nil))
        .expect("spawn remote crashing server");
    let crashing = alpha
        .try_assume_pid_scope(wire_pid(crashing.pid()).to_erly())
        .expect("well-formed remote PID");
    let crashed: Result<i64, CallError> = crashing
        .call(
            ProbeRequest {
                action: atom("stop"),
            },
            Duration::from_secs(10),
        )
        .await;
    let Err(CallError::ServerDown(reason)) = crashed else {
        panic!("remote exit must complete the call, got {crashed:?}");
    };
    let decoded: (Atom, Atom) = reason.decode().expect("structured remote exit reason");
    assert_eq!(
        (decoded.0.as_str(), decoded.1.as_str()),
        ("shutdown", "maintenance")
    );

    let cancelled = beta
        .spawn_service_blocking(ServiceSpec::gen_server::<ProbeServer>(EtfTerm::Nil))
        .expect("spawn remote held-call server");
    let cancelled_pid = cancelled.pid().clone();
    let cancelled_remote = alpha
        .try_assume_pid_scope(wire_pid(&cancelled_pid).to_erly())
        .expect("well-formed remote PID");
    let task = tokio::spawn(async move {
        cancelled_remote
            .call(
                ProbeRequest {
                    action: atom("hold"),
                },
                Duration::from_secs(10),
            )
            .await
    });
    wait_for_held_calls(1).await;
    wait_for_monitor_state(&beta, &cancelled_pid, true).await;
    task.abort();
    assert!(task.await.expect_err("aborted call task").is_cancelled());
    wait_for_monitor_state(&beta, &cancelled_pid, false).await;

    let disconnected = beta
        .spawn_service_blocking(ServiceSpec::gen_server::<ProbeServer>(EtfTerm::Nil))
        .expect("spawn peer-loss server");
    let disconnected_pid = disconnected.pid().clone();
    let disconnected_remote = alpha
        .try_assume_pid_scope(wire_pid(&disconnected_pid).to_erly())
        .expect("well-formed remote PID");
    let started = Instant::now();
    let call = tokio::task::spawn_blocking(move || {
        disconnected_remote.call_blocking(
            ProbeRequest {
                action: atom("hold"),
            },
            Duration::from_secs(10),
        )
    });
    wait_for_held_calls(2).await;
    wait_for_monitor_state(&beta, &disconnected_pid, true).await;
    let disconnected_ok: bool = beta
        .eval(
            "remote_call_probe_helper",
            "disconnect",
            &[atom(ALPHA)],
            OPERATION_TIMEOUT,
        )
        .await
        .expect("disconnect the call's physical peer");
    assert!(disconnected_ok);
    let result = tokio::time::timeout(OPERATION_TIMEOUT, call)
        .await
        .expect("peer loss completes before the call deadline")
        .expect("blocking caller does not panic");
    assert!(
        matches!(&result, Err(error) if reason_atom(error).is_some_and(|reason| reason.as_str() == "noconnection")),
        "peer loss reports noconnection, got {result:?}"
    );
    assert!(started.elapsed() < OPERATION_TIMEOUT);
    wait_for_monitor_state(&beta, &disconnected_pid, false).await;

    drop(named);
    drop(cancelled);
    drop(disconnected);
    let outcomes = cluster.stop().await;
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| matches!(outcome, Ok(ShutdownOutcome::Drained)))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
async fn remote_process_waits_preserve_down_reasons_and_cancel_with_demonitor() {
    let fixture = FixtureLibrary::remote_call_probe();
    let cluster = LocalCluster::start(
        LocalClusterConfig::new(COOKIE)
            .tokio_handle(tokio::runtime::Handle::current())
            .node(nn(ALPHA), VmConfig::new().library_dir(fixture.root()))
            .node(nn(BETA), VmConfig::new().library_dir(fixture.root())),
    )
    .await
    .expect("start a connected two-VM cluster");
    let alpha = cluster.node(&nn(ALPHA)).expect("alpha").clone();
    let beta = cluster.node(&nn(BETA)).expect("beta").clone();

    let exiting = beta
        .spawn_service_blocking(ServiceSpec::gen_server::<ProbeServer>(EtfTerm::Nil))
        .expect("spawn remote wait target");
    let exiting_pid = exiting.pid().clone();
    let remote = alpha
        .try_assume_pid_scope(wire_pid(&exiting_pid).to_erly())
        .expect("well-formed remote PID");
    let wait_task = tokio::spawn({
        let remote = remote.clone();
        async move { remote.wait().await }
    });
    wait_for_monitor_state(&beta, &exiting_pid, true).await;
    let _: Result<i64, CallError> = exiting
        .call(
            ProbeRequest {
                action: atom("stop"),
            },
            OPERATION_TIMEOUT,
        )
        .await;
    let reason = tokio::time::timeout(OPERATION_TIMEOUT, wait_task)
        .await
        .expect("remote DOWN reaches waiter")
        .expect("wait task remains live")
        .expect("monitor completion");
    let decoded: (Atom, Atom) = reason.decode().expect("structured remote exit reason");
    assert_eq!(
        (decoded.0.as_str(), decoded.1.as_str()),
        ("shutdown", "maintenance")
    );

    let noproc = remote.wait().await.expect("stale remote pid completes");
    assert_eq!(
        noproc.decode::<Atom>().expect("noproc atom").as_str(),
        "noproc"
    );

    let unavailable = alpha
        .try_assume_pid_scope(ErlPid::new(atom("missing_peer@127.0.0.1"), 1, 0, 0))
        .expect("well-formed remote PID");
    let noconnection = unavailable
        .wait()
        .await
        .expect("unreachable peer completes");
    assert_eq!(
        noconnection
            .decode::<Atom>()
            .expect("noconnection atom")
            .as_str(),
        "noconnection"
    );

    let cancelled = beta
        .spawn_service_blocking(ServiceSpec::gen_server::<ProbeServer>(EtfTerm::Nil))
        .expect("spawn cancellation target");
    let cancelled_pid = cancelled.pid().clone();
    let cancelled_remote = alpha
        .try_assume_pid_scope(wire_pid(&cancelled_pid).to_erly())
        .expect("well-formed remote PID");
    let cancelled_task = tokio::spawn(async move { cancelled_remote.wait().await });
    wait_for_monitor_state(&beta, &cancelled_pid, true).await;
    cancelled_task.abort();
    assert!(
        cancelled_task
            .await
            .expect_err("aborted wait task")
            .is_cancelled()
    );
    wait_for_monitor_state(&beta, &cancelled_pid, false).await;

    drop(cancelled);
    let outcomes = cluster.stop().await;
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| matches!(outcome, Ok(ShutdownOutcome::Drained)))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
async fn async_context_links_and_monitors_across_embedded_named_vms() {
    let fixture = FixtureLibrary::remote_call_probe();
    let cluster = LocalCluster::start(
        LocalClusterConfig::new(COOKIE)
            .tokio_handle(tokio::runtime::Handle::current())
            .node(nn(ALPHA), VmConfig::new().library_dir(fixture.root()))
            .node(nn(BETA), VmConfig::new().library_dir(fixture.root())),
    )
    .await
    .expect("start a connected two-VM cluster");
    let alpha = cluster.node(&nn(ALPHA)).expect("alpha").clone();
    let beta = cluster.node(&nn(BETA)).expect("beta").clone();

    let target = beta
        .spawn_service_blocking(ServiceSpec::gen_server::<ProbeServer>(EtfTerm::Nil))
        .expect("spawn remote lifecycle target");
    let remote_target = wire_pid(target.pid());
    let (armed_tx, armed_rx) = tokio::sync::oneshot::channel();
    let (release_cleanup_tx, release_cleanup_rx) = tokio::sync::oneshot::channel();
    let (cleaned_tx, cleaned_rx) = tokio::sync::oneshot::channel();
    let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
    let observer = alpha
        .spawn_process(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            ctx.link(remote_target.clone())
                .await
                .expect("link reaches the embedded VM distribution lane");
            let monitor = ctx
                .monitor(remote_target.clone())
                .await
                .expect("monitor reaches the embedded VM distribution lane");
            let _ = armed_tx.send(());
            let _ = release_cleanup_rx.await;
            let monitor_was_active = ctx
                .demonitor(&monitor)
                .await
                .expect("demonitor reaches the embedded VM distribution lane");
            ctx.unlink(remote_target)
                .await
                .expect("unlink reaches the embedded VM distribution lane");
            let _ = cleaned_tx.send(monitor_was_active);
            let _ = finish_rx.await;
            Ok(())
        }))
        .await
        .expect("spawn public async process");
    let wire_observer = wire_pid(observer.pid());

    tokio::time::timeout(OPERATION_TIMEOUT, armed_rx)
        .await
        .expect("lifecycle effects complete before the deadline")
        .expect("the async process remains alive");
    wait_for_pid_relation(
        &beta,
        "monitored_by",
        "monitored_by",
        target.pid(),
        &wire_observer,
        true,
    )
    .await;
    wait_for_pid_relation(&beta, "links", "links", target.pid(), &wire_observer, true).await;

    let _ = release_cleanup_tx.send(());
    let monitor_was_active = tokio::time::timeout(OPERATION_TIMEOUT, cleaned_rx)
        .await
        .expect("cleanup completes before the deadline")
        .expect("the async process remains alive");
    assert!(monitor_was_active);
    wait_for_pid_relation(
        &beta,
        "monitored_by",
        "monitored_by",
        target.pid(),
        &wire_observer,
        false,
    )
    .await;
    wait_for_pid_relation(&beta, "links", "links", target.pid(), &wire_observer, false).await;

    let _ = finish_tx.send(());
    drop(observer);
    drop(target);
    let outcomes = cluster.stop().await;
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| matches!(outcome, Ok(ShutdownOutcome::Drained)))
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn selected_public_node_call_crosses_a_live_two_vm_link() {
    let fixture = FixtureLibrary::remote_call_probe();
    let cluster = LocalCluster::start(
        LocalClusterConfig::new(COOKIE)
            .tokio_handle(tokio::runtime::Handle::current())
            .node(nn(ALPHA), VmConfig::new().library_dir(fixture.root()))
            .node(nn(BETA), VmConfig::new().library_dir(fixture.root())),
    )
    .await
    .expect("start a connected selected two-VM cluster");
    let alpha = cluster.node(&nn(ALPHA)).expect("alpha").clone();
    let beta = cluster.node(&nn(BETA)).expect("beta").clone();

    let server = beta
        .spawn_service_blocking(
            ServiceSpec::gen_server::<ProbeServer>(EtfTerm::Nil).registered(atom("remote_probe")),
        )
        .expect("spawn selected remote named server");
    let reply: i64 = alpha
        .call(
            (atom("remote_probe"), nn(BETA)),
            ProbeRequest {
                action: atom("reply"),
            },
            OPERATION_TIMEOUT,
        )
        .await
        .expect("selected public Node::call crosses the live distribution link");
    assert_eq!(reply, 42);

    drop(server);
    let outcomes = cluster.stop().await;
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| matches!(outcome, Ok(ShutdownOutcome::Drained)))
    );
}
