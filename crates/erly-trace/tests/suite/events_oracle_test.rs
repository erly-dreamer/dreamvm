//! Differential oracle test for erly-trace's event reader.
//!
//! Loads the committed oracle file and asserts that our parser's
//! summary output matches the OTP-extracted values recorded for each
//! fixture: frame count, total dropped messages, timestamp presence,
//! and the set of decoded event tags.
//!
//! Per ADR 0008: the oracle is committed and tests run against it; OTP is
//! only needed to re-capture the oracle when a fixture workload changes.
//! Every committed fixture frame decodes and projects successfully
//! (`erly-etf` decodes NEW_PID_EXT creation 0, which is legitimate
//! non-distributed-node output), so the test requires a successful
//! typed projection for every frame; if a future fixture carries
//! frames the decoder must reject, pin the OTP-established skip count
//! per fixture instead of defaulting to success.

use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Deserialize)]
struct OracleEntry {
    fixture: String,
    frame_count: u64,
    drop_frame_count: u64,
    #[serde(default)]
    event_tags: Vec<String>,
    has_timestamps: bool,
}

#[derive(Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

fn fixtures_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/events")
}

#[test]
fn oracle_matches_parser() {
    let oracle_path = fixtures_dir().join("trace_events_oracle.toml");
    let oracle_text = std::fs::read_to_string(&oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle {}: {e}", oracle_path.display()));
    let oracle: OracleFile =
        toml::from_str(&oracle_text).unwrap_or_else(|e| panic!("failed to parse oracle: {e}"));
    assert!(!oracle.entry.is_empty(), "oracle TOML must contain entries");
    // A duplicated fixture name would silently shadow another row:
    // the duplicate is checked twice and the shadowed fixture never
    // runs.
    let mut seen = std::collections::BTreeSet::new();
    for entry in &oracle.entry {
        assert!(
            seen.insert(entry.fixture.as_str()),
            "duplicate oracle entry for fixture {}",
            entry.fixture
        );
    }

    for entry in &oracle.entry {
        check_entry(entry);
    }
}

fn check_entry(entry: &OracleEntry) {
    let fixture_path = fixtures_dir().join(&entry.fixture);
    let bytes = std::fs::read(&fixture_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", fixture_path.display()));

    let mut frame_count = 0u64;
    let mut term_frame_count = 0u64;
    let mut decoded_count = 0u64;
    // Every committed fixture frame decodes and projects successfully
    // (see the module comment); the count below must stay 0. A frame
    // that fails ETF decode here is a regression: the tag set, drop
    // sum, and timestamp bit cannot detect a frame that silently stops
    // projecting. A typed-projection failure panics in the match below.
    let mut skipped_count = 0u64;
    // Accumulates the *sum* of dropped-message counts across all drop sources:
    // Op==1 frames carry a count N in the header, and in-band {drop, N} terms
    // also surface as TraceEvent::Drop(N). The oracle field is named
    // `drop_frame_count` for historical reasons; it is total dropped messages,
    // not a count of drop frames.
    let mut total_dropped_messages = 0u64;
    let mut event_tags: Vec<&'static str> = Vec::new();
    let mut has_timestamp = false;

    for frame_result in erly_trace::events::frames(&bytes) {
        let frame =
            frame_result.unwrap_or_else(|e| panic!("frame error in {}: {e}", entry.fixture));
        frame_count += 1;
        match &frame {
            erly_trace::events::Frame::Drop { dropped } => {
                total_dropped_messages += *dropped as u64;
            }
            erly_trace::events::Frame::Term { payload } => {
                term_frame_count += 1;
                let term = match erly_etf::decode_with_prefix(payload) {
                    Ok(t) => t,
                    Err(_) => {
                        skipped_count += 1;
                        continue;
                    }
                };
                // `parse_event` takes an already-decoded `Term`, so its
                // only failure mode here is typed projection; the ETF
                // decode boundary is the `decode_with_prefix` call above.
                let ev = match erly_trace::events::parse_event(term) {
                    Ok(e) => e,
                    Err(e) => panic!("parse_event error in {}: {e}", entry.fixture),
                };
                decoded_count += 1;
                match &ev {
                    erly_trace::events::TraceEvent::Trace(m) => {
                        if m.timestamp.is_some() {
                            has_timestamp = true;
                        }
                        event_tags.push(tag_name(&m.event));
                    }
                    erly_trace::events::TraceEvent::Drop(n) => {
                        total_dropped_messages += *n as u64;
                    }
                    erly_trace::events::TraceEvent::SeqTrace(m) => {
                        if m.timestamp.is_some() {
                            has_timestamp = true;
                        }
                        event_tags.push("seq_trace");
                    }
                }
            }
        }
    }

    assert_eq!(
        frame_count, entry.frame_count,
        "fixture {}: frame count mismatch",
        entry.fixture
    );
    assert_eq!(
        skipped_count, 0,
        "fixture {}: {skipped_count} frame(s) failed to decode or project; \
         every committed frame must surface as a typed event (see module comment)",
        entry.fixture
    );
    assert_eq!(
        decoded_count, term_frame_count,
        "fixture {}: every term frame must produce a typed event",
        entry.fixture
    );
    assert_eq!(
        total_dropped_messages, entry.drop_frame_count,
        "fixture {}: total dropped messages mismatch",
        entry.fixture
    );
    assert_eq!(
        has_timestamp, entry.has_timestamps,
        "fixture {}: timestamp presence mismatch",
        entry.fixture
    );

    assert_event_tag_set(&entry.fixture, &event_tags, &entry.event_tags);
}

fn assert_event_tag_set(fixture: &str, actual: &[&str], expected: &[String]) {
    // Frames that fail ETF/symbol decode are skipped (see module-level
    // comment). Every successfully decoded tag must still match the OTP
    // oracle in both directions.
    let actual: BTreeSet<&str> = actual.iter().copied().collect();
    let expected: BTreeSet<&str> = expected.iter().map(String::as_str).collect();
    assert_eq!(
        actual, expected,
        "fixture {fixture}: decoded event tag set does not match OTP oracle"
    );
}

/// Project each typed variant onto the wire tag OTP's tracer emitted
/// for it. Context-distinct variants (e.g. process-link and port-link)
/// share one wire tag on purpose (`erts/preloaded/src/erl_tracer.erl`);
/// this mapper only reconstructs the wire tag set.
fn tag_name(kind: &erly_trace::events::TraceEventKind) -> &'static str {
    use erly_trace::events::TraceEventKind::*;
    match kind {
        Send { .. } => "send",
        SendToNonExistingProcess { .. } => "send_to_non_existing_process",
        Receive { .. } => "receive",
        Call { .. } => "call",
        ReturnTo { .. } => "return_to",
        ReturnFrom { .. } => "return_from",
        ExceptionFrom { .. } => "exception_from",
        Spawn { .. } => "spawn",
        Spawned { .. } => "spawned",
        Exit { .. } => "exit",
        Link { .. } => "link",
        Unlink { .. } => "unlink",
        GettingLinked { .. } => "getting_linked",
        GettingUnlinked { .. } => "getting_unlinked",
        Register { .. } => "register",
        Unregister { .. } => "unregister",
        PortOpen { .. } => "open",
        PortClosed { .. } => "closed",
        PortLink { .. } => "link",
        LinkPort { .. } => "link",
        PortUnlink { .. } => "unlink",
        UnlinkPort { .. } => "unlink",
        PortGettingLinked { .. } => "getting_linked",
        GettingLinkedPort { .. } => "getting_linked",
        PortGettingUnlinked { .. } => "getting_unlinked",
        GettingUnlinkedPort { .. } => "getting_unlinked",
        ProcIn { .. } => "in",
        ProcOut { .. } => "out",
        ProcInExiting { .. } => "in_exiting",
        ProcOutExiting { .. } => "out_exiting",
        ProcOutExited { .. } => "out_exited",
        PortIn { .. } => "in",
        PortOut { .. } => "out",
        PortInExiting { .. } => "in_exiting",
        PortOutExiting { .. } => "out_exiting",
        PortOutExited { .. } => "out_exited",
        GcMinorStart { .. } => "gc_minor_start",
        GcMinorEnd { .. } => "gc_minor_end",
        GcMajorStart { .. } => "gc_major_start",
        GcMajorEnd { .. } => "gc_major_end",
        GcMaxHeapSize { .. } => "gc_max_heap_size",
    }
}

#[test]
fn event_tag_set_accepts_repeated_events() {
    let actual = vec!["call", "return_from", "call"];
    let expected = vec!["call".to_owned(), "return_from".to_owned()];

    assert_event_tag_set("repeated-events.trc", &actual, &expected);
}

#[test]
#[should_panic(expected = "decoded event tag set does not match OTP oracle")]
fn event_tag_set_rejects_unexpected_events() {
    let actual = vec!["call", "unexpected"];
    let expected = vec!["call".to_owned()];

    assert_event_tag_set("unexpected-event.trc", &actual, &expected);
}
