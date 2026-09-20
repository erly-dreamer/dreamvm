//! TLS distribution integration tests (v0.5 C5 + v0.6 CN/SAN pinning).
//!
//! # What these prove
//!
//! DREAM speaks node-to-node distribution over TLS (`-proto_dist inet_tls`
//! equivalent): the inter-node handshake and the dist control frames run over a
//! `tokio-rustls` socket, authenticated by mutual TLS.
//!
//! 1. **`tls_mutual_auth_roundtrip`** -- a DREAM TLS acceptor
//!    (`DistServer::with_tls`) and a DREAM TLS initiator
//!    (`DistClient::with_tls`), both configured `MutualAuth` against the *same*
//!    CA, complete the TLS handshake followed by the dist acceptor/initiator
//!    handshake, and a `DOP_SEND` from the initiator routes into a local mailbox
//!    on the acceptor side. This exercises both new transport paths end-to-end
//!    and confirms the accepted TLS peer drives the identical
//!    retained collect/apply routing path as a plaintext peer.
//! 2. **`tls_wrong_ca_peer_is_rejected`** -- an initiator whose client cert is
//!    signed by a *different* CA than the acceptor trusts is rejected at the TLS
//!    handshake (the mutual-TLS node-auth gate), so no `PeerConnection` is
//!    established. This is the mTLS / peer-verification half: a peer presenting
//!    the wrong cert never reaches the dist handshake.
//! 3. **`tls_acceptor_rejects_ca_valid_cert_for_wrong_claimed_node`** -- the
//!    client certificate chains to the acceptor's CA, but its CN/SAN does not
//!    cover the host claimed in `send_name`. The post-handshake acceptor pin
//!    rejects it before a `PeerConnection` is admitted.
//! 4. **`tls_cn_pin_matching_host_accepted`** (v0.6) -- an initiator whose cert
//!    CN matches the acceptor's node host is accepted by the CN/SAN pin check.
//!    CA gate + CN pin together prove both "issued by our CA" and "issued for
//!    this specific node". OTP ref: `inet_tls_dist.erl verify_server/3`.
//! 5. **`tls_cn_pin_mismatched_host_rejected`** (v0.6) -- an initiator whose
//!    cert is valid (right CA) but carries a CN for a *different* host is
//!    rejected by the pure CN/SAN policy check. This is the impersonation
//!    hazard: any CA-issued cert must be rejected if not issued for the target
//!    node.
//! 6. **`tls_san_pin_matching_host_accepted`** (v0.6) -- cert has `127.0.0.1`
//!    SAN DNS; the SAN check fires before the CN check and accepts the connection.
//! 7. **`tls_dynamic_name_collision_rejects_before_challenge_reply`** -- a
//!    dynamic-name initiator refuses a local node/creation pair that is already
//!    live in this process. The TLS acceptor observes EOF before the challenge
//!    reply and the existing identity remains retained.
//!
//! Tests 1-3 run a private in-process `epmd` ([`EpmdGuard`]); tests 4-6 use
//! `verify_node_name_pin` directly (pure cert logic, no network required).
//! All generate fresh certs in-test via `rcgen`. The
//! in-process EPMD daemon needs no external OTP binary, so these tests always
//! run (no self-skip).
//!
//! # OTP reference
//!
//! `lib/ssl/src/inet_tls_dist.erl`: the TLS distribution module runs the
//! `dist_util` handshake over an `ssl:connect` / `ssl:transport_accept` +
//! `ssl:handshake` socket. `verify => verify_peer` + `fail_if_no_peer_cert =>
//! true` (the `ssl_dist_opts`) is the mutual-TLS node authentication a wrong-CA
//! peer fails at `ssl:handshake/2`, before the dist handshake begins.
//! `verify_client/3` and `verify_server/3` (`:482-540`) are the `verify_fun`
//! hooks that add CN/host matching atop the chain check -- the v0.6 pin
//! mirrors this posture for DREAM.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::{DistClient, DistError, DistServer, DistTlsConfig};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ProcessTable, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{DistEvent as DreamDistEvent, DistInbox};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use dreamvm_term::{ExternalNodeLease, NodeIdentityReservation, Pid as DreamPid, VmIdentityDomain};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, Ref as DreamRef};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_erldist::{PreencodedEtfTerm, PreparedDistSend, PreparedDistSendTarget};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_etf::Term as EtfTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use erly_symbols::Ref as ErlRef;
use erly_symbols::{NodeName, Pid as ErlPid};

mod common;
use common::TlsCertFiles;
use dreamvm_test_epmd::EpmdGuard;

