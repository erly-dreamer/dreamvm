//! Tests for the streaming resync iterator (`iter_frames` / `event_stream`).
//!
//! The resync path is not differentially testable against OTP (OTP's reader
//! halts on framing error); all fixtures here are constructed inputs.
//!
//! Four shapes exercised:
//! 1. Truncated frame at end of input.
//! 2. Corrupt-middle (junk bytes between two valid frames).
//! 3. All-zeros region with no valid Op bytes.
//! 4. A clean file yields no Corruption markers.

use erly_trace::events::{Frame, StreamItem, TraceError, event_stream, iter_frames};

// ---------------------------------------------------------------------------
// Helpers: build minimal valid frames
// ---------------------------------------------------------------------------

/// Build an Op==1 (Drop) frame with the given drop count.
fn drop_frame(dropped: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(5);
    v.push(0x01);
    v.extend_from_slice(&dropped.to_be_bytes());
    v
}

/// Build an Op==0 (Term) frame with the given ETF body bytes.
/// The body must already include the 0x83 version prefix.
fn term_frame(body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + body.len());
    v.push(0x00);
    let size = body.len() as u32;
    v.extend_from_slice(&size.to_be_bytes());
    v.extend_from_slice(body);
    v
}

/// Minimal valid ETF for an atom() -- `{trace_ts, ...}` ETF bodies are large,
/// but we only need a body that starts with 0x83 and decodes without panicking.
///
/// ETF for the atom `ok`:
///   0x83       version tag
///   0x77       SMALL_ATOM_UTF8_EXT (119)
///   0x02       length = 2
///   0x6f 0x6b  "ok"
fn etf_atom_ok() -> Vec<u8> {
    vec![0x83, 0x77, 0x02, 0x6f, 0x6b]
}

// ---------------------------------------------------------------------------
// 1. Truncated frame at end
// ---------------------------------------------------------------------------

#[test]
fn iter_frames_truncated_at_end_yields_error() {
    // Two valid Drop frames, then 3 bytes (not enough for a 5-byte header).
    let mut data = drop_frame(1);
    data.extend(drop_frame(2));
    data.extend_from_slice(&[0x00, 0x00, 0x00]); // truncated header -- 3 bytes

    let items: Vec<_> = iter_frames(&data).collect();

    // We expect two Event(Drop) items, then either Error or Corruption.
    assert!(
        items.len() >= 2,
        "expected at least 2 items, got {}",
        items.len()
    );
    assert!(matches!(
        items[0],
        StreamItem::Event(Frame::Drop { dropped: 1 })
    ));
    assert!(matches!(
        items[1],
        StreamItem::Event(Frame::Drop { dropped: 2 })
    ));

    // The last item must be an Error (truncated header, no resync candidate).
    let last = items.last().unwrap();
    assert!(
        matches!(
            last,
            StreamItem::Error(TraceError::TruncatedFrameHeader { .. })
        ),
        "expected Error(TruncatedFrameHeader), got {last:?}"
    );
}

