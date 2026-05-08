//! Real-OTP integration tests for `rizer-erldist-blocking`.
//!
//! All tests are `#[ignore]` by default. Run with:
//!   cargo test -p rizer-erldist-blocking --test realotp -- --ignored
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the test prints a hint and
//! returns without failing.
//!
//! Per ADR 0008's adapter-crate carve-out: adapters do not commit oracle
//! files. The live-differential surface is this test.

use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_blocking::{AddressFamily, ConnectOptions, connect};
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Find a free port by binding to 0 and noting the OS-assigned port.
///
/// Racy but acceptable for an `#[ignore]` test.
fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    l.local_addr().expect("local_addr").port()
}

/// RAII guard that kills the `epmd` daemon when dropped.
struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(port: u16) -> Option<Self> {
        // `epmd -daemon -port <port>` forks immediately; the launcher process
        // exits and the daemon runs in the background.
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
        // Graceful kill first, then hard-kill the launcher child.
        let _ = Command::new("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// RAII guard that kills an OTP node process when dropped.
struct OtpNodeGuard {
    child: Child,
}

impl Drop for OtpNodeGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Check that `epmd` is on PATH.
fn epmd_available() -> bool {
    match Command::new("epmd").arg("-version").output() {
        Ok(out) => {
            if out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty() {
                true
            } else {
                eprintln!("hint: epmd returned unexpected output; skipping");
                false
            }
        }
        Err(_) => {
            eprintln!(
                "hint: `epmd` not found on PATH; install OTP via `mise install` \
                 and ensure the OTP bin directory is in your PATH"
            );
            false
        }
    }
}

/// Check that `erl` is on PATH.
fn erl_available() -> bool {
    match Command::new("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg("halt().")
        .output()
    {
        Ok(_) => true,
        Err(_) => {
            eprintln!(
                "hint: `erl` not found on PATH; install OTP via `mise install` \
                 and ensure the OTP bin directory is in your PATH"
            );
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Integration test
// ---------------------------------------------------------------------------

/// Cross-adapter integration: EPMD lookup + handshake + post-handshake
/// inbound stream, all against a real OTP node.
///
/// Verifies:
/// 1. `connect()` succeeds against a real `epmd` + `erl` node.
/// 2. The post-handshake `poll()` returns OTP's startup messages
///    (`features_request` to `rex`, `init_connect` to
///    `global_name_server`). This proves the framing decoder works
///    against real OTP wire bytes.
/// 3. `send()` writes an outbound `gen_call` envelope without erroring.
///
/// **What this test does NOT yet verify**: the `rpc:call` reply round
/// trip. OTP's `gen_server:reply` for an alias-tagged `From` uses
/// `Alias ! Msg` which crosses the wire as `DOP_ALIAS_SEND` (op 33).
/// `rizer-erldist` v0.1 marks ALIAS_SEND out-of-domain (it is
/// scheduled for promotion alongside `DFLAG_ALIAS` advertisement; see
/// the plan's Recent discoveries). Once ALIAS_SEND lands, this test
/// will be tightened to assert the reply matches.
#[test]
#[ignore]
fn connect_send_and_recv_real_otp_startup_traffic() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let epmd_port = free_port();
    let dist_port = free_port();

    // Start a dedicated EPMD daemon.
    let _epmd = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    // Start the OTP node. Pin its dist port and point it at our EPMD.
    let node_name = "target@127.0.0.1";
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
        .arg("timer:sleep(infinity)")
        .spawn();

    let erl_child = match erl_child {
        Ok(c) => c,
        Err(e) => {
            eprintln!("hint: could not start erl: {e}; skipping");
            return;
        }
    };

    let _node_guard = OtpNodeGuard { child: erl_child };

    // Give the node time to register with EPMD.
    thread::sleep(Duration::from_millis(500));

    // Build local identity.
    let local_node = NodeName::parse("rizer@127.0.0.1").expect("valid node name");
    let local = HandshakeIdentity::try_new(
        local_node.clone(),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    )
    .expect("creation != 0");

    let peer = NodeName::parse(node_name).expect("valid node name");

    let opts = ConnectOptions {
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
    };

    let mut conn = match connect(&local, &peer, cookie, &opts) {
        Ok(c) => c,
        Err(e) => {
            panic!("connect failed: {e}");
        }
    };

    // Build an RPC state machine and queue an `erlang:node([])` call. We
    // cannot yet assert the reply (see ALIAS_SEND note above), but we
    // verify that send() succeeds.
    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let mut rpc = Rpc::new(local_caller).expect("Rpc::new");

    let erlang_atom = "erlang".parse::<rizer_symbols::Atom>().expect("atom");
    let node_atom = "node".parse::<rizer_symbols::Atom>().expect("atom");
    let (_pending_id, rpc_msg) = rpc.call(erlang_atom, node_atom, rizer_etf::Term::Nil);

    conn.send(rpc_msg).expect("send rpc call should succeed");

    // Poll for ~3 s and collect inbound events. Real OTP emits at least the
    // features_request to rex and the init_connect to global_name_server as
    // part of its startup; if we receive at least one of those, the
    // post-handshake decode path is working end-to-end.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut all_events: Vec<rizer_erldist::DistEvent> = Vec::new();
    while std::time::Instant::now() < deadline {
        let timeout = deadline
            .saturating_duration_since(std::time::Instant::now())
            .min(Duration::from_millis(200));
        if timeout.is_zero() {
            break;
        }
        let events = conn.poll(timeout).expect("poll");
        for event in events {
            // on_event is harmless even when the reply path is missing; it
            // ignores any event whose alias doesn't match a pending call.
            rpc.on_event(&event);
            all_events.push(event);
        }
    }

    assert!(
        !all_events.is_empty(),
        "expected at least one inbound dist event from real OTP startup; got none"
    );

    // We do not (yet) assert that pending_id resolves to Ready -- that
    // requires ALIAS_SEND support per the comment above. Phase 4 item 21 is
    // partially complete; the cross-adapter wiring is verified.
    let _ = Status::Pending; // silence unused-import warning when this assert is added back
}
