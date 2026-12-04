//! Real-OTP integration tests for the plaintext tokio adapter.
//!
//! These tests connect to a live Erlang node via the tokio async adapter.
//! They self-skip when the OTP toolchain is unavailable.
//!
//! Sibling-equivalence oracle (ADR 0016):
//! both the blocking adapter and the tokio adapter
//! connect to the same OTP peer and complete the full handshake. This confirms
//! the tokio adapter drives the same sans-io state machine to the same
//! post-handshake state (same peer info, same negotiated flags).

use std::sync::OnceLock;

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec};
use erly_dist::tokio::{AcceptDecision, ConnectOptions, connect};
use erly_dist::{AsyncAdapter, DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

fn shared_readonly_otp_fixture() -> Option<&'static OtpFixture> {
    static FIXTURE: OnceLock<Option<OtpFixture>> = OnceLock::new();
    FIXTURE
        .get_or_init(|| {
            // The result is cached for the whole test process, so a transient
            // startup failure would poison every later fixture user; retry a
            // few times before caching the absence.
            for _ in 0..3 {
                if let Some(fixture) = OtpFixture::start(&OtpNodeSpec::new("erldist_tokio_shared"))
                {
                    return Some(fixture);
                }
            }
            None
        })
        .as_ref()
}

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
    let fixture = match shared_readonly_otp_fixture() {
        Some(f) => f,
        None => return, // toolchain unavailable; skip.
    };

    let local = make_local_identity("erly_tokio_test@127.0.0.1", 1);
    let options = fixture_connect_options(fixture);

    let mut conn = connect(
        &local,
        &fixture.peer_node_name(),
        "erly_testcookie",
        &options,
    )
    .await
    .expect("connect should succeed");

    assert!(!conn.peer().name.as_str().is_empty(), "peer name is empty");
    assert_ne!(
        conn.local_node_name().name(),
        "undefined",
        "dynamic initiator should adopt the OTP-assigned node name"
    );
    assert_ne!(
        conn.local_creation(),
        0,
        "dynamic initiator should adopt the OTP-assigned creation"
    );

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
    use erly_dist::blocking::{ConnectOptions as BlockingOpts, connect as blocking_connect};

    let fixture = match shared_readonly_otp_fixture() {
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
    let tokio_opts = fixture_connect_options(fixture);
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
        blocking_flags.bits() & erly_dist::DFLAG_DIST_MANDATORY,
        tokio_flags.bits() & erly_dist::DFLAG_DIST_MANDATORY,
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
    use erly_dist::tokio::{AcceptOptions, bind_without_epmd, connect_at};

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

    // Bound the joined pair so a regression cannot hang the test until the
    // runner-wide timeout with the diagnostics already lost.
    let (accepted, initiated) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            listener.accept(),
            connect_at(
                connect_addr,
                &local_initiator,
                &peer_name,
                "erly_testcookie",
                &connect_opts,
            ),
        )
    })
    .await
    .expect("loopback accept/connect must settle within 10 s");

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

