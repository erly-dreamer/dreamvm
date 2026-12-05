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
    connect_at, tls_config_server_auth_from_pem_bytes, tls_config_server_auth_from_pem_files,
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

    // Accept in a background thread, bounded so a wedged acceptor cannot hang
    // the suite; the join runs regardless of the client outcome so an acceptor
    // panic or timeout surfaces even when client setup failed first.
    let server_handle = thread::spawn(move || {
        listener
            .accept_with_timeout(Duration::from_secs(10))
            .expect("TlsListener::accept")
    });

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

    let client_result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);
    let server_conn = server_handle.join().expect("accept thread panicked");
    let client_conn = client_result.expect("connect_at");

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
    // The negotiated protocol version is reported.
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

    let result = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts);
    // The server rejects the certificate during the TLS handshake, so the
    // client must observe the server's fatal alert (a typed `Read` error
    // wrapping rustls's `AlertReceived`), never a TCP-level or dist-level
    // outcome.
    match result {
        Err(TlsDistBlockingError::Read { source }) => {
            let is_alert = source
                .get_ref()
                .and_then(|e| e.downcast_ref::<rustls::Error>())
                .is_some_and(|e| matches!(e, rustls::Error::AlertReceived(_)));
            assert!(
                is_alert,
                "expected the server's rejection as AlertReceived, got: {source}"
            );
        }
        other => panic!("expected the server's cert rejection as a TLS alert, got: {other:?}"),
    }

    // The acceptor side carries the trust-store decision itself: its
    // `TlsHandshakeIo` source must be rustls's `InvalidCertificate` with the
    // `UnknownIssuer` reason, proving the rogue chain was rejected by chain
    // validation, not by a generic handshake failure.
    let server_err = server_handle
        .join()
        .expect("acceptor thread must not panic")
        .expect_err("acceptor must reject the rogue client cert");
    let TlsDistBlockingError::TlsHandshakeIo { source } = &server_err else {
        panic!("expected TlsHandshakeIo on the acceptor, got: {server_err:?}");
    };
    let rustls_err = source
        .get_ref()
        .and_then(|e| e.downcast_ref::<rustls::Error>())
        .expect("TlsHandshakeIo source must wrap a rustls error");
    assert!(
        matches!(
            rustls_err,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)
        ),
        "expected InvalidCertificate(UnknownIssuer), got: {rustls_err:?}"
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

    // The server rejects the client cert and alerts, so the client must
    // observe the fatal alert as a typed `Read` error wrapping rustls's
    // `AlertReceived`. The typed rejection this fixture pins is the
    // acceptor's below.
    match connect_at(addr, &local_id, &peer, COOKIE, &connect_opts) {
        Err(TlsDistBlockingError::Read { source }) => {
            let is_alert = source
                .get_ref()
                .and_then(|e| e.downcast_ref::<rustls::Error>())
                .is_some_and(|e| matches!(e, rustls::Error::AlertReceived(_)));
            assert!(
                is_alert,
                "expected the server's rejection as AlertReceived, got: {source}"
            );
        }
        other => panic!(
            "client handshake must observe the server's rejection as a TLS alert; got {other:?}"
        ),
    }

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
    let s = err.to_string();
    assert!(s.contains("TCP bind"));
    // The caller-facing bind target must appear so an operator can see
    // which address failed.
    assert!(s.contains(&addr.to_string()));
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
    let s = err.to_string();
    assert!(s.contains("dist version 5"));
    assert!(
        s.contains("dist version 6"),
        "Display must state the required protocol version: {s}"
    );
    assert!(
        !s.contains("v0.1"),
        "Display must not carry a milestone label: {s}"
    );
    let err2 = TlsDistBlockingError::PeerVersionTooOld {
        peer_supports: None,
    };
    let s2 = err2.to_string();
    assert!(s2.contains("legacy"));
    assert!(
        !s2.contains("v0.1"),
        "Display must not carry a milestone label: {s2}"
    );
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

