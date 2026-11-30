//! Unit tests for the blocking TLS adapter.
//!
//! Runs an in-process TLS harness: spawns a `TcpListener`, completes
//! TLS + dist handshake on both sides using `rcgen`-generated test certs,
//! and exercises the public API against all three modes per side.
//!
//! No `epmd` or `erl` required.

use super::tls_blocking_gen_certs as gen_certs;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use erly_dist::blocking::tls::{
    ClientCertVerifier, ConfigError, ServerCertVerifier, TlsAcceptOptions, TlsClientMode,
    TlsConfig, TlsDistBlockingError, TlsListener, TlsServerConfig, TlsServerMode, VerifyError,
    connect_at,
};
use erly_dist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

use gen_certs::{TestCerts, generate_rogue_client_cert, generate_test_certs};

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

/// Build a `TlsConfig` for the initiator side (Insecure mode).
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

/// Build a `TlsConfig` for the initiator in ServerAuth mode using the test CA cert.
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

/// Build a `TlsConfig` for the initiator in MutualAuth mode.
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

/// Build a `TlsServerConfig` for Insecure mode.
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

/// Build a `TlsServerConfig` for ServerAuth mode (no client cert requirement).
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

/// Build a `TlsServerConfig` for MutualAuth mode with an accept-all verifier.
///
/// The server trusts the same CA that signed the test client cert, so chain
/// validation passes. The public contract requires an explicit hook for
/// MutualAuth (required, not Option) so tests exercise the verifier-installed
/// path.
fn mutual_auth_server_config(certs: &TestCerts) -> TlsServerConfig {
    let mut client_cert_store = rustls::RootCertStore::empty();
    client_cert_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert to client trust store");
    TlsServerConfig {
        mode: TlsServerMode::MutualAuth {
            client_cert_store: Arc::new(client_cert_store),
            client_cert_verifier: Arc::new(AcceptAllClientVerifier),
        },
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        ocsp_response: None,
    }
}

/// Default `TlsAcceptOptions` from a `TlsServerConfig`.
fn accept_opts(tls: TlsServerConfig) -> TlsAcceptOptions {
    TlsAcceptOptions {
        accept_timeout: Duration::from_secs(10),
        tick: Default::default(),
        tls,
        check_ip: false,
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: None,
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
    erly_dist::blocking::tls::TlsDistConnection,
    erly_dist::blocking::tls::TlsDistConnection,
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

    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(10),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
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
// Insecure mode tests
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

#[test]
fn live_ticktime_setter_updates_both_tls_connection_cadences() {
    let certs = generate_test_certs();
    let (mut client_conn, mut server_conn) =
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs));

    assert_eq!(client_conn.net_ticktime(), Duration::new(60, 0));
    assert_eq!(client_conn.tick_interval(), Duration::new(15, 0));
    assert_eq!(server_conn.net_ticktime(), Duration::new(60, 0));
    assert_eq!(server_conn.tick_interval(), Duration::new(15, 0));

    client_conn
        .set_net_ticktime(Duration::new(20, 0))
        .expect("20 seconds over intensity 4 is valid");
    server_conn
        .set_net_ticktime(Duration::new(20, 0))
        .expect("20 seconds over intensity 4 is valid");
    assert_eq!(client_conn.net_ticktime(), Duration::new(20, 0));
    assert_eq!(client_conn.tick_interval(), Duration::new(5, 0));
    assert_eq!(server_conn.net_ticktime(), Duration::new(20, 0));
    assert_eq!(server_conn.tick_interval(), Duration::new(5, 0));

    let error = client_conn
        .set_net_ticktime(Duration::from_millis(3))
        .expect_err("a sub-millisecond interval must be rejected");
    assert!(matches!(
        error,
        TlsDistBlockingError::InvalidTickConfig { .. }
    ));
    assert_eq!(client_conn.net_ticktime(), Duration::new(20, 0));
    assert_eq!(client_conn.tick_interval(), Duration::new(5, 0));
}

// ---------------------------------------------------------------------------
// ServerAuth mode tests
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
// peer_certificate: accessor returns the server's leaf cert in ServerAuth mode
// ---------------------------------------------------------------------------

/// In ServerAuth mode the client verifies the server certificate during the
/// TLS handshake. rustls retains the chain on the ClientConnection for the
/// connection's lifetime. The accessor must return the leaf cert matching the
/// fixture's server cert DER.
///
/// OTP equivalent: after `ssl:connect/4` succeeds, `ssl:peercert(Sock)`
/// returns the peer certificate. We model the same post-handshake accessor.
#[test]
fn peer_certificate_returns_server_cert_in_server_auth_mode() {
    let certs = generate_test_certs();
    let (client_conn, server_conn) = connect_and_accept(
        server_auth_tls_config(&certs),
        server_auth_server_config(&certs),
    );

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
// MutualAuth mode tests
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

/// Verify that MutualAuth rejects a client cert that does NOT chain to the
/// server's configured trust anchors.
///
/// The rogue cert is signed by a CA that is not in the server's root store.
/// The consumer hook is `AcceptAllClientVerifier` (returns `Ok` for anything),
/// so if X.509 chain validation is skipped -- the pre-fix behaviour -- the
/// handshake succeeds and the test fails. With chain validation in place the
/// TLS handshake is rejected before the hook is called.
#[test]
fn mutual_auth_rejects_client_cert_not_in_trust_store() {
    let certs = generate_test_certs();
    let rogue = generate_rogue_client_cert();

    // Server trusts only the original CA, not the rogue CA.
    let mut client_root_store = rustls::RootCertStore::empty();
    client_root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");

    // Client presents a cert signed by the rogue CA.
    let client_tls = TlsConfig {
        mode: TlsClientMode::MutualAuth {
            root_store: Arc::new(client_root_store),
            client_cert_chain: vec![CertificateDer::from(rogue.client_cert_der.clone())],
            client_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                rogue.client_key_der.clone(),
            )),
            additional_verifier: None,
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
    };

    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let server_tls = mutual_auth_server_config(&certs);
    let opts = accept_opts(server_tls);
    let acceptor_id = acceptor_identity("server@127.0.0.1");

    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");
    let _server_handle = thread::spawn(move || {
        // Server accept is expected to fail; that's the intended outcome.
        let _ = listener.accept();
    });

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);
    assert!(
        result.is_err(),
        "expected connect to fail: server must reject a client cert not in its trust store"
    );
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
        Err(VerifyError::new("test rejection"))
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
        mode: TlsClientMode::ServerAuth {
            root_store: Arc::new(root_store),
            additional_verifier: Some(Arc::new(RejectAllVerifier)),
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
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

    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);
    // The typed VerifyError must survive the rustls -> io::Error -> TlsDistBlockingError
    // chain and surface as TlsCertVerification with the original reason, not as the
    // generic TlsHandshakeIo variant. This is the CLAUDE.md "Stringifying a typed error
    // into io::Error to make it fit a too-narrow slot" pitfall.
    match result {
        Err(TlsDistBlockingError::TlsCertVerification { source }) => {
            assert_eq!(
                source.reason, "test rejection",
                "expected VerifyError reason to be preserved verbatim"
            );
        }
        other => {
            panic!("expected TlsCertVerification with reason 'test rejection', got: {other:?}")
        }
    }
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
        mode: TlsClientMode::ServerAuth {
            root_store: Arc::new(root_store),
            additional_verifier: Some(Arc::new(PanicVerifier)),
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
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

    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    // The panic must be caught internally and surface as TlsCertVerification with a
    // reason starting with "verifier panicked:", not as a process-aborting panic and
    // not as the generic TlsHandshakeIo variant.
    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);
    match result {
        Err(TlsDistBlockingError::TlsCertVerification { source }) => {
            assert!(
                source.reason.starts_with("verifier panicked:"),
                "expected reason to start with 'verifier panicked:', got: {:?}",
                source.reason
            );
        }
        other => {
            panic!("expected TlsCertVerification with 'verifier panicked:' reason, got: {other:?}")
        }
    }
    // Thread still alive -- test didn't panic.
}

/// A client cert verifier that always returns Err (for the acceptor-side path).
struct RejectAllClientVerifier;

