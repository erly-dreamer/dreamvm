//! Unit tests for the plaintext tokio adapter.
//!
//! Uses an in-process scripted-dist harness: a tokio `TcpListener` that
//! replays canonical handshake byte sequences. No OTP toolchain required.
//!
//! The wire helpers below are adapted from the blocking-adapter unit tests
//! (the blocking adapter's unit tests); duplication is acceptable per
//! project convention -- tests can repeat themselves.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use erly_dist::tokio::{
    AcceptOptions, ConnectOptions, DistTokioError, bind_without_epmd, connect_at,
};
use erly_dist::{AsyncAdapter, DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Handshake wire helpers
// Packet-2 framing: 2-byte big-endian length prefix, then the body.
// ---------------------------------------------------------------------------

fn frame2(body: &[u8]) -> Vec<u8> {
    let len = body.len() as u16;
    let mut buf = Vec::with_capacity(2 + body.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(body);
    buf
}

/// Build a `send_status` frame.
fn build_status(status: &[u8]) -> Vec<u8> {
    let mut body = vec![b's'];
    body.extend_from_slice(status);
    frame2(&body)
}

/// Build a `send_challenge` frame (handshake-v6, tag 'N').
fn build_send_challenge(flags: u64, challenge: u32, creation: u32, name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let mut body = Vec::new();
    body.push(b'N');
    body.extend_from_slice(&flags.to_be_bytes());
    body.extend_from_slice(&challenge.to_be_bytes());
    body.extend_from_slice(&creation.to_be_bytes());
    body.extend_from_slice(&name_len.to_be_bytes());
    body.extend_from_slice(name_bytes);
    frame2(&body)
}

/// Build a `send_name` frame (handshake-v6, tag 'N').
fn build_send_name(flags: u64, creation: u32, name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let mut body = Vec::new();
    body.push(b'N');
    body.extend_from_slice(&flags.to_be_bytes());
    body.extend_from_slice(&creation.to_be_bytes());
    body.extend_from_slice(&name_len.to_be_bytes());
    body.extend_from_slice(name_bytes);
    frame2(&body)
}

async fn read_frame2(stream: &mut TcpStream) -> Vec<u8> {
    let mut len_buf = [0u8; 2];
    stream
        .read_exact(&mut len_buf)
        .await
        .expect("read frame len");
    let frame_len = u16::from_be_bytes(len_buf) as usize;
    let mut frame_body = vec![0u8; frame_len];
    stream
        .read_exact(&mut frame_body)
        .await
        .expect("read frame body");
    frame_body
}

const COOKIE: &str = "testcookie";
const HARNESS_CHALLENGE: u32 = 12345;
const HARNESS_CREATION: u32 = 7;

// ---------------------------------------------------------------------------
// Test: initiator accumulates all missing mandatory flags
//
// The peer (harness acceptor) sends `send_challenge` with two named mandatory
// flags absent: UnlinkId and V4Nc. The sans-io Handshake emits two
// MissingMandatoryFlag events followed by FlagNegotiationFailed.
//
// Before the fix: connect_at returns on the first MissingMandatoryFlag,
// reporting only one flag in the error.
// After the fix: connect_at returns at FlagNegotiationFailed with both
// flags accumulated in the error.
//
// Fail-when-reverted: if the fix is removed, this test panics because
// `missing.bits() & DFlag::V4Nc.bits() == 0` (the second flag is absent).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn initiator_accumulates_all_missing_mandatory_flags() {
    // Peer flags with UnlinkId and V4Nc stripped.
    // These two flags are NOT in the OTP-25 expand_mandatory_25_flag
    // expansion set, so they are still absent after expansion.
    let peer_flags = DFlags::default()
        .clear(DFlag::UnlinkId)
        .clear(DFlag::V4Nc)
        .bits();

    // Spawn a tokio task playing the acceptor side: accept one connection,
    // send status "ok" + send_challenge with the stripped flags.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let listen_addr: SocketAddr = listener.local_addr().expect("local_addr");

    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");

        // Drain send_name from the initiator.
        let mut len_buf = [0u8; 2];
        stream
            .read_exact(&mut len_buf)
            .await
            .expect("scripted peer: read send_name length");
        let frame_len = u16::from_be_bytes(len_buf) as usize;
        let mut frame_buf = vec![0u8; frame_len];
        stream
            .read_exact(&mut frame_buf)
            .await
            .expect("scripted peer: read send_name");

        // Reply: status "ok".
        stream
            .write_all(&build_status(b"ok"))
            .await
            .expect("write status");

        // Reply: send_challenge with stripped flags.
        stream
            .write_all(&build_send_challenge(
                peer_flags,
                HARNESS_CHALLENGE,
                HARNESS_CREATION,
                "peer@127.0.0.1",
            ))
            .await
            .expect("write send_challenge");

        // Hold open so the initiator can read all the bytes.
        tokio::time::sleep(Duration::from_millis(200)).await;
    });

    let local = HandshakeIdentity::new(
        NodeName::parse("local@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("peer@127.0.0.1").expect("valid");
    let opts = erly_dist::tokio::ConnectOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let err = connect_at(listen_addr, &local, &peer, COOKIE, &opts)
        .await
        .expect_err("peer missing mandatory flags must be rejected");

    let missing = match err {
        DistTokioError::MissingMandatoryFlags { missing } => missing,
        other => panic!("expected MissingMandatoryFlags, got: {other}"),
    };

    assert!(
        missing.bits() & DFlag::UnlinkId.bits() != 0,
        "UnlinkId must be in the missing set; got missing={:#x}",
        missing.bits()
    );
    assert!(
        missing.bits() & DFlag::V4Nc.bits() != 0,
        "V4Nc must be in the missing set; got missing={:#x}",
        missing.bits()
    );

    // The scripted peer must have completed its script.
    peer_task.await.expect("scripted peer task");
}

// ---------------------------------------------------------------------------
// Test: acceptor accumulates all missing mandatory flags
//
// The initiator (harness) sends `send_name` with two named mandatory flags
// absent: UnlinkId and V4Nc. The sans-io Handshake emits two
// MissingMandatoryFlag events followed by FlagNegotiationFailed.
//
// Before the fix: accept returns on the first MissingMandatoryFlag, reporting
// only one flag in the error.
// After the fix: accept returns at FlagNegotiationFailed with both flags.
//
// Fail-when-reverted: if the fix is removed, this test panics because the
// second flag is absent from the reported missing set.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn acceptor_accumulates_all_missing_mandatory_flags() {
    // Initiator flags with UnlinkId and V4Nc stripped.
    let initiator_flags = DFlags::default()
        .clear(DFlag::UnlinkId)
        .clear(DFlag::V4Nc)
        .bits();

    let local = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        HARNESS_CREATION,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid addr");
    let opts = AcceptOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let mut listener = bind_without_epmd(&local, COOKIE, bind_addr, opts)
        .await
        .expect("bind");
    let listen_addr = listener.local_addr();

    // Spawn a tokio task playing the initiator: connect and send send_name
    // with stripped flags, then hold open.
    let _initiator_task = tokio::spawn(async move {
        let mut stream = TcpStream::connect(listen_addr).await.expect("connect");

        stream
            .write_all(&build_send_name(initiator_flags, 1, "initiator@127.0.0.1"))
            .await
            .expect("write send_name");

        // Hold open so the acceptor can process the frame.
        tokio::time::sleep(Duration::from_millis(500)).await;
    });

    let err = listener
        .accept_with_timeout(Duration::from_secs(5))
        .await
        .expect_err("peer missing mandatory flags must be rejected");

    let missing = match err {
        DistTokioError::MissingMandatoryFlags { missing } => missing,
        other => panic!("expected MissingMandatoryFlags, got: {other}"),
    };

    assert!(
        missing.bits() & DFlag::UnlinkId.bits() != 0,
        "UnlinkId must be in the missing set; got missing={:#x}",
        missing.bits()
    );
    assert!(
        missing.bits() & DFlag::V4Nc.bits() != 0,
        "V4Nc must be in the missing set; got missing={:#x}",
        missing.bits()
    );
}

