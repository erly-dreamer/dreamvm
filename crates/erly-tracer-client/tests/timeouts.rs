//! Tests for connect_timeout and read_timeout on `TracerClientBuilder`.

use std::io::ErrorKind;
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use erly_tracer_client::{TracerClient, TracerError};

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

    // Server thread: accept the connection and then do absolutely nothing.
    // The thread holds the stream alive (no close) for the duration of the
    // test; dropping it at thread exit is fine since the client will have
    // already seen the timeout error by then.
    let server = thread::spawn(move || {
        let (_stream, _peer) = listener.accept().expect("accept failed");
        // Intentionally write nothing; keep the connection open so the client
        // blocks on read rather than seeing an immediate EOF.
        thread::sleep(Duration::from_secs(5));
    });

    let mut client = TracerClient::builder()
        .read_timeout(Duration::from_millis(100))
        .connect(addr)
        .expect("connect to in-process listener should succeed");

    let result = client.next();

    // The server thread will outlive this block; detach it.
    drop(server);

    match result {
        Some(Err(TracerError::Io(e))) => {
            let kind = e.kind();
            assert!(
                kind == ErrorKind::WouldBlock || kind == ErrorKind::TimedOut,
                "expected WouldBlock or TimedOut from read timeout, got {kind:?}"
            );
        }
        Some(Ok(_)) => panic!("expected Err from silent server, got Ok(event)"),
        None => panic!("expected Err from silent server, got None (EOF)"),
        Some(Err(e)) => panic!("unexpected error variant: {e:?}"),
    }
}