// ---------------------------------------------------------------------------
// Test: bind adopts the EPMD-assigned creation.
//
// `bind` registers with a real private `epmd` and must overwrite the
// placeholder creation in the local identity with the value EPMD assigned in
// the `ALIVE2_X_RESP`. This is the analogue of OTP's
// `net_kernel:set_node(Node, Creation)` -> `erlang:setnode(Node, Creation)`
// (`lib/kernel/src/net_kernel.erl`), where the EPMD `register_node/3` creation
// becomes the node's own. A subsequently accepted connection's
// `local_creation()` must reflect it. Self-skips when `epmd` is unavailable.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bind_adopts_epmd_assigned_creation() {
    use dreamvm_test_support::otp_harness::{EpmdGuard, free_port};
    use erly_dist::tokio::{AcceptOptions, bind, connect_at};

    let epmd_port = free_port().expect("free_port: failed to allocate epmd port");
    let _epmd = match EpmdGuard::start(epmd_port) {
        Some(g) => g,
        None => return, // `epmd` not on PATH; skip.
    };

    // The placeholder creation a caller passes before registration. EPMD never
    // assigns a small creation (OTP avoids 0..=3), so observing anything other
    // than this placeholder proves the assigned value was adopted.
    const PLACEHOLDER_CREATION: u32 = 1;
    let local_acceptor = make_acceptor_identity("erly_creation@127.0.0.1", PLACEHOLDER_CREATION);

    let listen_addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
    let accept_opts = AcceptOptions {
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], epmd_port)),
        ..AcceptOptions::default()
    };

    // Retry the registration briefly: `EpmdGuard::start` does not block on the
    // daemon being ready to accept connections.
    let mut listener = None;
    let mut last_bind_error = None;
    for _ in 0..50 {
        match bind(
            &local_acceptor,
            "erly_testcookie",
            listen_addr,
            accept_opts.clone(),
        )
        .await
        {
            Ok(l) => {
                listener = Some(l);
                break;
            }
            Err(e) => {
                last_bind_error = Some(e);
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
        }
    }
    let mut listener = match listener {
        Some(l) => l,
        // EPMD is demonstrably up at this point, so exhausting the retries is
        // a bind failure worth reporting, not an availability skip.
        None => {
            panic!("bind never succeeded against a running epmd; last error: {last_bind_error:?}")
        }
    };

    let assigned = listener.creation();
    assert_ne!(
        assigned, PLACEHOLDER_CREATION,
        "listener must adopt the EPMD-assigned creation, not the placeholder"
    );
    assert_ne!(assigned, 0, "EPMD assigns a non-zero creation");

    // The node coordinator owns the final incarnation decision. It must be
    // able to restamp a registered listener before the first accept, after a
    // collision check that runs later than EPMD registration.
    const FINAL_CREATION: u32 = 0x0BAD_CAFE;
    listener.set_creation(FINAL_CREATION);
    assert_eq!(listener.creation(), FINAL_CREATION);

    // An accepted connection must carry the adopted creation as its
    // local_creation (the value embedded in pids/ports/refs minted for this
    // node over the wire -- external.c NEW_PID_EXT etc.).
    let listen_port = listener.epmd_registered_port();
    let connect_addr = std::net::SocketAddr::from(([127, 0, 0, 1], listen_port));
    let peer_name = NodeName::parse("erly_creation@127.0.0.1").expect("static valid");
    let local_initiator = make_static_initiator_identity("erly_creation_peer@127.0.0.1", 7);
    let connect_opts = ConnectOptions::default();

    // Bound the joined pair so a regression cannot hang the test until the
    // runner-wide timeout with the diagnostics already lost.
    let (accepted, initiated) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            listener.accept(),
            connect_at(
                connect_addr,
                &local_initiator,
                &peer_name,
                "erly_testcookie",
                &connect_opts,
            ),
        )
    })
    .await
    .expect("loopback accept/connect must settle within 10 s");

    let server_conn = match (accepted, initiated) {
        (Ok(server_conn), Ok(_client_conn)) => server_conn,
        (accepted, initiated) => panic!(
            "loopback accept/connect failed: accept={:?}, initiate={:?}",
            accepted.as_ref().err(),
            initiated.as_ref().err()
        ),
    };

    assert_eq!(
        server_conn.local_creation(),
        FINAL_CREATION,
        "accepted connection must advertise the pre-accept final creation"
    );
}