/// Mixed missing mask: the peer strips a NAMED mandatory flag (`UnlinkId`)
/// and an unnamed legacy mandatory flag (`ExtendedReferences`, with the
/// digest shorthand cleared so expansion cannot recover it). The typed error
/// must carry BOTH bits, which only the canonical full-mask failure covers.
///
/// Fail-when-reverted: a mask built from the named events alone reports only
/// `UnlinkId`.
#[test]
fn initiator_reports_mixed_named_and_legacy_missing_mask() {
    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let acceptor_flags = DFlags::default()
        .clear(DFlag::Mandatory25Digest)
        .clear(DFlag::ExtendedReferences)
        .clear(DFlag::UnlinkId);
    let acceptor_id = HandshakeIdentity::new(
        NodeName::parse("server@127.0.0.1").expect("valid node name"),
        1,
        HandshakeRole::Acceptor,
        acceptor_flags,
    );
    let mut listener = TlsListener::bind(
        addr,
        acceptor_id,
        COOKIE.to_owned(),
        accept_opts(insecure_server_config(&certs)),
    )
    .expect("TlsListener::bind");
    let server_handle = thread::spawn(move || listener.accept());

    let (local_id, _local_node) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let err = connect_at(addr, &local_id, &peer, COOKIE, &insecure_connect_opts(addr))
        .expect_err("peer missing mandatory flags must be rejected");
    let missing = match err {
        TlsDistBlockingError::MissingMandatoryFlags { missing } => missing,
        other => panic!("expected MissingMandatoryFlags, got: {other}"),
    };
    assert_eq!(
        missing.bits(),
        DFlag::UnlinkId.bits() | DFlag::ExtendedReferences.bits(),
        "the named and the legacy unnamed missing bit must both be reported; \
         got missing={:#x}",
        missing.bits()
    );
    let _ = server_handle.join();
}

/// The acceptor side of the mixed mask: the initiator strips `UnlinkId`
/// (named) plus `ExtendedReferences` and the digest shorthand (unnamed
/// legacy), and the acceptor's typed error must carry both bits.
#[test]
fn acceptor_reports_mixed_named_and_legacy_missing_mask() {
    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let mut listener = TlsListener::bind(
        addr,
        acceptor_id,
        COOKIE.to_owned(),
        accept_opts(insecure_server_config(&certs)),
    )
    .expect("TlsListener::bind");
    let server_handle = thread::spawn(move || listener.accept());

    let node = NodeName::parse("client@127.0.0.1").expect("valid node name");
    let initiator_flags = DFlags::default()
        .clear(DFlag::Mandatory25Digest)
        .clear(DFlag::ExtendedReferences)
        .clear(DFlag::UnlinkId);
    let local_id = HandshakeIdentity::new(node, 1, HandshakeRole::Initiator, initiator_flags);
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    // The client outcome is not the contract here; the acceptor's typed
    // result pins the mask.
    let _ = connect_at(addr, &local_id, &peer, COOKIE, &insecure_connect_opts(addr));

    let server_err = server_handle
        .join()
        .expect("accept thread panicked")
        .expect_err("missing mandatory flags must be rejected");
    match server_err {
        TlsDistBlockingError::MissingMandatoryFlags { missing } => {
            assert_eq!(
                missing.bits(),
                DFlag::UnlinkId.bits() | DFlag::ExtendedReferences.bits(),
                "the named and the legacy unnamed missing bit must both be reported; \
                 got missing={:#x}",
                missing.bits()
            );
        }
        other => panic!("expected MissingMandatoryFlags, got: {other}"),
    }
}

/// The 1 ms computed-cadence floor also applies on the TLS admission routes:
/// `TlsListener::bind` validates the tick config before building the TLS
/// configuration or binding the socket. The 3 ms net_ticktime at the default
/// intensity of four computes a 750 us cadence, which a validator that only
/// rejects exact zero would accept.
#[test]
fn tls_bind_rejects_a_sub_millisecond_tick_interval() {
    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(5),
        tick: erly_dist::blocking::TickConfig {
            net_ticktime: Duration::from_millis(3),
            ..Default::default()
        },
        tls: insecure_server_config(&certs),
        check_ip: false,
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    };
    let err = TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), opts)
        .err()
        .expect("a sub-millisecond tick interval must fail the TLS bind");
    assert!(
        matches!(err, TlsDistBlockingError::InvalidTickConfig { .. }),
        "expected InvalidTickConfig, got: {err}"
    );
}

/// A zero write watermark must fail the TLS admission routes: the driver's
/// send gate refuses on an empty buffer when the watermark is zero, so no
/// message could ever be queued. `connect_at` validates before dialling and
/// `TlsListener::bind` validates before binding, so neither case needs a
/// peer.
#[test]
fn tls_admission_rejects_a_zero_write_watermark() {
    let certs = generate_test_certs();

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let (local_id, _local_node) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");
    let mut connect_opts = insecure_connect_opts(addr);
    connect_opts.tick.max_pending_writes_bytes = 0;
    let err = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .expect_err("a zero write watermark must fail the TLS connect");
    assert!(
        matches!(err, TlsDistBlockingError::InvalidTickConfig { .. }),
        "expected InvalidTickConfig, got: {err}"
    );

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(5),
        tick: erly_dist::blocking::TickConfig {
            max_pending_writes_bytes: 0,
            ..Default::default()
        },
        tls: insecure_server_config(&certs),
        check_ip: false,
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    };
    let err = match TlsListener::bind(bind_addr, acceptor_id, COOKIE.to_owned(), opts) {
        Err(err) => err,
        Ok(_) => panic!("a zero write watermark must fail the TLS bind"),
    };
    assert!(
        matches!(err, TlsDistBlockingError::InvalidTickConfig { .. }),
        "expected InvalidTickConfig, got: {err}"
    );
}