const COOKIE: &str = "tlsdistcookie";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_dynamic_name_collision_rejects_before_challenge_reply() {
    use erly_erldist_tls_tokio::{
        TlsAcceptOptions, TlsDistTokioError, bind_without_epmd,
        tls_server_config_server_auth_from_pem_files,
    };
    use erly_erldist_tokio::{DFlags, HandshakeIdentity, HandshakeRole};

    let _ = rustls::crypto::ring::default_provider().install_default();
    let certs = TlsCertFiles::generate("dynamic-collision");
    let assigned = NodeName::parse("tls-collision-assigned@127.0.0.1").unwrap();
    let peer_node = NodeName::parse("tls-collision-assigner@127.0.0.1").unwrap();
    let blocker = ExternalNodeLease::acquire(assigned.clone(), 102);
    let peer_identity = HandshakeIdentity::new(
        peer_node.clone(),
        101,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let mut listener = bind_without_epmd(
        &peer_identity,
        COOKIE,
        "127.0.0.1:0".parse().unwrap(),
        TlsAcceptOptions {
            tls: tls_server_config_server_auth_from_pem_files(&certs.cert_pem, &certs.key_pem)
                .unwrap(),
            dynamic_name_assigner: Some(Arc::new({
                let assigned = assigned.clone();
                move |_| Some((assigned.clone(), 102))
            })),
            ..TlsAcceptOptions::default()
        },
    )
    .await
    .unwrap();
    let address = listener.local_addr();
    let client = DistClient::dynamic("127.0.0.1", COOKIE, Arc::new(AtomTable::default()))
        .unwrap()
        .with_tls(DistTlsConfig::server_auth(
            &certs.cert_pem,
            &certs.key_pem,
            &certs.ca_pem,
        ));
    let identity_domain = VmIdentityDomain::new();
    let owner = identity_domain.begin_distribution_incarnation().unwrap();

    let (accepted, connected) = tokio::join!(
        listener.accept_with_timeout(Duration::from_secs(5)),
        client.connect_peer_at_for_adoption(&peer_node, address, &owner),
    );
    match connected {
        Err(DistError::Tls(TlsDistTokioError::DynamicNameRejected {
            name,
            creation,
            source,
        })) => {
            assert_eq!(name, assigned);
            assert_eq!(creation, 102);
            assert!(
                source
                    .downcast_ref::<dreamvm_term::NodeIdentityCollision>()
                    .is_some()
            );
        }
        Ok(_) => panic!("the live pair must reject TLS admission"),
        Err(other) => panic!("expected a TLS dynamic-name collision, got {other:?}"),
    }
    assert!(
        matches!(
            accepted,
            Err(TlsDistTokioError::Read(ref source))
                if source.kind() == std::io::ErrorKind::UnexpectedEof
        ),
        "the TLS acceptor must see EOF before a challenge reply; got {accepted:?}"
    );
    assert!(NodeIdentityReservation::exact(assigned.clone(), 102).is_err());

    drop(blocker);
    assert!(NodeIdentityReservation::exact(assigned, 102).is_ok());
}

/// Start a private in-process epmd, returning the guard + its address.
fn start_epmd() -> (EpmdGuard, SocketAddr) {
    let daemon = EpmdGuard::start();
    let addr = daemon.addr();
    (daemon, addr)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plaintext_live_ticktime_setter_mutates_both_established_peers() {
    let (_daemon, epmd_addr) = start_epmd();
    let atom_table = Arc::new(AtomTable::default());
    let mut server = DistServer::with_epmd(
        "dream_tick_plain_acc@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        epmd_addr,
    )
    .expect("valid acceptor node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse().unwrap())
        .await
        .expect("plaintext bind");
    let client = DistClient::with_epmd(
        "dream_tick_plain_init@127.0.0.1",
        COOKIE,
        atom_table,
        epmd_addr,
    )
    .expect("valid initiator node name");
    let dialer = tokio::spawn(async move {
        client
            .connect_peer(&erly_symbols::NodeName::parse("dream_tick_plain_acc@127.0.0.1").unwrap())
            .await
            .expect("plaintext initiator handshake")
    });
    let (_node, mut accepted) = server
        .accept_peer(&mut listener)
        .await
        .expect("plaintext acceptor handshake");
    let mut initiated = dialer.await.expect("dialer task");

    for peer in [&mut initiated, &mut accepted] {
        assert_eq!(peer.net_ticktime(), Duration::from_secs(60));
        assert_eq!(peer.tick_interval(), Duration::from_secs(15));
        peer.set_net_ticktime(Duration::from_secs(20))
            .expect("live plaintext cadence change reaches erly");
        assert_eq!(peer.net_ticktime(), Duration::from_secs(20));
        assert_eq!(peer.tick_interval(), Duration::from_secs(5));
        let pending_before = peer.pending_write_bytes();
        assert!(
            peer.enqueue_aux_tick()
                .expect("hidden plaintext auxiliary tick queues without I/O")
        );
        assert_eq!(peer.pending_write_bytes(), pending_before + 4);
        peer.backstop_flush()
            .expect("non-blocking plaintext backstop accepts queued tick");
    }
}

/// Full mutual-TLS round-trip: DREAM dials DREAM over TLS, a SEND routes.
///
/// Multi-thread runtime: the initiator's TLS handshake (spawned task) and the
/// acceptor's TLS handshake (this task) must make progress simultaneously --
/// rustls drives both directions of the handshake concurrently -- and the
/// initiator also runs a blocking EPMD `port_please` lookup. A current-thread
/// runtime can starve one side; the multi-thread flavor matches how the real
/// DREAM scheduler runs distribution.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_mutual_auth_roundtrip() {
    const FINAL_CREATION: u32 = 0x0BAD_CAFE;

    let (_daemon, epmd_addr) = start_epmd();

    // One CA + node cert/key, shared by both ends (each is configured MutualAuth
    // against this CA, so each end's cert chains to a CA the other trusts).
    let certs = TlsCertFiles::generate("roundtrip");
    let tls = DistTlsConfig::mutual_auth(&certs.cert_pem, &certs.key_pem, &certs.ca_pem);

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));
    let target_pid = proc_table.spawn(SpawnOpts::default());

    // Acceptor: TLS, registered with the private epmd.
    let mut server = DistServer::with_epmd(
        "dream_tls_acc@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        epmd_addr,
    )
    .expect("valid acceptor node name")
    .with_tls(tls.clone());
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("TLS bind + EPMD registration must succeed");
    assert!(
        listener.is_tls(),
        "the bound listener must be a TLS listener"
    );
    listener.set_creation(FINAL_CREATION);
    assert_eq!(listener.creation(), FINAL_CREATION);

    // Initiator: TLS, same epmd so `port_please` resolves the acceptor's port.
    let client = DistClient::with_epmd(
        "dream_tls_init@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
    )
    .expect("valid initiator node name")
    .with_tls(tls);

    // Dial the acceptor concurrently with the acceptor handshake. The dialer
    // returns the established initiator-side connection so the test can send
    // over it; the acceptor stores its side in the server's map (`accept_one`)
    // so `poll_all` drives it.
    let dialer = tokio::spawn(async move {
        let peer = client
            .connect_peer(&erly_symbols::NodeName::parse("dream_tls_acc@127.0.0.1").unwrap())
            .await
            .expect("TLS initiator handshake must complete");
        (client, peer)
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("TLS acceptor handshake must complete");
    assert_eq!(node_key.as_str(), "dream_tls_init@127.0.0.1");
    assert!(
        server.is_connected(&node_key),
        "the acceptor must hold the established TLS peer"
    );

    let (_client, mut peer) = dialer.await.expect("dialer task must not panic");
    assert_eq!(
        peer.peer_creation, FINAL_CREATION,
        "the registered TLS listener must advertise the pre-accept final creation"
    );
    assert!(
        peer.is_tls(),
        "the initiator's established connection must be TLS-protected"
    );
    assert_eq!(peer.net_ticktime(), Duration::from_secs(60));
    assert_eq!(peer.tick_interval(), Duration::from_secs(15));
    peer.set_net_ticktime(Duration::from_secs(20))
        .expect("live TLS cadence change must reach the erly transport");
    assert_eq!(peer.net_ticktime(), Duration::from_secs(20));
    assert_eq!(peer.tick_interval(), Duration::from_secs(5));
    let pending_before = peer.pending_write_bytes();
    assert!(
        peer.enqueue_aux_tick()
            .expect("hidden TLS auxiliary tick queues without I/O")
    );
    assert_eq!(peer.pending_write_bytes(), pending_before + 4);
    peer.backstop_flush()
        .expect("non-blocking TLS backstop accepts queued tick");

    // The initiator sends a SEND addressed to the acceptor's local pid; the
    // acceptor's `poll_all` routes it into the mailbox via the same
    // retained collect/apply path a plaintext peer uses.
    let msg = Term::int(4242);
    let msg = dreamvm_term::OffHeapTerm::detach(&msg);
    peer.send_term(&target_pid.to_erly(), &msg, None, false, None)
        .await
        .expect("initiator TLS SEND must flush");

    let mut routed = 0usize;
    for _ in 0..50 {
        routed += server.poll_all(&mut proc_table).await.expect("poll_all ok");
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(routed, 1, "the inbound TLS SEND must route exactly once");
    let proc = proc_table.get(&target_pid).expect("target alive");
    assert_eq!(
        proc.inbox.message_len(),
        1,
        "routed SEND lands in the mailbox"
    );

    let _ = peer.close().await;
}

#[cfg(feature = "term-heap-kernel-migration")]
fn preencoded(term: &EtfTerm) -> PreencodedEtfTerm {
    let mut body = Vec::new();
    erly_etf::encode_term(term, &mut body);
    PreencodedEtfTerm::try_from_chunks(vec![body.into_boxed_slice()])
        .expect("one canonical ETF term body")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn flush_selected_frame(peer: &mut dreamvm_distribution::PeerConnection) {
    for _ in 0..16 {
        if !peer.has_pending_selected_prepared_write() {
            return;
        }
        peer.backstop_flush()
            .expect("selected TLS backstop flushes one bounded segment");
    }
    assert!(
        !peer.has_pending_selected_prepared_write(),
        "selected TLS frame must drain"
    );
}

/// The selected TLS route retains the inbound message as an ETF recipe in the
/// typed FIFO while exercising the same authenticated real socket.
#[cfg(feature = "term-heap-kernel-migration")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_mutual_auth_roundtrip() {
    const FINAL_CREATION: u32 = 0x0BAD_CAFE;
    let (_daemon, epmd_addr) = start_epmd();
    let certs = TlsCertFiles::generate("roundtrip");
    let tls = DistTlsConfig::mutual_auth(&certs.cert_pem, &certs.key_pem, &certs.ca_pem);
    let atom_table = Arc::new(AtomTable::default());
    let local_node = "dream_tls_acc@127.0.0.1";

    let mut server = DistServer::with_epmd(
        local_node,
        COOKIE,
        Arc::clone(&atom_table),
        false,
        epmd_addr,
    )
    .expect("valid acceptor node name")
    .with_tls(tls.clone());
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("TLS bind + EPMD registration must succeed");
    listener.set_creation(FINAL_CREATION);

    let domain = VmIdentityDomain::new();
    let owner = domain
        .begin_distribution_incarnation()
        .expect("fresh selected TLS domain");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse(local_node).unwrap(), FINAL_CREATION)
            .expect("selected TLS identity is unique");
    domain
        .activate_distribution(&owner, &mut reservation)
        .expect("activate selected TLS identity");
    let (inbox, receiver) = DistInbox::new_in_domain(domain);
    let target_pid = inbox
        .identity_domain()
        .mint_pid(7, 0)
        .expect("mint selected TLS destination");

    let client = DistClient::with_epmd(
        "dream_tls_init@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
    )
    .expect("valid initiator node name")
    .with_tls(tls);
    let dialer = tokio::spawn(async move {
        client
            .connect_peer(&NodeName::parse(local_node).unwrap())
            .await
            .expect("TLS initiator handshake must complete")
    });
    let (_peer_node, mut accepted) = server
        .accept_peer(&mut listener)
        .await
        .expect("TLS acceptor handshake must complete");
    let mut peer = dialer.await.expect("dialer task must not panic");

    assert_eq!(peer.peer_creation, FINAL_CREATION);
    assert!(peer.is_tls());
    peer.set_net_ticktime(Duration::from_secs(20))
        .expect("live TLS cadence change reaches the transport");
    assert_eq!(peer.tick_interval(), Duration::from_secs(5));

    let from = ErlPid::new("dream_tls_init@127.0.0.1".parse().unwrap(), 1, 0, 1);
    let frame = peer
        .prepare_selected_preencoded_send(PreparedDistSend::new(
            from,
            PreparedDistSendTarget::Pid {
                pid: target_pid.to_erly(),
                priority: false,
            },
            None,
            preencoded(&EtfTerm::Integer(4242)),
        ))
        .expect("prepare selected TLS send");
    peer.commit_selected_prepared_send(frame, None, || Ok::<_, core::convert::Infallible>(()))
        .expect("commit selected TLS send");
    flush_selected_frame(&mut peer);

    let mut routed = 0usize;
    for _ in 0..50 {
        let events = accepted
            .poll_events(Duration::from_millis(20))
            .await
            .expect("poll selected TLS acceptor");
        let outcome = accepted
            .route_events_to_inbox(events, &inbox, &atom_table)
            .await
            .expect("route selected TLS event");
        assert!(
            outcome.closed.is_none(),
            "selected TLS peer remains connected"
        );
        routed += outcome.routed;
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(routed, 1, "the inbound TLS SEND must route exactly once");
    let DreamDistEvent::Send { to, message } = receiver
        .take_front()
        .expect("selected TLS SEND reaches the FIFO")
    else {
        panic!("selected TLS head must be SEND")
    };
    assert_eq!(to.to_erly(), target_pid.to_erly());
    drop(message);
    let _ = peer.close().await;
}

/// A peer whose client cert is signed by a different CA is rejected at the TLS
/// handshake (mutual-TLS node auth), before the dist handshake.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_wrong_ca_peer_is_rejected() {
    let (_daemon, epmd_addr) = start_epmd();

    // The acceptor trusts CA "good"; the initiator presents a cert from CA "bad"
    // and trusts only "bad". Their CAs differ, so each rejects the other's cert.
    let good = TlsCertFiles::generate("reject-good");
    let bad = TlsCertFiles::generate("reject-bad");

    let atom_table = Arc::new(AtomTable::default());

    let mut server = DistServer::with_epmd(
        "dream_tls_acc2@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        epmd_addr,
    )
    .expect("valid acceptor node name")
    .with_tls(DistTlsConfig::mutual_auth(
        &good.cert_pem,
        &good.key_pem,
        &good.ca_pem,
    ));
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("TLS bind must succeed");

    // Initiator: cert + trust from the *bad* CA.
    let client = DistClient::with_epmd(
        "dream_tls_init2@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
    )
    .expect("valid initiator node name")
    .with_tls(DistTlsConfig::mutual_auth(
        &bad.cert_pem,
        &bad.key_pem,
        &bad.ca_pem,
    ));

    let dialer = tokio::spawn(async move {
        client
            .connect_peer(&erly_symbols::NodeName::parse("dream_tls_acc2@127.0.0.1").unwrap())
            .await
    });

    // The acceptor must reject the wrong-CA peer at the TLS handshake rather
    // than establishing a connection.
    let accept_result = server
        .accept_peer_with_timeout(&mut listener, Duration::from_secs(5))
        .await;

    let dial_result = dialer.await.expect("dialer task must not panic");

    // `PeerConnection` is not `Debug`, so assert on the outcome shape directly:
    // either the acceptor errored on the TLS handshake, or it timed out with no
    // peer (`Ok(None)`) -- never a successfully established peer.
    let acceptor_established_peer = matches!(accept_result, Ok(Some(_)));
    assert!(
        !acceptor_established_peer,
        "a wrong-CA peer must not complete the acceptor handshake"
    );
    // Pin the failure to the TLS layer, not merely "some error": a timeout or
    // EPMD hiccup would also satisfy `is_err()` and would not prove the wrong-CA
    // cert was actually rejected. The acceptor rejects the initiator's cert and
    // sends a TLS alert, so the initiator surfaces a `DistError::Tls`.
    // `PeerConnection` (the Ok variant) is not `Debug`, so match on the error
    // shape rather than interpolating the result.
    assert!(
        matches!(dial_result, Err(DistError::Tls(_))),
        "the initiator must fail at the TLS layer connecting to an untrusted \
         acceptor (wrong-CA cert rejected), not succeed or fail for another reason"
    );
    assert_eq!(
        server.connection_count(),
        0,
        "no connection may be recorded for a rejected TLS peer"
    );
}

/// A client certificate from the trusted CA cannot claim a distribution node
/// whose host is absent from the certificate's CN/SAN identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_acceptor_rejects_ca_valid_cert_for_wrong_claimed_node() {
    let (_daemon, epmd_addr) = start_epmd();
    let certs = TlsCertFiles::generate("acceptor-node-pin");
    let tls = DistTlsConfig::mutual_auth(&certs.cert_pem, &certs.key_pem, &certs.ca_pem);
    let atom_table = Arc::new(AtomTable::default());

    let mut server = DistServer::with_epmd(
        "dream_tls_pin_acc@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        epmd_addr,
    )
    .expect("valid acceptor node name")
    .with_tls(tls.clone());
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("TLS bind must succeed");

    // The certificate covers 127.0.0.1, so the initiator can authenticate the
    // acceptor. The same cert is presented as the client cert, but this local
    // distribution identity claims another host.
    let client = DistClient::with_epmd(
        "impostor@other.example.com",
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
    )
    .expect("valid initiator node name")
    .with_tls(tls);
    let dialer = tokio::spawn(async move {
        client
            .connect_peer(&NodeName::parse("dream_tls_pin_acc@127.0.0.1").unwrap())
            .await
    });

    let accept_result = server
        .accept_peer_with_timeout(&mut listener, Duration::from_secs(5))
        .await;
    let _dial_result = dialer.await.expect("dialer task must not panic");

    match accept_result {
        Err(DistError::Tls(erly_erldist_tls_tokio::TlsDistTokioError::TlsCertVerification(
            source,
        ))) => assert!(
            source.reason.contains("other.example.com"),
            "node-pin rejection should identify the claimed host: {source}"
        ),
        Ok(_) => panic!("a CA-valid certificate for another node must not be admitted"),
        Err(other) => panic!("expected typed client node-pin rejection, got {other:?}"),
    }
    assert_eq!(
        server.connection_count(),
        0,
        "the rejected identity must never enter the acceptor peer map"
    );
}

/// A backed-up TLS peer suspends its sender via `busy_dist_port` (TRUE park),
/// then resumes once it drains -- through the REAL accumulating producer path,
/// now that TLS shares the plaintext enqueue / non-blocking `try_flush` seam.
///
/// # What this proves (the no-surprises question)
///
/// Before this, the TLS transport flushed each frame synchronously inside
/// `send().await`, so a backed-up TLS peer could NOT suspend its sender the way
/// plaintext does (`erts_dsig_send` suspends the caller + fires
/// `monitor_busy_dist_port` on the `dep->qsize` busy up-crossing, `dist.c:3746`,
/// and resumes below `+zdbbl / 2`, `dist.c:4718-4720`). A never-reading TLS peer
/// would also have deadlocked the sender on a synchronous `write_all`. TLS now
/// routes through the same accumulating producer as plaintext -- `enqueue` +
/// non-blocking rustls `try_flush` -- so `send_term`:
///
/// 1. records a TRUE park on the busy up-crossing WITHOUT blocking (the residual
///    stays queued in the rustls-backed write buffer, visible to `+zdbbl`), and
/// 2. the serve-loop backstop reconciles below `+zdbbl / 2` and records the
///    resume once the peer drains.
///
/// It also asserts the serve-loop READ step (`poll_events`) returns promptly on
/// the stuck TLS peer -- the non-blocking pre-read flush must not wedge it (the
/// TLS analogue of the plaintext `poll_inner` stuck-peer fix).
///
/// Fail-when-reverted: restore the `is_tls()` gate that kept TLS on the
/// synchronous `send` path and no park is recorded -> the `parks.len() == 1`
/// assertion fails. Restore a blocking rustls flush and the oversized send to
/// the never-reading peer deadlocks -> the send-latency guard trips.
///
/// Real mutual-TLS handshake (rcgen certs), private in-process epmd.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_busy_dist_port_parks_then_resumes() {
    let (_daemon, epmd_addr) = start_epmd();

    let certs = TlsCertFiles::generate("busydist");
    let tls = DistTlsConfig::mutual_auth(&certs.cert_pem, &certs.key_pem, &certs.ca_pem);

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // Acceptor: TLS, registered with the private epmd.
    let mut server = DistServer::with_epmd(
        "dream_tls_busy_acc@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        epmd_addr,
    )
    .expect("valid acceptor node name")
    .with_tls(tls.clone());
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("TLS bind + EPMD registration must succeed");

    // Initiator: TLS, same epmd + CA.
    let client = DistClient::with_epmd(
        "dream_tls_busy_init@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
    )
    .expect("valid initiator node name")
    .with_tls(tls);

    let dialer = tokio::spawn(async move {
        let peer = client
            .connect_peer(&erly_symbols::NodeName::parse("dream_tls_busy_acc@127.0.0.1").unwrap())
            .await
            .expect("TLS initiator handshake must complete");
        (client, peer)
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("TLS acceptor handshake must complete");
    assert_eq!(node_key.as_str(), "dream_tls_busy_init@127.0.0.1");

    let (_client, mut peer) = dialer.await.expect("dialer task must not panic");
    assert!(
        peer.is_tls(),
        "the initiator's established connection must be TLS-protected"
    );

    let sender = DreamPid::external(ErlPid::new(
        "dream_tls_busy_init@127.0.0.1".parse().unwrap(),
        22,
        0,
        0,
    ));
    let target = ErlPid::new("dream_tls_busy_acc@127.0.0.1".parse().unwrap(), 200, 0, 0);
    // Default 1 MiB +zdbbl; a 4 MiB payload -> a > 4 MiB wire frame, far above
    // the limit AND any plausible loopback socket buffer, so the residual STAYS
    // queued past the inline `try_flush` and the sender parks.
    let big = Term::binary(vec![0xC3u8; 4 * 1024 * 1024]);
    let big = dreamvm_term::OffHeapTerm::detach(&big);

    // The acceptor is NOT polled yet -> it never reads. The old synchronous TLS
    // send (`write_all`) would DEADLOCK on the full socket; the accumulating
    // rustls path returns immediately having recorded the park.
    let send_start = Instant::now();
    peer.send_term(&target, &big, Some(&sender), false, None)
        .await
        .expect("oversized TLS send to a stalled peer must not error OR block");
    let send_elapsed = send_start.elapsed();
    assert!(
        send_elapsed < Duration::from_secs(5),
        "the accumulating TLS send must not block on a non-reading peer; took {send_elapsed:?}"
    );

    // SUSPEND: the busy up-crossing recorded exactly one TRUE park for the sender.
    let parks = peer.take_busy_dist_parks();
    assert_eq!(
        parks.len(),
        1,
        "an oversized TLS frame that stays queued past +zdbbl must record exactly one park; \
         got {parks:?}"
    );
    assert_eq!(
        parks[0].0, sender,
        "the park must name the sending process as SusPid"
    );

    // The residual is genuinely queued in the rustls-backed write buffer (visible
    // to +zdbbl), not silently buffered inside rustls.
    assert!(
        peer.pending_write_bytes() > 0,
        "a stalled TLS peer must hold a residual outbound queue for +zdbbl to see"
    );

    // Serve-loop READ step must NOT wedge on the stuck peer: `poll_events`
    // (the concurrent multi-peer read the node drives) returns promptly despite
    // the saturated, undrained write buffer.
    let poll_res = tokio::time::timeout(
        Duration::from_secs(2),
        peer.poll_events(Duration::from_millis(50)),
    )
    .await;
    assert!(
        poll_res.is_ok(),
        "poll_events on a stuck TLS peer must return promptly -- the non-blocking pre-read flush \
         must not wedge the shared serve loop"
    );

    // RESUME: the acceptor now reads (draining the initiator's socket); the
    // serve-loop backstop reconciles the watermark below +zdbbl/2 and records the
    // resume. Bound by wall time -- draining 4 MiB over loopback is many rounds.
    let mut resumed = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        // Bound the acceptor read: the initiator's remaining backlog is only
        // pushed by `backstop_flush` BELOW, so an unbounded `poll_all` would
        // block waiting for bytes that cannot arrive until it returns. A short
        // read window interleaves reading (drains the socket) with pushing
        // (refills it). `poll_all` is cancel-safe -- cancelling only interrupts a
        // pending read, no bytes are lost -- and the routed SEND targets a
        // nonexistent pid, so dropping it on cancel is irrelevant here.
        let _ = tokio::time::timeout(Duration::from_millis(100), server.poll_all(&mut proc_table))
            .await;
        peer.backstop_flush()
            .expect("backstop_flush must not error");
        if !peer.take_busy_dist_resumes().is_empty() {
            resumed = true;
            break;
        }
    }
    assert!(
        resumed,
        "once the acceptor drains the TLS peer below +zdbbl/2 the backstop must record a resume \
         (final pending={} bytes)",
        peer.pending_write_bytes()
    );

    let _ = peer.close().await;
}

/// A selected prepared TLS frame preserves the sender identity across the busy
/// watermark and records exactly one park and one resume while the peer drains.
#[cfg(feature = "term-heap-kernel-migration")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_busy_dist_port_parks_then_resumes() {
    let (_daemon, epmd_addr) = start_epmd();
    let certs = TlsCertFiles::generate("busydist");
    let tls = DistTlsConfig::mutual_auth(&certs.cert_pem, &certs.key_pem, &certs.ca_pem);
    let atom_table = Arc::new(AtomTable::default());

    let mut server = DistServer::with_epmd(
        "dream_tls_busy_acc@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        epmd_addr,
    )
    .expect("valid acceptor node name")
    .with_tls(tls.clone());
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("TLS bind + EPMD registration must succeed");
    let client = DistClient::with_epmd(
        "dream_tls_busy_init@127.0.0.1",
        COOKIE,
        atom_table,
        epmd_addr,
    )
    .expect("valid initiator node name")
    .with_tls(tls);
    let dialer = tokio::spawn(async move {
        client
            .connect_peer(&NodeName::parse("dream_tls_busy_acc@127.0.0.1").unwrap())
            .await
            .expect("TLS initiator handshake must complete")
    });
    let (_peer_node, mut accepted) = server
        .accept_peer(&mut listener)
        .await
        .expect("TLS acceptor handshake must complete");
    let mut peer = dialer.await.expect("dialer task must not panic");
    assert!(peer.is_tls());

    let sender = DreamPid::external(ErlPid::new(
        "dream_tls_busy_init@127.0.0.1".parse().unwrap(),
        22,
        0,
        0,
    ));
    let target = ErlPid::new("dream_tls_busy_acc@127.0.0.1".parse().unwrap(), 200, 0, 0);
    let frame = peer
        .prepare_selected_preencoded_send(PreparedDistSend::new(
            sender.to_erly(),
            PreparedDistSendTarget::Pid {
                pid: target,
                priority: false,
            },
            None,
            preencoded(&EtfTerm::Binary(vec![0xC3; 4 * 1024 * 1024])),
        ))
        .expect("prepare oversized selected TLS send");

    let send_start = Instant::now();
    peer.commit_selected_prepared_send(frame, Some(&sender), || {
        Ok::<_, core::convert::Infallible>(())
    })
    .expect("oversized selected TLS send must install without blocking");
    assert!(
        send_start.elapsed() < Duration::from_secs(5),
        "the selected TLS admission must not block on a non-reading peer"
    );
    let parks = peer.take_busy_dist_parks();
    assert_eq!(parks.len(), 1, "selected TLS admission records one park");
    assert_eq!(parks[0].0, sender);
    assert!(peer.pending_write_bytes() > 0);

    let poll_result = tokio::time::timeout(
        Duration::from_secs(2),
        peer.poll_events(Duration::from_millis(50)),
    )
    .await;
    assert!(
        poll_result.is_ok(),
        "polling the selected saturated TLS sender must remain bounded"
    );

    let mut resumed = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        let _ = tokio::time::timeout(
            Duration::from_millis(100),
            accepted.poll_events(Duration::from_millis(50)),
        )
        .await;
        peer.backstop_flush()
            .expect("selected TLS backstop advances the retained frame");
        if !peer.take_busy_dist_resumes().is_empty() {
            resumed = true;
            break;
        }
    }
    assert!(
        resumed,
        "draining the selected TLS peer below the low watermark must resume the sender"
    );
    let _ = peer.close().await;
}

