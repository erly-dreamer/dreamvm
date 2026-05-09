//! Per-error-variant + per-shape unit tests for rizer-ttb.

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid};
use rizer_ttb::{PidInfo, TtbError, parse_metadata};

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
    let etf = rizer_etf::encode_with_prefix(term);
    let size = etf.len();
    assert!(size <= 255, "test helper supports short form only");
    let mut out = Vec::with_capacity(1 + size);
    out.push(size as u8);
    out.extend_from_slice(&etf);
    out
}

fn make_pid() -> Pid {
    // creation must be > 0; OTP reserves 0 as "uninitialised".
    Pid::new("nonode@nohost".parse().unwrap(), 0, 0, 1).unwrap()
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
    assert_eq!(meta.config[0].0.as_str(), "node");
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
fn open_rejects_directory_without_ti_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let err = rizer_ttb::open(tmp.path()).unwrap_err();
    assert!(matches!(err, TtbError::NoNodes { .. }));
}

#[test]
fn open_single_node_typical_returns_one_node() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/single-node-typical");
    let session = rizer_ttb::open(&path).expect("opens");
    assert_eq!(session.nodes().len(), 1);
    let node: &Atom = &session.nodes()[0].node;
    // The fixture is generated under net_kernel so the node has
    // a hostname suffix (`<short>@<host>`). The exact hostname
    // varies per generation host; we just assert the prefix.
    assert!(
        node.as_str().starts_with("rizer_ttb_fixture@"),
        "unexpected node atom: {node}"
    );
}

#[test]
fn read_node_unknown_returns_typed_error() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/single-node-typical");
    let session = rizer_ttb::open(&path).expect("opens");
    let nope: Atom = "no_such_node".parse().unwrap();
    let err = session.read_node(&nope).unwrap_err();
    assert!(matches!(err, TtbError::UnknownNode { .. }));
}
