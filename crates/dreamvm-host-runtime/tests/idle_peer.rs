//! An embedded VM must run, answer evals, receive, and drain just as fast with
//! a connected-but-idle distribution peer as with no peer at all.

// Every case loads OTP applications and evaluates Erlang, which needs the BEAM runtime.
#![cfg(all(feature = "cluster", feature = "beam-core"))]
#![forbid(unsafe_code)]

use dreamvm_host_runtime::VmNodeExt;
use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dreamvm_cluster::{EpmdOwnership, EpmdStrategy};
use dreamvm_host_runtime::embedded_node::{NamedNodeConfig, NamedVm};
use dreamvm_host_runtime::{Delivery, ProcessSpec, ShutdownOutcome, Vm, VmConfig};
use dreamvm_nif::Bytes;
use erly_dist::tokio::{
    ConnectOptions, DFlags, DistConnection, HandshakeIdentity, HandshakeRole, connect,
};
use erly_symbols::{Atom, NodeName};

const COOKIE: &str = "idle-peer-cookie";

/// How many times to repeat the workload eval and keep the fastest result.
const TIMED_EVALS: usize = 3;

static SERIAL: Mutex<()> = Mutex::new(());

fn serial_guard() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct FixtureLibrary {
    root: tempfile::TempDir,
}

impl FixtureLibrary {
    fn idle_peer_probes() -> Self {
        let root = tempfile::tempdir().expect("create fixture library");
        let ebin = root.path().join("idle_peer_probes-1.0.0").join("ebin");
        std::fs::create_dir_all(&ebin).expect("create fixture library");
        std::fs::write(
            ebin.join("ring.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("ring"),
        )
        .expect("write committed ring fixture");
        for module in ["erlang", "erts_internal"] {
            std::fs::write(
                ebin.join(format!("{module}.beam")),
                dreamvm_test_support::fixtures::fixture_bytes(&format!("otp/{module}")),
            )
            .expect("write committed preloaded wrapper");
        }
        Self { root }
    }

    fn root(&self) -> &Path {
        self.root.path()
    }
}

fn idle_peer_node(name: &str) -> NamedNodeConfig {
    NamedNodeConfig::new(NodeName::parse(name).expect("valid node name"), COOKIE)
        .epmd(
            EpmdStrategy::Private,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        )
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
}

fn expect_private_epmd(vm: &Vm) -> SocketAddr {
    let Some((address, ownership)) = vm.named_node_epmd() else {
        panic!("a private named VM must report the EPMD it registered with");
    };
    assert_eq!(
        ownership,
        EpmdOwnership::Embedded,
        "a private named VM hosts its own EPMD"
    );
    address
}

fn idle_peer_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build the peer connection runtime")
}