/// Connect options with an insecure client posture pointed at `addr`.
fn insecure_connect_opts(addr: SocketAddr) -> erly_dist::blocking::tls::TlsConnectOptions {
    erly_dist::blocking::tls::TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(10),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(addr.ip()),
        tick: Default::default(),
        tls: insecure_tls_config(),
    }
}

/// The blocking TLS initiator reports the full missing mask when the peer's
/// send_challenge strips several mandatory flags (OTP `check_mandatory/3`).
///
/// Fail-when-reverted: reporting only the first named `MissingMandatoryFlag`
/// event loses the second stripped flag (`V4Nc`).
#[test]
fn initiator_reports_full_missing_mandatory_flag_set() {
    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    // UnlinkId and V4Nc are outside the OTP-25 expand_mandatory_25_flag
    // expansion set, so clearing them keeps them absent even though
    // Mandatory25Digest is set; both must appear in the reported set.
    let acceptor_flags = DFlags::default().clear(DFlag::UnlinkId).clear(DFlag::V4Nc);
    let acceptor_id = HandshakeIdentity::new(
        NodeName::parse("server@127.0.0.1").expect("valid node name"),
        1,
        HandshakeRole::Acceptor,
        acceptor_flags,
    );
    let mut listener = TlsListener::bind(
        addr,
        acceptor_id,
        COOKIE.to_owned(),
        accept_opts(insecure_server_config(&certs)),
    )
    .expect("TlsListener::bind");
    let server_handle = thread::spawn(move || listener.accept());

    let (local_id, _local_node) = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let err = connect_at(addr, &local_id, &peer, COOKIE, &insecure_connect_opts(addr))
        .expect_err("peer missing mandatory flags must be rejected");

    let missing = match err {
        TlsDistBlockingError::MissingMandatoryFlags { missing } => missing,
        other => panic!("expected MissingMandatoryFlags, got: {other}"),
    };
    assert_eq!(
        missing.bits(),
        DFlag::UnlinkId.bits() | DFlag::V4Nc.bits(),
        "exactly the two stripped mandatory flags must be reported; got missing={:#x}",
        missing.bits()
    );
    // The acceptor side fails on its own; join so no thread outlives the test.
    let _ = server_handle.join();
}

/// The blocking TLS acceptor reports the full missing mask when the
/// initiator's send_name strips several mandatory flags.
///
/// Fail-when-reverted: reporting only the first named `MissingMandatoryFlag`
/// event loses the second stripped flag (`V4Nc`).
#[test]
fn acceptor_reports_full_missing_mandatory_flag_set() {
    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let mut listener = TlsListener::bind(
        addr,
        acceptor_id,
        COOKIE.to_owned(),
        accept_opts(insecure_server_config(&certs)),
    )
    .expect("TlsListener::bind");
    let server_handle = thread::spawn(move || listener.accept());

    let node = NodeName::parse("client@127.0.0.1").expect("valid node name");
    let initiator_flags = DFlags::default().clear(DFlag::UnlinkId).clear(DFlag::V4Nc);
    let local_id = HandshakeIdentity::new(node, 1, HandshakeRole::Initiator, initiator_flags);
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    // The client outcome is not the contract here: the acceptor may reject
    // with a status the client maps to PeerStatusNotAllowed, or the abort
    // simply closes the socket. The accumulation is pinned on the acceptor's
    // own typed result.
    let _ = connect_at(addr, &local_id, &peer, COOKIE, &insecure_connect_opts(addr));

    let server_err = server_handle
        .join()
        .expect("accept thread panicked")
        .expect_err("missing mandatory flags must be rejected");
    match server_err {
        TlsDistBlockingError::MissingMandatoryFlags { missing } => {
            assert_eq!(
                missing.bits(),
                DFlag::UnlinkId.bits() | DFlag::V4Nc.bits(),
                "exactly the two stripped mandatory flags must be reported; got missing={:#x}",
                missing.bits()
            );
        }
        other => panic!("expected MissingMandatoryFlags, got: {other}"),
    }
}

#[test]
fn error_display_write_buffer_full() {
    let err = TlsDistBlockingError::WriteBufferFull {
        pending_bytes: 1024,
    };
    // The display must be exactly the cause-free pending count: a write
    // buffer is refused at the watermark cap, and on the tokio tier also
    // while a prepared write is outstanding, so no cause claim is truthful
    // for every refusal site.
    assert_eq!(
        err.to_string(),
        "write buffer full: 1024 bytes pending",
        "display must report only the pending count"
    );
}

