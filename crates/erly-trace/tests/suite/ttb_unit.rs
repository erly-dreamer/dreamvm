//! Per-error-variant + per-shape unit tests for `erly-trace`'s `ttb` module.

use std::path::Path;
use std::sync::Arc;

use erly_etf::Term;
use erly_symbols::{Atom, Pid};
use erly_trace::events::{Timestamp, TraceEvent, TraceEventKind, TraceMessage, Tracee};
use erly_trace::ttb::{IntegrityIssue, NodeTraceEvent, PidInfo, TtbError, parse_metadata};

fn small_atom(name: &str) -> Term {
    Term::Atom(name.parse().unwrap())
}

fn integer(n: i32) -> Term {
    if (0..=255).contains(&n) {
        Term::SmallInteger(n as u8)
    } else {
        Term::Integer(n)
    }
}

/// Wrap a single term in the TTB self-framed encoding (short
/// form only, since our test terms are small).
fn frame_short(term: &Term) -> Vec<u8> {
    let etf = erly_etf::encode_with_prefix(term);
    let size = etf.len();
    assert!(size <= 255, "test helper supports short form only");
    let mut out = Vec::with_capacity(1 + size);
    out.push(size as u8);
    out.extend_from_slice(&etf);
    out
}

/// Wrap a term in the TTB long-form `{'$size', N}` escape encoding.
///
/// Mirrors `observer_backend:ttb_make_binary/1` for the case where the
/// encoded term exceeds 255 bytes:
///   `<<(byte_size(SB)):8, SB/binary, B/binary>>`
/// where `SB = term_to_binary({'$size', byte_size(B)})`.
///
/// The helper does NOT assert that the inner ETF is actually > 255 bytes;
/// it always emits the long form so tests can exercise the escape path
/// directly, regardless of actual payload size.
fn frame_long(term: &Term) -> Vec<u8> {
    let etf = erly_etf::encode_with_prefix(term);
    let n = etf.len();
    // Build the {'$size', N} marker blob.
    let size_marker = Term::Tuple(vec![
        Term::Atom("$size".parse().unwrap()),
        Term::Integer(n as i32),
    ]);
    let sb = erly_etf::encode_with_prefix(&size_marker);
    let sb_len = sb.len();
    assert!(
        sb_len <= 255,
        "byte_size(SB) must fit in u8 (SB encodes {{'$size',{n}}})"
    );
    let mut out = Vec::with_capacity(1 + sb_len + n);
    out.push(sb_len as u8);
    out.extend_from_slice(&sb);
    out.extend_from_slice(&etf);
    out
}

fn trace_frame(term: &Term) -> Vec<u8> {
    let etf = erly_etf::encode_with_prefix(term);
    let size = u32::try_from(etf.len()).expect("test ETF fits in u32");
    let mut out = Vec::with_capacity(5 + etf.len());
    out.push(0);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&etf);
    out
}

fn make_pid() -> Pid {
    Pid::new(
        "nonode@nohost".parse::<Atom>().expect("valid atom"),
        0,
        0,
        1,
    )
}

#[test]
fn parse_metadata_empty_returns_default() {
    let meta = parse_metadata(&[]).expect("empty bytes parse to empty metadata");
    assert!(meta.config.is_empty());
    assert!(meta.pid_info.is_empty());
}

#[test]
fn parse_metadata_decodes_node_config() {
    let term = Term::Tuple(vec![small_atom("node"), small_atom("nodea@host")]);
    let bytes = frame_short(&term);
    let meta = parse_metadata(&bytes).expect("parses");
    assert_eq!(meta.config.len(), 1);
    let key = match &meta.config[0].0 {
        Term::Atom(a) => a.as_str().to_owned(),
        other => panic!("expected atom key, got {other:?}"),
    };
    assert_eq!(key, "node");
}

#[test]
fn parse_metadata_decodes_pid_registered() {
    let pid = make_pid();
    let term = Term::Tuple(vec![
        small_atom("pid"),
        Term::Tuple(vec![Term::Pid(pid.clone()), small_atom("init")]),
    ]);
    let bytes = frame_short(&term);
    let meta = parse_metadata(&bytes).expect("parses");
    assert_eq!(meta.pid_info.len(), 1);
    let (got_pid, info) = &meta.pid_info[0];
    assert_eq!(got_pid, &pid);
    match info {
        PidInfo::Registered(a) => assert_eq!(a.as_str(), "init"),
        other => panic!("expected Registered, got {other:?}"),
    }
}

#[test]
fn parse_metadata_decodes_pid_mfa() {
    let pid = make_pid();
    let term = Term::Tuple(vec![
        small_atom("pid"),
        Term::Tuple(vec![
            Term::Pid(pid.clone()),
            Term::Tuple(vec![small_atom("foo"), small_atom("bar"), integer(2)]),
        ]),
    ]);
    let bytes = frame_short(&term);
    let meta = parse_metadata(&bytes).expect("parses");
    let (_, info) = &meta.pid_info[0];
    match info {
        PidInfo::Mfa {
            module,
            function,
            arity,
        } => {
            assert_eq!(module.as_str(), "foo");
            assert_eq!(function.as_str(), "bar");
            assert_eq!(*arity, 2);
        }
        other => panic!("expected Mfa, got {other:?}"),
    }
}

#[test]
fn parse_metadata_decodes_pid_global() {
    let pid = make_pid();
    let term = Term::Tuple(vec![
        small_atom("pid"),
        Term::Tuple(vec![
            Term::Pid(pid.clone()),
            Term::Tuple(vec![small_atom("global"), small_atom("registry")]),
        ]),
    ]);
    let bytes = frame_short(&term);
    let meta = parse_metadata(&bytes).expect("parses");
    let (_, info) = &meta.pid_info[0];
    assert!(matches!(info, PidInfo::Global(_)));
}