#[tokio::test]
async fn listener_accept_allow_simultaneous_no_epmd() {
    use erly_dist::tokio::{AcceptOptions, bind_without_epmd, connect_at};

    let local_acceptor = make_acceptor_identity("erly_sim_acceptor@127.0.0.1", 20);
    let local_initiator = make_static_initiator_identity("erly_sim_initiator@127.0.0.1", 21);

    let mut listener = bind_without_epmd(
        &local_acceptor,
        "erly_testcookie",
        "127.0.0.1:0".parse().unwrap(),
        AcceptOptions::default(),
    )
    .await
    .expect("bind_without_epmd should succeed");
    listener.set_accept_predicate(Box::new(|_| AcceptDecision::AllowSimultaneous));

    let connect_addr = std::net::SocketAddr::from(([127, 0, 0, 1], listener.listen_port()));
    let peer_name = NodeName::parse("erly_sim_acceptor@127.0.0.1").expect("static valid");
    let connect_opts = ConnectOptions::default();

    // Bound the joined pair so a regression cannot hang the test until the
    // runner-wide timeout with the diagnostics already lost.
    let (accepted, initiated) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            listener.accept(),
            connect_at(
                connect_addr,
                &local_initiator,
                &peer_name,
                "erly_testcookie",
                &connect_opts,
            ),
        )
    })
    .await
    .expect("loopback accept/connect must settle within 10 s");

    let (server_conn, client_conn) = match (accepted, initiated) {
        (Ok(server_conn), Ok(client_conn)) => (server_conn, client_conn),
        (accepted, initiated) => panic!(
            "allow_simultaneous handshake failed: accept={:?}, initiate={:?}",
            accepted.as_ref().err(),
            initiated.as_ref().err()
        ),
    };
    assert_eq!(server_conn.peer().name, local_initiator.node_name);
    assert_eq!(client_conn.peer().name, local_acceptor.node_name);
}

#[tokio::test]
async fn listener_accept_up_pending_no_epmd() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use erly_dist::tokio::{AcceptOptions, AliveResolution, bind_without_epmd, connect_at};

    let local_acceptor = make_acceptor_identity("erly_up_acceptor@127.0.0.1", 30);
    let local_initiator = make_static_initiator_identity("erly_up_initiator@127.0.0.1", 31);
    let resolver_called = Arc::new(AtomicBool::new(false));
    let resolver_flag = Arc::clone(&resolver_called);
    let accept_opts = AcceptOptions {
        wait_pending_resolver: Some(Arc::new(move |peer| {
            assert_eq!(peer.as_str(), "erly_up_initiator@127.0.0.1");
            resolver_flag.store(true, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        })),
        ..AcceptOptions::default()
    };

    let mut listener = bind_without_epmd(
        &local_acceptor,
        "erly_testcookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .expect("bind_without_epmd should succeed");
    listener.set_accept_predicate(Box::new(|_| AcceptDecision::UpPending));

    let connect_addr = std::net::SocketAddr::from(([127, 0, 0, 1], listener.listen_port()));
    let peer_name = NodeName::parse("erly_up_acceptor@127.0.0.1").expect("static valid");
    let connect_opts = ConnectOptions {
        alive_resolution: AliveResolution::Replace,
        ..ConnectOptions::default()
    };

    // Bound the joined pair so a regression cannot hang the test until the
    // runner-wide timeout with the diagnostics already lost.
    let (accepted, initiated) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            listener.accept(),
            connect_at(
                connect_addr,
                &local_initiator,
                &peer_name,
                "erly_testcookie",
                &connect_opts,
            ),
        )
    })
    .await
    .expect("loopback accept/connect must settle within 10 s");

    let (server_conn, client_conn) = match (accepted, initiated) {
        (Ok(server_conn), Ok(client_conn)) => (server_conn, client_conn),
        (accepted, initiated) => panic!(
            "up_pending handshake failed: accept={:?}, initiate={:?}",
            accepted.as_ref().err(),
            initiated.as_ref().err()
        ),
    };
    assert_eq!(server_conn.peer().name, local_initiator.node_name);
    assert_eq!(client_conn.peer().name, local_acceptor.node_name);
    assert!(resolver_called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn listener_accept_dynamic_name_no_epmd() {
    use std::sync::Arc;

    use erly_dist::tokio::{AcceptOptions, bind_without_epmd, connect_at};

    let local_acceptor = make_acceptor_identity("erly_dyn_acceptor@127.0.0.1", 40);
    let local_initiator = make_local_identity("undefined@127.0.0.1", 0);
    let assigned_name = NodeName::parse("dyn1@127.0.0.1").expect("static valid");
    let assigned_creation = 41;

    let accept_opts = AcceptOptions {
        dynamic_name_assigner: Some(Arc::new({
            let assigned_name = assigned_name.clone();
            move |host| {
                assert_eq!(host, "127.0.0.1");
                Some((assigned_name.clone(), assigned_creation))
            }
        })),
        ..AcceptOptions::default()
    };
    let mut listener = bind_without_epmd(
        &local_acceptor,
        "erly_testcookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .expect("bind_without_epmd should succeed");

    let connect_addr = std::net::SocketAddr::from(([127, 0, 0, 1], listener.listen_port()));
    let peer_name = NodeName::parse("erly_dyn_acceptor@127.0.0.1").expect("static valid");
    let connect_opts = ConnectOptions::default();

    // Bound the joined pair so a regression cannot hang the test until the
    // runner-wide timeout with the diagnostics already lost.
    let (accepted, initiated) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            listener.accept(),
            connect_at(
                connect_addr,
                &local_initiator,
                &peer_name,
                "erly_testcookie",
                &connect_opts,
            ),
        )
    })
    .await
    .expect("loopback accept/connect must settle within 10 s");

    let (server_conn, client_conn) = match (accepted, initiated) {
        (Ok(server_conn), Ok(client_conn)) => (server_conn, client_conn),
        (accepted, initiated) => panic!(
            "dynamic-name handshake failed: accept={:?}, initiate={:?}",
            accepted.as_ref().err(),
            initiated.as_ref().err()
        ),
    };
    assert_eq!(server_conn.peer().name, assigned_name);
    assert_eq!(server_conn.peer().creation, assigned_creation);
    assert_eq!(client_conn.local_node_name(), &assigned_name);
    assert_eq!(client_conn.local_creation(), assigned_creation);
}

