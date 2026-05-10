//! Real-OTP integration tests for `rizer-instrument-live`.
//!
//! All tests are `#[ignore]` by default. Run with:
//!   cargo test -p rizer-instrument-live --test realotp -- --ignored --nocapture
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the test prints a hint and
//! returns without failing.
//!
//! Per the scope doc Definition of done: connect, call `allocations`
//! with default options, assert at least one origin is returned (binaries
//! are tagged by default in OTP 28 so the call should succeed); call
//! `carriers` with default options, assert at least one carrier is
//! returned.

use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_blocking::{AddressFamily, ConnectOptions};
use rizer_instrument_live::{AllocationsOptions, CarriersOptions, InstrumentLive};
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
    let node_name = "instrumentlivetest@127.0.0.1";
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

fn connect_to_fixture(fixture: &OtpFixture) -> InstrumentLive {
    let local_node = NodeName::parse("ilclient@127.0.0.1").expect("valid local");
    let local = HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default());
    let peer = NodeName::parse(&fixture.node_name).expect("valid peer");
    let opts = connect_options(fixture.epmd_port);
    InstrumentLive::connect(&local, &peer, fixture.cookie, &opts).expect("InstrumentLive::connect")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Connect, call `allocations` with default options, assert at least one
/// origin is returned (OTP 28 tags binaries by default so `not_enabled`
/// should not fire). Call `carriers`, assert at least one carrier entry.
#[test]
#[ignore]
fn allocations_and_carriers_default_options() {
    let fixture = match start_otp_node() {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let allocs = live
        .allocations(&AllocationsOptions::default())
        .expect("allocations call");
    assert!(
        !allocs.origins().is_empty(),
        "expected at least one allocation origin with default OTP 28 config; got none -- \
         check that +Muatags or equivalent block tagging is enabled on the node"
    );
    eprintln!(
        "allocations: {} origins, histogram_start={}",
        allocs.origins().len(),
        allocs.histogram_start()
    );

    let carriers = live
        .carriers(&CarriersOptions::default())
        .expect("carriers call");
    assert!(
        !carriers.carriers().is_empty(),
        "expected at least one carrier with default OTP 28 config"
    );
    eprintln!("carriers: {} entries", carriers.carriers().len());

    live.close();
}
