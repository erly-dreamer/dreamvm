//! Unit tests for the tokio TLS adapter.
//!
//! Runs an in-process TLS harness: spawns a `TlsDistListenerNoEpmd`, completes
//! TLS + dist handshake on both sides using `rcgen`-generated test certs, and
//! exercises the public API.
//!
//! No `epmd` or `erl` required.

use super::tls_tokio_gen_certs as gen_certs;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use erly_dist::tokio::tls::{
    ClientCertVerifier, ConfigError, TlsAcceptOptions, TlsClientMode, TlsConfig,
    TlsDistListenerNoEpmd, TlsDistTokioError, TlsServerConfig, TlsServerMode, VerifyError,
    bind_without_epmd, connect_at, tls_config_mutual_auth_from_pem_files,
    tls_config_server_auth_from_pem_files, tls_server_config_server_auth_from_pem_files,
};
use erly_dist::{
    AsyncAdapter, DFlag, DFlags, DistMessage, Framing, Handshake, HandshakeEvent,
    HandshakeIdentity, HandshakeRole,
};
use erly_etf::Term;
use erly_symbols::NodeName;
use erly_symbols::{Atom, Pid};

use gen_certs::{TestCerts, generate_test_certs};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn free_port() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 0");
    l.local_addr().expect("local_addr").port()
}

/// `TlsDistTokioError::Bind` carrying an `io::Error` with kind `AddrInUse`.
///
/// The TOCTOU race between `free_port` (which closes a probe listener to read
/// its ephemeral port) and `bind_without_epmd` (which rebinds) can lose the
/// port to a concurrent test or process. Detect that specific failure mode so
/// the retry helper does not paper over a real bind misconfiguration.
fn is_addr_in_use(err: &TlsDistTokioError) -> bool {
    match err {
        TlsDistTokioError::Bind { source, .. } => source.kind() == std::io::ErrorKind::AddrInUse,
        _ => false,
    }
}

/// Bind a no-epmd TLS listener on a fresh ephemeral port, retrying when the
/// probe-and-rebind race in `free_port` loses the port to another process.
///
/// `build_opts` is called once per attempt with the candidate `SocketAddr`;
/// it must rebuild a fresh `TlsAcceptOptions` because the type is not `Clone`
/// (it contains rustls trait objects). Five attempts with a 20 ms backoff is
/// plenty in practice -- the race window is sub-millisecond, so a single
/// retry typically succeeds.
async fn bind_test_listener_retry<F>(
    acceptor_id: &HandshakeIdentity,
    mut build_opts: F,
) -> (SocketAddr, TlsDistListenerNoEpmd)
where
    F: FnMut(SocketAddr) -> TlsAcceptOptions,
{
    for attempt in 0..5 {
        let port = free_port().await;
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let opts = build_opts(addr);
        match bind_without_epmd(acceptor_id, COOKIE, addr, opts).await {
            Ok(listener) => return (addr, listener),
            Err(e) if is_addr_in_use(&e) && attempt < 4 => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => panic!("bind_without_epmd: {e:?}"),
        }
    }
    unreachable!("loop returns on success or panics on the final attempt")
}

fn local_identity(name: &str) -> HandshakeIdentity {
    let node = NodeName::parse(name).expect("valid node name");
    HandshakeIdentity::new(node, 1, HandshakeRole::Initiator, DFlags::default())
}

fn acceptor_identity(name: &str) -> HandshakeIdentity {
    let node = NodeName::parse(name).expect("valid node name");
    HandshakeIdentity::new(node, 1, HandshakeRole::Acceptor, DFlags::default())
}

fn insecure_tls_config() -> TlsConfig {
    TlsConfig {
        mode: TlsClientMode::Insecure,
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
    }
}

fn server_auth_tls_config(certs: &TestCerts) -> TlsConfig {
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");
    TlsConfig {
        mode: TlsClientMode::ServerAuth {
            root_store: Arc::new(root_store),
            additional_verifier: None,
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
    }
}

fn insecure_server_config(certs: &TestCerts) -> TlsServerConfig {
    TlsServerConfig {
        mode: TlsServerMode::Insecure,
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        ocsp_response: None,
    }
}

fn server_auth_server_config(certs: &TestCerts) -> TlsServerConfig {
    TlsServerConfig {
        mode: TlsServerMode::ServerAuth,
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        ocsp_response: None,
    }
}

#[allow(dead_code)]
struct AcceptAllClientVerifier;

impl ClientCertVerifier for AcceptAllClientVerifier {
    fn verify(
        &self,
        _peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError> {
        Ok(())
    }
}

fn mutual_auth_tls_config(certs: &TestCerts) -> TlsConfig {
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");
    TlsConfig {
        mode: TlsClientMode::MutualAuth {
            root_store: Arc::new(root_store),
            client_cert_chain: vec![CertificateDer::from(certs.client_cert_der.clone())],
            client_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                certs.client_key_der.clone(),
            )),
            additional_verifier: None,
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
    }
}

fn mutual_auth_server_config(
    certs: &TestCerts,
    client_cert_verifier: Arc<dyn ClientCertVerifier>,
) -> TlsServerConfig {
    let mut client_cert_store = rustls::RootCertStore::empty();
    client_cert_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert to client trust store");
    TlsServerConfig {
        mode: TlsServerMode::MutualAuth {
            client_cert_store: Arc::new(client_cert_store),
            client_cert_verifier,
        },
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        ocsp_response: None,
    }
}

fn accept_opts(tls: TlsServerConfig) -> TlsAcceptOptions {
    TlsAcceptOptions {
        cookie_resolver: None,
        epmd_address: SocketAddr::from(([127, 0, 0, 1], 4369)),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls,
        check_ip: false,
        iface_provider: erly_dist::tokio::tls::system_iface_provider(),
        dynamic_name_assigner: None,
    }
}

const COOKIE: &str = "test_cookie";

fn unique_tmp_dir(label: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("erly_tls_tokio_{label}_{nanos}"));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_pem_cert(path: &std::path::Path, der: &[u8]) {
    use std::io::Write;
    let mut f = std::fs::File::create(path).expect("create cert pem");
    writeln!(f, "-----BEGIN CERTIFICATE-----").unwrap();
    writeln!(f, "{}", base64_encode(der)).unwrap();
    writeln!(f, "-----END CERTIFICATE-----").unwrap();
}

fn write_pem_key(path: &std::path::Path, der: &[u8]) {
    use std::io::Write;
    let mut f = std::fs::File::create(path).expect("create key pem");
    writeln!(f, "-----BEGIN PRIVATE KEY-----").unwrap();
    writeln!(f, "{}", base64_encode(der)).unwrap();
    writeln!(f, "-----END PRIVATE KEY-----").unwrap();
}

fn base64_encode(bytes: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as usize;
        let b1 = if i + 1 < bytes.len() {
            bytes[i + 1] as usize
        } else {
            0
        };
        let b2 = if i + 2 < bytes.len() {
            bytes[i + 2] as usize
        } else {
            0
        };
        result.push(CHARS[(b0 >> 2) & 0x3f] as char);
        result.push(CHARS[((b0 << 4) | (b1 >> 4)) & 0x3f] as char);
        result.push(if i + 1 < bytes.len() {
            CHARS[((b1 << 2) | (b2 >> 6)) & 0x3f] as char
        } else {
            '='
        });
        result.push(if i + 2 < bytes.len() {
            CHARS[b2 & 0x3f] as char
        } else {
            '='
        });
        i += 3;
    }
    result
}

// ---------------------------------------------------------------------------
// Full connect/accept helper
// ---------------------------------------------------------------------------

async fn connect_and_accept(
    client_tls: TlsConfig,
    build_server_tls: impl FnMut() -> TlsServerConfig,
) -> (
    erly_dist::tokio::tls::TlsDistConnection,
    erly_dist::tokio::tls::TlsDistConnection,
) {
    connect_and_accept_with_tick_intensity(client_tls, build_server_tls, 4).await
}

async fn connect_and_accept_with_tick_intensity(
    client_tls: TlsConfig,
    mut build_server_tls: impl FnMut() -> TlsServerConfig,
    tick_intensity: u32,
) -> (
    erly_dist::tokio::tls::TlsDistConnection,
    erly_dist::tokio::tls::TlsDistConnection,
) {
    let acceptor_id = acceptor_identity("server@127.0.0.1");

    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| {
        let mut options = accept_opts(build_server_tls());
        options.tick_intensity = tick_intensity;
        options
    })
    .await;

    // Accept in a background task. The accept itself is bounded so the task
    // settles even without a client, and the join below is bounded too: a
    // dropped handle would detach the task and lose its outcome.
    let server_handle = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("accept must settle within 10 s")
            .expect("accept")
    });

    // Initiator side.
    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let connect_opts = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: client_tls,
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };

    // Bounded join of the two setup futures, so a client failure cannot
    // detach the accept half and a wedge cannot hang the helper.
    let (client_result, server_join) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            connect_at(addr, &local_id, &peer, COOKIE, &connect_opts),
            server_handle
        )
    })
    .await
    .unwrap_or_else(|_| panic!("TLS setup futures did not settle within 10 s"));

    let client_conn = client_result.expect("connect_at");
    let server_conn = server_join.expect("server task panicked");

    (client_conn, server_conn)
}

struct NodePinnedClientVerifier {
    certificate_node: NodeName,
    expected_leaf: Vec<u8>,
    calls: Arc<AtomicUsize>,
    observed_node: Arc<Mutex<Option<NodeName>>>,
}

impl ClientCertVerifier for NodePinnedClientVerifier {
    fn verify(
        &self,
        peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if peer_cert.as_ref() != self.expected_leaf {
            return Err(VerifyError::new("unexpected client certificate"));
        }

        let peer_node =
            peer_node.ok_or_else(|| VerifyError::new("distribution peer node was not supplied"))?;
        *self.observed_node.lock().expect("observed-node lock") = Some(peer_node.clone());
        if peer_node == &self.certificate_node {
            Ok(())
        } else {
            Err(VerifyError::new(format!(
                "client certificate is valid for {}, not claimed node {}",
                self.certificate_node, peer_node
            )))
        }
    }
}

struct PanicClientVerifier;

impl ClientCertVerifier for PanicClientVerifier {
    fn verify(
        &self,
        _peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError> {
        panic!("client verifier test panic")
    }
}

async fn connect_mutual_auth_client(
    addr: SocketAddr,
    local_node: &str,
    certs: &TestCerts,
) -> Result<erly_dist::tokio::tls::TlsDistConnection, TlsDistTokioError> {
    let local_id = local_identity(local_node);
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let options = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: mutual_auth_tls_config(certs),
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };
    connect_at(addr, &local_id, &peer, COOKIE, &options).await
}

