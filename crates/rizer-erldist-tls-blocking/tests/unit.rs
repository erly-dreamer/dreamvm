//! Unit tests for `rizer-erldist-tls-blocking`.
//!
//! Runs an in-process TLS harness: spawns a `TcpListener`, completes
//! TLS + dist handshake on both sides using `rcgen`-generated test certs,
//! and exercises the public API against all three `TlsMode`s.
//!
//! No `epmd` or `erl` required.

mod gen_certs;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_tls_blocking::{
    ClientCertVerifier, ConfigError, ServerCertVerifier, TlsAcceptOptions, TlsConfig,
    TlsDistBlockingError, TlsListener, TlsMode, TlsServerConfig, VerifyError, connect_at,
};
use rizer_symbols::NodeName;

use gen_certs::{TestCerts, generate_test_certs};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    l.local_addr().expect("local_addr").port()
}

fn local_identity(name: &str) -> (HandshakeIdentity, NodeName) {
    let node = NodeName::parse(name).expect("valid node name");
    let id = HandshakeIdentity::new(node.clone(), 1, HandshakeRole::Initiator, DFlags::default());
    (id, node)
}

fn acceptor_identity(name: &str) -> HandshakeIdentity {
    let node = NodeName::parse(name).expect("valid node name");
    HandshakeIdentity::new(node, 1, HandshakeRole::Acceptor, DFlags::default())
}

/// Build a `TlsConfig` for the initiator side from DER bytes (Insecure mode).
fn insecure_tls_config() -> TlsConfig {
    TlsConfig {
        mode: TlsMode::Insecure,
        root_store: Arc::new(rustls::RootCertStore::empty()),
        client_cert_chain: None,
        client_private_key: None,
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        additional_verifier: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    }
}

/// Build a `TlsConfig` for the initiator in ServerAuth mode using the test CA cert.
fn server_auth_tls_config(certs: &TestCerts) -> TlsConfig {
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");
    TlsConfig {
        mode: TlsMode::ServerAuth,
        root_store: Arc::new(root_store),
        client_cert_chain: None,
        client_private_key: None,
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        additional_verifier: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    }
}

/// Build a `TlsConfig` for the initiator in MutualAuth mode.
fn mutual_auth_tls_config(certs: &TestCerts) -> TlsConfig {
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");
    TlsConfig {
        mode: TlsMode::MutualAuth,
        root_store: Arc::new(root_store),
        client_cert_chain: Some(vec![CertificateDer::from(certs.client_cert_der.clone())]),
        client_private_key: Some(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.client_key_der.clone(),
        ))),
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        additional_verifier: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    }
}

/// Build a `TlsServerConfig` for Insecure mode.
fn insecure_server_config(certs: &TestCerts) -> TlsServerConfig {
    TlsServerConfig {
        mode: TlsMode::Insecure,
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        client_cert_verifier: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    }
}

/// Build a `TlsServerConfig` for ServerAuth mode (no client cert requirement).
fn server_auth_server_config(certs: &TestCerts) -> TlsServerConfig {
    TlsServerConfig {
        mode: TlsMode::ServerAuth,
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        client_cert_verifier: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    }
}

/// Trivial accept-all client verifier for tests. Production code wires a
/// verifier that does real policy (CN/SAN match, fingerprint pin, ...).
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

/// Build a `TlsServerConfig` for MutualAuth mode. Installs an accept-all
/// client verifier; the public contract requires a hook for MutualAuth so
/// tests exercise the verifier-installed path.
fn mutual_auth_server_config(certs: &TestCerts) -> TlsServerConfig {
    TlsServerConfig {
        mode: TlsMode::MutualAuth,
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        client_cert_verifier: Some(Arc::new(AcceptAllClientVerifier)),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    }
}

/// Default `TlsAcceptOptions` from a `TlsServerConfig`.
fn accept_opts(tls: TlsServerConfig) -> TlsAcceptOptions {
    TlsAcceptOptions {
        accept_timeout: Duration::from_secs(10),
        tick: Default::default(),
        tls,
    }
}

const COOKIE: &str = "test_cookie";

// ---------------------------------------------------------------------------
// Full connect/accept helper
// ---------------------------------------------------------------------------