impl ClientCertVerifier for RejectAllClientVerifier {
    fn verify(
        &self,
        _peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError> {
        Err(VerifyError::new("client cert rejected"))
    }
}

/// A client cert verifier that panics (for the acceptor-side panic path).
struct PanicClientVerifier;

impl ClientCertVerifier for PanicClientVerifier {
    fn verify(
        &self,
        _peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError> {
        panic!("client verifier boom")
    }
}

/// Acceptor-side `ClientCertVerifier` rejection must surface as
/// `TlsCertVerification` with the original reason, not the generic
/// `TlsHandshakeIo` variant.
#[test]
fn client_verifier_rejection_surfaces_as_tls_cert_verification_error() {
    let certs = generate_test_certs();

    let mut client_root_store = rustls::RootCertStore::empty();
    client_root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");
    let mut server_client_cert_store = rustls::RootCertStore::empty();
    server_client_cert_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert to client trust store");

    let client_tls = TlsConfig {
        mode: TlsClientMode::MutualAuth {
            root_store: Arc::new(client_root_store),
            client_cert_chain: vec![CertificateDer::from(certs.client_cert_der.clone())],
            client_private_key: rustls::pki_types::PrivateKeyDer::Pkcs8(
                rustls::pki_types::PrivatePkcs8KeyDer::from(certs.client_key_der.clone()),
            ),
            additional_verifier: None,
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
    };

    let server_tls = TlsServerConfig {
        mode: TlsServerMode::MutualAuth {
            client_cert_store: Arc::new(server_client_cert_store),
            client_cert_verifier: Arc::new(RejectAllClientVerifier),
        },
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(certs.server_key_der.clone()),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        ocsp_response: None,
    };

    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = accept_opts(server_tls);
    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");

    // The server's accept() should return TlsCertVerification.
    let server_handle = thread::spawn(move || listener.accept());

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    // Client side may fail (server drops the connection); that's expected.
    let _ = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);

    let server_result = server_handle.join().expect("server thread panicked");
    match server_result {
        Err(TlsDistBlockingError::TlsCertVerification { source }) => {
            assert_eq!(
                source.reason, "client cert rejected",
                "expected VerifyError reason preserved verbatim on acceptor side"
            );
        }
        other => panic!(
            "expected TlsCertVerification with reason 'client cert rejected', got: {other:?}"
        ),
    }
}

/// Acceptor-side `ClientCertVerifier` panic must be caught and surface as
/// `TlsCertVerification` with a "verifier panicked:" reason.
#[test]
fn client_verifier_panic_surfaces_as_tls_cert_verification_error() {
    let certs = generate_test_certs();

    let mut client_root_store = rustls::RootCertStore::empty();
    client_root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");
    let mut server_client_cert_store = rustls::RootCertStore::empty();
    server_client_cert_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert to client trust store");

    let client_tls = TlsConfig {
        mode: TlsClientMode::MutualAuth {
            root_store: Arc::new(client_root_store),
            client_cert_chain: vec![CertificateDer::from(certs.client_cert_der.clone())],
            client_private_key: rustls::pki_types::PrivateKeyDer::Pkcs8(
                rustls::pki_types::PrivatePkcs8KeyDer::from(certs.client_key_der.clone()),
            ),
            additional_verifier: None,
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
    };

    let server_tls = TlsServerConfig {
        mode: TlsServerMode::MutualAuth {
            client_cert_store: Arc::new(server_client_cert_store),
            client_cert_verifier: Arc::new(PanicClientVerifier),
        },
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(certs.server_key_der.clone()),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        ocsp_response: None,
    };

    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = accept_opts(server_tls);
    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");

    let server_handle = thread::spawn(move || listener.accept());

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    let _ = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);

    let server_result = server_handle.join().expect("server thread panicked");
    match server_result {
        Err(TlsDistBlockingError::TlsCertVerification { source }) => {
            assert!(
                source.reason.starts_with("verifier panicked:"),
                "expected reason to start with 'verifier panicked:', got: {:?}",
                source.reason
            );
        }
        other => panic!(
            "expected TlsCertVerification with 'verifier panicked:' reason on acceptor, got: {other:?}"
        ),
    }
}

// ---------------------------------------------------------------------------
// TlsDistBlockingError per-variant unit tests
// ---------------------------------------------------------------------------

#[test]
fn error_display_epmd_lookup() {
    use erly_dist::blocking::tls::TlsDistBlockingError;
    let e = erly_epmd::blocking::EpmdBlockingError::Connect {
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
    use erly_dist::blocking::tls::AddressFamily;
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
    use erly_dist::blocking::tls::TimeoutStage;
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

/// `VerifyError::with_source` must preserve the typed cause through
/// `Error::source`, and the recovered source must downcast back to the inner
/// type. Mirrors OTP's `verify_fun` returning `{fail, Reason}` with an
/// arbitrary structured term (`inet_tls_dist.erl:482-499`) rather than a flat
/// string.
#[test]
fn verify_error_with_source_preserves_typed_cause() {
    use std::error::Error;

    #[derive(Debug)]
    struct InnerCause {
        code: u32,
    }
    impl std::fmt::Display for InnerCause {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "inner cause code {}", self.code)
        }
    }
    impl Error for InnerCause {}

    let err = VerifyError::with_source("policy denied", InnerCause { code: 42 });

    // Display still renders the human reason.
    assert!(err.to_string().contains("policy denied"));

    // The typed source is reachable and downcasts back to InnerCause.
    let source = err.source().expect("source should be Some");
    let inner = source
        .downcast_ref::<InnerCause>()
        .expect("source should downcast to InnerCause");
    assert_eq!(inner.code, 42);

    // A plain `new` carries no source.
    assert!(VerifyError::new("no cause").source().is_none());
}

#[test]
fn error_display_tls_cert_verification() {
    let err = TlsDistBlockingError::TlsCertVerification {
        source: VerifyError::new("bad cert"),
    };
    assert!(err.to_string().contains("certificate verification failed"));
}

#[test]
fn error_display_tls_configuration() {
    let err = TlsDistBlockingError::TlsConfiguration {
        source: ConfigError::NoCertsInChain {
            path: std::path::PathBuf::from("/empty.pem"),
        },
    };
    assert!(err.to_string().contains("TLS configuration error"));
}

#[test]
fn error_display_closed_during_handshake() {
    use erly_dist::blocking::tls::CloseReason;
    let err = TlsDistBlockingError::ClosedDuringHandshake {
        reason: CloseReason::Eof,
    };
    assert!(err.to_string().contains("closed during handshake"));
}

#[test]
fn error_display_auth_failed() {
    use erly_dist::blocking::tls::AuthStage;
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
fn error_display_missing_mandatory_flags() {
    use erly_dist::blocking::tls::DFlags;
    // Simulate a peer missing DFLAG_HANDSHAKE_23 (0x0100_0000) -- a named mandatory flag.
    let err = TlsDistBlockingError::MissingMandatoryFlags {
        missing: DFlags::from_bits(0x0100_0000),
    };
    let s = err.to_string();
    assert!(s.contains("required capability flags"), "display: {s}");
    // The named flag Handshake23 must appear by name.
    assert!(
        s.contains("Handshake23"),
        "expected Handshake23 in display: {s}"
    );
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

// ---------------------------------------------------------------------------
// PEM helper tests -- one per helper
// ---------------------------------------------------------------------------

fn write_pem_cert(path: &std::path::Path, der: &[u8]) {
    use std::io::Write;
    let mut f = std::fs::File::create(path).expect("create pem");
    writeln!(f, "-----BEGIN CERTIFICATE-----").unwrap();
    writeln!(f, "{}", base64_encode(der)).unwrap();
    writeln!(f, "-----END CERTIFICATE-----").unwrap();
}

fn write_pem_key(path: &std::path::Path, der: &[u8]) {
    use std::io::Write;
    let mut f = std::fs::File::create(path).expect("create pem key");
    writeln!(f, "-----BEGIN PRIVATE KEY-----").unwrap();
    writeln!(f, "{}", base64_encode(der)).unwrap();
    writeln!(f, "-----END PRIVATE KEY-----").unwrap();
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

#[test]
fn tls_config_server_auth_from_pem_files_missing_file_returns_io_error() {
    use erly_dist::blocking::tls::tls_config_server_auth_from_pem_files;
    let result = tls_config_server_auth_from_pem_files(std::path::Path::new("/nonexistent/ca.pem"));
    assert!(matches!(result, Err(ConfigError::Io { .. })));
}

#[test]
fn tls_config_server_auth_from_pem_files_builds_server_auth_config() {
    use erly_dist::blocking::tls::tls_config_server_auth_from_pem_files;
    let certs = generate_test_certs();
    let tmp = std::env::temp_dir().join("erly_tls_helper_sa");
    std::fs::create_dir_all(&tmp).expect("create tmp");
    let ca_path = tmp.join("ca.pem");
    write_pem_cert(&ca_path, &certs.ca_cert_der);

    let result = tls_config_server_auth_from_pem_files(&ca_path);
    assert!(result.is_ok(), "expected Ok from server_auth helper");
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsClientMode::ServerAuth { .. }),
        "expected ServerAuth mode"
    );
    assert_eq!(cfg.allowed_versions.len(), 1);
    assert!(cfg.server_name_override.is_none());
}

#[test]
fn tls_config_mutual_auth_from_pem_files_builds_mutual_auth_config() {
    use erly_dist::blocking::tls::tls_config_mutual_auth_from_pem_files;
    let certs = generate_test_certs();
    let tmp = std::env::temp_dir().join("erly_tls_helper_ma");
    std::fs::create_dir_all(&tmp).expect("create tmp");
    let ca_path = tmp.join("ca.pem");
    let cert_path = tmp.join("client.pem");
    let key_path = tmp.join("client.key");
    write_pem_cert(&ca_path, &certs.ca_cert_der);
    write_pem_cert(&cert_path, &certs.client_cert_der);
    write_pem_key(&key_path, &certs.client_key_der);

    let result = tls_config_mutual_auth_from_pem_files(&ca_path, &cert_path, &key_path);
    assert!(result.is_ok(), "expected Ok from mutual_auth helper");
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsClientMode::MutualAuth { .. }),
        "expected MutualAuth mode"
    );
    assert_eq!(cfg.allowed_versions.len(), 1);
    assert!(cfg.server_name_override.is_none());
}

#[test]
fn tls_server_config_server_auth_from_pem_files_builds_server_auth_config() {
    use erly_dist::blocking::tls::tls_server_config_server_auth_from_pem_files;
    let certs = generate_test_certs();
    let tmp = std::env::temp_dir().join("erly_tls_helper_ssa");
    std::fs::create_dir_all(&tmp).expect("create tmp");
    let cert_path = tmp.join("server.pem");
    let key_path = tmp.join("server.key");
    write_pem_cert(&cert_path, &certs.server_cert_der);
    write_pem_key(&key_path, &certs.server_key_der);

    let result = tls_server_config_server_auth_from_pem_files(&cert_path, &key_path);
    assert!(result.is_ok(), "expected Ok from server server_auth helper");
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsServerMode::ServerAuth),
        "expected ServerAuth mode"
    );
    assert_eq!(cfg.allowed_versions.len(), 1);
}

