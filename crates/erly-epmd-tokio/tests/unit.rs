//! Unit tests for `erly-epmd-tokio`.
//!
//! Uses an in-process scripted-EPMD harness: a `TcpListener` bound to
//! `127.0.0.1:0` that accepts one connection per test, reads the client
//! request bytes, writes a canned reply, then closes. This lets every
//! error path and happy path be exercised without a real `epmd` binary.

use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};

use erly_epmd::{NamesEntry, NodeType, PortResponse, Protocol, RegisterRequest};
use erly_epmd_tokio::{CloseStage, EpmdClient, EpmdTokioError, KillResponse};

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

/// Bind a local listener and return its address + the accept closure.
///
/// `action` is called with the accepted `std::net::TcpStream` on a background
/// thread. The returned `SocketAddr` is the address the client should connect
/// to.
fn spawn_epmd_harness<F>(action: F) -> SocketAddr
where
    F: FnOnce(std::net::TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        action(stream);
    });
    addr
}

/// Simple emitter: read one length-prefixed EPMD request frame, write
/// `reply_bytes`, then close.
///
/// Every EPMD client transaction is a single length-prefixed frame:
/// 2-byte big-endian length, then that-many payload bytes.
fn spawn_epmd_emitter(reply_bytes: Vec<u8>) -> SocketAddr {
    spawn_epmd_harness(move |mut stream| {
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .ok();
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            let _ = stream.read_exact(&mut payload);
        }
        stream.write_all(&reply_bytes).ok();
        // Drop closes the stream -> EOF for read_to_eof callers.
    })
}

/// Bind a listener for register tests. The harness accepts the connection,
/// reads the request frame with a short timeout (register keeps the
/// connection open after sending), writes `reply_bytes`, then holds the
/// stream open indefinitely so the registration stays alive for the test.
///
/// Returns the loopback port the harness is listening on.
fn spawn_register_harness(reply_bytes: Vec<u8>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local_addr").port();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(200)))
            .ok();
        // Drain request bytes with timeout.
        let mut buf = [0u8; 256];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::TimedOut
                        || e.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    break;
                }
                Err(_) => break,
            }
        }
        stream.write_all(&reply_bytes).ok();
        // Keep the stream open: EPMD registration socket must stay alive.
        std::mem::forget(stream);
    });
    port
}

/// Spawn a names emitter whose 4-byte port header matches the listen port.
fn spawn_names_emitter(body_suffix: &[u8]) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    let port = addr.port();
    let mut reply = (port as u32).to_be_bytes().to_vec();
    reply.extend_from_slice(body_suffix);
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .ok();
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            let _ = stream.read_exact(&mut payload);
        }
        stream.write_all(&reply).ok();
    });
    addr
}

// ---------------------------------------------------------------------------
// Canonical reply bytes
// ---------------------------------------------------------------------------

fn alive2x_resp_ok(creation: u32) -> Vec<u8> {
    let c = creation.to_be_bytes();
    vec![118, 0, c[0], c[1], c[2], c[3]]
}

fn alive2x_resp_rejected() -> Vec<u8> {
    vec![118, 1, 0, 0, 0, 0]
}

fn alive2_resp_ok(creation: u16) -> Vec<u8> {
    let c = creation.to_be_bytes();
    vec![121, 0, c[0], c[1]]
}

fn port2_resp_found() -> Vec<u8> {
    let name = b"mynode";
    let nlen = (name.len() as u16).to_be_bytes();
    let mut v = vec![
        119, 0, // tag + result=0
        0x27, 0x0F, // port 9999
        77,   // Normal
        0,    // TcpIpv4
        0, 6, // highvsn
        0, 6, // lowvsn
        nlen[0], nlen[1],
    ];
    v.extend_from_slice(name);
    v.extend_from_slice(&[0, 0]); // elen=0
    v
}

fn port2_resp_not_found() -> Vec<u8> {
    vec![119, 1]
}

fn kill_resp_ok() -> Vec<u8> {
    b"OK".to_vec()
}

fn kill_resp_refused() -> Vec<u8> {
    b"NO".to_vec()
}