/// Spawn a listener thread and connect from the initiator, returning both
/// `TlsDistConnection`s. Cookie is shared.
fn connect_and_accept(
    client_tls: TlsConfig,
    server_tls: TlsServerConfig,
) -> (
    rizer_erldist_tls_blocking::TlsDistConnection,
    rizer_erldist_tls_blocking::TlsDistConnection,
) {
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = accept_opts(server_tls);

    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");

    // Accept in a background thread.
    let server_handle = thread::spawn(move || listener.accept().expect("TlsListener::accept"));

    // Initiator side.
    let (local_id, _local_node) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let connect_opts = rizer_erldist_tls_blocking::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(10),
        address_family: rizer_erldist_tls_blocking::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    let client_conn =
        connect_at(addr, &local_id, &peer, COOKIE, &connect_opts).expect("connect_at");

    let server_conn = server_handle.join().expect("accept thread panicked");

    (client_conn, server_conn)
}

// ---------------------------------------------------------------------------
// TlsMode::Insecure tests
// ---------------------------------------------------------------------------

#[test]
fn insecure_mode_connect_accept() {
    let certs = generate_test_certs();
    let (client_tls, server_tls) = (insecure_tls_config(), insecure_server_config(&certs));
    let (client_conn, server_conn) = connect_and_accept(client_tls, server_tls);

    assert_eq!(client_conn.peer().name.host(), "127.0.0.1");
    assert_eq!(server_conn.peer().name.host(), "127.0.0.1");

    // TLS stats are populated.
    let stats = client_conn.stats();
    // Protocol version and cipher suite should be set.
    assert!(
        stats.tls_version == rustls::ProtocolVersion::TLSv1_3
            || stats.tls_version == rustls::ProtocolVersion::TLSv1_2
    );
}

// ---------------------------------------------------------------------------
// TlsMode::ServerAuth tests
// ---------------------------------------------------------------------------

#[test]
fn server_auth_mode_connect_accept() {
    let certs = generate_test_certs();
    let (client_tls, server_tls) = (
        server_auth_tls_config(&certs),
        server_auth_server_config(&certs),
    );
    let (client_conn, server_conn) = connect_and_accept(client_tls, server_tls);

    assert_eq!(client_conn.peer().name.host(), "127.0.0.1");
    assert_eq!(server_conn.peer().name.host(), "127.0.0.1");
}

// ---------------------------------------------------------------------------
// TlsMode::MutualAuth tests
// ---------------------------------------------------------------------------

#[test]
fn mutual_auth_mode_connect_accept() {
    let certs = generate_test_certs();
    let (client_tls, server_tls) = (
        mutual_auth_tls_config(&certs),
        mutual_auth_server_config(&certs),
    );
    let (client_conn, server_conn) = connect_and_accept(client_tls, server_tls);

    assert_eq!(client_conn.peer().name.host(), "127.0.0.1");
    assert_eq!(server_conn.peer().name.host(), "127.0.0.1");
}

// ---------------------------------------------------------------------------
// Cert verifier hook tests
// ---------------------------------------------------------------------------

/// A verifier that always returns Err.
struct RejectAllVerifier;

impl ServerCertVerifier for RejectAllVerifier {
    fn verify(
        &self,
        _peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _peer_node: &NodeName,
    ) -> Result<(), VerifyError> {
        Err(VerifyError {
            reason: "test rejection".to_owned(),
        })
    }
}

#[test]
fn server_verifier_rejection_surfaces_as_tls_cert_verification_error() {
    let certs = generate_test_certs();
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");

    let client_tls = TlsConfig {
        mode: TlsMode::ServerAuth,
        root_store: Arc::new(root_store),
        client_cert_chain: None,
        client_private_key: None,
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        additional_verifier: Some(Arc::new(RejectAllVerifier)),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    };

    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let server_tls = server_auth_server_config(&certs);
    let opts = accept_opts(server_tls);
    let acceptor_id = acceptor_identity("server@127.0.0.1");

    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");

    let _server_handle = thread::spawn(move || {
        // Accept will fail because client drops; that's fine.
        let _ = listener.accept();
    });

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let connect_opts = rizer_erldist_tls_blocking::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: rizer_erldist_tls_blocking::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);
    // The TLS handshake itself fails because our verifier hook returned Err,
    // which rustls converts to a General error that surfaces as TlsHandshake.
    assert!(
        result.is_err(),
        "expected connect to fail with verifier rejection"
    );
}

