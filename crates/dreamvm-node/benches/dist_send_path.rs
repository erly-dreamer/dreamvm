//! Distribution send-path benchmark: two in-process `DreamNode`s over loopback.
//!
//! One run executes one workload once and prints a timing line followed by a
//! completion receipt, so an external counter wraps the whole process:
//!
//! ```text
//! cargo bench -p dreamvm-node --bench dist_send_path --no-run
//! perf stat -e instructions:u,task-clock,context-switches -r 10 \
//!     target/release/deps/dist_send_path-<hash> pingpong
//! ```
//!
//! Workloads (BEAM code in `dist_send_path/dist_send_bench.erl`):
//!
//! - `pingpong`: request/reply round trips between A and an echo on B;
//! - `flood`: small one-way messages from A to a counting sink on B;
//! - `mixed`: messages with an `exit/2` to a trapping receiver every 64
//!   sends, which exercises the cross-category merge.
//! - `layout`: print the selected distribution type sizes without starting
//!   EPMD or either DREAM node.
//!
//! An optional second argument sets the iteration count. The defaults finish in
//! about a minute. A drive cycle runs each side's scheduler until it drains,
//! as the serve loop does, and then drives each node once. Pass an iteration
//! count explicitly for the design scale of 20k round trips or 200k messages.
//!
//! Setup (EPMD, two schedulers, the lowering of the modules, the handshake) is
//! outside the reported time but inside a process-wide counter. Report whole-
//! command counter results and the zero-iteration run (`<workload> 0`)
//! separately; do not subtract the latter as an automatic work estimate. Only
//! public API is used, so this file builds unchanged against older revisions.

#![allow(missing_docs)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node::DreamNode;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_test_epmd::EpmdGuard;
use erly_etf::Term;
use erly_symbols::NodeName;

const COOKIE: &str = "dist_send_path_cookie";
const BEAM: &[u8] = include_bytes!("dist_send_path/dist_send_bench.beam");

struct Side {
    scheduler: Scheduler,
    node: DreamNode,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

fn side(name: &str, epmd: SocketAddr) -> Side {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let repr = dreamvm_loader::parse_beam(BEAM).expect("parse the benchmark module");
    let module = dreamvm_ir::lower(&repr, &bifs).expect("lower the benchmark module");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified benchmark VM clock");
    for wrapper in ["erlang", "erts_internal"] {
        let repr = dreamvm_loader::parse_beam(
            dreamvm_test_fixtures::otp_fixture_bytes(wrapper).expect("pinned OTP wrapper"),
        )
        .expect("parse the pinned wrapper");
        let lowered = dreamvm_ir::lower(&repr, &BifTable::new()).expect("lower the wrapper");
        scheduler
            .activate_portable_module(Arc::new(lowered))
            .expect("activate the pinned wrapper");
    }
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate the benchmark module");
    let node = DreamNode::with_epmd_in_domain(
        NodeName::parse(name).expect("valid node name"),
        COOKIE,
        scheduler.arc_atom_table(),
        epmd,
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .expect("construct the node");
    Side {
        scheduler,
        node,
        module,
    }
}

fn spawn(side: &mut Side, function: &str, args: &[Term]) -> dreamvm_term::Pid {
    let function = side.scheduler.atom_table().intern(function).unwrap();
    let entry = side
        .scheduler
        .prepare_selected_direct_entry(function, args)
        .expect("prepare the benchmark entry");
    side.scheduler
        .spawn_activated_module(side.module.clone(), entry, SpawnOpts::default())
}

/// One round of both sides: scheduler slots until the side drains (at most 64,
/// as the daemon's serve loop does) and a non-waiting distribution drive each. Returns whether `watched` returned `ok` normally on A, and
/// fails if the driver or the expected-live server terminates unexpectedly.
async fn step(
    a: &mut Side,
    b: &mut Side,
    watched: &dreamvm_term::Pid,
    server: &dreamvm_term::Pid,
) -> bool {
    let mut finished = false;
    for _ in 0..64 {
        match a.scheduler.run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value)
                if &pid == watched =>
            {
                assert!(
                    matches!(value.as_portable_atom(), Some(atom) if atom.as_str() == "ok"),
                    "benchmark driver returned something other than ok: {value:?}"
                );
                finished = true;
            }
            RunResult::Exited(pid, reason, value) if &pid == watched => {
                panic!("benchmark driver exited abnormally: {reason:?}, {value:?}")
            }
            RunResult::Exception(pid, error) if &pid == watched => {
                panic!("the benchmark process raised: {error:?}")
            }
            RunResult::Drained => break,
            _ => {}
        }
    }
    for _ in 0..64 {
        let result = b.scheduler.run_one();
        if matches!(result, RunResult::Drained) {
            break;
        }
        assert_server_live(result, server);
    }
    a.node
        .drive_scheduler_boot_once(&mut a.scheduler)
        .await
        .expect("drive node A");
    b.node
        .drive_scheduler_boot_once(&mut b.scheduler)
        .await
        .expect("drive node B");
    finished
}

