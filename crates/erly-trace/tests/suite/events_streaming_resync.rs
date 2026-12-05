//! Tests for the streaming resync iterator (`iter_frames` / `event_stream`).
//!
//! The resync path is not differentially testable against OTP (OTP's reader
//! halts on framing error). The framing controls use constructed inputs; the
//! clean-fixture control additionally runs the committed `basic-procs.trc`
//! capture through the recovering event iterator.
//!
//! Shapes exercised:
//! 1. Truncated frame at end of input.
//! 2. Corrupt-middle (junk bytes between two valid frames).
//! 3. Unknown op byte with no resync candidate.
//! 4. A clean file yields no Corruption markers.
//! 5. Unknown op byte followed by a valid drop frame (resync).
//! 6. Truncated body followed by a valid drop frame (resync).

use erly_trace::events::{
    Frame, StreamItem, TermDescription, TraceError, TraceEvent, event_stream, iter_frames,
};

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

    // Exactly two Event(Drop) items, then the terminal framing error.
    assert_eq!(items.len(), 3, "expected exactly 3 items, got {items:?}");
    assert!(matches!(
        items[0],
        StreamItem::Event(Frame::Drop { dropped: 1 })
    ));
    assert!(matches!(
        items[1],
        StreamItem::Event(Frame::Drop { dropped: 2 })
    ));

    // The last item is the truncated-header error with the 3 leftover
    // bytes as `remaining`; no resync candidate exists behind it.
    let last = items.last().unwrap();
    assert!(
        matches!(
            last,
            StreamItem::Error(TraceError::TruncatedFrameHeader { remaining: 3 })
        ),
        "expected Error(TruncatedFrameHeader {{ remaining: 3 }}), got {last:?}"
    );
}

#[test]
fn event_stream_truncated_at_end_yields_error() {
    // Valid term frame followed by truncated header.
    let body = etf_atom_ok();
    let mut data = term_frame(&body);
    data.extend_from_slice(&[0x00, 0x00]); // only 2 bytes -- truncated

    let items: Vec<_> = event_stream(&data).collect();

    // The term frame decodes as ETF (a bare atom is valid ETF), so the
    // first item is the typed projection rejecting the non-tuple shape:
    // Error(UnknownTraceShape). The iterator then hits the truncated
    // header, which is terminal (no resync candidate): a second
    // Error(TruncatedFrameHeader). No Corruption items exist because
    // there is no valid frame after the truncated header.
    assert_eq!(items.len(), 2, "expected exactly 2 items: {items:?}");
    assert!(
        matches!(
            &items[0],
            StreamItem::Error(TraceError::UnknownTraceShape {
                term: TermDescription::Atom(a),
            }) if a == "ok"
        ),
        "expected Error(UnknownTraceShape(atom `ok`)), got {:#?}",
        items[0]
    );
    assert!(
        matches!(
            &items[1],
            StreamItem::Error(TraceError::TruncatedFrameHeader { remaining: 2 })
        ),
        "expected Error(TruncatedFrameHeader {{ remaining: 2 }}), got {:#?}",
        items[1]
    );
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
    // 8 bytes of junk. The recovery scanner's candidate test starts
    // with the op byte (0x00 or 0x01); none of these bytes is either,
    // so no offset inside the junk can become a candidate and the
    // scanner walks to the Drop(99) header behind it.
    data.extend_from_slice(&[0xFF, 0x02, 0x02, 0x02, 0x02, 0xFF, 0xFF, 0xFF]);
    data.extend(drop_frame(99));

    let items: Vec<_> = iter_frames(&data).collect();

    assert_eq!(items.len(), 3, "expected exactly 3 items: {items:?}");

    // First item: Drop(1).
    assert!(
        matches!(items[0], StreamItem::Event(Frame::Drop { dropped: 1 })),
        "items[0]: {:#?}",
        items[0]
    );

    // Second item: the Corruption marker. The main scanner failed on
    // the 0xFF op byte; the resync walked the 8 junk bytes to reach
    // the Drop(99) header.
    match &items[1] {
        StreamItem::Corruption {
            bytes_skipped,
            cause,
        } => {
            assert_eq!(*bytes_skipped, 8, "expected the 8 junk bytes skipped");
            assert!(
                matches!(cause, TraceError::UnknownFrameOp { op: 0xFF }),
                "expected cause UnknownFrameOp {{ op: 0xFF }}, got {cause:?}"
            );
        }
        other => panic!("expected Corruption, got {other:?}"),
    }

    // Third item: Drop(99) resumed.
    assert!(
        matches!(items[2], StreamItem::Event(Frame::Drop { dropped: 99 })),
        "items[2]: {:#?}",
        items[2]
    );
}

