//! Real-OTP integration tests for `erly-erldist-tls-blocking`.
//!
//! Tests self-skip via availability checks when `epmd`/`erl` are absent.
//! Run directly:
//!   cargo test -p erly-erldist-tls-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain) and a test cert chain committed under
//! `tests/fixtures/tls/`. If either binary is absent the test prints a
//! hint and returns without failing.
//!
//! Per ADR 0016 (adapter-crate oracle carve-out): adapters do not commit
//! oracle files. The live-differential surface is this test.

use std::fs;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use erly_epmd_blocking::PortResponse;
use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use erly_erldist_tls_blocking::{AddressFamily, TlsClientMode, TlsConnectOptions, connect};
use erly_rpc::{LocalCaller, Rpc, Status};
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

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
        let guard = Self { child, port };
        // Poll for epmd readiness with a TCP-connect probe rather than a fixed
        // sleep. Matches the polling primitives `harness::poll_epmd_for_node`
        // uses at the higher tier; inlined here because layer-5 crates cannot
        // depend on the test harness.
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
        let _ = otp_command("epmd")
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
fn wait_for_node_registered(epmd_port: u16, node_short: &str, deadline: Instant) -> bool {
    let opts = erly_epmd_blocking::ConnectOptions {
        port: epmd_port,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_millis(500),
        read_timeout: Duration::from_millis(500),
        write_timeout: Duration::from_millis(500),
    };
    while Instant::now() < deadline {
        match erly_epmd_blocking::port_please(node_short, "127.0.0.1", &opts) {
            Ok(PortResponse::Found(_)) => return true,
            _ => thread::sleep(Duration::from_millis(25)),
        }
    }
    false
}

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

/// Path to the committed TLS fixture directory.
fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("tls")
}

/// Write a runtime-absolute ssl_dist.conf to a temp file.
///
/// The committed `ssl_dist.conf` uses placeholder paths; this function
/// rewrites them to absolute paths pointing at the committed fixtures.
fn write_ssl_dist_conf(tmp_dir: &Path, fixtures: &Path) -> PathBuf {
    let ca = fixtures.join("ca.pem");
    let server_cert = fixtures.join("server.pem");
    let server_key = fixtures.join("server.key");
    let client_cert = fixtures.join("client.pem");
    let client_key = fixtures.join("client.key");

    let conf_content = format!(
        concat!(
            "[",
            "{{client, [",
            "{{cacertfile, \"{ca}\"}},",
            "{{certfile, \"{client_cert}\"}},",
            "{{keyfile, \"{client_key}\"}},",
            "{{verify, verify_peer}},",
            "{{fail_if_no_peer_cert, true}},",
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

    let conf_path = tmp_dir.join("ssl_dist.conf");
    let mut f = fs::File::create(&conf_path).expect("create ssl_dist.conf");
    f.write_all(conf_content.as_bytes())
        .expect("write ssl_dist.conf");
    conf_path
}

// ---------------------------------------------------------------------------
// Integration test
// ---------------------------------------------------------------------------

/// Cross-adapter integration: EPMD lookup + TLS handshake + dist handshake +
/// `rpc:call(erlang, node, [])` round trip against a real OTP node configured
/// with `inet_tls_dist`.
///
/// Verifies the full stack -- `erly-epmd-blocking` +
/// `erly-erldist-tls-blocking` + `erly-rpc` -- talking to real OTP 28.x
/// over TLS.
#[test]
fn connect_tls_and_rpc_call_returns_node_name() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let fixtures = fixtures_dir();
    if !fixtures.join("ca.pem").exists() {
        eprintln!(
            "hint: TLS fixture certs not found under {}; \
             run `cargo xtask gen-erldist-tls-fixtures` to generate them",
            fixtures.display()
        );
        return;
    }

    let epmd_port = free_port();
    let dist_port = free_port();

    let _epmd = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    let tmp_dir = std::env::temp_dir().join("erly_realotp_tls");
    fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let conf_path = write_ssl_dist_conf(&tmp_dir, &fixtures);

    let node_name = "tlstarget@127.0.0.1";
    let cookie = "erly_tls_testcookie";

    let erl_child = otp_command("erl")
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .arg("-name")
        .arg(node_name)
        .arg("-setcookie")
        .arg(cookie)
        .arg("-noshell")
        .arg("-noinput")
        .arg("-proto_dist")
        .arg("inet_tls")
        .arg("-ssl_dist_optfile")
        .arg(conf_path.to_str().expect("valid path"))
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

    // Poll EPMD until the node registers, rather than a fixed sleep.
    let node_short = node_name.split('@').next().expect("split node name");
    let deadline = Instant::now() + Duration::from_secs(10);
    if !wait_for_node_registered(epmd_port, node_short, deadline) {
        panic!("OTP TLS node {node_name} did not register with epmd in 10 s");
    }

    let local_node = NodeName::parse("erly_tls@127.0.0.1").expect("valid node name");
    let local = HandshakeIdentity::new(
        local_node.clone(),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );

    let peer = NodeName::parse(node_name).expect("valid node name");

    // Build TLS config pointing at the test cert fixtures.
    use erly_erldist_tls_blocking::TlsConfig;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use rustls_pki_types::pem::PemObject;
    use std::sync::Arc;

    let ca_der = fs::read(fixtures.join("ca.pem")).expect("read ca.pem");
    let client_cert_der = fs::read(fixtures.join("client.pem")).expect("read client.pem");
    let client_key_der = fs::read(fixtures.join("client.key")).expect("read client.key");

    let mut root_store = rustls::RootCertStore::empty();
    // Parse PEM-encoded CA cert.
    let ca_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_reader_iter(&mut ca_der.as_slice())
            .filter_map(|r| r.ok())
            .collect();
    for cert in &ca_certs {
        root_store.add(cert.clone()).expect("add CA to root store");
    }

    let client_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_reader_iter(&mut client_cert_der.as_slice())
            .filter_map(|r| r.ok())
            .collect();

    let client_key =
        PrivateKeyDer::from_pem_reader(&mut client_key_der.as_slice()).expect("parse private key");

    let tls_config = TlsConfig {
        mode: TlsClientMode::MutualAuth {
            root_store: Arc::new(root_store),
            client_cert_chain: client_certs,
            client_private_key: client_key,
            additional_verifier: None,
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("127.0.0.1".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
    };

    let opts = TlsConnectOptions {
        epmd: erly_epmd_blocking::ConnectOptions {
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

    // OTP registers with EPMD before `rex` (the RPC server) is fully wired
    // into the kernel. The connect+RPC sequence can win the race and find
    // the connection closed mid-RPC. Retry up to 5 times with a brief
    // backoff; each attempt is a fresh TLS+dist handshake. Mirrors the
    // plaintext sibling.
    for attempt in 1..=5 {
        match try_rpc_call_node(&local, &peer, cookie, &opts, &local_node, node_name) {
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
        for event in &events {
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
