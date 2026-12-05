//! Tests for the streaming [`erly_trace::fprof::iter_events`] iterator.
//!
//! Three shapes exercised:
//!
//! 1. Valid fixture: streaming yields the same events as `parse` collects.
//! 2. Truncated fixture: streaming yields a prefix of the full fixture's
//!    events, then the same terminal error `parse` returns.
//! 3. Manually corrupted fixture: streaming yields events + Corruption + more
//!    events; `parse` returns the first error.

use std::path::PathBuf;

use erly_trace::fprof::{FprofError, FprofEvent, StreamItem, iter_events, parse};

// StreamItem in this crate is StreamItem<FprofEvent, FprofError>.
// The Err type parameter is FprofError (not the TraceError default that
// `erly_trace::events` uses), so structural parse failures surface as typed
// FprofError variants rather than being silently swallowed into Unknown.

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fprof")
}

fn prime_fold_bytes() -> Vec<u8> {
    std::fs::read(fixtures_dir().join("prime-fold-typical/fprof.trace"))
        .expect("prime-fold-typical fixture readable")
}

// ---------------------------------------------------------------------------
// 1. Valid fixture: streaming equals parse output
// ---------------------------------------------------------------------------

#[test]
fn streaming_valid_fixture_matches_parse() {
    let bytes = prime_fold_bytes();

    let streamed: Vec<FprofEvent> = iter_events(&bytes)
        .map(|item| match item {
            StreamItem::Event(ev) => ev,
            StreamItem::Error(e) => panic!("unexpected Error from clean fixture: {e:?}"),
            StreamItem::Corruption {
                bytes_skipped,
                cause,
            } => panic!(
                "unexpected Corruption from clean fixture: skipped={bytes_skipped}, cause={cause:?}"
            ),
        })
        .collect();

    let parsed = parse(&bytes).expect("parse of valid fixture should succeed");

    assert_eq!(
        streamed.len(),
        parsed.len(),
        "event counts differ: streamed={} parsed={}",
        streamed.len(),
        parsed.len()
    );
    assert_eq!(
        streamed, parsed,
        "streamed events differ from parsed events"
    );
}

// ---------------------------------------------------------------------------
// 2. Truncated fixture: streaming yields N events + Error; parse fails too
// ---------------------------------------------------------------------------

#[test]
fn streaming_truncated_fixture_yields_events_then_error() {
    let bytes = prime_fold_bytes();

    // Truncate halfway through the fixture.
    let truncated = &bytes[..bytes.len() / 2];

    // parse() must fail on the truncated fixture (fail-fast).
    let parse_err = parse(truncated).expect_err("parse should fail on truncated fixture");
    let FprofError::Framing { frame_index, .. } = &parse_err else {
        panic!("expected a Framing error from parse, got {parse_err:?}");
    };

    // iter_events must yield the leading events of the full fixture, then
    // exactly one terminal Error equal to the one parse reports.
    let items: Vec<_> = iter_events(truncated).collect();
    let (last, leading) = items
        .split_last()
        .expect("expected at least one item from truncated stream");

    let streamed: Vec<FprofEvent> = leading
        .iter()
        .map(|item| match item {
            StreamItem::Event(ev) => ev.clone(),
            other => panic!("expected only events before the terminal Error, got {other:?}"),
        })
        .collect();
    assert!(
        !streamed.is_empty(),
        "expected at least one Event before the Error"
    );
    let full = parse(&bytes).expect("parse of the untruncated fixture should succeed");
    assert_eq!(
        streamed.len(),
        *frame_index,
        "every complete frame before the cut must be streamed"
    );
    assert_eq!(
        streamed,
        full[..streamed.len()],
        "streamed events must be a prefix of the untruncated fixture's events"
    );

    match last {
        StreamItem::Error(stream_err @ FprofError::Framing { .. }) => assert_eq!(
            stream_err.to_string(),
            parse_err.to_string(),
            "stream and parse must report the same terminal error"
        ),
        other => panic!("last item should be Error, got {other:#?}"),
    }
}

// ---------------------------------------------------------------------------
// 3. Corrupted middle: events + Corruption + events; parse fails at first gap
// ---------------------------------------------------------------------------

/// Build an Op==1 (Drop) frame with the given drop count.
fn drop_frame_bytes(dropped: u32) -> Vec<u8> {
    let mut v = vec![0x01u8];
    v.extend_from_slice(&dropped.to_be_bytes());
    v
}

