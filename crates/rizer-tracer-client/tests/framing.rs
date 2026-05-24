//! Unit tests for `TracerClient` using `Cursor<Vec<u8>>` sources.
//!
//! These tests drive existing rizer-trace-events fixtures through the Read
//! interface to verify that the streaming reader yields identical events to the
//! slice-mode `rizer_trace_events::events()` iterator.

use std::io::Cursor;

use rizer_tracer_client::{TraceEvent, TracerClient, TracerError};

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

/// Load a fixture, collect events via both paths, assert they match.
fn assert_fixture_matches(fixture_path: &str) {
    let bytes = std::fs::read(fixture_path)
        .unwrap_or_else(|e| panic!("could not read fixture {fixture_path}: {e}"));

    // Slice-mode reference.
    let expected: Vec<TraceEvent> = rizer_trace_events::events(&bytes)
        .map(|r| r.expect("slice-mode reader failed on fixture"))
        .collect();

    // Streaming-mode under test.
    let client = TracerClient::new(Cursor::new(bytes));
    let got: Vec<TraceEvent> = client
        .map(|r| r.expect("TracerClient failed on fixture"))
        .collect();

    assert_eq!(
        expected.len(),
        got.len(),
        "event count mismatch for {fixture_path}: expected {}, got {}",
        expected.len(),
        got.len()
    );
    for (i, (exp, act)) in expected.iter().zip(got.iter()).enumerate() {
        assert_eq!(exp, act, "event {i} mismatch in {fixture_path}");
    }
}

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/rizer-trace-events/tests/fixtures"
);

// ---------------------------------------------------------------------------
// Round-trip tests against real fixtures
// ---------------------------------------------------------------------------

#[test]
fn cursor_round_trip_basic_procs() {
    assert_fixture_matches(&format!("{FIXTURES}/basic-procs.trc"));
}

#[test]
fn cursor_round_trip_call_return() {
    assert_fixture_matches(&format!("{FIXTURES}/call-return.trc"));
}

#[test]
fn cursor_round_trip_send_recv() {
    assert_fixture_matches(&format!("{FIXTURES}/send-recv.trc"));
}

#[test]
fn cursor_round_trip_gc_events() {
    assert_fixture_matches(&format!("{FIXTURES}/gc-events.trc"));
}

// ---------------------------------------------------------------------------
// Error-path unit tests
// ---------------------------------------------------------------------------

#[test]
fn truncated_header_returns_io_error() {
    // Only 3 bytes -- not enough for a 5-byte header.
    let data: &[u8] = &[0x00, 0x00, 0x01];
    let mut client = TracerClient::new(Cursor::new(data));
    let result = client.next_event();
    match result {
        Err(TracerError::Io(_)) => {}
        other => panic!("expected Io error, got {other:?}"),
    }
}

#[test]
fn unknown_frame_op_returns_unknown_op_error() {
    // Op==42, size==0.
    let data: &[u8] = &[42, 0, 0, 0, 0];
    let mut client = TracerClient::new(Cursor::new(data));
    let result = client.next_event();
    match result {
        Err(TracerError::UnknownFrameOp { op: 42 }) => {}
        other => panic!("expected UnknownFrameOp {{op: 42}}, got {other:?}"),
    }
}

#[test]
fn oversized_frame_returns_oversized_error() {
    // Op==0, size==u32::MAX (4 GB -- far above the 64 MiB cap).
    let size = u32::MAX;
    let mut data = vec![0u8; 5];
    data[0] = 0;
    data[1..5].copy_from_slice(&size.to_be_bytes());
    let mut client = TracerClient::new(Cursor::new(data));
    let result = client.next_event();
    match result {
        Err(TracerError::OversizedFrame { size: s }) if s == u32::MAX => {}
        other => panic!("expected OversizedFrame, got {other:?}"),
    }
}

