//! Unit tests for the tokio client (`erly_epmd::tokio::EpmdClient`).
//!
//! Uses an in-process scripted-EPMD harness: a `TcpListener` bound to
//! `127.0.0.1:0` that accepts one connection per test, reads the client
//! request bytes, writes a canned reply, then closes. This lets every
//! error path and happy path be exercised without a real `epmd` binary.

use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};

use erly_epmd::tokio::{CloseStage, EpmdClient, EpmdTokioError, KillResponse};
use erly_epmd::{NamesEntry, NodeType, PortResponse, Protocol, RegisterRequest};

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
/// reads exactly one length-prefixed request frame (the shape `register`
/// writes), replies with `reply_bytes` only if that frame arrived whole,
/// then keeps reading until the client closes, logging any further bytes
/// it receives. The registration socket stays open for the test because
/// the harness holds the stream; it is dropped on EOF or the read timeout
/// rather than leaked.
///
/// Returns the loopback port the harness is listening on plus a handle
/// whose join yields the full byte log.
fn spawn_register_harness(reply_bytes: Vec<u8>) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local_addr").port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .ok();
        let mut received = Vec::new();
        let mut len_buf = [0u8; 2];
        let mut framed = stream.read_exact(&mut len_buf).is_ok();
        if framed {
            received.extend_from_slice(&len_buf);
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            framed = stream.read_exact(&mut payload).is_ok();
            if framed {
                received.extend_from_slice(&payload);
            }
        }
        // Reply only to a complete frame: a failed read means the peer
        // went away and no reply is owed.
        if framed {
            stream.write_all(&reply_bytes).ok();
        }
        // Hold the registration socket open until the client closes,
        // recording anything it writes in the meantime.
        let mut buf = [0u8; 64];
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => received.extend_from_slice(&buf[..n]),
            }
        }
        received
    });
    (port, handle)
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
        ) | matches!(
            err,
            EpmdTokioError::Write { .. } | EpmdTokioError::Read { .. }
        ),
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
        ) | matches!(
            err,
            EpmdTokioError::Write { .. } | EpmdTokioError::Read { .. }
        ),
        "expected Closed(BeforeReply) or I/O error, got: {err}"
    );
}

#[tokio::test]
async fn names_truncated_header_is_mid_reply() {
    // The NAMES_RESP starts with a 4-byte port header. Send fewer than 4
    // bytes so the header-first read surfaces Closed(MidReply) -- mirrors
    // the blocking sibling which reads the 4-byte header up front before
    // touching the body. (Pre-refactor the path read-to-EOF the full reply
    // and surfaced Decode via the codec's Truncated; post-refactor
    // truncated header bytes never reach the decoder.)
    let addr = spawn_epmd_emitter(vec![0xFF, 0xDE, 0xAD]);
    let client = EpmdClient::new(addr);
    let err = client.names().await.expect_err("should fail");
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
    let (port, _handle) = spawn_register_harness(alive2x_resp_ok(42));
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
    let (port, _handle) = spawn_register_harness(alive2_resp_ok(0x0102));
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
    let (port, _handle) = spawn_register_harness(vec![118, 0, 0, 0, 0, 99]);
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
    let (port, handle) = spawn_register_harness(vec![118, 0, 0, 0, 0, 7]);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let client = EpmdClient::new(addr);

    let req = RegisterRequest::new("innernode".to_owned(), 3333);
    let reg = client.register(&req).await.expect("register");
    let mut raw = reg.into_inner();
    // The caller owns the socket now: it is still connected and usable,
    // which a byte the caller writes reaching the scripted peer proves.
    assert!(
        raw.peer_addr().is_ok(),
        "extracted socket should still hold its connection"
    );
    use tokio::io::AsyncWriteExt as _;
    raw.write_all(b"!")
        .await
        .expect("write on the extracted socket");
    drop(raw);
    let received = handle.join().expect("harness joined");
    assert_eq!(
        received.last(),
        Some(&b'!'),
        "a byte written on the extracted socket must reach the peer"
    );
}