#[test]
fn error_display_cert_verification_states_the_phase_once() {
    let err = TlsDistBlockingError::TlsCertVerification {
        source: VerifyError::new("certificate expired"),
    };
    let s = err.to_string();
    assert!(s.contains("certificate expired"), "display: {s}");
    // The inner VerifyError also renders "cert verification failed"; the
    // wrapper must not repeat the phase alongside it.
    assert_eq!(
        s.matches("verification").count(),
        1,
        "verification phase must appear exactly once: {s}"
    );
    // The typed source stays reachable for callers that need it.
    assert!(
        std::error::Error::source(&err).is_some(),
        "TlsCertVerification must keep the typed VerifyError source"
    );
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
fn config_error_invalid_pem_reports_parser_cause_from_loaders() {
    // Unterminated CERTIFICATE section: the PEM parser fails with a typed
    // error that the CA loaders must preserve, not flatten to a string.
    let garbage = b"-----BEGIN CERTIFICATE-----\nAAAA\n";

    // Blocking CA file loader: path and typed cause survive.
    let tmp = tempfile::tempdir().expect("fixture tmp dir");
    let ca_path = tmp.path().join("ca.pem");
    std::fs::write(&ca_path, garbage).expect("write unterminated pem");

    let err = tls_config_server_auth_from_pem_files(&ca_path)
        .expect_err("unterminated PEM must fail the CA file loader");
    let ConfigError::InvalidPem { path, .. } = &err else {
        panic!("expected InvalidPem, got: {err:?}");
    };
    assert!(err.to_string().contains("invalid PEM"));
    assert_eq!(path, &ca_path, "InvalidPem must carry the CA path");
    let source = std::error::Error::source(&err)
        .expect("InvalidPem must expose a source")
        .downcast_ref::<rustls::pki_types::pem::Error>()
        .expect("source must downcast to the typed PEM parser error");
    assert!(
        matches!(
            source,
            rustls::pki_types::pem::Error::MissingSectionEnd { .. }
        ),
        "unterminated section must surface as MissingSectionEnd, got: {source:?}"
    );

    // Blocking in-memory CA loader: label and typed cause survive.
    let err = tls_config_server_auth_from_pem_bytes(garbage)
        .expect_err("unterminated PEM bytes must fail the CA byte loader");
    let ConfigError::InvalidPemBytes { label, .. } = &err else {
        panic!("expected InvalidPemBytes, got: {err:?}");
    };
    assert_eq!(*label, "ca");
    assert!(
        std::error::Error::source(&err)
            .expect("InvalidPemBytes must expose a source")
            .downcast_ref::<rustls::pki_types::pem::Error>()
            .is_some(),
        "source must downcast to the typed PEM parser error"
    );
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
    // An absent child of a `TempDir` the fixture owns: the path is
    // guaranteed not to exist, and the error must carry that path back to
    // the caller with the exact `NotFound` kind, so a stray file (or a
    // directory) at that path cannot pass this test.
    let tmp = tempfile::tempdir().expect("fixture tmp dir");
    let absent = tmp.path().join("absent_ca.pem");
    let result = tls_config_server_auth_from_pem_files(&absent);
    let Err(ConfigError::Io { path, source }) = &result else {
        panic!("expected ConfigError::Io, got: {result:?}");
    };
    assert_eq!(path, &absent, "Io must carry the absent path");
    assert_eq!(
        source.kind(),
        std::io::ErrorKind::NotFound,
        "the absent CA file must surface as NotFound, got: {source}"
    );
}

#[test]
fn tls_config_server_auth_from_pem_files_builds_server_auth_config() {
    use erly_dist::blocking::tls::tls_config_server_auth_from_pem_files;
    let certs = generate_test_certs();
    let tmp = tempfile::tempdir().expect("fixture tmp dir");
    let ca_path = tmp.path().join("ca.pem");
    write_pem_cert(&ca_path, &certs.ca_cert_der);

    let result = tls_config_server_auth_from_pem_files(&ca_path);
    assert!(result.is_ok(), "expected Ok from server_auth helper");
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsClientMode::ServerAuth { .. }),
        "expected ServerAuth mode"
    );
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
    assert!(cfg.server_name_override.is_none());
}

#[test]
fn tls_config_mutual_auth_from_pem_files_builds_mutual_auth_config() {
    use erly_dist::blocking::tls::tls_config_mutual_auth_from_pem_files;
    let certs = generate_test_certs();
    let tmp = tempfile::tempdir().expect("fixture tmp dir");
    let ca_path = tmp.path().join("ca.pem");
    let cert_path = tmp.path().join("client.pem");
    let key_path = tmp.path().join("client.key");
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
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
    assert!(cfg.server_name_override.is_none());
}