#[tokio::test]
async fn listener_applies_predicate_to_dynamic_name_no_epmd() {
    use std::sync::Arc;

    use erly_dist::tokio::{AcceptOptions, DistTokioError, bind_without_epmd, connect_at};

    let local_acceptor = make_acceptor_identity("erly_dyn_reject_acceptor@127.0.0.1", 42);
    let local_initiator = make_local_identity("undefined@127.0.0.1", 0);
    let assigned_name = NodeName::parse("dyn_rejected@127.0.0.1").expect("static valid");
    let assigned_creation = 43;

    let accept_opts = AcceptOptions {
        dynamic_name_assigner: Some(Arc::new({
            let assigned_name = assigned_name.clone();
            move |_| Some((assigned_name.clone(), assigned_creation))
        })),
        ..AcceptOptions::default()
    };
    let mut listener = bind_without_epmd(
        &local_acceptor,
        "erly_testcookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .expect("bind_without_epmd should succeed");
    listener.set_accept_predicate(Box::new({
        let assigned_name = assigned_name.clone();
        move |name| {
            assert_eq!(name, &assigned_name);
            AcceptDecision::NotAllowed
        }
    }));

    let connect_addr = std::net::SocketAddr::from(([127, 0, 0, 1], listener.listen_port()));
    let peer_name = NodeName::parse("erly_dyn_reject_acceptor@127.0.0.1").expect("static valid");
    let connect_opts = ConnectOptions::default();

    // Bound the joined pair so a regression cannot hang the test until the
    // runner-wide timeout with the diagnostics already lost.
    let (accepted, initiated) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            listener.accept(),
            connect_at(
                connect_addr,
                &local_initiator,
                &peer_name,
                "erly_testcookie",
                &connect_opts,
            ),
        )
    })
    .await
    .expect("loopback accept/connect must settle within 10 s");

    match accepted {
        Err(DistTokioError::AcceptRefused {
            peer: Some(peer),
            decision: AcceptDecision::NotAllowed,
        }) => assert_eq!(peer, assigned_name),
        other => panic!("expected dynamic AcceptRefused, got {other:?}"),
    }
    assert!(
        matches!(initiated, Err(DistTokioError::PeerStatusNotAllowed)),
        "dynamic initiator should receive not_allowed; got {initiated:?}"
    );
}

