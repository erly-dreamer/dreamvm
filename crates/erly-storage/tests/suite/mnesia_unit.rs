//! Per-error-variant and per-shape unit tests using hand-built
//! disk_log frames and synthesised cstruct proplists.
//!
//! For DCD/DCL coverage the helper [`disk_log_bytes`] produces a
//! minimal valid disk_log internal-format halt-log over the
//! supplied terms; the leading file header (magic + closed status)
//! plus per-entry frames mirror what mnesia writes via
//! `disk_log:log/2`.

use erly_etf::Term;
use erly_storage::mnesia::{
    DclOp, MnesiaError, TableView, parse_dcd, parse_dcl, parse_disc_only, parse_schema,
};
use erly_symbols::Atom;

const FILE_MAGIC: [u8; 4] = [1, 2, 3, 4];
const CLOSED_STATUS: [u8; 4] = [99, 88, 77, 11];
const ENTRY_MAGIC: u32 = 0x6257_4c41; // ?BIGMAGICHEAD = <<98,87,76,65>>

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

fn list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn erlang_string(s: &str) -> Term {
    list(s.bytes().map(Term::SmallInteger).collect())
}

/// Build a halt-log internal-format byte sequence over `terms`.
/// Uses small entries only (declared size never reaches the 65528
/// MD5 threshold) so each frame is just `[size:u32 | magic:u32 |
/// etf_bytes]`.
fn disk_log_bytes(terms: &[Term]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&FILE_MAGIC);
    out.extend_from_slice(&CLOSED_STATUS);
    for t in terms {
        let etf = erly_etf::encode_with_prefix(t);
        let size = etf.len() as u32;
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(&ENTRY_MAGIC.to_be_bytes());
        out.extend_from_slice(&etf);
    }
    out
}

/// Build a `#log_header{}` term per `mnesia.hrl:114`.
fn log_header(kind: &str, version: &str) -> Term {
    Term::Tuple(vec![
        small_atom("log_header"),
        small_atom(kind),
        erlang_string(version),
        erlang_string("4.25"),
        small_atom("nonode@nohost"),
        Term::Tuple(vec![integer(0), integer(0), integer(0)]),
    ])
}

// ----- DCD ----------------------------------------------------------

#[test]
fn dcd_empty_segment_returns_empty() {
    // A DCD with only the 8-byte file header (no log entries) yields
    // no records. OTP produces such files on restore/recreate, which
    // opens and immediately closes a fresh `.DCD` without writing a
    // log-header term (mnesia_dumper.erl:737-744); the committed
    // schema-only/audit_trail.DCD fixture is one.
    let bytes = disk_log_bytes(&[]);
    let records = parse_dcd(&bytes).expect("parses");
    assert!(records.is_empty());
}

#[test]
fn dcd_with_records_skips_header() {
    let header = log_header("dcd_log", "1.0");
    let first = Term::Tuple(vec![small_atom("accounts"), integer(1), integer(100)]);
    let second = Term::Tuple(vec![small_atom("accounts"), integer(2), integer(200)]);
    let bytes = disk_log_bytes(&[header, first.clone(), second.clone()]);
    let records = parse_dcd(&bytes).expect("parses");
    assert_eq!(
        records,
        vec![first, second],
        "both records decode, in write order, with header skipped"
    );
}

