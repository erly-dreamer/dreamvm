//! Test the `from_rel_source_bytes` entry point composed with the `erly_etf::consult` parser.

use erly_release::{ReleaseError, from_rel_source_bytes};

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
    match &err {
        ReleaseError::SourceParse { source } => {
            // ParseError has structured line/col; the Display starts with "parse error at".
            let msg = source.to_string();
            assert!(
                msg.starts_with("parse error at "),
                "expected display to start with 'parse error at ', got: {msg}"
            );
            // Structured fields are accessible without string-parsing.
            assert!(source.line >= 1, "line must be 1-indexed");
            assert!(source.col >= 1, "col must be 1-indexed");
        }
        other => panic!("expected SourceParse, got {other:?}"),
    };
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

#[test]
fn parses_rel_with_application_start_types() {
    // Exercises the four .rel application arities through the source path:
    // 2-tuple (default Permanent), 3-tuple with Type, 3-tuple with IncApps,
    // 4-tuple with Type + IncApps.
    let src = r#"{release, {"my_release", "1.0"}, {erts, "14.0"},
 [{kernel, "9.0"},
  {stdlib, "5.0"},
  {sasl, "4.3", transient},
  {my_app, "0.1.0", [helper]},
  {other_app, "0.2.0", load, [util]}]}.
"#;
    let rel = from_rel_source_bytes(src.as_bytes()).expect("source parses");
    assert_eq!(rel.applications.len(), 5);
    // Find the entries by name and check the start types.
    let by_name: std::collections::BTreeMap<_, _> = rel
        .applications
        .iter()
        .map(|a| (a.name.as_str().to_string(), a))
        .collect();
    assert!(matches!(
        by_name["sasl"].start_type,
        erly_release::ApplicationStartType::Transient
    ));
    assert!(matches!(
        by_name["other_app"].start_type,
        erly_release::ApplicationStartType::Load
    ));
    assert_eq!(by_name["my_app"].included_apps.len(), 1);
}
