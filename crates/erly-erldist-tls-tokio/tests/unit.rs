//! Unit tests for `erly-erldist-tls-tokio`.
//!
//! Runs an in-process TLS harness: spawns a `TlsDistListenerNoEpmd`, completes
//! TLS + dist handshake on both sides using `rcgen`-generated test certs, and
//! exercises the public API.
//!
//! No `epmd` or `erl` required.

mod gen_certs;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use erly_erldist::{
    AsyncAdapter, DFlag, DFlags, Framing, Handshake, HandshakeEvent, HandshakeIdentity,
    HandshakeRole,
};
use erly_erldist_tls_tokio::{
    ClientCertVerifier, TlsAcceptOptions, TlsClientMode, TlsConfig, TlsDistTokioError,
    TlsServerConfig, TlsServerMode, VerifyError, bind_without_epmd, connect_at,
};
use erly_symbols::NodeName;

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

fn accept_opts(tls: TlsServerConfig) -> TlsAcceptOptions {
    TlsAcceptOptions {
        epmd_address: SocketAddr::from(([127, 0, 0, 1], 4369)),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls,
        check_ip: false,
        iface_provider: erly_erldist_tls_tokio::system_iface_provider(),
    }
}

const COOKIE: &str = "test_cookie";

// ---------------------------------------------------------------------------
// Full connect/accept helper
// ---------------------------------------------------------------------------

async fn connect_and_accept(
    client_tls: TlsConfig,
    server_tls: TlsServerConfig,
) -> (
    erly_erldist_tls_tokio::TlsDistConnection,
    erly_erldist_tls_tokio::TlsDistConnection,
) {
    let port = free_port().await;
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = accept_opts(server_tls);

    let mut listener = bind_without_epmd(&acceptor_id, COOKIE, addr, opts)
        .await
        .expect("bind_without_epmd");

    // Accept in a background task.
    let server_handle = tokio::spawn(async move { listener.accept().await.expect("accept") });

    // Initiator side.
    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid node name");

    let connect_opts = erly_erldist_tls_tokio::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: client_tls,
    };

    let client_conn = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .await
        .expect("connect_at");

    let server_conn = server_handle.await.expect("server task panicked");

    (client_conn, server_conn)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn insecure_mode_connect_accept() {
    let certs = generate_test_certs();
    let (client_tls, server_tls) = (insecure_tls_config(), insecure_server_config(&certs));
    let (client_conn, server_conn) = connect_and_accept(client_tls, server_tls).await;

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
async fn server_auth_mode_connect_accept() {
    let certs = generate_test_certs();
    let (client_tls, server_tls) = (
        server_auth_tls_config(&certs),
        server_auth_server_config(&certs),
    );
    let (client_conn, server_conn) = connect_and_accept(client_tls, server_tls).await;

    assert_eq!(client_conn.peer().name.host(), "127.0.0.1");
    assert_eq!(server_conn.peer().name.host(), "127.0.0.1");
}

#[tokio::test]
async fn tls_stats_populated_after_handshake() {
    let certs = generate_test_certs();
    let (client_tls, server_tls) = (insecure_tls_config(), insecure_server_config(&certs));
    let (client_conn, _server_conn) = connect_and_accept(client_tls, server_tls).await;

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
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs)).await;

    // From the initiator's perspective, the peer is the server.
    assert_eq!(client_conn.peer().name.host(), "127.0.0.1");
    // From the acceptor's perspective, the peer is the client.
    assert_eq!(server_conn.peer().name.host(), "127.0.0.1");
}