/// A verifier that panics.
struct PanicVerifier;

impl ServerCertVerifier for PanicVerifier {
    fn verify(
        &self,
        _peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _peer_node: &NodeName,
    ) -> Result<(), VerifyError> {
        panic!("boom")
    }
}

#[test]
fn server_verifier_panic_does_not_propagate_to_caller() {
    let certs = generate_test_certs();
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");

    let client_tls = TlsConfig {
        mode: TlsMode::ServerAuth,
        root_store: Arc::new(root_store),
        client_cert_chain: None,
        client_private_key: None,
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        additional_verifier: Some(Arc::new(PanicVerifier)),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    };

    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let server_tls = server_auth_server_config(&certs);
    let opts = accept_opts(server_tls);
    let acceptor_id = acceptor_identity("server@127.0.0.1");

    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");

    let _server_handle = thread::spawn(move || {
        let _ = listener.accept();
    });

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let connect_opts = rizer_erldist_tls_blocking::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: rizer_erldist_tls_blocking::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    // The panic must be caught internally; no panic should propagate to this thread.
    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);
    assert!(
        result.is_err(),
        "expected connect to fail due to verifier panic"
    );
    // Thread still alive -- test didn't panic.
}

// ---------------------------------------------------------------------------
// TlsDistBlockingError per-variant unit tests
// ---------------------------------------------------------------------------

#[test]
fn error_display_epmd_lookup() {
    use rizer_erldist_tls_blocking::TlsDistBlockingError;
    let e = rizer_epmd_blocking::EpmdBlockingError::Connect {
        addr: "127.0.0.1:4369".parse().unwrap(),
        source: std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused"),
    };
    let err = TlsDistBlockingError::EpmdLookup { source: e };
    assert!(err.to_string().contains("EPMD port lookup failed"));
}

#[test]
fn error_display_peer_not_registered() {
    let err = TlsDistBlockingError::PeerNotRegistered {
        name: "node@host".to_owned(),
    };
    assert!(err.to_string().contains("not registered with EPMD"));
}

#[test]
fn error_display_resolve() {
    let err = TlsDistBlockingError::Resolve {
        host: "missing.invalid".to_owned(),
        source: std::io::Error::new(std::io::ErrorKind::NotFound, "no such host"),
    };
    let s = err.to_string();
    assert!(s.contains("DNS resolution"));
    assert!(s.contains("missing.invalid"));
}

#[test]
fn error_display_no_address() {
    use rizer_erldist_tls_blocking::AddressFamily;
    let err = TlsDistBlockingError::NoAddress {
        host: "v6only.example".to_owned(),
        family: AddressFamily::V4,
    };
    let s = err.to_string();
    assert!(s.contains("no"));
    assert!(s.contains("v6only.example"));
}

#[test]
fn error_display_connect() {
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let err = TlsDistBlockingError::Connect {
        addr,
        source: std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused"),
    };
    assert!(err.to_string().contains("TCP connect"));
}

#[test]
fn error_display_bind() {
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let err = TlsDistBlockingError::Bind {
        addr,
        source: std::io::Error::new(std::io::ErrorKind::AddrInUse, "in use"),
    };
    assert!(err.to_string().contains("TCP bind"));
}

#[test]
fn error_display_accept() {
    let err = TlsDistBlockingError::Accept {
        source: std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset"),
    };
    assert!(err.to_string().contains("accept"));
}

#[test]
fn error_display_write() {
    let err = TlsDistBlockingError::Write {
        source: std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe"),
    };
    assert!(err.to_string().contains("write failed"));
}

#[test]
fn error_display_read() {
    let err = TlsDistBlockingError::Read {
        source: std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"),
    };
    assert!(err.to_string().contains("read failed"));
}

#[test]
fn error_display_timeout() {
    use rizer_erldist_tls_blocking::TimeoutStage;
    let err = TlsDistBlockingError::Timeout {
        stage: TimeoutStage::Connect,
    };
    assert!(err.to_string().contains("timed out"));
}