#[test]
fn dcd_bad_kind_surfaces_error() {
    let bytes = disk_log_bytes(&[log_header("dcl_log", "1.0")]);
    let err = parse_dcd(&bytes).unwrap_err();
    match err {
        MnesiaError::DcdBadHeader { kind, version, .. } => {
            assert_eq!(
                kind.as_ref().map(|a| a.as_str().to_string()),
                Some("dcl_log".into())
            );
            assert_eq!(version.as_deref(), Some("1.0"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn dcd_header_with_truncated_arity_is_rejected() {
    // OTP recognises a current header via `is_record(LogH, log_header)`
    // (mnesia_log.erl:965-969), which demands the exact 6-slot arity.
    // A 3-tuple carrying only tag/kind/version must be rejected, not
    // accepted for its first three informative slots.
    let short = Term::Tuple(vec![
        small_atom("log_header"),
        small_atom("dcd_log"),
        erlang_string("1.0"),
    ]);
    let bytes = disk_log_bytes(&[short]);
    let err = parse_dcd(&bytes).unwrap_err();
    assert!(
        matches!(err, MnesiaError::DcdBadHeader { .. }),
        "truncated header must be a typed bad-header error, got {err:?}"
    );
}

#[test]
fn dcd_header_with_extra_elements_is_rejected() {
    // A 7-slot tuple is not a `#log_header{}` record either.
    let long = Term::Tuple(vec![
        small_atom("log_header"),
        small_atom("dcd_log"),
        erlang_string("1.0"),
        erlang_string("4.25"),
        small_atom("nonode@nohost"),
        Term::Tuple(vec![integer(0), integer(0), integer(0)]),
        small_atom("extra"),
    ]);
    let bytes = disk_log_bytes(&[long]);
    let err = parse_dcd(&bytes).unwrap_err();
    assert!(
        matches!(err, MnesiaError::DcdBadHeader { .. }),
        "over-long header must be a typed bad-header error, got {err:?}"
    );
}

// ----- DCL ----------------------------------------------------------

#[test]
fn dcl_empty_segment_returns_empty() {
    let bytes = disk_log_bytes(&[]);
    let ops = parse_dcl(&bytes).expect("parses");
    assert!(ops.is_empty());
}

#[test]
fn dcl_decodes_every_op_kind() {
    let header = log_header("dcl_log", "1.0");

    let write_op = Term::Tuple(vec![
        Term::Tuple(vec![small_atom("accounts"), integer(1)]),
        Term::Tuple(vec![small_atom("accounts"), integer(1), integer(100)]),
        small_atom("write"),
    ]);
    let delete_op = Term::Tuple(vec![
        Term::Tuple(vec![small_atom("accounts"), integer(2)]),
        small_atom("undefined"),
        small_atom("delete"),
    ]);
    let delete_object_op = Term::Tuple(vec![
        Term::Tuple(vec![small_atom("tags"), small_atom("alpha")]),
        Term::Tuple(vec![
            small_atom("tags"),
            small_atom("alpha"),
            small_atom("red"),
        ]),
        small_atom("delete_object"),
    ]);
    // Value is `{RecName, Incr}` per `mnesia_log.erl:1011-1014`.
    let update_counter_op = Term::Tuple(vec![
        Term::Tuple(vec![small_atom("counters"), integer(1)]),
        Term::Tuple(vec![small_atom("counters"), integer(50)]),
        small_atom("update_counter"),
    ]);
    let clear_table_op = Term::Tuple(vec![
        Term::Tuple(vec![small_atom("ephemeral"), small_atom("_")]),
        small_atom("undefined"),
        small_atom("clear_table"),
    ]);

    let bytes = disk_log_bytes(&[
        header,
        write_op,
        delete_op,
        delete_object_op,
        update_counter_op,
        clear_table_op,
    ]);
    let ops = parse_dcl(&bytes).expect("parses");
    assert_eq!(ops.len(), 5);
    // Full decode: each op carries the table, key, and value (or
    // increment) exactly as written above, not just the variant tag.
    assert_eq!(
        ops[0],
        DclOp::Write {
            tab: Atom::known("accounts"),
            key: integer(1),
            value: Term::Tuple(vec![small_atom("accounts"), integer(1), integer(100)]),
        }
    );
    assert_eq!(
        ops[1],
        DclOp::Delete {
            tab: Atom::known("accounts"),
            key: integer(2),
            value: small_atom("undefined"),
        }
    );
    assert_eq!(
        ops[2],
        DclOp::DeleteObject {
            tab: Atom::known("tags"),
            key: small_atom("alpha"),
            value: Term::Tuple(vec![
                small_atom("tags"),
                small_atom("alpha"),
                small_atom("red")
            ]),
        }
    );
    let DclOp::UpdateCounter {
        tab,
        key,
        record_name,
        increment,
    } = &ops[3]
    else {
        panic!("expected UpdateCounter, got {:?}", ops[3]);
    };
    assert_eq!(tab.as_str(), "counters");
    assert_eq!(*key, integer(1));
    assert_eq!(record_name.as_str(), "counters");
    assert_eq!(*increment, 50);
    assert_eq!(
        ops[4],
        DclOp::ClearTable {
            tab: Atom::known("ephemeral")
        }
    );
}

#[test]
fn dcl_unknown_op_surfaces_error() {
    // A valid frame precedes the malformed one, so the diagnostic must
    // point past it: the entry byte offset in the detail is the
    // `teleport` frame's own offset, not the start of the op stream.
    let valid_op = Term::Tuple(vec![
        Term::Tuple(vec![small_atom("t"), integer(1)]),
        Term::Tuple(vec![small_atom("t"), integer(1), integer(10)]),
        small_atom("write"),
    ]);
    let header = log_header("dcl_log", "1.0");
    let teleport_op = Term::Tuple(vec![
        Term::Tuple(vec![small_atom("t"), integer(2)]),
        small_atom("v"),
        small_atom("teleport"),
    ]);
    let bytes = disk_log_bytes(&[header.clone(), valid_op.clone(), teleport_op.clone()]);
    let err = parse_dcl(&bytes).unwrap_err();
    let MnesiaError::DclOpShape { detail, .. } = &err else {
        panic!("expected DclOpShape, got {err:?}");
    };
    assert!(
        detail.contains("unrecognised op `teleport`"),
        "detail must name the bad op, got: {detail}"
    );
    // Frames in `disk_log_bytes`: an 8-byte file header, then per
    // entry a 4-byte size word, a 4-byte magic word, and the ETF
    // payload. The entry offset is the start of the size word.
    let frame_len = |t: &Term| (8 + erly_etf::encode_with_prefix(t).len()) as u64;
    let expected_offset = 8 + frame_len(&header) + frame_len(&valid_op);
    assert!(
        detail.contains(&format!("entry byte offset {expected_offset}")),
        "detail must carry the teleport frame's offset {expected_offset}, got: {detail}"
    );
}

#[test]
fn dcl_bad_kind_surfaces_error() {
    let bytes = disk_log_bytes(&[log_header("dcd_log", "1.0")]);
    let err = parse_dcl(&bytes).unwrap_err();
    assert!(
        matches!(err, MnesiaError::DclBadHeader { .. }),
        "unexpected error: {err:?}"
    );
}

#[test]
fn dcl_mid_file_header_is_skipped() {
    // OTP's replay walker accepts a complete current `#log_header{}`
    // anywhere in the op stream and skips it while retaining the
    // surrounding operations (`add_recs`, mnesia_log.erl:1025-1029).
    let op = |k: i32| {
        Term::Tuple(vec![
            Term::Tuple(vec![small_atom("t"), integer(k)]),
            Term::Tuple(vec![small_atom("t"), integer(k), integer(k * 10)]),
            small_atom("write"),
        ])
    };
    let bytes = disk_log_bytes(&[
        log_header("dcl_log", "1.0"),
        op(1),
        log_header("dcl_log", "1.0"),
        op(2),
    ]);
    let ops = parse_dcl(&bytes).expect("mid-file header must not fail the walk");
    assert_eq!(ops.len(), 2, "both surrounding ops must be retained");
    assert!(matches!(&ops[0], DclOp::Write { .. }));
    assert!(matches!(&ops[1], DclOp::Write { .. }));
}

#[test]
fn dcl_op_with_non_atom_tab_surfaces_error() {
    let bytes = disk_log_bytes(&[
        log_header("dcl_log", "1.0"),
        Term::Tuple(vec![
            Term::Tuple(vec![integer(99), integer(1)]), // Tab is an integer
            small_atom("v"),
            small_atom("write"),
        ]),
    ]);
    let err = parse_dcl(&bytes).unwrap_err();
    assert!(matches!(err, MnesiaError::DclOpShape { .. }));
}

#[test]
fn dcl_update_counter_accepts_i64_range_bigint_increment() {
    let big_incr = i64::from(i32::MAX) + 123;
    let big_term = Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: (big_incr as u64).to_le_bytes().to_vec(),
    });
    let bytes = disk_log_bytes(&[
        log_header("dcl_log", "1.0"),
        Term::Tuple(vec![
            Term::Tuple(vec![small_atom("counters"), integer(1)]),
            Term::Tuple(vec![small_atom("counters"), big_term]),
            small_atom("update_counter"),
        ]),
    ]);
    let ops = parse_dcl(&bytes).expect("i64-range BigInt increment must decode");
    assert!(matches!(
        ops.as_slice(),
        [DclOp::UpdateCounter { increment, .. }] if *increment == big_incr
    ));
}

// ----- cstruct ------------------------------------------------------

// ----- schema -------------------------------------------------------

#[test]
fn schema_parse_rejects_non_dets_input() {
    let bytes = vec![0; 16];
    let err = parse_schema(&bytes).unwrap_err();
    assert!(matches!(err, MnesiaError::Schema { .. }));
}

#[test]
fn parse_disc_only_surfaces_dets_error_on_garbage() {
    let bytes = vec![0xff; 16];
    let err = parse_disc_only(&bytes).unwrap_err();
    assert!(matches!(err, MnesiaError::DiscOnly { .. }));
}

// ----- directory walker --------------------------------------------

#[test]
fn open_rejects_directory_without_schema() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let err = erly_storage::mnesia::open(tmp.path()).unwrap_err();
    assert!(matches!(err, MnesiaError::SchemaMissing { .. }));
}

#[test]
fn open_disc_copies_typical_walks_schema() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical");
    let dir = erly_storage::mnesia::open(&path).expect("opens");
    let accounts: Atom = "accounts".parse().unwrap();
    let cstruct = dir.schema().get(&accounts).expect("accounts in schema");
    assert_eq!(cstruct.attributes.len(), 3);
    assert_eq!(cstruct.attributes[0].as_str(), "id");
    assert_eq!(cstruct.attributes[1].as_str(), "name");
    assert_eq!(cstruct.attributes[2].as_str(), "balance");
}

#[test]
fn open_disc_only_typical_classifies_storage() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-only-typical");
    let dir = erly_storage::mnesia::open(&path).expect("opens");
    let blobs: Atom = "blobs".parse().unwrap();
    let cstruct = dir.schema().get(&blobs).expect("blobs in schema");
    assert!(matches!(
        cstruct.storage,
        erly_storage::mnesia::Storage::DiscOnlyCopies { .. }
    ));
}