// ---------------------------------------------------------------------------
// F-0002: enqueue_tick respects write-buffer cap
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enqueue_tick_rejected_when_buffer_full() {
    // Use a tiny write-buffer cap so that even a tick frame fills it.
    // The tick wire encoding is 4 bytes (Packet4 prefix 0x00000000); set cap
    // to 3 so there is no room for any tick at all.
    let certs = generate_test_certs();
    let port = free_port().await;
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = TlsAcceptOptions {
        epmd_address: addr,
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 3, // tiny cap: ticks won't fit
        backpressure_warn_pct: 2,
        backpressure_recover_pct: 1,
        tls: insecure_server_config(&certs),
        check_ip: false,
        iface_provider: erly_erldist_tls_tokio::system_iface_provider(),
    };
    let mut listener = bind_without_epmd(&acceptor_id, COOKIE, addr, opts)
        .await
        .expect("bind_without_epmd");

    let server_handle = tokio::spawn(async move { listener.accept().await.expect("accept") });

    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");
    let connect_opts = erly_erldist_tls_tokio::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 3,
        backpressure_warn_pct: 2,
        backpressure_recover_pct: 1,
        tls: insecure_tls_config(),
    };
    let mut client_conn = connect_at(addr, &local_id, &peer, COOKIE, &connect_opts)
        .await
        .expect("connect_at");

    let _server_conn = server_handle.await.expect("server task panicked");

    // The tick frame (4-byte Packet4 all-zeros) exceeds the 3-byte cap.
    // enqueue_tick is called inside poll/health_check; health_check calls it
    // directly, so we drive it through health_check.
    let result = client_conn.health_check().await;
    assert!(
        matches!(result, Err(TlsDistTokioError::WriteBufferFull { .. })),
        "expected WriteBufferFull, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// F-0003: health_check does not consume or discard application messages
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
    use erly_erldist::DistMessage;
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    let certs = generate_test_certs();
    let (mut client_conn, mut server_conn) =
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs)).await;

    // Send a RegSend from the server to the client -- a real application
    // message.  The destination name does not need to exist; we only care
    // that the message frame is delivered, not that it is dispatched.
    let from_pid = Pid::new(
        Atom::from_latin1(b"server@127.0.0.1").expect("valid atom"),
        1,
        0,
        server_conn.local_creation(),
    );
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

    // The RegSend must still surface from the next poll.
    let events = client_conn.poll().await.expect("poll after health_check");
    assert!(
        events.iter().any(|e| matches!(
            e,
            erly_erldist::DistEvent::Message(msg) if matches!(
                msg.as_ref(), DistMessage::RegSend { .. }
            )
        )),
        "RegSend was lost by health_check; events: {events:?}"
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
    let (client_conn, server_conn) = connect_and_accept(
        server_auth_tls_config(&certs),
        server_auth_server_config(&certs),
    )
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
// F-0005: check_ip rejects peers outside the local subnet
// ---------------------------------------------------------------------------

/// A test IfaceProvider that reports a single interface: 10.0.0.1/24.
/// The loopback peer (127.0.0.1) is outside this subnet, so it should be
/// rejected when check_ip is enabled.
struct SubnetOnlyProvider;

impl erly_erldist_tls_tokio::IfaceProvider for SubnetOnlyProvider {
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
    let port = free_port().await;
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let acceptor_id = acceptor_identity("server@127.0.0.1");
    let opts = TlsAcceptOptions {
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
    };

    let mut listener = bind_without_epmd(&acceptor_id, COOKIE, addr, opts)
        .await
        .expect("bind_without_epmd");

    // Initiate a TCP connection from loopback (127.0.0.1).
    // The listener should reject it with PeerOutsideLocalSubnet BEFORE
    // the TLS handshake.
    let accept_task = tokio::spawn(async move { listener.accept().await });

    // Give the listener a moment to start, then connect.
    tokio::time::sleep(Duration::from_millis(10)).await;

    let local_id = local_identity("client@127.0.0.1");
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");
    let connect_opts = erly_erldist_tls_tokio::TlsConnectOptions {
        epmd_address: addr,
        connect_timeout: Duration::from_secs(5),
        handshake_timeout: Duration::from_secs(5),
        net_ticktime: Duration::from_secs(60),
        tick_intensity: 4,
        max_pending_writes_bytes: 16 * 1024 * 1024,
        backpressure_warn_pct: 50,
        backpressure_recover_pct: 25,
        tls: insecure_tls_config(),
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
// F-0001: default allowed_versions is TLS 1.2 only (matches OTP inet_tls_dist)
// ---------------------------------------------------------------------------

/// `TlsConnectOptions::default()` must produce `allowed_versions = [TLSv1.2]`,
/// matching OTP's `inet_tls_dist` distribution default (dist_defaults/1,
/// inet_tls_dist.erl:861-867, which injects `{versions, ['tlsv1.2']}` when
/// the caller omits `versions`). TLS 1.3 is an explicit opt-in.
#[test]
fn default_tls_connect_options_allowed_versions_is_tls12_only() {
    let opts = erly_erldist_tls_tokio::TlsConnectOptions::default();
    assert_eq!(
        opts.tls.allowed_versions.len(),
        1,
        "default allowed_versions must contain exactly one entry (TLS 1.2)"
    );
    assert_eq!(
        opts.tls.allowed_versions[0].version,
        rustls::ProtocolVersion::TLSv1_2,
        "default allowed_versions must be TLS 1.2 only"
    );
}

// ---------------------------------------------------------------------------
// F-0002: DynamicNameAssigned captured on the initiator handshake path
// ---------------------------------------------------------------------------

/// Verifies that the sans-io `Handshake` layer emits `DynamicNameAssigned`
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
/// wired. Once that is added, mirror `erly-erldist-tokio`'s
/// `listener_accept_dynamic_name_no_epmd` test here.
#[test]
fn dynamic_name_assigned_event_emitted_by_sans_io_handshake() {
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
    // DynamicNameAssigned event fires on the initiator side).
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
                    HandshakeEvent::DynamicNameAssigned { name, creation } => {
                        dynamic_name_assigned = Some((name, creation));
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
        .expect("DynamicNameAssigned must be emitted by the sans-io state machine");
    assert_eq!(got_name, assigned_name, "assigned name must match");
    assert_eq!(
        got_creation, assigned_creation,
        "assigned creation must match"
    );
}

// ---------------------------------------------------------------------------
// send_net_tick_failed attribution (parity with erly-erldist-tokio, the
// blocking driver, OTP `dist_util.erl:661`, and ADR 0026)
// ---------------------------------------------------------------------------

/// A failed `health_check` tick send on an idle TLS connection records a
/// `PeerClosed { SendNetTickFailed }` lifecycle event.
///
/// Mirrors `erly-erldist-tokio`'s plaintext test of the same name. The TLS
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
    use erly_erldist::NodeDownReason;
    use erly_erldist_tokio::DistConnectionEvent;

    let certs = generate_test_certs();
    let (mut client_conn, server_conn) =
        connect_and_accept(insecure_tls_config(), insecure_server_config(&certs)).await;

    drop(server_conn);

    // First write buffers successfully and elicits the peer reset.
    client_conn
        .health_check()
        .await
        .expect("first tick write should buffer successfully");

    tokio::time::sleep(Duration::from_millis(150)).await;

    // Second write hits the reset and fails.
    let err = client_conn
        .health_check()
        .await
        .expect_err("second tick write should fail on the reset connection");
    assert!(
        matches!(err, TlsDistTokioError::Write(_)),
        "expected a transport Write error, got {err:?}"
    );

    let lifecycle = client_conn.lifecycle_events();
    assert!(
        lifecycle.iter().any(|e| matches!(
            e,
            DistConnectionEvent::PeerClosed {
                reason: NodeDownReason::SendNetTickFailed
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
/// Mirrors the equivalent test in `erly-erldist-tls-blocking`. The fix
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