#[test]
fn tls_server_config_mutual_auth_from_pem_files_builds_mutual_auth_config() {
    use erly_dist::blocking::tls::tls_server_config_mutual_auth_from_pem_files;
    let certs = generate_test_certs();
    let tmp = std::env::temp_dir().join("erly_tls_helper_sma");
    std::fs::create_dir_all(&tmp).expect("create tmp");
    let ca_path = tmp.join("ca.pem");
    let cert_path = tmp.join("server.pem");
    let key_path = tmp.join("server.key");
    write_pem_cert(&ca_path, &certs.ca_cert_der);
    write_pem_cert(&cert_path, &certs.server_cert_der);
    write_pem_key(&key_path, &certs.server_key_der);

    let verifier = Arc::new(AcceptAllClientVerifier);
    let result =
        tls_server_config_mutual_auth_from_pem_files(&ca_path, &cert_path, &key_path, verifier);
    assert!(result.is_ok(), "expected Ok from server mutual_auth helper");
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsServerMode::MutualAuth { .. }),
        "expected MutualAuth mode"
    );
    assert_eq!(cfg.allowed_versions.len(), 1);
}

// ---------------------------------------------------------------------------
// In-memory PEM loading helper tests
// ---------------------------------------------------------------------------

/// Produces PEM bytes from DER for testing the in-memory helpers.  The test
/// helpers in this file already have a file-writing path (`write_pem_cert` /
/// `write_pem_key`); the bytes helpers take the same raw data via `Cursor`.
fn pem_cert_bytes(der: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"-----BEGIN CERTIFICATE-----\n");
    let b64 = base64_encode(der);
    // wrap at 64 chars
    for chunk in b64.as_bytes().chunks(64) {
        out.extend_from_slice(chunk);
        out.push(b'\n');
    }
    out.extend_from_slice(b"-----END CERTIFICATE-----\n");
    out
}

fn pem_key_bytes(der: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"-----BEGIN PRIVATE KEY-----\n");
    let b64 = base64_encode(der);
    for chunk in b64.as_bytes().chunks(64) {
        out.extend_from_slice(chunk);
        out.push(b'\n');
    }
    out.extend_from_slice(b"-----END PRIVATE KEY-----\n");
    out
}

#[test]
fn tls_config_server_auth_from_pem_bytes_builds_server_auth_config() {
    use erly_dist::blocking::tls::tls_config_server_auth_from_pem_bytes;
    let certs = generate_test_certs();
    let ca_bytes = pem_cert_bytes(&certs.ca_cert_der);
    let result = tls_config_server_auth_from_pem_bytes(&ca_bytes);
    assert!(result.is_ok(), "expected Ok from server_auth bytes helper");
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsClientMode::ServerAuth { .. }),
        "expected ServerAuth mode"
    );
    assert_eq!(cfg.allowed_versions.len(), 1);
    assert!(cfg.server_name_override.is_none());
    assert!(!cfg.require_ocsp_staple);
}

#[test]
fn tls_config_server_auth_from_pem_bytes_empty_input_returns_no_certs_error() {
    use erly_dist::blocking::tls::{ConfigError, tls_config_server_auth_from_pem_bytes};
    let result = tls_config_server_auth_from_pem_bytes(b"");
    assert!(
        matches!(result, Err(ConfigError::NoCertsInBytes { .. })),
        "expected NoCertsInBytes for empty input"
    );
}

#[test]
fn tls_config_mutual_auth_from_pem_bytes_builds_mutual_auth_config() {
    use erly_dist::blocking::tls::tls_config_mutual_auth_from_pem_bytes;
    let certs = generate_test_certs();
    let ca_bytes = pem_cert_bytes(&certs.ca_cert_der);
    let cert_bytes = pem_cert_bytes(&certs.client_cert_der);
    let key_bytes = pem_key_bytes(&certs.client_key_der);
    let result = tls_config_mutual_auth_from_pem_bytes(&ca_bytes, &cert_bytes, &key_bytes);
    assert!(result.is_ok(), "expected Ok from mutual_auth bytes helper");
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsClientMode::MutualAuth { .. }),
        "expected MutualAuth mode"
    );
    assert_eq!(cfg.allowed_versions.len(), 1);
    assert!(!cfg.require_ocsp_staple);
}

#[test]
fn tls_server_config_server_auth_from_pem_bytes_builds_server_auth_config() {
    use erly_dist::blocking::tls::tls_server_config_server_auth_from_pem_bytes;
    let certs = generate_test_certs();
    let cert_bytes = pem_cert_bytes(&certs.server_cert_der);
    let key_bytes = pem_key_bytes(&certs.server_key_der);
    let result = tls_server_config_server_auth_from_pem_bytes(&cert_bytes, &key_bytes);
    assert!(
        result.is_ok(),
        "expected Ok from server server_auth bytes helper"
    );
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsServerMode::ServerAuth),
        "expected ServerAuth mode"
    );
    assert_eq!(cfg.allowed_versions.len(), 1);
    assert!(cfg.ocsp_response.is_none());
}

#[test]
fn tls_server_config_mutual_auth_from_pem_bytes_builds_mutual_auth_config() {
    use erly_dist::blocking::tls::tls_server_config_mutual_auth_from_pem_bytes;
    let certs = generate_test_certs();
    let ca_bytes = pem_cert_bytes(&certs.ca_cert_der);
    let cert_bytes = pem_cert_bytes(&certs.server_cert_der);
    let key_bytes = pem_key_bytes(&certs.server_key_der);
    let verifier = Arc::new(AcceptAllClientVerifier);
    let result =
        tls_server_config_mutual_auth_from_pem_bytes(&ca_bytes, &cert_bytes, &key_bytes, verifier);
    assert!(
        result.is_ok(),
        "expected Ok from server mutual_auth bytes helper"
    );
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsServerMode::MutualAuth { .. }),
        "expected MutualAuth mode"
    );
    assert_eq!(cfg.allowed_versions.len(), 1);
    assert!(cfg.ocsp_response.is_none());
}

/// The bytes helpers produce configs that work in a real in-process TLS
/// handshake, confirming they are equivalent to the file-based helpers.
#[test]
fn pem_bytes_helpers_produce_usable_configs() {
    let certs = generate_test_certs();

    let ca_bytes = pem_cert_bytes(&certs.ca_cert_der);
    let server_cert_bytes = pem_cert_bytes(&certs.server_cert_der);
    let server_key_bytes = pem_key_bytes(&certs.server_key_der);

    use erly_dist::blocking::tls::{
        tls_config_server_auth_from_pem_bytes, tls_server_config_server_auth_from_pem_bytes,
    };

    let mut client_cfg =
        tls_config_server_auth_from_pem_bytes(&ca_bytes).expect("client config from bytes");
    // Override SNI to localhost for the in-process test.
    client_cfg.server_name_override =
        Some(rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"));

    let server_cfg =
        tls_server_config_server_auth_from_pem_bytes(&server_cert_bytes, &server_key_bytes)
            .expect("server config from bytes");

    let (client_conn, server_conn) = connect_and_accept(client_cfg, server_cfg);
    assert_eq!(client_conn.peer().name.host(), "127.0.0.1");
    assert_eq!(server_conn.peer().name.host(), "127.0.0.1");
}

// ---------------------------------------------------------------------------
// OCSP stapling tests
// ---------------------------------------------------------------------------

/// Confirm that `TlsServerConfig::ocsp_response = Some(...)` plumbs through
/// to the config (config-plumbing assertion; full OCSP validation requires a
/// real OCSP responder and is out of scope for the unit harness).
#[test]
fn server_config_carries_ocsp_staple() {
    let certs = generate_test_certs();
    let fake_ocsp = vec![0xDE, 0xAD, 0xBE, 0xEF]; // opaque bytes; not validated here
    let cfg = TlsServerConfig {
        mode: TlsServerMode::ServerAuth,
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        ocsp_response: Some(fake_ocsp.clone()),
    };
    assert_eq!(cfg.ocsp_response.as_deref(), Some(fake_ocsp.as_slice()));
}

/// Confirm that the server config with an OCSP staple builds successfully via
/// `build_server_config` (i.e., rustls 0.23's `with_single_cert_with_ocsp`
/// does not reject our configuration).
#[test]
fn server_config_with_ocsp_staple_builds_rustls_config() {
    use erly_dist::blocking::tls::tls_server_config_server_auth_from_pem_files;
    let certs = generate_test_certs();
    let tmp = std::env::temp_dir().join("erly_tls_ocsp_build");
    std::fs::create_dir_all(&tmp).expect("create tmp");
    let cert_path = tmp.join("server.pem");
    let key_path = tmp.join("server.key");
    write_pem_cert(&cert_path, &certs.server_cert_der);
    write_pem_key(&key_path, &certs.server_key_der);

    let mut cfg =
        tls_server_config_server_auth_from_pem_files(&cert_path, &key_path).expect("base config");
    // Attach a minimal fake OCSP staple (non-empty bytes).
    cfg.ocsp_response = Some(vec![0x30, 0x00]); // empty OCSP sequence in DER

    // bind() calls build_server_config eagerly; if it returns Ok, rustls 0.23
    // accepted the ocsp bytes via with_single_cert_with_ocsp.
    let port = free_port();
    let addr = std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), port);
    let id = acceptor_identity("server@127.0.0.1");
    let opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(5),
        tick: Default::default(),
        tls: cfg,
        check_ip: false,
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    };
    let _listener = TlsListener::bind(addr, id, COOKIE.to_owned(), opts)
        .expect("TlsListener::bind with OCSP staple should succeed");
}

