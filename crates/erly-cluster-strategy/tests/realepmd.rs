//! Real-EPMD integration test for `erly-cluster-strategy`.
//!
//! Tests self-skip when `epmd` is absent. Run directly:
//!   cargo test -p erly-cluster-strategy --test realepmd
//!
//! Requires `epmd` on PATH (from the `mise.toml`-pinned OTP toolchain). If
//! the binary is absent the test prints a hint and returns without failing.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use erly_cluster_strategy::{DiscoveryStrategy, EpmdConnectOptions, EpmdLocalStrategy, NameDomain};
use erly_epmd::blocking::{NodeType, Protocol, RegisterRequest, register};

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind 0")
        .local_addr()
        .expect("local_addr")
        .port()
}

fn otp_command(program: &str) -> Command {
    match std::env::var("ERLY_OTP_VERSION") {
        Ok(version) if !version.trim().is_empty() => {
            let mut cmd = Command::new("mise");
            cmd.arg("exec")
                .arg(format!("erlang@{}", version.trim()))
                .arg("--")
                .arg(program);
            cmd
        }
        _ => Command::new(program),
    }
}

fn matrix_row_required() -> bool {
    std::env::var("ERLY_OTP_VERSION")
        .ok()
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(port: u16) -> Option<Self> {
        let child = otp_command("epmd")
            .arg("-daemon")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        // Poll until the daemon is accepting TCP connections. A fixed sleep
        // races under workspace-parallel preflight load; a TCP probe is
        // deterministic. Budget: 3 seconds with 20ms inter-poll cadence.
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
                break;
            }
            if Instant::now() >= deadline {
                return None; // daemon never came up; caller skips the test
            }
            thread::sleep(Duration::from_millis(20));
        }
        Some(Self { child, port })
    }

    fn opts(&self) -> EpmdConnectOptions {
        EpmdConnectOptions {
            port: self.port,
            address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            address_family: erly_epmd::blocking::AddressFamily::V4,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
        }
    }

    fn loopback_opts(&self) -> EpmdConnectOptions {
        let mut o = self.opts();
        o.address = None;
        o
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = otp_command("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn epmd_available() -> bool {
    let available = otp_command("epmd").arg("-version").output().is_ok();
    if !available && matrix_row_required() {
        panic!("epmd unavailable for selected OTP row");
    }
    available
}

#[test]
fn epmd_local_strategy_diffs_against_real_daemon() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not found on PATH; install OTP via `mise install`");
        return;
    }

    let port = free_port();
    let _guard = EpmdGuard::start(port).expect("start epmd");

    let mut strategy = EpmdLocalStrategy::new("127.0.0.1", NameDomain::Longnames)
        .with_epmd_options(_guard.opts())
        .with_poll_interval(Duration::from_secs(1));

    // No nodes registered yet -- first poll yields empty added/removed.
    let initial = strategy.poll().expect("poll");
    assert!(initial.added.is_empty(), "no nodes initially: {initial:?}");
    assert!(initial.removed.is_empty());
    assert!(!initial.steady);

    // Register a fake node.
    let listen_port = free_port();
    let registration = register(
        &RegisterRequest {
            name: "discovered".to_owned(),
            port: listen_port,
            node_type: NodeType::Normal,
            protocol: Protocol::TcpIpv4,
            highest_version: 6,
            lowest_version: 6,
            extra: Vec::new(),
        },
        &_guard.loopback_opts(),
    )
    .expect("register");

    // Next poll should report the node as added.
    let second = strategy.poll().expect("poll");
    assert_eq!(second.added.len(), 1, "one new node: {second:?}");
    assert_eq!(second.added[0].name(), "discovered");
    assert_eq!(second.added[0].host(), "127.0.0.1");
    assert!(second.removed.is_empty());

    // Polling again with no change yields an empty diff.
    let third = strategy.poll().expect("poll");
    assert!(third.added.is_empty());
    assert!(third.removed.is_empty());

    // Drop the registration -- daemon unregisters the node.
    drop(registration);

    // Poll until the strategy reports the node as removed. A fixed 200ms
    // sleep raced under workspace-parallel preflight load; polling is
    // deterministic. Budget: 3 seconds with 50ms inter-poll cadence.
    let unregister_deadline = Instant::now() + Duration::from_secs(3);
    let fourth = loop {
        let diff = strategy.poll().expect("poll");
        if diff.removed.iter().any(|p| p.name() == "discovered") {
            break diff;
        }
        // Not yet removed -- keep polling.
        assert!(
            Instant::now() < unregister_deadline,
            "strategy never reported 'discovered' as removed within 3s"
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert!(fourth.added.is_empty(), "no new nodes: {fourth:?}");
    assert_eq!(fourth.removed.len(), 1);
    assert_eq!(fourth.removed[0].name(), "discovered");
}
