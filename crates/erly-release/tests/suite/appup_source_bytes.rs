//! Test the `from_source_bytes` entry point composed with the `erly_etf::consult` parser.
//!
//! Each test parses a hand-written `.appup` source-text input and asserts
//! the resulting `Appup` shape: version selectors, instruction variants,
//! and materialised defaults. This is the primary sweep validation that
//! `from_source_bytes` correctly composes the two layers (source-text
//! parse, then typed appup shape validation). ETF-decoded ingress of the
//! frozen fixture corpus is a separate suite (`appup_realfixture.rs`).

use erly_release::appup::{Appup, AppupError, Instruction, from_source_bytes};
use erly_symbols::Atom;

#[test]
fn parses_minimal_otp_style_appup() {
    // OTP's own kernel.appup-style restart-only entries.
    let src = r#"{"10.5",
 [{<<"^10\\.0$">>,[restart_new_emulator]}],
 [{<<"^10\\.0$">>,[restart_new_emulator]}]}.
"#;
    let appup = from_source_bytes(src.as_bytes()).expect("source parses");
    assert_eq!(appup.current_vsn.0, "10.5");
    assert_eq!(appup.upgrades.len(), 1);
    assert_eq!(appup.downgrades.len(), 1);
    assert!(matches!(
        appup.upgrades[0].instructions[0],
        Instruction::RestartNewEmulator
    ));
}

#[test]
fn parses_handcrafted_high_level_appup_source() {
    // A representative subset exercising load_module, update, and
    // add_application against the source-bytes path.
    let src = r#"{"2.0",
 [{"1.9", [{update, gen_server_mod},
           {load_module, helper_mod},
           {add_application, my_new_app}]}],
 [{"1.9", [{update, gen_server_mod},
           {load_module, helper_mod}]}]}.
"#;
    let appup: Appup = from_source_bytes(src.as_bytes()).expect("source parses");
    assert_eq!(appup.current_vsn.0, "2.0");
    assert_eq!(appup.upgrades.len(), 1);
    assert_eq!(appup.downgrades.len(), 1);

    // Upgrade entry: all three operations, in source order.
    let up0 = &appup.upgrades[0].instructions;
    assert_eq!(up0.len(), 3);
    let Instruction::Update(u) = &up0[0] else {
        panic!("expected Update, got {:?}", up0[0]);
    };
    assert_eq!(u.module, Atom::known("gen_server_mod"));
    let Instruction::LoadModule(l) = &up0[1] else {
        panic!("expected LoadModule, got {:?}", up0[1]);
    };
    assert_eq!(l.module, Atom::known("helper_mod"));
    let Instruction::AddApplication(a) = &up0[2] else {
        panic!("expected AddApplication, got {:?}", up0[2]);
    };
    assert_eq!(a.application, Atom::known("my_new_app"));

    // Downgrade entry: both operations.
    let dn0 = &appup.downgrades[0].instructions;
    assert_eq!(dn0.len(), 2);
    let Instruction::Update(u) = &dn0[0] else {
        panic!("expected Update, got {:?}", dn0[0]);
    };
    assert_eq!(u.module, Atom::known("gen_server_mod"));
    let Instruction::LoadModule(l) = &dn0[1] else {
        panic!("expected LoadModule, got {:?}", dn0[1]);
    };
    assert_eq!(l.module, Atom::known("helper_mod"));
}

#[test]
fn surfaces_term_lex_error_as_source_parse() {
    // Mismatched quote -- tokeniser-level error.
    let src = b"{\"unterminated string.\n";
    let err = from_source_bytes(src).unwrap_err();
    let source = match &err {
        AppupError::SourceParse { source } => source.clone(),
        other => panic!("expected SourceParse, got {other:?}"),
    };
    // The typed ParseError carries the source position directly, so
    // callers branch on `line` / `col` without string-parsing. Display
    // still renders as "parse error at L:C: kind".
    assert!(source.line >= 1, "expected 1-indexed line, got {source:?}");
    assert!(source.col >= 1, "expected 1-indexed col, got {source:?}");
    assert!(
        source.to_string().starts_with("parse error at "),
        "expected Display to start with 'parse error at ', got: {source}"
    );
}

#[test]
fn surfaces_post_term_appup_error_unchanged() {
    // Source parses cleanly but the term shape is not a valid appup.
    let src = b"foo.\n";
    let err = from_source_bytes(src).unwrap_err();
    assert!(
        matches!(err, AppupError::MalformedToplevel { .. }),
        "expected MalformedToplevel, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// from_source_bytes edge cases
// ---------------------------------------------------------------------------

#[test]
fn empty_input_surfaces_source_parse_error() {
    // Empty input has no term -- the parser should surface a parse error,
    // not panic or return a default.
    let err = from_source_bytes(b"").unwrap_err();
    assert!(
        matches!(err, AppupError::SourceParse { .. }),
        "expected SourceParse on empty input, got {err:?}"
    );
}

#[test]
fn trailing_content_after_term_surfaces_source_parse_error() {
    // `from_source_bytes` uses `erly_etf::consult::parse_term`, which rejects
    // input that has trailing tokens past the first well-formed term ending
    // in `.`. A second term sneaking in undetected would let a typo silently
    // disappear, so surface trailing content as a SourceParse error.
    let src = b"{\"1.0\", [], []}.\nfoo.\n";
    let err = from_source_bytes(src).unwrap_err();
    assert!(
        matches!(err, AppupError::SourceParse { .. }),
        "expected SourceParse on trailing content, got {err:?}"
    );
}

#[test]
fn whitespace_only_input_surfaces_source_parse_error() {
    // Whitespace (no term) should produce a parse error, not panic.
    let err = from_source_bytes(b"   \n\t\n").unwrap_err();
    assert!(
        matches!(err, AppupError::SourceParse { .. }),
        "expected SourceParse on whitespace-only input, got {err:?}"
    );
}