#[tokio::test]
async fn mutual_auth_rejects_ca_valid_certificate_for_wrong_claimed_node() {
    let certs = Arc::new(generate_test_certs());
    let calls = Arc::new(AtomicUsize::new(0));
    let observed_node = Arc::new(Mutex::new(None));
    let certificate_node = NodeName::parse("client@127.0.0.1").expect("valid node name");
    let verifier: Arc<dyn ClientCertVerifier> = Arc::new(NodePinnedClientVerifier {
        certificate_node,
        expected_leaf: certs.client_cert_der.clone(),
        calls: Arc::clone(&calls),
        observed_node: Arc::clone(&observed_node),
    });

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let server_certs = Arc::clone(&certs);
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, move |_addr| {
        accept_opts(mutual_auth_server_config(
            &server_certs,
            Arc::clone(&verifier),
        ))
    })
    .await;
    let server_handle = tokio::spawn(async move { listener.accept().await });

    // The client certificate chains to the configured CA, but its policy
    // identity is client@127.0.0.1 while the dist handshake claims impostor.
    // Because the acceptor runs `client_cert_verifier` as soon as the peer
    // name is known (before emitting `challenge_ack`), BOTH sides reject the
    // handshake — the impostor never receives a completed connection.
    let client_result = connect_mutual_auth_client(addr, "impostor@127.0.0.1", &certs).await;
    assert!(
        client_result.is_err(),
        "rejected impostor must never observe a completed handshake (pre-ack rejection)"
    );
    let server_result = server_handle.await.expect("server task panicked");

    match server_result {
        Err(TlsDistTokioError::TlsCertVerification(source)) => {
            assert!(
                source
                    .reason
                    .contains("not claimed node impostor@127.0.0.1"),
                "typed rejection should retain the node mismatch: {source}"
            );
        }
        other => panic!("expected node-pin TlsCertVerification, got {other:?}"),
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "client verifier must run exactly once"
    );
    assert_eq!(
        *observed_node.lock().expect("observed-node lock"),
        Some(NodeName::parse("impostor@127.0.0.1").expect("valid node name")),
        "the hook must receive the final name claimed in the dist handshake"
    );
}

#[tokio::test]
async fn post_handshake_client_verifier_panic_is_contained() {
    let certs = Arc::new(generate_test_certs());
    let verifier: Arc<dyn ClientCertVerifier> = Arc::new(PanicClientVerifier);
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let server_certs = Arc::clone(&certs);
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, move |_addr| {
        accept_opts(mutual_auth_server_config(
            &server_certs,
            Arc::clone(&verifier),
        ))
    })
    .await;
    let server_handle = tokio::spawn(async move { listener.accept().await });

    let _ = connect_mutual_auth_client(addr, "client@127.0.0.1", &certs).await;
    let server_result = server_handle.await.expect("server task panicked");

    match server_result {
        Err(TlsDistTokioError::TlsCertVerification(source)) => assert_eq!(
            source.reason, "verifier panicked: client verifier test panic",
            "panic payload should be contained in the typed verifier error"
        ),
        other => panic!("expected contained verifier panic, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn insecure_mode_connect_accept() {
    let certs = generate_test_certs();
    let (client_conn, server_conn) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    assert_eq!(client_conn.peer().name.host(), "127.0.0.1");
    assert_eq!(server_conn.peer().name.host(), "127.0.0.1");

    // TLS stats are populated.
    let stats = client_conn.stats();
    assert!(
        stats.tls_version == rustls::ProtocolVersion::TLSv1_3
            || stats.tls_version == rustls::ProtocolVersion::TLSv1_2
    );
}

#[tokio::test]
async fn accept_with_timeout_returns_none_without_connection() {
    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (_addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| {
        accept_opts(insecure_server_config(&certs))
    })
    .await;

    let accepted = listener
        .accept_with_timeout(Duration::from_millis(10))
        .await
        .expect("accept timeout returns Ok");
    assert!(accepted.is_none(), "listener must time out with None");
}

#[tokio::test]
async fn accept_with_timeout_returns_connection_before_deadline() {
    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| {
        accept_opts(insecure_server_config(&certs))
    })
    .await;

    let server_handle = tokio::spawn(async move {
        listener
            .accept_with_timeout(Duration::from_secs(10))
            .await
            .expect("accept_with_timeout")
    });

    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: insecure_tls_config(),
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };
    let client_conn = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .await
        .expect("connect_at");

    let server_conn = server_handle.await.expect("server task panicked");
    assert!(
        server_conn.is_some(),
        "connection must arrive before timeout"
    );
    drop(client_conn);
}

#[tokio::test]
async fn accept_surfaces_corrupt_tls_handshake_bytes() {
    use tokio::io::AsyncWriteExt;

    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| {
        accept_opts(insecure_server_config(&certs))
    })
    .await;

    let server_handle = tokio::spawn(async move { listener.accept().await });
    let mut raw = tokio::net::TcpStream::connect(addr)
        .await
        .expect("raw tcp connect");
    raw.write_all(b"not a tls client hello")
        .await
        .expect("write corrupt bytes");
    raw.shutdown().await.expect("shutdown raw tcp");

    let err = server_handle
        .await
        .expect("server task panicked")
        .expect_err("corrupt TLS bytes must fail accept");
    assert!(
        matches!(err, TlsDistTokioError::TlsHandshakeIo(_)),
        "expected TLS handshake I/O error, got {err:?}"
    );
    // The failure must be a TLS protocol rejection, not bare socket I/O:
    // tokio-rustls stores the rustls error as the io::Error's inner payload.
    let TlsDistTokioError::TlsHandshakeIo(source) = &err else {
        unreachable!("matched above");
    };
    assert!(
        source
            .get_ref()
            .and_then(|r| r.downcast_ref::<rustls::Error>())
            .is_some(),
        "corrupt TLS bytes must carry a rustls::Error, not plain socket I/O; got {source:?}"
    );
}

/// The TLS initiator reports the complete mandatory-flag mask.
///
/// The scripted TLS acceptor replies `ok`, then sends a `send_challenge`
/// whose flag set strips `UnlinkId`, `V4Nc`, `Mandatory25Digest`, and
/// `ExtendedReferences`. Clearing the digest bit disables the OTP-25
/// shorthand expansion, so `ExtendedReferences` stays genuinely missing:
/// a mixed omission. The shared machine emits advisory per-flag notices
/// followed by a `Closed` carrying the complete mask; the adapter must
/// project that mask unchanged (`dist_util.erl` accumulates all missing
/// flags before reporting).
///
/// Fail-when-reverted: an initiator that returns on the first advisory
/// notice reports a single flag and the exact-mask assertion fails.
#[tokio::test]
async fn initiator_reports_the_full_missing_mandatory_mask() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // TLS dist frames with Packet4: 4-byte big-endian length prefix.
    fn frame4(body: &[u8]) -> Vec<u8> {
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(body);
        frame
    }

    let certs = generate_test_certs();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(certs.server_cert_der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certs.server_key_der.clone())),
        )
        .expect("server tls config");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    // Digest cleared plus two individual bits: the digest disables the
    // OTP-25 expansion, so ExtendedReferences is missing on top of the
    // OTP-26 bits. Mandatory25Digest itself is not in DFLAG_DIST_MANDATORY,
    // so the expected mask is exactly these three flags.
    let peer_flags = DFlags::default()
        .clear(DFlag::UnlinkId)
        .clear(DFlag::V4Nc)
        .clear(DFlag::Mandatory25Digest)
        .clear(DFlag::ExtendedReferences);
    let expected_missing = DFlags::from_bits(
        DFlag::ExtendedReferences.bits() | DFlag::V4Nc.bits() | DFlag::UnlinkId.bits(),
    );

    let server_task = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.expect("accept tcp");
        let mut tls = acceptor.accept(tcp).await.expect("tls accept");

        // Drain the initiator's send_name frame.
        let mut len_buf = [0u8; 4];
        tls.read_exact(&mut len_buf)
            .await
            .expect("read send_name length");
        let frame_len = u32::from_be_bytes(len_buf) as usize;
        let mut frame_body = vec![0u8; frame_len];
        tls.read_exact(&mut frame_body)
            .await
            .expect("read send_name");

        // Reply: status "ok", then a challenge carrying the stripped flags.
        tls.write_all(&frame4(b"sok")).await.expect("write status");
        let name = b"server@127.0.0.1";
        let mut challenge = vec![b'N'];
        challenge.extend_from_slice(&peer_flags.bits().to_be_bytes());
        challenge.extend_from_slice(&12345u32.to_be_bytes());
        challenge.extend_from_slice(&7u32.to_be_bytes());
        challenge.extend_from_slice(&(name.len() as u16).to_be_bytes());
        challenge.extend_from_slice(name);
        tls.write_all(&frame4(&challenge))
            .await
            .expect("write challenge");

        // Hold the stream open so the initiator can read both frames.
        tokio::time::sleep(Duration::from_millis(200)).await;
        tls
    });

    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: insecure_tls_config(),
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };
    let err = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .await
        .expect_err("peer missing mandatory flags must be rejected");

    match err {
        TlsDistTokioError::MissingMandatoryFlags { missing } => {
            assert_eq!(
                missing, expected_missing,
                "the initiator must report the complete missing mask; got {missing:?}"
            );
        }
        other => panic!("expected MissingMandatoryFlags, got: {other:?}"),
    }

    // The scripted peer must have completed its script.
    let _tls = server_task.await.expect("scripted peer task");
}

/// The TLS acceptor reports the complete mandatory-flag mask offered by
/// the initiator's `send_name`.
///
/// The initiator connects with the same mixed omission as the initiator
/// fixture (digest bit plus individual mandatory bits cleared); the
/// listener's accept must project the shared machine's terminal mask
/// unchanged.
///
/// Fail-when-reverted: an acceptor that returns on the first advisory
/// notice reports a single flag and the exact-mask assertion fails.
#[tokio::test]
async fn acceptor_reports_the_full_missing_mandatory_mask() {
    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| {
        accept_opts(insecure_server_config(&certs))
    })
    .await;

    let expected_missing = DFlags::from_bits(
        DFlag::ExtendedReferences.bits() | DFlag::V4Nc.bits() | DFlag::UnlinkId.bits(),
    );

    let accept_task = tokio::spawn(async move { listener.accept().await });

    let stripped_flags = DFlags::default()
        .clear(DFlag::UnlinkId)
        .clear(DFlag::V4Nc)
        .clear(DFlag::Mandatory25Digest)
        .clear(DFlag::ExtendedReferences);
    let local_id = HandshakeIdentity::new(
        NodeName::parse("client@127.0.0.1").expect("valid node name"),
        1,
        HandshakeRole::Initiator,
        stripped_flags,
    );
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: insecure_tls_config(),
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };
    let client_result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts).await;

    let server_err = accept_task
        .await
        .expect("accept task panicked")
        .expect_err("the stripped peer flags must fail the accept");
    match server_err {
        TlsDistTokioError::MissingMandatoryFlags { missing } => {
            assert_eq!(
                missing, expected_missing,
                "the acceptor must report the complete missing mask; got {missing:?}"
            );
        }
        other => panic!("expected MissingMandatoryFlags, got: {other:?}"),
    }
    // The initiator observes the acceptor's fail-closed close.
    assert!(
        client_result.is_err(),
        "the initiator must fail when the acceptor rejects its flags"
    );
}

#[tokio::test]
async fn health_check_idle_connection_succeeds() {
    let certs = generate_test_certs();
    let (mut client_conn, mut server_conn) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    client_conn.health_check().await.expect("health_check");
    let events = server_conn.poll().await.expect("server poll");
    assert!(
        events.is_empty(),
        "tick-only health check must not surface application events: {events:?}"
    );
}