#[cfg(feature = "term-heap-kernel-migration")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_full_output_rejects_noproc_and_teardown_controls_atomically() {
    let (_daemon, epmd_addr) = start_epmd();
    let certs = TlsCertFiles::generate("noproc-full-output");
    let tls = DistTlsConfig::mutual_auth(&certs.cert_pem, &certs.key_pem, &certs.ca_pem);
    let atom_table = Arc::new(AtomTable::default());

    let mut server = DistServer::with_epmd(
        "dream_tls_noproc_acc@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        epmd_addr,
    )
    .expect("valid acceptor node name")
    .with_tls(tls.clone());
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("TLS bind + EPMD registration must succeed");
    let client = DistClient::with_epmd(
        "dream_tls_noproc_init@127.0.0.1",
        COOKIE,
        atom_table,
        epmd_addr,
    )
    .expect("valid initiator node name")
    .with_tls(tls);
    let dialer = tokio::spawn(async move {
        client
            .connect_peer(&NodeName::parse("dream_tls_noproc_acc@127.0.0.1").unwrap())
            .await
            .expect("TLS initiator handshake must complete")
    });
    let (_peer_node, accepted) = server
        .accept_peer(&mut listener)
        .await
        .expect("TLS acceptor handshake must complete");
    let _stalled_acceptor = accepted;
    let mut peer = dialer.await.expect("dialer task must not panic");

    let local = DreamPid::external(ErlPid::new(
        "dream_tls_noproc_init@127.0.0.1".parse().unwrap(),
        31,
        0,
        0,
    ));
    let remote = ErlPid::new("dream_tls_noproc_acc@127.0.0.1".parse().unwrap(), 32, 0, 0);
    let remote_identity = DreamPid::external(remote.clone());
    let teardown_local = DreamPid::external(ErlPid::new(
        "dream_tls_noproc_init@127.0.0.1".parse().unwrap(),
        34,
        0,
        0,
    ));
    let teardown_remote = ErlPid::new("dream_tls_noproc_acc@127.0.0.1".parse().unwrap(), 35, 0, 0);
    let teardown_target =
        dreamvm_process::DistMonitorTarget::Pid(DreamPid::external(teardown_remote.clone()));
    let teardown_ref = DreamRef::external(
        ErlRef::new("dream_tls_noproc_init@127.0.0.1".parse().unwrap(), 0, &[36]).unwrap(),
    );
    peer.send_monitor_p(&teardown_local, &teardown_target, teardown_ref.clone())
        .await
        .expect("the initial TLS monitor enters the live relationship table");
    peer.send_link(
        &teardown_local,
        &DreamPid::external(teardown_remote.clone()),
    )
    .await
    .expect("the initial TLS link enters the live relationship table");
    peer.send_exit2_preencoded(
        &local,
        &remote_identity,
        EtfTerm::Binary(vec![0xB9; 24 * 1024 * 1024]),
        None,
    )
    .await
    .expect("the first TLS control frame may overshoot the bounded queue");
    assert!(
        peer.pending_write_bytes() >= 16 * 1024 * 1024,
        "the non-reading TLS peer must retain a queue at the transport cap"
    );

    let reverse_exit_error = peer
        .notify_local_exit(
            &teardown_local,
            &EtfTerm::Atom(erly_symbols::Atom::known("reverse_exit")),
            None,
        )
        .await
        .expect_err("the saturated TLS queue rejects reverse link-exit fanout");
    assert!(matches!(
        reverse_exit_error,
        DistError::Tls(erly_erldist_tls_tokio::TlsDistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        peer.dist_links.contains(&teardown_local, &teardown_remote),
        "a rejected TLS reverse exit leaves the exact link for connection teardown"
    );

    peer.dist_links.insert(local.clone(), remote.clone());
    let link_error = peer
        .send_queued_link_noproc(&local, &remote_identity)
        .await
        .expect_err("the saturated TLS queue rejects the link noproc frame");
    assert!(matches!(
        link_error,
        DistError::Tls(erly_erldist_tls_tokio::TlsDistTokioError::WriteBufferFull { .. })
    ));
    assert!(!peer.dist_links.contains(&local, &remote));

    let monitor_ref = DreamRef::external(
        ErlRef::new("dream_tls_noproc_acc@127.0.0.1".parse().unwrap(), 0, &[33]).unwrap(),
    );
    peer.dist_monitors
        .insert(monitor_ref.to_erly(), local, remote);
    let monitor_error = peer
        .send_queued_monitor_noproc(&monitor_ref)
        .await
        .expect_err("the saturated TLS queue rejects the monitor noproc frame");
    assert!(matches!(
        monitor_error,
        DistError::Tls(erly_erldist_tls_tokio::TlsDistTokioError::WriteBufferFull { .. })
    ));
    assert!(peer.dist_monitors.is_empty());

    let demonitor_error = peer
        .send_demonitor_p_target(&teardown_local, &teardown_target, &teardown_ref)
        .await
        .expect_err("the saturated TLS queue rejects the demonitor frame");
    assert!(matches!(
        demonitor_error,
        DistError::Tls(erly_erldist_tls_tokio::TlsDistTokioError::WriteBufferFull { .. })
    ));

    let unlink_error = peer
        .send_unlink(37, &teardown_local, &DreamPid::external(teardown_remote))
        .await
        .expect_err("the saturated TLS queue rejects the unlink frame");
    assert!(matches!(
        unlink_error,
        DistError::Tls(erly_erldist_tls_tokio::TlsDistTokioError::WriteBufferFull { .. })
    ));

    let setup_local = DreamPid::external(ErlPid::new(
        "dream_tls_noproc_init@127.0.0.1".parse().unwrap(),
        38,
        0,
        0,
    ));
    let setup_remote = ErlPid::new("dream_tls_noproc_acc@127.0.0.1".parse().unwrap(), 39, 0, 0);
    let setup_target =
        dreamvm_process::DistMonitorTarget::Pid(DreamPid::external(setup_remote.clone()));
    let setup_ref = DreamRef::external(
        ErlRef::new("dream_tls_noproc_init@127.0.0.1".parse().unwrap(), 0, &[40]).unwrap(),
    );
    let monitor_error = peer
        .send_monitor_p(&setup_local, &setup_target, setup_ref)
        .await
        .expect_err("the saturated TLS queue rejects new monitor setup");
    assert!(matches!(
        monitor_error,
        DistError::Tls(erly_erldist_tls_tokio::TlsDistTokioError::WriteBufferFull { .. })
    ));

    let link_error = peer
        .send_link(&setup_local, &DreamPid::external(setup_remote))
        .await
        .expect_err("the saturated TLS queue rejects new link setup");
    assert!(matches!(
        link_error,
        DistError::Tls(erly_erldist_tls_tokio::TlsDistTokioError::WriteBufferFull { .. })
    ));

    let cleanup_requester = DreamPid::external(ErlPid::new(
        "dream_tls_noproc_init@127.0.0.1".parse().unwrap(),
        41,
        0,
        0,
    ));
    let cleanup_child = DreamPid::external(ErlPid::new(
        "dream_tls_noproc_acc@127.0.0.1".parse().unwrap(),
        42,
        0,
        0,
    ));
    peer.bind_spawn_reply_link(&cleanup_requester, &cleanup_child);
    let cleanup_error = peer
        .send_spawn_link_exit_owned(
            &cleanup_requester,
            &cleanup_child,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("abandoned")),
        )
        .await
        .expect_err("the saturated TLS queue rejects spawn-link cleanup");
    assert!(matches!(
        cleanup_error,
        DistError::Tls(erly_erldist_tls_tokio::TlsDistTokioError::WriteBufferFull { .. })
    ));
}