#[test]
fn parse_metadata_truncated_size_byte() {
    // Frame declares 100 bytes but only one byte exists (the
    // size byte itself).
    let bytes = vec![100];
    let err = parse_metadata(&bytes).unwrap_err();
    assert!(matches!(err, TtbError::MetadataTruncated { .. }));
}

#[test]
fn parse_metadata_unrecognised_frame_shape() {
    // Frame body decodes to a non-tuple term.
    let term = small_atom("just_an_atom");
    let bytes = frame_short(&term);
    let err = parse_metadata(&bytes).unwrap_err();
    assert!(matches!(err, TtbError::MetadataFrameShape { .. }));
}

#[test]
fn parse_metadata_config_accepts_non_atom_key() {
    // OTP's ttb accepts any `{Key, Val}` 2-tuple in .ti metadata
    // (ttb.erl:1691: Key :: term()). A non-atom key must be stored
    // in config rather than rejected as a malformed frame.
    let term = Term::Tuple(vec![integer(42), Term::Binary(b"payload".to_vec())]);
    let bytes = frame_short(&term);
    let meta = parse_metadata(&bytes).expect("non-atom-keyed config frame parses");
    assert_eq!(meta.config.len(), 1, "expected one config entry");
    // Key is preserved verbatim as Term::SmallInteger(42).
    assert_eq!(
        meta.config[0].0,
        Term::SmallInteger(42),
        "non-atom key should round-trip"
    );
    assert_eq!(
        meta.config[0].1,
        Term::Binary(b"payload".to_vec()),
        "value should round-trip"
    );
}

#[test]
fn parse_metadata_long_form_size_escape_round_trips() {
    // Build a config frame whose ETF payload exceeds 255 bytes, triggering
    // the long-form {'$size', N} escape path in read_frame. We use a
    // {node, <<256-byte binary>>} tuple; the ETF for the binary alone is
    // 1 (version) + 1 (tag) + 4 (len) + 256 = 262 bytes, well over the
    // 255-byte threshold that activates the escape in OTP.
    let large_payload = Term::Binary(vec![0xABu8; 256]);
    let term = Term::Tuple(vec![small_atom("node"), large_payload.clone()]);

    // The actual ETF must exceed 255 bytes for this to be a genuine test
    // of the escape path.
    let etf_len = erly_etf::encode_with_prefix(&term).len();
    assert!(
        etf_len > 255,
        "test term ETF must exceed 255 bytes to exercise the escape path (got {etf_len})"
    );

    let bytes = frame_long(&term);
    let meta = parse_metadata(&bytes).expect("long-form frame parses");
    assert_eq!(meta.config.len(), 1, "expected one config entry");
    assert_eq!(
        meta.config[0].0,
        Term::Atom("node".parse().unwrap()),
        "config key should be 'node'"
    );
    // The value should round-trip as the same binary term.
    assert_eq!(
        meta.config[0].1, large_payload,
        "long-form payload did not round-trip"
    );
}

#[test]
fn parse_metadata_long_form_multiple_frames_in_sequence() {
    // Verify that the cursor advances correctly across two long-form frames
    // in a single byte stream -- a regression guard for off-by-one errors
    // in the long-form cursor advancement.
    let large_payload = Term::Binary(vec![0xCDu8; 256]);
    let term1 = Term::Tuple(vec![small_atom("file"), large_payload.clone()]);
    let term2 = Term::Tuple(vec![small_atom("node"), small_atom("testnode@host")]);

    let mut bytes = frame_long(&term1);
    bytes.extend_from_slice(&frame_short(&term2)); // short second frame: valid interleaving

    let meta = parse_metadata(&bytes).expect("two-frame stream parses");
    assert_eq!(meta.config.len(), 2, "expected two config entries");
    assert_eq!(meta.config[0].0, Term::Atom("file".parse().unwrap()));
    assert_eq!(meta.config[1].0, Term::Atom("node".parse().unwrap()));
}

#[test]
fn open_rejects_directory_without_ti_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let err = erly_trace::ttb::open(tmp.path()).unwrap_err();
    assert!(matches!(err, TtbError::NoNodes { .. }));
}

#[test]
fn open_single_node_typical_returns_one_node() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ttb/single-node-typical");
    let session = erly_trace::ttb::open(&path).expect("opens");
    assert_eq!(session.nodes().len(), 1);
    let node: &Atom = &session.nodes()[0].node;
    // The fixture is generated without net_kernel, so the node is
    // the default non-distributed node name.
    assert_eq!(
        node.as_str(),
        "nonode@nohost",
        "unexpected node atom: {node}"
    );
}

#[test]
fn read_node_unknown_returns_typed_error() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ttb/single-node-typical");
    let session = erly_trace::ttb::open(&path).expect("opens");
    let nope: Atom = "no_such_node".parse().unwrap();
    let err = session.read_node(&nope).unwrap_err();
    assert!(matches!(err, TtbError::UnknownNode { .. }));
}

// ------------------------------------------------------------------
// Helpers shared by integrity tests
// ------------------------------------------------------------------

/// Write a `.ti` file containing one `{node, node_name}` config frame.
fn write_ti_with_node(dir: &Path, stem: &str, node_name: &str) {
    let config_term = Term::Tuple(vec![
        Term::Atom("node".parse().unwrap()),
        Term::Atom(node_name.parse().unwrap()),
    ]);
    let bytes = frame_short(&config_term);
    let ti_path = dir.join(format!("{stem}.ti"));
    std::fs::write(&ti_path, &bytes).expect("write .ti");
}