// ---------------------------------------------------------------------------
// port_please: happy paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn port_please_found() {
    let addr = spawn_epmd_emitter(port2_resp_found());
    let client = EpmdClient::new(addr);

    let resp = client.port_please("mynode").await.expect("port_please");
    match resp {
        PortResponse::Found(reg) => {
            assert_eq!(reg.port, 9999);
            assert_eq!(reg.name, "mynode");
            assert_eq!(reg.node_type, NodeType::Normal);
            assert_eq!(reg.protocol, Protocol::TcpIpv4);
        }
        other => panic!("expected Found, got {other:?}"),
    }
}

#[tokio::test]
async fn port_please_not_found() {
    let addr = spawn_epmd_emitter(port2_resp_not_found());
    let client = EpmdClient::new(addr);

    let resp = client.port_please("ghost").await.expect("port_please");
    assert!(
        matches!(resp, PortResponse::NotFound { result: 1 }),
        "expected NotFound, got {resp:?}"
    );
}

// ---------------------------------------------------------------------------
// port_please: error paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn port_please_connect_refused() {
    // Bind and immediately drop to free the port.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    drop(listener);

    let client = EpmdClient::new(addr);
    let err = client.port_please("x").await.expect_err("should fail");
    assert!(
        matches!(err, EpmdTokioError::Connect { .. }),
        "expected Connect, got: {err}"
    );
}

#[tokio::test]
async fn port_please_empty_name_encode_error() {
    // Encode runs synchronously before any connect attempt, so no harness
    // and no live listener are needed; the address is never dialled.
    let addr: SocketAddr = "127.0.0.1:1".parse().expect("parse");
    let client = EpmdClient::new(addr);
    let err = client.port_please("").await.expect_err("empty name");
    assert!(
        matches!(err, EpmdTokioError::Encode(_)),
        "expected Encode, got: {err}"
    );
}

#[tokio::test]
async fn port_please_closed_before_reply() {
    let addr = spawn_epmd_harness(|stream| {
        drop(stream);
    });
    let client = EpmdClient::new(addr);
    let err = client.port_please("x").await.expect_err("should fail");
    assert!(
        matches!(
            err,
            EpmdTokioError::Closed {
                stage: CloseStage::BeforeReply
            }
        ) | matches!(err, EpmdTokioError::Write(_) | EpmdTokioError::Read(_)),
        "expected Closed(BeforeReply) or I/O error, got: {err}"
    );
}

#[tokio::test]
async fn port_please_decode_error() {
    let addr = spawn_epmd_emitter(vec![0xFF, 0xDE, 0xAD]);
    let client = EpmdClient::new(addr);
    let err = client.port_please("x").await.expect_err("should fail");
    assert!(
        matches!(err, EpmdTokioError::Decode(_)),
        "expected Decode, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// names: happy paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn names_empty() {
    let addr = spawn_names_emitter(b"");
    let client = EpmdClient::new(addr);

    let resp = client.names().await.expect("names");
    assert_eq!(resp.epmd_port, u32::from(addr.port()));
    assert!(resp.entries.is_empty());
}

#[tokio::test]
async fn names_multi_entry() {
    let addr = spawn_names_emitter(b"name foo at port 1234\nname bar at port 5678\n");
    let client = EpmdClient::new(addr);

    let resp = client.names().await.expect("names");
    assert_eq!(resp.entries.len(), 2);
    assert_eq!(
        resp.entries[0],
        NamesEntry {
            name: "foo".to_owned(),
            port: 1234
        }
    );
    assert_eq!(
        resp.entries[1],
        NamesEntry {
            name: "bar".to_owned(),
            port: 5678
        }
    );
}

// ---------------------------------------------------------------------------
// names: error paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn names_epmd_port_mismatch() {
    // Emitter sends a NAMES_RESP whose 4-byte port header is 4369, but we
    // connect on a random OS-assigned port that is almost certainly not 4369.
    let reply = 4369u32.to_be_bytes().to_vec();
    let addr = spawn_epmd_emitter(reply);
    assert_ne!(addr.port(), 4369, "random port should not be 4369");

    let client = EpmdClient::new(addr);
    let err = client.names().await.expect_err("mismatch should fail");
    match err {
        EpmdTokioError::EpmdPortMismatch { got, expected } => {
            assert_eq!(got, 4369);
            assert_eq!(expected, addr.port());
        }
        other => panic!("expected EpmdPortMismatch, got: {other}"),
    }
}