// Baseline: the intact disc-copies fixture reads cleanly -- DCD
// records present, no DCL recovery error.
#[test]
fn read_disc_copies_intact_has_no_dcl_recovery() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical");
    let dir = erly_storage::mnesia::open(&path).expect("opens");
    let accounts: Atom = "accounts".parse().unwrap();
    let view = dir.read_table(&accounts).expect("reads accounts");
    match view {
        TableView::DiscCopies {
            records,
            dcl_recovery,
            ..
        } => {
            assert!(!records.is_empty(), "DCD should yield records");
            assert!(
                dcl_recovery.is_none(),
                "intact DCL must not report recovery: {dcl_recovery:?}"
            );
        }
        other => panic!("expected DiscCopies, got {other:?}"),
    }
}

// A corrupt DCL must NOT discard the successfully-read DCD records.
// OTP's dcd2ets/2 (mnesia_log.erl:942-994) loads the DCD
// independently and then reads the DCL; a bad DCL contributes zero
// ops without dropping the DCD. This test asserts full retention
// (the corrupt-DCL view carries exactly the intact fixture's DCD
// records), plus zero replay ops and the exact typed error the
// garbage bytes produce (the bytes do not open with ?LOGMAGIC, so
// the segment parse fails before the header check).
#[test]
fn read_disc_copies_corrupt_dcl_preserves_dcd_records() {
    let src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical");
    let tmp = tempfile::tempdir().expect("tempdir");

    // Copy the intact fixture, then overwrite the DCL with garbage
    // bytes that cannot parse as a disk_log halt-log.
    for entry in std::fs::read_dir(&src).expect("read fixture dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        std::fs::copy(entry.path(), tmp.path().join(&name)).expect("copy fixture file");
    }
    std::fs::write(
        tmp.path().join("accounts.DCL"),
        b"this is not a valid disk_log file at all",
    )
    .expect("clobber DCL");

    let dir = erly_storage::mnesia::open(tmp.path()).expect("opens copied dir");
    let accounts: Atom = "accounts".parse().unwrap();
    let view = dir
        .read_table(&accounts)
        .expect("read_table must succeed despite corrupt DCL (DCD survives)");

    let intact = erly_storage::mnesia::open(&src).expect("opens intact fixture");
    let TableView::DiscCopies {
        records: intact_records,
        ..
    } = intact.read_table(&accounts).expect("intact reads")
    else {
        panic!("expected DiscCopies from the intact fixture");
    };

    match view {
        TableView::DiscCopies {
            records,
            ops,
            dcl_recovery,
            ..
        } => {
            assert!(
                !records.is_empty(),
                "the intact fixture's DCD snapshot is non-empty; an empty \
                 list here would make the retention equality vacuous"
            );
            assert_eq!(
                records, intact_records,
                "DCD records must survive a corrupt DCL exactly as stored"
            );
            assert!(ops.is_empty(), "corrupt DCL yields zero replay ops");
            // The DCL error is surfaced as a value, not swallowed. The
            // garbage bytes lack the disk_log file magic (they open with
            // "this", word 0x7468_6973), so the typed cause is the
            // segment-level not-a-segment-file error wrapped in `Dcl`.
            let err = dcl_recovery.expect("corrupt DCL must surface a recovery error");
            let MnesiaError::Dcl { source, .. } = &*err else {
                panic!("expected MnesiaError::Dcl, got {err:?}");
            };
            assert!(
                matches!(
                    source,
                    erly_storage::disk_log::DiskLogError::NotASegmentFile { magic: 0x7468_6973 }
                ),
                "garbage bytes must fail the segment magic check, got {source:?}"
            );
        }
        other => panic!("expected DiscCopies, got {other:?}"),
    }
}