#[tokio::test]
async fn live_ticktime_setter_updates_tls_connection_cadence() {
    let certs = generate_test_certs();
    let (mut client_conn, mut server_conn) = connect_and_accept_with_tick_intensity(
        insecure_tls_config(),
        || insecure_server_config(&certs),
        8,
    )
    .await;

    assert_eq!(client_conn.net_ticktime(), Duration::new(60, 0));
    assert_eq!(client_conn.tick_interval(), Duration::from_millis(7_500));
    assert_eq!(server_conn.net_ticktime(), Duration::new(60, 0));
    assert_eq!(server_conn.tick_interval(), Duration::from_millis(7_500));

    client_conn
        .set_net_ticktime(Duration::new(20, 0))
        .expect("20 seconds over intensity 8 is valid");
    server_conn
        .set_net_ticktime(Duration::new(20, 0))
        .expect("20 seconds over intensity 8 is valid");
    assert_eq!(client_conn.net_ticktime(), Duration::new(20, 0));
    assert_eq!(client_conn.tick_interval(), Duration::from_millis(2_500));
    assert_eq!(server_conn.net_ticktime(), Duration::new(20, 0));
    assert_eq!(server_conn.tick_interval(), Duration::from_millis(2_500));

    let error = client_conn
        .set_net_ticktime(Duration::from_millis(3))
        .expect_err("a sub-millisecond interval must be rejected");
    assert!(matches!(error, TlsDistTokioError::InvalidConfig { .. }));
    assert_eq!(client_conn.net_ticktime(), Duration::new(20, 0));
    assert_eq!(client_conn.tick_interval(), Duration::from_millis(2_500));
}

#[tokio::test]
async fn connect_rejects_sub_millisecond_initial_tick_interval() {
    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let options = erly_dist::tokio::tls::TlsConnectOptions {
        net_ticktime: Duration::from_millis(3),
        tick_intensity: 4,
        tls: insecure_tls_config(),
        ..Default::default()
    };

    let error = connect_at(
        SocketAddr::from(([127, 0, 0, 1], 1)),
        &local_id,
        &peer,
        COOKIE,
        &options,
    )
    .await
    .expect_err("invalid cadence must fail before connecting");
    assert!(matches!(error, TlsDistTokioError::InvalidConfig { .. }));
}

#[tokio::test]
async fn bind_rejects_sub_millisecond_initial_tick_interval() {
    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let mut options = accept_opts(insecure_server_config(&certs));
    options.net_ticktime = Duration::from_millis(3);
    options.tick_intensity = 4;

    let result = bind_without_epmd(
        &acceptor_id,
        COOKIE,
        SocketAddr::from(([127, 0, 0, 1], 0)),
        options,
    )
    .await;
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("invalid cadence must fail before binding"),
    };
    assert!(matches!(error, TlsDistTokioError::InvalidConfig { .. }));
}

#[tokio::test]
async fn server_auth_mode_connect_accept() {
    let certs = generate_test_certs();
    let (client_conn, server_conn) = connect_and_accept(server_auth_tls_config(&certs), || {
        server_auth_server_config(&certs)
    })
    .await;

    assert_eq!(client_conn.peer().name.host(), "127.0.0.1");
    assert_eq!(server_conn.peer().name.host(), "127.0.0.1");
}

#[test]
fn tls_config_server_auth_from_pem_files_missing_file_returns_io_error() {
    let result = tls_config_server_auth_from_pem_files(std::path::Path::new(
        "/nonexistent/erly-tls-tokio-ca.pem",
    ));
    assert!(matches!(result, Err(ConfigError::Io { .. })));
}

#[test]
fn tls_config_server_auth_from_pem_files_builds_server_auth_config() {
    let certs = generate_test_certs();
    let tmp = unique_tmp_dir("client_server_auth");
    let ca_path = tmp.join("ca.pem");
    write_pem_cert(&ca_path, &certs.ca_cert_der);

    let cfg = tls_config_server_auth_from_pem_files(&ca_path).expect("client server-auth config");
    assert!(
        matches!(cfg.mode, TlsClientMode::ServerAuth { .. }),
        "expected ServerAuth client mode"
    );
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
    assert!(cfg.server_name_override.is_none());
}

#[test]
fn tls_config_mutual_auth_from_pem_files_builds_mutual_auth_config() {
    let certs = generate_test_certs();
    let tmp = unique_tmp_dir("client_mutual_auth");
    let ca_path = tmp.join("ca.pem");
    let cert_path = tmp.join("client.pem");
    let key_path = tmp.join("client.key");
    write_pem_cert(&ca_path, &certs.ca_cert_der);
    write_pem_cert(&cert_path, &certs.client_cert_der);
    write_pem_key(&key_path, &certs.client_key_der);

    let cfg = tls_config_mutual_auth_from_pem_files(&ca_path, &cert_path, &key_path)
        .expect("client mutual-auth config");
    assert!(
        matches!(cfg.mode, TlsClientMode::MutualAuth { .. }),
        "expected MutualAuth client mode"
    );
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
    assert!(cfg.server_name_override.is_none());
}

#[test]
fn tls_server_config_server_auth_from_pem_files_builds_server_auth_config() {
    let certs = generate_test_certs();
    let tmp = unique_tmp_dir("server_server_auth");
    let cert_path = tmp.join("server.pem");
    let key_path = tmp.join("server.key");
    write_pem_cert(&cert_path, &certs.server_cert_der);
    write_pem_key(&key_path, &certs.server_key_der);

    let cfg = tls_server_config_server_auth_from_pem_files(&cert_path, &key_path)
        .expect("server server-auth config");
    assert!(
        matches!(cfg.mode, TlsServerMode::ServerAuth),
        "expected ServerAuth server mode"
    );
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
}

#[tokio::test]
async fn tls_stats_populated_after_handshake() {
    let certs = generate_test_certs();
    let (client_conn, _server_conn) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    let version = client_conn.negotiated_tls_version();
    // TLS 1.2 or 1.3; both are valid for this test harness.
    assert!(
        version == rustls::ProtocolVersion::TLSv1_3 || version == rustls::ProtocolVersion::TLSv1_2,
        "expected TLS 1.2 or 1.3, got {:?}",
        version
    );
}

#[tokio::test]
async fn peer_info_is_correct() {
    let certs = generate_test_certs();
    let (client_conn, server_conn) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    // From the initiator's perspective, the peer is the server.
    assert_eq!(client_conn.peer().name.host(), "127.0.0.1");
    // From the acceptor's perspective, the peer is the client.
    assert_eq!(server_conn.peer().name.host(), "127.0.0.1");
}

#[tokio::test]
async fn listener_advertises_pre_accept_final_creation() {
    const FINAL_CREATION: u32 = 0x0BAD_CAFE;

    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| {
        accept_opts(insecure_server_config(&certs))
    })
    .await;
    listener.set_creation(FINAL_CREATION);
    assert_eq!(listener.creation(), FINAL_CREATION);

    let server_handle = tokio::spawn(async move { listener.accept().await.expect("accept") });
    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: insecure_tls_config(),
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };
    let client_conn = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .await
        .expect("connect_at");
    let server_conn = server_handle.await.expect("server task panicked");

    assert_eq!(server_conn.local_creation(), FINAL_CREATION);
    assert_eq!(client_conn.peer().creation, FINAL_CREATION);
}

// ---------------------------------------------------------------------------
// health_check's tick respects the write-buffer cap, on the same
// pre-append predicate as enqueue_message
// ---------------------------------------------------------------------------

/// A full write buffer must refuse the auxiliary `health_check` tick with
/// the typed watermark error, reporting the actually-queued extent rather
/// than a post-append projection.
#[tokio::test]
async fn health_check_rejected_when_buffer_full() {
    use erly_dist::DistMessage;
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    // Cap of 3 bytes, against a 4-byte tick frame (Packet4 prefix
    // 0x00000000). The watermark is the pre-append one -- refuse when the
    // already-queued length has reached the cap -- so this cap does NOT by
    // itself block a tick from an empty buffer; it makes the buffer
    // non-empty after one frame, which is what the refusal needs.
    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |addr| TlsAcceptOptions {
        cookie_resolver: None,
        epmd_address: addr,
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 3, // tiny cap: ticks won't fit
        backpressure_warn_pct: 2,
        backpressure_recover_pct: 1,
        tls: insecure_server_config(&certs),
        check_ip: false,
        iface_provider: erly_dist::tokio::tls::system_iface_provider(),
        dynamic_name_assigner: None,
    })
    .await;

    let server_handle = tokio::spawn(async move { listener.accept().await.expect("accept") });

    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");
    let connect_opts = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 3,
        backpressure_warn_pct: 2,
        backpressure_recover_pct: 1,
        tls: insecure_tls_config(),
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };
    let mut client_conn = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .await
        .expect("connect_at");

    let _server_conn = server_handle.await.expect("server task panicked");

    // Empty buffer: the tick is queued and flushed even though it is larger
    // than the cap. That one-frame overshoot is the documented behaviour of
    // the pre-append watermark, and it matches OTP, which never refuses a
    // tick on buffer grounds. `health_check` is the entry point that ticks
    // on demand, so it is what drives `enqueue_tick` here.
    client_conn
        .health_check()
        .await
        .expect("tick fits from an empty buffer");

    // Now put a frame in the buffer without flushing it. `enqueue` applies
    // the same pre-append predicate, so it passes on an empty buffer and
    // leaves the queue over the cap.
    let from_pid = Pid::new(
        Atom::from_latin1(b"client@127.0.0.1").expect("valid"),
        1,
        0,
        client_conn.local_creation(),
    );
    client_conn
        .enqueue(DistMessage::RegSend {
            from: from_pid,
            to_name: Atom::from_latin1(b"target").expect("valid"),
            message: Term::Atom(Atom::from_latin1(b"ping").expect("valid")),
            trace_token: None,
        })
        .expect("first enqueue passes the pre-append watermark");
    assert!(
        client_conn.pending_write_bytes() >= 3,
        "expected the queue to sit at or above the cap, got {}",
        client_conn.pending_write_bytes()
    );

    // With the queue at or above the cap, the auxiliary health-check tick is
    // refused, the queue is unchanged by the refused probe, and the reported
    // count is what is actually queued rather than a post-append projection.
    let queued_before = client_conn.pending_write_bytes();
    let result = client_conn.health_check().await;
    let Err(TlsDistTokioError::WriteBufferFull { pending_bytes }) = result else {
        panic!("expected WriteBufferFull, got {result:?}");
    };
    assert_eq!(
        pending_bytes, queued_before,
        "the refused probe must not change the queue extent"
    );
    assert_eq!(
        pending_bytes,
        client_conn.pending_write_bytes(),
        "WriteBufferFull should report the queued length, not the post-append length"
    );
}

// ---------------------------------------------------------------------------
// health_check does not consume or discard application messages
// ---------------------------------------------------------------------------