#[tokio::test]
async fn listener_pending_handshake_limit_is_enforced() {
    use erly_dist::tokio::{AcceptOptions, DistTokioError, bind_without_epmd, connect_at};

    let local_acceptor = make_acceptor_identity("erly_limit_acceptor@127.0.0.1", 50);
    let local_initiator = make_static_initiator_identity("erly_limit_initiator@127.0.0.1", 51);
    let accept_opts = AcceptOptions {
        max_simultaneous_handshakes: 1,
        ..AcceptOptions::default()
    };
    let mut listener = bind_without_epmd(
        &local_acceptor,
        "erly_testcookie",
        "127.0.0.1:0".parse().unwrap(),
        accept_opts,
    )
    .await
    .expect("bind_without_epmd should succeed");

    let connect_addr = std::net::SocketAddr::from(([127, 0, 0, 1], listener.listen_port()));
    let peer_name = NodeName::parse("erly_limit_acceptor@127.0.0.1").expect("static valid");
    let connect_opts = ConnectOptions::default();

    let initiated = tokio::spawn({
        let local_initiator = local_initiator.clone();
        let peer_name = peer_name.clone();
        async move {
            connect_at(
                connect_addr,
                &local_initiator,
                &peer_name,
                "erly_testcookie",
                &connect_opts,
            )
            .await
        }
    });
    // Bound the socket accept so a regression cannot hang before any
    // phase-local diagnostic exists.
    let pending = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        listener.accept_handshake(),
    )
    .await
    .expect("first socket accepted within 10 s")
    .expect("first socket accepted");
    let err = match listener.accept_handshake().await {
        Ok(_) => panic!("second pending handshake should exceed the limit"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        DistTokioError::TooManyPendingHandshakes { limit: 1 }
    ));

    // Bound the pending-handshake completion so a regression cannot hang
    // here with no phase-local diagnostic.
    let server_conn = tokio::time::timeout(std::time::Duration::from_secs(10), pending.complete())
        .await
        .expect("first handshake must complete within 10 s")
        .expect("first handshake completes");
    let client_conn = tokio::time::timeout(std::time::Duration::from_secs(10), initiated)
        .await
        .expect("initiator task must join within 10 s")
        .expect("initiator task joins")
        .expect("initiator handshake completes");
    assert_eq!(server_conn.peer().name, local_initiator.node_name);
    assert_eq!(client_conn.peer().name, local_acceptor.node_name);
}

// ---------------------------------------------------------------------------
// Test: a bulk message from a real OTP sender drains without a read per park.
//
// The differential leg of the in-crate regression test: a live OTP node does
// the fragmenting and the pacing, so this exercises the receive path against
// the real `DFLAG_FRAGMENTS` producer rather than erly's own encoder.
// ---------------------------------------------------------------------------