#[test]
fn read_table_unknown_returns_typed_error() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical");
    let dir = erly_storage::mnesia::open(&path).expect("opens");
    let nope: Atom = "no_such_table".parse().unwrap();
    let err = dir.read_table(&nope).unwrap_err();
    assert!(matches!(err, MnesiaError::UnknownTable { .. }));
}

// An op naming another table cannot be attributed by the per-table
// fold: OTP replays each op by its own embedded table identity
// (`add_recs`, mnesia_log.erl:1002-1024), so folding it into the
// `<tab>.DCL` owner would misattribute the record. The op vector is
// withheld as a typed diagnostic; the DCD snapshot survives.
#[test]
fn read_disc_copies_foreign_table_op_is_withheld_as_diagnostic() {
    let src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical");
    let tmp = tempfile::tempdir().expect("tempdir");
    for entry in std::fs::read_dir(&src).expect("read fixture dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        std::fs::copy(entry.path(), tmp.path().join(&name)).expect("copy fixture file");
    }
    let foreign_op = Term::Tuple(vec![
        Term::Tuple(vec![small_atom("other_table"), integer(1)]),
        Term::Tuple(vec![small_atom("other_table"), integer(1), integer(100)]),
        small_atom("write"),
    ]);
    std::fs::write(
        tmp.path().join("accounts.DCL"),
        disk_log_bytes(&[log_header("dcl_log", "1.0"), foreign_op]),
    )
    .expect("write accounts.DCL with a foreign-table op");

    let dir = erly_storage::mnesia::open(tmp.path()).expect("opens copied dir");
    let accounts: Atom = "accounts".parse().unwrap();
    let view = dir.read_table(&accounts).expect("read_table succeeds");
    match view {
        TableView::DiscCopies {
            records,
            ops,
            dcl_recovery,
            ..
        } => {
            assert!(
                !records.is_empty(),
                "DCD records must survive a foreign-table op"
            );
            assert!(ops.is_empty(), "unattributable ops must be withheld");
            let err = dcl_recovery.expect("owner mismatch must surface a typed diagnostic");
            assert!(
                matches!(&*err, MnesiaError::DclOpShape { .. }),
                "expected DclOpShape, got {err:?}"
            );
        }
        other => panic!("expected DiscCopies, got {other:?}"),
    }
}