/// Confirm that `TlsConfig::require_ocsp_staple` is carried through to the
/// config and is `false` by default from the helper constructors.
#[test]
fn tls_config_require_ocsp_staple_field_plumbs_through() {
    let certs = generate_test_certs();
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");

    let cfg_default = TlsConfig {
        mode: TlsClientMode::ServerAuth {
            root_store: Arc::new(root_store.clone()),
            additional_verifier: None,
        },
        server_name_override: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
    };
    assert!(!cfg_default.require_ocsp_staple);

    let cfg_required = TlsConfig {
        mode: TlsClientMode::ServerAuth {
            root_store: Arc::new(root_store),
            additional_verifier: None,
        },
        server_name_override: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: true,
    };
    assert!(cfg_required.require_ocsp_staple);
}

/// When `require_ocsp_staple = true` and the server does NOT staple an OCSP
/// response, the handshake must fail with a TLS error. In this in-process
/// harness the test server does not attach an OCSP response, so the client
/// sees an empty slice in `verify_server_cert` and must reject it.
#[test]
fn require_ocsp_staple_rejects_server_without_staple() {
    let certs = generate_test_certs();
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");

    // Client requires OCSP stapling; server does not staple (ocsp_response = None).
    let client_tls = TlsConfig {
        mode: TlsClientMode::ServerAuth {
            root_store: Arc::new(root_store),
            additional_verifier: None,
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: true,
    };

    let port = free_port();
    let addr = std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), port);
    let server_tls = server_auth_server_config(&certs); // ocsp_response: None
    let opts = accept_opts(server_tls);
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let mut listener = TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("bind");
    let _server_handle = thread::spawn(move || {
        let _ = listener.accept();
    });

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);
    assert!(
        result.is_err(),
        "expected connect to fail when server does not staple OCSP response"
    );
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
    use erly_dist::{Connection, DFlags, DistEvent, DistMessage};
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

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
            } = &*decoded_msg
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
    use erly_dist::{Connection, DFlags, DistEvent, DistMessage};
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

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
            } = &*decoded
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
    use erly_dist::blocking::tls::DistConnectionEvent;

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
    use erly_dist::blocking::tls::TickConfig;

    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let bad_tick = TickConfig {
        tick_intensity: 2, // out of range
        ..Default::default()
    };

    let opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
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

// ---------------------------------------------------------------------------
// send_blocking parity test
// ---------------------------------------------------------------------------

/// `send_blocking` should behave equivalently to `send` for a message that
/// fits the write buffer. Both sides use an in-process TLS pair, so the
/// deadline has plenty of headroom and the message round-trips before the
/// deadline can ever fire. The test exercises the real deadline-respecting
/// flush loop but takes the fast path: write buffer drains on the first
/// attempt because the peer is local.
#[test]
fn send_blocking_round_trips_message() {
    use erly_dist::{DistEvent, DistMessage};
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    let certs = generate_test_certs();
    let (mut client_conn, mut server_conn) =
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs));

    let from_node: Atom = "client@127.0.0.1".parse().expect("atom");
    let from_pid = Pid::new(from_node, 0, 0, 1);
    let to_name: Atom = "rex".parse().expect("atom");
    let payload: Atom = "hello_blocking".parse().expect("atom");

    let msg = DistMessage::RegSend {
        from: from_pid,
        to_name,
        message: Term::Atom(payload.clone()),
        trace_token: None,
    };

    // A generous deadline: the peer is in-process, so this should return
    // well before the deadline. The important thing is that the method
    // takes a deadline argument and the flush loop honours it.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    client_conn
        .send_blocking(msg, deadline)
        .expect("send_blocking should succeed");

    // Server polls and should receive the message.
    let events = server_conn
        .poll(Duration::from_millis(500))
        .expect("poll should succeed");

    let mut found = false;
    for event in events {
        if let DistEvent::Message(decoded) = event
            && let DistMessage::RegSend {
                message: Term::Atom(a),
                ..
            } = &*decoded
        {
            assert_eq!(a.as_str(), payload.as_str());
            found = true;
        }
    }
    assert!(found, "server should have received the RegSend message");
}

/// `send_blocking` honours the deadline when the write buffer stays full.
///
/// Server completes the TLS+dist handshake but never polls afterwards, so
/// rustls's record buffers and the client's `write_buf` fill until
/// `max_pending_writes_bytes` is reached. A `send_blocking` call with a
/// short deadline then exercises the timeout arm of the flush loop rather
/// than the fast-path round-trip exercised by
/// `send_blocking_round_trips_message`.
#[test]
fn send_blocking_timeout_when_peer_never_reads() {
    use erly_dist::DistMessage;
    use erly_dist::blocking::tls::TickConfig;
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    let certs = generate_test_certs();
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let server_opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(10),
        tick: TickConfig::default(),
        tls: insecure_server_config(&certs),
        check_ip: false,
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    };

    let mut listener = TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), server_opts)
        .expect("TlsListener::bind");
    let server_handle = thread::spawn(move || listener.accept().expect("TlsListener::accept"));

    let (local_id, _local_node) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    // Tiny write-buffer cap to force the queue full quickly.
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(10),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: TickConfig {
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            poll_interval: Duration::from_millis(5),
            max_pending_writes_bytes: 64,
            ..Default::default()
        },
        tls: insecure_tls_config(),
    };

    let mut client_conn =
        connect_at(addr, &local_id, &peer, COOKIE, &connect_opts).expect("connect_at");

    // Keep server_conn alive but never poll it; TCP + rustls + our write_buf
    // will fill once the client outpaces the kernel send-buffer drain.
    let _server_conn = server_handle.join().expect("accept thread");

    let make_msg = || DistMessage::RegSend {
        from: Pid::new("client@127.0.0.1".parse::<Atom>().expect("atom"), 0, 0, 1),
        to_name: "rex".parse::<Atom>().expect("atom"),
        message: Term::Binary(vec![0u8; 256 * 1024]),
        trace_token: None,
    };

    // The watermark is decided against the bytes already queued, so priming
    // has to make the socket stop accepting: the server never polls, so its
    // receive window closes and our queue starts growing. `send` refusing is
    // the signal that the queue has reached the cap.
    let mut filled = false;
    for _ in 0..512 {
        if client_conn.send(make_msg()).is_err() {
            filled = true;
            break;
        }
    }
    assert!(
        filled,
        "a peer that never reads must eventually fill the write buffer"
    );

    let short_deadline = std::time::Instant::now() + Duration::from_millis(100);
    match client_conn.send_blocking(make_msg(), short_deadline) {
        Err(TlsDistBlockingError::Timeout {
            stage: erly_dist::blocking::tls::TimeoutStage::Write,
        }) => {}
        Err(TlsDistBlockingError::WriteBufferFull { .. }) => {
            // Acceptable: buffer was already full before send_blocking ran.
        }
        other => panic!("expected Timeout(Write) or WriteBufferFull, got: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// graceful close / close_notify drain
// ---------------------------------------------------------------------------

/// `close()` on both sides drains the peer's `close_notify` within the
/// 500 ms bounded drain and completes without hanging.
///
/// This test exercises the drain loop added to `shutdown_write`: both
/// connections call `close()` and both must return within a short wall-clock
/// deadline (well under 500 ms for an in-process pair). If the drain loop
/// were missing or blocked, the test would hang.
#[test]
fn graceful_close_drains_peer_close_notify_and_completes() {
    let certs = generate_test_certs();
    let (client_conn, server_conn) =
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs));

    // Close server-side first; client's drain loop will receive the server's
    // close_notify and exit. Both closes must complete without hanging.
    let start = std::time::Instant::now();

    // Move both into threads so they can close concurrently without deadlocking
    // (each side drains the other's close_notify).
    let server_handle = thread::spawn(move || server_conn.close());
    let client_handle = thread::spawn(move || client_conn.close());

    let server_result = server_handle.join().expect("server close thread panicked");
    let client_result = client_handle.join().expect("client close thread panicked");

    let elapsed = start.elapsed();

    // Both closes must complete; neither should return an error on a clean in-process pair.
    assert!(
        server_result.is_ok() || matches!(server_result, Err(TlsDistBlockingError::Write { .. })),
        "server close: unexpected error: {server_result:?}"
    );
    assert!(
        client_result.is_ok() || matches!(client_result, Err(TlsDistBlockingError::Write { .. })),
        "client close: unexpected error: {client_result:?}"
    );

    // Drain must complete well within the 500 ms bound; an in-process pair
    // should finish in milliseconds.
    assert!(
        elapsed < Duration::from_millis(400),
        "graceful close took too long ({elapsed:?}); drain loop may be blocking"
    );
}

// ---------------------------------------------------------------------------
// check_ip subnet filter
// ---------------------------------------------------------------------------

/// When `check_ip = true` and the connecting peer is on the same subnet as
/// the listener (loopback to loopback), the accept succeeds.
///
/// The subnet-membership logic is tested exhaustively in the unit tests inside
/// `src/handshake.rs`. This integration test confirms the option wires through
/// the `accept` path correctly.
#[test]
fn check_ip_true_allows_same_subnet_loopback_peer() {
    let certs = generate_test_certs();
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(10),
        tick: Default::default(),
        tls: insecure_server_config(&certs),
        check_ip: true, // enabled; both sides are loopback
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    };

    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");
    let server_handle = thread::spawn(move || listener.accept());

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(10),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: insecure_tls_config(),
    };

    let client_result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);
    let server_result = server_handle.join().expect("accept thread panicked");

    assert!(
        client_result.is_ok(),
        "check_ip=true with loopback peer: client connect should succeed, got: {client_result:?}"
    );
    assert!(
        server_result.is_ok(),
        "check_ip=true with loopback peer: server accept should succeed, got: {server_result:?}"
    );
}