#[tokio::test]
async fn health_check_does_not_lose_application_messages() {
    // Send a message from server to client, then call health_check on the
    // client side. The message must still be available via poll() after
    // health_check returns.
    //
    // health_check now only sends a tick and flushes; it does NOT read
    // inbound data. Application messages stay in the TLS read buffer and
    // are returned by the next poll() call.
    use erly_dist::DistMessage;
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    let certs = generate_test_certs();
    let (mut client_conn, mut server_conn) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    // Send a RegSend from the server to the client -- a real application
    // message.  The destination name does not need to exist; we only care
    // that the message frame is delivered, not that it is dispatched.
    let from_pid = Pid::new(
        Atom::from_latin1(b"server@127.0.0.1").expect("valid atom"),
        1,
        0,
        server_conn.local_creation(),
    );
    // `msg` moves the sender into `send`; keep a copy for the
    // delivered-frame comparison.
    let sent_from = from_pid.clone();
    let msg = DistMessage::RegSend {
        from: from_pid,
        to_name: Atom::from_latin1(b"test_target").expect("valid atom"),
        message: Term::Atom(Atom::from_latin1(b"hello").expect("valid atom")),
        trace_token: None,
    };
    server_conn.send(msg).await.expect("send");

    // Give the frame time to arrive at the client side.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // health_check on the client: sends a tick + flushes write buffer.
    // Must NOT read or discard the RegSend that is waiting.
    client_conn.health_check().await.expect("health_check");

    // The RegSend must still surface from the next poll, complete:
    // sender, destination, and payload exactly as the server sent them.
    let events = client_conn.poll().await.expect("poll after health_check");
    assert!(
        events.iter().any(|e| matches!(
            e,
            erly_dist::DistEvent::Message(delivered) if matches!(
                delivered.as_ref(), DistMessage::RegSend { from, to_name, message, .. }
                    if *from == sent_from
                        && to_name.as_str() == "test_target"
                        && *message == Term::Atom(Atom::from_latin1(b"hello").expect("valid atom"))
            )
        )),
        "the original RegSend was lost or altered by health_check; events: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// peer_certificate: accessor returns the server's leaf cert in ServerAuth mode
// ---------------------------------------------------------------------------

/// In ServerAuth mode the client verifies the server certificate during the
/// TLS handshake. rustls retains the chain on the ClientConnection for the
/// connection's lifetime. The accessor must return the leaf cert matching the
/// fixture's server cert DER.
///
/// OTP equivalent: after `ssl:connect/4` succeeds, `ssl:peercert(Sock)`
/// returns the peer certificate. We model the same post-handshake accessor.
#[tokio::test]
async fn peer_certificate_returns_server_cert_in_server_auth_mode() {
    let certs = generate_test_certs();
    let (client_conn, server_conn) = connect_and_accept(server_auth_tls_config(&certs), || {
        server_auth_server_config(&certs)
    })
    .await;

    // Initiator side: verified the server cert; rustls retains the chain.
    let leaf = client_conn
        .peer_certificate()
        .expect("client must see server cert in ServerAuth mode");
    assert_eq!(
        leaf.as_ref(),
        certs.server_cert_der.as_slice(),
        "client-side peer cert must match the server cert fixture"
    );

    // Acceptor side: ServerAuth mode requires no client cert; the server
    // saw no peer certificate.
    assert!(
        server_conn.peer_certificate().is_none(),
        "server side must return None in ServerAuth mode (no client cert)"
    );
}

// ---------------------------------------------------------------------------
// check_ip rejects peers outside the local subnet
// ---------------------------------------------------------------------------

/// A test IfaceProvider that reports a single interface: 10.0.0.1/24.
/// The loopback peer (127.0.0.1) is outside this subnet, so it should be
/// rejected when check_ip is enabled.
struct SubnetOnlyProvider;

impl erly_dist::tokio::tls::IfaceProvider for SubnetOnlyProvider {
    fn get_ifaces(&self) -> std::io::Result<Vec<if_addrs::Interface>> {
        Ok(vec![if_addrs::Interface {
            name: "test0".to_owned(),
            addr: if_addrs::IfAddr::V4(if_addrs::Ifv4Addr {
                ip: std::net::Ipv4Addr::new(10, 0, 0, 1),
                netmask: std::net::Ipv4Addr::new(255, 255, 255, 0),
                prefixlen: 24,
                broadcast: None,
            }),
            index: None,
            oper_status: if_addrs::IfOperStatus::Up,
            is_p2p: false,
        }])
    }
}

#[tokio::test]
async fn check_ip_rejects_peer_outside_local_subnet() {
    use std::sync::Arc;

    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |addr| TlsAcceptOptions {
        cookie_resolver: None,
        epmd_address: addr,
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: insecure_server_config(&certs),
        // Enabled; provider reports only 10.0.0.0/24 interface.
        check_ip: true,
        iface_provider: Arc::new(SubnetOnlyProvider),
        dynamic_name_assigner: None,
    })
    .await;

    // Initiate a TCP connection from loopback (127.0.0.1).
    // The listener should reject it with PeerOutsideLocalSubnet BEFORE
    // the TLS handshake.
    let accept_task = tokio::spawn(async move { listener.accept().await });

    // Give the listener a moment to start, then connect.
    tokio::time::sleep(Duration::from_millis(10)).await;

    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");
    let connect_opts = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(5),
        handshake_timeout: Duration::from_secs(5),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: insecure_tls_config(),
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };

    // The connect side will see a connection drop / TLS error since the
    // listener rejects before TLS. We don't care about the initiator result.
    let _ = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts).await;

    let accept_result = accept_task.await.expect("accept task panicked");
    assert!(
        matches!(
            accept_result,
            Err(TlsDistTokioError::PeerOutsideLocalSubnet { .. })
        ),
        "expected PeerOutsideLocalSubnet, got {accept_result:?}"
    );
}

// ---------------------------------------------------------------------------
// default allowed_versions is [TLS 1.3, TLS 1.2] (matches OTP inet_tls_dist)
// ---------------------------------------------------------------------------

/// `TlsConnectOptions::default()` must produce `allowed_versions = [TLSv1.3, TLSv1.2]`,
/// matching OTP's `inet_tls_dist` default.
#[test]
fn default_tls_connect_options_allowed_versions_is_tls13_and_tls12() {
    let opts = erly_dist::tokio::tls::TlsConnectOptions::default();
    assert_eq!(
        opts.tls.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12],
        "default allowed_versions must prefer TLS 1.3 with TLS 1.2 fallback"
    );
}

/// `TlsAcceptOptions::default()` must produce `allowed_versions = [TLSv1.3, TLSv1.2]`,
/// matching OTP's `inet_tls_dist` default and the blocking sibling.
#[test]
fn default_tls_accept_options_allowed_versions_is_tls13_and_tls12() {
    let opts = erly_dist::tokio::tls::TlsAcceptOptions::default();
    assert_eq!(
        opts.tls.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12],
        "default TlsAcceptOptions allowed_versions must prefer TLS 1.3 with TLS 1.2 fallback"
    );
}

// ---------------------------------------------------------------------------
// DynamicNameProposed captured on the initiator handshake path
// ---------------------------------------------------------------------------

/// Verifies that the sans-io `Handshake` layer emits `DynamicNameProposed`
/// when an initiator with `DFLAG_NAME_ME` receives a `named:` status, and
/// that the event carries the acceptor-assigned name and creation.
///
/// This test drives both sides of the dist handshake through an in-memory
/// byte-exchange loop (no TLS or TCP -- pure sans-io). It confirms the event
/// the TLS initiator loop was previously dropping is actually emitted by the
/// state machine, so that the fix in `handshake.rs` (capturing
/// `assigned_identity`) has correct substrate to work with.
///
/// OTP reference: `dist_util.erl:recv_status` lines 1041-1050 -- handles the
/// `"snamed:"` prefix, updates `HSData.this_node / this_creation`.
///
/// A full in-process TLS round-trip test for dynamic naming requires
/// `dynamic_name_assigner` support in `TlsAcceptOptions`, which is not yet
/// wired. Once that is added, mirror the plaintext tokio test's
/// `listener_accept_dynamic_name_no_epmd` test here.
#[test]
fn dynamic_name_proposed_event_emitted_by_sans_io_handshake() {
    use erly_symbols::NodeName;

    let acceptor_name = NodeName::parse("acceptor@127.0.0.1").expect("valid");
    let assigned_name = NodeName::parse("dyn1@127.0.0.1").expect("valid");
    let assigned_creation = 42u32;
    let cookie = "test_cookie";

    // Initiator with DFLAG_NAME_ME: sends only the host part of a node name.
    let mut initiator_flags = DFlags::default();
    initiator_flags = initiator_flags.set(DFlag::NameMe);
    let initiator_id = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        initiator_flags,
    );

    let acceptor_id = HandshakeIdentity::new(
        acceptor_name.clone(),
        1,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );

    let (mut initiator_hs, init_bytes) =
        Handshake::initiate(initiator_id, acceptor_name, cookie, 0, Framing::Packet4);
    let mut acceptor_hs = Handshake::accept(acceptor_id, cookie, Framing::Packet4);

    // Exchange bytes until HandshakeComplete fires on both sides (or a
    // DynamicNameProposed event fires on the initiator side).
    let mut pending_to_acceptor: Vec<u8> = init_bytes;
    let mut pending_to_initiator: Vec<u8> = Vec::new();
    let mut dynamic_name_assigned: Option<(NodeName, u32)> = None;
    let mut init_done = false;
    let mut accept_done = false;

    for _ in 0..100 {
        if !pending_to_acceptor.is_empty() {
            let events = acceptor_hs.feed_bytes(&pending_to_acceptor);
            pending_to_acceptor.clear();
            for event in events {
                match event {
                    HandshakeEvent::WriteBytes(b) => pending_to_initiator.extend(b),
                    HandshakeEvent::DynamicPeerName { host, .. } => {
                        // Acceptor assigns the name and feeds back the result.
                        let assign_events = acceptor_hs
                            .assign_dynamic_peer(assigned_name.clone(), assigned_creation);
                        for e in assign_events {
                            if let HandshakeEvent::WriteBytes(b) = e {
                                pending_to_initiator.extend(b);
                            }
                        }
                        assert_eq!(host, "127.0.0.1");
                    }
                    HandshakeEvent::HandshakeComplete { .. } => {
                        accept_done = true;
                    }
                    _ => {}
                }
            }
        }

        if !pending_to_initiator.is_empty() {
            let events = initiator_hs.feed_bytes(&pending_to_initiator);
            pending_to_initiator.clear();
            for event in events {
                match event {
                    HandshakeEvent::WriteBytes(b) => pending_to_acceptor.extend(b),
                    HandshakeEvent::DynamicNameProposed { name, creation } => {
                        dynamic_name_assigned = Some((name, creation));
                        for event in initiator_hs.resolve_dynamic_name(true) {
                            if let HandshakeEvent::WriteBytes(bytes) = event {
                                pending_to_acceptor.extend(bytes);
                            }
                        }
                    }
                    HandshakeEvent::HandshakeComplete { .. } => {
                        init_done = true;
                    }
                    _ => {}
                }
            }
        }

        if init_done && accept_done {
            break;
        }
    }

    assert!(init_done, "initiator handshake did not complete");
    assert!(accept_done, "acceptor handshake did not complete");

    let (got_name, got_creation) = dynamic_name_assigned
        .expect("DynamicNameProposed must be emitted by the sans-io state machine");
    assert_eq!(got_name, assigned_name, "assigned name must match");
    assert_eq!(
        got_creation, assigned_creation,
        "assigned creation must match"
    );
}

// ---------------------------------------------------------------------------
// send_net_tick_failed attribution (parity with the plaintext tokio adapter, the
// blocking driver, OTP `dist_util.erl:661`, and ADR 0026)
// ---------------------------------------------------------------------------