#[test]
fn oversized_frame_cap_boundary() {
    // The cap is `MAX_FRAME_BODY = 64 * 1024 * 1024`. The check is
    // `size_usize > MAX_FRAME_BODY`, so exactly 64 MiB is accepted
    // and 64 MiB + 1 is rejected.

    // Exactly at the cap: must be accepted as a frame (body read follows;
    // since we provide no body bytes, we get a truncated-body Io error,
    // not an OversizedFrame error).
    let cap: u32 = 64 * 1024 * 1024;
    let mut data = vec![0u8; 5]; // header only, no body bytes
    data[0] = 0;
    data[1..5].copy_from_slice(&cap.to_be_bytes());
    let mut client = TracerClient::new(Cursor::new(data));
    match client.next_event() {
        Err(TracerError::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
        other => panic!(
            "expected Io(UnexpectedEof) for accepted-but-truncated 64MiB frame, got {other:?}"
        ),
    }

    // One byte above the cap: must be rejected with OversizedFrame.
    let just_over: u32 = cap + 1;
    let mut data = vec![0u8; 5];
    data[0] = 0;
    data[1..5].copy_from_slice(&just_over.to_be_bytes());
    let mut client = TracerClient::new(Cursor::new(data));
    match client.next_event() {
        Err(TracerError::OversizedFrame { size: s }) if s == just_over => {}
        other => panic!("expected OversizedFrame for size one over cap, got {other:?}"),
    }
}

#[test]
fn truncated_frame_body_returns_io_error() {
    // Op==0, declared size==10, but only 3 body bytes provided.
    let declared: u32 = 10;
    let mut data = vec![0u8; 5];
    data[0] = 0;
    data[1..5].copy_from_slice(&declared.to_be_bytes());
    // Append only 3 of the 10 declared body bytes.
    data.extend_from_slice(&[0xDE, 0xAD, 0xBE]);
    let mut client = TracerClient::new(Cursor::new(data));
    match client.next_event() {
        Err(TracerError::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
        other => panic!("expected UnexpectedEof Io error, got {other:?}"),
    }
}

#[test]
fn clean_eof_at_frame_boundary() {
    // A valid Op==1 drop frame followed by nothing -- clean EOF.
    let mut data = vec![0u8; 5];
    data[0] = 1; // Op==1
    data[1..5].copy_from_slice(&7u32.to_be_bytes()); // drop count = 7

    let client = TracerClient::new(Cursor::new(data));
    let events: Vec<_> = client.collect();
    assert_eq!(events.len(), 1);
    match &events[0] {
        Ok(TraceEvent::Drop(7)) => {}
        other => panic!("expected Drop(7), got {other:?}"),
    }
}

#[test]
fn iterator_stops_after_error() {
    // Frame 1: valid Op==1 drop frame.
    // Frame 2: Op==42 (unknown).
    // Frame 3: another valid drop frame (should never be reached).
    let mut data = Vec::new();
    // Frame 1: Op==1, drop=1
    data.push(1);
    data.extend_from_slice(&1u32.to_be_bytes());
    // Frame 2: Op==42, size==0
    data.push(42);
    data.extend_from_slice(&0u32.to_be_bytes());
    // Frame 3: Op==1, drop=2 (should not be yielded)
    data.push(1);
    data.extend_from_slice(&2u32.to_be_bytes());

    let mut client = TracerClient::new(Cursor::new(data));

    // First event: Drop(1).
    match client.next() {
        Some(Ok(TraceEvent::Drop(1))) => {}
        other => panic!("expected first event Drop(1), got {other:?}"),
    }

    // Second event: error.
    match client.next() {
        Some(Err(TracerError::UnknownFrameOp { op: 42 })) => {}
        other => panic!("expected UnknownFrameOp, got {other:?}"),
    }

    // Third call: None (finished flag set).
    assert!(client.next().is_none(), "iterator should stop after error");
}

#[test]
fn consecutive_drop_frames_each_yield_drop_event() {
    // Real-world pattern: the BEAM tracer can emit multiple Op==1 drop frames
    // back-to-back when a tracee's message queue overflows repeatedly. Each
    // drop frame must surface as its own TraceEvent::Drop event.
    let mut data = Vec::new();
    // Frame 1: Op==1, drop=3
    data.push(1);
    data.extend_from_slice(&3u32.to_be_bytes());
    // Frame 2: Op==1, drop=11
    data.push(1);
    data.extend_from_slice(&11u32.to_be_bytes());
    // Frame 3: Op==1, drop=42
    data.push(1);
    data.extend_from_slice(&42u32.to_be_bytes());

    let client = TracerClient::new(Cursor::new(data));
    let events: Vec<_> = client
        .collect::<Result<Vec<_>, _>>()
        .expect("all frames decode");
    assert_eq!(events.len(), 3);
    assert!(matches!(events[0], TraceEvent::Drop(3)));
    assert!(matches!(events[1], TraceEvent::Drop(11)));
    assert!(matches!(events[2], TraceEvent::Drop(42)));
}