fn assert_server_live(result: RunResult, server: &dreamvm_term::Pid) {
    match result {
        RunResult::Exited(pid, reason, value) if &pid == server => {
            panic!("benchmark server exited unexpectedly: {reason:?}, {value:?}")
        }
        RunResult::Exception(pid, error) if &pid == server => {
            panic!("benchmark server raised: {error:?}")
        }
        _ => {}
    }
}

fn default_iterations(workload: &str) -> u32 {
    match workload {
        "pingpong" | "multi_peer_head_isolation" => 1_000,
        _ => 2_000,
    }
}

async fn step3(
    a: &mut Side,
    b: &mut Side,
    c: &mut Side,
    watched: &dreamvm_term::Pid,
    server_b: &dreamvm_term::Pid,
    server_c: &dreamvm_term::Pid,
) -> bool {
    let mut finished = false;
    for _ in 0..64 {
        match a.scheduler.run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value)
                if &pid == watched =>
            {
                assert!(
                    matches!(value.as_portable_atom(), Some(atom) if atom.as_str() == "ok"),
                    "benchmark driver returned something other than ok: {value:?}"
                );
                finished = true;
            }
            RunResult::Exited(pid, reason, value) if &pid == watched => {
                panic!("benchmark driver exited abnormally: {reason:?}, {value:?}")
            }
            RunResult::Exception(pid, error) if &pid == watched => {
                panic!("the benchmark process raised: {error:?}")
            }
            RunResult::Drained => break,
            _ => {}
        }
    }
    for _ in 0..64 {
        let result = b.scheduler.run_one();
        if matches!(result, RunResult::Drained) {
            break;
        }
        assert_server_live(result, server_b);
    }
    for _ in 0..64 {
        let result = c.scheduler.run_one();
        if matches!(result, RunResult::Drained) {
            break;
        }
        assert_server_live(result, server_c);
    }
    a.node
        .drive_scheduler_boot_once(&mut a.scheduler)
        .await
        .expect("drive node A");
    b.node
        .drive_scheduler_boot_once(&mut b.scheduler)
        .await
        .expect("drive node B");
    c.node
        .drive_scheduler_boot_once(&mut c.scheduler)
        .await
        .expect("drive node C");
    finished
}