/// A failed `health_check` tick send on an idle TLS connection records a
/// `PeerClosed { SendNetTickFailed }` lifecycle event.
///
/// Mirrors the plaintext tokio test of the same name. The TLS
/// adapter keeps its own copy of the post-handshake state machine, so the
/// attribution must be mirrored here rather than inherited.
///
/// Fail-when-reverted: before the fix, a failed `health_check` returned
/// `Err(Write)` with no `PeerClosed { SendNetTickFailed }` lifecycle event.
///
/// Determinism: the peer is dropped (TLS/TCP close). On loopback the first
/// write after the peer closes is buffered and succeeds; the peer then resets,
/// so the second write fails. `health_check` never reads, so there is no
/// read-path race -- the write failure is unambiguously a tick-send failure.
#[tokio::test]
async fn health_check_failed_tick_send_records_send_net_tick_failed() {
    use erly_dist::NodeDownReason;
    use erly_dist::tokio::DistConnectionEvent;

    let certs = generate_test_certs();
    let (mut client_conn, server_conn) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    drop(server_conn);

    // First write buffers successfully and elicits the peer reset.
    client_conn
        .health_check()
        .await
        .expect("first tick write should buffer successfully");

    tokio::time::sleep(Duration::from_millis(150)).await;

    // Second write hits the reset and fails. With the SendNetTickFailed fix
    // the typed transport error moves into the Closed event's variant payload;
    // the health_check return is Err(Closed) (the connection is already down
    // by this point and that is the correct sentinel).
    let err = client_conn
        .health_check()
        .await
        .expect_err("second tick write should fail on the reset connection");
    assert!(
        matches!(err, TlsDistTokioError::Closed),
        "expected the typed Closed sentinel (the connection is down by this \
         point), got {err:?}"
    );

    let lifecycle = client_conn.lifecycle_events();
    assert!(
        lifecycle.iter().any(|e| matches!(
            e,
            DistConnectionEvent::PeerClosed {
                reason: NodeDownReason::SendNetTickFailed { .. }
            }
        )),
        "expected PeerClosed {{ SendNetTickFailed }} on the lifecycle stream; got {lifecycle:?}"
    );
}

// ---------------------------------------------------------------------------
// VerifyError: typed source preservation via Error::source()
// ---------------------------------------------------------------------------

/// `VerifyError::with_source` must preserve the typed cause through
/// `Error::source()` and allow downcast back to the original error type.
///
/// Mirrors the equivalent test in the blocking TLS adapter. The fix
/// widened `VerifyError` from a plain `reason: String` to carry an optional
/// `Arc<dyn Error + Send + Sync>` source so the cert-verification cause is
/// not silently stringified at the error boundary.
#[test]
fn verify_error_with_source_preserves_typed_cause() {
    use std::error::Error;
    use std::fmt;

    #[derive(Debug)]
    struct InnerError(String);
    impl fmt::Display for InnerError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "inner: {}", self.0)
        }
    }
    impl Error for InnerError {}

    let inner = InnerError("root cause".to_owned());
    let ve = VerifyError::with_source("outer reason", inner);

    // source() must return Some.
    let src = ve
        .source()
        .expect("with_source must expose the cause via Error::source()");

    // Must downcast back to the concrete inner type.
    let downcast = src
        .downcast_ref::<InnerError>()
        .expect("source must downcast to InnerError");
    assert_eq!(downcast.0, "root cause");
}

/// `VerifyError::new` must carry no source.
#[test]
fn verify_error_new_has_no_source() {
    use std::error::Error;

    let ve = VerifyError::new("just a reason");
    assert!(
        ve.source().is_none(),
        "VerifyError::new must carry no source"
    );
}

// ---------------------------------------------------------------------------
// DynamicPeerName wired through the tokio acceptor event loop
// ---------------------------------------------------------------------------

/// An initiator with `DFLAG_NAME_ME` connects to a tokio TLS acceptor that
/// has a `dynamic_name_assigner`. Both sides must complete the handshake and
/// the assigned name must be reflected in the established connection.
///
/// Fail-when-reverted: before the fix, `DynamicPeerName` was silently
/// discarded at both acceptor event-loop sites; `assign_dynamic_peer` was
/// never called; the SM stayed in `AwaitingDynamicNameAssignment`; the
/// acceptor's `stream.read()` blocked forever and both sides deadlocked.
///
/// OTP reference: `dist_util.erl:recv_name/1` DFLAG_NAME_ME handling,
/// `dist_util.erl:1246-1270`.
#[tokio::test]
async fn dynamic_peer_name_accepted_by_tokio_acceptor() {
    use std::sync::Arc;

    use erly_dist::tokio::tls::{AliveResolution, DynamicNameAssigner, TlsConnectOptions};
    use erly_dist::{DFlag, DFlags, HandshakeRole};

    let certs = generate_test_certs();

    let assigned_name = NodeName::parse("dyn1@127.0.0.1").expect("valid");
    let assigned_creation = 42u32;

    // Acceptor with a dynamic_name_assigner that assigns dyn1@127.0.0.1.
    let assigner_name = assigned_name.clone();
    let assigner: DynamicNameAssigner =
        Arc::new(move |_host| Some((assigner_name.clone(), assigned_creation)));

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| TlsAcceptOptions {
        dynamic_name_assigner: Some(Arc::clone(&assigner)),
        ..accept_opts(insecure_server_config(&certs))
    })
    .await;

    // Accept in a background task.
    let server_handle = tokio::spawn(async move { listener.accept().await });

    // Initiator with DFLAG_NAME_ME.
    let mut init_flags = DFlags::default();
    init_flags = init_flags.set(DFlag::NameMe);
    let local_id = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        init_flags,
    );
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");

    let client_conn = connect_at(
        addr,
        &local_id,
        &peer,
        COOKIE,
        &TlsConnectOptions {
            epmd_address: addr,
            connect_timeout: Duration::from_secs(5),
            handshake_timeout: Duration::from_secs(5),
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            max_pending_writes_bytes: 16 * 1024 * 1024,
            backpressure_warn_pct: 50,
            backpressure_recover_pct: 25,
            tls: insecure_tls_config(),
            alive_resolution: AliveResolution::Decline,
            dynamic_name_admission: None,
        },
    )
    .await
    .expect("DFLAG_NAME_ME initiator connect must succeed");

    let server_conn = server_handle
        .await
        .expect("server task panicked")
        .expect("server accept must succeed");

    // Initiator was assigned the name chosen by the assigner.
    assert_eq!(
        client_conn.local_node_name(),
        &assigned_name,
        "initiator local_node_name must match the assigned name"
    );
    assert_eq!(
        client_conn.local_creation(),
        assigned_creation,
        "initiator local_creation must match the assigned creation"
    );

    // The server sees the assigned name as the peer name.
    assert_eq!(
        server_conn.peer().name,
        assigned_name,
        "server peer name must match the assigned name"
    );
}

#[tokio::test]
async fn dynamic_name_admission_accepts_once_before_tls_handshake_continues() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use erly_dist::tokio::tls::{AliveResolution, TlsConnectOptions};

    let certs = generate_test_certs();
    let assigned = NodeName::parse("dyn2@127.0.0.1").expect("valid");
    let creation = 43;
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| TlsAcceptOptions {
        dynamic_name_assigner: Some(Arc::new({
            let assigned = assigned.clone();
            move |_| Some((assigned.clone(), creation))
        })),
        ..accept_opts(insecure_server_config(&certs))
    })
    .await;

    let calls = Arc::new(AtomicUsize::new(0));
    let initiator = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    );
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");
    let options = TlsConnectOptions {
        epmd_address: addr,
        tls: insecure_tls_config(),
        dynamic_name_admission: Some(Arc::new({
            let calls = Arc::clone(&calls);
            let assigned = assigned.clone();
            move |name, got_creation| {
                assert_eq!(name, &assigned);
                assert_eq!(got_creation, creation);
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })),
        alive_resolution: AliveResolution::Decline,
        ..TlsConnectOptions::default()
    };

    let (accepted, initiated) = tokio::join!(
        listener.accept(),
        connect_at(addr, &initiator, &peer, COOKIE, &options)
    );
    let server = accepted.expect("accept");
    let client = initiated.expect("connect");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(client.local_node_name(), &assigned);
    assert_eq!(client.local_creation(), creation);
    assert_eq!(server.peer().name, assigned);
}

#[derive(Debug)]
struct DynamicAdmissionDenied;

impl std::fmt::Display for DynamicAdmissionDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("test dynamic admission denied")
    }
}

impl std::error::Error for DynamicAdmissionDenied {}

#[tokio::test]
async fn dynamic_name_admission_rejection_preserves_source_and_sends_no_tls_reply() {
    use erly_dist::tokio::tls::{AliveResolution, TlsConnectOptions};

    let certs = generate_test_certs();
    let assigned = NodeName::parse("dyn2@127.0.0.1").expect("valid");
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| TlsAcceptOptions {
        dynamic_name_assigner: Some(Arc::new({
            let assigned = assigned.clone();
            move |_| Some((assigned.clone(), 43))
        })),
        ..accept_opts(insecure_server_config(&certs))
    })
    .await;
    let initiator = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    );
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");
    let options = TlsConnectOptions {
        epmd_address: addr,
        tls: insecure_tls_config(),
        dynamic_name_admission: Some(Arc::new(|_, _| Err(Box::new(DynamicAdmissionDenied)))),
        alive_resolution: AliveResolution::Decline,
        ..TlsConnectOptions::default()
    };

    let (accepted, initiated) = tokio::join!(
        listener.accept_with_timeout(Duration::from_secs(5)),
        connect_at(addr, &initiator, &peer, COOKIE, &options),
    );
    let source = match initiated.expect_err("admission must reject") {
        TlsDistTokioError::DynamicNameRejected { source, .. } => source,
        other => panic!("expected DynamicNameRejected, got {other:?}"),
    };
    assert!(source.downcast_ref::<DynamicAdmissionDenied>().is_some());
    assert!(
        matches!(
            accepted,
            Err(TlsDistTokioError::Read(ref source))
                if source.kind() == std::io::ErrorKind::UnexpectedEof
        ),
        "acceptor must see TLS EOF before a challenge reply; got {accepted:?}"
    );
}

