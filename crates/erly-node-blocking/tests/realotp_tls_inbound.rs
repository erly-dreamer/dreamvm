//! Real-OTP differential for the Mode-C TLS-inbound accept path.
//!
//! This test closes the deferred entry
//! "OTP-`inet_tls` inbound differential test" in
//! `docs/crates/erly-node-blocking.md`.
//!
//! The existing loopback test (`unit.rs::tls_inbound_peer_connected_event`)
//! proved that a *Rust* TLS client can dial the node's TLS listener. This
//! test flips the initiator to a *real OTP node* booted with
//! `-proto_dist inet_tls`.
//!
//! # Why not `OtpFixture::start` with `.with_tls()`?
//!
//! `OtpFixture::start` runs a `wait_for_applications` readiness probe that
//! dials the OTP node over plaintext dist. A TLS-only OTP node rejects every
//! plaintext probe with a TLS alert; the probe times out and the fixture
//! returns `None`, so the test would silently skip.
//!
//! This test owns its bootstrap directly: `EpmdGuard` + a manually-spawned
//! `erl` child + a local EPMD readiness loop. We never dial OTP from Rust;
//! the OTP node is the initiator and dials INTO our TLS listener via its
//! `-eval` expression.
//!
//! # ssl_dist.conf note: `fail_if_no_peer_cert` in client section
//!
//! The shared `render_ssl_dist_conf` helper puts `{fail_if_no_peer_cert, true}`
//! in both the `{client,...}` and `{server,...}` sections when `verify_peer` is
//! `true`. That is correct for the outbound-only `erly-erldist-tls-blocking`
//! realotp test (OTP is always the TLS server there, so only the server section
//! is used). Here OTP dials OUT, which uses the client section; `ssl:connect`
//! returns `{error, {option, server_only, fail_if_no_peer_cert}}` and
//! `net_kernel:connect_node` returns `false` without connecting. We hand-write
//! the conf so the client section omits that option.
//!
//! # Test structure
//!
//! 1. Start erly-node-blocking with `TlsAcceptOptions` (MutualAuth) using the
//!    cert fixtures from `erly-erldist-tls-blocking`.
//! 2. Register our node with the shared EPMD instance so OTP can resolve us.
//! 3. Boot an OTP node with `-proto_dist inet_tls` and a `-eval` expression
//!    that calls `net_kernel:connect_node('erly_tls_in@127.0.0.1')`.
//! 4. Wait for OTP to appear in EPMD (confirms net_kernel is up).
//! 5. Poll `Node::poll` until `PeerConnected { direction: Inbound }`.
//!
//! Self-skips when:
//! - The committed cert fixtures are absent (run
//!   `cargo xtask gen-erldist-tls-fixtures`).
//! - `epmd` / `erl` are absent on PATH.
//!
//! Run directly:
//!   cargo test -p erly-node-blocking --test realotp_tls_inbound

use std::net::SocketAddr;
use std::path::Path;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use erly_epmd_blocking::{ConnectOptions as EpmdConnectOptions, PortResponse};
use erly_erldist_blocking::TickConfig;
use erly_erldist_tls_blocking::{
    ClientCertVerifier, TlsAcceptOptions, VerifyError, tls_server_config_mutual_auth_from_pem_files,
};
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeEvent,
    NodeMode, PeerDirection,
};
use erly_otp_harness::{EpmdGuard, epmd_available, erl_available, free_port, otp_command};
use erly_symbols::NodeName;
use rustls::pki_types::CertificateDer;

/// Serialise tests in this binary: at most one fixture-backed test runs at a time.
static TEST_SERIAL_LOCK: Mutex<()> = Mutex::new(());

const TIMEOUT: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(20);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Path to the committed TLS fixture directory in erly-erldist-tls-blocking.
fn fixtures_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .join("erly-erldist-tls-blocking")
        .join("tests")
        .join("fixtures")
        .join("tls")
}

/// RAII guard: kill + wait the child process on drop.
struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// A `ClientCertVerifier` that accepts any client cert whose chain has already
/// passed `WebPkiClientVerifier` validation. Test fixtures only.
struct AcceptVerifiedClientCert;

