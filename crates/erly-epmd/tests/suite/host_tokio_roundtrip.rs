//! Local integration round trip: the in-tree tokio client
//! (`erly_epmd::tokio::EpmdClient`) drives the in-tree tokio daemon
//! (`erly_epmd::tokio::EpmdHost`) over a real loopback TCP connection.
//!
//! This proves the two halves compose on a real socket. It is not itself
//! an OTP-faithfulness proof: that evidence lives in the committed
//! `epmd_oracle` differential suite, which pins the client codec against
//! byte streams captured from a real OTP `epmd` (`epmd_srv.c` /
//! `erl_epmd.erl`).

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use erly_epmd::host::MAX_REQUEST_BODY;
use erly_epmd::tokio::{EpmdClient, EpmdHost, EpmdTokioError};
use erly_epmd::{NodeType, PortResponse, Protocol, RegisterRequest};

/// Bind the host on an ephemeral loopback port and spawn its accept loop.
async fn spawn_host() -> SocketAddr {
    spawn_host_with_packet_timeout(None).await
}

/// As [`spawn_host`], optionally shortening the idle timeout so a test does
/// not have to wait out OTP's 60-second default.
async fn spawn_host_with_packet_timeout(packet_timeout: Option<Duration>) -> SocketAddr {
    let host = EpmdHost::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind ephemeral EPMD host");
    let host = match packet_timeout {
        Some(timeout) => host.with_packet_timeout(timeout),
        None => host,
    };
    let addr = host.local_addr().expect("host local addr");
    tokio::spawn(async move {
        let _ = host.serve().await;
    });
    // Give the accept loop a tick to start.
    tokio::time::sleep(Duration::from_millis(20)).await;
    addr
}

#[tokio::test]
async fn real_client_registers_looks_itself_up_lists_then_close_drops_it() {
    let addr = spawn_host().await;
    let client = EpmdClient::new(addr);

    // --- REGISTER: the real client holds the connection open. ---
    let registration = client
        .register(&RegisterRequest::new("rensselaer".to_owned(), 4711))
        .await
        .expect("daemon accepts the registration");
    assert!(
        registration.creation() >= 4,
        "version-6 creation is floored at 4, got {}",
        registration.creation()
    );

    // --- PORT_PLEASE2: look the node up. ---
    match client.port_please("rensselaer").await.expect("port_please") {
        PortResponse::Found(reg) => {
            assert_eq!(reg.port, 4711);
            assert_eq!(reg.name, "rensselaer");
            assert_eq!(reg.node_type, NodeType::Normal);
            assert_eq!(reg.protocol, Protocol::TcpIpv4);
        }
        PortResponse::NotFound { .. } => panic!("registered node should be found"),
    }

    // --- NAMES: the node appears in the dump. ---
    let names = client.names().await.expect("names");
    assert_eq!(names.epmd_port, u32::from(addr.port()));
    assert!(
        names
            .entries
            .iter()
            .any(|e| e.name == "rensselaer" && e.port == 4711),
        "registered node appears in NAMES, got {:?}",
        names.entries
    );

    // --- CONNECTION CLOSE: dropping the registration shuts the socket. ---
    drop(registration);
    // The daemon observes the close on its next read. The whole retry
    // loop is wrapped in one timeout so a NotFound that arrives late (or
    // a lookup that hangs on a stage timeout) cannot stretch the test:
    // the miss must happen within three seconds of the close.
    let unregistered = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match client
                .port_please("rensselaer")
                .await
                .expect("port_please after close")
            {
                PortResponse::NotFound { .. } => break,
                PortResponse::Found(_) => {}
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        unregistered.is_ok(),
        "node still registered 3s after its connection closed"
    );
}

#[tokio::test]
async fn duplicate_registration_is_refused() {
    let addr = spawn_host().await;
    let client = EpmdClient::new(addr);

    let _first = client
        .register(&RegisterRequest::new("twin".to_owned(), 100))
        .await
        .expect("first registration accepted");

    let err = client
        .register(&RegisterRequest::new("twin".to_owned(), 200))
        .await
        .expect_err("duplicate name is refused");
    match err {
        EpmdTokioError::RegistrationRejected { raw_result } => assert_eq!(raw_result, 1),
        other => panic!("expected RegistrationRejected, got {other:?}"),
    }
}

