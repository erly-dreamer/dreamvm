//! Real-OTP integration tests for `rizer-process-info`.
//!
//! All tests are `#[ignore]` by default. Run with:
//!   cargo test -p rizer-process-info --test realotp -- --ignored --nocapture
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the test prints a hint and
//! returns without failing.
//!
//! Per the scope doc Definition of done:
//! - Connect, call `list_processes()`, assert non-empty.
//! - Pick a pid, call `info(pid)`, assert status / priority / message_queue_len
//!   are populated.
//! - Call `info_items(pid, &[Memory, Reductions, Label])`, assert memory and
//!   reductions are populated (label may be None for an unlabeled process).
//! - Construct a dead pid, call `info(dead)`, assert `Ok(None)`.
//! - On OTP 28, `Item::Label` is supported; query it and assert no
//!   `UnexpectedReply` (an unlabeled process returns `{label, undefined}`
//!   which decodes to `label: Some(None)`).

use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_blocking::{AddressFamily, ConnectOptions};
use rizer_process_info::{Item, ProcessInfoLive};
use rizer_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Helpers (verbatim from instrument-live's realotp.rs)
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
    let node_name = "processinfotest@127.0.0.1";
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

fn connect_to_fixture(fixture: &OtpFixture) -> ProcessInfoLive {
    let local_node = NodeName::parse("pitest_client@127.0.0.1").expect("valid local");
    let local = HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default());
    let peer = NodeName::parse(&fixture.node_name).expect("valid peer");
    let opts = connect_options(fixture.epmd_port);
    ProcessInfoLive::connect(&local, &peer, fixture.cookie, &opts)
        .expect("ProcessInfoLive::connect")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Connect, exercise list_processes, info, info_items, and dead-pid handling.
#[test]
#[ignore]
fn process_info_live_against_real_otp() {
    let fixture = match start_otp_node() {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- list_processes --
    let pids = live.list_processes().expect("list_processes");
    assert!(
        !pids.is_empty(),
        "list_processes should return at least the init/kernel_sup processes"
    );
    eprintln!("list_processes: {} pids", pids.len());

    // -- info (default 17-item set) --
    let pid = &pids[0];
    let info = live
        .info(pid)
        .expect("info call")
        .expect("process should be alive");

    assert!(
        info.status.is_some(),
        "status should be populated by the default info call"
    );
    assert!(
        info.priority.is_some(),
        "priority should be populated by the default info call"
    );
    assert!(
        info.message_queue_len.is_some(),
        "message_queue_len should be populated by the default info call"
    );
    eprintln!(
        "info: status={:?}, priority={:?}, message_queue_len={:?}",
        info.status, info.priority, info.message_queue_len
    );

    // -- info_items: memory + reductions + label --
    let items = &[Item::Memory, Item::Reductions, Item::Label];
    let info2 = live
        .info_items(pid, items)
        .expect("info_items call")
        .expect("process should still be alive");

    assert!(
        info2.memory.is_some(),
        "memory should be populated when explicitly requested"
    );
    assert!(
        info2.reductions.is_some(),
        "reductions should be populated when explicitly requested"
    );
    // Label may be None (unlabeled process returns {label, undefined} -> Some(None))
    // or Some(None) for the undefined case. Either way the call should not error.
    eprintln!(
        "info_items: memory={:?}, reductions={:?}, label={:?}",
        info2.memory, info2.reductions, info2.label
    );

    // -- dead pid -> Ok(None) --
    let node_atom = Atom::from_utf8(fixture.node_name.as_bytes()).expect("valid atom");
    let dead_pid = Pid::new(node_atom, 999_999, 0, 1);
    let dead_result = live
        .info(&dead_pid)
        .expect("info on dead pid should not error");
    assert!(
        dead_result.is_none(),
        "info on dead pid should return Ok(None), got {dead_result:?}"
    );
    eprintln!("dead pid test: Ok(None) as expected");

    live.close();
}