#[test]
fn streaming_corrupted_middle_yields_corruption_then_resumes() {
    let bytes = prime_fold_bytes();

    // Take the first third of the file (should contain valid frames), then
    // inject junk that can't be mistaken for a valid frame header, then append
    // a few known-good Drop frames to verify resumption.
    let first_third = &bytes[..bytes.len() / 3];

    // 8 bytes of junk: 0xFF bytes followed by a large size (> 16 MiB) so the
    // resync scanner's size check fails on any sub-sequence.
    let junk: Vec<u8> = vec![0xFF, 0xFF, 0x02, 0x02, 0x02, 0x02, 0xFF, 0xFF];

    // Three Drop frames after the junk so we can verify resumption.
    let mut after_junk = Vec::new();
    after_junk.extend(drop_frame_bytes(10));
    after_junk.extend(drop_frame_bytes(20));
    after_junk.extend(drop_frame_bytes(30));

    let mut corrupted = first_third.to_vec();
    corrupted.extend_from_slice(&junk);
    corrupted.extend_from_slice(&after_junk);

    // parse() should fail at the junk boundary.
    let parse_err = parse(&corrupted).expect_err("parse should fail on corrupted fixture");
    assert!(
        matches!(parse_err, FprofError::Framing { .. }),
        "expected Framing error from parse on corrupted input, got {parse_err:?}"
    );

    // iter_events should yield events, then Corruption, then more events.
    let items: Vec<_> = iter_events(&corrupted).collect();

    // The prefix (first third of the fixture) must yield only events,
    // counted separately from the tail: an all-items count would be
    // satisfiable by suffix events alone.
    let corruption_pos = items
        .iter()
        .position(|i| matches!(i, StreamItem::Corruption { .. }))
        .expect("expected a Corruption item in the corrupted stream");
    let prefix = &items[..corruption_pos];
    assert!(
        !prefix.is_empty(),
        "expected events before the Corruption; got 0"
    );
    assert!(
        prefix.iter().all(|i| matches!(i, StreamItem::Event(_))),
        "everything before the Corruption must be an Event; got {prefix:?}"
    );

    // The recovery suffix is exactly the three Drop frames, in their
    // written order, with no further errors or corruption.
    let suffix = &items[corruption_pos + 1..];
    assert!(matches!(
        items[corruption_pos],
        StreamItem::Corruption { .. }
    ));
    let expected_drops = [10u32, 20, 30];
    let mut expected_iter = expected_drops.iter();
    for item in suffix {
        match (item, expected_iter.next()) {
            (StreamItem::Event(FprofEvent::Drop { dropped }), Some(expected)) => {
                assert_eq!(
                    dropped, expected,
                    "recovered Drop frames must resume in their written order"
                );
            }
            other => panic!(
                "expected only the ordered Drop(10/20/30) events after the Corruption, got {other:?}"
            ),
        }
    }
    assert!(
        expected_iter.next().is_none(),
        "all three Drop frames must be recovered; got {suffix:?}"
    );
}

// ---------------------------------------------------------------------------
// 4. Structural parse failures surface as StreamItem::Error
// ---------------------------------------------------------------------------

#[test]
fn streaming_structural_parse_failure_surfaces_as_error_not_unknown() {
    // Build a frame containing a well-formed ETF term that represents
    // a 5-element {trace_ts, Pid, call, MFA, TS} tuple (no {cp, _}).
    // This is the structural shape the parser rejects as
    // inconsistent trace data; the streaming path must surface
    // StreamItem::Error(FprofError::FrameShape), NOT StreamItem::Event(Unknown).
    //
    // We take the exception-throw fixture (which contains 2 such records)
    // and verify the streaming iterator yields FprofError::FrameShape errors
    // rather than FprofEvent::Unknown.
    let path = fixtures_dir().join("exception-throw/fprof.trace");
    let bytes = std::fs::read(&path).expect("exception-throw fixture readable");

    let items: Vec<_> = iter_events(&bytes).collect();

    // The fixture's only failures are its two plain call records, at
    // zero-based frames 38 and 42: each surfaces as a FrameShape error
    // naming the missing `{cp, _}`, no other error or corruption appears,
    // and no event decodes as Unknown.
    let mut frame_shape_errors = Vec::new();
    for item in &items {
        match item {
            StreamItem::Event(FprofEvent::Unknown { term }) => {
                panic!("no exception-throw record should decode as Unknown: {term:?}")
            }
            StreamItem::Event(_) => {}
            StreamItem::Error(FprofError::FrameShape {
                frame_index,
                detail,
            }) => {
                assert!(
                    detail.contains("missing {cp, _}"),
                    "FrameShape detail should mention missing {{cp, _}}: {detail}"
                );
                frame_shape_errors.push(*frame_index);
            }
            other => panic!("unexpected non-event item: {other:?}"),
        }
    }
    assert_eq!(
        frame_shape_errors,
        [38, 42],
        "expected one FrameShape error per plain call record in the fixture"
    );
}