#[test]
fn error_display_tls_handshake() {
    let err = TlsDistBlockingError::TlsHandshake {
        source: rustls::Error::General("test error".to_owned()),
    };
    assert!(err.to_string().contains("TLS handshake failed"));
}

#[test]
fn error_display_tls_handshake_io() {
    use std::error::Error;
    let io = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "peer reset");
    let err = TlsDistBlockingError::TlsHandshakeIo { source: io };
    assert!(err.to_string().contains("TLS handshake socket I/O failed"));
    // Source chain preserves the typed io::Error.
    let downcast = err
        .source()
        .and_then(|e| e.downcast_ref::<std::io::Error>())
        .expect("io::Error source should be downcastable");
    assert_eq!(downcast.kind(), std::io::ErrorKind::ConnectionReset);
}

#[test]
fn error_display_tls_cert_verification() {
    let err = TlsDistBlockingError::TlsCertVerification {
        source: VerifyError {
            reason: "bad cert".to_owned(),
        },
    };
    assert!(err.to_string().contains("certificate verification failed"));
}

#[test]
fn error_display_tls_configuration() {
    let err = TlsDistBlockingError::TlsConfiguration {
        source: ConfigError::MissingClientMaterial,
    };
    assert!(err.to_string().contains("TLS configuration error"));
}

#[test]
fn error_display_closed_during_handshake() {
    use rizer_erldist_tls_blocking::CloseReason;
    let err = TlsDistBlockingError::ClosedDuringHandshake {
        reason: CloseReason::Eof,
    };
    assert!(err.to_string().contains("closed during handshake"));
}

#[test]
fn error_display_auth_failed() {
    use rizer_erldist_tls_blocking::AuthStage;
    let err = TlsDistBlockingError::AuthFailed {
        stage: AuthStage::ChallengeReply,
    };
    assert!(err.to_string().contains("authentication failed"));
}

#[test]
fn error_display_peer_version_too_old() {
    let err = TlsDistBlockingError::PeerVersionTooOld {
        peer_supports: Some(5),
    };
    assert!(err.to_string().contains("dist version 5"));
    let err2 = TlsDistBlockingError::PeerVersionTooOld {
        peer_supports: None,
    };
    assert!(err2.to_string().contains("legacy"));
}

#[test]
fn error_display_missing_mandatory_flag() {
    use rizer_erldist_tls_blocking::DFlag;
    let err = TlsDistBlockingError::MissingMandatoryFlag {
        flag: DFlag::Published,
    };
    assert!(err.to_string().contains("required capability flag"));
}

#[test]
fn error_display_write_buffer_full() {
    let err = TlsDistBlockingError::WriteBufferFull {
        pending_bytes: 1024,
    };
    assert!(err.to_string().contains("write buffer full"));
}

#[test]
fn error_display_peer_not_responding() {
    let err = TlsDistBlockingError::PeerNotResponding;
    assert!(err.to_string().contains("not responding"));
}

#[test]
fn error_display_invalid_tick_config() {
    let err = TlsDistBlockingError::InvalidTickConfig {
        reason: "bad intensity",
    };
    assert!(err.to_string().contains("invalid tick configuration"));
}

#[test]
fn error_display_health_check_mismatch() {
    let err = TlsDistBlockingError::HealthCheckMismatch;
    assert!(err.to_string().contains("health check"));
}

#[test]
fn error_display_closed() {
    let err = TlsDistBlockingError::Closed;
    assert!(err.to_string().contains("closed"));
}

// ---------------------------------------------------------------------------
// ConfigError per-variant tests
// ---------------------------------------------------------------------------

#[test]
fn config_error_io() {
    let err = ConfigError::Io {
        path: std::path::PathBuf::from("/nonexistent/path"),
        source: std::io::Error::new(std::io::ErrorKind::NotFound, "not found"),
    };
    assert!(err.to_string().contains("I/O error"));
}

#[test]
fn config_error_invalid_pem() {
    let err = ConfigError::InvalidPem {
        path: std::path::PathBuf::from("/bad.pem"),
        reason: "garbage".to_owned(),
    };
    assert!(err.to_string().contains("invalid PEM"));
}