/// Write a `.ti` file and its matching empty trace file.
fn write_node_pair(dir: &Path, stem: &str, node_name: &str) {
    write_ti_with_node(dir, stem, node_name);
    let trace_path = dir.join(stem);
    std::fs::write(&trace_path, b"").expect("write trace");
}

fn write_node_pair_with_trace(dir: &Path, stem: &str, node_name: &str, trace: &[u8]) {
    write_ti_with_node(dir, stem, node_name);
    std::fs::write(dir.join(stem), trace).expect("write trace");
}

/// Write a `.ti` file with no `node` key (uses a different key so
/// the parse succeeds but `extract_node_atom` finds nothing).
fn write_ti_no_node_key(dir: &Path, stem: &str) {
    let config_term = Term::Tuple(vec![
        Term::Atom("file".parse().unwrap()),
        Term::Atom("some_log".parse().unwrap()),
    ]);
    let bytes = frame_short(&config_term);
    let ti_path = dir.join(format!("{stem}.ti"));
    std::fs::write(&ti_path, &bytes).expect("write .ti");
}

// ------------------------------------------------------------------
// inspect / probe / open_best_effort tests
// ------------------------------------------------------------------

#[test]
fn probe_returns_false_for_empty_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let result = erly_trace::ttb::probe(tmp.path()).expect("probe Ok");
    assert!(!result, "empty dir should not probe as TTB session");
}

#[test]
fn probe_returns_true_for_existing_fixture() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ttb/single-node-typical");
    let result = erly_trace::ttb::probe(&path).expect("probe Ok");
    assert!(
        result,
        "single-node-typical fixture should probe as TTB session"
    );
}

#[test]
fn inspect_reports_missing_trace_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Write .ti only; no trace file alongside it.
    write_ti_with_node(tmp.path(), "mynode@host-log", "mynode@host");

    let report = erly_trace::ttb::inspect(tmp.path()).expect("inspect Ok");
    assert_eq!(report.nodes.len(), 1);
    let node = &report.nodes[0];
    assert!(
        node.entry.is_none(),
        "entry must be None when trace file is absent"
    );
    let has_missing = node
        .issues
        .iter()
        .any(|i| matches!(i, IntegrityIssue::TraceFileMissing { .. }));
    assert!(
        has_missing,
        "expected TraceFileMissing issue, got: {:?}",
        node.issues
    );
}

#[test]
fn inspect_reports_node_key_missing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stem = "nodeless@host-log";
    write_ti_no_node_key(tmp.path(), stem);
    // Also write the trace file so only the missing-key issue fires.
    std::fs::write(tmp.path().join(stem), b"").expect("write trace");

    let report = erly_trace::ttb::inspect(tmp.path()).expect("inspect Ok");
    assert_eq!(report.nodes.len(), 1);
    let node = &report.nodes[0];
    assert!(
        node.entry.is_none(),
        "entry must be None when node key is absent"
    );
    let has_key_missing = node
        .issues
        .iter()
        .any(|i| matches!(i, IntegrityIssue::NodeKeyMissing { .. }));
    assert!(
        has_key_missing,
        "expected NodeKeyMissing, got: {:?}",
        node.issues
    );
}

#[test]
fn inspect_reports_orphan_trace_and_wrap_segments() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Orphan: a file with no matching .ti
    std::fs::write(tmp.path().join("lonely-trace"), b"").expect("write orphan");
    // Wrap segment
    std::fs::write(tmp.path().join("some.0.wrp"), b"").expect("write wrp");

    let report = erly_trace::ttb::inspect(tmp.path()).expect("inspect Ok");
    assert!(
        !report.orphan_trace_files.is_empty(),
        "orphan_trace_files should be populated"
    );
    assert!(
        !report.wrap_segment_files.is_empty(),
        "wrap_segment_files should be populated"
    );
    let has_orphan = report
        .issues
        .iter()
        .any(|i| matches!(i, IntegrityIssue::OrphanTraceFile { .. }));
    let has_wrap = report
        .issues
        .iter()
        .any(|i| matches!(i, IntegrityIssue::UnsupportedWrapSegment { .. }));
    assert!(has_orphan, "expected OrphanTraceFile in root issues");
    assert!(has_wrap, "expected UnsupportedWrapSegment in root issues");
}

#[test]
fn inspect_reports_metadata_parse_failure_with_typed_source() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Write garbage bytes that are not valid ETF frames.
    let ti_path = tmp.path().join("bad@host-log.ti");
    // A size byte of 10 but only 2 bytes of garbage body -> MetadataTruncated.
    std::fs::write(&ti_path, b"\x0aXY").expect("write bad .ti");

    let report = erly_trace::ttb::inspect(tmp.path()).expect("inspect Ok");
    assert_eq!(report.nodes.len(), 1);
    let node = &report.nodes[0];
    let parse_err = node.issues.iter().find_map(|i| {
        if let IntegrityIssue::MetadataParseFailed { source, .. } = i {
            Some(source.clone())
        } else {
            None
        }
    });
    let source = parse_err.expect("expected MetadataParseFailed issue");
    // The source must be a typed TtbError (MetadataTruncated), not a
    // String-backed error.
    assert!(
        matches!(*source, TtbError::MetadataTruncated { .. }),
        "expected MetadataTruncated inside Arc, got: {:?}",
        source
    );
}