/// A frame whose declared length exceeds the daemon's input cap
/// ([`MAX_REQUEST_BODY`], OTP's `INBUF_SIZE` budget) is refused without
/// the body ever being read: OTP logs "invalid packet size" and closes
/// the connection on the same condition (`epmd_srv.c:673-682`). The
/// daemon must close rather than allocate up to 64 KiB on a 16-bit
/// length prefix.
#[tokio::test]
async fn oversized_frame_length_closes_the_connection_without_reading_a_body() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let addr = spawn_host().await;
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to daemon");

    // Declare a body one byte longer than OTP would read, then send nothing.
    let declared = u16::try_from(MAX_REQUEST_BODY + 1).expect("fits in the length prefix");
    stream
        .write_all(&declared.to_be_bytes())
        .await
        .expect("write length prefix");

    let mut buf = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
        .await
        .expect("daemon must close promptly, not wait for a body it will not read");
    assert_eq!(
        read.expect("read outcome"),
        0,
        "daemon closes the connection with no reply"
    );

    // The daemon itself is still serving: only the offending connection went.
    let client = EpmdClient::new(addr);
    let _ok = client
        .register(&RegisterRequest::new("survivor".to_owned(), 4712))
        .await
        .expect("daemon still accepts registrations");
}

/// A client that declares a body and then goes silent must not own its
/// connection task forever. OTP closes any connection without `keep` whose
/// last activity is older than `g->packet_timeout` (`epmd_srv.c::main_loop`
/// connection sweep, default `CLOSE_TIMEOUT` = 60s in `epmd_int.h`).
#[tokio::test]
async fn a_silent_client_is_dropped_once_the_packet_timeout_elapses() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let addr = spawn_host_with_packet_timeout(Some(Duration::from_millis(200))).await;
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to daemon");

    // A length prefix the daemon will happily accept, then nothing at all.
    stream
        .write_all(&5u16.to_be_bytes())
        .await
        .expect("write length prefix");

    let mut buf = [0u8; 1];

    // Well inside the timeout the connection is still ours.
    tokio::time::timeout(Duration::from_millis(50), stream.read(&mut buf))
        .await
        .expect_err("the daemon must not drop a connection before it falls idle");

    // Past it, the daemon closes with no reply, as `epmd_conn_close` does.
    // The 5-second window is the eventual-cleanup bound, well past the
    // 200 ms packet timeout; the test asserts the sweep happened, not its
    // exact expiration instant.
    let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
        .await
        .expect("the stalled connection must be swept, not held forever");
    assert_eq!(
        read.expect("read outcome"),
        0,
        "daemon closes the stalled connection with no reply"
    );

    // Only the offending connection went.
    let client = EpmdClient::new(addr);
    let _ok = client
        .register(&RegisterRequest::new("survivor".to_owned(), 4713))
        .await
        .expect("daemon still accepts registrations");
}

/// The timeout bounds silence, not slowness: OTP notes activity on every
/// pass through `do_read` (`s->mod_time = current_time(g)`), so a peer that
/// keeps sending is never swept even when the whole frame takes longer than
/// the timeout to arrive.
#[tokio::test]
async fn a_slow_but_talking_client_is_served() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let addr = spawn_host_with_packet_timeout(Some(Duration::from_millis(300))).await;
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to daemon");

    let frame = erly_epmd::encode_port_please("ghost").expect("encode PORT_PLEASE2");
    let (prefix, body) = frame.split_at(2);
    let (body_head, body_tail) = body.split_at(body.len() / 2);

    // The prefix goes out immediately; each body half follows a 200 ms
    // gap. Every gap is shorter than the timeout, the whole transfer takes
    // longer than it, and no idle gap follows the final write (activity,
    // not the sleep, is what keeps the connection alive).
    stream.write_all(prefix).await.expect("write frame prefix");
    for chunk in [body_head, body_tail] {
        tokio::time::sleep(Duration::from_millis(200)).await;
        stream.write_all(chunk).await.expect("write frame chunk");
    }

    let mut reply = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut reply))
        .await
        .expect("the daemon must answer a slow client")
        .expect("read PORT2_RESP");
    match erly_epmd::decode_port_response(&reply).expect("decode PORT2_RESP") {
        PortResponse::NotFound { .. } => {}
        PortResponse::Found(reg) => panic!("no node was registered, got {reg:?}"),
    }
}

/// A registered node's connection carries OTP's `keep` flag
/// (`s->keep = EPMD_TRUE` after a successful `ALIVE2_RESP`) and is exempt
/// from the sweep -- staying silent is exactly what the registration means.
#[tokio::test]
async fn a_registered_connection_is_exempt_from_the_packet_timeout() {
    let addr = spawn_host_with_packet_timeout(Some(Duration::from_millis(100))).await;
    let client = EpmdClient::new(addr);

    let _registration = client
        .register(&RegisterRequest::new("patient".to_owned(), 4714))
        .await
        .expect("daemon accepts the registration");

    // Several timeouts' worth of silence on the registration connection.
    tokio::time::sleep(Duration::from_millis(500)).await;

    match client.port_please("patient").await.expect("port_please") {
        PortResponse::Found(reg) => assert_eq!(reg.port, 4714),
        PortResponse::NotFound { .. } => {
            panic!("a kept connection must not be swept for being idle")
        }
    }
}

