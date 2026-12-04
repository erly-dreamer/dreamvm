//! Real-OTP integration tests for the plaintext blocking adapter.
//!
//! Tests self-skip via inline `epmd`/`erl` availability checks (this
//! crate sits below the harness, so it does not use `OtpFixture`).
//! Run directly:
//!   cargo test -p erly-dist --features blocking --test suite
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the test prints a hint and
//! returns without failing.
//!
//! Per ADR 0016 (adapter-crate oracle carve-out): adapters do not
//! commit oracle files. The live-differential surface is this test.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use erly_dist::blocking::{AddressFamily, ConnectOptions, DistConnection, connect};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_dist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_epmd::blocking::PortResponse;
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Find a free port by binding to 0 and noting the OS-assigned port.
///
/// Racy but acceptable under parallel `cargo test` (TOCTOU between drop and re-bind).
fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    l.local_addr().expect("local_addr").port()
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

/// RAII guard that kills the `epmd` daemon when dropped.
struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(port: u16) -> Option<Self> {
        // `epmd -daemon -port <port>` forks immediately; the launcher process
        // exits and the daemon runs in the background.
        let child = otp_command("epmd")
            .arg("-daemon")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        let guard = Self { child, port };
        // Poll for epmd readiness with a TCP-connect probe rather than a fixed
        // sleep. Workspace-parallel load can stretch the spawn delay well past
        // 200 ms; polling matches what `harness::poll_epmd_for_node` does at
        // the higher tier, but we keep it inline so this layer-5 crate has no
        // dep on the test harness.
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("loopback addr");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
                return Some(guard);
            }
            thread::sleep(Duration::from_millis(25));
        }
        None
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        // Graceful kill first, bounded so a wedged `epmd -kill` cannot hang
        // the test binary in Drop; then hard-kill the launcher child.
        if let Ok(mut kill) = otp_command("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .spawn()
        {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if matches!(kill.try_wait(), Ok(Some(_))) {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let _ = kill.kill();
            let _ = kill.wait();
        }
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
    match otp_command("epmd").arg("-version").output() {
        Ok(out) => {
            if out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty() {
                true
            } else {
                if matrix_row_required() {
                    panic!("epmd returned unexpected output for selected OTP row");
                }
                eprintln!("hint: epmd returned unexpected output; skipping");
                false
            }
        }
        Err(_) => {
            if matrix_row_required() {
                panic!("epmd unavailable for selected OTP row");
            }
            eprintln!(
                "hint: `epmd` not found on PATH; install OTP via `mise install` \
                 and ensure the OTP bin directory is in your PATH"
            );
            false
        }
    }
}

/// Poll EPMD until `node_short` is registered, or `deadline` passes.
/// Returns true if the node registered in time.
fn wait_for_node_registered(epmd_port: u16, node_short: &str, deadline: Instant) -> bool {
    let opts = erly_epmd::blocking::ConnectOptions {
        port: epmd_port,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_millis(500),
        read_timeout: Duration::from_millis(500),
        write_timeout: Duration::from_millis(500),
    };
    while Instant::now() < deadline {
        match erly_epmd::blocking::port_please(node_short, "127.0.0.1", &opts) {
            Ok(PortResponse::Found(_)) => return true,
            _ => thread::sleep(Duration::from_millis(25)),
        }
    }
    false
}

/// Check that `erl` is on PATH.
fn erl_available() -> bool {
    match otp_command("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg("halt().")
        .output()
    {
        Ok(_) => true,
        Err(_) => {
            if matrix_row_required() {
                panic!("erl unavailable for selected OTP row");
            }
            eprintln!(
                "hint: `erl` not found on PATH; install OTP via `mise install` \
                 and ensure the OTP bin directory is in your PATH"
            );
            false
        }
    }
}

/// Start an OTP node with a pinned dist port, pointed at our private EPMD.
/// Returns the child process on success (caller wraps it in an `OtpNodeGuard`).
fn start_otp_node(epmd_port: u16, dist_port: u16, node_name: &str, cookie: &str) -> Option<Child> {
    otp_command("erl")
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
        .spawn()
        .map_err(|e| eprintln!("hint: could not start erl: {e}; skipping"))
        .ok()
}

// ---------------------------------------------------------------------------
// Integration test
// ---------------------------------------------------------------------------

/// Cross-adapter integration: EPMD lookup + handshake + post-handshake
/// `rpc:call(erlang, node, [])` round trip against a real OTP node.
///
/// Verifies the full stack -- `erly-epmd-blocking` +
/// The blocking adapter plus the RPC state machine -- talking to real OTP 28.x.
/// The reply path goes through `DOP_ALIAS_SEND` (op 33) per OTP's
/// `gen:reply` for alias-tagged `From`s; we advertise `DFLAG_ALIAS` in
/// our outgoing flag set so OTP uses the alias path.
#[test]
fn connect_and_rpc_call_returns_node_name() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let epmd_port = free_port();
    let dist_port = free_port();

    // Start a dedicated EPMD daemon.
    let _epmd = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None if matrix_row_required() => {
            panic!("could not start epmd on port {epmd_port} for a selected OTP row")
        }
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    // Start the OTP node. Pin its dist port and point it at our EPMD.
    let node_name = "target@127.0.0.1";
    let cookie = "erly_testcookie";

    let erl_child = match start_otp_node(epmd_port, dist_port, node_name, cookie) {
        Some(c) => c,
        None if matrix_row_required() => {
            panic!("could not start OTP node {node_name} for a selected OTP row")
        }
        None => return,
    };

    let _node_guard = OtpNodeGuard { child: erl_child };

    // Poll EPMD until the node registers, rather than a fixed sleep. The
    // node short-name is the bit before the `@`.
    let node_short = node_name.split('@').next().expect("split node name");
    let deadline = Instant::now() + Duration::from_secs(10);
    if !wait_for_node_registered(epmd_port, node_short, deadline) {
        panic!("OTP node {node_name} did not register with epmd in 10 s");
    }

    // Build local identity.
    let local_node = NodeName::parse("erly@127.0.0.1").expect("valid node name");
    let local = HandshakeIdentity::new(
        local_node.clone(),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );

    let peer = NodeName::parse(node_name).expect("valid node name");

    let opts = ConnectOptions {
        epmd: erly_epmd::blocking::ConnectOptions {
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

    // OTP registers with EPMD before `rex` (the RPC server) is fully wired
    // into the kernel. A connection that wins the race against `rex` startup
    // completes the dist handshake, sends the RegSend, and then gets a
    // `Closed` event because OTP terminates the connection during peer
    // setup. Retry the whole connect+RPC sequence up to 5 times with a
    // brief backoff; each attempt is its own fresh connection. Once `rex`
    // is up, attempts succeed in well under a second.
    let mut rpc_ok = false;
    for attempt in 1..=5 {
        match try_rpc_call_node(&local, &peer, cookie, &opts, &local_node, node_name) {
            Ok(()) => {
                rpc_ok = true;
                break;
            }
            Err(reason) if attempt == 5 => {
                panic!(
                    "5 attempts at connect + erlang:node/0 round trip failed; \
                     last failure: {reason}"
                );
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
    assert!(rpc_ok, "rpc:call phase did not succeed");

    // Phase 1b: WARM atom-cache validation. Two rpc:calls on ONE connection;
    // the second reuses the atoms the first taught the peer, so it goes out
    // as a 'D' frame carrying ATOM_CACHE_REFs (outbound_hits > 0). Both
    // replies arriving proves live OTP decodes erly's WARM-cache 'D' frames
    // (slot references to previously-taught atoms), not just the cold
    // all-new-entries path phase 1 exercises. Retry guards the rex race.
    let mut warm_ok = false;
    for attempt in 1..=5 {
        match try_warm_atom_cache_reuse(&local, &peer, cookie, &opts, &local_node, node_name) {
            Ok(()) => {
                warm_ok = true;
                break;
            }
            Err(reason) if attempt == 5 => {
                panic!("5 attempts at warm atom-cache reuse failed; last failure: {reason}");
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
    assert!(warm_ok, "warm atom-cache phase did not succeed");

    // Phase 2: `health_check` round trip against the same live node. This is
    // the direct real-OTP validation of the probe's reply matching -- the
    // probe must recognise rex's `erlang:node/0` reply as its own (matched on
    // the alias), not accept any inbound message. rex is up by now (phase 1
    // succeeded), so this normally passes on the first attempt; retry guards
    // the rare residual race.
    for attempt in 1..=5 {
        match try_health_check_node(&local, &peer, cookie, &opts) {
            Ok(rtt) => {
                assert!(
                    rtt <= Duration::from_secs(2),
                    "health_check round-trip should be well under the 2s probe \
                     timeout, got {rtt:?}"
                );
                return;
            }
            Err(reason) if attempt == 5 => {
                panic!("5 attempts at health_check failed; last failure: {reason}");
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Real-OTP fragmentation differential (BEAM-compat, ADR 0008).
///
/// Sends `rpc:call(erlang, byte_size, [<<N bytes>>])` where the binary argument
/// is large enough to push the outbound `$gen_call` REG_SEND past the 64 KiB
/// dist fragment threshold (`ERTS_DIST_FRAGMENT_SIZE`, `dist.h`). erly
/// negotiates `DFLAG_FRAGMENTS` by default, so the message is split into a
/// `DIST_FRAG_HEADER('E')` start fragment + `DIST_FRAG_CONT('F')`
/// continuations. The integer reply arriving (equal to the binary size) proves
/// a real OTP-29 node ACCEPTED and DECODED erly's fragmented frames -- the
/// exact path that previously dropped the connection with "got a corrupted
/// distribution header" because `encode_fragmented` nested a spurious
/// `131 'D'` after the frag header.
///
/// This is the strongest available proof of the wire-format fix: the
/// constructed-input wire-byte assertions in the codec's
/// `connection_unit.rs` pin the bytes, and this pins that C BEAM accepts them.
#[test]
fn connect_and_rpc_call_large_fragmented_arg() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let epmd_port = free_port();
    let dist_port = free_port();

    let _epmd = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None if matrix_row_required() => {
            panic!("could not start epmd on port {epmd_port} for a selected OTP row")
        }
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    let node_name = "fragtarget@127.0.0.1";
    let cookie = "erly_testcookie";

    let erl_child = match start_otp_node(epmd_port, dist_port, node_name, cookie) {
        Some(c) => c,
        None if matrix_row_required() => {
            panic!("could not start OTP node {node_name} for a selected OTP row")
        }
        None => return,
    };
    let _node_guard = OtpNodeGuard { child: erl_child };

    let node_short = node_name.split('@').next().expect("split node name");
    let deadline = Instant::now() + Duration::from_secs(10);
    if !wait_for_node_registered(epmd_port, node_short, deadline) {
        panic!("OTP node {node_name} did not register with epmd in 10 s");
    }

    let local_node = NodeName::parse("erly@127.0.0.1").expect("valid node name");
    let local = HandshakeIdentity::new(
        local_node.clone(),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse(node_name).expect("valid node name");

    let opts = ConnectOptions {
        epmd: erly_epmd::blocking::ConnectOptions {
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

    // 256 KiB binary: comfortably past 64 KiB, forcing several continuation
    // fragments (the 256 KiB regime the perf rig confirmed drops a real peer
    // pre-fix).
    let big_len: usize = 256 * 1024;

    let mut ok = false;
    for attempt in 1..=5 {
        match try_large_fragmented_rpc(&local, &peer, cookie, &opts, &local_node, big_len) {
            Ok(()) => {
                ok = true;
                break;
            }
            Err(reason) if attempt == 5 => {
                panic!(
                    "5 attempts at a >64KiB fragmented rpc:call failed; \
                     last failure: {reason}"
                );
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
    assert!(ok, "fragmented rpc:call phase did not succeed");
}

/// One attempt: connect, send `rpc:call(erlang, byte_size, [<<big>>])` whose
/// encoded REG_SEND exceeds the fragment threshold, and confirm OTP replies
/// with the integer size (proving it decoded the fragmented frames). Returns
/// `Err` on the transient rex-startup race so the caller can retry.
fn try_large_fragmented_rpc(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    opts: &ConnectOptions,
    local_node: &NodeName,
    big_len: usize,
) -> Result<(), String> {
    let mut conn = connect(local, peer, cookie, opts).map_err(|e| format!("connect: {e}"))?;
    let local_caller = LocalCaller::try_from_raw(local_node.clone(), 1).expect("nonzero literal");
    let mut rpc = Rpc::new(local_caller, false);

    let erlang_atom = "erlang".parse::<erly_symbols::Atom>().expect("atom");
    let byte_size_atom = "byte_size".parse::<erly_symbols::Atom>().expect("atom");
    let big_bin = erly_etf::Term::Binary(vec![0x5au8; big_len]);
    let args = erly_etf::Term::List {
        elements: vec![big_bin],
        tail: Box::new(erly_etf::Term::Nil),
    };
    let (pending_id, rpc_msg) = rpc.call(erlang_atom, byte_size_atom, args);

    conn.send(rpc_msg).map_err(|e| format!("send: {e}"))?;

    let attempt_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let timeout = attempt_deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(100));
        if timeout.is_zero() {
            return Err(format!(
                "timeout; pending status = {:?}",
                rpc.poll(pending_id)
            ));
        }
        let events = conn.poll(timeout).map_err(|e| format!("poll: {e}"))?;
        for event in events {
            rpc.on_event(event);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => {
                let got = match &reply {
                    erly_etf::Term::Integer(v) if *v >= 0 => *v as usize,
                    erly_etf::Term::SmallInteger(v) => *v as usize,
                    other => panic!("expected integer byte_size reply, got: {other:?}"),
                };
                assert_eq!(
                    got, big_len,
                    "erlang:byte_size/1 over the dist link must return the \
                     full binary length, proving OTP reassembled every fragment"
                );
                return Ok(());
            }
            Status::Pending => {}
            Status::Unknown => {
                return Err("connection closed before reply (rex race / frag reject)".to_owned());
            }
        }
    }
}

/// One `health_check` attempt against the booted node: connect, probe, return
/// the observed round-trip duration. Returns `Err(reason)` on transient
/// failures (connection closed before the reply during the rex-startup race)
/// so the caller can retry.
fn try_health_check_node(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    opts: &ConnectOptions,
) -> Result<Duration, String> {
    let mut conn = connect(local, peer, cookie, opts).map_err(|e| format!("connect: {e}"))?;
    conn.health_check(Duration::from_secs(2))
        .map_err(|e| format!("health_check: {e}"))
}

/// One end-to-end attempt: connect, send `rpc:call(erlang, node, [])`,
/// poll for the reply. Returns `Err(reason)` on transient failures
/// (connection closed before reply, transport reset) so the caller can
/// retry; panics on assertion failures (wrong reply shape, etc).
fn try_rpc_call_node(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    opts: &ConnectOptions,
    local_node: &NodeName,
    expected_node_name: &str,
) -> Result<(), String> {
    let mut conn = connect(local, peer, cookie, opts).map_err(|e| format!("connect: {e}"))?;

    let local_caller = LocalCaller::try_from_raw(local_node.clone(), 1).expect("nonzero literal");
    let mut rpc = Rpc::new(local_caller, false);

    let erlang_atom = "erlang".parse::<erly_symbols::Atom>().expect("atom");
    let node_atom = "node".parse::<erly_symbols::Atom>().expect("atom");
    let (pending_id, rpc_msg) = rpc.call(erlang_atom, node_atom, erly_etf::Term::Nil);

    conn.send(rpc_msg).map_err(|e| format!("send: {e}"))?;

    let attempt_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let timeout = attempt_deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(100));
        if timeout.is_zero() {
            return Err(format!(
                "timeout; pending status = {:?}",
                rpc.poll(pending_id)
            ));
        }

        let events = conn.poll(timeout).map_err(|e| format!("poll: {e}"))?;
        for event in events {
            rpc.on_event(event);
        }

        match rpc.poll(pending_id) {
            Status::Ready(reply) => match &reply {
                erly_etf::Term::Atom(a) => {
                    assert_eq!(
                        a.as_str(),
                        expected_node_name,
                        "rpc:call(erlang, node, []) should return {expected_node_name}",
                    );
                    // Functional differential for erly's atom-cache ('D')
                    // ENCODER. erly negotiates DFLAG_DIST_HDR_ATOM_CACHE by
                    // default, so this $gen_call was emitted as a 'D'
                    // distribution-header frame that taught its atoms
                    // ($gen_call, rex, call, erlang, node, ...) to the peer.
                    // The reply arriving proves live OTP DECODED our 'D'
                    // header -- the correct differential for the encoder.
                    // (A byte-exact 'D' oracle is the wrong tool: atom-cache
                    // slot assignment is encoder-private -- the decoder learns
                    // slots from the wire -- so erly's hash-chosen slots
                    // legitimately differ from OTP's. See erldist Open Q10.)
                    let stats = conn
                        .atom_cache_stats()
                        .expect("DFLAG_DIST_HDR_ATOM_CACHE negotiated by default");
                    assert!(
                        stats.outbound_entries > 0,
                        "the $gen_call should have taught atoms to OTP via the \
                         'D' header (outbound_entries > 0); got {stats:?}"
                    );
                    return Ok(());
                }
                other => panic!("expected atom reply from erlang:node/0, got: {other:?}"),
            },
            Status::Pending => {}
            Status::Unknown => {
                // The connection saw a `Closed` event before the reply
                // arrived -- the rex/net_kernel startup race. Drop this
                // connection and let the caller retry.
                return Err("connection closed before rpc reply (rex race)".to_owned());
            }
        }
    }
}

/// Two `rpc:call(erlang, node, [])`s on ONE connection, validating the WARM
/// atom-cache `'D'` encode path against live OTP. The first call is cold (all
/// atoms new -> taught to the peer, `outbound_hits == 0`); the second reuses
/// those atoms, emitting `ATOM_CACHE_REF`s in its `'D'` header
/// (`outbound_hits > 0`). Both replies arriving proves OTP decodes erly's
/// slot references to previously-taught atoms. Returns `Err` on the
/// transient rex-startup race so the caller can retry.
fn try_warm_atom_cache_reuse(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    opts: &ConnectOptions,
    local_node: &NodeName,
    expected_node_name: &str,
) -> Result<(), String> {
    let mut conn = connect(local, peer, cookie, opts).map_err(|e| format!("connect: {e}"))?;
    let local_caller = LocalCaller::try_from_raw(local_node.clone(), 1).expect("nonzero literal");
    let mut rpc = Rpc::new(local_caller, false);

    let erlang_atom = "erlang".parse::<erly_symbols::Atom>().expect("atom");
    let node_atom = "node".parse::<erly_symbols::Atom>().expect("atom");

    // First call: cold cache -- every atom is a new entry taught to OTP.
    drive_one_node_call(
        &mut conn,
        &mut rpc,
        &erlang_atom,
        &node_atom,
        expected_node_name,
    )?;
    let after_first = conn
        .atom_cache_stats()
        .expect("DFLAG_DIST_HDR_ATOM_CACHE negotiated by default");
    // The counter contract is deterministic on a fresh connection: once both
    // replies have arrived, a wrong hit count is an encoder defect, not a
    // transient race, so it panics instead of joining the retry loop (where a
    // later attempt's success could supersede it).
    assert_eq!(
        after_first.outbound_hits, 0,
        "first (cold) call should teach atoms with no outbound hits; got {after_first:?}"
    );

    // Second call: identical atoms -> reused from the outbound cache and
    // emitted as ATOM_CACHE_REFs. If OTP could not decode those slot
    // references, this call's reply would never arrive (the drive times out).
    drive_one_node_call(
        &mut conn,
        &mut rpc,
        &erlang_atom,
        &node_atom,
        expected_node_name,
    )?;
    let after_second = conn
        .atom_cache_stats()
        .expect("DFLAG_DIST_HDR_ATOM_CACHE negotiated by default");
    assert!(
        after_second.outbound_hits > 0,
        "second call should reuse cached atoms (outbound_hits > 0); got {after_second:?}"
    );
    Ok(())
}

/// Send one `rpc:call(Module, Function, [])` and drive `conn` until the reply
/// arrives, asserting it equals `expected`. Returns `Err` on the rex-startup
/// race (`Status::Unknown`) or timeout so the caller can retry; panics on a
/// wrong reply shape.
fn drive_one_node_call(
    conn: &mut DistConnection,
    rpc: &mut Rpc,
    module: &erly_symbols::Atom,
    function: &erly_symbols::Atom,
    expected: &str,
) -> Result<(), String> {
    let (pending_id, msg) = rpc.call(module.clone(), function.clone(), erly_etf::Term::Nil);
    conn.send(msg).map_err(|e| format!("send: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(100));
        if timeout.is_zero() {
            return Err(format!(
                "timeout; pending status = {:?}",
                rpc.poll(pending_id)
            ));
        }
        let events = conn.poll(timeout).map_err(|e| format!("poll: {e}"))?;
        for event in events {
            rpc.on_event(event);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => match &reply {
                erly_etf::Term::Atom(a) => {
                    assert_eq!(a.as_str(), expected, "rpc:call reply mismatch");
                    return Ok(());
                }
                other => panic!("expected atom reply, got: {other:?}"),
            },
            Status::Pending => {}
            Status::Unknown => return Err("connection closed before reply (rex race)".to_owned()),
        }
    }
}

// ---------------------------------------------------------------------------
// Dynamic node name (DFLAG_NAME_ME) against a real OTP acceptor
// ---------------------------------------------------------------------------

/// Connect to a real OTP node requesting a dynamic node name
/// (`DFLAG_NAME_ME`) and confirm the acceptor assigns one.
///
/// This is the real-OTP differential for the initiator-side dynamic-name
/// path: erly sends a host-only `send_name` with `DFLAG_NAME_ME`, OTP
/// replies with a `named:` status carrying a generated `Name@Host` and a
/// creation, and the resulting connection records that assigned identity
/// (the host we sent, a non-`undefined` name part, and a nonzero creation).
#[test]
fn connect_with_dynamic_name_gets_acceptor_assigned_name() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let epmd_port = free_port();
    let dist_port = free_port();

    let _epmd = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None if matrix_row_required() => {
            panic!("could not start epmd on port {epmd_port} for a selected OTP row")
        }
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    let node_name = "dyntarget@127.0.0.1";
    let cookie = "erly_testcookie";

    let erl_child = match start_otp_node(epmd_port, dist_port, node_name, cookie) {
        Some(c) => c,
        None if matrix_row_required() => {
            panic!("could not start OTP node {node_name} for a selected OTP row")
        }
        None => return,
    };
    let _node_guard = OtpNodeGuard { child: erl_child };

    let node_short = node_name.split('@').next().expect("split node name");
    let deadline = Instant::now() + Duration::from_secs(10);
    if !wait_for_node_registered(epmd_port, node_short, deadline) {
        panic!("OTP node {node_name} did not register with epmd in 10 s");
    }

    // Dynamic-name local identity: `undefined@<host>` with DFLAG_NAME_ME set.
    // `initiate` sends only the host and clears PUBLISHED; the acceptor picks
    // the name part. Creation starts at 0 (the placeholder) and is replaced by
    // the assigned value.
    let local = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid node name"),
        0,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    );
    let peer = NodeName::parse(node_name).expect("valid node name");

    let opts = ConnectOptions {
        epmd: erly_epmd::blocking::ConnectOptions {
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

    // The net_kernel startup race applies here too; retry the fresh connect.
    for attempt in 1..=5 {
        match connect(&local, &peer, cookie, &opts) {
            Ok(conn) => {
                let assigned = conn.local_node_name();
                assert_eq!(
                    assigned.host(),
                    "127.0.0.1",
                    "the acceptor must keep the host we sent"
                );
                assert_ne!(
                    assigned.name(),
                    "undefined",
                    "the acceptor must assign a real name part, got {assigned}"
                );
                assert_ne!(
                    conn.local_creation(),
                    0,
                    "the acceptor must assign a nonzero creation"
                );
                return;
            }
            Err(_) if attempt < 5 => thread::sleep(Duration::from_millis(100)),
            Err(e) => panic!("5 attempts at dynamic-name connect failed; last: {e}"),
        }
    }
}