#[test]
fn tls_server_config_server_auth_from_pem_files_builds_server_auth_config() {
    use erly_dist::blocking::tls::tls_server_config_server_auth_from_pem_files;
    let certs = generate_test_certs();
    let tmp = tempfile::tempdir().expect("fixture tmp dir");
    let cert_path = tmp.path().join("server.pem");
    let key_path = tmp.path().join("server.key");
    write_pem_cert(&cert_path, &certs.server_cert_der);
    write_pem_key(&key_path, &certs.server_key_der);

    let result = tls_server_config_server_auth_from_pem_files(&cert_path, &key_path);
    assert!(result.is_ok(), "expected Ok from server server_auth helper");
    let cfg = result.unwrap();
    assert!(
        matches!(cfg.mode, TlsServerMode::ServerAuth),
        "expected ServerAuth mode"
    );
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
}

#[test]
fn tls_server_config_mutual_auth_from_pem_files_builds_mutual_auth_config() {
    use erly_dist::blocking::tls::tls_server_config_mutual_auth_from_pem_files;
    let certs = generate_test_certs();
    let tmp = tempfile::tempdir().expect("fixture tmp dir");
    let ca_path = tmp.path().join("ca.pem");
    let cert_path = tmp.path().join("server.pem");
    let key_path = tmp.path().join("server.key");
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
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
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
    match &cfg.mode {
        TlsClientMode::ServerAuth {
            root_store,
            additional_verifier,
        } => {
            assert_eq!(
                root_store.roots.len(),
                1,
                "one trust anchor from the CA PEM"
            );
            assert!(additional_verifier.is_none());
        }
        _ => panic!("expected ServerAuth mode"),
    }
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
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
    match &cfg.mode {
        TlsClientMode::MutualAuth {
            root_store,
            client_cert_chain,
            additional_verifier,
            ..
        } => {
            assert_eq!(
                root_store.roots.len(),
                1,
                "one trust anchor from the CA PEM"
            );
            assert_eq!(
                client_cert_chain.as_slice(),
                [CertificateDer::from(certs.client_cert_der.clone())]
            );
            assert!(additional_verifier.is_none());
        }
        _ => panic!("expected MutualAuth mode"),
    }
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
    assert!(cfg.server_name_override.is_none());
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
    assert_eq!(
        cfg.server_cert_chain.as_slice(),
        [CertificateDer::from(certs.server_cert_der.clone())]
    );
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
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
    match &cfg.mode {
        TlsServerMode::MutualAuth {
            client_cert_store, ..
        } => assert_eq!(
            client_cert_store.roots.len(),
            1,
            "one client trust anchor from the CA PEM"
        ),
        _ => panic!("expected MutualAuth mode"),
    }
    assert_eq!(
        cfg.server_cert_chain.as_slice(),
        [CertificateDer::from(certs.server_cert_der.clone())]
    );
    assert_eq!(
        cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    );
    assert!(cfg.ocsp_response.is_none());
}

/// One client and one server bytes helper produce configs that work in a real
/// in-process server-auth TLS handshake.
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
    let tmp = tempfile::tempdir().expect("fixture tmp dir");
    let cert_path = tmp.path().join("server.pem");
    let key_path = tmp.path().join("server.key");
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

// ---------------------------------------------------------------------------
// Dist-framing sans-io round trip
// ---------------------------------------------------------------------------