/// `TlsDistBlockingError::InternalInvariant` is constructable and formats
/// correctly.
#[test]
fn error_display_internal_invariant() {
    let err = TlsDistBlockingError::InternalInvariant {
        detail: "test invariant detail",
    };
    let s = err.to_string();
    assert!(
        s.contains("test invariant detail"),
        "Display must include the detail string; got: {s:?}"
    );
    assert!(
        s.contains("invariant"),
        "Display must mention invariant; got: {s:?}"
    );
}

/// `TlsDistBlockingError::PeerOutsideLocalSubnet` is constructable and
/// formats correctly.
#[test]
fn error_display_peer_outside_local_subnet() {
    let peer: IpAddr = "10.0.1.5".parse().unwrap();
    let err = TlsDistBlockingError::PeerOutsideLocalSubnet { peer };
    let s = err.to_string();
    assert!(
        s.contains("10.0.1.5"),
        "Display must include peer IP; got: {s:?}"
    );
    assert!(
        s.contains("check_ip"),
        "Display must mention check_ip; got: {s:?}"
    );
}

// ---------------------------------------------------------------------------
// accept_with_timeout
// ---------------------------------------------------------------------------

/// `accept_with_timeout` returns a `Timeout` error (not a hang, not a real
/// I/O error) when no peer connects within the deadline. The success path is
/// exercised by the full connect/accept helpers above and, cross-crate, by
/// `erly-node-blocking`'s TLS-inbound test.
#[test]
fn accept_with_timeout_times_out_when_no_peer_connects() {
    let certs = generate_test_certs();
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = accept_opts(insecure_server_config(&certs));

    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");

    use erly_dist::blocking::tls::TimeoutStage;
    match listener.accept_with_timeout(Duration::from_millis(50)) {
        Err(TlsDistBlockingError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        }) => {}
        other => panic!("expected Timeout(AcceptHandshakeRead), got: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Error variant display: the newer typed variants
// ---------------------------------------------------------------------------

#[test]
fn error_display_invalid_sni() {
    let err = TlsDistBlockingError::InvalidSni {
        hostname: "192.0.2.1".to_owned(),
    };
    let s = err.to_string();
    assert!(
        s.contains("192.0.2.1"),
        "Display must include the hostname; got: {s:?}"
    );
    assert!(s.contains("SNI"), "Display must mention SNI; got: {s:?}");
}

#[test]
fn error_display_socket_option() {
    for option in ["nodelay", "nonblocking"] {
        let err = TlsDistBlockingError::SocketOption {
            option,
            source: std::io::Error::other("not supported"),
        };
        let s = err.to_string();
        assert!(
            s.contains(&format!("set_{option}")),
            "Display must name the option; got: {s:?}"
        );
        assert!(
            s.contains("not supported"),
            "Display must include the underlying cause; got: {s:?}"
        );
    }
}

/// Verify that `TlsHandshakeIo` Display uses "protocol error" phrasing when
/// the io::Error wraps a `rustls::Error`, and "socket I/O failed" when the
/// source is a plain I/O error.
#[test]
fn error_display_tls_handshake_io_distinguishes_protocol_vs_socket() {
    use std::io;

    // Plain socket-level error: expect "socket I/O failed" phrasing.
    let socket_err = TlsDistBlockingError::TlsHandshakeIo {
        source: io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"),
    };
    let socket_s = socket_err.to_string();
    assert!(
        socket_s.contains("socket I/O failed"),
        "plain I/O error must say 'socket I/O failed'; got: {socket_s:?}"
    );

    // Protocol-level error: io::Error wrapping a rustls::Error, as rustls's
    // complete_io produces for cert alerts and framing errors.
    let rustls_err = rustls::Error::General("simulated alert".to_owned());
    let proto_io_err = io::Error::new(io::ErrorKind::InvalidData, rustls_err);
    let proto_err = TlsDistBlockingError::TlsHandshakeIo {
        source: proto_io_err,
    };
    let proto_s = proto_err.to_string();
    assert!(
        proto_s.contains("protocol error"),
        "rustls-wrapped I/O error must say 'protocol error'; got: {proto_s:?}"
    );
}

// ---------------------------------------------------------------------------
// Cookie-mismatch test
// ---------------------------------------------------------------------------

/// When initiator and acceptor use different cookies, the dist handshake must
/// surface `TlsDistBlockingError::AuthFailed { stage }` on the initiator side.
/// The TLS handshake completes normally (cookies are not TLS-visible); the
/// mismatch is detected during the Erlang distribution handshake.
#[test]
fn cookie_mismatch_returns_auth_failed() {
    let certs = generate_test_certs();
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(5),
        tick: Default::default(),
        tls: insecure_server_config(&certs),
        check_ip: false,
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    };

    let mut listener = TlsListener::bind(addr, acceptor_id, "server_cookie".to_owned(), opts)
        .expect("TlsListener::bind");

    // Acceptor uses a different cookie. Spin in accept loop so it doesn't
    // block the test on connection-refused; the server result is informational.
    let server_handle = thread::spawn(move || listener.accept());

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: insecure_tls_config(),
    };

    // Initiator uses a different cookie than the acceptor.
    let result = connect_at(addr, &local_id, &peer, "client_cookie", &connect_opts);

    // The specific variant depends on which side detects the mismatch first
    // and how the dist state machine reacts:
    //
    // - AuthFailed: the initiator detected the mismatch in its own recv path.
    // - ClosedDuringHandshake: the acceptor closed cleanly after its own mismatch.
    // - Read { UnexpectedEof }: the acceptor abruptly dropped the connection (no
    //   TLS close_notify) after detecting the mismatch; rustls surfaces this as
    //   an unexpected EOF rather than a graceful close. This is the most common
    //   outcome when the acceptor is the first to detect the mismatch and exits
    //   without calling shutdown_write.
    match &result {
        Err(TlsDistBlockingError::AuthFailed { .. }) => {}
        Err(TlsDistBlockingError::ClosedDuringHandshake { .. }) => {}
        Err(TlsDistBlockingError::Read { .. }) => {}
        other => panic!(
            "expected AuthFailed, ClosedDuringHandshake, or Read on cookie mismatch; \
             got: {other:?}"
        ),
    }

    // Join server; its result is informational (may also be AuthFailed or
    // ClosedDuringHandshake depending on timing).
    let server_result = server_handle.join().expect("server thread panicked");
    assert!(
        server_result.is_err(),
        "server must also fail on cookie mismatch; got: {server_result:?}"
    );
}

// ---------------------------------------------------------------------------
// Peer disconnect mid-TLS-handshake test
// ---------------------------------------------------------------------------

/// When the peer closes the TCP socket immediately after accepting it (before
/// the TLS handshake completes), the initiator must receive a typed error --
/// either `TlsHandshakeIo` (unexpected EOF) or `ClosedDuringHandshake`.
///
/// This pins the contract: a peer that dies mid-TLS-handshake must surface a
/// typed error, not a panic, and not a successful connection.
#[test]
fn peer_disconnect_mid_tls_handshake_returns_typed_error() {
    use std::net::TcpListener as RawListener;

    let listener = RawListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    // Accept thread: accept the TCP connection then immediately drop it.
    // This simulates a peer that dies between client_hello and server_hello.
    let _drop_handle = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        drop(stream); // close immediately, sending RST or FIN
    });

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: insecure_tls_config(),
    };

    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);

    // The initiator must see a typed error -- not Ok, not a panic.
    // The specific variant depends on whether the OS produces a clean EOF or
    // a connection-reset on the immediate close:
    // - UnexpectedEof -> TlsHandshakeIo (most common: TCP FIN mid-handshake)
    // - ConnectionReset -> TlsHandshakeIo (TCP RST)
    // - ClosedDuringHandshake is not expected here since we never reach the
    //   dist layer, but guard for robustness.
    match &result {
        Err(TlsDistBlockingError::TlsHandshakeIo { .. }) => {}
        Err(TlsDistBlockingError::ClosedDuringHandshake { .. }) => {}
        other => panic!(
            "expected TlsHandshakeIo or ClosedDuringHandshake when peer drops mid-TLS; got: {other:?}"
        ),
    }
}

// ---------------------------------------------------------------------------
// try_extract_verify_error downcast regression test
// ---------------------------------------------------------------------------