#[tokio::test]
async fn names_port_match_succeeds() {
    let addr = spawn_names_emitter(b"");
    let client = EpmdClient::new(addr);
    let resp = client.names().await.expect("matching port should succeed");
    assert_eq!(resp.epmd_port, u32::from(addr.port()));
    assert!(resp.entries.is_empty());
}

#[tokio::test]
async fn names_connection_closed_before_reply() {
    let addr = spawn_epmd_harness(|stream| {
        drop(stream);
    });
    let client = EpmdClient::new(addr);
    let err = client.names().await.expect_err("should fail");
    assert!(
        matches!(
            err,
            EpmdTokioError::Closed {
                stage: CloseStage::BeforeReply
            }
        ) | matches!(err, EpmdTokioError::Write(_) | EpmdTokioError::Read(_)),
        "expected Closed(BeforeReply) or I/O error, got: {err}"
    );
}

#[tokio::test]
async fn names_decode_error() {
    // The NAMES_RESP requires a 4-byte port header. Send fewer than 4 bytes
    // to force the decoder to fail before it can parse the header.
    let addr = spawn_epmd_emitter(vec![0xFF, 0xDE, 0xAD]);
    let client = EpmdClient::new(addr);
    let err = client.names().await.expect_err("should fail");
    assert!(
        matches!(err, EpmdTokioError::Decode(_)),
        "expected Decode, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// kill: happy paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kill_ok() {
    let addr = spawn_epmd_emitter(kill_resp_ok());
    let client = EpmdClient::new(addr);

    let resp = client.kill().await.expect("kill");
    assert_eq!(resp, KillResponse::Ok);
}

#[tokio::test]
async fn kill_refused() {
    let addr = spawn_epmd_emitter(kill_resp_refused());
    let client = EpmdClient::new(addr);

    let resp = client.kill().await.expect("kill");
    assert_eq!(resp, KillResponse::Refused);
}

// ---------------------------------------------------------------------------
// kill: error path
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kill_closed_mid_reply() {
    // Send only one byte of a two-byte reply, triggering MidReply.
    let addr = spawn_epmd_emitter(vec![b'O']);
    let client = EpmdClient::new(addr);

    let err = client.kill().await.expect_err("should fail");
    assert!(
        matches!(
            err,
            EpmdTokioError::Closed {
                stage: CloseStage::MidReply
            }
        ),
        "expected Closed(MidReply), got: {err}"
    );
}

// ---------------------------------------------------------------------------
// register: happy paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn register_success() {
    let port = spawn_register_harness(alive2x_resp_ok(42));
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let client = EpmdClient::new(addr);

    let req = RegisterRequest::new("testnode".to_owned(), 7777);
    let reg = client.register(&req).await.expect("register");

    assert_eq!(reg.creation(), 42);
    assert_eq!(reg.name(), "testnode");
    assert_eq!(reg.listen_port(), 7777);
}

#[tokio::test]
async fn register_legacy_alive2_resp() {
    let port = spawn_register_harness(alive2_resp_ok(0x0102));
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let client = EpmdClient::new(addr);

    let req = RegisterRequest::new("legacynode".to_owned(), 6666);
    let reg = client.register(&req).await.expect("register");
    assert_eq!(reg.creation(), 0x0102u32);
    assert_eq!(reg.name(), "legacynode");
    assert_eq!(reg.listen_port(), 6666);
}

#[tokio::test]
async fn register_accessors() {
    let port = spawn_register_harness(vec![118, 0, 0, 0, 0, 99]);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let client = EpmdClient::new(addr);

    let req = RegisterRequest::new("mynode".to_owned(), 1234);
    let reg = client.register(&req).await.expect("register");

    assert_eq!(reg.creation(), 99);
    assert_eq!(reg.name(), "mynode");
    assert_eq!(reg.listen_port(), 1234);
}