// ---------------------------------------------------------------------------
// v0.6 CN/SAN pinning tests
//
// These three tests exercise the `verify_node_name_pin` logic directly via
// real DER-encoded certs built with `rcgen`. They do not require `epmd` --
// the pin is pure cert logic independent of the network handshake.
//
// OTP ref: `inet_tls_dist.erl verify_server/3` (:530-540) -- the verify_fun
// that OTP applies after chain validation to check that the server's cert
// identity matches the expected peer host.
// ---------------------------------------------------------------------------

/// A cert whose CN matches the target acceptor host is accepted by the pin.
///
/// The node name is `dream_pin_acc@127.0.0.1`; the cert CN is `127.0.0.1`;
/// CN/SAN pin checks the host portion of the node name against CN and SANs.
///
/// OTP ref: `inet_tls_dist.erl verify_server/3` -- OTP matches the cert to
/// the expected node identity after chain validation passes.
#[test]
fn tls_cn_pin_matching_host_accepted() {
    use dreamvm_distribution::cn_san_verifier::verify_node_name_pin;
    use erly_symbols::NodeName;
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256,
    };
    use rustls::pki_types::CertificateDer;

    // Build a CA + leaf cert where CN = "127.0.0.1" (matching the target host).
    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("CA key");
    let mut ca_params = CertificateParams::new(vec![]).expect("CA params");
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "DREAM Pin Test CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");

    let node_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("node key");
    // SAN = "127.0.0.1" (DNS), CN = "127.0.0.1".
    let mut node_params =
        CertificateParams::new(vec!["127.0.0.1".to_owned()]).expect("node params");
    node_params
        .distinguished_name
        .push(DnType::CommonName, "127.0.0.1");
    let node_cert = node_params
        .signed_by(&node_key, &ca_cert, &ca_key)
        .expect("sign node cert");

    let der = CertificateDer::from(node_cert.der().to_vec());
    // The target node host is "127.0.0.1".
    assert!(
        verify_node_name_pin(
            &der,
            &NodeName::parse("n1@127.0.0.1").expect("valid node name")
        )
        .is_ok(),
        "a cert with CN matching the target host must be accepted by the CN/SAN pin"
    );
}

