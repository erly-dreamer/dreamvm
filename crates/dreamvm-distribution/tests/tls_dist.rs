//! TLS distribution integration tests (v0.5 C5).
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
//!    `router::route_message` path as a plaintext peer.
//! 2. **`tls_wrong_ca_peer_is_rejected`** -- an initiator whose client cert is
//!    signed by a *different* CA than the acceptor trusts is rejected at the TLS
//!    handshake (the mutual-TLS node-auth gate), so no `PeerConnection` is
//!    established. This is the mTLS / peer-verification half: a peer presenting
//!    the wrong cert never reaches the dist handshake.
//!
//! Both run a private `epmd` (the C5 acceptor's `bind` registers with EPMD just
//! like the plaintext path) and generate fresh certs in-test via `rcgen`. They
//! self-skip when `epmd` is absent on PATH (headless CI convention).
//!
//! # OTP reference
//!
//! `lib/ssl/src/inet_tls_dist.erl`: the TLS distribution module runs the
//! `dist_util` handshake over an `ssl:connect` / `ssl:transport_accept` +
//! `ssl:handshake` socket. `verify => verify_peer` + `fail_if_no_peer_cert =>
//! true` (the `ssl_dist_opts`) is the mutual-TLS node authentication a wrong-CA
//! peer fails at `ssl:handshake/2`, before the dist handshake begins.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::{DistClient, DistError, DistServer, DistTlsConfig};
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_term::{Repr, Term};

mod common;
use common::TlsCertFiles;
use dreamvm_test_epmd::{EpmdGuard, epmd_available, free_port};

const COOKIE: &str = "tlsdistcookie";

/// Start a private epmd, returning the guard + its address, or `None` to skip.
fn start_epmd() -> Option<(EpmdGuard, SocketAddr)> {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping TLS dist test");
        return None;
    }
    let port = free_port();
    let daemon = EpmdGuard::start(port)?;
    let addr = daemon.addr();
    Some((daemon, addr))
}

/// Full mutual-TLS round-trip: DREAM dials DREAM over TLS, a SEND routes.
///
/// Multi-thread runtime: the initiator's TLS handshake (spawned task) and the
/// acceptor's TLS handshake (this task) must make progress simultaneously --
/// rustls drives both directions of the handshake concurrently -- and the
/// initiator also runs a blocking EPMD `port_please` lookup. A current-thread
/// runtime can starve one side; the multi-thread flavor matches how the real
/// DREAM scheduler runs distribution.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_mutual_auth_roundtrip() {
    let Some((_daemon, epmd_addr)) = start_epmd() else {
        return;
    };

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
            .connect_peer("dream_tls_acc@127.0.0.1")
            .await
            .expect("TLS initiator handshake must complete");
        (client, peer)
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("TLS acceptor handshake must complete");
    assert_eq!(node_key, "dream_tls_init@127.0.0.1");
    assert!(
        server.is_connected(&node_key),
        "the acceptor must hold the established TLS peer"
    );

    let (_client, mut peer) = dialer.await.expect("dialer task must not panic");
    assert!(
        peer.conn.is_tls(),
        "the initiator's established connection must be TLS-protected"
    );

    // The initiator sends a SEND addressed to the acceptor's local pid; the
    // acceptor's `poll_all` routes it into the mailbox via the same
    // `router::route_message` path a plaintext peer uses.
    let msg = Term(Repr::Int(4242));
    peer.send_term(&target_pid, &msg, None, None, &atom_table)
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
    assert_eq!(proc.mailbox.len(), 1, "routed SEND lands in the mailbox");

    let _ = peer.conn.close().await;
}

/// A peer whose client cert is signed by a different CA is rejected at the TLS
/// handshake (mutual-TLS node auth), before the dist handshake.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_wrong_ca_peer_is_rejected() {
    let Some((_daemon, epmd_addr)) = start_epmd() else {
        return;
    };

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

    let dialer = tokio::spawn(async move { client.connect_peer("dream_tls_acc2@127.0.0.1").await });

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