// The directory reader picks the parser by the member files the
// directory actually holds, not by the schema's global dominant class:
// a node-local directory holding only `<tab>.DAT` (a disc-only replica
// in a cluster where another node holds the disc replica) must have its
// DAT read, not reported as an empty disc-copies view.
#[test]
fn read_table_reads_member_dat_even_when_schema_class_prefers_disc() {
    let src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical");
    let dat_src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-only-typical/blobs.DAT");
    let tmp = tempfile::tempdir().expect("tempdir");
    for entry in std::fs::read_dir(&src).expect("read fixture dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        std::fs::copy(entry.path(), tmp.path().join(&name)).expect("copy fixture file");
    }
    std::fs::remove_file(tmp.path().join("accounts.DCD")).expect("remove DCD");
    std::fs::remove_file(tmp.path().join("accounts.DCL")).expect("remove DCL");
    std::fs::copy(&dat_src, tmp.path().join("accounts.DAT")).expect("place member DAT");

    let dir = erly_storage::mnesia::open(tmp.path()).expect("opens copied dir");
    let accounts: Atom = "accounts".parse().unwrap();
    let view = dir.read_table(&accounts).expect("read_table succeeds");
    match view {
        TableView::DiscOnlyCopies { objects } => {
            assert!(
                !objects.is_empty(),
                "the local DAT member file must be read instead of an empty disc view"
            );
        }
        other => panic!("expected DiscOnlyCopies, got {other:?}"),
    }
}