#[test]
fn open_strict_keeps_the_sidecar_path_on_metadata_parse_failures() {
    // Strict open surfaces the first metadata-shape issue; the error
    // must keep the sidecar path so a caller with several nodes knows
    // which `.ti` failed, alongside the original parse error as its
    // source.
    let tmp = tempfile::tempdir().expect("tempdir");
    let ti_path = tmp.path().join("bad@host-log.ti");
    std::fs::write(&ti_path, b"\x0aXY").expect("write bad .ti");

    let err = erly_trace::ttb::open(tmp.path()).expect_err("strict open fails");
    let path = match &err {
        TtbError::MetadataParse { path, source } => {
            assert!(
                matches!(**source, TtbError::MetadataTruncated { .. }),
                "expected MetadataTruncated as the source, got: {source:?}"
            );
            assert_eq!(
                err.to_string(),
                format!("TTB metadata parse failed for {path:?}")
            );
            path.clone()
        }
        other => panic!("expected MetadataParse, got {other:?}"),
    };
    assert_eq!(path, ti_path);
}

#[test]
fn open_best_effort_includes_readable_nodes_when_others_broken() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Good node: .ti + trace file.
    write_node_pair(tmp.path(), "good@host-log", "good@host");
    // Broken node: .ti only, no trace file.
    write_ti_with_node(tmp.path(), "bad@host-log", "bad@host");

    let session = erly_trace::ttb::open_best_effort(tmp.path()).expect("best-effort open Ok");
    assert_eq!(
        session.nodes().len(),
        1,
        "only the readable node should be in the session"
    );
    assert!(
        !session.integrity().is_complete(),
        "integrity should not be complete when one node is broken"
    );
    let session_node = &session.nodes()[0];
    let integrity_node = session
        .integrity()
        .nodes
        .iter()
        .find(|node| node.node.as_ref() == Some(&session_node.node))
        .expect("readable node remains in integrity report");
    let integrity_metadata = integrity_node
        .metadata
        .as_ref()
        .expect("readable node retains metadata");
    let integrity_entry = integrity_node
        .entry
        .as_ref()
        .expect("readable node retains complete entry");
    assert!(Arc::ptr_eq(&session_node.metadata, integrity_metadata));
    assert!(Arc::ptr_eq(
        &session_node.metadata,
        &integrity_entry.metadata
    ));
}

#[test]
fn open_strict_succeeds_with_missing_trace_file_lazy_read_fails() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_ti_with_node(tmp.path(), "node@host-log", "node@host");

    // Strict open does not check trace-file existence (matches v0.1
    // behaviour: trace I/O is deferred). The integrity report still
    // names the missing trace.
    let session = erly_trace::ttb::open(tmp.path()).expect("strict open succeeds");
    assert_eq!(session.nodes().len(), 1);
    assert!(
        !session.integrity().is_complete(),
        "integrity records TraceFileMissing even though strict open succeeded"
    );
    let node_atom: erly_symbols::Atom = "node@host".parse().unwrap();
    let err = session.read_node(&node_atom).expect_err("read fails");
    assert!(
        matches!(&err, TtbError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound),
        "expected NotFound from fs::read; got {err:?}"
    );
}

#[test]
fn open_strict_ignores_orphan_and_wrap_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Valid node pair.
    write_node_pair(tmp.path(), "node@host-log", "node@host");
    // Orphan and wrap files that strict open should tolerate.
    std::fs::write(tmp.path().join("orphan"), b"").expect("write orphan");
    std::fs::write(tmp.path().join("wrap.0.wrp"), b"").expect("write wrp");

    let session =
        erly_trace::ttb::open(tmp.path()).expect("strict open should succeed despite extras");
    assert_eq!(session.nodes().len(), 1);
}

#[test]
fn session_integrity_is_accessible_after_strict_open() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ttb/single-node-typical");
    let session = erly_trace::ttb::open(&path).expect("opens");
    let integrity = session.integrity();
    assert!(
        integrity.is_complete(),
        "single-node-typical fixture should be a complete session"
    );
    assert!(
        integrity.is_ttb_session(),
        "single-node-typical fixture should identify as a TTB session"
    );
}

// ------------------------------------------------------------------
// TtbSession::read_merged tests
// ------------------------------------------------------------------

fn trace_ts_exit(timestamp: i32) -> Vec<u8> {
    let term = Term::Tuple(vec![
        small_atom("trace_ts"),
        Term::Pid(make_pid()),
        small_atom("exit"),
        small_atom("normal"),
        integer(timestamp),
    ]);
    trace_frame(&term)
}

fn trace_ts_strict_monotonic_exit(monotonic: i32, unique: i32) -> Vec<u8> {
    let term = Term::Tuple(vec![
        small_atom("trace_ts"),
        Term::Pid(make_pid()),
        small_atom("exit"),
        small_atom("normal"),
        Term::Tuple(vec![Term::Integer(monotonic), Term::Integer(unique)]),
    ]);
    trace_frame(&term)
}

/// Summarize a merged stream as `(node, kind, value)` triples so the
/// ordering assertions can pin each published head.
fn merged_order(events: &[NodeTraceEvent]) -> Vec<(&str, &'static str, i128)> {
    events
        .iter()
        .map(|event| match &event.event {
            TraceEvent::Trace(m) => match &m.timestamp {
                Some(Timestamp::Monotonic(t)) => (event.node.as_str(), "mono", i128::from(*t)),
                Some(Timestamp::StrictMonotonic { monotonic, .. }) => {
                    (event.node.as_str(), "strict", i128::from(*monotonic))
                }
                ref other => panic!("expected monotonic timestamp, got {other:?}"),
            },
            TraceEvent::Drop(n) => (event.node.as_str(), "drop", i128::from(*n)),
            ref other => panic!("unexpected event {other:?}"),
        })
        .collect()
}

