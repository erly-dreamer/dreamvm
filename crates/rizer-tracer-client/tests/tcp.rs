//! Integration test: in-process `TcpListener` drives `TracerClient` over a
//! real TCP socket, verifying the streaming reader produces the same events
//! as the slice-mode reference reader.

use std::net::TcpListener;
use std::thread;

use rizer_tracer_client::{TraceEvent, connect};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/rizer-trace-events/tests/fixtures"
);

#[test]
fn live_tcp_listener_pipes_basic_procs() {
    let bytes = std::fs::read(format!("{FIXTURES}/basic-procs.trc"))
        .expect("could not read basic-procs.trc fixture");

    // Slice-mode reference events.
    let expected: Vec<TraceEvent> = rizer_trace_events::events(&bytes)
        .map(|r| r.expect("slice-mode reader failed"))
        .collect();
    assert!(!expected.is_empty(), "fixture produced no events");

    // Bind on a random ephemeral port.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind failed");
    let addr = listener.local_addr().expect("local_addr failed");

    // Server thread: accept one connection, write all fixture bytes, close.
    let server_bytes = bytes.clone();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept failed");
        use std::io::Write;
        stream.write_all(&server_bytes).expect("write_all failed");
        // Closing the stream signals EOF to the reader.
    });

    // Client: connect and collect events.
    let client = connect(addr).expect("connect failed");
    let got: Vec<TraceEvent> = client.map(|r| r.expect("TracerClient failed")).collect();

    server.join().expect("server thread panicked");

    assert_eq!(
        expected.len(),
        got.len(),
        "event count mismatch: expected {}, got {}",
        expected.len(),
        got.len()
    );
    for (i, (exp, act)) in expected.iter().zip(got.iter()).enumerate() {
        assert_eq!(format!("{exp:?}"), format!("{act:?}"), "event {i} mismatch");
    }
}