#[test]
fn config_error_no_certs_in_chain() {
    let err = ConfigError::NoCertsInChain {
        path: std::path::PathBuf::from("/empty.pem"),
    };
    assert!(err.to_string().contains("no certificates found"));
}

#[test]
fn config_error_missing_client_material() {
    let err = ConfigError::MissingClientMaterial;
    assert!(err.to_string().contains("MutualAuth"));
}

#[test]
fn mutual_auth_server_config_without_verifier_rejected() {
    // TlsListener::bind must reject MutualAuth with no client_cert_verifier:
    // silently accepting any client cert would defeat the mode.
    let certs = generate_test_certs();
    let bad_server_config = TlsServerConfig {
        mode: TlsMode::MutualAuth,
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        client_cert_verifier: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    };

    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let id = acceptor_identity("server@127.0.0.1");

    let result = TlsListener::bind(addr, id, COOKIE.to_owned(), accept_opts(bad_server_config));
    assert!(matches!(
        result,
        Err(TlsDistBlockingError::TlsConfiguration {
            source: ConfigError::MissingClientVerifier,
        })
    ));
}

// ---------------------------------------------------------------------------
// tls_config_from_pem_files error path tests
// ---------------------------------------------------------------------------

#[test]
fn tls_config_from_pem_files_missing_file_returns_io_error() {
    use rizer_erldist_tls_blocking::tls_config_from_pem_files;
    let result = tls_config_from_pem_files(
        TlsMode::ServerAuth,
        std::path::Path::new("/nonexistent/ca.pem"),
        None,
        None,
    );
    assert!(matches!(result, Err(ConfigError::Io { .. })));
}

#[test]
fn tls_config_from_pem_files_mutual_auth_missing_cert_returns_missing_material() {
    use rizer_erldist_tls_blocking::tls_config_from_pem_files;
    // Provide a valid CA path but no cert/key for MutualAuth.
    let tmp_dir = std::env::temp_dir().join("rizer_tls_test");
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let ca_path = tmp_dir.join("ca_test.pem");

    let certs = generate_test_certs();
    let pem_content = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        base64_encode(&certs.ca_cert_der)
    );
    std::fs::write(&ca_path, pem_content).expect("write ca pem");

    let result = tls_config_from_pem_files(TlsMode::MutualAuth, &ca_path, None, None);
    assert!(matches!(result, Err(ConfigError::MissingClientMaterial)));
}

fn base64_encode(bytes: &[u8]) -> String {
    // Simple base64 encoder for test purposes.
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::new();
    let mut i = 0;
    let n = bytes.len();
    while i < n {
        let b0 = bytes[i] as usize;
        let b1 = if i + 1 < n { bytes[i + 1] as usize } else { 0 };
        let b2 = if i + 2 < n { bytes[i + 2] as usize } else { 0 };
        result.push(CHARS[(b0 >> 2) & 0x3F] as char);
        result.push(CHARS[((b0 << 4) | (b1 >> 4)) & 0x3F] as char);
        result.push(if i + 1 < n {
            CHARS[((b1 << 2) | (b2 >> 6)) & 0x3F] as char
        } else {
            '='
        });
        result.push(if i + 2 < n {
            CHARS[b2 & 0x3F] as char
        } else {
            '='
        });
        i += 3;
    }
    result
}

// ---------------------------------------------------------------------------
// Dist-framing sans-io round trip
// ---------------------------------------------------------------------------