#[test]
fn read_merged_orders_events_across_nodes_by_timestamp() {
    // The lexically earlier sidecar is collected first; giving IT the
    // later timestamp forces the merge to prove it orders by timestamp
    // rather than echoing collection order.
    let tmp = tempfile::tempdir().expect("tempdir");
    write_node_pair_with_trace(
        tmp.path(),
        "z_second@host-log",
        "second@host",
        &trace_ts_exit(10),
    );
    write_node_pair_with_trace(
        tmp.path(),
        "a_first@host-log",
        "first@host",
        &trace_ts_exit(30),
    );

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let merged = session.read_merged().expect("read merged");
    let nodes: Vec<&str> = merged.iter().map(|event| event.node.as_str()).collect();
    assert_eq!(nodes, ["second@host", "first@host"]);

    // Whole-value equality, not just the node tag: `NodeTraceEvent`
    // derives PartialEq/Eq so the ordering assertion can pin the event
    // that travelled with each node rather than only its label.
    let expected: Vec<NodeTraceEvent> = ["second@host", "first@host"]
        .iter()
        .zip([10i64, 30])
        .map(|(node, ts)| NodeTraceEvent {
            node: node.parse().expect("valid atom"),
            event: TraceEvent::trace(TraceMessage::new(
                Tracee::Pid(make_pid()),
                TraceEventKind::Exit {
                    reason: Term::Atom("normal".parse().expect("valid atom")),
                },
                Some(Timestamp::Monotonic(ts)),
                None,
            )),
        })
        .collect();
    assert_eq!(merged, expected);
}

#[test]
fn read_merged_preserves_each_source_sequence_over_global_timestamp_order() {
    // OTP's collector (ttb.erl init_collector/collector) reads one
    // head per client and publishes the smallest before reading that
    // client again, so a single client's log order survives the merge
    // even where its timestamps are not monotonic. A node whose file
    // carries ts 20 then ts 10 must surface in that order.
    let tmp = tempfile::tempdir().expect("tempdir");
    write_node_pair_with_trace(
        tmp.path(),
        "only@host-log",
        "only@host",
        &[trace_ts_exit(20), trace_ts_exit(10)].concat(),
    );

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let merged = session.read_merged().expect("read merged");
    let timestamps: Vec<i64> = merged
        .iter()
        .map(|event| match &event.event {
            TraceEvent::Trace(m) => match m.timestamp {
                Some(Timestamp::Monotonic(t)) => t,
                ref other => panic!("expected monotonic timestamp, got {other:?}"),
            },
            ref other => panic!("expected trace event, got {other:?}"),
        })
        .collect();
    assert_eq!(
        timestamps,
        [20, 10],
        "a source stream's own sequence must survive the merge"
    );
}

#[test]
fn read_merged_prefers_the_advanced_file_on_timestamp_ties() {
    // On an exact tie, OTP prepends the newly advanced head before its
    // stable keysort (ttb.erl collector: `sort([Next|Rest])`), so the
    // file that was just published wins. With file A = [2] and file B
    // = [1, 2], B1 publishes first; the tie between A2 and B2 must
    // resolve to B2 (B was just advanced), giving B1, B2, A2.
    let tmp = tempfile::tempdir().expect("tempdir");
    write_node_pair_with_trace(
        tmp.path(),
        "a_mod@host-log",
        "a_mod@host",
        &trace_ts_exit(20),
    );
    write_node_pair_with_trace(
        tmp.path(),
        "b_mod@host-log",
        "b_mod@host",
        &[trace_ts_exit(10), trace_ts_exit(20)].concat(),
    );

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let merged = session.read_merged().expect("read merged");
    assert_eq!(
        merged_order(&merged),
        [
            ("b_mod@host", "mono", 10),
            ("b_mod@host", "mono", 20),
            ("a_mod@host", "mono", 20),
        ],
        "tie must prefer the file that was just advanced"
    );
}

#[test]
fn read_merged_three_file_ties_keep_the_pending_publish_order() {
    // With files A = [2], B = [1], and C = [0, 2]: C0 publishes, C is
    // advanced to the front; B1 publishes and B ends; the tie between
    // C2 and A2 must still resolve to C2 (C was advanced more
    // recently than A, and B ending must not reset the pending
    // order). Expected: C0, B1, C2, A2 (OTP ttb.erl collector).
    let tmp = tempfile::tempdir().expect("tempdir");
    write_node_pair_with_trace(
        tmp.path(),
        "a_mod@host-log",
        "a_mod@host",
        &trace_ts_exit(20),
    );
    write_node_pair_with_trace(
        tmp.path(),
        "b_mod@host-log",
        "b_mod@host",
        &trace_ts_exit(10),
    );
    write_node_pair_with_trace(
        tmp.path(),
        "c_mod@host-log",
        "c_mod@host",
        &[trace_ts_exit(0), trace_ts_exit(20)].concat(),
    );

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let merged = session.read_merged().expect("read merged");
    assert_eq!(
        merged_order(&merged),
        [
            ("c_mod@host", "mono", 0),
            ("b_mod@host", "mono", 10),
            ("c_mod@host", "mono", 20),
            ("a_mod@host", "mono", 20),
        ],
        "ties must follow the pending publish order, not file index"
    );
}

#[test]
fn read_merged_orders_a_number_key_before_a_timestamp_tuple() {
    // Erlang term ordering sorts numbers before tuples, and
    // ttb:timestamp/1 passes the timestamp term through: a drop
    // (number 0) publishes before a strict-monotonic {-1, 1} tuple
    // even though -1 is numerically smaller.
    let tmp = tempfile::tempdir().expect("tempdir");
    write_node_pair_with_trace(
        tmp.path(),
        "a_mod@host-log",
        "a_mod@host",
        &[0x01, 0, 0, 0, 7],
    );
    write_node_pair_with_trace(
        tmp.path(),
        "b_mod@host-log",
        "b_mod@host",
        &trace_ts_strict_monotonic_exit(-1, 1),
    );

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let merged = session.read_merged().expect("read merged");
    assert_eq!(
        merged_order(&merged),
        [("a_mod@host", "drop", 7), ("b_mod@host", "strict", -1)],
        "the drop's number key must sort before the timestamp tuple"
    );
}