/// A cert with valid CA chain but a mismatched CN/SAN is rejected by the pin.
///
/// This is the core impersonation hazard: node A holds a cert issued by the
/// cluster CA for host "attacker.internal", then tries to connect to node B
/// at "victim.internal". CA verification passes (same CA); the CN/SAN pin
/// catches the mismatch and rejects the connection before the dist handshake.
///
/// OTP ref: `inet_tls_dist.erl verify_server/3` -- after chain validation the
/// `verify_fun` checks the cert identity against the expected peer host;
/// `{fail, Reason}` aborts the handshake.
#[test]
fn tls_cn_pin_mismatched_host_rejected() {
    use dreamvm_distribution::cn_san_verifier::verify_node_name_pin;
    use erly_symbols::NodeName;
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256,
    };
    use rustls::pki_types::CertificateDer;

    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("CA key");
    let mut ca_params = CertificateParams::new(vec![]).expect("CA params");
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "DREAM Pin Test CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");

    // Leaf cert issued for "attacker.internal", not the expected "victim.internal".
    let node_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("node key");
    let mut node_params =
        CertificateParams::new(vec!["attacker.internal".to_owned()]).expect("node params");
    node_params
        .distinguished_name
        .push(DnType::CommonName, "attacker.internal");
    let node_cert = node_params
        .signed_by(&node_key, &ca_cert, &ca_key)
        .expect("sign node cert");

    let der = CertificateDer::from(node_cert.der().to_vec());
    let result = verify_node_name_pin(
        &der,
        &NodeName::parse("victim@victim.internal").expect("valid node name"),
    );

    assert!(
        result.is_err(),
        "a cert with CN/SAN for a different host must be rejected by the pin \
         (impersonation hazard: CA-issued but not for this node)"
    );
    let err = result.unwrap_err();
    assert!(
        err.reason.contains("victim.internal"),
        "the rejection error must name the expected host so operators can diagnose it: {err:?}"
    );
}

