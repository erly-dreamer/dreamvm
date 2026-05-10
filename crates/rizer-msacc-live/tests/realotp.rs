//! Real-OTP integration tests for `rizer-msacc-live`.
//!
//! All tests are `#[ignore]` by default. Run with:
//!   cargo test -p rizer-msacc-live --test realotp -- --ignored --nocapture
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the test prints a hint and
//! returns without failing.
//!
//! Per the scope doc Definition of done: connect, call `available()` and
//! assert true; call `sample(Duration::from_millis(100))` and assert the
//! returned `MsaccData::threads()` is non-empty; call `stats()` and
//! assert the same. OTP 28 enables microstate accounting by default.

use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_blocking::{AddressFamily, ConnectOptions};
use rizer_msacc_live::{MsaccKind, MsaccLive};
use rizer_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    l.local_addr().expect("local_addr").port()
}

struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(port: u16) -> Option<Self> {
        let child = Command::new("epmd")
            .arg("-daemon")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        thread::sleep(Duration::from_millis(200));
        Some(Self { child, port })
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = Command::new("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct OtpNodeGuard {
    child: Child,
}

impl Drop for OtpNodeGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn epmd_available() -> bool {
    match Command::new("epmd").arg("-version").output() {
        Ok(out) => out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty(),
        Err(_) => {
            eprintln!("hint: `epmd` not found on PATH; install OTP via `mise install`");
            false
        }
    }
}

fn erl_available() -> bool {
    match Command::new("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg("halt().")
        .output()
    {
        Ok(_) => true,
        Err(_) => {
            eprintln!("hint: `erl` not found on PATH; install OTP via `mise install`");
            false
        }
    }
}

struct OtpFixture {
    _epmd: EpmdGuard,
    _node: OtpNodeGuard,
    epmd_port: u16,
    node_name: String,
    cookie: &'static str,
}

fn start_otp_node() -> Option<OtpFixture> {
    if !epmd_available() || !erl_available() {
        return None;
    }
    let epmd_port = free_port();
    let dist_port = free_port();
    let epmd = EpmdGuard::start(epmd_port)?;
    let node_name = "msacclivetest@127.0.0.1";
    let cookie = "rizer_testcookie";

    let erl_child = Command::new("erl")
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .arg("-name")
        .arg(node_name)
        .arg("-setcookie")
        .arg(cookie)
        .arg("-noshell")
        .arg("-noinput")
        .arg("-kernel")
        .arg("inet_dist_listen_min")
        .arg(dist_port.to_string())
        .arg("-kernel")
        .arg("inet_dist_listen_max")
        .arg(dist_port.to_string())
        .arg("-epmd_port")
        .arg(epmd_port.to_string())
        .arg("-eval")
        .arg("timer:sleep(infinity).")
        .spawn()
        .ok()?;

    thread::sleep(Duration::from_millis(800));

    Some(OtpFixture {
        _epmd: epmd,
        _node: OtpNodeGuard { child: erl_child },
        epmd_port,
        node_name: node_name.to_string(),
        cookie,
    })
}

fn connect_options(epmd_port: u16) -> ConnectOptions {
    ConnectOptions {
        epmd: rizer_epmd_blocking::ConnectOptions {
            port: epmd_port,
            address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            address_family: AddressFamily::V4,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
        },
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(10),
        ..Default::default()
    }
}

fn connect_to_fixture(fixture: &OtpFixture) -> MsaccLive {
    let local_node = NodeName::parse("msaccclient@127.0.0.1").expect("valid local");
    let local = HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default());
    let peer = NodeName::parse(&fixture.node_name).expect("valid peer");
    let opts = connect_options(fixture.epmd_port);
    MsaccLive::connect(&local, &peer, fixture.cookie, &opts).expect("MsaccLive::connect")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Connect, call `available()` (assert true), `sample(100ms)` (assert
/// non-empty threads), `stats()` (assert non-empty threads).
///
/// OTP 28 enables microstate accounting by default, so all three calls
/// should succeed and return scheduler-thread data.
#[test]
#[ignore]
fn available_sample_stats_against_real_otp() {
    let fixture = match start_otp_node() {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    // available()
    let is_available = live.available().expect("available() call");
    assert!(
        is_available,
        "OTP 28 microstate accounting should be available by default"
    );
    eprintln!("available: {is_available}");

    // sample(100ms)
    let sample_data = live
        .sample(Duration::from_millis(100))
        .expect("sample(100ms) call");
    assert!(
        !sample_data.threads().is_empty(),
        "sample() must return at least one thread (every BEAM has schedulers)"
    );
    assert_eq!(
        sample_data.kind(),
        MsaccKind::Data,
        "msacc:stats/0 returns msacc_data kind"
    );
    eprintln!(
        "sample: {} threads, kind={:?}",
        sample_data.threads().len(),
        sample_data.kind()
    );
    for t in sample_data.threads() {
        eprintln!(
            "  {:?}#{}: {} states",
            t.thread_type,
            t.id,
            t.counters.len()
        );
    }

    // stats()
    let snap = live.stats().expect("stats() call");
    assert!(
        !snap.threads().is_empty(),
        "stats() must return at least one thread"
    );
    eprintln!(
        "stats: {} threads, kind={:?}",
        snap.threads().len(),
        snap.kind()
    );

    live.close();
}
