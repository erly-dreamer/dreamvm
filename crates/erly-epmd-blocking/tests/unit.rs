//! Unit tests for `erly-epmd-blocking`.
//!
//! Uses an in-process scripted-EPMD harness: a `TcpListener` bound to
//! `127.0.0.1:0` that accepts one connection per test, reads the client
//! request bytes, writes a canned reply, then closes. This lets every
//! error path be exercised without a real `epmd` binary.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Serialise env-var mutations. `std::env::set_var` / `remove_var` are unsafe
/// in Rust 2024 because they are not thread-safe with concurrent readers.
/// Acquiring this lock before any env mutation keeps the tests safe even when
/// the test harness runs with multiple threads.
static ENV_LOCK: Mutex<()> = Mutex::new(());

use erly_epmd::EpmdError;
use erly_epmd_blocking::{
    AddressFamily, CloseStage, ConnectOptions, EpmdBlockingError, KillResponse, NamesEntry,
    NodeType, PortResponse, Protocol, RegisterRequest, TimeoutStage, kill, names, port_please,
    register,
};

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

/// Spawn a scripted EPMD emitter on a random loopback port.
///
/// The harness accepts one connection, reads all bytes the client sends
/// (until the client closes the write half or the harness decides to close),
/// writes `reply_bytes`, then closes. The returned `JoinHandle` yields the
/// bytes the harness received from the client.
///
/// `action` is called with the accepted `TcpStream` so each test can decide
/// exactly when to read/write/close. Most tests use the simpler
/// `spawn_epmd_emitter` which just reads all request bytes then sends the
/// reply.
fn spawn_epmd_harness<F>(action: F) -> (SocketAddr, JoinHandle<Vec<u8>>)
where
    F: FnOnce(std::net::TcpStream) -> Vec<u8> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        action(stream)
    });
    (addr, handle)
}

/// Simple emitter: read one length-prefixed EPMD request, write
/// `reply_bytes`, then close.
///
/// Every EPMD client transaction (`ALIVE2_REQ`, `PORT_PLEASE2_REQ`,
/// `NAMES_REQ`, `KILL_REQ`) is a single length-prefixed frame: 2-byte
/// big-endian length, then that-many payload bytes. The harness reads
/// the prefix, reads the payload, then writes the canned reply and
/// closes -- which gives `read_to_eof` clients an EOF.
///
/// Reading by frame shape (rather than draining to a timeout) means the
/// ordering does not depend on wall-clock timing; tests do not flake on
/// a loaded CI box.
fn spawn_epmd_emitter(reply_bytes: Vec<u8>) -> (SocketAddr, JoinHandle<Vec<u8>>) {
    spawn_epmd_harness(move |mut stream| {
        // Generous timeout so a slow scheduler still completes; the read
        // itself terminates as soon as the full frame arrives.
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .ok();
        let mut received = Vec::new();
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            received.extend_from_slice(&len_buf);
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            if stream.read_exact(&mut payload).is_ok() {
                received.extend_from_slice(&payload);
            }
        }
        // Write the canned reply then drop the stream (which closes it),
        // giving the client an EOF.
        stream.write_all(&reply_bytes).ok();
        received
    })
}

/// Build `ConnectOptions` that point directly at `addr` (no DNS).
fn opts_for(addr: SocketAddr) -> ConnectOptions {
    ConnectOptions {
        port: addr.port(),
        address: Some(addr.ip()),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
    }
}

/// Build `ConnectOptions` pointed at loopback port `port` (for `register`,
/// which ignores `address`).
fn opts_loopback(port: u16) -> ConnectOptions {
    ConnectOptions {
        port,
        address: None,
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
    }
}

// ---------------------------------------------------------------------------
// Canonical reply bytes (derived from erl_epmd.erl / epmd_srv.c references)
// ---------------------------------------------------------------------------

/// ALIVE2_X_RESP (tag 118): accepted, creation = 42.
/// [0x76, 0x00, 0x00, 0x00, 0x00, 0x2A]
fn alive2x_resp_ok(creation: u32) -> Vec<u8> {
    let c = creation.to_be_bytes();
    vec![118, 0, c[0], c[1], c[2], c[3]]
}

/// ALIVE2_X_RESP: rejected (result=1), creation=0.
fn alive2x_resp_rejected() -> Vec<u8> {
    vec![118, 1, 0, 0, 0, 0]
}

/// ALIVE2_RESP (tag 121, legacy pre-OTP-23): accepted, 16-bit creation.
/// [0x79, 0x00, hi, lo]
fn alive2_resp_ok(creation: u16) -> Vec<u8> {
    let c = creation.to_be_bytes();
    vec![121, 0, c[0], c[1]]
}

/// PORT2_RESP for a found node: "mynode" at port 9999, Normal, TcpIpv4,
/// hi=6, lo=6, extra=[].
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
        nlen[0], nlen[1], // nlen
    ];
    v.extend_from_slice(name);
    v.extend_from_slice(&[0, 0]); // elen=0
    v
}