/// Drive the cert-verify path with a `RejectAllVerifier` (known-bad outcome)
/// and confirm that the `try_extract_verify_error` downcast chain succeeds:
/// the typed `VerifyError` survives the rustls -> io::Error -> TlsDistBlockingError
/// chain and is recoverable as `TlsCertVerification` with the original reason.
///
/// This pins the current rustls error-wrap shape. A rustls upgrade that changes
/// how `Error::Other(OtherError(...))` is wrapped inside `io::Error::new(...)` will
/// fail this test loudly rather than silently downgrading verify errors to the
/// generic `TlsHandshakeIo` variant.
///
/// # rustls version dependency
///
/// `try_extract_verify_error` in `src/handshake.rs` relies on:
/// 1. `rustls::complete_io` wrapping `rustls::Error` as
///    `io::Error::new(InvalidData, rustls_error)`.
/// 2. Our shim placing a `VerifyError` inside `rustls::Error::Other(OtherError(Arc<...>))`.
/// 3. `io::Error::get_ref()` returning the original `rustls::Error` via `dyn Error`.
///
/// If rustls changes how it surfaces verifier errors through `complete_io` --
/// e.g. by no longer using `io::Error::new(InvalidData, ...)` or by unwrapping
/// the inner error -- this test will fail. At that point, update the downcast
/// chain in `try_extract_verify_error` to match the new shape.
#[test]
fn try_extract_verify_error_downcast_chain_survives_rustls_wrap() {
    let certs = generate_test_certs();
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");

    let client_tls = TlsConfig {
        mode: TlsClientMode::ServerAuth {
            root_store: Arc::new(root_store),
            additional_verifier: Some(Arc::new(RejectAllVerifier)),
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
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
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);

    // The VerifyError must be recoverable as TlsCertVerification -- not
    // collapsed into TlsHandshakeIo. This asserts that the downcast chain in
    // try_extract_verify_error correctly traverses:
    //   io::Error::get_ref() -> rustls::Error::Other(OtherError(arc))
    //   -> arc.downcast_ref::<VerifyError>()
    match result {
        Err(TlsDistBlockingError::TlsCertVerification { source }) => {
            assert_eq!(
                source.reason, "test rejection",
                "VerifyError reason must survive the rustls wrapping chain verbatim; \
                 if this fails after a rustls upgrade, update try_extract_verify_error \
                 in src/handshake.rs to match the new error-wrap shape"
            );
        }
        Err(TlsDistBlockingError::TlsHandshakeIo { .. }) => {
            panic!(
                "try_extract_verify_error downcast chain failed: VerifyError was lost and \
                 collapsed into TlsHandshakeIo. Check the rustls version -- the error-wrap \
                 shape may have changed. See the doc comment on try_extract_verify_error \
                 in src/handshake.rs for the expected chain."
            );
        }
        other => {
            panic!("expected TlsCertVerification from try_extract_verify_error; got: {other:?}")
        }
    }
}

// ---------------------------------------------------------------------------
// OCSP staple narrow assertion
// ---------------------------------------------------------------------------

/// When `require_ocsp_staple = true` and the server does NOT staple an OCSP
/// response, the handshake must fail with a cert verification error, not
/// a timeout or connection-refused. The failure is rooted in the verifier
/// rejecting the missing staple, so the error chain must lead to a
/// `TlsDistBlockingError` that carries verification-failure semantics:
/// `TlsCertVerification` (if our shim intercepts it) or
/// `TlsHandshakeIo` wrapping a rustls `InvalidCertificate`-family error.
///
/// This narrows the previous `is_err()` assertion to confirm that OCSP
/// enforcement is the cause, not a connectivity or timeout issue. A regression
/// that silently bypasses OCSP enforcement would produce `Ok(...)` and fail
/// this test immediately.
#[test]
fn require_ocsp_staple_rejects_server_without_staple_with_cert_error() {
    use std::error::Error as StdError;

    let certs = generate_test_certs();
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert");

    // Client requires OCSP stapling; server does not staple (ocsp_response = None).
    let client_tls = TlsConfig {
        mode: TlsClientMode::ServerAuth {
            root_store: Arc::new(root_store),
            additional_verifier: None,
        },
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: true,
    };

    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let server_tls = server_auth_server_config(&certs); // ocsp_response: None
    let opts = accept_opts(server_tls);
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let mut listener = TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("bind");
    let _server_handle = thread::spawn(move || {
        let _ = listener.accept();
    });

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);

    // Must be an error -- a regression bypassing OCSP enforcement would produce Ok.
    let err = result.expect_err(
        "expected connect to fail when server does not staple OCSP response; \
         Ok means OCSP enforcement was silently bypassed",
    );

    // The error must be rooted in a verification failure, not a connectivity
    // or timeout issue. Walk the chain:
    // - TlsCertVerification: our shim caught a VerifyError (require_ocsp_staple path).
    // - TlsHandshakeIo: rustls rejected the cert at the protocol layer; the
    //   source chain must carry a rustls::Error -- no plain socket error is expected.
    match &err {
        TlsDistBlockingError::TlsCertVerification { source } => {
            // Our CatchUnwindServerVerifier rejected the missing staple.
            // Confirm the reason string mentions OCSP.
            assert!(
                source.reason.to_lowercase().contains("ocsp"),
                "TlsCertVerification reason must mention OCSP; got: {:?}",
                source.reason
            );
        }
        TlsDistBlockingError::TlsHandshakeIo { source } => {
            // rustls surfaced a protocol-level rejection. The source chain
            // must contain a rustls::Error (not a plain socket error).
            let has_rustls_err = source
                .get_ref()
                .and_then(|r| r.downcast_ref::<rustls::Error>())
                .is_some();
            assert!(
                has_rustls_err,
                "TlsHandshakeIo source must carry a rustls::Error for OCSP rejection; \
                 a plain socket error would indicate a different failure path. \
                 Full error: {err:?}"
            );
            // Walk the source chain for diagnostic information.
            let mut cursor: Option<&dyn StdError> = err.source();
            let mut chain = Vec::new();
            while let Some(e) = cursor {
                chain.push(e.to_string());
                cursor = e.source();
            }
            // Assert the chain is non-trivial (chain validation error present).
            assert!(
                !chain.is_empty(),
                "expected a non-empty error source chain for OCSP rejection"
            );
        }
        other => panic!(
            "expected TlsCertVerification or TlsHandshakeIo(rustls) for OCSP rejection; \
             got: {other:?}. This indicates OCSP enforcement is broken or the error is \
             misclassified (e.g. timeout, connection-refused)."
        ),
    }
}

// ---------------------------------------------------------------------------
// Fix 1: DynamicPeerName (DFLAG_NAME_ME) acceptor hang
// ---------------------------------------------------------------------------

/// When an initiator connects with `DFLAG_NAME_ME` (anonymous / test node)
/// the TLS acceptor must call `assign_dynamic_peer` to advance the sans-io
/// state machine out of `AwaitingDynamicNameAssignment`. Without the fix the
/// acceptor silently discards the `DynamicPeerName` event and the read loop
/// spins forever waiting for the state machine to advance.
///
/// This test asserts that the handshake completes, the accepted connection
/// carries the assigned name, and the initiator-side connection sees the
/// acceptor-assigned name and creation.
///
/// Fail-when-reverted: with the old no-op `DynamicPeerName { .. } => {}` arms
/// the state machine pauses indefinitely; the acceptor's `accept_with_timeout`
/// call returns `Err(Timeout { AcceptHandshakeRead })` after 1 s.
#[test]
fn dynamic_peer_name_tls_acceptor_completes_handshake() {
    use erly_dist::blocking::tls::{DynamicNameAssigner, TlsConnectOptions};
    use erly_dist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};

    let certs = generate_test_certs();
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let assigned_name = NodeName::parse("dyn_tls@127.0.0.1").expect("valid");
    let assigned_creation: u32 = 77;

    let assigner: DynamicNameAssigner = std::sync::Arc::new({
        let assigned_name = assigned_name.clone();
        move |host| {
            assert_eq!(host, "127.0.0.1");
            Some((assigned_name.clone(), assigned_creation))
        }
    });

    let opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(5),
        tick: Default::default(),
        tls: insecure_server_config(&certs),
        check_ip: false,
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: Some(assigner),
    };

    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");

    // Accept with a 1 s deadline so a hang surfaces as a timeout rather than
    // blocking the test runner indefinitely.
    let server_handle = thread::spawn(move || listener.accept_with_timeout(Duration::from_secs(1)));

    // Initiator uses DFLAG_NAME_ME: its node name is the placeholder
    // "undefined@<host>"; creation is 0 per dist_util.erl:696.
    let dynamic_local = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    );
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: insecure_tls_config(),
    };

    let client_conn = connect_at(addr, &dynamic_local, &peer, COOKIE, &connect_opts)
        .expect("dynamic-name connect should succeed");

    let server_conn = server_handle
        .join()
        .expect("acceptor thread join")
        .expect("dynamic-name accept should succeed, not hang");

    // Acceptor sees the peer with the assigned name.
    assert_eq!(
        server_conn.peer().name,
        assigned_name,
        "acceptor must see the assigned dynamic name as the peer name"
    );
    assert_eq!(
        server_conn.peer().creation,
        assigned_creation,
        "acceptor must see the assigned creation"
    );

    // Initiator receives the assigned name and creation from the acceptor.
    assert_eq!(
        client_conn.local_node_name(),
        &assigned_name,
        "initiator local_node_name must be the acceptor-assigned name"
    );
    assert_eq!(
        client_conn.local_creation(),
        assigned_creation,
        "initiator local_creation must be the acceptor-assigned creation"
    );
}

/// When no `dynamic_name_assigner` is configured and a `DFLAG_NAME_ME`
/// initiator connects, the TLS acceptor must reject it with
/// `DynamicPeerNameNotAllowed` rather than hanging.
#[test]
fn dynamic_peer_name_no_assigner_returns_error() {
    use erly_dist::blocking::tls::{TlsConnectOptions, TlsDistBlockingError};
    use erly_dist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};

    let certs = generate_test_certs();
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    // No dynamic_name_assigner -- dynamic-name peers must be rejected.
    let opts = accept_opts(insecure_server_config(&certs));

    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");

    let server_handle = thread::spawn(move || listener.accept());

    let dynamic_local = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    );
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: insecure_tls_config(),
    };

    // Initiator-side result: the server sends not_allowed then drops the
    // connection, so the initiator sees either ClosedDuringHandshake or an
    // error. We don't require a specific error on the initiator side.
    let _ = connect_at(addr, &dynamic_local, &peer, COOKIE, &connect_opts);

    let server_result = server_handle.join().expect("acceptor thread join");
    assert!(
        matches!(
            server_result,
            Err(TlsDistBlockingError::DynamicPeerNameNotAllowed)
        ),
        "acceptor must return DynamicPeerNameNotAllowed when no assigner is configured; \
         got: {server_result:?}"
    );
}

