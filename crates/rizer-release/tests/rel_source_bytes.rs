//! Test the `from_rel_source_bytes` entry point composed with rizer-erl-term.

use rizer_release::{ReleaseError, from_rel_source_bytes};

#[test]
fn parses_minimal_rel_source() {
    let src = r#"{release, {"my_release", "1.0"}, {erts, "14.0"},
 [{kernel, "9.0"},
  {stdlib, "5.0"},
  {sasl, "4.3"}]}.
"#;
    let rel = from_rel_source_bytes(src.as_bytes()).expect("source parses");
    assert_eq!(rel.name, "my_release");
    assert_eq!(rel.vsn, "1.0");
    assert_eq!(rel.erts_vsn, "14.0");
    assert_eq!(rel.applications.len(), 3);
    assert_eq!(rel.applications[0].name.as_str(), "kernel");
}

#[test]
fn surfaces_lex_error_as_source_parse() {
    let src = b"{release, {\"unterminated string\n";
    let err = from_rel_source_bytes(src).unwrap_err();
    assert!(
        matches!(err, ReleaseError::SourceParse { .. }),
        "expected SourceParse, got {err:?}"
    );
}

#[test]
fn surfaces_missing_core_app_unchanged() {
    // Source parses cleanly; .rel-shape validation rejects (no kernel).
    let src = r#"{release, {"my_release", "1.0"}, {erts, "14.0"},
 [{stdlib, "5.0"}]}.
"#;
    let err = from_rel_source_bytes(src.as_bytes()).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelMissingCoreApp { .. }),
        "expected RelMissingCoreApp, got {err:?}"
    );
}
