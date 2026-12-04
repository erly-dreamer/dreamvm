use std::io::{self, ErrorKind};
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
use std::thread;
use std::time::{Duration, Instant};

use erly_inspect::tracer_client::{TracerClient, TracerError};

struct ResolvedAddrs(Vec<SocketAddr>);

impl ToSocketAddrs for ResolvedAddrs {
    type Iter = std::vec::IntoIter<SocketAddr>;

    fn to_socket_addrs(&self) -> io::Result<Self::Iter> {
        Ok(self.0.clone().into_iter())
    }
}

#[test]
fn connect_timeout_tries_every_resolved_address() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind failed");
    let reachable = listener.local_addr().expect("local_addr failed");
    let unreachable = SocketAddr::from(([127, 0, 0, 1], 0));

    let client = TracerClient::builder()
        .connect_timeout(Duration::from_millis(100))
        .connect(ResolvedAddrs(vec![unreachable, reachable]))
        .expect("second resolved address should be attempted");

    drop(client);
}

#[test]
fn connect_timeout_rejects_an_empty_address_list() {
    let result = TracerClient::builder()
        .connect_timeout(Duration::from_millis(100))
        .connect(ResolvedAddrs(Vec::new()));

    match result {
        Err(TracerError::Io(error)) => {
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "no addresses to connect");
        }
        Ok(_) => panic!("expected connect to reject an empty address list"),
        Err(error) => panic!("unexpected error variant: {error:?}"),
    }
}

/// Connect timeout fires against an unroutable address (RFC 5737
/// documentation/test network 192.0.2.0/24).  The configured timeout is
/// 100 ms; we assert the whole attempt finishes in under 2 seconds so the
/// test does not hang in CI environments where the address happens to be
/// black-holed rather than refused.
#[test]
fn connect_timeout_fires_on_unroutable_addr() {
    let timeout = Duration::from_millis(100);
    let start = Instant::now();

    let result = TracerClient::builder()
        .connect_timeout(timeout)
        .connect("192.0.2.1:1234");

    let elapsed = start.elapsed();

    match result {
        Err(TracerError::Io(_)) => {
            // Expected: the connection attempt was refused or timed out.
        }
        Ok(_) => panic!("expected connect to fail against unroutable address"),
        Err(e) => panic!("unexpected error variant: {e:?}"),
    }

    assert!(
        elapsed < Duration::from_secs(2),
        "connect took {elapsed:?}, expected under 2s with a 100ms timeout"
    );
}

/// Read timeout fires when the accepted-but-silent server writes nothing.
/// The builder sets a 100 ms read timeout; the test asserts that the first
/// iterator item is `Err(TracerError::Io(_))` with kind `WouldBlock` or
/// `TimedOut` (platform varies).
#[test]
fn read_timeout_fires_on_silent_server() {
    // Bind on a random ephemeral port.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind failed");
    let addr = listener.local_addr().expect("local_addr failed");

    // Client: connect to the bound listener first, so a failed connect
    // cannot leave an accept worker detached.
    let mut client = TracerClient::builder()
        .read_timeout(Duration::from_millis(100))
        .connect(addr)
        .expect("connect to in-process listener should succeed");

    // Server thread: accept the established connection and then do
    // absolutely nothing. The thread holds the stream alive (no close)
    // until the release signal or its own 5 s bound, so the client
    // blocks on read rather than seeing an immediate EOF.
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let (_stream, _peer) = listener.accept().expect("accept failed");
        // Intentionally write nothing; keep the connection open until the
        // client finishes or the bound expires.
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
    });

    // Classify the read without asserting, so the release and join below
    // run on every path (EOF and unexpected variants included).
    let outcome = match client.next() {
        Some(Err(TracerError::Io(e))) => {
            let kind = e.kind();
            if kind == ErrorKind::WouldBlock || kind == ErrorKind::TimedOut {
                Ok(())
            } else {
                Err(format!(
                    "unexpected io error kind from read timeout: {kind:?}"
                ))
            }
        }
        Some(Ok(_)) => Err("expected Err from silent server, got Ok(event)".to_owned()),
        None => Err("expected Err from silent server, got None (EOF)".to_owned()),
        Some(Err(e)) => Err(format!("unexpected error variant: {e:?}")),
    };

    // Release and join the worker before the fixture returns, so no
    // sleeping worker or open socket outlives the observation.
    let _ = release_tx.send(());
    server.join().expect("server thread panicked");

    assert!(
        outcome.is_ok(),
        "read timeout did not fire as expected: {}",
        outcome.unwrap_err()
    );
}

/// The connect timeout is one shared budget across every resolved address:
/// two unresponsive addresses must consume roughly one budget, not one
/// budget each. Regression for the per-address timeout, which let a peer
/// resolving to N black-holed addresses stall the connect phase N times
/// the configured bound.
#[test]
fn connect_timeout_is_one_budget_across_all_addresses() {
    let bound = Duration::from_millis(150);
    let start = Instant::now();

    let result = TracerClient::builder()
        .connect_timeout(bound)
        .connect(ResolvedAddrs(vec![
            SocketAddr::from(([192, 0, 2, 1], 1234)),
            SocketAddr::from(([192, 0, 2, 2], 1234)),
        ]));

    let elapsed = start.elapsed();
    match result {
        Err(TracerError::Io(_)) => {}
        Ok(_) => panic!("expected connect to fail against black-holed addresses"),
        Err(e) => panic!("unexpected error variant: {e:?}"),
    }

    // One budget with slack for scheduling; the per-address behavior
    // spends the full bound on the first address and again on the second,
    // landing well above this ceiling.
    assert!(
        elapsed < bound + Duration::from_millis(100),
        "two addresses consumed {elapsed:?}; expected roughly the single \
         {bound:?} budget",
    );
}

/// The shared connect budget is overflow-safe: an unrepresentable caller
/// timeout (Duration::MAX) must surface the typed empty-address error
/// instead of panicking on the clock arithmetic.
#[test]
fn connect_budget_handles_unrepresentable_timeout() {
    let result = TracerClient::builder()
        .connect_timeout(Duration::MAX)
        .connect(ResolvedAddrs(Vec::new()));

    match result {
        Err(TracerError::Io(error)) => {
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "no addresses to connect");
        }
        Ok(_) => panic!("expected connect to reject an empty address list"),
        Err(error) => panic!("unexpected error variant: {error:?}"),
    }
}