// ----- directory state: staging suffix classification ---------------

#[test]
fn logtmp_is_not_classified_as_staging() {
    // OTP's mnesia_schema:tmp_suffixes/1 (mnesia_schema.erl:3101) lists
    // [".TMP", ".BUPTMP", ".RET", ".DMP", "."]; .LOGTMP is absent.
    // Files with a .LOGTMP suffix must not appear in staging_files.
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let fixture_schema = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical/schema.DAT");
    std::fs::copy(&fixture_schema, root.join("schema.DAT")).expect("copy schema");
    std::fs::write(root.join("accounts.LOGTMP"), b"").expect("write accounts.LOGTMP");

    let dir = erly_storage::mnesia::open(root).expect("opens");
    let state = dir.state();
    assert!(
        !state
            .staging_files
            .iter()
            .any(|p| p.ends_with("accounts.LOGTMP")),
        "accounts.LOGTMP must not be classified as staging, staging={:?}",
        state.staging_files
    );
}

#[test]
fn tmp_suffixes_are_classified_as_staging() {
    // Regression: the standard OTP staging suffixes must still work.
    // Checks .TMP, .BUPTMP, .RET, .DMP.
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let fixture_schema = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical/schema.DAT");
    std::fs::copy(&fixture_schema, root.join("schema.DAT")).expect("copy schema");

    let names = ["foo.TMP", "bar.BUPTMP", "baz.RET", "qux.DMP"];
    for n in &names {
        std::fs::write(root.join(n), b"").expect("write file");
    }

    let dir = erly_storage::mnesia::open(root).expect("opens");
    let state = dir.state();
    for n in &names {
        assert!(
            state.staging_files.iter().any(|p| p.ends_with(n)),
            "{n} must be classified as staging, staging={:?}",
            state.staging_files
        );
    }
}

