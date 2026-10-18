//! A send to a node that is not connected yet must autoconnect even when it is
//! queued while an earlier send head is still in flight.
//!
//! The drive claims the scheduler's outbox at its top only when no head is
//! pending. A head left in its terminal receipt by the previous drive completes
//! inside the next one, which then claims again. That second claim must ask for
//! the connections its sends need first, or a send to a cold node is claimed
//! without a link and completes as noconnection: silently dropped, where OTP
//! connects and delivers.
//!
//! The sender runs the committed `dist_send_bench` module (a registered
//! `{bench_server, Node} ! Msg` flood that waits for the server's count), once
//! against a warm node and then, while that send is in flight, against a node
//! it has never dialed.
//!
//! Run: cargo test -p dreamvm-node --test autoconnect_mid_drive_claim

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node::DreamNode;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_test_epmd::EpmdGuard;
use erly_etf::Term;
use erly_symbols::NodeName;

const COOKIE: &str = "autoconnectmiddrivecookie";
const BEAM: &[u8] = include_bytes!("../benches/dist_send_path/dist_send_bench.beam");

struct Side {
    scheduler: Scheduler,
    node: DreamNode,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

fn side(name: &str, epmd: SocketAddr) -> Side {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let repr = dreamvm_loader::parse_beam(BEAM).expect("parse the bench module");
    let module = dreamvm_ir::lower(&repr, &bifs).expect("lower the bench module");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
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
        .expect("activate the bench module");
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
        .expect("prepare the entry");
    side.scheduler
        .spawn_activated_module(side.module.clone(), entry, SpawnOpts::default())
}

fn peer_atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

/// A node running the bench server. It accepts `inbound` connections, then
/// serves until told to stop. Returns once it is listening.
fn start_server(
    name: &'static str,
    epmd: SocketAddr,
    inbound: usize,
    stop: Arc<AtomicBool>,
) -> (std::thread::JoinHandle<()>, std::sync::mpsc::Receiver<()>) {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("server runtime");
        runtime.block_on(async move {
            let mut server = side(name, epmd);
            server
                .node
                .listen("127.0.0.1:0".parse().unwrap())
                .await
                .expect("the server must listen and register with EPMD");
            let _serve = spawn(&mut server, "serve", &[]);
            ready_tx.send(()).unwrap();
            if inbound > 0 {
                server
                    .node
                    .accept_loop(Some(inbound), Some(Duration::from_secs(20)))
                    .await
                    .expect("the server must accept its dialer");
            }
            while !stop.load(Ordering::SeqCst) {
                let _ = server.scheduler.run_one();
                server
                    .node
                    .drive_scheduler_boot_once(&mut server.scheduler)
                    .await
                    .expect("server drive");
            }
        });
    });
    (handle, ready_rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_to_a_cold_node_queued_behind_an_in_flight_head_autoconnects() {
    const SENDER: &str = "mid_sender@127.0.0.1";
    const WARM: &str = "mid_warm@127.0.0.1";
    const COLD: &str = "mid_cold@127.0.0.1";

    let daemon = EpmdGuard::start();
    let epmd = daemon.addr();
    let stop = Arc::new(AtomicBool::new(false));
    let (warm_thread, warm_ready) = start_server(WARM, epmd, 1, Arc::clone(&stop));
    let (cold_thread, cold_ready) = start_server(COLD, epmd, 1, Arc::clone(&stop));
    warm_ready.recv_timeout(Duration::from_secs(30)).unwrap();
    cold_ready.recv_timeout(Duration::from_secs(30)).unwrap();

    let mut sender = side(SENDER, epmd);
    sender
        .node
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .expect("the sender must listen and register with EPMD");
    sender
        .node
        .connect(&NodeName::parse(WARM).unwrap())
        .await
        .expect("the sender must dial the warm node");

    // The first drive claims the warm flood and leaves its head in flight.
    let warm_flood = spawn(&mut sender, "flood", &[peer_atom(WARM), Term::Integer(1)]);
    for _ in 0..50 {
        let _ = sender.scheduler.run_one();
    }
    sender
        .node
        .drive_scheduler_boot_once(&mut sender.scheduler)
        .await
        .expect("first drive");

    let cold_flood = spawn(&mut sender, "flood", &[peer_atom(COLD), Term::Integer(1)]);
    let (mut warm_done, mut cold_done) = (false, false);
    let start = Instant::now();
    while !(warm_done && cold_done) && start.elapsed() < Duration::from_secs(15) {
        for _ in 0..16 {
            match sender.scheduler.run_one() {
                RunResult::Exited(pid, _, _) if pid == warm_flood => warm_done = true,
                RunResult::Exited(pid, _, _) if pid == cold_flood => cold_done = true,
                RunResult::Exception(pid, error) => panic!("{pid:?} raised: {error:?}"),
                RunResult::Drained => break,
                _ => {}
            }
        }
        sender
            .node
            .drive_scheduler_boot_once(&mut sender.scheduler)
            .await
            .expect("drive");
    }

    stop.store(true, Ordering::SeqCst);
    warm_thread.join().expect("warm server thread");
    cold_thread.join().expect("cold server thread");
    assert!(warm_done, "the warm flood must finish");
    assert!(
        cold_done,
        "the send to the cold node must autoconnect and be delivered"
    );
}