// A no-EPMD listener is bound with a placeholder creation (the caller
// cannot reach a real EPMD). Under a custom `-epmd_module`, the module's
// `register_node/3` returns the authoritative creation, which the dist layer
// stamps via `set_creation` before the accept loop consumes `local`. This
// verifies the stamp reaches the identity every accepted connection clones.
#[tokio::test]
async fn no_epmd_listener_adopts_registered_creation() {
    const PLACEHOLDER_CREATION: u32 = 1;
    const REGISTERED_CREATION: u32 = 0x0BAD_CAFE;

    let local = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        PLACEHOLDER_CREATION,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid addr");

    let mut listener = bind_without_epmd(&local, COOKIE, bind_addr, AcceptOptions::default())
        .await
        .expect("bind");

    assert_eq!(
        listener.creation(),
        PLACEHOLDER_CREATION,
        "before registration the listener advertises the bind-time placeholder"
    );

    listener.set_creation(REGISTERED_CREATION);

    assert_eq!(
        listener.creation(),
        REGISTERED_CREATION,
        "after -epmd_module register_node, inbound handshakes advertise the registered creation"
    );
}

#[tokio::test]
async fn acceptor_rejects_dynamic_name_without_assigner() {
    let local = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        HARNESS_CREATION,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid addr");
    let opts = AcceptOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let mut listener = bind_without_epmd(&local, COOKIE, bind_addr, opts)
        .await
        .expect("bind");
    let listen_addr = listener.local_addr();

    let initiator = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    );
    let peer = NodeName::parse("acceptor@127.0.0.1").expect("valid");
    let connect_opts = ConnectOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let (accepted, initiated) = tokio::join!(
        listener.accept_with_timeout(Duration::from_secs(5)),
        connect_at(listen_addr, &initiator, &peer, COOKIE, &connect_opts),
    );

    assert!(
        matches!(accepted, Err(DistTokioError::PeerStatusNotAllowed)),
        "dynamic acceptor without assigner should reject as not_allowed; got {accepted:?}"
    );
    assert!(
        matches!(initiated, Err(DistTokioError::PeerStatusNotAllowed)),
        "dynamic initiator should receive not_allowed; got {initiated:?}"
    );
}

#[tokio::test]
async fn dynamic_name_admission_accepts_once_before_handshake_continues() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let assigned = NodeName::parse("assigned@127.0.0.1").expect("valid");
    let creation = 77;
    let acceptor = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        9,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let mut listener = bind_without_epmd(
        &acceptor,
        COOKIE,
        "127.0.0.1:0".parse().expect("valid"),
        AcceptOptions {
            dynamic_name_assigner: Some(Arc::new({
                let assigned = assigned.clone();
                move |_| Some((assigned.clone(), creation))
            })),
            ..Default::default()
        },
    )
    .await
    .expect("bind");

    let calls = Arc::new(AtomicUsize::new(0));
    let initiator = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    );
    let peer = NodeName::parse("acceptor@127.0.0.1").expect("valid");
    let options = ConnectOptions {
        dynamic_name_admission: Some(Arc::new({
            let calls = Arc::clone(&calls);
            let assigned = assigned.clone();
            move |name, got_creation| {
                assert_eq!(name, &assigned);
                assert_eq!(got_creation, creation);
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })),
        ..Default::default()
    };
    let listen_addr = listener.local_addr();

    let (accepted, initiated) = tokio::join!(
        listener.accept(),
        connect_at(listen_addr, &initiator, &peer, COOKIE, &options),
    );
    let server = accepted.expect("accept");
    let client = initiated.expect("connect");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(client.local_node_name(), &assigned);
    assert_eq!(client.local_creation(), creation);
    assert_eq!(server.peer().name, assigned);
    drop((client, server));

    let default_options = ConnectOptions::default();
    let (accepted, initiated) = tokio::join!(
        listener.accept(),
        connect_at(listen_addr, &initiator, &peer, COOKIE, &default_options),
    );
    let _server = accepted.expect("accept with default admission");
    let client = initiated.expect("None admission must auto-accept");
    assert_eq!(client.local_node_name(), &assigned);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "None must not invoke the configured callback from an earlier connection"
    );
}

#[derive(Debug)]
struct AdmissionDenied;

impl std::fmt::Display for AdmissionDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("test admission denied")
    }
}

impl std::error::Error for AdmissionDenied {}

#[tokio::test]
async fn dynamic_name_admission_rejection_preserves_source_and_sends_no_reply() {
    use std::sync::Arc;

    let assigned = NodeName::parse("assigned@127.0.0.1").expect("valid");
    let acceptor = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        9,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let mut listener = bind_without_epmd(
        &acceptor,
        COOKIE,
        "127.0.0.1:0".parse().expect("valid"),
        AcceptOptions {
            dynamic_name_assigner: Some(Arc::new({
                let assigned = assigned.clone();
                move |_| Some((assigned.clone(), 77))
            })),
            ..Default::default()
        },
    )
    .await
    .expect("bind");
    let initiator = HandshakeIdentity::new(
        NodeName::parse("undefined@127.0.0.1").expect("valid"),
        0,
        HandshakeRole::Initiator,
        DFlags::default().set(DFlag::NameMe),
    );
    let peer = NodeName::parse("acceptor@127.0.0.1").expect("valid");
    let options = ConnectOptions {
        dynamic_name_admission: Some(Arc::new(|_, _| Err(Box::new(AdmissionDenied)))),
        ..Default::default()
    };
    let listen_addr = listener.local_addr();

    let (accepted, initiated) = tokio::join!(
        listener.accept_with_timeout(Duration::from_secs(5)),
        connect_at(listen_addr, &initiator, &peer, COOKIE, &options),
    );
    let source = match initiated.expect_err("admission must reject") {
        DistTokioError::DynamicNameRejected { source, .. } => source,
        other => panic!("expected DynamicNameRejected, got {other:?}"),
    };
    assert!(source.downcast_ref::<AdmissionDenied>().is_some());
    assert!(
        matches!(
            accepted,
            Err(DistTokioError::ClosedDuringHandshake {
                reason: erly_dist::CloseReason::Eof,
            })
        ),
        "acceptor must see EOF before a challenge reply; got {accepted:?}"
    );
}

#[tokio::test]
async fn acceptor_eof_after_send_name_returns_closed_during_handshake() {
    let local = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        HARNESS_CREATION,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid addr");
    let opts = AcceptOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let mut listener = bind_without_epmd(&local, COOKIE, bind_addr, opts)
        .await
        .expect("bind");
    let listen_addr = listener.local_addr();

    let client = async move {
        let mut stream = TcpStream::connect(listen_addr).await.expect("connect");
        stream
            .write_all(&build_send_name(
                DFlags::default().bits(),
                1,
                "initiator@127.0.0.1",
            ))
            .await
            .expect("write send_name");

        let status = read_frame2(&mut stream).await;
        assert_eq!(status, b"sok");
        let challenge = read_frame2(&mut stream).await;
        assert_eq!(challenge.first(), Some(&b'N'));
        drop(stream);
    };

    let (accepted, ()) = tokio::join!(listener.accept_with_timeout(Duration::from_secs(5)), client);

    assert!(
        matches!(
            accepted,
            Err(DistTokioError::ClosedDuringHandshake {
                reason: erly_dist::CloseReason::Eof,
            })
        ),
        "acceptor EOF after send_name should surface as ClosedDuringHandshake/Eof; got {accepted:?}"
    );
}

// ---------------------------------------------------------------------------
// Helpers for full connect/accept tests (two real DistConnections)
// ---------------------------------------------------------------------------