/// Connect one hidden erly initiator to the VM's private EPMD on `runtime`
/// and hold it without ever polling it: a connected-but-idle peer.
fn connect_idle_peer(
    runtime: &tokio::runtime::Runtime,
    epmd: SocketAddr,
    peer: &str,
    target: &str,
) -> DistConnection {
    runtime.block_on(async {
        let identity = HandshakeIdentity::new(
            NodeName::parse(peer).expect("valid peer node name"),
            1,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        connect(
            &identity,
            &NodeName::parse(target).expect("valid target node name"),
            COOKIE,
            &ConnectOptions {
                epmd_address: epmd,
                ..ConnectOptions::default()
            },
        )
        .await
        .expect("the hidden peer must handshake with the VM")
    })
}

fn fastest_ring_eval(vm: &Vm) -> (Duration, i64) {
    let mut fastest = Duration::MAX;
    let mut hops = 0;
    for attempt in 0..TIMED_EVALS {
        let started = Instant::now();
        let count: i64 = vm
            .node()
            .eval_blocking("ring", "run", [2_i64, 2000_i64], Duration::from_secs(5))
            .expect("ring:run/2 must complete");
        let elapsed = started.elapsed();
        if attempt == 0 {
            hops = count;
            assert!(hops > 0, "the ring must record hops");
        }
        assert_eq!(count, hops, "every ring eval must record the same count");
        fastest = fastest.min(elapsed);
    }
    (fastest, hops)
}

/// The median latency of an idle-VM eval: each eval arrives after a 5 ms
/// sleep, so the VM has settled into its idle wait when it lands.
fn median_eval_latency(vm: &Vm) -> Duration {
    const EVALS: usize = 21;
    let mut latencies = Vec::with_capacity(EVALS);
    for _ in 0..EVALS {
        std::thread::sleep(Duration::from_millis(5));
        let started = Instant::now();
        let _node: Atom = vm
            .node()
            .eval_blocking("erlang", "node", &[] as &[i64], Duration::from_secs(2))
            .expect("erlang:node/0 must answer");
        latencies.push(started.elapsed());
    }
    latencies.sort();
    latencies[EVALS / 2]
}

#[test]
fn an_idle_vm_answers_evals_promptly_with_an_idle_peer_connected() -> Result<(), Box<dyn Error>> {
    let _serial = serial_guard();
    let fixture = FixtureLibrary::idle_peer_probes();
    let vm = NamedVm::start_blocking(
        VmConfig::new().library_dir(fixture.root()),
        idle_peer_node("eval_idle_peer@127.0.0.1"),
    )?;
    let epmd = expect_private_epmd(vm.vm());
    let peer_runtime = idle_peer_runtime();

    let alone = median_eval_latency(vm.vm());
    let _peer = connect_idle_peer(
        &peer_runtime,
        epmd,
        "eval_rider@127.0.0.1",
        "eval_idle_peer@127.0.0.1",
    );
    let connected = median_eval_latency(vm.vm());

    assert!(
        connected < alone * 2 + Duration::from_millis(5),
        "the median eval latency with an idle peer connected ({connected:?}) must stay at the \
         no-peer latency ({alone:?})"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}

#[cfg(target_os = "linux")]
fn process_cpu_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("read /proc/self/stat");
    let tail = stat.rsplit(')').next().expect("the stat fields after comm");
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let utime: u64 = fields[11].parse().expect("utime field");
    let stime: u64 = fields[12].parse().expect("stime field");
    utime + stime
}

#[cfg(target_os = "linux")]
#[test]
fn an_idle_vm_with_an_idle_peer_stays_idle() -> Result<(), Box<dyn Error>> {
    let _serial = serial_guard();
    let fixture = FixtureLibrary::idle_peer_probes();
    let vm = NamedVm::start_blocking(
        VmConfig::new().library_dir(fixture.root()),
        idle_peer_node("quiet_cpu_peer@127.0.0.1"),
    )?;
    let epmd = expect_private_epmd(vm.vm());

    std::thread::sleep(Duration::from_millis(500));
    let alone_start = process_cpu_ticks();
    std::thread::sleep(Duration::from_millis(2000));
    let alone = process_cpu_ticks() - alone_start;

    let peer_runtime = idle_peer_runtime();
    let _peer = connect_idle_peer(
        &peer_runtime,
        epmd,
        "quiet_cpu_rider@127.0.0.1",
        "quiet_cpu_peer@127.0.0.1",
    );
    std::thread::sleep(Duration::from_millis(500));
    let connected_start = process_cpu_ticks();
    std::thread::sleep(Duration::from_millis(2000));
    let connected = process_cpu_ticks() - connected_start;

    assert!(
        alone < 100,
        "an idle VM without a peer must not spin ({alone} CPU ticks over 2 s)"
    );
    assert!(
        connected < 100,
        "an idle VM with an idle peer must not spin ({connected} CPU ticks over 2 s)"
    );
    assert!(
        connected < 2 * alone + 10,
        "the connected VM's CPU ({connected} ticks over 2 s) must stay near the no-peer CPU \
         ({alone} ticks)"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}

#[test]
fn an_idle_vm_receives_a_large_message_promptly_with_an_idle_peer_connected()
-> Result<(), Box<dyn Error>> {
    use erly_dist::Term as EtfTerm;
    use erly_dist::tokio::AsyncAdapter;
    use erly_symbols::Pid as ErlPid;

    let _serial = serial_guard();
    let fixture = FixtureLibrary::idle_peer_probes();
    let vm = NamedVm::start_blocking(
        VmConfig::new().library_dir(fixture.root()),
        idle_peer_node("large_msg_peer@127.0.0.1"),
    )?;
    let epmd = expect_private_epmd(vm.vm());
    let peer_runtime = idle_peer_runtime();
    let mut peer = connect_idle_peer(
        &peer_runtime,
        epmd,
        "large_msg_rider@127.0.0.1",
        "large_msg_peer@127.0.0.1",
    );

    let (len_tx, len_rx) = std::sync::mpsc::channel();
    let _collector = vm.node().spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            while let Some(Delivery::Info((tag, body))) = ctx.recv::<(Atom, Bytes)>().await {
                if tag.as_str() == "collect" {
                    let _ = len_tx.send(body.as_slice().len());
                }
            }
            Ok(())
        })
        .registered(Atom::known("msg_probe_collector")),
    )?;

    let expected = 8 * 1024 * 1024;
    let payload = vec![0x5D_u8; expected];
    let started = Instant::now();
    peer_runtime
        .block_on(peer.send(erly_dist::tokio::DistMessage::RegSend {
            from: ErlPid::new(Atom::known("large_msg_rider@127.0.0.1"), 1, 0, 1),
            to_name: Atom::known("msg_probe_collector"),
            message: EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("collect")),
                EtfTerm::Binary(payload),
            ]),
            trace_token: None,
        }))
        .expect("the large RegSend must flush");

    let observed_len = len_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("the 8 MiB message must arrive within 1 s of the send");
    assert_eq!(observed_len, expected);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the 8 MiB message must be observable within 1 s of the send (took {:?})",
        started.elapsed()
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}

#[test]
fn a_busy_vm_keeps_its_speed_with_an_idle_peer_connected() -> Result<(), Box<dyn Error>> {
    let _serial = serial_guard();
    let fixture = FixtureLibrary::idle_peer_probes();
    let vm = NamedVm::start_blocking(
        VmConfig::new().library_dir(fixture.root()),
        idle_peer_node("busy_idle_peer@127.0.0.1"),
    )?;
    let epmd = expect_private_epmd(vm.vm());
    let peer_runtime = idle_peer_runtime();

    let (alone, alone_hops) = fastest_ring_eval(vm.vm());
    let _peer = connect_idle_peer(
        &peer_runtime,
        epmd,
        "busy_rider@127.0.0.1",
        "busy_idle_peer@127.0.0.1",
    );
    let (connected, connected_hops) = fastest_ring_eval(vm.vm());
    assert_eq!(
        connected_hops, alone_hops,
        "the connected workload must complete identically"
    );

    assert!(
        connected < alone * 2 + Duration::from_millis(250),
        "ring:run(2, 2000) with an idle hidden peer connected ({connected:?}) must stay near \
         the peer-free eval ({alone:?})"
    );
    // `ring:run(2, 2000)` leaves the second ring worker parked in `receive`
    // after the first worker receives `{token, 0}` and replies. Retire those
    // anonymous ring workers before graceful VM drain.
    let vm_core = dreamvm_host_runtime::internal_seams::vm_core(vm.vm());
    let dir = vm_core.dir();
    for raw in dir.all_live_pids() {
        if dir.registered_name_of(raw).is_none() {
            let _ = vm_core.node().exit_raw(raw, "kill");
        }
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