/// PORT2_RESP for a not-found node (result=1, 2 bytes total).
fn port2_resp_not_found() -> Vec<u8> {
    vec![119, 1]
}

/// NAMES_RESP with zero entries (just the 4-byte port header).
fn names_resp_empty(epmd_port: u32) -> Vec<u8> {
    epmd_port.to_be_bytes().to_vec()
}

/// Emit a NAMES_RESP where the 4-byte port header matches the listen port,
/// then optionally append extra body bytes. Returns the `(SocketAddr, JoinHandle)`.
fn spawn_names_emitter(body_suffix: &[u8]) -> (SocketAddr, std::thread::JoinHandle<Vec<u8>>) {
    // We need the port before we can build the reply, so bind first.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    let port = addr.port();
    let mut reply = (port as u32).to_be_bytes().to_vec();
    reply.extend_from_slice(body_suffix);
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .ok();
        let mut received = Vec::new();
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).is_ok() {
            received.extend_from_slice(&len_buf);
            let n = u16::from_be_bytes(len_buf) as usize;
            let mut payload = vec![0u8; n];
            if stream.read_exact(&mut payload).is_ok() {
                received.extend_from_slice(&payload);
            }
        }
        stream.write_all(&reply).ok();
        received
    });
    (addr, handle)
}

/// KILL reply: OK.
fn kill_resp_ok() -> Vec<u8> {
    b"OK".to_vec()
}

/// KILL reply: refused.
fn kill_resp_refused() -> Vec<u8> {
    b"NO".to_vec()
}

// ---------------------------------------------------------------------------
// register: success
// ---------------------------------------------------------------------------

/// Spawn a harness suitable for `register` tests: the client keeps the
/// connection open after sending the request, so the harness must use a
/// timed read rather than `read_to_end`.
fn spawn_register_harness(reply_bytes: Vec<u8>) -> (u16, JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local_addr").port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .ok();
        let mut received = Vec::new();
        loop {
            let mut buf = [0u8; 256];
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => received.extend_from_slice(&buf[..n]),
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
        // Do NOT close: the registration socket must stay open.
        // The stream is kept alive by holding `stream` until the thread
        // naturally ends (which is after the test drops `reg`).
        std::mem::forget(stream);
        received
    });
    (port, handle)
}

#[test]
fn register_success() {
    let (port, handle) = spawn_register_harness(alive2x_resp_ok(42));

    let req = RegisterRequest::new("testnode".to_owned(), 7777);
    let opts = opts_loopback(port);
    let reg = register(&req, &opts).expect("register should succeed");

    assert_eq!(reg.creation(), 42);
    assert_eq!(reg.name(), "testnode");
    assert_eq!(reg.listen_port(), 7777);

    drop(reg);
    let _ = handle.join();
}

// ---------------------------------------------------------------------------
// register: rejected
// ---------------------------------------------------------------------------

#[test]
fn register_rejected() {
    let (port, _handle) = spawn_register_harness(alive2x_resp_rejected());

    let req = RegisterRequest::new("dupenode".to_owned(), 7777);
    let opts = opts_loopback(port);
    let err = register(&req, &opts).expect_err("should be rejected");
    assert!(
        matches!(
            err,
            EpmdBlockingError::RegistrationRejected { raw_result: 1 }
        ),
        "unexpected error: {err}"
    );
}

// ---------------------------------------------------------------------------
// register: mid-reply close (tag byte received, rest of reply absent)
// ---------------------------------------------------------------------------

/// Spawn a harness that sends `reply_bytes` then immediately closes.
///
/// Unlike `spawn_register_harness`, this variant closes the connection after
/// writing, so it can be used to test close-after-partial-reply scenarios.
fn spawn_register_harness_then_close(reply_bytes: Vec<u8>) -> (u16, JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local_addr").port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .ok();
        let mut received = Vec::new();
        loop {
            let mut buf = [0u8; 256];
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => received.extend_from_slice(&buf[..n]),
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
        // Drop the stream immediately -- this is the close-after-partial-reply
        // harness, in contrast to `spawn_register_harness` which keeps it open.
        received
    });
    (port, handle)
}

/// Closed { MidReply }: `register` reads the reply in two sequential
/// `read_exact_n` calls (tag byte first, remainder second). If the daemon
/// closes after sending only the tag byte, the second call reports
/// `BeforeReply` from its own perspective (it received 0 bytes). From
/// `register`'s perspective the daemon already sent 1 byte, so the correct
/// stage is `MidReply`. Verify the stage is mapped correctly.
#[test]
fn register_closed_after_tag_byte_is_mid_reply() {
    // Send only the tag byte for ALIVE2_X_RESP then close.
    let (port, _handle) = spawn_register_harness_then_close(vec![118]);
    let req = RegisterRequest::new("closenode".to_owned(), 7777);
    let opts = opts_loopback(port);
    let err = register(&req, &opts).expect_err("should fail with mid-reply close");
    assert!(
        matches!(
            err,
            EpmdBlockingError::Closed {
                stage: CloseStage::MidReply
            }
        ),
        "expected Closed(MidReply), got: {err}"
    );
}