// ---------------------------------------------------------------------------
// register: error paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn register_rejected() {
    let (port, _handle) = spawn_register_harness(alive2x_resp_rejected());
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
    // Encode runs synchronously before any connect attempt, so no scripted
    // harness is needed; a plain, never-served listener supplies the
    // address.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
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
    // Harness accepts the connection, reads the request frame, then closes
    // immediately without sending any reply bytes.
    let listener_addr = spawn_epmd_harness(|mut stream| {
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .ok();
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            let _ = stream.read_exact(&mut payload);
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
    let (port, _handle) = spawn_register_harness(vec![0xAB, 0x00, 0x00, 0x00, 0x00, 0x00]);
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
    let (port_a, _handle_a) = spawn_register_harness(vec![118, 0, 0, 0, 0, 7]);
    let (port_b, _handle_b) = spawn_register_harness(vec![118, 0, 0, 0, 0, 7]);

    let req = RegisterRequest::new("eqnode".to_owned(), 5000);
    let client_a = EpmdClient::new(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port_a));
    let client_b = EpmdClient::new(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port_b));

    let reg_a = client_a.register(&req).await.expect("register a");
    let reg_b = client_b.register(&req).await.expect("register b");

    assert_eq!(reg_a, reg_b);
}

#[tokio::test]
async fn registration_partial_eq_different_creation() {
    let (port_a, _handle_a) = spawn_register_harness(vec![118, 0, 0, 0, 0, 1]);
    let (port_b, _handle_b) = spawn_register_harness(vec![118, 0, 0, 0, 0, 2]);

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
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .ok();
        // Read the request frame.
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            let _ = stream.read_exact(&mut payload);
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
// ConnectionReset is mapped to typed Closed (sibling-drift parity with
// the blocking adapter)
// ---------------------------------------------------------------------------

/// Force a TCP RST on drop by setting SO_LINGER to {on=1, linger=0}. This
/// uses `nix::sys::socket::setsockopt` because `std::net::TcpStream::
/// set_linger` is still behind the unstable `tcp_linger` feature.
fn force_rst_on_drop(stream: &std::net::TcpStream) {
    use nix::sys::socket::sockopt::Linger;
    use std::os::unix::io::AsFd;
    let linger = nix::libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    nix::sys::socket::setsockopt(&stream.as_fd(), Linger, &linger).expect("setsockopt SO_LINGER");
}

/// SO_LINGER with a zero timeout makes `drop` send an RST instead of FIN.
/// The async client must observe ECONNRESET on the read side and surface it
/// as the typed `Closed { stage }` rather than a raw `Read(io::Error)`.
/// Mirrors the blocking sibling's reset-as-close mapping.
///
/// The harness drains the request frame first so the RST lands while the
/// client is reading, not while it is still connecting -- a connect-time
/// RST surfaces as `Connect { source }` which is a different (correct,
/// well-tested) code path.
#[tokio::test]
async fn port_please_reset_before_reply_is_closed() {
    let addr = spawn_epmd_harness(|mut stream| {
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .ok();
        // Drain the PORT_PLEASE request frame so the client has already
        // sent its bytes (i.e. it is now in `read_to_eof`) when we RST.
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            let _ = stream.read_exact(&mut payload);
        }
        force_rst_on_drop(&stream);
        // Drop: kernel sends RST because SO_LINGER timeout is 0.
        drop(stream);
    });

    let client = EpmdClient::new(addr);
    let err = client
        .port_please("x")
        .await
        .expect_err("reset should fail");
    assert!(
        matches!(
            err,
            EpmdTokioError::Closed {
                stage: CloseStage::BeforeReply
            }
        ),
        "expected Closed(BeforeReply) on RST, got: {err}"
    );
}

