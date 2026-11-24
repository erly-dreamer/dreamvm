//! Real-OTP differential for the Mode-C TLS-inbound accept path.
//!
//! This test closes the deferred entry
//! "OTP-`inet_tls` inbound differential test" in
//! `docs/crates/dreamvm-core-actor.md`.
//!
//! The existing loopback test (`unit.rs::tls_inbound_peer_connected_event`)
//! proved that a *Rust* TLS client can dial the node's TLS listener. This
//! test flips the initiator to a *real OTP node* booted with
//! `-proto_dist inet_tls`.
//!
//! # Test structure
//!
//! 1. Start erly-node-blocking with `TlsAcceptOptions` (MutualAuth) using the
//!    cert fixtures from `erly-erldist-tls-blocking`.
//! 2. Boot an OTP node via `OtpFixture::start` with `.with_tls(cfg)`. The
//!    fixture renders `ssl_dist.conf`, boots the OTP node with
//!    `-proto_dist inet_tls`, and confirms EPMD registration.
//! 3. OTP's `-eval` calls `net_kernel:connect_node` targeting our TLS
//!    listener.
//! 4. Poll `Node::poll` until `PeerConnected { direction: Inbound }`.
//!
//! Self-skips when:
//! - The committed cert fixtures are absent (regenerate via the
//!   `gen_certs` module; see `crates/erly-erldist-tls-blocking/
//!   tests/fixtures/tls/README.md`).
//! - `epmd` / `erl` are absent on PATH.
//!
//! Run directly:
//!   cargo test -p erly-node-blocking --test realotp_tls_inbound

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use erly_epmd::blocking::ConnectOptions as EpmdConnectOptions;
use erly_erldist_blocking::TickConfig;
use erly_erldist_tls_blocking::{
    ClientCertVerifier, TlsAcceptOptions, VerifyError, tls_server_config_mutual_auth_from_pem_files,
};
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeEvent,
    NodeMode, PeerDirection,
};
use erly_otp_harness::otp_tls::OtpTlsConfig;
use erly_otp_harness::{OtpFixture, OtpNodeSpec};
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
             regenerate via the gen_certs module (see \
             crates/erly-erldist-tls-blocking/tests/fixtures/tls/README.md); \
             skipping",
            fixtures.display()
        );
        return;
    }

    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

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

    // EPMD port is determined by the fixture; we fill it in after fixture start.
    let epmd_opts_template = EpmdConnectOptions {
        port: 0, // overridden below with fixture.epmd_port()
        address: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
        ..EpmdConnectOptions::default()
    };

    // OTP's -eval expression: spawn a process that retries
    // net_kernel:connect_node until it returns `true`, then sleeps.
    //
    // `net_kernel:connect_node` blocks the calling process for the duration of
    // the dist handshake. We spawn a separate process from -eval so that the
    // node's main loop stays responsive to net_kernel during the handshake.
    //
    // We retry because our Rust node (`erly_tls_in`) registers with EPMD
    // AFTER `OtpFixture::start` returns (the Node::start call happens below).
    // OTP's -eval fires once net_kernel is up; without retry the first
    // connect_node attempt fails (EPMD lookup returns not_found) and OTP
    // never retries. The 1-second sleep between attempts is generous; in
    // practice our node registers within a few milliseconds of the fixture
    // returning.
    let our_name_str = our_name.as_str();
    let eval = format!(
        "spawn(fun() -> \
             F = fun F() -> \
                 case net_kernel:connect_node('{our_name_str}') of \
                     true -> ok; \
                     _ -> timer:sleep(1000), F() \
                 end \
             end, \
             F(), \
             timer:sleep(infinity) \
         end), \
         timer:sleep(infinity)."
    );

    // Boot the OTP peer with TLS enabled. The harness:
    // - renders ssl_dist.conf (with fail_if_no_peer_cert gated to server
    //   section only, so ssl:connect succeeds on the OTP client side),
    // - boots `erl` with `-proto_dist inet_tls -ssl_dist_optfile <path>`,
    // - confirms EPMD registration (plaintext EPMD regardless of dist crypto),
    // - skips the wait_for_applications RPC probe (auto-set by with_tls,
    //   since a TLS-only node rejects plaintext dist connections).
    let otp_short = "otptlsin";
    let tls_cfg = OtpTlsConfig {
        cacert_path: fixtures.join("ca.pem"),
        server_cert_path: fixtures.join("server.pem"),
        server_key_path: fixtures.join("server.key"),
        client_cert_path: fixtures.join("client.pem"),
        client_key_path: fixtures.join("client.key"),
        ..OtpTlsConfig::default()
    };
    let spec = OtpNodeSpec::new(otp_short)
        .cookie(cookie)
        .eval(eval)
        .net_ticktime(300)
        .readiness_timeout(Duration::from_secs(15))
        .with_tls(tls_cfg);
    // Note: with_tls auto-sets skip_application_readiness; the fixture
    // does not attempt a plaintext dist connect to the TLS-only OTP node.

    // We start the OTP fixture before our own Node so the fixture's EPMD
    // is available to register with. Then we construct the NodeConfig
    // using the fixture's epmd_port.
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => {
            eprintln!("otp_tls_inbound: OtpFixture::start returned None; skipping");
            return;
        }
    };

    let epmd_opts = EpmdConnectOptions {
        port: fixture.epmd_port(),
        ..epmd_opts_template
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
        spawn_defer_timeout: None,
    };

    let mut node = Node::start(config).expect("Node::start with TLS failed");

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

    let otp_node_name = format!("{otp_short}@127.0.0.1");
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
    // fixture drops here, killing the OTP peer and the EPMD daemon.
}