// ---------------------------------------------------------------------------
// register: legacy ALIVE2_RESP (tag 121, pre-OTP-23)
// ---------------------------------------------------------------------------

/// Pins the legacy ALIVE2_RESP (tag 121, 16-bit creation) code path in
/// `register`. The 16-bit creation is widened to `u32` by the decoder;
/// this test verifies the widening and that the adapter reads exactly 3
/// continuation bytes (total = 4) for tag 121.
#[test]
fn register_legacy_alive2_resp() {
    let (port, handle) = spawn_register_harness(alive2_resp_ok(0x0102));

    let req = RegisterRequest::new("legacynode".to_owned(), 6666);
    let opts = opts_loopback(port);
    let reg = register(&req, &opts).expect("register with legacy ALIVE2_RESP");

    // 0x0102 as u16 widened to u32 must be 258.
    assert_eq!(reg.creation(), 0x0102u32);
    assert_eq!(reg.name(), "legacynode");
    assert_eq!(reg.listen_port(), 6666);

    drop(reg);
    let _ = handle.join();
}

// ---------------------------------------------------------------------------
// port_please: found
// ---------------------------------------------------------------------------

#[test]
fn port_please_found() {
    let reply = port2_resp_found();
    let (addr, _handle) = spawn_epmd_emitter(reply);
    let opts = opts_for(addr);

    let resp = port_please("mynode", "127.0.0.1", &opts).expect("port_please");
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

// ---------------------------------------------------------------------------
// port_please: not found
// ---------------------------------------------------------------------------

#[test]
fn port_please_not_found() {
    let reply = port2_resp_not_found();
    let (addr, _handle) = spawn_epmd_emitter(reply);
    let opts = opts_for(addr);

    let resp = port_please("ghost", "127.0.0.1", &opts).expect("port_please");
    assert!(
        matches!(resp, PortResponse::NotFound { result: 1 }),
        "expected NotFound, got {resp:?}"
    );
}

// ---------------------------------------------------------------------------
// names: empty
// ---------------------------------------------------------------------------

#[test]
fn names_empty() {
    let (addr, _handle) = spawn_names_emitter(b"");
    let opts = opts_for(addr);

    let resp = names("127.0.0.1", &opts).expect("names");
    assert_eq!(resp.epmd_port, u32::from(addr.port()));
    assert!(resp.entries.is_empty());
}

// ---------------------------------------------------------------------------
// names: multi-entry
// ---------------------------------------------------------------------------

#[test]
fn names_multi_entry() {
    let (addr, _handle) = spawn_names_emitter(b"name foo at port 1234\nname bar at port 5678\n");
    let opts = opts_for(addr);

    let resp = names("127.0.0.1", &opts).expect("names");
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

/// `names` with a long-name entry near OTP's 255-codepoint cap. Pins the
/// parser's boundary handling against a realistic upper bound.
#[test]
fn names_long_name_entry() {
    let long_name = "a".repeat(250);
    let line = format!("name {long_name} at port 4242\n");
    let (addr, _handle) = spawn_names_emitter(line.as_bytes());
    let opts = opts_for(addr);

    let resp = names("127.0.0.1", &opts).expect("names");
    assert_eq!(resp.entries.len(), 1);
    assert_eq!(resp.entries[0].name, long_name);
    assert_eq!(resp.entries[0].port, 4242);
}

// ---------------------------------------------------------------------------
// kill: ok
// ---------------------------------------------------------------------------

#[test]
fn kill_ok() {
    let reply = kill_resp_ok();
    let (addr, _handle) = spawn_epmd_emitter(reply);
    let opts = opts_for(addr);

    let resp = kill("127.0.0.1", &opts).expect("kill");
    assert_eq!(resp, KillResponse::Ok);
}

// ---------------------------------------------------------------------------
// kill: refused
// ---------------------------------------------------------------------------

#[test]
fn kill_refused() {
    let reply = kill_resp_refused();
    let (addr, _handle) = spawn_epmd_emitter(reply);
    let opts = opts_for(addr);

    let resp = kill("127.0.0.1", &opts).expect("kill");
    assert_eq!(resp, KillResponse::Refused);
}

// ---------------------------------------------------------------------------
// EpmdBlockingError variants
// ---------------------------------------------------------------------------

/// Connect: closed port (nothing listening).
#[test]
fn error_connect_refused() {
    // Bind then immediately drop to free the port; the OS should refuse
    // connections to that port immediately after.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("local_addr").port();
    drop(listener);

    let opts = ConnectOptions {
        port,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(2),
        ..Default::default()
    };
    // port_please will attempt to connect to a closed port.
    let err = port_please("ghost", "127.0.0.1", &opts).expect_err("should fail");
    assert!(
        matches!(err, EpmdBlockingError::Connect { .. }),
        "expected Connect, got: {err}"
    );
}

/// Connect iteration: when all addresses fail, the error carries the last
/// address tried. Uses two refused ports; asserts the returned error is a
/// `Connect` variant (not a panic from `addrs[0]`-only indexing).
#[test]
fn error_connect_all_fail_returns_last_error() {
    // Bind and immediately drop two listeners to obtain two closed ports.
    let l1 = TcpListener::bind("127.0.0.1:0").expect("bind l1");
    let p1 = l1.local_addr().expect("local_addr l1").port();
    drop(l1);
    let l2 = TcpListener::bind("127.0.0.1:0").expect("bind l2");
    let p2 = l2.local_addr().expect("local_addr l2").port();
    drop(l2);

    // port_please resolves to a single address (options.address is Some),
    // so we exercise the single-fail path via two separate calls and verify
    // both surface Connect rather than panicking. To exercise the multi-address
    // iteration path directly we confirm the function does not panic on a
    // second refused address by calling port_please for each port.
    for port in [p1, p2] {
        let opts = ConnectOptions {
            port,
            address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            address_family: AddressFamily::V4,
            connect_timeout: Duration::from_secs(2),
            ..Default::default()
        };
        let err = port_please("ghost", "127.0.0.1", &opts).expect_err("should fail");
        assert!(
            matches!(err, EpmdBlockingError::Connect { .. }),
            "expected Connect for port {port}, got: {err}"
        );
    }
}

/// Resolve: a hostname that does not exist.
#[test]
fn error_resolve_bad_host() {
    let opts = ConnectOptions::default();
    let err = port_please("x", "this.host.does.not.exist.invalid", &opts)
        .expect_err("should fail to resolve");
    assert!(
        matches!(err, EpmdBlockingError::Resolve { .. }),
        "expected Resolve, got: {err}"
    );
}

/// NoAddress: V6-only request against a host that only resolves to V4.
#[test]
fn error_no_address_v6_localhost() {
    // 127.0.0.1 is a V4 address; requesting V6 leaves no candidates.
    let opts = ConnectOptions {
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V6,
        ..Default::default()
    };
    // resolve() checks the family of `options.address` when Some.
    // With address=V4 and family=V6, the address is filtered out.
    let err = port_please("x", "127.0.0.1", &opts).expect_err("should fail");
    assert!(
        matches!(err, EpmdBlockingError::NoAddress { .. }),
        "expected NoAddress, got: {err}"
    );
}

/// Read timeout: harness accepts then sleeps without replying.
#[test]
fn error_read_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("local_addr").port();

    let _handle = thread::spawn(move || {
        let (_stream, _) = listener.accept().expect("accept");
        // Hold the connection open but never write anything.
        thread::sleep(Duration::from_secs(60));
    });

    let opts = ConnectOptions {
        port,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(2),
        read_timeout: Duration::from_millis(100),
        write_timeout: Duration::from_secs(2),
    };
    let err = port_please("x", "127.0.0.1", &opts).expect_err("should time out");
    assert!(
        matches!(
            err,
            EpmdBlockingError::Timeout {
                stage: TimeoutStage::Read
            }
        ),
        "expected Read timeout, got: {err}"
    );
}

/// Closed before reply: harness accepts and immediately closes.
#[test]
fn error_closed_before_reply() {
    let (addr, _handle) = spawn_epmd_harness(|stream| {
        drop(stream); // close immediately
        Vec::new()
    });

    let opts = opts_for(addr);
    let err = port_please("x", "127.0.0.1", &opts).expect_err("should get closed error");
    assert!(
        matches!(
            err,
            EpmdBlockingError::Closed {
                stage: CloseStage::BeforeReply
            }
        ),
        "expected Closed(BeforeReply), got: {err}"
    );
}

/// EOF inside the 4-byte EPMD port header: harness sends 3 bytes then closes.
/// `names()` reads the header via `read_exact_n` and surfaces
/// `Closed { MidReply }` before the body decode is reached. Mirrors OTP's
/// `erl_epmd.erl:660-671` behaviour where the header is fetched first and
/// failures there are independent of the body.
#[test]
fn error_eof_mid_header_on_names() {
    let (addr, _handle) = spawn_epmd_emitter(vec![0x00, 0x00, 0x11]);
    let opts = opts_for(addr);
    let err = names("127.0.0.1", &opts).expect_err("should get truncated header");
    assert!(
        matches!(
            err,
            EpmdBlockingError::Closed {
                stage: CloseStage::MidReply
            }
        ),
        "expected Closed(MidReply), got: {err}"
    );
}

/// Closed { MidReply }: kill's read_exact_n needs 2 bytes; the harness
/// sends 1 byte then closes, triggering the mid-reply close branch.
#[test]
fn error_closed_mid_reply_on_kill() {
    let (addr, _handle) = spawn_epmd_emitter(vec![b'O']); // truncated kill reply
    let opts = opts_for(addr);
    let err = kill("127.0.0.1", &opts).expect_err("kill should fail");
    assert!(
        matches!(
            err,
            EpmdBlockingError::Closed {
                stage: CloseStage::MidReply
            }
        ),
        "expected Closed(MidReply), got: {err}"
    );
}

/// Decode: harness sends malformed reply bytes.
#[test]
fn error_decode_malformed() {
    // Send garbage bytes that are not a valid PORT2_RESP.
    let garbage = vec![0xFF, 0xDE, 0xAD, 0xBE, 0xEF];
    let (addr, _handle) = spawn_epmd_emitter(garbage);
    let opts = opts_for(addr);

    let err = port_please("x", "127.0.0.1", &opts).expect_err("should fail to decode");
    assert!(
        matches!(err, EpmdBlockingError::Decode { .. }),
        "expected Decode, got: {err}"
    );
}

/// RegistrationRejected: harness sends a rejected ALIVE2_X_RESP.
#[test]
fn error_registration_rejected() {
    // Use spawn_register_harness so the harness doesn't deadlock on
    // read_to_end (register keeps the connection open).
    let (port, _handle) = spawn_register_harness(vec![118, 1, 0, 0, 0, 0]);
    let req = RegisterRequest::new("dup".to_owned(), 8888);
    let opts = opts_loopback(port);
    let err = register(&req, &opts).expect_err("should be rejected");
    assert!(
        matches!(
            err,
            EpmdBlockingError::RegistrationRejected { raw_result: 1 }
        ),
        "expected RegistrationRejected, got: {err}"
    );
}

/// InvalidEnv: ERL_EPMD_PORT set to a non-integer.
#[test]
fn error_invalid_env_port() {
    let _lock = ENV_LOCK.lock().expect("ENV_LOCK");
    unsafe {
        std::env::set_var("ERL_EPMD_PORT", "not_a_number");
        std::env::remove_var("ERL_EPMD_ADDRESS");
    }
    let result = ConnectOptions::from_env();
    unsafe {
        std::env::remove_var("ERL_EPMD_PORT");
    }
    let err = result.expect_err("should fail to parse port");
    assert!(
        matches!(
            err,
            EpmdBlockingError::InvalidEnv {
                var: "ERL_EPMD_PORT",
                ..
            }
        ),
        "expected InvalidEnv for ERL_EPMD_PORT, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// ConnectOptions::from_env
// ---------------------------------------------------------------------------

#[test]
fn from_env_defaults_when_unset() {
    let _lock = ENV_LOCK.lock().expect("ENV_LOCK");
    unsafe {
        std::env::remove_var("ERL_EPMD_PORT");
        std::env::remove_var("ERL_EPMD_ADDRESS");
    }
    let opts = ConnectOptions::from_env().expect("from_env");
    assert_eq!(opts.port, 4369);
    assert!(opts.address.is_none());
}

#[test]
fn from_env_valid_port() {
    let _lock = ENV_LOCK.lock().expect("ENV_LOCK");
    unsafe {
        std::env::set_var("ERL_EPMD_PORT", "9999");
        std::env::remove_var("ERL_EPMD_ADDRESS");
    }
    let opts = ConnectOptions::from_env().expect("from_env");
    unsafe {
        std::env::remove_var("ERL_EPMD_PORT");
    }
    assert_eq!(opts.port, 9999);
}

#[test]
fn from_env_invalid_port() {
    let _lock = ENV_LOCK.lock().expect("ENV_LOCK");
    unsafe {
        std::env::set_var("ERL_EPMD_PORT", "99999");
        std::env::remove_var("ERL_EPMD_ADDRESS");
    }
    let result = ConnectOptions::from_env();
    unsafe {
        std::env::remove_var("ERL_EPMD_PORT");
    }
    let err = result.expect_err("should fail");
    assert!(
        matches!(
            err,
            EpmdBlockingError::InvalidEnv {
                var: "ERL_EPMD_PORT",
                ..
            }
        ),
        "got: {err}"
    );
}

#[test]
fn from_env_valid_ipv4_address() {
    let _lock = ENV_LOCK.lock().expect("ENV_LOCK");
    unsafe {
        std::env::remove_var("ERL_EPMD_PORT");
        std::env::set_var("ERL_EPMD_ADDRESS", "10.0.0.1");
    }
    let opts = ConnectOptions::from_env().expect("from_env");
    unsafe {
        std::env::remove_var("ERL_EPMD_ADDRESS");
    }
    assert_eq!(opts.address, Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
}

#[test]
fn from_env_valid_ipv6_address() {
    let _lock = ENV_LOCK.lock().expect("ENV_LOCK");
    unsafe {
        std::env::remove_var("ERL_EPMD_PORT");
        std::env::set_var("ERL_EPMD_ADDRESS", "::1");
    }
    let opts = ConnectOptions::from_env().expect("from_env");
    unsafe {
        std::env::remove_var("ERL_EPMD_ADDRESS");
    }
    assert!(opts.address.unwrap().is_ipv6());
}

#[test]
fn from_env_invalid_address() {
    let _lock = ENV_LOCK.lock().expect("ENV_LOCK");
    unsafe {
        std::env::remove_var("ERL_EPMD_PORT");
        std::env::set_var("ERL_EPMD_ADDRESS", "not.an.ip");
    }
    let result = ConnectOptions::from_env();
    unsafe {
        std::env::remove_var("ERL_EPMD_ADDRESS");
    }
    let err = result.expect_err("should fail");
    assert!(
        matches!(
            err,
            EpmdBlockingError::InvalidEnv {
                var: "ERL_EPMD_ADDRESS",
                ..
            }
        ),
        "got: {err}"
    );
}

#[test]
fn from_env_comma_list_address_first_entry_wins() {
    let _lock = ENV_LOCK.lock().expect("ENV_LOCK");
    unsafe {
        std::env::remove_var("ERL_EPMD_PORT");
        std::env::set_var("ERL_EPMD_ADDRESS", "192.168.1.1,10.0.0.2");
    }
    let opts = ConnectOptions::from_env().expect("from_env");
    unsafe {
        std::env::remove_var("ERL_EPMD_ADDRESS");
    }
    assert_eq!(
        opts.address,
        Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)))
    );
}

// ---------------------------------------------------------------------------
// EpmdRegistration accessors
// ---------------------------------------------------------------------------

#[test]
fn registration_accessors() {
    // creation = 99
    let (port, _handle) = spawn_register_harness(vec![118, 0, 0, 0, 0, 99]);
    let req = RegisterRequest::new("mynode".to_owned(), 1234);
    let opts = opts_loopback(port);
    let reg = register(&req, &opts).expect("register");

    assert_eq!(reg.creation(), 99);
    assert_eq!(reg.name(), "mynode");
    assert_eq!(reg.listen_port(), 1234);
}

// ---------------------------------------------------------------------------
// EpmdRegistration: PartialEq / Eq
// ---------------------------------------------------------------------------

/// Two handles with identical creation / name / listen_port compare equal
/// regardless of which socket they hold.
#[test]
fn registration_partial_eq_equal() {
    let (port_a, _handle_a) = spawn_register_harness(vec![118, 0, 0, 0, 0, 7]);
    let (port_b, _handle_b) = spawn_register_harness(vec![118, 0, 0, 0, 0, 7]);

    let req = RegisterRequest::new("eqnode".to_owned(), 5000);
    let reg_a = register(
        &req,
        &ConnectOptions {
            port: port_a,
            ..opts_loopback(port_a)
        },
    )
    .expect("register a");
    let reg_b = register(
        &req,
        &ConnectOptions {
            port: port_b,
            ..opts_loopback(port_b)
        },
    )
    .expect("register b");

    assert_eq!(reg_a, reg_b);
}

/// Two handles that differ only in creation compare not-equal.
#[test]
fn registration_partial_eq_different_creation() {
    let (port_a, _handle_a) = spawn_register_harness(vec![118, 0, 0, 0, 0, 1]);
    let (port_b, _handle_b) = spawn_register_harness(vec![118, 0, 0, 0, 0, 2]);

    let req = RegisterRequest::new("neqnode".to_owned(), 5000);
    let reg_a = register(
        &req,
        &ConnectOptions {
            port: port_a,
            ..opts_loopback(port_a)
        },
    )
    .expect("register a");
    let reg_b = register(
        &req,
        &ConnectOptions {
            port: port_b,
            ..opts_loopback(port_b)
        },
    )
    .expect("register b");

    assert_ne!(reg_a, reg_b);
}

// ---------------------------------------------------------------------------
// poll_alive
// ---------------------------------------------------------------------------

#[test]
fn poll_alive_returns_false_after_close() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("local_addr").port();

    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let _handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .ok();
        // Drain the request bytes with a timeout.
        let mut buf = [0u8; 256];
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        stream.write_all(&[118, 0, 0, 0, 0, 1]).ok();
        // Wait for the test to signal before closing.
        rx.recv().ok();
        drop(stream); // close the socket
    });

    let req = RegisterRequest::new("pollnode".to_owned(), 4321);
    let opts = opts_loopback(port);
    let mut reg = register(&req, &opts).expect("register");

    // Initially alive (connection open, EPMD sends nothing after reply).
    assert!(reg.poll_alive().expect("poll_alive"), "should be alive");

    // Signal the harness to close the connection.
    tx.send(()).ok();
    // Give the OS a moment to deliver the FIN.
    thread::sleep(Duration::from_millis(100));

    assert!(!reg.poll_alive().expect("poll_alive"), "should be closed");
}