// ----- directory state: .LOG files ----------------------------------

#[test]
fn directory_state_surfaces_standalone_log_files() {
    // OTP's real_suffixes/1 (mnesia_schema.erl:3097) includes .LOG as
    // a standard mnesia suffix. A file like foo.LOG that is neither
    // LATEST.LOG nor PREVIOUS.LOG must appear in table_logs.
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    // Minimal schema.DAT so open() succeeds past the schema gate.
    let fixture_schema = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical/schema.DAT");
    std::fs::copy(&fixture_schema, root.join("schema.DAT")).expect("copy schema");

    // Create a standalone table log file.
    std::fs::write(root.join("accounts.LOG"), b"").expect("write accounts.LOG");

    let dir = erly_storage::mnesia::open(root).expect("opens");
    let state = dir.state();
    assert!(
        !state.table_logs.is_empty(),
        "accounts.LOG must appear in table_logs"
    );
    assert!(
        state.table_logs.iter().any(|p| p.ends_with("accounts.LOG")),
        "accounts.LOG must be in table_logs, got: {:?}",
        state.table_logs
    );
}

#[test]
fn directory_state_latest_log_not_in_table_logs() {
    // LATEST.LOG and PREVIOUS.LOG take their dedicated fields, not
    // table_logs.
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let fixture_schema = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical/schema.DAT");
    std::fs::copy(&fixture_schema, root.join("schema.DAT")).expect("copy schema");
    std::fs::write(root.join("LATEST.LOG"), b"").expect("write LATEST.LOG");

    let dir = erly_storage::mnesia::open(root).expect("opens");
    let state = dir.state();
    assert!(state.latest_log_present, "LATEST.LOG in dedicated field");
    assert!(
        !state.previous_log_present,
        "PREVIOUS.LOG absent -> field false"
    );
    assert!(
        state.table_logs.is_empty(),
        "LATEST.LOG must not appear in table_logs"
    );

    // The parallel previous-transaction log takes its own field and is
    // likewise excluded from table_logs.
    std::fs::write(root.join("PREVIOUS.LOG"), b"").expect("write PREVIOUS.LOG");
    let dir = erly_storage::mnesia::open(root).expect("reopens");
    let state = dir.state();
    assert!(state.latest_log_present, "LATEST.LOG still dedicated");
    assert!(
        state.previous_log_present,
        "PREVIOUS.LOG in dedicated field"
    );
    assert!(
        state.table_logs.is_empty(),
        "PREVIOUS.LOG must not appear in table_logs"
    );
}

#[test]
fn decision_tab_log_is_not_reported_in_table_logs() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical");
    let dir = erly_storage::mnesia::open(&path).expect("opens");
    let state = dir.state();
    assert!(
        !state.legacy_decision_log_present,
        "DECISION_TAB.LOG is not a legacy DECISION.LOG"
    );
    assert!(
        !state
            .table_logs
            .iter()
            .any(|p| p.ends_with("DECISION_TAB.LOG")),
        "DECISION_TAB.LOG must not appear in table_logs: {:?}",
        state.table_logs
    );
}