/// OTP treats input on a kept registration socket as the end of the
/// registration: `do_read`'s kept arm unregisters and closes on any read
/// outcome (`epmd_srv.c:627-635`). A registration socket is a liveness
/// channel, not a request channel.
#[tokio::test]
async fn input_on_a_kept_socket_ends_the_registration() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let addr = spawn_host().await;
    let client = EpmdClient::new(addr);
    let registration = client
        .register(&RegisterRequest::new("chatty".to_owned(), 5002))
        .await
        .expect("registration accepted");

    // Take the raw registration socket and send one stray byte.
    let mut sock = registration.into_inner();
    sock.write_all(b"x").await.expect("write one byte");

    // The daemon must close the registration socket.
    let mut buf = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf))
        .await
        .expect("daemon must close a kept socket after input, not park forever");
    assert_eq!(
        read.expect("read outcome"),
        0,
        "daemon closes a kept socket with no reply"
    );

    // And the node must be gone.
    match client.port_please("chatty").await.expect("port_please") {
        PortResponse::NotFound { .. } => {}
        PortResponse::Found(_) => {
            panic!("input on a kept socket must end the registration")
        }
    }
}

/// Dropping the `serve` future must retire what the host accepted. An
/// embedder that races `serve` against its own shutdown signal drops the
/// loser; the listener going away alone is not enough, because the
/// accepted workers own the sockets and, with them, the registrations.
#[tokio::test]
async fn dropping_the_serve_future_retires_registrations() {
    use tokio::io::AsyncReadExt as _;

    let host = EpmdHost::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind ephemeral EPMD host");
    let addr = host.local_addr().expect("host local addr");
    // Boxed and held in an Option so the cancellation below genuinely
    // drops the future (a bare `pin!` borrow would defer it).
    let mut serve = Some(Box::pin(host.serve()));

    let client = EpmdClient::new(addr);
    // The registration needs a live accept loop, so drive `serve` in a
    // select until the client call completes.
    let request = RegisterRequest::new("dropper".to_owned(), 5001);
    let registration = tokio::select! {
        done = serve.as_mut().unwrap() => panic!("serve finished early: {done:?}"),
        registered = client.register(&request) => {
            registered.expect("registration accepted")
        }
    };
    // Hold the raw registration socket: it is the evidence of worker
    // retirement.
    let mut sock = registration.into_inner();

    // Cancel the accept loop the way a racing shutdown does.
    drop(serve.take());

    // The worker must wake, close its socket, and evict the node.
    let mut buf = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf))
        .await
        .expect("a worker must not outlive the dropped serve future");
    assert_eq!(
        read.expect("read outcome"),
        0,
        "the registration socket must be closed when serve is dropped"
    );
}

/// A `STOP_REQ` that committed the removal retires the stopped node's
/// connection: OTP closes the target before writing the STOPPED reply
/// (`conn_close_fd` precedes the reply, `epmd_srv.c:1068-1077`).
#[tokio::test]
async fn stop_retires_the_stopped_nodes_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let addr = spawn_host().await;
    let client = EpmdClient::new(addr);
    let registration = client
        .register(&RegisterRequest::new("doomed".to_owned(), 5003))
        .await
        .expect("registration accepted");
    let mut target = registration.into_inner();

    // A fresh connection sends STOP for "doomed".
    let mut stopper = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect for STOP");
    let mut body = vec![erly_epmd::tags::STOP_REQ];
    body.extend_from_slice(b"doomed");
    stopper
        .write_all(&(body.len() as u16).to_be_bytes())
        .await
        .expect("write length");
    stopper.write_all(&body).await.expect("write STOP frame");

    // The target socket must be closed by the daemon.
    let mut buf = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(5), target.read(&mut buf))
        .await
        .expect("target must be retired when the removal commits");
    assert_eq!(
        read.expect("read outcome"),
        0,
        "target is closed without a reply"
    );

    // And the table entry is gone.
    match client.port_please("doomed").await.expect("port_please") {
        PortResponse::NotFound { .. } => {}
        PortResponse::Found(_) => panic!("a STOP'd node must leave the table"),
    }
}