/// Exercise the sans-io dist-framing layer that both the plaintext and TLS
/// adapters drive. Two shared `Connection` codecs exchange bytes directly:
/// no TLS record I/O is involved, so this is not a cross-adapter wire
/// comparison. It confirms the codec round-trips a whole `RegSend` envelope,
/// the framing the TLS adapter relies on being transport-agnostic.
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

    let encoded = conn_a.send(msg.clone()).expect("encode");

    // Feed into the peer side and verify the whole envelope decodes.
    let events = conn_b.feed_bytes(&encoded);
    assert_eq!(events.len(), 1, "expected exactly one event: {events:?}");
    match &events[0] {
        DistEvent::Message(decoded) => assert_eq!(**decoded, msg),
        other => panic!("expected a decoded message, got {other:?}"),
    }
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

    let encoded = conn_a.send(msg.clone()).expect("encode");
    let events = conn_b.feed_bytes(&encoded);
    assert_eq!(events.len(), 1, "expected exactly one event: {events:?}");
    match &events[0] {
        DistEvent::Message(decoded) => assert_eq!(**decoded, msg),
        other => panic!("expected a decoded message, got {other:?}"),
    }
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
    let (client_conn, server_conn) =
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs));

    let client = client_conn.stats();
    let server = server_conn.stats();

    // Both ends of one connection report the same negotiated parameters.
    assert_eq!(client.tls_version, server.tls_version);
    assert_eq!(client.cipher_suite.suite(), server.cipher_suite.suite());

    // The version is one the configs allow, and the suite belongs to it.
    assert!(
        client.tls_version == rustls::ProtocolVersion::TLSv1_3
            || client.tls_version == rustls::ProtocolVersion::TLSv1_2,
        "unexpected negotiated version {:?}",
        client.tls_version
    );
    assert_eq!(client.cipher_suite.version().version, client.tls_version);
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

    // Nothing listens on `addr`: validation must fail before any dial, or the
    // error would be a connection failure instead.
    let result = connect_at(addr, &local_id, &peer, COOKIE, &opts);
    match result {
        Err(TlsDistBlockingError::InvalidTickConfig { reason }) => {
            assert_eq!(reason, "tick_intensity must be in 4..=1000");
        }
        other => panic!("expected InvalidTickConfig for tick_intensity, got {other:?}"),
    }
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
    // receive window closes and our queue starts growing. `send` refusing
    // with `WriteBufferFull` is the signal that the queue has reached the cap;
    // any other error is a failure of the fixture, not backpressure.
    let mut filled = false;
    for _ in 0..512 {
        match client_conn.send(make_msg()) {
            Ok(()) => {}
            Err(TlsDistBlockingError::WriteBufferFull { .. }) => {
                filled = true;
                break;
            }
            Err(other) => panic!("priming send failed with {other:?}, not WriteBufferFull"),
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
        // `send_blocking` treats a full buffer as backpressure and never
        // returns `WriteBufferFull`, so the deadline is the only valid outcome.
        other => panic!("expected Timeout(Write), got: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// graceful close / close_notify drain
// ---------------------------------------------------------------------------

/// Both ends of a clean in-process pair `close()` concurrently and both
/// closes succeed within one shared deadline.
///
/// A close that blocks (for example in the `close_notify` drain) fails the
/// bounded wait instead of hanging the test. The deadline is a few seconds, a
/// hang detector rather than a latency budget, because the host may be loaded.
#[test]
fn concurrent_close_succeeds_on_both_sides_within_deadline() {
    let certs = generate_test_certs();
    let (client_conn, server_conn) =
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs));

    // Both sides close concurrently (each drains the other's close_notify), so
    // each close runs on its own thread. Results come back over a channel and
    // are awaited against one shared deadline: a hung close fails the test
    // instead of blocking a join forever.
    let (tx, rx) = std::sync::mpsc::channel();
    let tx_server = tx.clone();
    thread::spawn(move || {
        let _ = tx_server.send(("server", server_conn.close()));
    });
    thread::spawn(move || {
        let _ = tx.send(("client", client_conn.close()));
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    for _ in 0..2 {
        let (side, result) = rx
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .expect("both closes must complete before the shared deadline");
        assert!(
            result.is_ok(),
            "{side} close on a clean in-process pair must succeed: {result:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// check_ip subnet filter
// ---------------------------------------------------------------------------

/// When `check_ip = true` and the connecting peer is on the same subnet as
/// the listener (loopback to loopback), the accept succeeds.
///
/// This pins same-subnet acceptance with the option enabled on both ends. It
/// does not show that the filter was consulted: a rejected peer would need a
/// non-loopback address that this in-process harness cannot provide.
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
/// the blocking TLS connect tests.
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
    let wait = Duration::from_millis(50);
    let start = std::time::Instant::now();
    match listener.accept_with_timeout(wait) {
        Err(TlsDistBlockingError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        }) => {}
        other => panic!("expected Timeout(AcceptHandshakeRead), got: {other:?}"),
    }
    // The accept wait never returns before its deadline (a guaranteed lower
    // bound), and it honours the 50 ms request rather than the configured
    // 10 s accept timeout; the 5 s upper bound leaves load headroom.
    let elapsed = start.elapsed();
    assert!(
        elapsed >= wait,
        "accept returned after {elapsed:?}, before the {wait:?} deadline"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "accept_with_timeout({wait:?}) took {elapsed:?}; it must not wait for the configured accept timeout"
    );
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

/// When initiator and acceptor use different cookies, the acceptor must fail
/// with `TlsDistBlockingError::AuthFailed { stage: ChallengeReply }` and the
/// initiator must see the dropped connection. The TLS handshake completes
/// normally (cookies are not TLS-visible); the mismatch is detected during the
/// Erlang distribution handshake.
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

    // The acceptor uses a different cookie than the initiator.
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

    // The acceptor detects the bad digest in the challenge_reply stage and
    // drops the socket without a TLS close_notify, so the initiator, still
    // waiting for the challenge_ack, sees an unexpected EOF on its read. The
    // initiator never receives an ack to reject, so `AuthFailed` is not an
    // initiator outcome here.
    match &result {
        Err(TlsDistBlockingError::Read { source })
            if source.kind() == std::io::ErrorKind::UnexpectedEof => {}
        other => panic!("expected Read {{ UnexpectedEof }} on cookie mismatch; got: {other:?}"),
    }

    let server_result = server_handle.join().expect("server thread panicked");
    assert!(
        matches!(
            server_result,
            Err(TlsDistBlockingError::AuthFailed {
                stage: erly_dist::blocking::tls::AuthStage::ChallengeReply
            })
        ),
        "acceptor must reject the digest at the challenge_reply stage; got: {server_result:?}"
    );
}

// ---------------------------------------------------------------------------
// Peer disconnect mid-TLS-handshake test
// ---------------------------------------------------------------------------

/// When the peer closes the TCP socket immediately after accepting it (before
/// the TLS handshake completes), the initiator must receive
/// `TlsHandshakeIo` whose I/O source is an unexpected EOF (TCP FIN) or a
/// connection reset (TCP RST), depending on how the OS reports the close.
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
    let drop_handle = thread::spawn(move || {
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

    // The initiator must see a typed error -- not Ok, not a panic. The dist
    // layer is never reached, so the error is the TLS handshake's own I/O
    // failure.
    match &result {
        Err(TlsDistBlockingError::TlsHandshakeIo { source })
            if matches!(
                source.kind(),
                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
            ) => {}
        other => panic!(
            "expected TlsHandshakeIo with UnexpectedEof or ConnectionReset when peer drops \
             mid-TLS; got: {other:?}"
        ),
    }
    drop_handle.join().expect("drop thread panicked");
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
/// `try_extract_verify_error` in `src/blocking/tls/handshake.rs` relies on:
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
                 in src/blocking/tls/handshake.rs to match the new error-wrap shape"
            );
        }
        Err(TlsDistBlockingError::TlsHandshakeIo { .. }) => {
            panic!(
                "try_extract_verify_error downcast chain failed: VerifyError was lost and \
                 collapsed into TlsHandshakeIo. Check the rustls version -- the error-wrap \
                 shape may have changed. See the doc comment on try_extract_verify_error \
                 in src/blocking/tls/handshake.rs for the expected chain."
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
/// response, the handshake fails with `TlsHandshakeIo` carrying the
/// verifier's typed rejection (`rustls::Error::General` naming the missing
/// staple), not a timeout or connection-refused. A regression that silently
/// bypasses OCSP enforcement would produce `Ok(...)`.
#[test]
fn require_ocsp_staple_rejects_server_without_staple_with_cert_error() {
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
    let server_handle = thread::spawn(move || listener.accept_with_timeout(Duration::from_secs(5)));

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

    // The verifier shim rejects the missing staple with a rustls general
    // error, which the handshake driver surfaces as `TlsHandshakeIo`; a
    // connectivity or timeout failure would carry a different source.
    match &err {
        TlsDistBlockingError::TlsHandshakeIo { source } => {
            let rustls_err = source
                .get_ref()
                .and_then(|r| r.downcast_ref::<rustls::Error>())
                .unwrap_or_else(|| panic!("source must carry a rustls::Error; got {source:?}"));
            assert_eq!(
                rustls_err,
                &rustls::Error::General(
                    "server did not staple an OCSP response (require_ocsp_staple = true)"
                        .to_owned()
                )
            );
        }
        other => panic!("expected TlsHandshakeIo carrying the OCSP rejection; got: {other:?}"),
    }

    // The server worker must finish without panicking, and since the client
    // aborted the handshake its accept cannot have succeeded.
    let server_result = server_handle.join().expect("server worker must not panic");
    assert!(
        server_result.is_err(),
        "the server's accept cannot succeed after the client rejected its certificate"
    );
}

// ---------------------------------------------------------------------------
// DynamicPeerName (DFLAG_NAME_ME) acceptor hang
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
/// the state machine pauses indefinitely; the acceptor's handshake read times
/// out after `accept_timeout` (5 s) and `accept_with_timeout` returns an error.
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

    // The 1 s deadline bounds only the wait for the TCP connection to arrive
    // (the loopback connect below lands well inside it); the TLS and dist
    // handshakes that follow run under `accept_timeout` (5 s), so a hang in
    // the dynamic-name step surfaces as that handshake timeout.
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

// ---------------------------------------------------------------------------
// Post-handshake pipelined bytes are not discarded
// ---------------------------------------------------------------------------

/// A tick the acceptor writes in the same TLS record as the final
/// `challenge_ack` is not lost: it is accounted before the first poll.
///
/// The scripted acceptor coalesces the ack and a 4-byte tick into one
/// `write_all`, so the initiator's handshake read returns both and the tick
/// is the handshake remainder.
///
/// Fail-when-reverted: with `into_connection()` instead of
/// `into_connection_with_remainder()` (or without feeding the remainder),
/// the tick is discarded and `ticks_received` stays 0.
#[test]
fn tick_in_the_ack_record_is_accounted_before_the_first_poll() {
    let certs = generate_test_certs();
    let server_config = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(certs.server_cert_der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certs.server_key_der.clone())),
        )
        .expect("server config"),
    );

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    // The initiator signals once it has checked the count, so the acceptor
    // keeps its end open exactly as long as needed.
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let server_handle = thread::spawn(move || {
        let (tcp, _) = listener.accept().expect("accept");
        tcp.set_read_timeout(Some(Duration::from_secs(10)))
            .expect("set read timeout");
        tcp.set_write_timeout(Some(Duration::from_secs(10)))
            .expect("set write timeout");
        let server = rustls::ServerConnection::new(server_config).expect("server connection");
        let mut tls = rustls::StreamOwned::new(server, tcp);
        // challenge_ack and one tick (an empty frame) in a single record.
        super::blocking_unit::do_harness_handshake_over(
            &mut tls,
            4,
            COOKIE,
            "client@127.0.0.1",
            "server@127.0.0.1",
            &[0; 4],
        );
        let _ = done_rx.recv_timeout(Duration::from_secs(30));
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

    let client_conn = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts).expect("connect");
    let ticks = client_conn.stats().inner.ticks_received;
    let _ = done_tx.send(());
    server_handle.join().expect("server thread join");
    assert_eq!(ticks, 1, "the tick pipelined with the ack must be counted");
}

// ---------------------------------------------------------------------------
// helper defaults for allowed_versions are [TLS 1.3, TLS 1.2]
// ---------------------------------------------------------------------------

/// The server-auth PEM-bytes config helpers (client and server) must produce
/// `allowed_versions = [TLSv1.3, TLSv1.2]`, matching OTP's `inet_tls_dist`
/// default (`dist_defaults/1`).
#[test]
fn server_auth_pem_bytes_helpers_default_to_tls13_and_tls12() {
    use erly_dist::blocking::tls::{
        tls_config_server_auth_from_pem_bytes, tls_server_config_server_auth_from_pem_bytes,
    };

    let certs = generate_test_certs();
    let ca_bytes = pem_cert_bytes(&certs.ca_cert_der);
    let cert_bytes = pem_cert_bytes(&certs.server_cert_der);
    let key_bytes = pem_key_bytes(&certs.server_key_der);

    let client_cfg = tls_config_server_auth_from_pem_bytes(&ca_bytes)
        .expect("tls_config_server_auth_from_pem_bytes");
    assert_eq!(
        client_cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12],
        "client helper default must prefer TLS 1.3 with TLS 1.2 fallback"
    );

    let server_cfg = tls_server_config_server_auth_from_pem_bytes(&cert_bytes, &key_bytes)
        .expect("tls_server_config_server_auth_from_pem_bytes");
    assert_eq!(
        server_cfg.allowed_versions,
        vec![&rustls::version::TLS13, &rustls::version::TLS12],
        "server helper default must prefer TLS 1.3 with TLS 1.2 fallback"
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
/// `ClosedDuringHandshake`. The acceptor side must return
/// `DynamicPeerNameNotAllowed`.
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

#[test]
fn blocking_slow_drip_tls_acceptor_hits_whole_handshake_deadline() {
    use std::io::Write;

    let certs = generate_test_certs();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port());
    let mut opts = accept_opts(server_auth_server_config(&certs));
    opts.accept_timeout = Duration::from_millis(200);
    let mut listener = TlsListener::bind(
        addr,
        acceptor_identity("slow_blocking_tls@127.0.0.1"),
        COOKIE.to_owned(),
        opts,
    )
    .expect("TlsListener::bind");

    let drip = std::thread::spawn(move || {
        let mut raw = std::net::TcpStream::connect(addr).expect("raw connect");
        let partial_record = [0x16u8, 0x03, 0x01, 0x00, 0x40, 0x01, 0x00, 0x00, 0x3c];
        for &b in &partial_record {
            if raw.write_all(&[b]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(400));
    });

    let start = std::time::Instant::now();
    let err = listener
        .accept()
        .expect_err("slow-drip peer must hit blocking whole-handshake deadline");
    let _ = drip.join();

    assert!(
        matches!(
            err,
            TlsDistBlockingError::Timeout { .. } | TlsDistBlockingError::TlsHandshakeIo { .. }
        ),
        "expected timeout or handshake I/O error, got {err:?}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "whole-handshake deadline must bound total elapsed time, took {:?}",
        start.elapsed()
    );
}