#[tokio::test]
async fn registration_into_inner_does_not_panic() {
    let port = spawn_register_harness(vec![118, 0, 0, 0, 0, 7]);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let client = EpmdClient::new(addr);

    let req = RegisterRequest::new("innernode".to_owned(), 3333);
    let reg = client.register(&req).await.expect("register");
    let _raw = reg.into_inner();
    // No panic = pass.
}

// ---------------------------------------------------------------------------
// register: error paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn register_rejected() {
    let port = spawn_register_harness(alive2x_resp_rejected());
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let client = EpmdClient::new(addr);

    let req = RegisterRequest::new("dupenode".to_owned(), 7777);
    let err = client.register(&req).await.expect_err("should be rejected");
    assert!(
        matches!(err, EpmdTokioError::RegistrationRejected { raw_result: 1 }),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn register_empty_name_encode_error() {
    // Encode runs synchronously before any connect attempt, so no harness
    // and no live listener are needed; the address is never dialled.
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1);
    let client = EpmdClient::new(addr);

    let req = RegisterRequest::new(String::new(), 7777);
    let err = client.register(&req).await.expect_err("empty name");
    assert!(
        matches!(err, EpmdTokioError::Encode(_)),
        "expected Encode, got: {err}"
    );
}

#[tokio::test]
async fn register_connection_closed_before_reply() {
    // Harness accepts the connection, drains the request, then closes
    // immediately without sending any reply bytes.
    let listener_addr = spawn_epmd_harness(|mut stream| {
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(200)))
            .ok();
        let mut buf = [0u8; 256];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::TimedOut
                        || e.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    break;
                }
                Err(_) => break,
            }
        }
        // Drop closes the stream before any reply byte is sent.
    });
    let client = EpmdClient::new(listener_addr);
    let req = RegisterRequest::new("closedearly".to_owned(), 7777);
    let err = client
        .register(&req)
        .await
        .expect_err("should fail before reply");
    assert!(
        matches!(
            err,
            EpmdTokioError::Closed {
                stage: CloseStage::BeforeReply
            }
        ),
        "expected Closed(BeforeReply), got: {err}"
    );
}

#[tokio::test]
async fn register_unknown_tag_decode_error() {
    let port = spawn_register_harness(vec![0xAB, 0x00, 0x00, 0x00, 0x00, 0x00]);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let client = EpmdClient::new(addr);

    let req = RegisterRequest::new("testnode".to_owned(), 7777);
    let err = client.register(&req).await.expect_err("unknown tag");
    assert!(
        matches!(err, EpmdTokioError::Decode(_)),
        "expected Decode, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// EpmdRegistration: PartialEq / Eq
// ---------------------------------------------------------------------------

#[tokio::test]
async fn registration_partial_eq_equal() {
    let port_a = spawn_register_harness(vec![118, 0, 0, 0, 0, 7]);
    let port_b = spawn_register_harness(vec![118, 0, 0, 0, 0, 7]);

    let req = RegisterRequest::new("eqnode".to_owned(), 5000);
    let client_a = EpmdClient::new(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port_a));
    let client_b = EpmdClient::new(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port_b));

    let reg_a = client_a.register(&req).await.expect("register a");
    let reg_b = client_b.register(&req).await.expect("register b");

    assert_eq!(reg_a, reg_b);
}

#[tokio::test]
async fn registration_partial_eq_different_creation() {
    let port_a = spawn_register_harness(vec![118, 0, 0, 0, 0, 1]);
    let port_b = spawn_register_harness(vec![118, 0, 0, 0, 0, 2]);

    let req = RegisterRequest::new("neqnode".to_owned(), 5000);
    let client_a = EpmdClient::new(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port_a));
    let client_b = EpmdClient::new(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port_b));

    let reg_a = client_a.register(&req).await.expect("register a");
    let reg_b = client_b.register(&req).await.expect("register b");

    assert_ne!(reg_a, reg_b);
}

