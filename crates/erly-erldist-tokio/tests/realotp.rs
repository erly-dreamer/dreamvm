//! Real-OTP integration tests for `erly-erldist-tokio`.
//!
//! These tests connect to a live Erlang node via the tokio async adapter.
//! They self-skip when the OTP toolchain is unavailable.
//!
//! Sibling-equivalence oracle (ADR 0016, inherited from `erly-erldist`):
//! both the blocking adapter (`erly-erldist-blocking`) and the tokio adapter
//! connect to the same OTP peer and complete the full handshake. This confirms
//! the tokio adapter drives the same sans-io state machine to the same
//! post-handshake state (same peer info, same negotiated flags).

use erly_erldist::{AsyncAdapter, DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_erldist_tokio::{ConnectOptions, connect};
use erly_otp_harness::{OtpFixture, OtpNodeSpec};
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_local_identity(name: &str, creation: u32) -> HandshakeIdentity {
    HandshakeIdentity::new(
        NodeName::parse(name).expect("static valid"),
        creation,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    )
}

fn make_acceptor_identity(name: &str, creation: u32) -> HandshakeIdentity {
    HandshakeIdentity::new(
        NodeName::parse(name).expect("static valid"),
        creation,
        HandshakeRole::Acceptor,
        DFlags::default(),
    )
}

fn make_static_initiator_identity(name: &str, creation: u32) -> HandshakeIdentity {
    HandshakeIdentity::new(
        NodeName::parse(name).expect("static valid"),
        creation,
        HandshakeRole::Initiator,
        DFlags::default(),
    )
}

fn fixture_connect_options(fixture: &OtpFixture) -> ConnectOptions {
    let epmd_opts = fixture.connect_options();
    ConnectOptions {
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], epmd_opts.epmd.port)),
        tick_intensity: 1000,
        ..ConnectOptions::default()
    }
}

// ---------------------------------------------------------------------------
// Test: basic connect, poll one slice, close.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn connect_poll_close() {
    let spec = OtpNodeSpec::new("erldist_tokio_basic");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain unavailable; skip.
    };

    let local = make_local_identity("erly_tokio_test@127.0.0.1", 1);
    let options = fixture_connect_options(&fixture);

    let mut conn = connect(
        &local,
        &fixture.peer_node_name(),
        "erly_testcookie",
        &options,
    )
    .await
    .expect("connect should succeed");

    assert!(!conn.peer().name.as_str().is_empty(), "peer name is empty");

    // Poll for one local tick slice. The fixture helper keeps the
    // OTP-compatible liveness window but shortens the idle poll cadence.
    let events = conn.poll().await.expect("poll should not error");
    let _ = events;

    conn.close().await.expect("close should succeed");
}

// ---------------------------------------------------------------------------
// Test: sibling-equivalence oracle (ADR 0016).
//
// Both the blocking and the tokio adapter connect to the same OTP peer and
// complete the full handshake. Post-handshake state (peer name, negotiated
// flags) must be identical between the two adapters.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sibling_equivalence_oracle() {
    use erly_erldist_blocking::{ConnectOptions as BlockingOpts, connect as blocking_connect};

    let spec = OtpNodeSpec::new("erldist_tokio_oracle");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain unavailable; skip.
    };

    let peer = fixture.peer_node_name().clone();

    // --- Blocking adapter ---
    let blocking_opts = {
        let fix_opts = fixture.connect_options();
        BlockingOpts {
            epmd: fix_opts.epmd.clone(),
            ..BlockingOpts::default()
        }
    };
    let local_blocking = make_local_identity("erly_tokio_oracle_b@127.0.0.1", 2);
    let blocking_conn = blocking_connect(&local_blocking, &peer, "erly_testcookie", &blocking_opts)
        .expect("blocking connect should succeed");

    let blocking_peer_name = blocking_conn.peer().name.clone();
    let blocking_flags = blocking_conn.negotiated_flags();

    // --- Tokio adapter ---
    let tokio_opts = fixture_connect_options(&fixture);
    let local_tokio = make_local_identity("erly_tokio_oracle_t@127.0.0.1", 3);
    let tokio_conn = connect(&local_tokio, &peer, "erly_testcookie", &tokio_opts)
        .await
        .expect("tokio connect should succeed");

    let tokio_peer_name = tokio_conn.peer().name.clone();
    let tokio_flags = tokio_conn.negotiated_flags();

    // Sibling-equivalence: both connected to the same peer node.
    assert_eq!(
        blocking_peer_name, tokio_peer_name,
        "blocking and tokio adapters connected to different peer names"
    );

    // Both should negotiate the same mandatory flag set for this OTP version.
    // We check that both have the same bits for the mandatory base (they may
    // differ on optional features if the two handshakes negotiated different
    // optional flags, but the mandatory set must match).
    assert_eq!(
        blocking_flags.bits() & erly_erldist::DFLAG_DIST_MANDATORY,
        tokio_flags.bits() & erly_erldist::DFLAG_DIST_MANDATORY,
        "blocking and tokio adapters negotiated different mandatory flags"
    );

    tokio_conn
        .close()
        .await
        .expect("tokio close should succeed");
    let _ = blocking_conn.close();
}

// ---------------------------------------------------------------------------
// Test: listener accept + peer-to-peer handshake (no EPMD needed).
//
// Exercises the acceptor path by pairing a tokio acceptor with a tokio
// initiator on loopback. No real OTP node required.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn listener_accept_no_epmd() {
    use erly_erldist_tokio::{AcceptOptions, bind_without_epmd, connect_at};

    let local_acceptor = make_acceptor_identity("erly_acceptor@127.0.0.1", 10);
    let local_initiator = make_static_initiator_identity("erly_initiator@127.0.0.1", 11);

    let listen_addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
    let accept_opts = AcceptOptions::default();
    let mut listener =
        bind_without_epmd(&local_acceptor, "erly_testcookie", listen_addr, accept_opts)
            .await
            .expect("bind_without_epmd should succeed");

    let listen_port = listener.listen_port();
    let connect_addr = std::net::SocketAddr::from(([127, 0, 0, 1], listen_port));
    let peer_name = NodeName::parse("erly_acceptor@127.0.0.1").expect("static valid");
    let connect_opts = ConnectOptions::default();

    let (accepted, initiated) = tokio::join!(
        listener.accept(),
        connect_at(
            connect_addr,
            &local_initiator,
            &peer_name,
            "erly_testcookie",
            &connect_opts,
        ),
    );

    let (server_conn, client_conn) = match (accepted, initiated) {
        (Ok(server_conn), Ok(client_conn)) => (server_conn, client_conn),
        (accepted, initiated) => panic!(
            "loopback accept/connect failed: accept={:?}, initiate={:?}",
            accepted.as_ref().err(),
            initiated.as_ref().err()
        ),
    };

    // Both ends should agree on the peer identity.
    assert_eq!(
        server_conn.peer().name.as_str(),
        local_initiator.node_name.as_str(),
        "server sees wrong initiator name"
    );
    assert_eq!(
        client_conn.peer().name.as_str(),
        local_acceptor.node_name.as_str(),
        "client sees wrong acceptor name"
    );
}
