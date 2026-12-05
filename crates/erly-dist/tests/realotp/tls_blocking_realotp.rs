//! Real-OTP integration tests for the blocking TLS adapter.
//!
//! Tests self-skip via availability checks when `epmd`/`erl` are absent.
//! Run directly:
//!   cargo test -p erly-dist --features blocking,tls --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain) and a test cert chain committed under
//! `tests/fixtures/tls/`. If either binary is absent the test prints a
//! hint and returns without failing.
//!
//! Per ADR 0016 (adapter-crate oracle carve-out): adapters do not commit
//! oracle files. The live-differential surface is this test.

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

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Path to the committed TLS fixture directory for this crate.
fn fixtures_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("tls")
}

// ---------------------------------------------------------------------------
// Integration test
// ---------------------------------------------------------------------------

/// Cross-adapter integration: EPMD lookup + TLS handshake + dist handshake +
/// `rpc:call(erlang, node, [])` round trip against a real OTP node configured
/// with `inet_tls_dist`.
///
/// Verifies the full stack (blocking EPMD lookup, the blocking TLS adapter,
/// and the RPC state machine) talking to the `mise.toml`-pinned OTP over
/// TLS.
#[test]
fn connect_tls_and_rpc_call_returns_node_name() {
    let fixtures = fixtures_dir();
    // The committed fixture set is five files; the config below names all of
    // them. A missing set is a fixture-integrity failure naming the absent
    // files; only an absent external OTP toolchain skips the test (handled
    // by OtpFixture::start below).
    let required = [
        "ca.pem",
        "server.pem",
        "server.key",
        "client.pem",
        "client.key",
    ];
    let missing: Vec<_> = required
        .iter()
        .map(|f| fixtures.join(f))
        .filter(|p| !p.exists())
        .collect();
    if !missing.is_empty() {
        let names: Vec<_> = missing.iter().map(|p| p.display().to_string()).collect();
        panic!(
            "TLS fixture certs missing: {}; regenerate via the gen_certs module (see \
             crates/erly-dist/tests/fixtures/tls/README.md)",
            names.join(", ")
        );
    }

    let tls_cfg = OtpTlsConfig {
        cacert_path: fixtures.join("ca.pem"),
        server_cert_path: fixtures.join("server.pem"),
        server_key_path: fixtures.join("server.key"),
        client_cert_path: fixtures.join("client.pem"),
        client_key_path: fixtures.join("client.key"),
        verify_peer: true,
        tls_versions: vec![TlsVersion::Tls1_2, TlsVersion::Tls1_3],
    };

    let fixture = match OtpFixture::start(
        &OtpNodeSpec::new("tlstarget")
            .with_tls(tls_cfg)
            .cookie("erly_tls_testcookie"),
    ) {
        Some(f) => f,
        None => {
            eprintln!("hint: harness fixture unavailable; skipping");
            return;
        }
    };

    let node_name = fixture.node_name().to_owned();
    let peer = fixture.peer_node_name();
    let epmd_port = fixture.epmd_port();

    // Build the client TLS config pointing at the committed cert fixtures.
    // The peer's host is the numeric loopback address. Pin the expected
    // server identity to `127.0.0.1` so verification matches the committed
    // certificate's `IP Address:127.0.0.1` SAN entry (it also lists
    // `DNS:localhost`).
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
        NodeName::parse("erly_tls@127.0.0.1").expect("valid node name"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );

    // OTP registers with EPMD before `rex` (the RPC server) is fully wired
    // into the kernel. The connect+RPC sequence can win the race and find
    // the connection closed mid-RPC. Retry up to 5 times with a brief
    // backoff; each attempt is a fresh TLS+dist handshake. Mirrors the
    // plaintext sibling.
    for attempt in 1..=5 {
        match try_rpc_call_node(&local, &peer, fixture.cookie(), &opts, &node_name) {
            Ok(()) => return,
            Err(reason) if attempt == 5 => {
                panic!(
                    "5 attempts at TLS connect + erlang:node/0 round trip failed; \
                     last failure: {reason}"
                );
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// One end-to-end attempt over TLS. See the plaintext sibling's
/// `try_rpc_call_node` for the rationale; this is structurally identical
/// except for the `TlsConnectOptions` type.
fn try_rpc_call_node(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    opts: &TlsConnectOptions,
    expected_node_name: &str,
) -> Result<(), String> {
    let mut conn = connect(local, peer, cookie, opts).map_err(|e| format!("connect: {e}"))?;

    let local_caller =
        LocalCaller::try_from_raw(local.node_name.clone(), 1).expect("nonzero creation literal");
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
                    return Ok(());
                }
                other => panic!("expected atom reply from erlang:node/0, got: {other:?}"),
            },
            Status::Pending => {}
            Status::Unknown => {
                return Err("connection closed before rpc reply (rex race)".to_owned());
            }
        }
    }
}