#[test]
fn read_merged_orders_untimestamped_events_by_zero_key_across_files() {
    // `ttb:timestamp/1` returns the number 0 for untimestamped events,
    // so a drop frame (no timestamp) sorts with key 0: a negative
    // monotonic timestamp (also a number) in another file publishes
    // first.
    let tmp = tempfile::tempdir().expect("tempdir");
    write_node_pair_with_trace(
        tmp.path(),
        "a_mod@host-log",
        "a_mod@host",
        &[0x01, 0, 0, 0, 7],
    );
    write_node_pair_with_trace(
        tmp.path(),
        "b_mod@host-log",
        "b_mod@host",
        &trace_ts_exit(-1),
    );

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let merged = session.read_merged().expect("read merged");
    assert_eq!(
        merged_order(&merged),
        [("b_mod@host", "mono", -1), ("a_mod@host", "drop", 7)],
        "monotonic -1 must publish before the key-0 drop"
    );
}

#[test]
fn open_binds_relative_session_paths_to_the_opening_directory() {
    // A session opened through a relative path reads its metadata
    // during the walk but its trace files later, at read_node time.
    // The stored paths must be bound to the opening directory
    // (absolute) so a later working-directory change cannot
    // re-resolve them somewhere else.
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let relative = manifest
        .strip_prefix(std::env::current_dir().expect("cwd"))
        .expect("manifest is under cwd during tests")
        .join("tests/fixtures/ttb/single-node-typical");

    let session = erly_trace::ttb::open(&relative).expect("opens");
    assert!(
        session.root().is_absolute(),
        "session root must be bound absolutely, got {:?}",
        session.root()
    );
    for node in session.nodes() {
        assert!(
            node.trace_path.is_absolute(),
            "node trace path must be bound absolutely, got {:?}",
            node.trace_path
        );
    }
    let events = session.read_node(&session.nodes()[0].node).expect("reads");
    assert!(!events.is_empty(), "deferred trace read must resolve");
}

// ------------------------------------------------------------------
// TtbSession::resolve_pid tests
// ------------------------------------------------------------------

/// Write a `.ti` file containing one `{node, node_name}` config frame
/// plus one `{pid, {Pid, Info}}` frame.
fn write_ti_with_pid(dir: &Path, stem: &str, node_name: &str, pid: &Pid, info_term: &Term) {
    let config_term = Term::Tuple(vec![
        Term::Atom("node".parse().unwrap()),
        Term::Atom(node_name.parse().unwrap()),
    ]);
    let pid_term = Term::Tuple(vec![
        Term::Atom("pid".parse().unwrap()),
        Term::Tuple(vec![Term::Pid(pid.clone()), info_term.clone()]),
    ]);
    let mut bytes = frame_short(&config_term);
    bytes.extend_from_slice(&frame_short(&pid_term));
    let ti_path = dir.join(format!("{stem}.ti"));
    std::fs::write(&ti_path, &bytes).expect("write .ti");
    // Empty trace file so strict open succeeds.
    std::fs::write(dir.join(stem), b"").expect("write trace");
}

fn make_pid_with_num(num: u32) -> Pid {
    Pid::new(
        "nonode@nohost".parse::<Atom>().expect("valid atom"),
        num,
        0,
        1,
    )
}

#[test]
fn resolve_pid_registered_returns_registered_name() {
    // Drive off the real single-node-typical fixture which contains
    // several registered-name pids (init, kernel_sup, user, etc.).
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ttb/single-node-typical");
    let session = erly_trace::ttb::open(&path).expect("opens");

    // The fixture captures the ttb_control pid under the registered name
    // 'ttb_control'. Look it up by the pid recorded in the metadata.
    let node = &session.nodes()[0];
    let (registered_pid, expected_info) = node
        .metadata
        .pid_info
        .iter()
        .find(|(_, info)| matches!(info, PidInfo::Registered(_)))
        .expect("fixture must contain at least one Registered pid");

    let resolved = session
        .resolve_pid(registered_pid)
        .expect("resolve_pid must return Some for a pid in the table");
    assert_eq!(
        resolved, expected_info,
        "resolved info must match stored info"
    );
    assert!(
        matches!(resolved, PidInfo::Registered(_)),
        "expected Registered variant, got {resolved:?}"
    );
}

#[test]
fn resolve_pid_global_returns_global_info() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pid = make_pid_with_num(100);
    // {Pid, {global, registry_name}}
    let info_term = Term::Tuple(vec![small_atom("global"), small_atom("my_global_registry")]);
    write_ti_with_pid(tmp.path(), "node@host-log", "node@host", &pid, &info_term);

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let resolved = session
        .resolve_pid(&pid)
        .expect("resolve_pid must return Some for a pid in the table");
    assert!(
        matches!(resolved, PidInfo::Global(_)),
        "expected Global variant, got {resolved:?}"
    );
}

#[test]
fn resolve_pid_mfa_returns_mfa_info() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pid = make_pid_with_num(200);
    // {Pid, {Module, Function, Arity}}
    let info_term = Term::Tuple(vec![
        small_atom("my_module"),
        small_atom("start"),
        integer(0),
    ]);
    write_ti_with_pid(tmp.path(), "node@host-log", "node@host", &pid, &info_term);

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let resolved = session
        .resolve_pid(&pid)
        .expect("resolve_pid must return Some for a pid in the table");
    match resolved {
        PidInfo::Mfa {
            module,
            function,
            arity,
        } => {
            assert_eq!(module.as_str(), "my_module");
            assert_eq!(function.as_str(), "start");
            assert_eq!(*arity, 0);
        }
        other => panic!("expected Mfa variant, got {other:?}"),
    }
}