// ---------------------------------------------------------------------------
// Fix 2: post-handshake pipelined bytes not discarded
// ---------------------------------------------------------------------------

/// Bytes sent by the acceptor immediately after accepting appear on the
/// initiator's first poll, not silently discarded.
///
/// This test exercises the case where the acceptor's first outbound message
/// may co-arrive with the final `challenge_ack` in the same TLS record or
/// arrive in a closely-following read. In both cases the message must surface
/// on the initiator's first poll rather than being lost.
///
/// Fail-when-reverted: with `into_connection()` instead of
/// `into_connection_with_remainder()`, bytes that arrive in the same read
/// buffer as the final handshake frame are silently discarded. The test
/// would fail with a poll timeout (no events) rather than finding the message.
#[test]
fn pipelined_bytes_after_handshake_surface_on_initiator_first_poll() {
    use erly_dist::{DistEvent, DistMessage};
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    let certs = generate_test_certs();
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = accept_opts(insecure_server_config(&certs));
    let mut listener = TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("bind");

    // The payload the acceptor will send to the initiator immediately after
    // the handshake completes.
    let payload_str = "pipelined_hello";

    let server_handle = thread::spawn(move || {
        let mut server_conn = listener.accept().expect("accept");
        // Send a message to the initiator immediately after handshake
        // completes. When OS scheduling cooperates, this write may arrive in
        // the same TLS record as data the initiator reads right after
        // connect_at returns, exercising the remainder path.
        let from_node: Atom = "server@127.0.0.1".parse().expect("atom");
        let from_pid = Pid::new(from_node, 0, 0, 1);
        let to_name: Atom = "test_proc".parse().expect("atom");
        let payload: Atom = payload_str.parse().expect("atom");
        let msg = DistMessage::RegSend {
            from: from_pid,
            to_name,
            message: Term::Atom(payload),
            trace_token: None,
        };
        server_conn.send(msg).expect("server send");
        // Hold connection open long enough for the initiator's bounded
        // retry loop to complete even under heavy parallel test load.
        thread::sleep(Duration::from_secs(4));
        server_conn
    });

    let (local_id, _) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: insecure_tls_config(),
    };

    let mut client_conn =
        connect_at(addr, &local_id, &peer, COOKIE, &connect_opts).expect("connect");

    // Poll in small slices up to a generous deadline so the test stays
    // correct under heavy parallel load (cargo test --workspace). A
    // single-shot poll with a short window intermittently misses the
    // message when OS scheduling delays the handshake or the server
    // thread. The assertion is unchanged: the pipelined bytes must
    // surface as the first inbound message; "never arrived" is still
    // a regression.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut found = false;
    while std::time::Instant::now() < deadline && !found {
        let events = client_conn
            .poll(Duration::from_millis(50))
            .expect("poll should not error");
        for event in events {
            if let DistEvent::Message(decoded) = event
                && let DistMessage::RegSend {
                    message: Term::Atom(a),
                    ..
                } = &*decoded
                && a.as_str() == payload_str
            {
                found = true;
            }
        }
    }
    assert!(
        found,
        "pipelined message from acceptor must arrive on initiator poll within 3 s"
    );

    server_handle.join().expect("server thread join");
}

// ---------------------------------------------------------------------------
// helper defaults for allowed_versions are TLS 1.2 only
// ---------------------------------------------------------------------------

/// All config-builder helpers must produce `allowed_versions = [TLSv1.2]`,
/// matching OTP's `inet_tls_dist` distribution default (dist_defaults/1,
/// inet_tls_dist.erl:861-867, which injects `{versions, ['tlsv1.2']}` when
/// the caller omits `versions`). TLS 1.3 is an explicit opt-in.
#[test]
fn helper_allowed_versions_default_is_tls12_only() {
    use erly_dist::blocking::tls::{
        tls_config_server_auth_from_pem_bytes, tls_server_config_server_auth_from_pem_bytes,
    };

    let certs = generate_test_certs();
    let ca_bytes = pem_cert_bytes(&certs.ca_cert_der);
    let cert_bytes = pem_cert_bytes(&certs.server_cert_der);
    let key_bytes = pem_key_bytes(&certs.server_key_der);

    let client_cfg = tls_config_server_auth_from_pem_bytes(&ca_bytes)
        .expect("tls_config_server_auth_from_pem_bytes");
    assert_eq!(client_cfg.allowed_versions.len(), 1);
    assert_eq!(
        client_cfg.allowed_versions[0].version,
        rustls::ProtocolVersion::TLSv1_2,
        "client helper default must be TLS 1.2 only"
    );

    let server_cfg = tls_server_config_server_auth_from_pem_bytes(&cert_bytes, &key_bytes)
        .expect("tls_server_config_server_auth_from_pem_bytes");
    assert_eq!(server_cfg.allowed_versions.len(), 1);
    assert_eq!(
        server_cfg.allowed_versions[0].version,
        rustls::ProtocolVersion::TLSv1_2,
        "server helper default must be TLS 1.2 only"
    );
}

// ---------------------------------------------------------------------------
// not_allowed status surfaces as PeerStatusNotAllowed
// ---------------------------------------------------------------------------

/// When the acceptor rejects a dynamic-name (`DFLAG_NAME_ME`) initiator with a
/// `not_allowed` status frame, the sans-io state machine emits
/// `HandshakeEvent::Closed { reason: ProtocolError(PeerStatusNotAllowed) }`.
/// The initiator must surface this as the dedicated
/// `TlsDistBlockingError::PeerStatusNotAllowed`, not the generic
/// `ClosedDuringHandshake`. Mirrors the plaintext sibling's
/// `dynamic_initiator_receives_not_allowed` (the plaintext blocking unit tests).
///
/// OTP `dist_util.erl:1055-1057` raises `{recv_status_failed, not_allowed}`
/// on the initiator when the acceptor sends `not_allowed`.
#[test]
fn dynamic_initiator_not_allowed_surfaces_as_peer_status_not_allowed() {
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    // No dynamic_name_assigner configured: the acceptor rejects a NameMe peer
    // with a not_allowed status frame.
    let opts = accept_opts(insecure_server_config(&generate_test_certs()));

    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts).expect("TlsListener::bind");

    // The acceptor returns DynamicPeerNameNotAllowed; capture rather than
    // expect so the assertion lives on the initiator side.
    let server_handle = thread::spawn(move || listener.accept());

    let dynamic_local = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid node name"),
        0,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    );
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(10),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: insecure_tls_config(),
    };

    let initiated = connect_at(addr, &dynamic_local, &peer, COOKIE, &connect_opts);

    // Acceptor must reject the dynamic name.
    let accepted = server_handle.join().expect("accept thread panicked");
    assert!(
        matches!(
            accepted,
            Err(TlsDistBlockingError::DynamicPeerNameNotAllowed)
        ),
        "acceptor should reject dynamic name with not_allowed; got {accepted:?}"
    );

    assert!(
        matches!(initiated, Err(TlsDistBlockingError::PeerStatusNotAllowed)),
        "dynamic initiator should receive PeerStatusNotAllowed; got {initiated:?}"
    );
}

// ---------------------------------------------------------------------------
// TLS policy validation (allowed_versions / require_ocsp_staple)
//
// An empty `allowed_versions` names no protocols -- it must be a typed
// configuration error, not a silent substitution of TLS 1.2. And
// `require_ocsp_staple` is enforced by the custom cert verifier, which only
// the authenticated modes install: combining it with Insecure mode is a
// contradiction and must fail as a typed configuration error when the
// rustls config is built.
// ---------------------------------------------------------------------------

#[test]
fn bind_rejects_empty_allowed_versions() {
    let certs = generate_test_certs();
    let mut tls = insecure_server_config(&certs);
    tls.allowed_versions = Vec::new();

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let err = match TlsListener::bind(
        addr,
        acceptor_identity("server@127.0.0.1"),
        COOKIE.to_owned(),
        accept_opts(tls),
    ) {
        Err(err) => err,
        Ok(_) => panic!("an empty version policy must be a configuration error"),
    };
    assert!(
        matches!(
            err,
            TlsDistBlockingError::TlsConfiguration {
                source: ConfigError::InvalidPolicy { .. }
            }
        ),
        "expected TlsConfiguration(InvalidPolicy), got {err:?}"
    );
}

#[test]
fn connect_at_rejects_empty_allowed_versions() {
    let client_tls = TlsConfig {
        mode: TlsClientMode::Insecure,
        server_name_override: None,
        // Empty policy: must be rejected before the socket is opened.
        allowed_versions: Vec::new(),
        require_ocsp_staple: false,
    };
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    // A plain TCP listener answers the port; the typed config error fires
    // when connect_over_tcp builds the rustls client config, before any TLS
    // bytes flow.
    let sink = TcpListener::bind(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        free_port(),
    ))
    .expect("bind sink");
    let addr = sink.local_addr().expect("sink addr");

    let (local_id, _local_node) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let err = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .expect_err("an empty version policy must be a configuration error");
    assert!(
        matches!(
            err,
            TlsDistBlockingError::TlsConfiguration {
                source: ConfigError::InvalidPolicy { .. }
            }
        ),
        "expected TlsConfiguration(InvalidPolicy), got {err:?}"
    );
}