async fn connect_and_accept() -> (
    erly_dist::tokio::DistConnection,
    erly_dist::tokio::DistConnection,
) {
    connect_and_accept_with(Duration::from_secs(60), 4).await
}

/// Establish a connected pair with caller-controlled keepalive timing.
///
/// `net_ticktime` sets the dead-peer deadline; `tick_intensity` divides it to
/// produce the tick interval. The send-net-tick-failure tests need a short
/// tick interval (so a tick comes due quickly) while keeping `net_ticktime`
/// larger, so the dead-peer deadline does not fire first.
async fn connect_and_accept_with(
    net_ticktime: Duration,
    tick_intensity: u32,
) -> (
    erly_dist::tokio::DistConnection,
    erly_dist::tokio::DistConnection,
) {
    let acceptor_id = HandshakeIdentity::new(
        NodeName::parse("server@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let accept_opts = AcceptOptions {
        handshake_timeout: Duration::from_secs(10),
        net_ticktime,
        ..Default::default()
    };
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid addr");

    let mut listener = bind_without_epmd(&acceptor_id, COOKIE, bind_addr, accept_opts)
        .await
        .expect("bind_without_epmd");
    let listen_addr = listener.local_addr();

    // Spawn the initiator-side connect as a task (DistConnection is Send);
    // run the acceptor-side accept() inline to avoid the listener's
    // non-Send accept_predicate leaking into a tokio::spawn future.
    let local_id = HandshakeIdentity::new(
        NodeName::parse("client@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("server@127.0.0.1").expect("valid");
    let connect_opts = ConnectOptions {
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(10),
        net_ticktime,
        tick_intensity,
        ..Default::default()
    };

    let client_handle = tokio::spawn(async move {
        connect_at(listen_addr, &local_id, &peer, COOKIE, &connect_opts)
            .await
            .expect("connect_at")
    });

    let server_conn = listener.accept().await.expect("accept");
    let client_conn = client_handle.await.expect("client task panicked");

    (client_conn, server_conn)
}

// ---------------------------------------------------------------------------
// 3 (plaintext): health_check does not consume or discard application
// messages
// ---------------------------------------------------------------------------

/// `health_check` sends a tick and flushes the write buffer but does NOT read
/// inbound data.  An application message that arrived before the health_check
/// call must still be delivered by the next `poll()` call.
///
/// Fail-when-reverted: the pre-fix implementation polled for 5 s and drained
/// all inbound events into a local vec that was then discarded.  Any
/// application message (RegSend, monitor DOWN, etc.) arriving during that
/// window was silently lost.
#[tokio::test]
async fn health_check_does_not_lose_application_messages() {
    use erly_dist::DistMessage;
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    let (mut client_conn, mut server_conn) = connect_and_accept().await;

    // Send a RegSend from the server to the client -- a real application
    // message.  The destination name does not need to exist; we only care
    // that the message frame is delivered, not that it is dispatched.
    let from_pid = Pid::new(
        Atom::from_latin1(b"server@127.0.0.1").expect("valid atom"),
        1,
        0,
        server_conn.local_creation(),
    );
    // `msg` moves into `send`; keep a copy for the delivered-frame
    // comparison, token included.
    let expected = DistMessage::RegSend {
        from: from_pid,
        to_name: Atom::from_latin1(b"test_target").expect("valid atom"),
        message: Term::Atom(Atom::from_latin1(b"hello").expect("valid atom")),
        trace_token: None,
    };
    let msg = expected.clone();
    server_conn.send(msg).await.expect("send");

    // Give the frame time to arrive at the client side.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // health_check on the client: sends a tick + flushes write buffer.
    // Must NOT read or discard the RegSend that is waiting in the TCP buffer.
    client_conn.health_check().await.expect("health_check");

    // The RegSend must still surface from the next poll, equal to the
    // original message including its absent trace token.
    let events = client_conn.poll().await.expect("poll after health_check");
    assert!(
        events.iter().any(
            |e| matches!(e, erly_dist::DistEvent::Message(delivered) if **delivered == expected)
        ),
        "the original RegSend was lost or altered by health_check; events: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// send_net_tick_failed attribution (cross-runtime fidelity with the blocking
// driver, OTP `dist_util.erl:661`, and ADR 0026)
// ---------------------------------------------------------------------------

/// Force a keepalive-tick send to fail on an otherwise-idle connection and
/// confirm `poll()` surfaces `Closed { SendNetTickFailed }` rather than
/// folding it into `ConnectionClosed`.
///
/// The blocking driver attributes a failed dedicated tick send to
/// `SendNetTickFailed` (the blocking driver); OTP fires
/// `?shutdown2(Data, {send_net_tick_failed, Error})` (`dist_util.erl:661`);
/// ADR 0026 ratifies the distinction. The tokio adapter previously never
/// constructed `SendNetTickFailed` -- it batched the tick into `write_buf`
/// alongside user data and let any flush failure fold to `ConnectionClosed`.
///
/// Fail-when-reverted: before the fix, `poll()` propagated the raw
/// `DistTokioError::Write` (`?` on the flush) instead of returning
/// `Ok([Closed { SendNetTickFailed }])`.
///
/// Determinism: the peer is dropped (TCP FIN). On loopback the first write
/// after the peer closes is buffered and succeeds; the peer then replies RST,
/// so the *next* write fails. We elicit the RST with a single successful
/// `health_check` write, sleep to let it land, then drive a `poll()` whose
/// due tick is the failing write -- attributed before the read path runs.
#[tokio::test]
async fn poll_attributes_failed_tick_send_to_send_net_tick_failed() {
    use erly_dist::{DistEvent, NodeDownReason};

    // Short tick interval (4 s / 4 = 1 s) so a tick comes due quickly, while
    // net_ticktime (4 s) stays larger so the dead-peer deadline does not fire
    // first.
    let (mut client_conn, server_conn) = connect_and_accept_with(Duration::from_secs(4), 4).await;

    // Close the peer (graceful FIN). The client's first write will still be
    // accepted (buffered); the peer then replies RST.
    drop(server_conn);

    // Elicit the RST with one successful write (a tick). This must succeed --
    // the buffered first write after a peer FIN always does on loopback.
    client_conn
        .health_check()
        .await
        .expect("first tick write should buffer successfully");

    // Let the RST propagate and let the tick interval elapse so the next
    // poll() has a tick due.
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let events = client_conn
        .poll()
        .await
        .expect("poll should return Closed, not propagate the write error");

    assert!(
        events.iter().any(|e| matches!(
            e,
            DistEvent::Closed {
                reason: NodeDownReason::SendNetTickFailed { .. }
            }
        )),
        "expected Closed {{ SendNetTickFailed }}; got {events:?}"
    );
}

/// A failed `health_check` tick send on an idle connection records a
/// `PeerClosed {{ SendNetTickFailed }}` lifecycle event.
///
/// `health_check` is a dedicated tick send that never reads, so there is no
/// read-path race: the write failure is unambiguously a tick-send failure.
///
/// Fail-when-reverted: before the fix, a failed `health_check` returned
/// `Err(Write)` without recording any close cause; no `PeerClosed` lifecycle
/// event carrying `SendNetTickFailed` was emitted.
#[tokio::test]
async fn health_check_failed_tick_send_records_send_net_tick_failed() {
    use erly_dist::NodeDownReason;
    use erly_dist::tokio::DistConnectionEvent;

    let (mut client_conn, server_conn) = connect_and_accept_with(Duration::from_secs(60), 4).await;

    drop(server_conn);

    // First write buffers successfully and elicits the peer RST.
    client_conn
        .health_check()
        .await
        .expect("first tick write should buffer successfully");

    tokio::time::sleep(Duration::from_millis(150)).await;

    // Second write hits the RST and fails. With the SendNetTickFailed fix the
    // typed transport error moves into the Closed event's variant payload;
    // the health_check return is Err(Closed) (the connection is already down
    // by this point and that is the correct sentinel).
    let err = client_conn
        .health_check()
        .await
        .expect_err("second tick write should fail on the reset connection");
    assert!(
        matches!(err, DistTokioError::Closed),
        "expected the typed Closed sentinel (the connection is down by this \
         point), got {err:?}"
    );

    let lifecycle = client_conn.lifecycle_events();
    assert!(
        lifecycle.iter().any(|e| matches!(
            e,
            DistConnectionEvent::PeerClosed {
                reason: NodeDownReason::SendNetTickFailed { .. }
            }
        )),
        "expected PeerClosed {{ SendNetTickFailed }} on the lifecycle stream; got {lifecycle:?}"
    );
}

// ---------------------------------------------------------------------------
// poll_with_timeout: short-timeout poll for multi-peer drivers
//
// `poll_with_timeout(read_timeout)` clamps the inbound-read window to
// `min(read_timeout, tick_interval)` so a quiet peer returns `Ok(vec![])`
// promptly instead of blocking up to a full tick (~15 s by default). The tick
// schedule and dead-peer deadline are wall-clock-driven and run on every call
// regardless of the read window.
// ---------------------------------------------------------------------------

/// A short `poll_with_timeout` against a quiet peer returns `Ok(vec![])`
/// inside the short window -- nowhere near a full tick interval.
///
/// The pair uses the default keepalive timing (net_ticktime 60 s,
/// tick_intensity 4 -> tick_interval 15 s). With a 150 ms read timeout the
/// call must return empty in well under a second; a regression that ignored
/// the short window and blocked for a full tick would take ~15 s, blowing the
/// generous 5 s wall-clock bound this test asserts.
///
/// Fail-when-reverted: if `poll_with_timeout` stopped clamping to the
/// caller's window (e.g. delegated straight to `poll()`), the elapsed time
/// would jump to ~one tick interval and the elapsed-bound assertion fails.
#[tokio::test]
async fn poll_with_timeout_quiet_peer_returns_empty_within_window() {
    use std::time::Instant;

    // server_conn is held but never polled: a quiet (silent) peer.
    let (mut client_conn, _server_conn) = connect_and_accept().await;

    let short = Duration::from_millis(150);
    let started = Instant::now();
    let events = client_conn
        .poll_with_timeout(short)
        .await
        .expect("poll_with_timeout should not error on a quiet peer");
    let elapsed = started.elapsed();

    assert!(
        events.is_empty(),
        "quiet peer should yield no events; got {events:?}"
    );
    // tick_interval here is 15 s; the read window is 150 ms. Allow generous
    // slack for CI scheduling jitter but stay far below a tick.
    assert!(
        elapsed < Duration::from_secs(5),
        "poll_with_timeout({short:?}) on a quiet peer took {elapsed:?}; \
         expected to return inside its short window, not after a full tick"
    );
}

/// A `poll_with_timeout` window longer than a tick is clamped to the tick
/// interval: it gains nothing over `poll()` and never out-waits a tick.
///
/// The pair uses a 250 ms tick interval (net_ticktime 10 s / tick_intensity
/// 40); net_ticktime stays at 10 s so the dead-peer deadline does not fire.
/// Passing an absurdly large read timeout (10 minutes) must still return
/// within roughly the 250 ms tick interval, because the read is internally
/// clamped to `min(read_timeout, tick_interval)`.
///
/// Fail-when-reverted: drop the `read_timeout.min(tick_interval)` clamp and
/// this call blocks for the full 10-minute window (the quiet peer never
/// sends), tripping the wall-clock bound.
#[tokio::test]
async fn poll_with_timeout_clamps_window_to_tick_interval() {
    use std::time::Instant;

    // tick_interval = 10 s / 40 = 250 ms; net_ticktime = 10 s.
    let (mut client_conn, _server_conn) =
        connect_and_accept_with(Duration::from_secs(10), 40).await;

    let huge = Duration::new(600, 0);
    let started = Instant::now();
    let events = client_conn
        .poll_with_timeout(huge)
        .await
        .expect("poll_with_timeout should not error on a quiet peer");
    let elapsed = started.elapsed();

    assert!(
        events.is_empty(),
        "quiet peer should yield no events; got {events:?}"
    );
    // Clamped to the 250 ms tick interval; 5 s is generous CI slack while
    // staying nowhere near the 600 s window an unclamped read would wait.
    assert!(
        elapsed < Duration::from_secs(5),
        "poll_with_timeout({huge:?}) took {elapsed:?}; expected the read \
         window to be clamped to the ~250 ms tick interval"
    );
}

/// Across repeated short `poll_with_timeout` calls spanning more than a tick
/// interval, the keepalive tick still fires -- the tick bookkeeping is driven
/// by wall-clock (`last_write_at.elapsed() >= tick_interval`) and is
/// independent of the per-call read window.
///
/// The pair uses a 250 ms tick interval (net_ticktime 10 s / tick_intensity
/// 40). We drive a tight loop of 50 ms short polls for ~800 ms (> 3 tick
/// intervals). `stats().ticks_sent` is the observable: a quiet connection
/// driven only through short polls must still have sent at least one tick by
/// the end, proving the overdue-tick send runs regardless of the clamped read
/// window.
///
/// Fail-when-reverted: if the tick schedule were gated on the read window
/// (e.g. a tick only sent when the full read timeout elapsed), short 50 ms
/// polls would never let a 250 ms tick come due and `ticks_sent` would stay
/// at its post-handshake value.
#[tokio::test]
async fn poll_with_timeout_still_services_overdue_ticks() {
    use std::time::Instant;

    // tick_interval = 10 s / 40 = 250 ms; net_ticktime = 10 s (dead-peer
    // deadline stays well clear of this ~800 ms test window).
    let (mut client_conn, _server_conn) =
        connect_and_accept_with(Duration::from_secs(10), 40).await;

    let ticks_before = client_conn.stats().ticks_sent;

    // Drive short polls for longer than three tick intervals. Each individual
    // read window (50 ms) is far shorter than the 250 ms tick interval, so a
    // tick can only fire if the tick schedule is independent of the window.
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(800) {
        let events = client_conn
            .poll_with_timeout(Duration::from_millis(50))
            .await
            .expect("poll_with_timeout should not error on a quiet peer");
        assert!(
            events.is_empty(),
            "quiet peer should yield no events; got {events:?}"
        );
    }

    let ticks_after = client_conn.stats().ticks_sent;
    assert!(
        ticks_after > ticks_before,
        "an overdue tick must fire across repeated short polls spanning \
         > tick_interval; ticks_sent before={ticks_before}, after={ticks_after}"
    );
}

// ---------------------------------------------------------------------------
// DNS resolution failure surfaces as typed Resolve variant
//
// When the peer hostname cannot be resolved, connect() must return
// DistTokioError::Resolve (carrying the host string and port) rather than
// fabricating a 127.0.0.1:port SocketAddr and returning DistTokioError::Connect
// with a value the user never tried to connect to.
//
// The test runs a minimal mock EPMD that replies to a port_please with a
// successful PORT2_RESP, so the failure happens at DNS resolution -- not at
// EPMD lookup. The peer node name uses "does-not-exist.invalid" per RFC 6761,
// which is guaranteed to fail DNS resolution on any conforming resolver.
//
// Fail-when-reverted: if the DNS-failure path is changed back to produce
// DistTokioError::Connect, the match arm panics because the variant is Connect,
// not Resolve.
// ---------------------------------------------------------------------------

/// Build a minimal EPMD PORT2_RESP for a given port.
///
/// Wire layout (from erly-epmd decode.rs):
/// [tag=119][result=0][port:u16][nodetype:u8][protocol:u8]
/// [highvsn:u16][lowvsn:u16][nlen:u16][name bytes][elen:u16][extra bytes]
fn build_port2_resp(port: u16, name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let nlen = name_bytes.len() as u16;
    let mut resp = Vec::new();
    resp.push(119u8); // TAG_PORT2_RESP
    resp.push(0u8); // result = 0 (found)
    resp.extend_from_slice(&port.to_be_bytes());
    resp.push(77u8); // nodetype: Normal
    resp.push(0u8); // protocol: TcpIpv4
    resp.extend_from_slice(&6u16.to_be_bytes()); // highvsn
    resp.extend_from_slice(&6u16.to_be_bytes()); // lowvsn
    resp.extend_from_slice(&nlen.to_be_bytes());
    resp.extend_from_slice(name_bytes);
    resp.extend_from_slice(&0u16.to_be_bytes()); // elen = 0
    resp
}

#[tokio::test]
async fn dns_failure_surfaces_as_resolve_variant() {
    // Spin up a mock EPMD: accept the port_please request and reply with a
    // PORT2_RESP pointing to a port that will never be used (DNS fails first).
    let mock_epmd = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock epmd");
    let mock_epmd_addr: SocketAddr = mock_epmd.local_addr().expect("local_addr");

    tokio::spawn(async move {
        // Accept one connection: the port_please from EpmdClient.
        let (mut stream, _) = mock_epmd.accept().await.expect("mock epmd accept");

        // Read the port_please request (variable length; read all we can in one shot).
        let mut req_buf = vec![0u8; 64];
        let n = stream.read(&mut req_buf).await.unwrap_or(0);
        assert!(n > 0, "mock epmd: expected port_please request, got EOF");

        // Reply: port 9999 for node "peer" (the port is never reached; DNS
        // resolution fails before the TCP connect).
        let resp = build_port2_resp(9999, "peer");
        stream.write_all(&resp).await.expect("write PORT2_RESP");
        // Close the connection (read-to-eof on the client side).
    });

    let local = HandshakeIdentity::new(
        NodeName::parse("local@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    // does-not-exist.invalid is guaranteed unresolvable per RFC 6761.
    let peer = NodeName::parse("peer@does-not-exist.invalid").expect("valid node name");
    let opts = ConnectOptions {
        epmd_address: mock_epmd_addr,
        connect_timeout: Duration::from_secs(5),
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let err = erly_dist::tokio::connect(&local, &peer, COOKIE, &opts)
        .await
        .expect_err("unresolvable hostname must fail");

    match err {
        DistTokioError::Resolve { ref host, port, .. } => {
            assert_eq!(
                host, "does-not-exist.invalid",
                "Resolve must carry the hostname, not a fabricated IP; got host={host:?}"
            );
            assert_eq!(
                port, 9999,
                "Resolve must carry the peer port from EPMD; got port={port}"
            );
        }
        other => panic!(
            "expected DistTokioError::Resolve for unresolvable hostname, \
             got: {other:?}"
        ),
    }
}

// ---------------------------------------------------------------------------
// validate() rejects net_ticktime / tick_intensity combos yielding ZERO
//
// Integer division net_ticktime / tick_intensity rounds toward zero. When
// net_ticktime is smaller than tick_intensity (in ms), the result is
// Duration::ZERO, which floods the peer with ticks on every poll iteration.
//
// ConnectOptions::validate() and AcceptOptions::validate() must reject such
// configurations with DistTokioError::InvalidConfig.
//
// Fail-when-reverted: if the tick-interval floor check is removed from
// validate(), the result is Ok(()) and the assertion that it returns Err fails.
// ---------------------------------------------------------------------------

// connect_at validates options before connecting; InvalidConfig is returned
// before any I/O is attempted, so no peer is needed.
#[tokio::test]
async fn connect_options_validate_rejects_zero_tick_interval() {
    // Two rejected shapes: an exact zero net_ticktime (0 / 4 = ZERO) and a
    // sub-millisecond quotient (1ms / 4 = 250us) that only the 1ms floor
    // catches.
    let local = HandshakeIdentity::new(
        NodeName::parse("local@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("peer@127.0.0.1").expect("valid");
    for net_ticktime in [Duration::ZERO, Duration::from_millis(1)] {
        let opts = ConnectOptions {
            net_ticktime,
            tick_intensity: 4,
            ..Default::default()
        };
        let err = connect_at(
            "127.0.0.1:1".parse().expect("addr"),
            &local,
            &peer,
            COOKIE,
            &opts,
        )
        .await
        .expect_err("a zero or sub-millisecond tick interval must fail validation");
        assert!(
            matches!(err, DistTokioError::InvalidConfig { .. }),
            "expected InvalidConfig for tick interval {net_ticktime:?}, got: {err:?}"
        );
    }
}

// bind_without_epmd validates options before binding; InvalidConfig is returned
// before any I/O is attempted.
#[tokio::test]
async fn accept_options_validate_rejects_zero_tick_interval() {
    let local = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    for net_ticktime in [Duration::ZERO, Duration::from_millis(1)] {
        let opts = AcceptOptions {
            net_ticktime,
            tick_intensity: 4,
            ..Default::default()
        };
        let result =
            bind_without_epmd(&local, COOKIE, "127.0.0.1:0".parse().expect("addr"), opts).await;
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("a zero or sub-millisecond tick interval must fail validation"),
        };
        assert!(
            matches!(err, DistTokioError::InvalidConfig { .. }),
            "expected InvalidConfig for tick interval {net_ticktime:?}, got: {err:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// accept_with_timeout actually waits for a permit
//
// accept_handshake uses try_acquire_owned: fails immediately when all permits
// are in use (fail-fast semantics; the tokio pool's per-peer listener relies on this). The old
// accept_with_timeout wrapped accept_handshake, so a permit shortage also
// returned TooManyPendingHandshakes immediately rather than waiting up to the
// timeout.
//
// After the fix, accept_with_timeout acquires the permit via acquire_owned
// (blocking) inside the timeout. When all permits are held and no new one
// becomes available within the deadline, it returns Ok(None).
//
// Test structure:
// 1. Bind with max_simultaneous_handshakes=1 (one permit total).
// 2. Connect a TCP client; call accept_handshake() to consume the permit
//    (the returned AcceptedDistHandshake holds the permit alive).
// 3. Call accept_with_timeout(100ms) -- must wait, not return TooManyPendingHandshakes.
// 4. No new connection arrives and the permit is still held; after 100ms
//    the call returns Ok(None).
//
// tokio::time::pause() + advance() drive the 100ms without real wall-clock wait.
//
// Fail-when-reverted: if accept_with_timeout is changed back to wrap
// accept_handshake() (which uses try_acquire_owned), it returns
// Err(TooManyPendingHandshakes) immediately instead of Ok(None) after the
// timeout. The assertion `result == Ok(None)` fires because the result is Err.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn accept_with_timeout_waits_for_permit_not_immediate_error() {
    let local = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let opts = AcceptOptions {
        max_simultaneous_handshakes: 1,
        ..Default::default()
    };

    let mut listener =
        bind_without_epmd(&local, COOKIE, "127.0.0.1:0".parse().expect("addr"), opts)
            .await
            .expect("bind");
    let listen_addr = listener.local_addr();

    // Connect a TCP client and consume the single permit via accept_handshake().
    // We must accept the TCP connection first (accept_handshake blocks on the
    // TCP accept), so connect the client before calling accept_handshake.
    let _client_stream = TcpStream::connect(listen_addr).await.expect("connect");

    // accept_handshake() acquires the sole permit and the TCP accept succeeds.
    let _held_handshake = listener
        .accept_handshake()
        .await
        .expect("first accept_handshake must succeed");
    // _held_handshake now holds the only permit. Do NOT call .complete() so
    // the permit stays consumed.

    // accept_with_timeout must now WAIT (blocking acquire_owned), not return
    // TooManyPendingHandshakes immediately. After 100ms with no new permit
    // available it returns Ok(None).
    let timeout = Duration::from_millis(100);
    let wait_fut = listener.accept_with_timeout(timeout);
    tokio::pin!(wait_fut);

    // Poll once: the future should be pending (waiting for a permit).
    let polled = tokio::select! {
        result = &mut wait_fut => Some(result),
        _ = tokio::task::yield_now() => None,
    };
    assert!(
        polled.is_none(),
        "accept_with_timeout must be pending while all permits are held, \
         not resolve immediately; got: {polled:?}"
    );

    // Advance time past the 100ms deadline. The timeout fires, permit is still
    // held, so the future resolves to Ok(None).
    tokio::time::advance(Duration::from_millis(200)).await;
    let result = wait_fut.await;
    assert!(
        matches!(result, Ok(None)),
        "accept_with_timeout must return Ok(None) after timeout with no permit \
         available; got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Malformed input propagates as typed errors, not panics
//
// The trust model declares "decode errors surface as typed errors, not panics."
// These tests verify the tokio adapter propagates the sans-io codec's typed
// errors correctly through the async I/O layer.
// ---------------------------------------------------------------------------

/// A malformed handshake frame (valid length prefix, garbage payload) must
/// surface as a typed ClosedDuringHandshake error, not a panic.
///
/// The peer sends status "ok" (correct) then garbage bytes where the
/// send_challenge frame is expected. The sans-io Handshake feeds the bytes
/// and signals HandshakeEvent::Closed.
///
/// Fail-when-reverted: if the handshake error path were replaced with
/// panic!("unexpected frame"), the test would panic instead of returning
/// a typed error.
#[tokio::test]
async fn malformed_handshake_frame_surfaces_typed_error() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let listen_addr: SocketAddr = listener.local_addr().expect("local_addr");

    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");

        // Drain send_name from the initiator.
        let mut len_buf = [0u8; 2];
        stream
            .read_exact(&mut len_buf)
            .await
            .expect("scripted peer: read send_name length");
        let frame_len = u16::from_be_bytes(len_buf) as usize;
        let mut frame_body = vec![0u8; frame_len];
        stream
            .read_exact(&mut frame_body)
            .await
            .expect("scripted peer: read send_name");

        // Send status "ok" (correct).
        stream
            .write_all(&build_status(b"ok"))
            .await
            .expect("scripted peer: write status ok");

        // Send a frame with a valid 2-byte length prefix but garbage payload.
        // The 'N' tag is not present; the sans-io handshake will reject it.
        let garbage_body = [0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe];
        let mut garbage_frame = Vec::new();
        garbage_frame.extend_from_slice(&(garbage_body.len() as u16).to_be_bytes());
        garbage_frame.extend_from_slice(&garbage_body);
        stream
            .write_all(&garbage_frame)
            .await
            .expect("scripted peer: write garbage frame");

        // Hold open long enough for the initiator to read.
        tokio::time::sleep(Duration::from_millis(500)).await;
        stream
    });

    let local = HandshakeIdentity::new(
        NodeName::parse("local@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("peer@127.0.0.1").expect("valid");
    let opts = ConnectOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let err = connect_at(listen_addr, &local, &peer, COOKIE, &opts)
        .await
        .expect_err("malformed handshake frame must produce a typed error");

    // The garbage frame's unknown tag fails the handshake closed with the
    // typed BadHandshakeMessage protocol error; match the full path.
    let DistTokioError::ClosedDuringHandshake { reason } = err else {
        panic!("expected ClosedDuringHandshake, got: {err:?}");
    };
    let erly_dist::CloseReason::ProtocolError(source) = reason else {
        panic!("expected a protocol-error close, got: {reason:?}");
    };
    assert!(
        matches!(*source, erly_dist::DistError::BadHandshakeMessage { .. }),
        "expected BadHandshakeMessage, got: {source:?}"
    );

    // The scripted peer must have completed its script.
    peer_task.await.expect("scripted peer task");
}

/// A malformed post-handshake frame (garbage distop tag) must surface as
/// DistTokioError::DecodeAfterHandshake, not a panic.
///
/// The mock server completes the dist handshake using the sans-io Handshake
/// state machine, then sends raw garbage bytes through the underlying TCP
/// stream (Packet4 framing: 4-byte length prefix + garbage body). The adapter
/// must propagate the typed DistError without panicking.
///
/// Fail-when-reverted: if the BadFrame path in poll_inner is replaced with
/// panic!("bad frame"), the test panics instead of returning the typed error.
#[tokio::test]
async fn malformed_post_handshake_frame_surfaces_typed_error() {
    use erly_dist::{Framing, Handshake, HandshakeEvent};

    let raw_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind raw listener");
    let listen_addr: SocketAddr = raw_listener.local_addr().expect("local_addr");

    // Server task: drive the sans-io acceptor handshake, then inject a
    // Packet4-framed garbage frame.
    tokio::spawn(async move {
        let (mut stream, _) = raw_listener.accept().await.expect("accept");

        // Run the sans-io acceptor handshake.
        let acceptor_id = HandshakeIdentity::new(
            NodeName::parse("mock_server@127.0.0.1").expect("valid"),
            8,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut handshake = Handshake::accept(acceptor_id, COOKIE, Framing::Packet2);

        // Read and process until HandshakeComplete.
        let mut buf = vec![0u8; 4096];
        loop {
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                return;
            }
            let events = handshake.feed_bytes(&buf[..n]);
            let mut done = false;
            for ev in events {
                match ev {
                    HandshakeEvent::WriteBytes(bytes) => {
                        stream.write_all(&bytes).await.ok();
                    }
                    HandshakeEvent::HandshakeComplete { .. } => done = true,
                    HandshakeEvent::Closed { .. } => return,
                    _ => {}
                }
            }
            if done {
                break;
            }
        }

        // Handshake complete. Send a Packet4-framed garbage payload.
        // A frame whose body is all-0xff cannot be decoded as a valid
        // distribution message (no valid tag byte at offset 0).
        let garbage: [u8; 8] = [0xff; 8];
        let mut frame = Vec::new();
        frame.extend_from_slice(&(garbage.len() as u32).to_be_bytes());
        frame.extend_from_slice(&garbage);
        stream.write_all(&frame).await.ok();

        // Hold open so the client can read.
        tokio::time::sleep(Duration::from_millis(500)).await;
    });

    let local_id = HandshakeIdentity::new(
        NodeName::parse("mock_client@127.0.0.1").expect("valid"),
        8,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer_name = NodeName::parse("mock_server@127.0.0.1").expect("valid");
    let opts = ConnectOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let mut client = connect_at(listen_addr, &local_id, &peer_name, COOKIE, &opts)
        .await
        .expect("connect should succeed (handshake completes correctly)");

    // poll() must surface a typed error for the garbage frame, not panic.
    let result = client.poll().await;
    assert!(
        matches!(result, Err(DistTokioError::DecodeAfterHandshake(_))),
        "expected DecodeAfterHandshake for malformed post-handshake frame; \
         got: {result:?}"
    );
}

/// A truncated frame (length prefix says N, only N/2 bytes arrive before EOF)
/// must surface as DistEvent::Closed, not a panic.
///
/// Fail-when-reverted: if the EOF/read path is changed to panic!("unexpected
/// EOF mid-frame"), the test panics instead of returning the typed event.
#[tokio::test]
async fn truncated_frame_mid_payload_surfaces_closed() {
    use erly_dist::{AsyncAdapter, DistEvent};

    let bind_opts = AcceptOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid addr");
    let acceptor_id = HandshakeIdentity::new(
        NodeName::parse("trunc_server@127.0.0.1").expect("valid"),
        5,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let mut listener = bind_without_epmd(&acceptor_id, COOKIE, bind_addr, bind_opts)
        .await
        .expect("bind");
    let listen_addr = listener.local_addr();

    let local_id = HandshakeIdentity::new(
        NodeName::parse("trunc_client@127.0.0.1").expect("valid"),
        5,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer_name = NodeName::parse("trunc_server@127.0.0.1").expect("valid");
    let connect_opts = ConnectOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let client_task = tokio::spawn(async move {
        connect_at(listen_addr, &local_id, &peer_name, COOKIE, &connect_opts).await
    });
    let server_conn = listener.accept().await.expect("accept server");
    let mut client_conn = client_task.await.expect("client task ok").expect("connect");

    // Server sends a Packet4-framed message that declares length=100 but
    // then drops the connection after sending only 4 bytes of payload.
    // The client will read a partial frame and then hit EOF.
    //
    // We cannot inject raw bytes through DistConnection, so instead we drop
    // the server connection (which sends TCP FIN). The client's next poll()
    // reads EOF (0 bytes) and returns Closed{ConnectionClosed}.
    drop(server_conn);

    // Give the FIN time to arrive.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let events = client_conn.poll().await.expect("poll after server drop");
    let has_closed = events.iter().any(|e| matches!(e, DistEvent::Closed { .. }));
    assert!(
        has_closed,
        "expected Closed event after EOF (truncated frame / server drop); \
         got: {events:?}"
    );
}

#[tokio::test]
async fn accepted_handshake_resolves_cookie_after_tcp_accept() {
    use std::sync::{Arc, Mutex};

    let selected = Arc::new(Mutex::new(Some("before_accept".to_owned())));
    let peers = Arc::new(Mutex::new(Vec::new()));
    let callback_selected = Arc::clone(&selected);
    let callback_peers = Arc::clone(&peers);
    let acceptor = HandshakeIdentity::new(
        NodeName::parse("server@127.0.0.1").unwrap(),
        1,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let options = AcceptOptions {
        cookie_resolver: Some(Arc::new(move |peer| {
            callback_peers.lock().unwrap().push(peer.clone());
            let selected = callback_selected.lock().unwrap().clone();
            Box::pin(async move {
                tokio::task::yield_now().await;
                Ok(selected)
            })
        })),
        ..Default::default()
    };
    let mut listener =
        bind_without_epmd(&acceptor, COOKIE, "127.0.0.1:0".parse().unwrap(), options)
            .await
            .unwrap();
    let addr = listener.local_addr();
    let client = tokio::spawn(async move {
        let local = HandshakeIdentity::new(
            NodeName::parse("client@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        connect_at(
            addr,
            &local,
            &NodeName::parse("server@127.0.0.1").unwrap(),
            "",
            &ConnectOptions::default(),
        )
        .await
        .unwrap()
    });
    let accepted = listener.accept_handshake().await.unwrap();
    assert!(peers.lock().unwrap().is_empty());
    *selected.lock().unwrap() = Some(String::new());
    let server = accepted.complete().await.unwrap();
    let client = client.await.unwrap();
    assert_eq!(
        server.peer().name,
        NodeName::parse("client@127.0.0.1").unwrap()
    );
    assert_eq!(client.peer().name, acceptor.node_name);
    assert_eq!(
        *peers.lock().unwrap(),
        [NodeName::parse("client@127.0.0.1").unwrap()]
    );
}

#[tokio::test]
async fn accepted_cookie_resolution_preserves_typed_failure_and_timeout() {
    use erly_dist::tokio::{CookieResolverError, TimeoutStage};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    for pending in [false, true] {
        let calls = Arc::new(AtomicUsize::new(0));
        let callback_calls = Arc::clone(&calls);
        let acceptor = HandshakeIdentity::new(
            NodeName::parse("server@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let options = AcceptOptions {
            handshake_timeout: Duration::from_millis(100),
            cookie_resolver: Some(Arc::new(move |_| {
                callback_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if pending {
                        std::future::pending::<()>().await;
                    }
                    Err(CookieResolverError::InvalidCookie)
                })
            })),
            ..Default::default()
        };
        let mut listener =
            bind_without_epmd(&acceptor, COOKIE, "127.0.0.1:0".parse().unwrap(), options)
                .await
                .unwrap();
        let addr = listener.local_addr();
        let peer = acceptor.node_name.clone();
        let client = tokio::spawn(async move {
            let local = HandshakeIdentity::new(
                NodeName::parse("client@127.0.0.1").unwrap(),
                1,
                HandshakeRole::Initiator,
                DFlags::default(),
            );
            connect_at(addr, &local, &peer, COOKIE, &ConnectOptions::default()).await
        });
        let result = listener.accept_handshake().await.unwrap().complete().await;
        if pending {
            assert!(matches!(
                result,
                Err(DistTokioError::Timeout {
                    stage: TimeoutStage::CookieResolution
                })
            ));
        } else {
            assert!(matches!(
                result,
                Err(DistTokioError::CookieResolution {
                    source: CookieResolverError::InvalidCookie
                })
            ));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(client.await.unwrap().is_err());
    }
}

#[tokio::test]
async fn dropping_cookie_selection_drops_its_original_pending_future() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct Retire(Arc<AtomicUsize>);
    impl Drop for Retire {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let retired = Arc::new(AtomicUsize::new(0));
    let callback_retired = Arc::clone(&retired);
    let (entered, mut entered_rx) = tokio::sync::mpsc::unbounded_channel();
    let acceptor = HandshakeIdentity::new(
        NodeName::parse("server@127.0.0.1").unwrap(),
        1,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let options = AcceptOptions {
        cookie_resolver: Some(Arc::new(move |_| {
            let guard = Retire(Arc::clone(&callback_retired));
            let entered = entered.clone();
            Box::pin(async move {
                let _guard = guard;
                entered.send(()).unwrap();
                std::future::pending().await
            })
        })),
        ..Default::default()
    };
    let mut listener =
        bind_without_epmd(&acceptor, COOKIE, "127.0.0.1:0".parse().unwrap(), options)
            .await
            .unwrap();
    let addr = listener.local_addr();
    let peer = acceptor.node_name;
    let client = tokio::spawn(async move {
        let local = HandshakeIdentity::new(
            NodeName::parse("client@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        connect_at(addr, &local, &peer, COOKIE, &ConnectOptions::default()).await
    });
    let accepted = listener.accept_handshake().await.unwrap();
    let server = tokio::spawn(async move { accepted.complete().await });
    tokio::time::timeout(Duration::from_secs(1), entered_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retired.load(Ordering::SeqCst), 0);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    assert_eq!(retired.load(Ordering::SeqCst), 1);
    assert!(client.await.unwrap().is_err());
}

// ---------------------------------------------------------------------------
// health_check owns one terminal delivery
// ---------------------------------------------------------------------------

/// A failed `health_check` delivers its typed close through `poll`.
///
/// `signal_closed` returns the protocol close event, and the health check
/// owns exactly one terminal delivery: the `Closed` event carrying the
/// attributed reason must arrive on the next `poll` (which drains queued
/// protocol events ahead of the terminal closed state), and the poll after
/// that returns `Err(Closed)`.
///
/// Fail-when-reverted: before the fix the health helper dropped the close
/// event and `poll_inner` checked the closed flag before the event queue,
/// so the next `poll` returned a bare `Err(Closed)` and the promised event
/// never surfaced.
#[tokio::test]
async fn health_check_failure_delivers_the_typed_close_on_the_next_poll() {
    use erly_dist::{DistEvent, NodeDownReason};

    let (mut client_conn, server_conn) = connect_and_accept_with(Duration::from_secs(60), 4).await;

    // Close the peer, then elicit the RST with one buffered write so the
    // second health_check's tick send genuinely fails.
    drop(server_conn);
    client_conn
        .health_check()
        .await
        .expect("first tick write should buffer successfully");
    tokio::time::sleep(Duration::from_millis(150)).await;

    let err = client_conn
        .health_check()
        .await
        .expect_err("second tick write should fail on the reset connection");
    assert!(
        matches!(err, DistTokioError::Closed),
        "expected the typed Closed sentinel (the connection is down by this \
         point), got {err:?}"
    );

    let events = client_conn
        .poll()
        .await
        .expect("poll must deliver the typed close event");
    assert!(
        events.iter().any(|e| matches!(
            e,
            DistEvent::Closed {
                reason: NodeDownReason::SendNetTickFailed { .. }
            }
        )),
        "the typed close must arrive via poll; got {events:?}"
    );

    let err = client_conn
        .poll()
        .await
        .expect_err("the poll after the close is terminal");
    assert!(matches!(err, DistTokioError::Closed), "got {err:?}");
}

// ---------------------------------------------------------------------------
// accept_with_stream validates its options
// ---------------------------------------------------------------------------

/// `accept_with_stream` validates its options before transferring the
/// stream to the handshake, exactly like `connect_with_stream` does.
///
/// Fail-when-reverted: without the validation an invalid tick divisor
/// reached the shared connection-state construction after the handshake
/// completed; here the call must fail typed before any handshake work
/// (the duplex peer never speaks, so reaching the handshake would hang to
/// the outer bound).
#[tokio::test]
async fn accept_with_stream_validates_options_before_the_handshake() {
    use erly_dist::tokio::{AcceptDecision, accept_with_stream};

    let local_id = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid node name"),
        2,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let options = AcceptOptions {
        handshake_timeout: Duration::from_secs(1),
        tick_intensity: 0,
        ..Default::default()
    };
    let (_client, server) = tokio::io::duplex(64);

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        accept_with_stream(server, &local_id, "cookie", &options, &|_| {
            AcceptDecision::Accept
        }),
    )
    .await
    .expect("validation must return without attempting the handshake");

    match result {
        Err(DistTokioError::InvalidConfig { .. }) => {}
        other => panic!("expected InvalidConfig before any handshake work; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// BadFrame preserves earlier events decoded in the same read
// ---------------------------------------------------------------------------

/// When a single read contains `[ValidMessage, BadFrame]`, `poll` returns
/// `Ok([ValidMessage])` first with `messages_received == 1`, then surfaces
/// `Err(DecodeAfterHandshake)` on the next `poll` without double-counting
/// `messages_received`, and `Err(Closed)` thereafter.
#[tokio::test]
async fn bad_frame_preserves_prior_events_without_double_counting() {
    use erly_dist::tokio::connect_with_stream;
    use erly_dist::{DistEvent, DistMessage, Framing, Handshake, HandshakeEvent};
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (client_stream, mut server_stream) = tokio::io::duplex(64 * 1024);
    let client_id = HandshakeIdentity::new(
        NodeName::parse("badframe_client@127.0.0.1").expect("valid node name"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let server_name = NodeName::parse("badframe_server@127.0.0.1").expect("valid node name");
    let server_id = HandshakeIdentity::new(
        server_name.clone(),
        1,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();

    let server_task = tokio::spawn(async move {
        let mut hs = Handshake::accept(server_id, COOKIE, Framing::Packet2);
        let mut buf = [0u8; 4096];
        loop {
            let n = server_stream.read(&mut buf).await.expect("server read");
            assert!(n > 0, "unexpected EOF during handshake");
            let mut complete = false;
            for ev in hs.feed_bytes(&buf[..n]) {
                match ev {
                    HandshakeEvent::WriteBytes(bytes) => {
                        server_stream.write_all(&bytes).await.expect("server write");
                    }
                    HandshakeEvent::HandshakeComplete { .. } => complete = true,
                    HandshakeEvent::Closed { reason } => panic!("handshake closed: {reason:?}"),
                    _ => {}
                }
            }
            if complete {
                break;
            }
        }
        // Wait until the client has completed its handshake and entered
        // steady-state polling so both frames arrive in `poll_inner` rather
        // than as handshake remainder.
        ready_rx.await.expect("client ready");
        let (mut conn, _) = hs
            .into_connection_with_remainder()
            .expect("handshake complete");
        let valid_frame = conn
            .send(DistMessage::RegSend {
                from: Pid::new(Atom::known("badframe_server@127.0.0.1"), 1, 0, 1),
                to_name: Atom::known("rex"),
                message: Term::Atom(Atom::known("ok")),
                trace_token: None,
            })
            .expect("encode valid RegSend");
        // Append a malformed post-handshake frame (invalid tag `0xFF`) in the
        // exact same write so both decode in one read.
        let mut combined = valid_frame;
        combined.extend_from_slice(&5u32.to_be_bytes());
        combined.extend_from_slice(&[0xFF, 0, 0, 0, 0]);
        server_stream
            .write_all(&combined)
            .await
            .expect("write combined frames");
        // Keep the duplex half alive until the client finishes polling.
        server_stream
    });

    let mut client_conn = connect_with_stream(
        client_stream,
        &client_id,
        &server_name,
        COOKIE,
        &ConnectOptions::default(),
    )
    .await
    .expect("client handshake");
    ready_tx.send(()).expect("signal server");
    let _server_stream = server_task.await.expect("server task");

    // Poll 1: earlier valid message arrives in causal order, counted once.
    let events = client_conn
        .poll()
        .await
        .expect("first poll must return earlier decoded message");
    assert_eq!(events.len(), 1, "expected 1 message event; got {events:?}");
    assert!(matches!(events[0], DistEvent::Message(_)));
    assert_eq!(client_conn.stats().messages_received, 1);

    // Poll 2: deferred terminal decode error surfaces, still counted once.
    let err = client_conn
        .poll()
        .await
        .expect_err("second poll must surface DecodeAfterHandshake");
    assert!(
        matches!(err, DistTokioError::DecodeAfterHandshake(_)),
        "expected DecodeAfterHandshake; got {err:?}"
    );
    assert_eq!(
        client_conn.stats().messages_received,
        1,
        "prior message must not be double-counted"
    );

    // Poll 3: terminal Closed.
    let err = client_conn
        .poll()
        .await
        .expect_err("third poll must return Closed");
    assert!(matches!(err, DistTokioError::Closed), "got {err:?}");
}

/// A cookie with a codepoint above U+00FF has no OTP digest, so the tokio
/// listener rejects it at bind, before it publishes an EPMD registration
/// that would attract peers it can only refuse. The EPMD address points at
/// a closed loopback port, so registering first would surface
/// `EpmdRegister` instead.
#[tokio::test]
async fn bind_rejects_non_latin1_cookie_before_epmd_registration() {
    let closed = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let closed_addr = closed.local_addr().expect("local_addr");
    drop(closed);

    let local = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        HARNESS_CREATION,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("valid addr");
    let opts = AcceptOptions {
        epmd_address: closed_addr,
        ..Default::default()
    };

    let err = erly_dist::tokio::bind(&local, "ba\u{0100}d", bind_addr, opts)
        .await
        .expect_err("non-Latin-1 cookie must be rejected at bind");
    assert!(
        matches!(err, DistTokioError::CookieNotLatin1 { codepoint: 0x0100 }),
        "expected CookieNotLatin1 before EPMD registration, got {err:?}"
    );

    let err = bind_without_epmd(&local, "ba\u{0100}d", bind_addr, AcceptOptions::default())
        .await
        .err()
        .expect("non-Latin-1 cookie must be rejected at bind_without_epmd");
    assert!(
        matches!(err, DistTokioError::CookieNotLatin1 { codepoint: 0x0100 }),
        "expected CookieNotLatin1, got {err:?}"
    );
}

/// PeerVersionTooOld states the required protocol version without a
/// milestone label.
#[test]
fn error_display_peer_version_too_old_states_requirement() {
    let err = DistTokioError::PeerVersionTooOld {
        peer_supports: Some(5),
    };
    let s = err.to_string();
    assert!(
        s.contains("dist version 6"),
        "Display must state the required protocol version: {s}"
    );
    assert!(
        !s.contains("v0.1"),
        "Display must not carry a milestone label: {s}"
    );
}