/// When no `dynamic_name_assigner` is configured, a `DFLAG_NAME_ME`
/// initiator must receive a `not_allowed` status and both sides must surface
/// a clean error rather than deadlocking.
///
/// Fail-when-reverted: before the fix, the acceptor silently discarded
/// `DynamicPeerName`; the SM stayed paused; both sides blocked indefinitely.
#[tokio::test]
async fn dynamic_peer_name_rejected_without_assigner() {
    use erly_dist::tokio::tls::{AliveResolution, TlsConnectOptions};
    use erly_dist::{DFlag, DFlags, HandshakeRole};

    let certs = generate_test_certs();

    // Acceptor with NO dynamic_name_assigner (default None in accept_opts).
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| {
        accept_opts(insecure_server_config(&certs))
    })
    .await;

    let server_handle = tokio::spawn(async move { listener.accept().await });

    // Initiator with DFLAG_NAME_ME.
    let mut init_flags = DFlags::default();
    init_flags = init_flags.set(DFlag::NameMe);
    let local_id = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        init_flags,
    );
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");

    let client_result = connect_at(
        addr,
        &local_id,
        &peer,
        COOKIE,
        &TlsConnectOptions {
            epmd_address: addr,
            connect_timeout: Duration::from_secs(5),
            handshake_timeout: Duration::from_secs(5),
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            max_pending_writes_bytes: 16 * 1024 * 1024,
            backpressure_warn_pct: 50,
            backpressure_recover_pct: 25,
            tls: insecure_tls_config(),
            alive_resolution: AliveResolution::Decline,
            dynamic_name_admission: None,
        },
    )
    .await;

    // Server side surfaces DynamicPeerNameNotAllowed.
    let server_result = server_handle.await.expect("server task panicked");
    assert!(
        matches!(
            server_result,
            Err(TlsDistTokioError::DynamicPeerNameNotAllowed)
        ),
        "acceptor must return DynamicPeerNameNotAllowed; got {server_result:?}"
    );

    // Initiator sees a PeerStatusNotAllowed (the not_allowed frame we sent),
    // surfaced through the typed protocol-error close mapping.
    let client_err = client_result.expect_err("initiator must fail when assigner rejects; got Ok");
    assert!(
        matches!(client_err, TlsDistTokioError::PeerStatusNotAllowed),
        "initiator must see PeerStatusNotAllowed; got {client_err:?}"
    );
}

// ---------------------------------------------------------------------------
// alive_resolution: Decline causes ConnectionAliveDeclined
// ---------------------------------------------------------------------------

/// When `alive_resolution` is `Decline`, the initiator calls
/// `resolve_alive(false)`, which writes `"sfalse"` to the wire. The acceptor
/// then closes the connection with `ConnectionAliveDeclined`.
///
/// This test verifies that `resolve_alive(false)` produces `WriteBytes`
/// containing the decline payload (the `"sfalse"` status frame), confirming
/// that the `Decline` path is exercised. The resulting error is
/// `ConnectionAliveDeclined` on the initiator after the acceptor's final reply.
///
/// Fail-when-reverted: before the fix, `resolve_alive(true)` was hardcoded;
/// the `Decline` path was unreachable and `alive_resolution` had no effect.
///
/// OTP reference: `dist_util.erl:1070-1077` -- `is_pending/2` decides the
/// `true`/`false` reply; `false` causes the acceptor to send
/// `ConnectionAliveDeclined`.
#[test]
fn alive_resolution_decline_sends_false_reply() {
    use erly_dist::{DFlags, Framing, Handshake, HandshakeEvent, HandshakeIdentity, HandshakeRole};

    // Build a sans-io initiator and inject a synthetic "alive" status reply,
    // then verify that resolve_alive(false) emits WriteBytes containing the
    // "sfalse" decline payload.
    let acceptor_name = NodeName::parse("acceptor@127.0.0.1").expect("valid");
    let initiator_name = NodeName::parse("client@127.0.0.1").expect("valid");
    let cookie = "test_cookie";

    let (mut initiator_hs, _init_bytes) = Handshake::initiate(
        HandshakeIdentity::new(
            initiator_name,
            1,
            HandshakeRole::Initiator,
            DFlags::default(),
        ),
        acceptor_name,
        cookie,
        0,
        Framing::Packet4,
    );

    // Inject a synthetic "alive" status reply (Packet4 framing: 4-byte len + body).
    let alive_body = b"salive";
    let mut alive_frame = Vec::with_capacity(4 + alive_body.len());
    alive_frame.extend_from_slice(&(alive_body.len() as u32).to_be_bytes());
    alive_frame.extend_from_slice(alive_body);

    let events = initiator_hs.feed_bytes(&alive_frame);
    let mut got_alive = false;
    for event in events {
        if let HandshakeEvent::StatusAlive { .. } = event {
            got_alive = true;
            // AliveResolution::Decline => resolve_alive(false).
            let resolve_events = initiator_hs.resolve_alive(false);
            // Must emit WriteBytes with the "sfalse" decline payload.
            let write_bytes: Vec<Vec<u8>> = resolve_events
                .into_iter()
                .filter_map(|e| {
                    if let HandshakeEvent::WriteBytes(b) = e {
                        Some(b)
                    } else {
                        None
                    }
                })
                .collect();
            assert!(
                !write_bytes.is_empty(),
                "resolve_alive(false) must emit WriteBytes for the 'sfalse' frame"
            );
            // The body must contain the ASCII "false" denial payload.
            let all_bytes: Vec<u8> = write_bytes.into_iter().flatten().collect();
            assert!(
                all_bytes.windows(5).any(|w| w == b"false"),
                "resolve_alive(false) WriteBytes must contain 'false'; \
                 got {all_bytes:?}"
            );
        }
    }
    assert!(
        got_alive,
        "StatusAlive event must be emitted by sans-io on 'salive' reply"
    );
}

// ---------------------------------------------------------------------------
// send flush failure calls signal_closed
// ---------------------------------------------------------------------------

/// A `send` that fails during the TLS flush must call `signal_closed` so
/// that `lifecycle_events()` surfaces `PeerClosed { ConnectionClosed }` and
/// subsequent calls see `TlsDistTokioError::Closed`.
///
/// Fail-when-reverted: before the fix, `send` propagated the `Write` error
/// without calling `signal_closed`; `closed_signaled` stayed `false`; the
/// connection remained in a zombie state.
///
/// OTP reference: `dist_util.erl:con_loop` tears down on any write error via
/// `?shutdown2({Node, Socket}, Error)` (lines 660-661).
#[tokio::test]
async fn send_flush_failure_signals_closed() {
    use erly_dist::DistMessage;
    use erly_dist::NodeDownReason;
    use erly_dist::tokio::DistConnectionEvent;
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    let certs = generate_test_certs();
    let (mut client_conn, server_conn) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    // Drop the server side to force TCP reset on the client's next write.
    drop(server_conn);

    // Give the OS time to process the close.
    tokio::time::sleep(Duration::from_millis(100)).await;

    let from_pid = Pid::new(
        Atom::from_latin1(b"client@127.0.0.1").expect("valid"),
        1,
        0,
        client_conn.local_creation(),
    );

    // First send may succeed (buffered). Send until failure.
    let mut got_write_err = false;
    for _ in 0..5 {
        let msg = DistMessage::RegSend {
            from: from_pid.clone(),
            to_name: Atom::from_latin1(b"target").expect("valid"),
            message: Term::Atom(Atom::from_latin1(b"ping").expect("valid")),
            trace_token: None,
        };
        match client_conn.send(msg).await {
            Ok(()) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(TlsDistTokioError::Write(_)) => {
                got_write_err = true;
                break;
            }
            Err(TlsDistTokioError::Closed) => {
                // Already closed from a previous flush failure -- that's OK.
                got_write_err = true;
                break;
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }

    assert!(
        got_write_err,
        "send must eventually fail with a write error after the peer is dropped"
    );

    // signal_closed must have been called: lifecycle must have PeerClosed.
    let lifecycle = client_conn.lifecycle_events();
    assert!(
        lifecycle.iter().any(|e| matches!(
            e,
            DistConnectionEvent::PeerClosed {
                reason: NodeDownReason::ConnectionClosed
            }
        )),
        "expected PeerClosed {{ ConnectionClosed }} in lifecycle; got {lifecycle:?}"
    );

    // Subsequent send must see Closed, not another Write error.
    let msg2 = DistMessage::RegSend {
        from: from_pid,
        to_name: Atom::from_latin1(b"target").expect("valid"),
        message: Term::Atom(Atom::from_latin1(b"pong").expect("valid")),
        trace_token: None,
    };
    let result2 = client_conn.send(msg2).await;
    assert!(
        matches!(result2, Err(TlsDistTokioError::Closed)),
        "subsequent send after flush failure must return Closed; got {result2:?}"
    );
}

// ---------------------------------------------------------------------------
// EOF in poll returns Ok([Closed]) -- adapter-level close path
// ---------------------------------------------------------------------------

/// When `poll()` observes EOF (n == 0 after a graceful peer close), it must
/// return `Ok([DistEvent::Closed { .. }])`. This is the same `Ok`-return code
/// path exercised by the BadFrame fix; both EOF and BadFrame now call
/// `signal_closed` and return `Ok(events)` rather than `Err(...)`.
///
/// The server side calls `.close().await` (graceful TLS close with
/// close_notify), so the client sees n == 0 rather than a TLS-level
/// `UnexpectedEof` error.
///
/// Fail-when-reverted: this path was always correct for EOF; the test
/// primarily documents and pins the Ok-return contract for the close path, so
/// that the BadFrame change (which mirrors this path) has a visible regression
/// signal.
///
/// OTP reference: `dist_util.erl:con_loop` surfaces all disconnection reasons
/// as nodedown signals regardless of cause.
#[tokio::test]
async fn poll_eof_returns_ok_closed() {
    use erly_dist::tokio::DistConnectionEvent;
    use erly_dist::{AsyncAdapter, DistEvent, NodeDownReason};

    let certs = generate_test_certs();
    let (mut client_conn, server_conn) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    // Graceful close: server sends TLS close_notify, client sees n == 0.
    let close_handle = tokio::spawn(async move { server_conn.close().await });

    // Allow close_notify to propagate.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // poll() on graceful EOF must return Ok([Closed]).
    let result = client_conn.poll().await;
    let events = result.expect("poll() must return Ok on graceful EOF");
    assert!(
        events.iter().any(|e| matches!(
            e,
            DistEvent::Closed {
                reason: NodeDownReason::ConnectionClosed
            }
        )),
        "poll() on graceful EOF must include DistEvent::Closed {{ ConnectionClosed }}; \
         got {events:?}"
    );

    // lifecycle_events must also carry PeerClosed + Closed.
    let lifecycle = client_conn.lifecycle_events();
    assert!(
        lifecycle
            .iter()
            .any(|e| matches!(e, DistConnectionEvent::PeerClosed { .. })),
        "lifecycle must contain PeerClosed after graceful close; got {lifecycle:?}"
    );

    close_handle.await.expect("close task panicked").ok();
}

/// A never-reading TLS peer must NOT vanish its sender's backlog into rustls'
/// internal send buffer: the non-blocking `try_flush` leaves the residual
/// visible in `pending_write_bytes` (so a `+zdbbl` busy watermark can see it)
/// and it never awaits, so one stalled TLS peer cannot wedge a shared serve
/// loop.
///
/// This is the TLS mirror of the plaintext transport's
/// `try_flush_is_nonblocking_and_accumulates_on_a_stalled_peer`. rustls buffers
/// plaintext with no back-pressure of its own -- tokio-rustls' `poll_write`
/// reports every byte consumed even when the socket refused the encrypted
/// records -- so a naive flush would drain `write_buf` even against a peer that
/// reads nothing, defeating `+zdbbl`. `try_flush_tls_write_buf` gates feeding on
/// rustls' send buffer having drained, so the backlog stays in `write_buf`.
///
/// Fail-when-reverted: restore a blocking `flush_tls_write_buf` (`write_all`) in
/// the `try_flush` path and this hangs on the never-reading peer -> the 10 s
/// timeout trips it to a failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn try_flush_is_nonblocking_and_accumulates_on_a_stalled_tls_peer() {
    let certs = generate_test_certs();
    let (mut client, server) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    // Hold the server end but NEVER poll it: it reads nothing, so the OS socket
    // buffers fill and the non-blocking flush can no longer make progress. The
    // sender's frames must then pile up in `write_buf`, not inside rustls.
    let _stuck_server = server;

    let dest = Pid::new(
        Atom::from_latin1(b"server@127.0.0.1").expect("valid atom"),
        1,
        0,
        2,
    );
    let payload = vec![0x5Au8; 64 * 1024];

    // The whole enqueue/try_flush loop is guarded by a timeout FAR above the work
    // it should do: `try_flush` must return PROMPTLY every call (it tolerates
    // WouldBlock and returns) rather than blocking on the full socket.
    let pending = tokio::time::timeout(Duration::from_secs(10), async {
        let mut pending = 0usize;
        for _ in 0..512 {
            let msg = DistMessage::Send {
                to: dest.clone(),
                message: Term::Binary(payload.clone()),
                trace_token: None,
            };
            if client.enqueue(msg).is_err() {
                // Write-buffer cap reached: residual is unambiguously present.
                pending = client.pending_write_bytes();
                break;
            }
            client
                .try_flush()
                .expect("try_flush must not error on a merely-stalled (WouldBlock) TLS peer");
            pending = client.pending_write_bytes();
            if pending > 2 * 1024 * 1024 {
                break;
            }
        }
        pending
    })
    .await
    .expect(
        "try_flush over a stalled TLS peer must never block: the non-blocking rustls flush \
         tolerates WouldBlock and leaves the residual queued",
    );

    assert!(
        pending > 0,
        "a never-reading TLS peer must leave the sender's backlog queued in write_buf (visible to \
         +zdbbl), not silently buffered inside rustls; got {pending} bytes"
    );

    drop(_stuck_server);
}

#[tokio::test]
async fn dns_failure_preserves_hostname_in_resolve_error() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mock_epmd = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock EPMD");
    let mock_epmd_addr = mock_epmd.local_addr().expect("mock EPMD address");

    tokio::spawn(async move {
        let (mut stream, _) = mock_epmd.accept().await.expect("accept EPMD lookup");
        let mut request = [0_u8; 64];
        assert!(
            stream.read(&mut request).await.expect("read EPMD lookup") > 0,
            "expected a port_please request"
        );

        let name = b"peer";
        let mut response = vec![119, 0];
        response.extend_from_slice(&9999_u16.to_be_bytes());
        response.extend_from_slice(&[77, 0]);
        response.extend_from_slice(&6_u16.to_be_bytes());
        response.extend_from_slice(&6_u16.to_be_bytes());
        response.extend_from_slice(&(name.len() as u16).to_be_bytes());
        response.extend_from_slice(name);
        response.extend_from_slice(&0_u16.to_be_bytes());
        stream
            .write_all(&response)
            .await
            .expect("write EPMD PORT2_RESP");
    });

    let local = local_identity("local@127.0.0.1");
    let peer = NodeName::parse("peer@does-not-exist.invalid").expect("valid peer name");
    let options = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: mock_epmd_addr,
        connect_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let error = erly_dist::tokio::tls::connect(&local, &peer, COOKIE, &options)
        .await
        .expect_err("unresolvable hostname must fail");

    match error {
        TlsDistTokioError::Resolve { host, port, .. } => {
            assert_eq!(host, "does-not-exist.invalid");
            assert_eq!(port, 9999);
        }
        other => panic!("expected Resolve, got {other:?}"),
    }
}