/// Same as above but the peer writes one reply byte before issuing RST. The
/// client has already accumulated bytes when ECONNRESET fires; `read_exact_n`
/// must surface `Closed { MidReply }` (kill expects 2 bytes).
///
/// Some kernels deliver the data byte cleanly then surface ECONNRESET on the
/// next read attempt; others coalesce data+RST and drop the byte, surfacing
/// ECONNRESET immediately. Either is valid; the assertion permits both, as
/// the load-bearing property is "typed Closed, not raw Read(io::Error)".
#[tokio::test]
async fn kill_reset_mid_reply_is_closed() {
    let addr = spawn_epmd_harness(|mut stream| {
        // Drain the request frame first so we send our partial reply
        // strictly after the request bytes have arrived.
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(200)))
            .ok();
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            let _ = stream.read_exact(&mut payload);
        }
        // Send one of two expected reply bytes, then RST.
        stream.write_all(b"O").ok();
        force_rst_on_drop(&stream);
        drop(stream);
    });

    let client = EpmdClient::new(addr);
    let err = client.kill().await.expect_err("reset should fail");
    assert!(
        matches!(
            err,
            EpmdTokioError::Closed {
                stage: CloseStage::MidReply
            } | EpmdTokioError::Closed {
                stage: CloseStage::BeforeReply
            }
        ),
        "expected typed Closed on RST mid-reply, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// names: header-first cross-check never reads the body on mismatch
// ---------------------------------------------------------------------------

/// When the 4-byte NAMES_RESP header advertises a port that does not match
/// the connected port, the client must surface `EpmdPortMismatch` without
/// draining the body. The harness writes the header then holds the socket
/// open (no body, no FIN) for far longer than the client's reply deadline.
/// With the header-first cross-check, the client returns immediately on
/// mismatch and the test completes in well under the deadline. Without
/// the cross-check, `read_to_eof` would wait for EOF and surface
/// `Timeout { Read }` instead.
#[tokio::test]
async fn names_mismatch_never_reads_body() {
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let server_addr = listener.local_addr().expect("local_addr");
    // Choose a header port value that cannot match the OS-assigned port.
    let bogus_header_port: u32 = 4369;
    assert_ne!(
        u32::from(server_addr.port()),
        bogus_header_port,
        "OS-assigned port collided with bogus header"
    );

    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        // Drain the NAMES_REQ frame so we can prove the request reached us.
        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            let _ = stream.read_exact(&mut payload);
        }
        // Write only the 4-byte header; never write a body. Hold the
        // socket open until the test signals teardown, so the body-read
        // path would block on EOF rather than receiving FIN. With the
        // header-first cross-check in place, the client never reaches a
        // body read; it sees the mismatch and drops the socket.
        stream.write_all(&bogus_header_port.to_be_bytes()).ok();
        let _ = rx.recv();
        drop(stream);
    });

    // Tight reply deadline: with the fix the client returns EpmdPortMismatch
    // long before this; without the fix read_to_eof times out and surfaces
    // Timeout { Read }.
    let client = EpmdClient::with_timeout(server_addr, Duration::from_millis(300));
    let err = client.names().await.expect_err("mismatch should fail");
    // Release the harness thread.
    let _ = tx.send(());
    match err {
        EpmdTokioError::EpmdPortMismatch { got, expected } => {
            assert_eq!(got, bogus_header_port);
            assert_eq!(expected, server_addr.port());
        }
        other => panic!("expected EpmdPortMismatch, got: {other}"),
    }
}

// ---------------------------------------------------------------------------
// Timeout: read timeout fires when daemon accepts but never replies
// ---------------------------------------------------------------------------

/// Check the stage name in the client timeout message.
#[test]
fn timeout_error_display_renders_stage() {
    use erly_epmd::tokio::TimeoutStage;
    for (stage, name) in [
        (TimeoutStage::Connect, "connect"),
        (TimeoutStage::Write, "write"),
        (TimeoutStage::Read, "read"),
    ] {
        let error = EpmdTokioError::Timeout { stage };
        assert_eq!(error.to_string(), format!("epmd {name} timed out"));
    }
}

/// Drives the read-timeout path: the harness accepts the connection and
/// reads the request, then holds the socket open without replying. With
/// `EpmdClient::with_timeout` set to 50 ms per stage, `port_please`
/// returns `Timeout { Read }`.
#[tokio::test]
async fn port_please_read_timeout() {
    use erly_epmd::tokio::TimeoutStage;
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

    let client = EpmdClient::with_timeout(addr, Duration::from_millis(50));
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
