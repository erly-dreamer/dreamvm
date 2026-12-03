//! Waker integration test for [`TlsDistConnection`].
//!
//! Verifies that `TlsDistConnection::poll` is interrupted promptly by
//! `waker.wake()`, confirming the ADR 0030 contract for the TLS adapter.

use super::tls_blocking_gen_certs as gen_certs;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use erly_dist::blocking::tls::{
    AddressFamily, TlsAcceptOptions, TlsClientMode, TlsConfig, TlsConnectOptions, TlsListener,
    TlsServerConfig, TlsServerMode, connect_at,
};
use erly_dist::{Adapter, AdapterWaker, DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

use gen_certs::{TestCerts, generate_test_certs};

const COOKIE: &str = "wakertlscookie";

fn local_identity() -> (HandshakeIdentity, NodeName) {
    let node = NodeName::parse("client@127.0.0.1").expect("valid");
    let id = HandshakeIdentity::new(node.clone(), 1, HandshakeRole::Initiator, DFlags::default());
    (id, node)
}

fn acceptor_identity() -> HandshakeIdentity {
    let node = NodeName::parse("server@127.0.0.1").expect("valid");
    HandshakeIdentity::new(node, 1, HandshakeRole::Acceptor, DFlags::default())
}

fn insecure_client_config() -> TlsConfig {
    TlsConfig {
        mode: TlsClientMode::Insecure,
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

/// `TlsDistConnection::poll` returns promptly after `waker.wake()`.
///
/// Mirrors the `wake_interrupts_dist_connection_poll` test in
/// plaintext blocking waker test but exercises the TLS adapter path.
///
/// Fail-when-reverted: drop `wakeup_rx` from `driver::poll`'s `select` set and
/// `wake()` has no effect mid-poll, so the assertion fails.
#[test]
fn wake_interrupts_tls_dist_connection_poll() {
    let certs = generate_test_certs();

    let port = {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind");
        l.local_addr().expect("local_addr").port()
    };
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity();
    let server_tls = insecure_server_config(&certs);

    let accept_opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(10),
        tick: Default::default(),
        tls: server_tls,
        check_ip: false,
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    };
    let mut listener =
        TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), accept_opts).expect("bind");

    // Accept in a background thread; keep the server-side connection alive.
    let server_handle = thread::spawn(move || {
        let conn = listener.accept().expect("accept");
        // Hold open for up to 10s, discarding any inbound traffic (ticks).
        let mut held = conn;
        let _ = held.poll(Duration::from_secs(10));
        // Drop: connection closes gracefully.
    });

    let (local_id, _) = local_identity();
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");

    let connect_opts = TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(10),
        address_family: AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: erly_dist::blocking::TickConfig {
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            poll_interval: Duration::from_millis(10),
            max_pending_writes_bytes: 16 * 1024 * 1024,
            ..Default::default()
        },
        tls: insecure_client_config(),
    };

    let mut client = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts).expect("connect");

    let waker = client.waker();

    // Wake after 50 ms.
    let t = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        waker.wake();
    });

    let start = Instant::now();

    // Poll with 10-second timeout; waker fires at ~50ms.
    let result = client.poll(Duration::from_secs(10));
    let elapsed = start.elapsed();

    t.join().expect("waker thread panicked");

    assert!(
        result.is_ok(),
        "TLS poll must return Ok after wake(); got: {result:?}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "TLS poll took {elapsed:?} after wake(); expected < 500ms"
    );

    // Own the peer thread's completion: its poll is bounded at 10s, and the
    // client's `poll` above returned already, so dropping `client` at scope
    // end closes the connection and the peer's poll returns promptly. A
    // detached peer thread would outlive the test holding the connection.
    drop(client);
    server_handle
        .join()
        .expect("server thread panicked while holding the connection");
}