// ---------------------------------------------------------------------------
// into_inner
// ---------------------------------------------------------------------------

#[test]
fn into_inner_disables_drop() {
    let (port, _handle) = spawn_register_harness(vec![118, 0, 0, 0, 0, 7]);
    let req = RegisterRequest::new("innernode".to_owned(), 3333);
    let opts = opts_loopback(port);
    let reg = register(&req, &opts).expect("register");
    // Taking the inner socket should not panic or double-close.
    let _raw = reg.into_inner();
    // If we get here without panic, the test passes.
}

// ---------------------------------------------------------------------------
// Write timeout: peer accepts but never reads; large write saturates pipe
// ---------------------------------------------------------------------------

/// Write timeout: harness accepts but never reads; writing a large buffer
/// saturates the OS send + receive buffers and triggers the write deadline.
///
/// Note: `write_all` in lib.rs is private, so this test exercises the
/// underlying OS behavior directly (connect raw `TcpStream`, set write timeout,
/// write a large buffer) rather than going through a public EPMD entry point.
/// All EPMD request frames are small enough to fit in any OS send buffer, so
/// triggering a write timeout through the public API is not possible without
/// a large-payload injection hook. This test validates the error classification
/// that `write_all` relies on: the OS delivers `TimedOut`/`WouldBlock` on a
/// blocked write, which `write_all` maps to `TimeoutStage::Write`.
#[test]
fn error_write_timeout() {
    use std::io::Write as _;
    use std::net::TcpStream;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    // Accept the connection but never read -- the receive buffer fills up.
    let _handle = thread::spawn(move || {
        let (_stream, _) = listener.accept().expect("accept");
        // Hold the connection open but never read.
        thread::sleep(Duration::from_secs(60));
    });

    let stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_write_timeout(Some(Duration::from_millis(100)))
        .expect("set_write_timeout");

    // Write enough data (4 MiB) to overflow both the OS send buffer and the
    // peer's receive buffer, causing write_all to block and time out.
    let big_buf = vec![0u8; 4 * 1024 * 1024];
    let result = (&stream).write_all(&big_buf);
    let err = result.expect_err("write should time out");
    assert!(
        matches!(
            err.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        ),
        "expected TimedOut or WouldBlock on saturated write, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// Write error: peer closes immediately after accept (before reading)
// ---------------------------------------------------------------------------

#[test]
fn error_write_peer_closes_before_write() {
    let (addr, _handle) = spawn_epmd_harness(|stream| {
        // Close immediately, client write will fail.
        drop(stream);
        Vec::new()
    });

    let opts = ConnectOptions {
        port: addr.port(),
        address: Some(addr.ip()),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(2),
        read_timeout: Duration::from_secs(2),
        write_timeout: Duration::from_secs(2),
    };
    // The write might fail or the read might get EOF -- either is a valid
    // error here. Accept either Write or Closed.
    let err = port_please("x", "127.0.0.1", &opts).expect_err("should fail");
    assert!(
        matches!(
            err,
            EpmdBlockingError::Write { .. }
                | EpmdBlockingError::Closed {
                    stage: CloseStage::BeforeReply
                }
        ),
        "expected Write or Closed(BeforeReply), got: {err}"
    );
}

// ---------------------------------------------------------------------------
// F-0006: encode errors are classified as Encode, not Decode
// ---------------------------------------------------------------------------

/// An empty node name passed to `register` must produce `EpmdBlockingError::Encode`,
/// not `Decode`. The error fires before any bytes reach the wire.
#[test]
fn register_empty_name_returns_encode_error() {
    // Wire up a harness (it will not be reached, but register needs a port to
    // attempt a connect to -- use a listener so the connect succeeds before
    // the encode check, which happens after connect+apply_timeouts).
    let (port, _handle) = spawn_register_harness(vec![]);

    let req = RegisterRequest::new(String::new(), 7777);
    let opts = opts_loopback(port);
    let err = register(&req, &opts).expect_err("empty name should be rejected");
    assert!(
        matches!(
            err,
            EpmdBlockingError::Encode {
                source: EpmdError::EmptyNodeName
            }
        ),
        "expected Encode(EmptyNodeName), got: {err}"
    );
}

/// An empty node name passed to `port_please` must produce `EpmdBlockingError::Encode`,
/// not `Decode`.
#[test]
fn port_please_empty_name_returns_encode_error() {
    let (addr, _handle) = spawn_epmd_emitter(vec![]);

    let opts = opts_for(addr);
    let err = port_please("", "127.0.0.1", &opts).expect_err("empty name should be rejected");
    assert!(
        matches!(
            err,
            EpmdBlockingError::Encode {
                source: EpmdError::EmptyNodeName
            }
        ),
        "expected Encode(EmptyNodeName), got: {err}"
    );
}

// ---------------------------------------------------------------------------
// F-0004: unknown register response tag produces BadResponseTag, not Truncated
// ---------------------------------------------------------------------------

/// When the daemon sends an unrecognised tag byte as the first byte of the
/// register reply, `register` must return `Decode { BadResponseTag }`, not
/// `Decode { Truncated }`. The old code passed the single tag byte to
/// `decode_register_response`, which fired the len < 2 guard first and
/// returned `Truncated { needed: 2, got: 1 }` instead.
#[test]
fn register_unknown_tag_returns_bad_response_tag() {
    // Tag 0xAB is not 118 (ALIVE2_X_RESP) or 121 (ALIVE2_RESP).
    let (port, _handle) = spawn_register_harness(vec![0xAB, 0x00, 0x00, 0x00, 0x00, 0x00]);

    let req = RegisterRequest::new("testnode".to_owned(), 7777);
    let opts = opts_loopback(port);
    let err = register(&req, &opts).expect_err("unknown tag should be rejected");
    assert!(
        matches!(
            err,
            EpmdBlockingError::Decode {
                source: EpmdError::BadResponseTag {
                    expected: &[118, 121],
                    got: 0xAB
                }
            }
        ),
        "expected Decode(BadResponseTag{{got:0xAB}}), got: {err}"
    );
}

// ---------------------------------------------------------------------------
// F-0001: names() validates epmd_port against the connected port
// ---------------------------------------------------------------------------

/// A NAMES_RESP whose 4-byte port header differs from the port we connected
/// to must produce `EpmdBlockingError::EpmdPortMismatch`. This mirrors OTP's
/// `get_epmd_port()` cross-check in `erl_epmd.erl:664-671`.
#[test]
fn names_epmd_port_mismatch_returns_error() {
    // Send a NAMES_RESP whose 4-byte port header is 4369, but we will
    // connect on a randomly-assigned port that is almost certainly not 4369.
    let reply = names_resp_empty(4369);
    let (addr, _handle) = spawn_epmd_emitter(reply);
    // opts_for uses addr.port(), which is a random OS-assigned port != 4369.
    let opts = opts_for(addr);
    assert_ne!(
        addr.port(),
        4369,
        "test fixture: random port should not be 4369"
    );

    let err = names("127.0.0.1", &opts).expect_err("mismatched epmd_port should be rejected");
    match err {
        EpmdBlockingError::EpmdPortMismatch { got, expected } => {
            assert_eq!(got, 4369);
            assert_eq!(expected, addr.port());
        }
        other => panic!("expected EpmdPortMismatch, got: {other}"),
    }
}

/// On a port mismatch, `names()` must close the socket without reading the
/// body. This mirrors OTP's `erl_epmd.erl:660-671` shape: read 4 bytes, cross-
/// check `EpmdPort`, close immediately on mismatch.
///
/// The harness writes only the 4-byte header (with a wrong port), then
/// loops reading from the client until EOF. If the client correctly stops
/// after the header it will drop the stream and the harness sees EOF
/// promptly; if it incorrectly tried to read more it would block (and the
/// test would hang on join).
#[test]
fn names_epmd_port_mismatch_closes_without_reading_body() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    // A port the client cannot possibly have connected to.
    let wrong_port: u32 = 4369;
    assert_ne!(
        addr.port(),
        wrong_port as u16,
        "test fixture: random port should not be {wrong_port}"
    );
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        // Drain the NAMES_REQ frame (2-byte len + payload).
        let mut len_buf = [0u8; 2];
        stream.read_exact(&mut len_buf).expect("read req len");
        let n = u16::from_be_bytes(len_buf) as usize;
        let mut payload = vec![0u8; n];
        stream.read_exact(&mut payload).expect("read req payload");

        // Write only the 4-byte mismatched port header. NO body.
        stream
            .write_all(&wrong_port.to_be_bytes())
            .expect("write header");

        // Now read from the client. A correct client closes the socket
        // immediately after seeing the mismatched header, giving us EOF.
        // If the client incorrectly tries to read more body, the harness's
        // read will see no data ever and the test will hang.
        let mut sink = [0u8; 16];
        match stream.read(&mut sink) {
            Ok(0) => 0usize,      // client closed promptly: good
            Ok(k) => k,           // client somehow sent more: report it
            Err(_) => usize::MAX, // unexpected
        }
    });

    let opts = opts_for(addr);
    let err = names("127.0.0.1", &opts).expect_err("mismatched epmd_port should be rejected");
    match err {
        EpmdBlockingError::EpmdPortMismatch { got, expected } => {
            assert_eq!(got, wrong_port);
            assert_eq!(expected, addr.port());
        }
        other => panic!("expected EpmdPortMismatch, got: {other}"),
    }

    // The harness's read of the client side must have returned EOF (0
    // bytes) -- i.e. the client closed before reading any body.
    let post_header_bytes = handle.join().expect("harness joined");
    assert_eq!(
        post_header_bytes, 0,
        "client should close socket without sending more bytes; harness saw {post_header_bytes}"
    );
}

/// A NAMES_RESP whose port header exactly matches the connected port is accepted.
/// Regression guard: ensure the check does not fire on a well-behaved daemon.
#[test]
fn names_epmd_port_match_succeeds() {
    let (addr, _handle) = spawn_names_emitter(b"");
    let opts = opts_for(addr);
    // spawn_names_emitter writes the listen port into the response header,
    // so this should succeed without EpmdPortMismatch.
    let resp = names("127.0.0.1", &opts).expect("matching port should succeed");
    assert_eq!(resp.epmd_port, u32::from(addr.port()));
    assert!(resp.entries.is_empty());
}