#[test]
fn resolve_pid_returns_last_info_across_nodes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pid = make_pid_with_num(300);
    write_ti_with_pid(
        tmp.path(),
        "a_first@host-log",
        "first@host",
        &pid,
        &small_atom("first_name"),
    );
    write_ti_with_pid(
        tmp.path(),
        "z_second@host-log",
        "second@host",
        &pid,
        &small_atom("second_name"),
    );

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let resolved = session
        .resolve_pid(&pid)
        .expect("resolve_pid must return Some for a pid in the table");
    match resolved {
        PidInfo::Registered(name) => assert_eq!(name.as_str(), "second_name"),
        other => panic!("expected Registered variant, got {other:?}"),
    }
}

#[test]
fn resolve_pid_unknown_returns_none() {
    // Use the real fixture; ask for a pid that is not in the table.
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ttb/single-node-typical");
    let session = erly_trace::ttb::open(&path).expect("opens");

    // Pid with num=9999 is not in the fixture.
    let unknown = make_pid_with_num(9999);
    assert!(
        session.resolve_pid(&unknown).is_none(),
        "resolve_pid should return None for a pid not in the table"
    );
}

// ------------------------------------------------------------------
// Integrity edge-input tests (probe identity, orphan pairing,
// companion shape, metadata-failure diagnostics, partial-result
// discovery)
// ------------------------------------------------------------------

#[test]
fn probe_rejects_sidecars_without_node_identity() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // A parseable sidecar with no `node` key, plus its trace file: the
    // directory has readable metadata but no session identity, so the
    // probe must not report a session.
    let stem = "nodeless@host-log";
    write_ti_no_node_key(tmp.path(), stem);
    std::fs::write(tmp.path().join(stem), b"").expect("write trace");

    let result = erly_trace::ttb::probe(tmp.path()).expect("probe Ok");
    assert!(
        !result,
        "identity-less sidecars must not probe as a session"
    );
}

#[test]
fn orphan_detection_appends_the_metadata_suffix() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // OTP pairs a trace file with `<trace name>.ti` (appending, not
    // replacing a final extension), so a dotted trace name and its
    // sidecar form a complete pair with no orphan.
    std::fs::write(tmp.path().join("node1.trace"), b"").expect("write trace");
    write_ti_with_node(tmp.path(), "node1.trace", "nodea@host");

    let report = erly_trace::ttb::inspect(tmp.path()).expect("inspect Ok");
    assert!(
        report.orphan_trace_files.is_empty(),
        "dotted pair must not be reported as orphaned: {:?}",
        report.orphan_trace_files
    );
    assert!(
        report.issues.is_empty(),
        "no root issues expected: {:?}",
        report.issues
    );
}

#[test]
fn non_regular_trace_companion_yields_missing_trace_and_no_entry() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // A directory occupying the trace file's name is not a usable
    // companion: the node reports TraceFileMissing and produces no
    // entry.
    let stem = "dircompanion@host-log";
    write_ti_with_node(tmp.path(), stem, "dircompanion@host");
    std::fs::create_dir(tmp.path().join(stem)).expect("create trace-shaped dir");

    let report = erly_trace::ttb::inspect(tmp.path()).expect("inspect Ok");
    let node = &report.nodes[0];
    assert!(
        node.entry.is_none(),
        "non-regular companion yields no entry"
    );
    assert!(
        node.issues
            .iter()
            .any(|i| matches!(i, IntegrityIssue::TraceFileMissing { .. })),
        "expected TraceFileMissing, got: {:?}",
        node.issues
    );
    assert!(
        !node.trace_present,
        "trace_present must require a regular file"
    );
}

#[test]
fn metadata_failure_still_reports_the_missing_trace() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Garbage `.ti` bytes and no trace companion: the report must name
    // both facts, not only the metadata cause.
    let ti_path = tmp.path().join("bad@host-log.ti");
    std::fs::write(&ti_path, b"\x0aXY").expect("write bad .ti");

    let report = erly_trace::ttb::inspect(tmp.path()).expect("inspect Ok");
    let node = &report.nodes[0];
    assert!(
        node.issues
            .iter()
            .any(|i| matches!(i, IntegrityIssue::MetadataParseFailed { .. })),
        "expected MetadataParseFailed, got: {:?}",
        node.issues
    );
    assert!(
        node.issues
            .iter()
            .any(|i| matches!(i, IntegrityIssue::TraceFileMissing { .. })),
        "expected TraceFileMissing alongside the metadata failure, got: {:?}",
        node.issues
    );
}