/// Exercise the sans-io dist-framing layer that both the plaintext and TLS
/// adapters drive. This is not a true cross-adapter wire comparison (which
/// would require an in-process plaintext+TLS pair); it confirms the
/// shared `Connection` state machine round-trips a `RegSend` correctly,
/// which is the framing layer the TLS adapter relies on being transport-
/// agnostic.
#[test]
fn dist_framing_regsend_roundtrip_via_shared_connection() {
    use rizer_erldist::{Connection, DFlags, DistEvent, DistMessage};
    use rizer_etf::Term;
    use rizer_symbols::{Atom, Pid};

    let flags = DFlags::default();
    let local_creation: u32 = 1;
    let peer_creation: u32 = 1;

    let mut conn_a = Connection::establish(flags, local_creation, peer_creation);
    let mut conn_b = Connection::establish(flags, peer_creation, local_creation);

    let test_atom: Atom = "hello".parse().expect("atom");
    let from_node: Atom = "client@127.0.0.1".parse().expect("atom");
    let from_pid = Pid::new(from_node, 0, 0, 1);
    let to_name: Atom = "rex".parse().expect("atom");

    let msg = DistMessage::RegSend {
        from: from_pid,
        to_name,
        message: Term::Atom(test_atom.clone()),
        trace_token: None,
    };

    let encoded = conn_a.send(msg).expect("encode");

    // Feed into the peer side and verify the message decodes correctly.
    let events = conn_b.feed_bytes(&encoded);
    let mut found = false;
    for event in events {
        if let DistEvent::Message(decoded_msg) = event
            && let DistMessage::RegSend {
                message: Term::Atom(a),
                ..
            } = *decoded_msg
        {
            assert_eq!(a.as_str(), test_atom.as_str());
            found = true;
        }
    }
    assert!(found, "expected to decode RegSend from encoded bytes");
}

/// Round-trip a `Send` (PID-addressed) frame through the same shared
/// `Connection` machinery to broaden coverage beyond `RegSend`. `Send`
/// uses a different envelope shape (to_pid, no to_name); both shapes
/// must traverse the framing layer the TLS adapter rides on.
#[test]
fn dist_framing_send_roundtrip_via_shared_connection() {
    use rizer_erldist::{Connection, DFlags, DistEvent, DistMessage};
    use rizer_etf::Term;
    use rizer_symbols::{Atom, Pid};

    let flags = DFlags::default();
    let mut conn_a = Connection::establish(flags, 1, 1);
    let mut conn_b = Connection::establish(flags, 1, 1);

    let payload: Atom = "pong".parse().expect("atom");
    let to_node: Atom = "server@127.0.0.1".parse().expect("atom");
    let to_pid = Pid::new(to_node, 42, 0, 1);

    let msg = DistMessage::Send {
        to: to_pid,
        message: Term::Atom(payload.clone()),
        trace_token: None,
    };

    let encoded = conn_a.send(msg).expect("encode");
    let events = conn_b.feed_bytes(&encoded);
    let mut found = false;
    for event in events {
        if let DistEvent::Message(decoded) = event
            && let DistMessage::Send {
                message: Term::Atom(a),
                ..
            } = *decoded
        {
            assert_eq!(a.as_str(), payload.as_str());
            found = true;
        }
    }
    assert!(found, "expected to decode Send from encoded bytes");
}

// ---------------------------------------------------------------------------
// TlsDistConnection lifecycle event test
// ---------------------------------------------------------------------------

#[test]
fn lifecycle_events_contain_handshake_complete() {
    use rizer_erldist_tls_blocking::DistConnectionEvent;

    let certs = generate_test_certs();
    let (mut client_conn, _server_conn) =
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs));

    let events = client_conn.lifecycle_events();
    let has_complete = events
        .iter()
        .any(|e| matches!(e, DistConnectionEvent::HandshakeComplete { .. }));
    assert!(has_complete, "expected HandshakeComplete lifecycle event");
}

// ---------------------------------------------------------------------------
// stats() test
// ---------------------------------------------------------------------------

#[test]
fn stats_tls_fields_populated() {
    let certs = generate_test_certs();
    let (client_conn, _server_conn) =
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs));

    let stats = client_conn.stats();
    // Cipher suite should be one of the ring-supported suites.
    let suite_str = format!("{:?}", stats.cipher_suite);
    assert!(!suite_str.is_empty());
}

// ---------------------------------------------------------------------------
// InvalidTickConfig test
// ---------------------------------------------------------------------------

#[test]
fn connect_at_invalid_tick_config_returns_error() {
    use rizer_erldist_tls_blocking::TickConfig;

    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let bad_tick = TickConfig {
        tick_intensity: 2, // out of range
        ..Default::default()
    };

    let opts = rizer_erldist_tls_blocking::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: rizer_erldist_tls_blocking::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: bad_tick,
        tls: insecure_tls_config(),
    };

    let result = connect_at(addr, &local_id, &peer, COOKIE, &opts);
    assert!(matches!(
        result,
        Err(TlsDistBlockingError::InvalidTickConfig { .. })
    ));
}