/// A cert whose DNS SAN matches the target host is accepted even when the CN
/// does not match. SAN is checked first per the algorithm.
///
/// Scenario: a cert issued with CN = "ignored-cn" but DNS SAN =
/// "127.0.0.1". The SAN check fires first and accepts the connection. This
/// mirrors RFC 6125 identity checking where SANs override CN when present.
///
/// OTP ref: OTP's ssl library follows RFC 6125 for hostname matching.
#[test]
fn tls_san_pin_matching_host_accepted() {
    use dreamvm_distribution::cn_san_verifier::verify_node_name_pin;
    use erly_symbols::NodeName;
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256,
    };
    use rustls::pki_types::CertificateDer;

    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("CA key");
    let mut ca_params = CertificateParams::new(vec![]).expect("CA params");
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "DREAM Pin Test CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");

    // Leaf cert with SAN DNS = "127.0.0.1", CN = "ignored-cn".
    let node_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("node key");
    let mut node_params =
        CertificateParams::new(vec!["127.0.0.1".to_owned()]).expect("node params");
    node_params
        .distinguished_name
        .push(DnType::CommonName, "ignored-cn");
    let node_cert = node_params
        .signed_by(&node_key, &ca_cert, &ca_key)
        .expect("sign node cert");

    let der = CertificateDer::from(node_cert.der().to_vec());
    assert!(
        verify_node_name_pin(
            &der,
            &NodeName::parse("n1@127.0.0.1").expect("valid node name")
        )
        .is_ok(),
        "a cert with a DNS SAN matching the target host must be accepted \
         even when the CN does not match (SAN takes precedence)"
    );
}
