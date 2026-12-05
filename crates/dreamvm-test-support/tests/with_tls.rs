//! Real-OTP integration test for `OtpNodeSpec::with_tls`.
//!
//! Boots an OTP node with `inet_tls_dist` enabled via
//! `OtpNodeSpec::with_tls(OtpTlsConfig { ... })`, connects via
//! `erly-dist`'s blocking TLS client, and verifies one
//! `rpc:call(erlang, node, [])` round trip returns the booted node's
//! name.
//!
//! The committed cert fixtures must be present (regenerate via the
//! `gen_certs` module; see `crates/erly-dist/tests/fixtures/tls/README.md`);
//! their absence fails the test. It self-skips when `epmd` / `erl` are
//! absent (`OtpFixture::start` returns `None`).
//!
//! Run directly:
//!   cargo test -p dreamvm-test-support --features otp-harness --test with_tls

#![cfg(feature = "otp-harness")]

mod support;

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{
    OtpFixture, OtpNodeSpec,
    otp_tls::{OtpTlsConfig, TlsVersion},
};
use erly_dist::blocking::tls::{
    AddressFamily, TlsConnectOptions, connect, tls_config_mutual_auth_from_pem_files,
};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_dist::{DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

/// Path to the committed TLS fixture directory, relative to the
/// workspace root.
///
/// Resolved from `CARGO_MANIFEST_DIR` (`dreamvm-test-support`) two levels
/// up to the workspace root, then into the sibling crate's fixture
/// directory.
fn fixtures_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("workspace root")
        .join("crates")
        .join("erly-dist")
        .join("tests")
        .join("fixtures")
        .join("tls")
}

#[test]
fn with_tls_boots_node_and_rpc_returns_node_name() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let fixtures = fixtures_dir();
    assert!(
        fixtures.join("ca.pem").exists(),
        "committed TLS fixture certs are missing under {}; regenerate via the \
         gen_certs module (see crates/erly-dist/tests/fixtures/tls/README.md)",
        fixtures.display()
    );

    let tls_cfg = OtpTlsConfig {
        cacert_path: fixtures.join("ca.pem"),
        server_cert_path: fixtures.join("server.pem"),
        server_key_path: fixtures.join("server.key"),
        client_cert_path: fixtures.join("client.pem"),
        client_key_path: fixtures.join("client.key"),
        verify_peer: true,
        tls_versions: vec![TlsVersion::Tls1_2, TlsVersion::Tls1_3],
    };

    let spec = OtpNodeSpec::new("otpharness_tls")
        .net_ticktime(300)
        .with_tls(tls_cfg);

    let Some(fixture) = support::started_or_skip(OtpFixture::start(&spec), "with_tls") else {
        return;
    };

    assert!(
        fixture.is_tls(),
        "a fixture booted from a with_tls spec must report is_tls()"
    );

    // The plaintext-polling readiness helpers must decline immediately
    // rather than retry a handshake the peer answers with a TLS alert.
    // A generous budget makes the difference obvious: without the guard
    // these spin for the full duration before returning false.
    let started = Instant::now();
    assert!(
        !fixture.wait_for_applications(&["kernel"], Duration::from_secs(5)),
        "wait_for_applications cannot reach a TLS-only peer"
    );
    assert!(
        !fixture.wait_for_registered_name("nonexistent", Duration::from_secs(5)),
        "wait_for_registered_name cannot reach a TLS-only peer"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "both helpers must decline immediately on a TLS peer, took {:?}",
        started.elapsed()
    );

    let node_name = fixture.node_name().to_owned();
    let peer = fixture.peer_node_name();
    let epmd_port = fixture.epmd_port();

    // Build the client TLS config pointing at the committed cert fixtures.
    // Override server_name_override to 127.0.0.1 because the test cert's
    // SAN is an IP address, not a hostname matching the peer's FQDN.
    let mut tls_config = tls_config_mutual_auth_from_pem_files(
        &fixtures.join("ca.pem"),
        &fixtures.join("client.pem"),
        &fixtures.join("client.key"),
    )
    .expect("build TLS config from committed fixtures");
    tls_config.server_name_override = Some(
        rustls::pki_types::ServerName::try_from("127.0.0.1".to_owned())
            .expect("127.0.0.1 is a valid ServerName"),
    );
    // Allow both TLS 1.2 and 1.3 to match the server-side config.
    tls_config.allowed_versions = vec![&rustls::version::TLS12, &rustls::version::TLS13];

    let opts = TlsConnectOptions {
        epmd: erly_epmd::blocking::ConnectOptions {
            port: epmd_port,
            address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            address_family: AddressFamily::V4,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
        },
        connect_timeout: Duration::from_secs(10),
        address_family: AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: tls_config,
    };

    let local = HandshakeIdentity::new(
        NodeName::parse("erly_tls_harness@127.0.0.1").expect("valid node name"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );

    // Retry up to 5 times. The first boot window can race the peer's rex
    // (the RPC server) wiring, and connect/send/poll hiccups on a freshly
    // booted TLS node are retried under the same budget. Each failed
    // attempt is logged to the test output; the final panic names the last
    // failure.
    for attempt in 1..=5 {
        match try_rpc_call_node(&local, &peer, fixture.cookie(), &opts, &node_name) {
            Ok(()) => return,
            Err(reason) if attempt == 5 => {
                panic!(
                    "5 attempts at TLS connect + erlang:node/0 round trip failed; \
                     last failure: {reason}"
                );
            }
            Err(reason) => {
                println!("attempt {attempt}/5 failed: {reason}; retrying");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// One end-to-end attempt: connect, send `erlang:node/0` RPC, drive until
/// reply, assert.
fn try_rpc_call_node(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    opts: &TlsConnectOptions,
    expected_node_name: &str,
) -> Result<(), String> {
    let mut conn = connect(local, peer, cookie, opts).map_err(|e| format!("connect: {e}"))?;

    let local_caller = LocalCaller::try_from(local).map_err(|e| format!("local caller: {e}"))?;
    let mut rpc = Rpc::new(local_caller, false);

    let erlang_atom = "erlang".parse::<erly_symbols::Atom>().expect("static atom");
    let node_atom = "node".parse::<erly_symbols::Atom>().expect("static atom");
    let (pending_id, rpc_msg) = rpc.call(erlang_atom, node_atom, erly_etf::Term::Nil);

    conn.send(rpc_msg).map_err(|e| format!("send: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(5);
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
                    assert_eq!(
                        a.as_str(),
                        expected_node_name,
                        "rpc:call(erlang, node, []) should return {expected_node_name}",
                    );
                    return Ok(());
                }
                other => return Err(format!("expected atom from erlang:node/0, got: {other:?}")),
            },
            Status::Pending => {}
            Status::Unknown => {
                return Err("rpc request is no longer pending; the connection closed \
                     before a reply arrived"
                    .to_owned());
            }
        }
    }
}