impl ClientCertVerifier for AcceptVerifiedClientCert {
    fn verify(
        &self,
        _peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError> {
        Ok(())
    }
}

/// Poll EPMD on `epmd_port` until `short_name` is registered, or `budget`
/// elapses. Returns `true` once registered; `false` on timeout.
fn wait_for_epmd_registration(epmd_port: u16, short_name: &str, budget: Duration) -> bool {
    let opts = EpmdConnectOptions {
        port: epmd_port,
        address: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(1),
        read_timeout: Duration::from_secs(1),
        write_timeout: Duration::from_secs(1),
        ..EpmdConnectOptions::default()
    };
    let deadline = Instant::now() + budget;
    loop {
        match erly_epmd_blocking::port_please(short_name, "127.0.0.1", &opts) {
            Ok(PortResponse::Found(_)) => return true,
            Ok(PortResponse::NotFound { .. }) => {}
            Err(_) => {} // transient: epmd still starting or momentarily busy
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// OTP dials our TLS listener: end-to-end inbound TLS differential.
///
/// Asserts:
/// 1. `Node::poll` surfaces `PeerConnected { direction: Inbound }` after an
///    OTP node booted with `-proto_dist inet_tls` calls
///    `net_kernel:connect_node` targeting our TLS listener.
/// 2. The connected peer name matches the OTP node's name.
/// 3. `Node::peers()` includes the OTP peer after the handshake.
#[test]
fn otp_tls_node_dials_erly_tls_listener() {
    let fixtures = fixtures_dir();
    if !fixtures.join("ca.pem").exists() {
        eprintln!(
            "hint: TLS fixture certs not found under {}; \
             run `cargo xtask gen-erldist-tls-fixtures` to generate them; \
             skipping",
            fixtures.display()
        );
        return;
    }
    if !epmd_available() || !erl_available() {
        return;
    }

    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // EPMD instance shared by both our node and the OTP peer.
    let epmd_port = free_port();
    let _epmd = match EpmdGuard::start(epmd_port) {
        Some(g) => g,
        None => {
            eprintln!("otp_tls_inbound: failed to spawn epmd; skipping");
            return;
        }
    };

    // TLS accept configuration for our Rust node.
    //
    // Our node presents server.pem; verifies the dialing client (OTP) against
    // ca.pem. OTP presents client.pem as its TLS client cert.
    let server_cfg = tls_server_config_mutual_auth_from_pem_files(
        &fixtures.join("ca.pem"),
        &fixtures.join("server.pem"),
        &fixtures.join("server.key"),
        Arc::new(AcceptVerifiedClientCert),
    )
    .expect("build TLS server config from committed fixtures");

    let accept_opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(30),
        tick: TickConfig::default(),
        tls: server_cfg,
        check_ip: false,
        iface_provider: erly_erldist_blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    };

    let our_short = "erly_tls_in";
    let our_name = NodeName::parse(&format!("{our_short}@127.0.0.1")).expect("valid node name");
    let cookie = "erly_tls_inbound_testcookie";

    let epmd_opts = EpmdConnectOptions {
        port: epmd_port,
        address: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
        ..EpmdConnectOptions::default()
    };

    let config = NodeConfig {
        name: our_name.clone(),
        cookie: cookie.to_string(),
        mode: NodeMode::Visible,
        bind: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
        creation: 4,
        epmd: epmd_opts,
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Participate,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: Some(accept_opts),
        tls_connect: None,
    };

    let mut node = Node::start(config).expect("Node::start with TLS failed");

    // OTP's -eval expression: spawn a process that calls
    // net_kernel:connect_node targeting our Rust TLS node.
    //
    // `net_kernel:connect_node` blocks the calling process for the duration of
    // the dist handshake. We spawn a separate process from -eval so that the
    // node's main loop stays responsive to net_kernel during the handshake.
    let our_name_str = our_name.as_str();
    let eval = format!(
        "spawn(fun() -> \
             net_kernel:connect_node('{our_name_str}'), \
             timer:sleep(infinity) \
         end), \
         timer:sleep(infinity)."
    );

    // Write ssl_dist.conf for the OTP node.
    //
    // The OTP node dials OUT (client section) to reach us and may accept
    // connections (server section). `fail_if_no_peer_cert` is a server-only
    // ssl option; including it in the client section causes ssl:connect to
    // fail immediately. See the module-level doc comment for the full
    // background. We omit it from the client section here.
    let ca = fixtures.join("ca.pem");
    let client_cert = fixtures.join("client.pem");
    let client_key = fixtures.join("client.key");
    let server_cert = fixtures.join("server.pem");
    let server_key = fixtures.join("server.key");
    let conf_content = format!(
        concat!(
            "[{{client, [",
            "{{cacertfile, \"{ca}\"}},",
            "{{certfile, \"{client_cert}\"}},",
            "{{keyfile, \"{client_key}\"}},",
            "{{verify, verify_peer}},",
            "{{versions, ['tlsv1.2','tlsv1.3']}}",
            "]}},",
            "{{server, [",
            "{{cacertfile, \"{ca}\"}},",
            "{{certfile, \"{server_cert}\"}},",
            "{{keyfile, \"{server_key}\"}},",
            "{{verify, verify_peer}},",
            "{{fail_if_no_peer_cert, true}},",
            "{{versions, ['tlsv1.2','tlsv1.3']}}",
            "]}}",
            "]."
        ),
        ca = ca.display(),
        client_cert = client_cert.display(),
        client_key = client_key.display(),
        server_cert = server_cert.display(),
        server_key = server_key.display(),
    );

    // Write ssl_dist.conf to a temp path without requiring the `tempfile` dep.
    let conf_dir = std::env::temp_dir().join(format!("erly_tls_inbound_{}", epmd_port));
    std::fs::create_dir_all(&conf_dir).expect("create ssl_dist.conf dir");
    let conf_path = conf_dir.join("ssl_dist.conf");
    std::fs::write(&conf_path, conf_content).expect("write ssl_dist.conf");
    // Clean up the temp dir on exit regardless of test outcome.
    let _conf_dir_guard = ConfDirGuard(conf_dir.clone());

    let otp_short = "otptlsin";
    let otp_dist_port = free_port();
    let otp_node_name = format!("{otp_short}@127.0.0.1");

    let otp_child = otp_command("erl")
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .arg("-name")
        .arg(&otp_node_name)
        .arg("-setcookie")
        .arg(cookie)
        .arg("-noshell")
        .arg("-noinput")
        .arg("-kernel")
        .arg("inet_dist_listen_min")
        .arg(otp_dist_port.to_string())
        .arg("-kernel")
        .arg("inet_dist_listen_max")
        .arg(otp_dist_port.to_string())
        .arg("-proto_dist")
        .arg("inet_tls")
        .arg("-ssl_dist_optfile")
        .arg(conf_path.to_str().expect("conf_path is valid UTF-8"))
        .arg("-eval")
        .arg(&eval)
        .spawn()
        .expect("spawn erl with -proto_dist inet_tls");

    let _otp_guard = ChildGuard(Some(otp_child));

    // Wait for OTP to register with EPMD. We do NOT attempt a plaintext dist
    // connection to OTP (it would be rejected by its TLS listener).
    if !wait_for_epmd_registration(epmd_port, otp_short, Duration::from_secs(15)) {
        eprintln!(
            "otp_tls_inbound: OTP node `{otp_short}` did not register with epmd within 15s; \
             the TLS boot sequence may have failed (missing ssl app?); skipping"
        );
        node.shutdown().ok();
        return;
    }

    // Poll our node until it surfaces `PeerConnected { direction: Inbound }`.
    // OTP's -eval fires after net_kernel comes up and calls
    // net_kernel:connect_node; the TLS + dist handshake runs concurrently
    // with our poll loop.
    let deadline = Instant::now() + TIMEOUT;
    let mut inbound_peer: Option<NodeName> = None;
    while Instant::now() < deadline {
        for event in node.poll(TICK) {
            if let NodeEvent::PeerConnected {
                direction: PeerDirection::Inbound,
                node: peer_name,
            } = event
            {
                inbound_peer = Some(peer_name);
            }
        }
        if inbound_peer.is_some() {
            break;
        }
    }

    let otp_peer_name = NodeName::parse(&otp_node_name).expect("valid otp node name");
    assert!(
        inbound_peer.is_some(),
        "timed out waiting for inbound TLS PeerConnected from OTP node `{otp_node_name}`; \
         this is the OTP-inet_tls inbound differential -- a failure here means the \
         Mode-C TLS accept path is broken for real OTP peers"
    );
    assert_eq!(
        inbound_peer.as_ref().unwrap(),
        &otp_peer_name,
        "inbound peer name should match the OTP node's announced name"
    );

    // Confirm our node's peer list now includes the OTP node.
    assert!(
        node.peers().contains(&otp_peer_name),
        "Node::peers() should contain the inbound OTP TLS peer"
    );

    node.shutdown().ok();
}

// ---------------------------------------------------------------------------
// RAII helpers
// ---------------------------------------------------------------------------

/// Remove a directory tree on drop.
struct ConfDirGuard(std::path::PathBuf);

impl Drop for ConfDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