#[test]
fn event_stream_truncated_at_end_yields_error() {
    // Valid term frame followed by truncated header.
    let body = etf_atom_ok();
    let mut data = term_frame(&body);
    data.extend_from_slice(&[0x00, 0x00]); // only 2 bytes -- truncated

    let items: Vec<_> = event_stream(&data).collect();

    // The term frame decodes to StreamItem::Error(Etf | UnknownTraceShape)
    // because the ETF body is a bare atom, not a tuple. The iterator then hits
    // the truncated header.
    let error_count = items
        .iter()
        .filter(|i| matches!(i, StreamItem::Error(_)))
        .count();
    assert!(error_count >= 1, "expected at least one Error item");

    // No Corruption items expected: there is no valid frame after the truncated header.
    for item in &items {
        assert!(
            !matches!(item, StreamItem::Corruption { .. }),
            "unexpected Corruption in truncated-at-end stream: {item:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Corrupted middle frame: junk bytes between valid frames
// ---------------------------------------------------------------------------

#[test]
fn iter_frames_corrupt_middle_yields_corruption_then_resumes() {
    // Layout: Drop(1), junk(8 bytes), Drop(99).
    // The junk bytes do not form a valid frame header.
    // After the junk the resync scanner should find Drop(99).

    let mut data = drop_frame(1);
    // 8 bytes of junk that cannot be mistaken for a valid frame header.
    // 0x02 is not a valid op byte.  Size 0x02020202 = 33686018 > 16 MiB so
    // even if 0x01 appeared in the right spot it would fail the size check.
    data.extend_from_slice(&[0xFF, 0x02, 0x02, 0x02, 0x02, 0xFF, 0xFF, 0xFF]);
    data.extend(drop_frame(99));

    let items: Vec<_> = iter_frames(&data).collect();

    assert!(
        items.len() >= 3,
        "expected at least 3 items, got {}: {items:?}",
        items.len()
    );

    // First item: Drop(1).
    assert!(
        matches!(items[0], StreamItem::Event(Frame::Drop { dropped: 1 })),
        "items[0]: {:#?}",
        items[0]
    );

    // Find the Corruption item.
    let corruption_idx = items
        .iter()
        .position(|i| matches!(i, StreamItem::Corruption { .. }))
        .expect("expected a Corruption item");
    assert_eq!(corruption_idx, 1, "Corruption should be the second item");

    // The Corruption item should have non-zero bytes_skipped (we skipped junk).
    match &items[corruption_idx] {
        StreamItem::Corruption { bytes_skipped, .. } => {
            assert!(*bytes_skipped > 0, "expected non-zero bytes_skipped");
        }
        other => panic!("expected Corruption, got {other:?}"),
    }

    // After Corruption: Drop(99) should resume.
    let after_corruption = &items[corruption_idx + 1..];
    let drop99 = after_corruption
        .iter()
        .any(|i| matches!(i, StreamItem::Event(Frame::Drop { dropped: 99 })));
    assert!(
        drop99,
        "expected Drop(99) to resume after Corruption; remaining: {after_corruption:?}"
    );
}

// ---------------------------------------------------------------------------
// 3. Unknown op byte with no valid ETF-prefixed frame following it
// ---------------------------------------------------------------------------

#[test]
fn iter_frames_no_resync_candidate_yields_error() {
    // Construct a scenario where the resync scanner finds no valid candidate.
    //
    // Layout: [0x02, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00]
    //          ^^^^  ^^^^^^^^^^^^^^^^^^  ^^^^^^^^^^^^^^^^^^^^^^^^^^^
    //          bad   these look like     4 body bytes, none start 0x83
    //          op    Op=0/size=4 frame   so ETF probe fails
    //
    // When the scanner hits the unknown op byte (0x02), it sets scan_start=0.
    // At p=1: Op=0x00, size=4, body_end = 1+5+4 = 10 > len(9): body-fits fails.
    // No valid candidate before end-of-input: yields Error, not Corruption.
    let data: Vec<u8> = vec![0x02, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00];

    let items: Vec<_> = iter_frames(&data).collect();

    assert_eq!(items.len(), 1, "expected exactly one item: {items:?}");
    assert!(
        matches!(
            items[0],
            StreamItem::Error(TraceError::UnknownFrameOp { op: 0x02 })
        ),
        "expected Error(UnknownFrameOp), got {:#?}",
        items[0]
    );
}

// ---------------------------------------------------------------------------
// 4. Valid file: no Corruption markers
// ---------------------------------------------------------------------------

#[test]
fn iter_frames_valid_input_no_corruption() {
    // Three Drop frames: clean input.
    let mut data = drop_frame(1);
    data.extend(drop_frame(2));
    data.extend(drop_frame(3));

    let items: Vec<_> = iter_frames(&data).collect();

    assert_eq!(items.len(), 3, "expected exactly 3 items: {items:?}");
    for item in &items {
        assert!(
            matches!(item, StreamItem::Event(_)),
            "unexpected non-Event item in clean stream: {item:?}"
        );
    }

    // Spot-check the dropped counts.
    assert!(matches!(
        items[0],
        StreamItem::Event(Frame::Drop { dropped: 1 })
    ));
    assert!(matches!(
        items[1],
        StreamItem::Event(Frame::Drop { dropped: 2 })
    ));
    assert!(matches!(
        items[2],
        StreamItem::Event(Frame::Drop { dropped: 3 })
    ));
}

#[test]
fn event_stream_clean_fixture_no_corruption() {
    // The existing basic-procs.trc fixture: all events should decode cleanly.
    // (Some may yield Error if they are trace_ts events that use future tags,
    // but none should yield Corruption.)
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/events/basic-procs.trc"
    ))
    .expect("fixture readable");

    for item in event_stream(&bytes) {
        assert!(
            !matches!(item, StreamItem::Corruption { .. }),
            "unexpected Corruption in clean fixture: {item:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Op==0 frame with ETF body that looks like a valid frame header inside it
// ---------------------------------------------------------------------------

#[test]
fn iter_frames_corrupt_op_byte_resyncs_to_next_drop() {
    // A single byte with op=0x02 (unknown), then a valid Drop(7) frame.
    // The scanner should skip the bad byte and find Drop(7).
    let mut data = vec![0x02u8]; // 1 junk byte
    data.extend(drop_frame(7));

    let items: Vec<_> = iter_frames(&data).collect();

    assert!(items.len() >= 2, "expected at least 2 items: {items:?}");

    // First item: Corruption (scanner found Drop(7) after 1 bad byte).
    // Actually the bad byte is the op byte; the scan starts from that position.
    // The 0x02 is not 0x00 or 0x01, so the scanner skips it (p+=1) and finds
    // the start of Drop(7) at offset 1 (op=0x01, size=7 which is <=16MiB,
    // op==1 so no body/ETF probe needed). bytes_skipped = 1 - 0 = 1.
    match &items[0] {
        StreamItem::Corruption { bytes_skipped, .. } => {
            assert_eq!(*bytes_skipped, 1, "expected 1 byte skipped");
        }
        other => panic!("expected Corruption as first item, got {other:?}"),
    }

    // Second item: Drop(7) resumed.
    assert!(
        matches!(items[1], StreamItem::Event(Frame::Drop { dropped: 7 })),
        "expected Drop(7), got {:#?}",
        items[1]
    );
}

// ---------------------------------------------------------------------------
// 6. Truncated body, valid frame follows
// ---------------------------------------------------------------------------

#[test]
fn iter_frames_truncated_body_resyncs_to_next_drop() {
    // Op=0 frame that declares size=20 but only 2 body bytes are present,
    // followed by a valid Drop(5) frame.
    let mut data = vec![0x00u8];
    data.extend_from_slice(&20u32.to_be_bytes()); // declared_size = 20
    data.extend_from_slice(&[0x83, 0x77]); // only 2 body bytes (not 20)
    data.extend(drop_frame(5));

    let items: Vec<_> = iter_frames(&data).collect();

    // Expect: Corruption (skipped 7 bytes), then Drop(5).
    // scan_start is at position 0 (beginning of the bad frame); the scanner
    // should find Drop(5) at position 7 (5-byte truncated frame header + 2
    // body bytes).
    let corruption_pos = items
        .iter()
        .position(|i| matches!(i, StreamItem::Corruption { .. }))
        .expect("expected a Corruption item");

    match &items[corruption_pos] {
        StreamItem::Corruption { bytes_skipped, .. } => {
            assert!(
                *bytes_skipped > 0,
                "bytes_skipped should be > 0 when scanner had to advance"
            );
        }
        other => panic!("expected Corruption, got {other:?}"),
    }

    let drop5_found = items
        .iter()
        .any(|i| matches!(i, StreamItem::Event(Frame::Drop { dropped: 5 })));
    assert!(
        drop5_found,
        "expected Drop(5) after resync; items: {items:?}"
    );
}

#[test]
fn iter_frames_resync_accepts_drop_frames_with_counts_above_body_cap() {
    // An Op==1 header's word is a drop COUNT, not a body length; the
    // main scanner accepts any u32 count, so the recovery scanner must
    // not reject a legitimate drop frame for exceeding the 16 MiB
    // *body* cap. A truncated Op==0 frame forces the resync; the
    // candidate must be the large-count drop frame that follows.
    const BIG_DROP_COUNT: u32 = 16 * 1024 * 1024 + 1; // just over the body cap

    let mut data = vec![0x00u8];
    data.extend_from_slice(&20u32.to_be_bytes()); // declared_size = 20
    data.extend_from_slice(&[0x83, 0x77]); // only 2 body bytes (truncated)
    data.extend(drop_frame(BIG_DROP_COUNT));

    let items: Vec<_> = iter_frames(&data).collect();

    let corruption_pos = items
        .iter()
        .position(|i| matches!(i, StreamItem::Corruption { .. }))
        .expect("expected a Corruption item");
    let resumed = &items[corruption_pos + 1..];
    assert!(
        resumed
            .iter()
            .any(|i| matches!(i, StreamItem::Event(Frame::Drop { dropped }) if *dropped == BIG_DROP_COUNT)),
        "expected the over-cap drop count to survive resync; items: {items:?}"
    );
}

#[test]
fn iter_frames_resync_rejects_false_drop_candidate_before_a_real_frame() {
    // A stray `0x01` with a huge tail word (here from junk `ff 01 ff`
    // preceding a valid term frame) is a common false drop-header
    // candidate: taking it would consume the start of the following
    // real frame and lose it. An over-cap recovery candidate must be
    // followed by EOF or a plausible frame boundary, so the scanner
    // skips it and recovers the real frame.
    let mut data = vec![0xFF, 0x01, 0xFF];
    data.extend(term_frame(&etf_drop_seven()));

    let items: Vec<_> = iter_frames(&data).collect();

    let corruption_pos = items
        .iter()
        .position(|i| matches!(i, StreamItem::Corruption { .. }))
        .expect("expected a Corruption item");
    assert!(
        !items[..corruption_pos]
            .iter()
            .any(|i| matches!(i, StreamItem::Event(Frame::Drop { .. }))),
        "the stray 0x01 must not surface as a drop frame; items: {items:?}"
    );
    // The real term frame is recovered intact right after the
    // corruption marker.
    assert!(
        matches!(
            items.get(corruption_pos + 1),
            Some(StreamItem::Event(Frame::Term { .. }))
        ),
        "expected the valid term frame after the Corruption; items: {items:?}"
    );
}

#[test]
fn iter_frames_resync_prefers_a_term_header_overlapping_a_drop_candidate() {
    // The junk drop candidate at offset 1 spans bytes 1..6, and a
    // large real term frame's header can start inside that span: with
    // a 257-byte body the real length word `00 00 01 01` puts a `01`
    // at offset 6, so a boundary lookahead alone would bless the false
    // candidate. A plausible term header inside the candidate's own
    // span outranks the junk drop candidate, and the scanner recovers
    // the real frame at offset 3.
    let mut data = vec![0xFF, 0x01, 0xFF];
    let body_len = 257usize;
    let mut frame = vec![0x00u8];
    frame.extend_from_slice(&(body_len as u32).to_be_bytes());
    let mut body = vec![0x83u8];
    body.resize(body_len, 0xAA);
    frame.extend_from_slice(&body);
    data.extend_from_slice(&frame);
    assert_eq!(data[3], 0x00, "real term header starts at offset 3");
    assert_eq!(
        &data[6..8],
        &[0x01, 0x01],
        "length word contains the 01 trap"
    );

    let items: Vec<_> = iter_frames(&data).collect();

    let corruption_pos = items
        .iter()
        .position(|i| matches!(i, StreamItem::Corruption { .. }))
        .expect("expected a Corruption item");
    assert!(
        !items
            .iter()
            .any(|i| matches!(i, StreamItem::Event(Frame::Drop { .. }))),
        "the stray 0x01 must not surface as a drop frame; items: {items:?}"
    );
    match items.get(corruption_pos + 1) {
        Some(StreamItem::Event(Frame::Term { payload })) => {
            assert_eq!(
                payload.len(),
                body_len,
                "the 257-byte term frame must be recovered whole; items: {items:?}"
            );
        }
        other => {
            panic!("expected the real 257-byte term frame after the Corruption, got {other:?}")
        }
    }
}

/// ETF body for the term `{drop, 7}`, as a parser would produce.
fn etf_drop_seven() -> Vec<u8> {
    // 0x83 | SMALL_TUPLE_EXT(104), arity 2 | SMALL_ATOM_UTF8_EXT(119),
    // len 4, "drop" | SMALL_INTEGER(97), 7
    vec![
        0x83, 0x68, 0x02, 0x77, 0x04, b'd', b'r', b'o', b'p', 0x61, 0x07,
    ]
}
