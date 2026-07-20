//! In-memory transport proof-of-concept for dreamvm ADR 0035 Option B
//! (the dreamvm workspace's `0035-pluggable-distribution-transport.md`;
//! not this repo's ADR 0035, which covers the inbound spawn-request
//! seam).
//!
//! Drives a `DistConnection<tokio::io::DuplexStream>` pair end-to-end
//! through an in-process byte pipe -- no real TCP socket, no EPMD lookup,
//! no listener. Both sides complete the full dist handshake over the pipe
//! and exchange one round-trip application message.
//!
//! This is the proof that dreamvm's in-memory transport use case is
//! realisable on top of the generic driver: any `S: AsyncRead + AsyncWrite
//! + Unpin + Send` is interchangeable with `TcpStream` as the transport.

use std::time::Duration;

use erly_erldist::{
    AsyncAdapter, DFlags, DistEvent, DistMessage, HandshakeIdentity, HandshakeRole,
};
use erly_erldist_tokio::{
    AcceptDecision, AcceptOptions, ConnectOptions, accept_with_stream, connect_with_stream,
};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};
use tokio::io::duplex;

const COOKIE: &str = "testcookie";

/// Build the handshake identities for both sides of the in-memory pair.
fn identities() -> (HandshakeIdentity, HandshakeIdentity) {
    let initiator = HandshakeIdentity::new(
        NodeName::parse("initiator@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let acceptor = HandshakeIdentity::new(
        NodeName::parse("acceptor@127.0.0.1").expect("valid"),
        2,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    (initiator, acceptor)
}

/// A duplex pipe gives us two `DuplexStream` ends; bytes written on one
/// arrive in the other's read buffer. Both ends satisfy
/// `AsyncRead + AsyncWrite + Unpin + Send`, so they slot directly into the
/// generic handshake driver via `connect_with_stream` /
/// `accept_with_stream`.
///
/// The handshake completes synchronously (both sides are driven from the
/// same tokio runtime, no network involved), then a real `DistMessage` is
/// sent from the initiator side and observed on the acceptor side through
/// `AsyncAdapter::poll`.
#[tokio::test]
async fn in_memory_duplex_drives_handshake_and_round_trip_message() {
    let (init_id, acc_id) = identities();

    // 1 MiB buffer: more than enough for the handshake frames + a small
    // application message without any write blocking.
    let (client_stream, server_stream) = duplex(1024 * 1024);

    let connect_opts = ConnectOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };
    let accept_opts = AcceptOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let peer_name = acc_id.node_name.clone();
    let acc_id_for_task = acc_id.clone();
    let accept_opts_for_task = accept_opts.clone();

    // Spawn the acceptor side: drives the dist handshake over the
    // server_stream end of the duplex pipe.
    let accept_handle = tokio::spawn(async move {
        accept_with_stream(
            server_stream,
            &acc_id_for_task,
            COOKIE,
            &accept_opts_for_task,
            &(|_: &NodeName| AcceptDecision::Accept),
        )
        .await
        .expect("accept_with_stream handshake")
    });

    // Initiator side: drives the dist handshake over the client_stream end.
    let mut client_conn =
        connect_with_stream(client_stream, &init_id, &peer_name, COOKIE, &connect_opts)
            .await
            .expect("connect_with_stream handshake");

    let mut server_conn = accept_handle.await.expect("accept task panicked");

    // Sanity: the two sides see each other.
    assert_eq!(client_conn.peer().name, acc_id.node_name);
    assert_eq!(server_conn.peer().name, init_id.node_name);
    assert_eq!(client_conn.local_node_name(), &init_id.node_name);
    assert_eq!(server_conn.local_node_name(), &acc_id.node_name);

    // Send a real application message from client to server over the
    // in-memory pipe.
    let from_pid = Pid::new(
        Atom::from_latin1(b"initiator@127.0.0.1").expect("valid atom"),
        1,
        0,
        init_id.creation(),
    );
    let message = DistMessage::RegSend {
        from: from_pid,
        to_name: Atom::from_latin1(b"some_registered_name").expect("valid atom"),
        message: Term::Atom(Atom::from_latin1(b"hello_in_memory").expect("valid atom")),
        trace_token: None,
    };

    client_conn.send(message).await.expect("send over duplex");

    // Poll the server side. The poll waits up to one tick interval (default
    // 15s) for inbound data, but the duplex pipe is in-process so the
    // message arrives essentially immediately.
    let events = server_conn.poll().await.expect("poll over duplex");

    assert!(
        events.iter().any(|e| matches!(
            e,
            DistEvent::Message(msg) if matches!(msg.as_ref(),
                DistMessage::RegSend { to_name, .. }
                if *to_name == Atom::from_latin1(b"some_registered_name").unwrap()
            )
        )),
        "expected the RegSend to surface from the in-memory transport; got: {events:?}"
    );

    // Round-trip: send a reply back the other way to prove the pipe is
    // bidirectional through the same generic driver.
    let server_from_pid = Pid::new(
        Atom::from_latin1(b"acceptor@127.0.0.1").expect("valid atom"),
        1,
        0,
        acc_id.creation(),
    );
    let reply = DistMessage::RegSend {
        from: server_from_pid,
        to_name: Atom::from_latin1(b"reply_target").expect("valid atom"),
        message: Term::Atom(Atom::from_latin1(b"reply").expect("valid atom")),
        trace_token: None,
    };
    server_conn
        .send(reply)
        .await
        .expect("send reply over duplex");

    let reply_events = client_conn.poll().await.expect("poll for reply");
    assert!(
        reply_events.iter().any(|e| matches!(
            e,
            DistEvent::Message(msg) if matches!(msg.as_ref(),
                DistMessage::RegSend { to_name, .. }
                if *to_name == Atom::from_latin1(b"reply_target").unwrap()
            )
        )),
        "expected the reply RegSend to surface from the in-memory transport; got: {reply_events:?}"
    );

    // Both sides close cleanly through the generic driver.
    client_conn.close().await.expect("client close");
    server_conn.close().await.expect("server close");
}

/// The closing side signals `DistEvent::Closed` exactly once on the next
/// `poll` after the peer drops. Mirrors the TCP behaviour: the duplex pipe
/// surfaces EOF on read when the other end is closed.
#[tokio::test]
async fn in_memory_duplex_surfaces_closed_when_peer_drops() {
    use erly_erldist::NodeDownReason;

    let (init_id, acc_id) = identities();
    let (client_stream, server_stream) = duplex_pipe();

    let connect_opts = ConnectOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };
    let accept_opts = AcceptOptions {
        handshake_timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let peer_name = acc_id.node_name.clone();
    let acc_id_for_task = acc_id.clone();
    let accept_opts_for_task = accept_opts.clone();

    let accept_handle = tokio::spawn(async move {
        accept_with_stream(
            server_stream,
            &acc_id_for_task,
            COOKIE,
            &accept_opts_for_task,
            &(|_: &NodeName| AcceptDecision::Accept),
        )
        .await
        .expect("accept_with_stream handshake")
    });

    let mut client_conn =
        connect_with_stream(client_stream, &init_id, &peer_name, COOKIE, &connect_opts)
            .await
            .expect("connect_with_stream handshake");

    let server_conn = accept_handle.await.expect("accept task panicked");

    // Drop the server side: the read end on the client side observes EOF.
    drop(server_conn);

    // The next poll surfaces DistEvent::Closed exactly once. Allow a brief
    // yield for the duplex pipe to propagate the EOF.
    tokio::task::yield_now().await;

    let events = client_conn.poll().await.expect("poll must return Closed");
    assert!(
        events.iter().any(|e| matches!(
            e,
            DistEvent::Closed {
                reason: NodeDownReason::ConnectionClosed,
            }
        )),
        "expected Closed {{ ConnectionClosed }} on peer drop; got: {events:?}"
    );
}

// Small wrapper so the second test reads cleanly. tokio::io::duplex returns
// the same type for both ends; the alias keeps the call sites legible.
fn duplex_pipe() -> (tokio::io::DuplexStream, tokio::io::DuplexStream) {
    duplex(1024 * 1024)
}
