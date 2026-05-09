//! Test the `from_source_bytes` entry point composed with rizer-erl-term.

use rizer_relup::{LowLevelInstruction, RelupError, from_source_bytes};

#[test]
fn parses_minimal_relup_source() {
    let src = r#"{"1.0",
 [{"0.9", "", [restart_new_emulator]}],
 [{"0.9", "", [restart_new_emulator]}]}.
"#;
    let relup = from_source_bytes(src.as_bytes()).expect("source parses");
    assert_eq!(relup.current_vsn.0, "1.0");
    assert_eq!(relup.upgrades.len(), 1);
    assert_eq!(relup.downgrades.len(), 1);
    assert_eq!(relup.upgrades[0].from_or_to.0, "0.9");
    assert!(matches!(
        relup.upgrades[0].instructions[0],
        LowLevelInstruction::RestartNewEmulator
    ));
}

#[test]
fn rejects_high_level_instruction_in_source() {
    // Hand-written relup with a high-level appup tag (build pipeline bug).
    let src = r#"{"1.0",
 [{"0.9", "", [{update, my_mod}]}],
 [{"0.9", "", [restart_new_emulator]}]}.
"#;
    let err = from_source_bytes(src.as_bytes()).unwrap_err();
    assert!(
        matches!(err, RelupError::HighLevelInstructionInRelup { .. }),
        "expected HighLevelInstructionInRelup, got {err:?}"
    );
}

#[test]
fn surfaces_lex_error_as_source_parse() {
    let src = b"{\"unterminated.\n";
    let err = from_source_bytes(src).unwrap_err();
    let detail = match &err {
        RelupError::SourceParse { detail } => detail.clone(),
        other => panic!("expected SourceParse, got {other:?}"),
    };
    assert!(
        detail.starts_with("parse error at "),
        "expected detail to start with 'parse error at ', got: {detail}"
    );
}

#[test]
fn rejects_binary_version_in_source() {
    // Binary at version position is not valid in relup (only string).
    let src = r#"{"1.0",
 [{<<"0.9">>, "", [restart_new_emulator]}],
 []}.
"#;
    let err = from_source_bytes(src.as_bytes()).unwrap_err();
    assert!(
        matches!(err, RelupError::MalformedVersion { .. }),
        "expected MalformedVersion, got {err:?}"
    );
}