async fn run_multi_peer_head_isolation(epmd: &EpmdGuard, iterations: u32) {
    let a_name = NodeName::parse("bench_a@127.0.0.1").unwrap();
    let b_name = NodeName::parse("bench_b@127.0.0.1").unwrap();
    let c_name = NodeName::parse("bench_c@127.0.0.1").unwrap();
    let mut a = side(a_name.as_str(), epmd.addr());
    let mut b = side(b_name.as_str(), epmd.addr());
    let mut c = side(c_name.as_str(), epmd.addr());
    for side in [&mut a, &mut b, &mut c] {
        side.node
            .listen("127.0.0.1:0".parse().unwrap())
            .await
            .expect("listen and register with EPMD");
    }
    let (accepted_b, connected_b) = tokio::join!(
        b.node.accept_loop(Some(1), Some(Duration::from_secs(10))),
        a.node.connect(&b_name)
    );
    accepted_b.expect("B accepts A");
    connected_b.expect("A dials B");

    let (accepted_c, connected_c) = tokio::join!(
        c.node.accept_loop(Some(1), Some(Duration::from_secs(10))),
        a.node.connect(&c_name)
    );
    accepted_c.expect("C accepts A");
    connected_c.expect("A dials C");

    let server_b = spawn(&mut b, "serve", &[]);
    let server_c = spawn(&mut c, "serve", &[]);
    for _ in 0..200 {
        assert_server_live(b.scheduler.run_one(), &server_b);
        assert_server_live(c.scheduler.run_one(), &server_c);
    }

    let peer_b = Term::Atom(erly_symbols::Atom::from_utf8(b_name.as_str().as_bytes()).unwrap());
    let peer_c = Term::Atom(erly_symbols::Atom::from_utf8(c_name.as_str().as_bytes()).unwrap());
    let driver = spawn(
        &mut a,
        "multi_peer_isolation",
        &[
            peer_b,
            peer_c,
            Term::Integer(i32::try_from(iterations).expect("iterations fit i32")),
        ],
    );
    let started = Instant::now();
    let deadline = started + Duration::from_secs(600);
    while !step3(&mut a, &mut b, &mut c, &driver, &server_b, &server_c).await {
        assert!(Instant::now() < deadline, "the workload never finished");
    }
    let elapsed = started.elapsed();
    println!(
        "workload=multi_peer_head_isolation iterations={iterations} elapsed_ms={:.1}",
        elapsed.as_secs_f64() * 1000.0
    );
    println!("work_digest=multi_peer_head_isolation-{iterations}-ok");
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let mut args = std::env::args().skip(1).filter(|arg| !arg.starts_with('-'));
    let workload = args.next().unwrap_or_else(|| "pingpong".to_owned());
    if workload == "layout" {
        println!(
            "layout peer_connection_bytes={} option_dist_event_bytes={} dist_event_bytes={}",
            std::mem::size_of::<dreamvm_distribution::PeerConnection>(),
            std::mem::size_of::<Option<dreamvm_resources::DistEvent>>(),
            std::mem::size_of::<dreamvm_resources::DistEvent>(),
        );
        return;
    }
    assert!(
        ["pingpong", "flood", "mixed", "multi_peer_head_isolation"].contains(&workload.as_str()),
        "workload must be pingpong, flood, mixed, multi_peer_head_isolation or layout"
    );
    let iterations = args
        .next()
        .map(|n| n.parse().expect("iterations is a number"))
        .unwrap_or_else(|| default_iterations(&workload));

    let epmd = EpmdGuard::start();
    if workload == "multi_peer_head_isolation" {
        run_multi_peer_head_isolation(&epmd, iterations).await;
        return;
    }

    let a_name = NodeName::parse("bench_a@127.0.0.1").unwrap();
    let b_name = NodeName::parse("bench_b@127.0.0.1").unwrap();
    let mut a = side(a_name.as_str(), epmd.addr());
    let mut b = side(b_name.as_str(), epmd.addr());
    for side in [&mut a, &mut b] {
        side.node
            .listen("127.0.0.1:0".parse().unwrap())
            .await
            .expect("listen and register with EPMD");
    }
    let (accepted, connected) = tokio::join!(
        b.node.accept_loop(Some(1), Some(Duration::from_secs(10))),
        a.node.connect(&b_name)
    );
    accepted.expect("B accepts A");
    connected.expect("A dials B");

    let server = spawn(&mut b, "serve", &[]);
    for _ in 0..200 {
        assert_server_live(b.scheduler.run_one(), &server);
    }

    let peer = Term::Atom(erly_symbols::Atom::from_utf8(b_name.as_str().as_bytes()).unwrap());
    let driver = spawn(
        &mut a,
        &workload,
        &[
            peer,
            Term::Integer(i32::try_from(iterations).expect("iterations fit i32")),
        ],
    );
    let started = Instant::now();
    let deadline = started + Duration::from_secs(600);
    while !step(&mut a, &mut b, &driver, &server).await {
        assert!(Instant::now() < deadline, "the workload never finished");
    }
    let elapsed = started.elapsed();
    println!(
        "workload={workload} iterations={iterations} elapsed_ms={:.1}",
        elapsed.as_secs_f64() * 1000.0
    );
    // This is a terminal row/count receipt, not a payload digest.
    println!("work_digest={workload}-{iterations}-ok");
}
