use std::net::TcpListener;
use std::thread;

use erly_inspect::tracer_client::{TraceEvent, connect};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/erly-trace/tests/fixtures/events"
);

#[test]
fn live_tcp_listener_pipes_basic_procs() {
    let bytes = std::fs::read(format!("{FIXTURES}/basic-procs.trc"))
        .expect("could not read basic-procs.trc fixture");

    // Slice-mode reference events.
    let expected: Vec<TraceEvent> = erly_trace::events::events(&bytes)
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

    // Client: connect and collect events, joining the server on every path
    // before any expect on the collected results can unwind.
    let client = connect(addr).expect("connect failed");
    let collected: Vec<Result<TraceEvent, _>> = client.collect();
    server.join().expect("server thread panicked");

    let got: Vec<TraceEvent> = collected
        .into_iter()
        .map(|r| r.expect("TracerClient failed"))
        .collect();

    assert_eq!(
        expected.len(),
        got.len(),
        "event count mismatch: expected {}, got {}",
        expected.len(),
        got.len()
    );
    for (i, (exp, act)) in expected.iter().zip(got.iter()).enumerate() {
        assert_eq!(exp, act, "event {i} mismatch");
    }
}