#[test]
fn open_resolves_relative_root_to_absolute_path() {
    let abs_fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical");
    let cwd = std::env::current_dir().expect("cwd");
    // Construct a relative path if cwd is an ancestor of abs_fixture, else skip.
    if let Ok(rel) = abs_fixture.strip_prefix(&cwd) {
        let dir = erly_storage::mnesia::open(rel).expect("opens relative path");
        assert!(
            dir.root().is_absolute(),
            "root must be resolved to absolute at open time: {:?}",
            dir.root()
        );
    } else {
        let dir = erly_storage::mnesia::open(&abs_fixture).expect("opens");
        assert!(dir.root().is_absolute());
    }
}

#[test]
fn non_not_found_io_errors_are_not_classified_as_missing_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // 1. Passing a regular file as the directory root causes ENOTDIR when reading schema.DAT.
    let file_as_dir = tmp.path().join("not_a_dir");
    std::fs::write(&file_as_dir, b"hello").expect("write file");
    let err = erly_storage::mnesia::open(&file_as_dir).unwrap_err();
    assert!(
        matches!(err, MnesiaError::Io { .. }),
        "expected Io error (not SchemaMissing) when root is a file, got: {err:?}"
    );
    // The public Io message leads with the filesystem-access prefix,
    // independent of the OS error text that follows it.
    assert!(
        err.to_string().starts_with("filesystem access to "),
        "Io message must lead with `filesystem access to`, got: {err}"
    );

    // 2. A directory named `accounts.DCL` causes Io in dcl_recovery, not None.
    let src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia/disc-copies-typical");
    let copy_root = tmp.path().join("mnesia_copy");
    std::fs::create_dir(&copy_root).expect("mkdir");
    std::fs::copy(src.join("schema.DAT"), copy_root.join("schema.DAT")).expect("copy schema");
    std::fs::copy(src.join("accounts.DCD"), copy_root.join("accounts.DCD")).expect("copy dcd");
    std::fs::create_dir(copy_root.join("accounts.DCL")).expect("mkdir accounts.DCL");

    let dir = erly_storage::mnesia::open(&copy_root).expect("opens");
    let accounts: Atom = "accounts".parse().unwrap();
    let view = dir
        .read_table(&accounts)
        .expect("reads DCD despite bad DCL");
    match &view {
        TableView::DiscCopies { dcl_recovery, .. } => {
            let rec = dcl_recovery
                .as_ref()
                .expect("dcl_recovery must be Some(Io)");
            assert!(
                matches!(rec.as_ref(), MnesiaError::Io { .. }),
                "expected Io in dcl_recovery, got: {rec:?}"
            );
        }
        other => panic!("expected DiscCopies, got {other:?}"),
    }
    assert!(
        view.current_state().is_err(),
        "current_state must surface dcl_recovery error instead of returning incomplete snapshot"
    );
}

#[test]
fn schema_parse_requires_a_set_keyed_on_element_two() {
    let dets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dets");

    // A bag keyed on the first element is not how Mnesia opens its schema.
    let bag = std::fs::read(dets.join("bag-typical.dets")).expect("read bag fixture");
    assert!(matches!(
        parse_schema(&bag),
        Err(MnesiaError::SchemaTableShape {
            table_type: erly_storage::dets::TableType::Bag,
            ..
        })
    ));

    // A set with the wrong key position is refused before any row is read.
    let set = std::fs::read(dets.join("set-typical.dets")).expect("read set fixture");
    let keypos = erly_storage::dets::parse(&set)
        .expect("dets")
        .header()
        .keypos;
    assert_ne!(keypos, 2, "premise: fixture is keyed elsewhere");
    assert!(matches!(
        parse_schema(&set),
        Err(MnesiaError::SchemaTableShape {
            table_type: erly_storage::dets::TableType::Set,
            keypos: found,
        }) if found == keypos
    ));
}