#[test]
fn partial_result_directory_sidecars_are_discovered() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Root node segment plus an OTP autoresume partial-result segment
    // (`ttb_partial_result1`, the `?partial_dir` naming `ttb:stop/1`
    // moves into the session) for the *same* node: `ttb:format/2` reads
    // both levels, and `read_node` must return events from all segments
    // for that node ordered by timestamp.
    write_node_pair_with_trace(
        tmp.path(),
        "nodea@host-log",
        "nodea@host",
        &trace_ts_exit(30),
    );
    let partial = tmp.path().join("ttb_partial_result1");
    std::fs::create_dir(&partial).expect("create partial dir");
    write_node_pair_with_trace(&partial, "nodea@host-log", "nodea@host", &trace_ts_exit(10));

    let report = erly_trace::ttb::inspect(tmp.path()).expect("inspect Ok");
    assert_eq!(report.nodes.len(), 2, "both levels are inspected");
    assert!(
        report.nodes.iter().all(|n| n.issues.is_empty()),
        "both pairs are complete: {:?}",
        report
            .nodes
            .iter()
            .flat_map(|n| &n.issues)
            .collect::<Vec<_>>()
    );
    let probe = erly_trace::ttb::probe(tmp.path()).expect("probe Ok");
    assert!(probe, "session with a partial-result segment probes true");
    let session = erly_trace::ttb::open_best_effort(tmp.path()).expect("open Ok");
    assert_eq!(session.nodes().len(), 2);

    let node_atom: Atom = "nodea@host".parse().unwrap();
    let events = session.read_node(&node_atom).expect("read_node Ok");
    let timestamps: Vec<Option<Timestamp>> = events
        .iter()
        .map(|ev| match ev {
            TraceEvent::Trace(msg) => msg.timestamp.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(
        timestamps,
        vec![
            Some(Timestamp::Monotonic(10)),
            Some(Timestamp::Monotonic(30))
        ],
        "read_node must include and sort all segments for the same node"
    );
}

#[test]
fn partial_result_discovery_stops_at_depth_one_and_skips_dir_symlinks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_node_pair(tmp.path(), "root@host-log", "root@host");
    let partial1 = tmp.path().join("ttb_partial_result1");
    std::fs::create_dir(&partial1).expect("create depth-1 partial dir");
    write_node_pair(&partial1, "seg1@host-log", "seg1@host");

    // Nested depth-2 partial directory must not be traversed.
    let nested = partial1.join("ttb_partial_result2");
    std::fs::create_dir(&nested).expect("create depth-2 partial dir");
    write_node_pair(&nested, "deep@host-log", "deep@host");

    // Symlinked partial directory pointing back at the root must not
    // loop or duplicate entries.
    #[cfg(unix)]
    std::os::unix::fs::symlink(tmp.path(), tmp.path().join("ttb_partial_result_loop"))
        .expect("create symlink loop");

    // A directory occupying `<trace>.ti` is not a regular sidecar file,
    // so `<trace>` must still be flagged as an orphan.
    std::fs::write(tmp.path().join("dirsidecar-log"), b"").expect("write trace");
    std::fs::create_dir(tmp.path().join("dirsidecar-log.ti")).expect("create dir sidecar");

    let report = erly_trace::ttb::inspect(tmp.path()).expect("inspect Ok");
    assert_eq!(
        report.nodes.len(),
        2,
        "only root and depth-1 partial dir should be discovered"
    );
    assert!(
        report
            .orphan_trace_files
            .iter()
            .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("dirsidecar-log")),
        "trace whose .ti companion is a directory must be flagged as orphan"
    );
}

#[test]
fn parse_metadata_long_form_huge_declared_size_is_truncated() {
    // `{'$size', 2^32 + 4}` in little-endian BigInt digits (`[4, 0, 0, 0, 1]`)
    // declares a body the file cannot contain. On 64-bit hosts it converts
    // cleanly and surfaces as `MetadataTruncated` with the full declared size;
    // on 32-bit hosts `usize::try_from` rejects it as `MetadataFrameShape`
    // rather than truncating to 4 and trying to decode the 4 body bytes.
    let size_marker = Term::Tuple(vec![
        Term::Atom("$size".parse().unwrap()),
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![4, 0, 0, 0, 1],
        }),
    ]);
    let sb = erly_etf::encode_with_prefix(&size_marker);
    let mut bytes = vec![sb.len() as u8];
    bytes.extend_from_slice(&sb);
    // Four body bytes: far fewer than 2^32 + 4, but equal to the
    // low 32 bits if narrowed unsafely.
    bytes.extend_from_slice(&[1, 2, 3, 4]);

    let err = parse_metadata(&bytes).unwrap_err();
    #[cfg(target_pointer_width = "64")]
    assert!(
        matches!(
            err,
            TtbError::MetadataTruncated {
                declared,
                remaining: 4,
                ..
            } if declared == (1usize << 32) + 4
        ),
        "expected MetadataTruncated with declared 2^32+4 on 64-bit, got: {err:?}"
    );
    #[cfg(target_pointer_width = "32")]
    assert!(
        matches!(err, TtbError::MetadataFrameShape { .. }),
        "expected MetadataFrameShape on 32-bit, got: {err:?}"
    );

    // `{'$size', 2^64}` (9 little-endian digits) exceeds u64 on all targets
    // and must be rejected as `MetadataFrameShape`.
    let overflow_marker = Term::Tuple(vec![
        Term::Atom("$size".parse().unwrap()),
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
        }),
    ]);
    let overflow_sb = erly_etf::encode_with_prefix(&overflow_marker);
    let mut overflow_bytes = vec![overflow_sb.len() as u8];
    overflow_bytes.extend_from_slice(&overflow_sb);
    overflow_bytes.extend_from_slice(&[1, 2, 3, 4]);
    let overflow_err = parse_metadata(&overflow_bytes).unwrap_err();
    assert!(
        matches!(overflow_err, TtbError::MetadataFrameShape { .. }),
        "expected MetadataFrameShape for 2^64 declared size, got: {overflow_err:?}"
    );
}

#[test]
fn open_rejects_an_empty_session_path() {
    // An empty path must surface the typed I/O error instead of
    // silently resolving to the current working directory and
    // inspecting whatever is there.
    let err = erly_trace::ttb::inspect("").expect_err("empty path is rejected");
    assert!(
        matches!(&err, TtbError::Io { path, .. } if path.as_os_str().is_empty()),
        "expected Io on the empty input path, got {err:?}"
    );
}