// ---------------------------------------------------------------------------
// EpmdClient: addr accessor
// ---------------------------------------------------------------------------

#[test]
fn client_addr_roundtrip() {
    let addr: SocketAddr = "127.0.0.1:4369".parse().expect("parse");
    let client = EpmdClient::new(addr);
    assert_eq!(client.addr(), addr);
}

// ---------------------------------------------------------------------------
// register: single-deadline reply read
// ---------------------------------------------------------------------------

/// Verifies that when the daemon sends the tag byte and then closes, the
/// register call surfaces `Closed(MidReply)` rather than a secondary
/// timeout or a spurious decode error. This exercises the single-deadline
/// async block: both the tag-byte read and the remainder read execute
/// inside one `timeout(REPLY_TIMEOUT, async { ... })`, so a close between
/// the two reads is still caught and correctly mapped from `BeforeReply`
/// (from the inner read's perspective) to `MidReply` (from register's
/// perspective: the tag was already received).
///
/// The full 10-second deadline path is not exercised in the unit suite
/// (that would make tests unacceptably slow). What is verified here is
/// structural: the error-mapping and propagation path through the shared
/// async block behaves correctly when the connection drops mid-reply.
#[tokio::test]
async fn register_reply_close_after_tag_is_mid_reply() {
    // Harness sends only the tag byte for ALIVE2_X_RESP (118), then closes.
    let port = spawn_epmd_harness(|mut stream| {
        use std::io::Write as _;
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(200)))
            .ok();
        // Drain request bytes.
        let mut buf = [0u8; 256];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::TimedOut
                        || e.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    break;
                }
                Err(_) => break,
            }
        }
        // Send just the tag byte and close immediately.
        let _ = stream.write_all(&[118u8]);
        // Drop closes the stream.
    });
    let port = port.port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let client = EpmdClient::new(addr);

    let req = RegisterRequest::new("testnode".to_owned(), 7777);
    let err = client
        .register(&req)
        .await
        .expect_err("should fail mid-reply");
    assert!(
        matches!(
            err,
            EpmdTokioError::Closed {
                stage: CloseStage::MidReply
            }
        ),
        "expected Closed(MidReply) when tag arrives then connection closes, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// Timeout: read timeout fires when daemon accepts but never replies
// ---------------------------------------------------------------------------

/// Display smoke test for both `TimeoutStage` variants. The real timeout
/// path is exercised by [`port_please_read_timeout`] below.
#[test]
fn timeout_error_display_renders_stage() {
    use erly_epmd_tokio::TimeoutStage;
    let e = erly_epmd_tokio::EpmdTokioError::Timeout {
        stage: TimeoutStage::Connect,
    };
    assert!(e.to_string().contains("connect"), "wrong display: {e}");
    let e = erly_epmd_tokio::EpmdTokioError::Timeout {
        stage: TimeoutStage::Read,
    };
    assert!(e.to_string().contains("read"), "wrong display: {e}");
}

/// Drives the read-timeout path: the harness accepts the connection and
/// reads the request, but holds the socket open without replying. Using a
/// 50 ms deadline via the `with_reply_timeout` test hook, `port_please`
/// surfaces `Timeout { Read }`.
#[tokio::test]
async fn port_please_read_timeout() {
    use erly_epmd_tokio::TimeoutStage;
    use std::time::Duration;

    let addr = spawn_epmd_harness(|mut stream| {
        // Drain the request frame, then hold the socket open silently.
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .ok();
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            let _ = stream.read_exact(&mut payload);
        }
        // Hold the connection open well beyond the test deadline so the
        // client's `read_to_eof` is the deadline that fires, not EOF.
        std::thread::sleep(Duration::from_secs(2));
    });

    let client = EpmdClient::with_reply_timeout(addr, Duration::from_millis(50));
    let err = client.port_please("x").await.expect_err("should time out");
    assert!(
        matches!(
            err,
            EpmdTokioError::Timeout {
                stage: TimeoutStage::Read
            }
        ),
        "expected Timeout(Read), got: {err}"
    );
}
