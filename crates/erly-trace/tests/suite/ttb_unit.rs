//! Per-error-variant + per-shape unit tests for erly-ttb.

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

#[test]
fn read_merged_orders_events_across_nodes_by_timestamp() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_node_pair_with_trace(
        tmp.path(),
        "z_second@host-log",
        "second@host",
        &trace_ts_exit(30),
    );
    write_node_pair_with_trace(
        tmp.path(),
        "a_first@host-log",
        "first@host",
        &trace_ts_exit(10),
    );

    let session = erly_trace::ttb::open(tmp.path()).expect("opens");
    let merged = session.read_merged().expect("read merged");
    let nodes: Vec<&str> = merged.iter().map(|event| event.node.as_str()).collect();
    assert_eq!(nodes, ["first@host", "second@host"]);

    // Whole-value equality, not just the node tag: `NodeTraceEvent`
    // derives PartialEq/Eq so the ordering assertion can pin the event
    // that travelled with each node rather than only its label.
    let expected: Vec<NodeTraceEvent> = ["first@host", "second@host"]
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
