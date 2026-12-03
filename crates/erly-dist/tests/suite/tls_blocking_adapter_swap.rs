//! Adapter-trait swap parity test.
//!
//! Both `erly_dist::blocking::DistConnection` and
//! `erly_dist::blocking::tls::TlsDistConnection` implement
//! `erly_dist::Adapter`. After the shared-driver extraction, the
//! post-handshake I/O loop is byte-for-byte identical between the two;
//! they differ only in the transport-specific handshake and the read /
//! write target. This test exercises a single generic
//! `round_trip_regsend<A: Adapter>` helper against an in-process plaintext
//! pair and an in-process TLS pair, asserting equivalent outcomes. It
//! documents and defends the swap-equivalence the TLS scope doc claims:
//! "Consumers depending on the trait can swap transports without code
//! changes."

use super::tls_blocking_gen_certs as gen_certs;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::thread;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use erly_dist::blocking as plaintext;
use erly_dist::blocking::tls::{
    TlsAcceptOptions, TlsClientMode, TlsConfig, TlsConnectOptions, TlsListener, TlsServerConfig,
    TlsServerMode, connect_at,
};
use erly_dist::{Adapter, DFlags, DistEvent, DistMessage, HandshakeIdentity, HandshakeRole};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use gen_certs::{TestCerts, generate_test_certs};

const COOKIE: &str = "swap_test_cookie";

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    l.local_addr().expect("local_addr").port()
}

fn make_id(name: &str, role: HandshakeRole) -> (HandshakeIdentity, NodeName) {
    let node = NodeName::parse(name).expect("valid node name");
    (
        HandshakeIdentity::new(node.clone(), 1, role, DFlags::default()),
        node,
    )
}

/// Send a `RegSend` from `sender` and poll `receiver` for the corresponding
/// `Message` event carrying the same payload atom. Returns `true` if the
/// round-trip succeeded.
///
/// This function takes `&mut A: Adapter` -- it has no knowledge of TCP or
/// TLS. If both adapters honour the trait correctly, the same generic body
/// drives both.
fn round_trip_regsend<A: Adapter>(sender: &mut A, receiver: &mut A, payload: &str) -> bool {
    let from_node: Atom = "client@127.0.0.1".parse().expect("atom");
    let from_pid = Pid::new(from_node, 0, 0, 1);
    let to_name: Atom = "rex".parse().expect("atom");
    let payload_atom: Atom = payload.parse().expect("atom");

    let msg = DistMessage::RegSend {
        from: from_pid,
        to_name,
        message: Term::Atom(payload_atom.clone()),
        trace_token: None,
    };

    if sender.send(msg).is_err() {
        return false;
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        let events = match receiver.poll(Duration::from_millis(100)) {
            Ok(events) => events,
            Err(_) => return false,
        };
        for event in events {
            if let DistEvent::Message(decoded) = event
                && let DistMessage::RegSend {
                    message: Term::Atom(a),
                    ..
                } = &*decoded
                && a.as_str() == payload_atom.as_str()
            {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Plaintext pair setup
// ---------------------------------------------------------------------------

fn build_plaintext_pair() -> (plaintext::DistConnection, plaintext::DistConnection) {
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let (acceptor_id, _) = make_id("server@127.0.0.1", HandshakeRole::Acceptor);
    let accept_opts = plaintext::AcceptOptions::default();

    let mut listener =
        plaintext::bind_without_epmd(addr, acceptor_id, COOKIE.to_owned(), accept_opts)
            .expect("bind_without_epmd");
    // Bound the accept so a wedged acceptor cannot hang the suite; the join
    // below runs regardless of the client outcome, so an acceptor panic or
    // timeout surfaces even when client setup failed first.
    let server_handle = thread::spawn(move || {
        listener
            .accept_with_timeout(Duration::from_secs(10))
            .expect("plaintext accept")
    });

    let (client_id, _) = make_id("client@127.0.0.1", HandshakeRole::Initiator);
    let peer = NodeName::parse("server@127.0.0.1").expect("peer name");
    let connect_opts = plaintext::ConnectOptions {
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: plaintext::AddressFamily::V4,
        connect_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let client_result = plaintext::connect_at(addr, &client_id, &peer, COOKIE, &connect_opts);
    let server_conn = server_handle.join().expect("plaintext acceptor thread");
    let client_conn = client_result.expect("connect_at");

    (client_conn, server_conn)
}

// ---------------------------------------------------------------------------
// TLS pair setup (Insecure mode for test simplicity)
// ---------------------------------------------------------------------------

fn build_tls_pair(
    certs: &TestCerts,
) -> (
    erly_dist::blocking::tls::TlsDistConnection,
    erly_dist::blocking::tls::TlsDistConnection,
) {
    let port = free_port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let (acceptor_id, _) = make_id("server@127.0.0.1", HandshakeRole::Acceptor);
    let server_config = TlsServerConfig {
        mode: TlsServerMode::Insecure,
        server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
        server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certs.server_key_der.clone(),
        )),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        ocsp_response: None,
    };
    let accept_opts = TlsAcceptOptions {
        accept_timeout: Duration::from_secs(10),
        tick: Default::default(),
        tls: server_config,
        check_ip: false,
        iface_provider: erly_dist::blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    };

    let mut listener = TlsListener::bind(addr, acceptor_id, COOKIE.to_owned(), accept_opts)
        .expect("TlsListener::bind");
    // Bounded accept + unconditional join; see the plaintext pair above.
    let server_handle = thread::spawn(move || {
        listener
            .accept_with_timeout(Duration::from_secs(10))
            .expect("tls accept")
    });

    let (client_id, _) = make_id("client@127.0.0.1", HandshakeRole::Initiator);
    let peer = NodeName::parse("server@127.0.0.1").expect("peer name");
    let client_config = TlsConfig {
        mode: TlsClientMode::Insecure,
        server_name_override: Some(
            rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("sni"),
        ),
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
        require_ocsp_staple: false,
    };
    let connect_opts = TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(10),
        address_family: erly_dist::blocking::tls::AddressFamily::V4,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        tick: Default::default(),
        tls: client_config,
    };

    let client_result = connect_at(addr, &client_id, &peer, COOKIE, &connect_opts);
    let server_conn = server_handle.join().expect("tls acceptor thread");
    let client_conn = client_result.expect("connect_at");

    (client_conn, server_conn)
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// The `Adapter` trait is the only thing `round_trip_regsend` knows about.
/// Both adapter pairs drive the same generic body to a successful round
/// trip; the trait abstracts cleanly over the two transports.
#[test]
fn adapter_swap_round_trip_regsend_plaintext_and_tls() {
    let (mut p_client, mut p_server) = build_plaintext_pair();
    assert!(
        round_trip_regsend(&mut p_client, &mut p_server, "plaintext_hello"),
        "plaintext adapter should round-trip RegSend via the generic Adapter helper",
    );

    let certs = generate_test_certs();
    let (mut t_client, mut t_server) = build_tls_pair(&certs);
    assert!(
        round_trip_regsend(&mut t_client, &mut t_server, "tls_hello"),
        "TLS adapter should round-trip RegSend via the generic Adapter helper",
    );
}