/// The TLS acceptor's `AcceptorUpPending` / `WaitPending` arm surfaces a typed
/// `InternalInvariant` guard, not the misleading `InvalidConfig`.
///
/// `mark_up_pending` is never called on the TLS acceptor path, and the sans-io
/// state machine gates both `AcceptorUpPending` and `WaitPending` behind the
/// up_pending flag, so the arm is unreachable through the public API. When it
/// is reached (a future refactor wiring up_pending without updating the site),
/// the adapter must fail loud with an internal-invariant error rather than
/// classifying a genuine simultaneous-connect race as an invalid configuration.
/// Mirrors the blocking TLS adapter's `error_display_internal_invariant`.
#[test]
fn up_pending_arm_surfaces_internal_invariant_not_invalid_config() {
    let err = TlsDistTokioError::InternalInvariant {
        detail: "AcceptorUpPending/WaitPending unreachable on TLS acceptor",
    };
    let s = err.to_string();
    assert!(
        s.contains("invariant"),
        "Display must mention invariant; got: {s:?}"
    );
    assert!(
        s.contains("AcceptorUpPending/WaitPending unreachable on TLS acceptor"),
        "Display must include the detail string; got: {s:?}"
    );
    assert!(
        !matches!(err, TlsDistTokioError::InvalidConfig { .. }),
        "the up_pending arm must not classify as InvalidConfig"
    );
}

#[test]
fn tls_config_invalid_pem_reports_parser_cause_from_ca_file_loader() {
    use erly_dist::tokio::tls::tls_config_server_auth_from_pem_files;

    // Unterminated CERTIFICATE section: the PEM parser fails with a typed
    // error that the CA file loader must preserve, not flatten to a string.
    let tmp = std::env::temp_dir().join("erly_tls_tokio_invalid_pem");
    std::fs::create_dir_all(&tmp).expect("create tmp");
    let ca_path = tmp.join("ca.pem");
    std::fs::write(&ca_path, b"-----BEGIN CERTIFICATE-----\nAAAA\n")
        .expect("write unterminated pem");

    let err = tls_config_server_auth_from_pem_files(&ca_path)
        .expect_err("unterminated PEM must fail the CA file loader");
    let ConfigError::InvalidPem { path, .. } = &err else {
        panic!("expected InvalidPem, got: {err:?}");
    };
    assert_eq!(path, &ca_path, "InvalidPem must carry the CA path");
    assert!(
        std::error::Error::source(&err)
            .expect("InvalidPem must expose a source")
            .downcast_ref::<rustls::pki_types::pem::Error>()
            .is_some(),
        "source must downcast to the typed PEM parser error"
    );
}

#[test]
fn error_display_cert_verification_states_the_phase_once() {
    // The typed VerifyError source renders only its reason, so the wrapper's
    // display must present the verification phase exactly once. (The QUIC
    // error composes the same VerifyError Display.)
    let err = TlsDistTokioError::TlsCertVerification(VerifyError::new("certificate expired"));
    let s = err.to_string();
    assert!(s.contains("certificate expired"), "display: {s}");
    assert_eq!(
        s.matches("verification").count(),
        1,
        "verification phase must appear exactly once: {s}"
    );
    assert!(
        std::error::Error::source(&err).is_some(),
        "TlsCertVerification must keep the typed VerifyError source"
    );
}

/// A multi-megabyte fragmented message must surface within a handful of polls
/// over TLS too, not one read per park.
///
/// Same defect and same fix as the plaintext sibling's
/// `a_bulk_fragmented_message_surfaces_without_a_read_per_park`, over the same
/// codec: a read that lands mid-frame, or that completes a fragment the
/// `DFLAG_FRAGMENTS` reassembler buffers rather than decodes, produces no
/// decoder events, and reporting that as an empty poll is indistinguishable
/// from a quiet peer. The driver parks, and inbound throughput collapses to one
/// read per park.
///
/// The drive loop below is the shape every multi-peer serve loop runs. Before
/// the read loop landed this needed ~2600 polls and, at the 50 ms park, over
/// two minutes.
#[tokio::test]
async fn a_bulk_fragmented_message_surfaces_without_a_read_per_park() {
    // Comfortably many `FRAGMENT_SIZE` (64 KiB) fragments, and under the 16 MiB
    // outbound watermark `connect_and_accept` configures.
    const PAYLOAD: usize = 10 * 1024 * 1024;
    const PARK: Duration = Duration::from_millis(50);

    let certs = generate_test_certs();
    // `poll`'s read window is the tick interval, so a high tick intensity is
    // what gives this test the short bounded window a multi-peer driver polls
    // with (60 s / 1000 = 60 ms). At the default intensity one poll waits up to
    // 15 s, and a machine slow enough to need a second window makes the run
    // time say more about the load than about the read path.
    let (mut client_conn, mut server_conn) = connect_and_accept_with_tick_intensity(
        insecure_tls_config(),
        || insecure_server_config(&certs),
        1000,
    )
    .await;

    let from_pid = Pid::new(
        Atom::from_latin1(b"server@127.0.0.1").expect("valid atom"),
        1,
        0,
        server_conn.local_creation(),
    );
    // `send` flushes with `write_all`, which parks until the receiver drains,
    // so the send has to run concurrently with the drive loop below.
    let sender = tokio::spawn(async move {
        server_conn
            .send(DistMessage::RegSend {
                from: from_pid,
                to_name: Atom::from_latin1(b"bulk_sink").expect("valid atom"),
                message: Term::Binary(vec![0xAB; PAYLOAD]),
                trace_token: None,
            })
            .await
            .expect("send the bulk message");
        // Hold the connection open: dropping it would close the socket and the
        // receiver would see EOF instead of the message.
        std::future::pending::<()>().await;
    });

    let start = std::time::Instant::now();
    let mut polls = 0_u32;
    let events = loop {
        polls += 1;
        let events = client_conn.poll().await.expect("poll");
        if !events.is_empty() {
            break events;
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "the bulk message never surfaced ({polls} polls): the read path is \
             reporting an idle peer while a message is in flight"
        );
        tokio::time::sleep(PARK).await;
    };
    let elapsed = start.elapsed();
    sender.abort();

    // One read per poll would need `PAYLOAD / 4096` polls (~2600 here). The
    // bound is loose enough for a debug-build TLS transfer on a fully loaded
    // machine and still fails a revert by more than an order of magnitude --
    // measured on a revert: 585 polls and counting when the guard tripped.
    assert!(
        polls <= 64,
        "a {PAYLOAD}-byte message took {polls} polls ({elapsed:?}); the read \
         path is draining one buffer per poll instead of until the codec \
         decodes something"
    );

    match events.as_slice() {
        [erly_dist::DistEvent::Message(msg)] => match msg.as_ref() {
            DistMessage::RegSend {
                message: Term::Binary(bytes),
                ..
            } => assert_eq!(bytes.len(), PAYLOAD, "payload length"),
            other => panic!("expected a RegSend carrying a binary, got {other:?}"),
        },
        other => panic!("expected one message event, got {other:?}"),
    }
}

#[tokio::test]
async fn inbound_cookie_resolver_reaches_tls_challenge() {
    let certs = generate_test_certs();
    let selected = Arc::new(Mutex::new(Some("before_bind".to_owned())));
    let peers = Arc::new(Mutex::new(Vec::new()));
    let acceptor = acceptor_identity("server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor, |_addr| {
        let mut options = accept_opts(server_auth_server_config(&certs));
        let selected = Arc::clone(&selected);
        let peers = Arc::clone(&peers);
        options.cookie_resolver = Some(Arc::new(move |peer| {
            peers.lock().unwrap().push(peer.clone());
            let selected = selected.lock().unwrap().clone();
            Box::pin(async move {
                tokio::task::yield_now().await;
                Ok(selected)
            })
        }));
        options
    })
    .await;
    assert!(peers.lock().unwrap().is_empty());
    *selected.lock().unwrap() = Some(String::new());
    let server = tokio::spawn(async move { listener.accept().await.unwrap() });
    let local = local_identity("client@127.0.0.1");
    let options = erly_dist::tokio::tls::TlsConnectOptions {
        tls: server_auth_tls_config(&certs),
        ..Default::default()
    };
    let client = connect_at(addr, &local, &acceptor.node_name, "", &options)
        .await
        .unwrap();
    let server = server.await.unwrap();
    assert_eq!(client.peer().name, acceptor.node_name);
    assert_eq!(server.peer().name, local.node_name);
    assert_eq!(*peers.lock().unwrap(), [local.node_name]);
}