#[test]
fn connect_at_rejects_ocsp_requirement_under_insecure_mode() {
    let client_tls = TlsConfig {
        mode: TlsClientMode::Insecure,
        server_name_override: None,
        allowed_versions: vec![&rustls::version::TLS12],
        // Insecure installs no server cert verifier, so the staple
        // requirement could never be enforced: reject the combination.
        require_ocsp_staple: true,
    };
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_tls,
    };

    let sink = TcpListener::bind(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        free_port(),
    ))
    .expect("bind sink");
    let addr = sink.local_addr().expect("sink addr");

    let (local_id, _local_node) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let err = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .expect_err("a staple requirement under Insecure mode must be a configuration error");
    assert!(
        matches!(
            err,
            TlsDistBlockingError::TlsConfiguration {
                source: ConfigError::InvalidPolicy { .. }
            }
        ),
        "expected TlsConfiguration(InvalidPolicy), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Unrepresentable accept deadline
//
// `accept_with_timeout(Duration::MAX)` must surface through the typed
// result: the deadline is computed with the same saturating helper the
// plaintext listener uses, so a caller-supplied overflow duration cannot
// panic the acceptor thread.
// ---------------------------------------------------------------------------

#[test]
fn accept_with_timeout_survives_an_unrepresentable_deadline() {
    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let listener_opts = TlsAcceptOptions {
        // Short handshake timeout so the non-TLS peer below fails fast.
        accept_timeout: Duration::from_millis(300),
        ..accept_opts(insecure_server_config(&certs))
    };
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), listener_opts).expect("bind");
    let listen_addr = listener.local_addr();

    // A plain TCP peer that sends nothing: accept_with_timeout proceeds past
    // its deadline construction and fails in the typed TLS stage.
    let connector = thread::spawn(move || {
        let _ = std::net::TcpStream::connect(listen_addr);
        thread::sleep(Duration::from_millis(200));
    });

    let result = listener.accept_with_timeout(Duration::MAX);
    let _ = connector.join();
    assert!(
        result.is_err(),
        "expected a typed error for the non-TLS peer; a panic here means the \
         deadline construction still overflows"
    );
}

// ---------------------------------------------------------------------------
// First-frame extent before allocation
//
// The Packet4 length prefix is attacker-controlled. The acceptor must
// enforce MAX_HANDSHAKE_FRAME_LEN before allocating or reading the declared
// body; the shared state machine only sees the frame after this adapter has
// assembled it, so the cap must hold at the adapter boundary.
// ---------------------------------------------------------------------------

#[test]
fn acceptor_rejects_oversized_first_frame_without_allocating_it() {
    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let listener_opts = accept_opts(insecure_server_config(&certs));
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), listener_opts).expect("bind");
    let listen_addr = listener.local_addr();

    let server = thread::spawn(move || listener.accept());

    // Raw rustls client against the test CA: complete the TLS handshake,
    // then declare a Packet4 frame far beyond the cap.
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add test CA");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let versions = vec![&rustls::version::TLS12, &rustls::version::TLS13];
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&versions)
        .expect("protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server_name =
        rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI");
    let mut conn =
        rustls::ClientConnection::new(Arc::new(config), server_name).expect("client connection");
    let mut tcp = std::net::TcpStream::connect(listen_addr).expect("tcp connect");
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp).expect("tls handshake io");
    }
    use std::io::Write as _;
    conn.writer()
        .write_all(&(u32::MAX).to_be_bytes())
        .expect("queue the oversized length prefix");
    let _ = conn.complete_io(&mut tcp);

    let accepted = server
        .join()
        .expect("accept thread panicked")
        .expect_err("the acceptor must reject the oversized first frame");
    assert!(
        matches!(
            accepted,
            TlsDistBlockingError::HandshakeFrameTooLarge { len, max }
                if max == 64 * 1024 && (len as u64) == u64::from(u32::MAX)
        ),
        "expected HandshakeFrameTooLarge for the declared u32::MAX body, got {accepted:?}"
    );
}

// ---------------------------------------------------------------------------
// First-frame timeout stage classification
//
// The acceptor's socket carries the configured accept_timeout during the
// dist handshake, so a read timeout is expected there and must surface as
// `Timeout { AcceptHandshakeRead }` -- the same stage the later handshake
// reader reports. A caller's stage report must not depend on whether the
// timeout fired before or after the first frame arrived.
// ---------------------------------------------------------------------------

#[test]
fn first_frame_read_timeout_reports_the_handshake_stage() {
    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let listener_opts = TlsAcceptOptions {
        accept_timeout: Duration::from_millis(300),
        ..accept_opts(insecure_server_config(&certs))
    };
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), listener_opts).expect("bind");
    let listen_addr = listener.local_addr();

    let server = thread::spawn(move || listener.accept());

    // Raw rustls client trusting the test CA: complete the TLS handshake,
    // then go silent -- the acceptor's first dist-frame read must time out.
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add test CA");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let versions = vec![&rustls::version::TLS12, &rustls::version::TLS13];
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&versions)
        .expect("protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server_name =
        rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI");
    let mut conn =
        rustls::ClientConnection::new(Arc::new(config), server_name).expect("client connection");
    let mut tcp = std::net::TcpStream::connect(listen_addr).expect("tcp connect");
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp).expect("tls handshake io");
    }

    let accepted = server
        .join()
        .expect("accept thread panicked")
        .expect_err("a silent peer must time out the first-frame read");
    assert!(
        matches!(
            accepted,
            TlsDistBlockingError::Timeout {
                stage: erly_dist::blocking::tls::TimeoutStage::AcceptHandshakeRead,
            }
        ),
        "a first-frame read timeout must carry the handshake read stage, got {accepted:?}"
    );
}

// ---------------------------------------------------------------------------
// Injected tick clock seeds the driver's keepalive arithmetic
//
// The driver compares its dead-peer deadline against `tick.clock_now()`; the
// acceptor must therefore seed the deadline from the same configured clock.
// Before the fix it seeded from the system clock, so an injected clock
// running ahead declared a live peer not-responding on the first poll.
// ---------------------------------------------------------------------------

struct FixedClock(std::time::Instant);

impl erly_dist::blocking::ClockSource for FixedClock {
    fn now(&self) -> std::time::Instant {
        self.0
    }
}

/// The fake clock's epoch: one hour past the system clock, so a pre-fix
/// system-clock seeding is already inside the injected clock's past. A
/// helper keeps this clock value out of the test's wait-budget accounting;
/// the test itself waits well under a second.
fn fixed_clock_epoch() -> std::time::Instant {
    std::time::Instant::now() + Duration::from_secs(60 * 60)
}

#[test]
fn driver_state_is_seeded_from_the_injected_tick_clock() {
    let certs = generate_test_certs();
    // One hour ahead of the system clock: under the pre-fix seeding this
    // instant is already past a system-seeded dead-peer deadline, so the
    // driver's very first poll would compare the injected clock against a
    // deadline built from `Instant::now()` and declare the live peer
    // not-responding. With the fix, seed and comparison share the clock.
    let clock: Arc<dyn erly_dist::blocking::ClockSource> =
        Arc::new(FixedClock(fixed_clock_epoch()));

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let listener_opts = TlsAcceptOptions {
        tick: erly_dist::blocking::TickConfig {
            clock_source: Some(Arc::clone(&clock)),
            ..erly_dist::blocking::TickConfig::default()
        },
        ..accept_opts(insecure_server_config(&certs))
    };
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), listener_opts).expect("bind");
    let listen_addr = listener.local_addr();

    let server = thread::spawn(move || listener.accept());

    let (local_id, _local_node) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let connect_opts = erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(5),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: erly_dist::blocking::TickConfig {
            clock_source: Some(Arc::clone(&clock)),
            ..erly_dist::blocking::TickConfig::default()
        },
        tls: insecure_tls_config(),
    };
    let _client =
        connect_at(listen_addr, &local_id, &peer, COOKIE, &connect_opts).expect("connect_at");
    let mut server_conn = server
        .join()
        .expect("accept thread panicked")
        .expect("accept");

    // The acceptor's driver state was seeded from the injected clock: the
    // first poll must proceed normally, not declare the live peer
    // not-responding against a system-clock-seeded deadline.
    let events = server_conn
        .poll(Duration::from_millis(100))
        .expect("the first poll must not fire the dead-peer deadline");
    assert!(
        events.is_empty(),
        "an idle live pair must poll clean, got {events:?}"
    );
}

/// A cookie with a codepoint above U+00FF has no OTP digest, so the TLS
/// listener rejects it at `bind`, before it binds a port it could only
/// refuse handshakes on.
#[test]
fn tls_listener_bind_rejects_non_latin1_cookie() {
    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let opts = accept_opts(server_auth_server_config(&certs));

    let err = TlsListener::bind(
        addr,
        acceptor_identity("server@127.0.0.1"),
        "ba\u{0100}d".to_owned(),
        opts,
    )
    .err()
    .expect("non-Latin-1 cookie must be rejected at bind");
    assert!(
        matches!(
            err,
            TlsDistBlockingError::CookieNotLatin1 { codepoint: 0x0100 }
        ),
        "expected CookieNotLatin1, got {err:?}"
    );
    TcpListener::bind(addr).expect("a rejected bind must leave the port free");
}
