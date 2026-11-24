//! Scripted-listener integration tests for `EpmdLocalStrategy::poll`.
//!
//! A `TcpListener` bound to `127.0.0.1:0` accepts one connection per test,
//! reads the client request bytes, writes a canned reply, then closes. This
//! lets every error-classification path be exercised without a real `epmd`
//! binary -- complementing the per-strategy unit tests inside `src/` which
//! cover the in-memory diff logic.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use erly_cluster_strategy::{
    DiscoveryError, DiscoveryStrategy, EpmdConnectOptions, EpmdLocalStrategy, NameDomain,
};
use erly_epmd::blocking::{AddressFamily, EpmdBlockingError};

/// Spawn a scripted EPMD emitter on a random loopback port.
///
/// Reads exactly `NAMES_REQ` (2-byte length prefix + 1-byte tag = 3 bytes
/// total) then writes the canned reply and closes. Returns the bound
/// address and a join handle yielding the request bytes received. Reading
/// a fixed length avoids depending on a drain-to-timeout, which would
/// race with a slow client on a loaded box.
fn spawn_emitter(reply_bytes: Vec<u8>) -> (SocketAddr, JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut received = vec![0u8; 3];
        stream.read_exact(&mut received).expect("read NAMES_REQ");
        stream.write_all(&reply_bytes).ok();
        stream.flush().ok();
        // Half-close write so the client reads the buffered reply bytes,
        // then sees EOF -- yielding a deterministic Closed { MidReply }
        // when reply_bytes is shorter than the expected header. A bare
        // drop here would race: under cgroup-pids pressure the FIN can
        // appear in the kernel before the bytes do, producing the
        // wrong-variant Closed { BeforeReply } flake.
        stream
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown write");
        // Hold the read half open until the client closes its end. The
        // client's `read_exact_n_inner` returns once it sees EOF; the
        // subsequent client-side drop closes its socket, our read returns
        // 0, and the thread exits cleanly with the FIN already delivered.
        let mut sink = [0u8; 16];
        while let Ok(n) = stream.read(&mut sink) {
            if n == 0 {
                break;
            }
        }
        received
    });
    (addr, handle)
}

fn opts_for(addr: SocketAddr) -> EpmdConnectOptions {
    EpmdConnectOptions {
        port: addr.port(),
        address: Some(addr.ip()),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(2),
        read_timeout: Duration::from_secs(2),
        write_timeout: Duration::from_secs(2),
    }
}

/// Canonical `NAMES_RESP` reply: 4-byte EPMD port + an ASCII listing.
fn names_resp(epmd_port: u32, body: &str) -> Vec<u8> {
    let mut v = epmd_port.to_be_bytes().to_vec();
    v.extend_from_slice(body.as_bytes());
    v
}

// ---------------------------------------------------------------------------
// Happy path through poll()
// ---------------------------------------------------------------------------

#[test]
fn poll_through_scripted_emitter_diffs_correctly() {
    // Bind first so the NAMES_RESP body can carry the actual bound port.
    // `names()` cross-checks the body's epmd_port field against the port
    // it connected to (per `erl_epmd.erl:664-671`); a hard-coded value
    // only happened to pass when the loopback bound port matched the
    // test machine's lack-of-real-epmd state.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
    let addr = listener.local_addr().expect("local_addr");
    let body = names_resp(u32::from(addr.port()), "name foo at port 1000\n");
    let handle: JoinHandle<Vec<u8>> = thread::spawn(move || {
        let (mut stream, _peer) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut received = vec![0u8; 3];
        stream.read_exact(&mut received).expect("read NAMES_REQ");
        stream.write_all(&body).expect("write reply");
        received
    });

    let mut s = EpmdLocalStrategy::new("127.0.0.1", NameDomain::Longnames)
        .with_epmd_options(opts_for(addr));
    let update = s.poll().expect("poll ok");
    assert_eq!(update.added.len(), 1);
    assert_eq!(update.added[0].name(), "foo");
    assert_eq!(update.added[0].host(), "127.0.0.1");
    assert!(update.removed.is_empty());
    assert!(!update.steady);
    let _ = handle.join();
}

// ---------------------------------------------------------------------------
// Error-classification paths through poll()
// ---------------------------------------------------------------------------

#[test]
fn malformed_reply_surfaces_as_resolution_with_typed_source() {
    // Body is too short to even hold the 4-byte EPMD port header; the
    // header-first reader (erly-epmd-blocking::names) surfaces this as
    // `Closed { MidReply }`. The strategy classifies a mid-reply close as
    // Resolution (a protocol-shape break, not a transport failure).
    let (addr, handle) = spawn_emitter(vec![0x00, 0x01]);
    let mut s = EpmdLocalStrategy::new("127.0.0.1", NameDomain::Longnames)
        .with_epmd_options(opts_for(addr));
    let err = s.poll().expect_err("malformed reply must fail");
    let DiscoveryError::Resolution { target, source } = err else {
        panic!("expected Resolution, got {err:?}");
    };
    assert_eq!(target, "127.0.0.1");
    let typed = source
        .downcast_ref::<EpmdBlockingError>()
        .expect("typed source preserved");
    assert!(
        matches!(
            typed,
            EpmdBlockingError::Closed {
                stage: erly_epmd::blocking::CloseStage::MidReply
            }
        ),
        "expected Closed {{ MidReply }}, got {typed:?}"
    );
    let _ = handle.join();
}

#[test]
fn connection_refused_surfaces_as_io_with_typed_source() {
    // Point at a privileged port (1) that an unprivileged process cannot be
    // listening on -- the kernel returns ECONNREFUSED reliably. Avoids the
    // bind-then-drop TOCTOU pattern flagged in `upstream-footguns.md`.
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1);

    let mut s = EpmdLocalStrategy::new("127.0.0.1", NameDomain::Longnames)
        .with_epmd_options(opts_for(addr));
    let err = s.poll().expect_err("refused connect must fail");
    let DiscoveryError::Io { context, source } = err else {
        panic!("expected Io, got {err:?}");
    };
    assert!(context.contains("EPMD NAMES_REQ"));
    assert!(context.contains("127.0.0.1"));
    let typed = source
        .downcast_ref::<EpmdBlockingError>()
        .expect("typed source preserved");
    assert!(
        matches!(typed, EpmdBlockingError::Connect { .. }),
        "expected Connect, got {typed:?}"
    );
}

#[test]
fn no_address_for_family_surfaces_as_io() {
    // Configure V6-only but pass a V4 address; erly-epmd-blocking emits
    // NoAddress, which the strategy classifies as Io.
    let opts = EpmdConnectOptions {
        port: 4369,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V6,
        connect_timeout: Duration::from_secs(1),
        read_timeout: Duration::from_secs(1),
        write_timeout: Duration::from_secs(1),
    };
    let mut s = EpmdLocalStrategy::new("127.0.0.1", NameDomain::Longnames).with_epmd_options(opts);
    let err = s.poll().expect_err("family mismatch must fail");
    let DiscoveryError::Io { source, .. } = err else {
        panic!("expected Io, got {err:?}");
    };
    let typed = source
        .downcast_ref::<EpmdBlockingError>()
        .expect("typed source preserved");
    assert!(
        matches!(typed, EpmdBlockingError::NoAddress { .. }),
        "expected NoAddress, got {typed:?}"
    );
}