// ---------------------------------------------------------------------------
// 3. Unknown op byte with no valid ETF-prefixed frame following it
// ---------------------------------------------------------------------------

#[test]
fn iter_frames_no_resync_candidate_yields_error() {
    // Construct a scenario where the resync scanner finds no valid candidate.
    //
    // The unknown op byte (0x02) sets scan_start=0. The scan probes
    // every offset inside the nine bytes and accepts nothing: each
    // candidate header declares a body longer than what is left after
    // its own five bytes (offset 1 declares a 0x0400-byte body against
    // the three trailing bytes; the later shifted offsets declare
    // larger bodies, and the last one declares none), so no offset
    // survives the extent and version checks. No valid candidate
    // before end-of-input: yields Error, not Corruption.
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
    // The committed basic-procs.trc capture through the recovering
    // typed-event iterator. The oracle pins 11 frames for this file
    // with no dropped messages and only trace tags, so the stream
    // must yield all 11 items and each must be a clean Trace event:
    // stopping early, surfacing an Error, or reporting Corruption all
    // fail here.
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/events/basic-procs.trc"
    ))
    .expect("fixture readable");

    let items: Vec<_> = event_stream(&bytes).collect();
    assert_eq!(
        items.len(),
        11,
        "oracle pins 11 frames for basic-procs.trc: {items:?}"
    );
    for item in &items {
        assert!(
            matches!(item, StreamItem::Event(TraceEvent::Trace(_))),
            "expected a clean Trace event, got {item:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Unknown op byte followed by a valid drop frame (resync)
// ---------------------------------------------------------------------------

#[test]
fn iter_frames_corrupt_op_byte_resyncs_to_next_drop() {
    // A single byte with op=0x02 (unknown), then a valid Drop(7) frame.
    // The scanner skips the bad byte and finds Drop(7) at offset 1
    // (op=0x01; the word is a drop count, so no body or ETF probe is
    // needed). bytes_skipped = 1 - 0 = 1.
    let mut data = vec![0x02u8]; // 1 junk byte
    data.extend(drop_frame(7));

    let items: Vec<_> = iter_frames(&data).collect();

    assert_eq!(items.len(), 2, "expected exactly 2 items: {items:?}");

    // First item: Corruption (scanner found Drop(7) after 1 bad byte).
    match &items[0] {
        StreamItem::Corruption {
            bytes_skipped,
            cause,
        } => {
            assert_eq!(*bytes_skipped, 1, "expected 1 byte skipped");
            assert!(
                matches!(cause, TraceError::UnknownFrameOp { op: 0x02 }),
                "expected cause UnknownFrameOp {{ op: 0x02 }}, got {cause:?}"
            );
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

    // Expect exactly: Corruption (skipped 7 bytes), then Drop(5).
    // scan_start is at position 0 (beginning of the bad frame); the scanner
    // walks offsets 0..6 (extent failures, over-cap size words, non-op
    // bytes) and accepts the Drop(5) header at position 7. The cause is
    // the original framing error: 20 declared body bytes, 7 remaining.
    assert_eq!(items.len(), 2, "expected exactly 2 items: {items:?}");
    match &items[0] {
        StreamItem::Corruption {
            bytes_skipped,
            cause,
        } => {
            assert_eq!(*bytes_skipped, 7, "expected the 7 truncated bytes skipped");
            assert!(
                matches!(
                    cause,
                    TraceError::TruncatedFrameBody {
                        declared_size: 20,
                        remaining: 7
                    }
                ),
                "expected cause TruncatedFrameBody {{ declared_size: 20, remaining: 7 }}, got {cause:?}"
            );
        }
        other => panic!("expected Corruption, got {other:?}"),
    }
    assert!(
        matches!(items[1], StreamItem::Event(Frame::Drop { dropped: 5 })),
        "expected Drop(5) after resync, got {:#?}",
        items[1]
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