/// A 10 MiB message from a real OTP node must surface within a handful of
/// polls, not one 4 KiB read per park.
///
/// Before the read loop landed, `poll` returned an empty vector for every read
/// that decoded nothing -- every read mid-frame, and every read that completed
/// a fragment OTP's reassembly buffers. A driver that parks between polls (this
/// loop, and every multi-peer serve loop) believed the peer was quiet and slept
/// with the next chunk already in the socket buffer. Measured on the in-crate
/// harness: 135.3 s and 2643 polls before, 14 ms and 1 poll after.
#[tokio::test]
async fn bulk_message_from_otp_drains_without_a_read_per_park() {
    use std::time::{Duration, Instant};

    use erly_dist::{DistEvent, DistMessage};
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    const PAYLOAD: usize = 10 * 1024 * 1024;
    const READ_WINDOW: Duration = Duration::from_millis(50);
    const PARK: Duration = Duration::from_millis(50);

    // A registered process on the peer that answers `{From, Size}` with a
    // `Size`-byte binary. OTP fragments anything over `ERTS_DIST_FRAGMENT_SIZE`
    // (64 KiB, `erts/emulator/beam/dist.h`), so 10 MiB arrives as ~160
    // fragments none of which decode until the last.
    let spec = OtpNodeSpec::new("erldist_tokio_bulk").eval(
        "register(bulk_source, spawn(fun L() -> \
             receive {From, Size} -> From ! binary:copy(<<0>>, Size), L() end \
         end)), timer:sleep(infinity).",
    );
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain unavailable; skip.
    };
    assert!(
        fixture.wait_for_registered_name("bulk_source", Duration::from_secs(10)),
        "the peer's bulk_source process never registered"
    );

    let local = make_local_identity("erly_tokio_bulk@127.0.0.1", 1);
    let options = fixture_connect_options(&fixture);
    let mut conn = connect(
        &local,
        &fixture.peer_node_name(),
        fixture.cookie(),
        &options,
    )
    .await
    .expect("connect should succeed");

    assert!(
        conn.negotiated_flags().contains(DFlag::Fragments),
        "precondition: the peer must negotiate DFLAG_FRAGMENTS for this to be \
         the fragmented-receive path"
    );

    // Ask for the payload. The reply target is a pid on *our* node with the
    // creation the handshake established, so OTP routes the answer back over
    // this connection.
    let reply_to = Pid::new(
        Atom::known(conn.local_node_name().as_str()),
        1,
        0,
        conn.local_creation(),
    );
    conn.send(DistMessage::RegSend {
        from: reply_to.clone(),
        to_name: Atom::known("bulk_source"),
        message: Term::Tuple(vec![
            Term::Pid(reply_to),
            Term::Integer(i32::try_from(PAYLOAD).expect("payload fits an i32")),
        ]),
        trace_token: None,
    })
    .await
    .expect("request the bulk payload");

    let start = Instant::now();
    let mut polls = 0_u32;
    let events = loop {
        polls += 1;
        let events = conn.poll_with_timeout(READ_WINDOW).await.expect("poll");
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

    // One read per poll would need `PAYLOAD / 4096` polls (~2600 here); the
    // bound is loose enough for a loaded machine booting an OTP node alongside
    // and still fails a revert by more than two orders of magnitude.
    assert!(
        polls <= 64,
        "a {PAYLOAD}-byte message from OTP took {polls} polls ({elapsed:?}); \
         the read path is draining one buffer per poll instead of until the \
         codec decodes something"
    );

    // OTP 28+ negotiates `DFLAG_SEND_SENDER`, so the reply arrives as
    // `SEND_SENDER` rather than `SEND`; both carry the payload the same way.
    // Nothing here formats the term: a `{:?}` of a 10 MiB binary is a 30 MB
    // test log.
    let payload_len = match events.as_slice() {
        [DistEvent::Message(msg)] => match msg.as_ref() {
            DistMessage::Send {
                message: Term::Binary(bytes),
                ..
            }
            | DistMessage::SendSender {
                message: Term::Binary(bytes),
                ..
            } => bytes.len(),
            _ => panic!("expected a SEND / SEND_SENDER carrying a binary"),
        },
        events => panic!("expected one message event, got {}", events.len()),
    };
    assert_eq!(payload_len, PAYLOAD, "payload length");

    conn.close().await.expect("close should succeed");
}