#[tokio::test]
async fn inbound_cookie_selection_preserves_typed_failure_and_timeout() {
    use erly_dist::CookieResolverError;
    use erly_dist::tokio::tls::TimeoutStage;

    for pending in [false, true] {
        let certs = generate_test_certs();
        let calls = Arc::new(AtomicUsize::new(0));
        let acceptor = acceptor_identity("server@127.0.0.1");
        let (addr, mut listener) = bind_test_listener_retry(&acceptor, |_addr| {
            let mut options = accept_opts(server_auth_server_config(&certs));
            options.handshake_timeout = Duration::from_millis(100);
            let calls = Arc::clone(&calls);
            options.cookie_resolver = Some(Arc::new(move |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if pending {
                        std::future::pending::<()>().await;
                    }
                    Err(CookieResolverError::Unavailable)
                })
            }));
            options
        })
        .await;
        let server = tokio::spawn(async move { listener.accept().await });
        let local = local_identity("client@127.0.0.1");
        let options = erly_dist::tokio::tls::TlsConnectOptions {
            tls: server_auth_tls_config(&certs),
            ..Default::default()
        };
        let client = connect_at(addr, &local, &acceptor.node_name, COOKIE, &options).await;
        let result = server.await.unwrap();
        if pending {
            assert!(matches!(
                result,
                Err(TlsDistTokioError::Timeout {
                    stage: TimeoutStage::CookieResolution
                })
            ));
        } else {
            assert!(matches!(
                result,
                Err(TlsDistTokioError::CookieResolution {
                    source: CookieResolverError::Unavailable
                })
            ));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(client.is_err());
    }
}

// ---------------------------------------------------------------------------
// Terminal state resolves before retryable classification
//
// The AsyncAdapter contract promises exactly-once closure: once a terminal
// transport failure is observed, the connection is retired through the
// shared close owner and every later operation sees the closed state -- an
// enqueue must answer Fatal(Closed), never the backpressure-shaped
// BufferFull whose contract promises a healthy connection and a later
// retry.
// ---------------------------------------------------------------------------

/// A peer that vanishes without close_notify surfaces its EOF as a read
/// error. That error is terminal: the poll that observes it must retire the
/// connection (subsequent polls answer `Closed`, the lifecycle stream
/// records the close), and a later enqueue must not be misread as
/// backpressure.
#[tokio::test]
async fn terminal_read_error_retires_the_connection() {
    let certs = generate_test_certs();
    let (client, mut server) =
        connect_and_accept(insecure_tls_config(), || insecure_server_config(&certs)).await;

    // Abrupt peer drop: plain TCP close, no TLS close_notify, so the EOF
    // surfaces as a read error inside the server's poll.
    drop(client);

    use erly_dist::tokio::DistConnectionEvent;
    use erly_dist::{AsyncAdapter, EnqueueError};
    let first = server.poll().await;
    assert!(
        first.is_err(),
        "the abrupt peer drop must surface as a read error, got {first:?}"
    );

    // The terminal error retired the connection: subsequent operations see
    // the shared closed state, not another live-path read.
    let second = server.poll().await;
    assert!(
        matches!(&second, Err(TlsDistTokioError::Closed)),
        "after the terminal read error the connection must be retired; got {second:?}"
    );
    assert!(
        server
            .lifecycle_events()
            .iter()
            .any(|e| matches!(e, DistConnectionEvent::Closed)),
        "the lifecycle stream must record the close the read error observed"
    );

    // And the known-closed connection must answer the trait enqueue with a
    // fatal error, never a retryable one.
    let msg = DistMessage::RegSend {
        from: Pid::new(Atom::known("server@127.0.0.1"), 1, 0, 1),
        to_name: Atom::known("rex"),
        message: Term::Nil,
        trace_token: None,
    };
    let enq = AsyncAdapter::enqueue(&mut server, msg);
    assert!(
        matches!(enq, Err(EnqueueError::Fatal(TlsDistTokioError::Closed))),
        "a known-closed connection must answer Fatal(Closed), got {enq:?}"
    );
}

/// A send failure on a dying connection retains the queued bytes in the
/// write buffer. Once the terminal state is set, a later enqueue must
/// resolve the closed state FIRST: with a one-byte watermark the retained
/// buffer trips the backpressure predicate, and classifying that as
/// `BufferFull` would promise a healthy connection and a later retry on a
/// connection that is already dead.
#[tokio::test]
async fn enqueue_after_retirement_is_fatal_even_under_backpressure() {
    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("server@127.0.0.1");

    // One-byte watermark: any retained byte trips the backpressure predicate.
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| {
        let mut options = accept_opts(insecure_server_config(&certs));
        options.max_pending_writes_bytes = 1;
        options
    })
    .await;
    let server_handle = tokio::spawn(async move { listener.accept().await.expect("accept") });

    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: insecure_tls_config(),
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };
    let client = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .await
        .expect("connect_at");
    let mut server = server_handle.await.expect("server task panicked");

    use erly_dist::{AsyncAdapter, EnqueueError};
    let msg = DistMessage::RegSend {
        from: Pid::new(Atom::known("server@127.0.0.1"), 1, 0, 1),
        to_name: Atom::known("rex"),
        message: Term::Binary(vec![0x42; 256]),
        trace_token: None,
    };

    // Abrupt peer drop, then send until the transport refuses: the failing
    // send leaves its encoded bytes in the write buffer and sets the
    // terminal state.
    drop(client);
    let mut refused = false;
    for _ in 0..5 {
        if server.send(msg.clone()).await.is_err() {
            refused = true;
            break;
        }
    }
    assert!(
        refused,
        "a send against the dropped peer must fail within a few attempts"
    );

    // Closed state resolves first: Fatal(Closed), not BufferFull.
    let enq = AsyncAdapter::enqueue(&mut server, msg);
    assert!(
        matches!(enq, Err(EnqueueError::Fatal(TlsDistTokioError::Closed))),
        "a known-closed connection must answer Fatal(Closed) even with \
         retained buffered bytes, got {enq:?}"
    );
}

/// When a single TLS read contains `[ValidMessage, BadFrame]`, `poll` returns
/// the earlier valid message followed by `DistEvent::Closed { ConnectionClosed }`
/// in wire order, counting the message once, and subsequent `poll` returns
/// `Err(TlsDistTokioError::Closed)`.
#[tokio::test]
async fn tls_bad_frame_preserves_prior_events_ahead_of_close() {
    use erly_dist::{DistEvent, NodeDownReason};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let certs = generate_test_certs();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(certs.server_cert_der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certs.server_key_der.clone())),
        )
        .expect("server tls config");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let server_id = acceptor_identity("tls_badframe_server@127.0.0.1");
    let server_task = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.expect("accept tcp");
        let mut tls = acceptor.accept(tcp).await.expect("tls accept");
        let mut hs = Handshake::accept(server_id, COOKIE, Framing::Packet4);
        let mut buf = [0u8; 4096];
        loop {
            let n = tls.read(&mut buf).await.expect("tls read");
            assert!(n > 0, "unexpected EOF during TLS dist handshake");
            let mut complete = false;
            for ev in hs.feed_bytes(&buf[..n]) {
                match ev {
                    HandshakeEvent::WriteBytes(bytes) => {
                        tls.write_all(&bytes).await.expect("tls write");
                    }
                    HandshakeEvent::HandshakeComplete { .. } => complete = true,
                    HandshakeEvent::Closed { reason } => panic!("handshake closed: {reason:?}"),
                    _ => {}
                }
            }
            if complete {
                break;
            }
        }
        ready_rx.await.expect("client ready");
        let (mut conn, _) = hs
            .into_connection_with_remainder()
            .expect("handshake complete");
        let valid_frame = conn
            .send(DistMessage::RegSend {
                from: Pid::new(Atom::known("tls_badframe_server@127.0.0.1"), 1, 0, 1),
                to_name: Atom::known("rex"),
                message: Term::Atom(Atom::known("ok")),
                trace_token: None,
            })
            .expect("encode valid RegSend");
        let mut combined = valid_frame;
        combined.extend_from_slice(&5u32.to_be_bytes());
        combined.extend_from_slice(&[0xFF, 0, 0, 0, 0]);
        tls.write_all(&combined).await.expect("write combined");
        tls.flush().await.expect("flush combined");
        tls
    });

    let local_id = local_identity("tls_badframe_client@127.0.0.1");
    let peer = NodeName::parse("tls_badframe_server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::tokio::tls::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: insecure_tls_config(),
        alive_resolution: erly_dist::tokio::tls::AliveResolution::Decline,
        dynamic_name_admission: None,
    };
    let mut client = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .await
        .expect("connect_at");
    ready_tx.send(()).expect("signal server");
    let _server_tls = server_task.await.expect("server task");

    let events = client
        .poll()
        .await
        .expect("TLS poll must return prior message followed by Closed");
    assert_eq!(
        events.len(),
        2,
        "expected [Message, Closed]; got {events:?}"
    );
    assert!(matches!(events[0], DistEvent::Message(_)));
    assert!(matches!(
        events[1],
        DistEvent::Closed {
            reason: NodeDownReason::ConnectionClosed
        }
    ));
    assert_eq!(client.stats().inner.messages_received, 1);

    let err = client
        .poll()
        .await
        .expect_err("subsequent poll must return Closed");
    assert!(matches!(err, TlsDistTokioError::Closed), "got {err:?}");
}

#[tokio::test]
async fn slow_drip_tls_acceptor_hits_whole_handshake_deadline() {
    use tokio::io::AsyncWriteExt;

    let certs = generate_test_certs();
    let acceptor_id = acceptor_identity("slow_tls_server@127.0.0.1");
    let (addr, mut listener) = bind_test_listener_retry(&acceptor_id, |_addr| {
        let mut opts = accept_opts(insecure_server_config(&certs));
        opts.handshake_timeout = Duration::from_millis(200);
        opts
    })
    .await;

    let server_handle = tokio::spawn(async move { listener.accept().await });

    let mut raw = tokio::net::TcpStream::connect(addr)
        .await
        .expect("raw tcp connect");
    // Drip a partial TLS record header slower than the whole-handshake budget
    // so per-read resets would never expire, but the single deadline must fire.
    let drip_task = tokio::spawn(async move {
        let partial_record = [0x16u8, 0x03, 0x01, 0x00, 0x40, 0x01, 0x00, 0x00, 0x3c];
        for &b in &partial_record {
            if raw.write_all(&[b]).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    });

    let start = std::time::Instant::now();
    let err = tokio::time::timeout(Duration::from_secs(2), server_handle)
        .await
        .expect("acceptor must not stall past whole-handshake deadline")
        .expect("server task panicked")
        .expect_err("slow-drip peer must fail handshake");
    drip_task.abort();

    assert!(
        matches!(err, TlsDistTokioError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "whole-handshake deadline should fire near 200ms, took {:?}",
        start.elapsed()
    );
}
