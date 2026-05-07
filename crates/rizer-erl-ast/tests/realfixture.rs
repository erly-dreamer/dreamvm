// Real-fixture end-to-end test: parse the Dbgi chunk of test_simple.beam
// through rizer-beam-format -> rizer-etf Term -> rizer-erl-ast parse_forms.
//
// Fixture provenance:
//   crates/rizer-symbols/tests/fixtures/test_simple.beam
//   Source: diarizer/crates/diarizer-beam/tests/fixtures/test_simple.beam
//   Compiled by OTP 9.0.4 (Erlang/OTP 27) from test_simple.erl
//
// This test exercises the full pipeline from raw BEAM bytes to a typed
// Module value.  It is the canonical smoke test for the parser against
// real compiler output.

use rizer_beam_format::{DebugInfo, ParsedBeam};
use rizer_erl_ast::{Form, parse_forms, print_module};

// Path is relative to this file (crates/rizer-erl-ast/tests/).
// The fixture lives two levels up, then into rizer-symbols/tests/fixtures/.
const BEAM: &[u8] = include_bytes!("../../rizer-symbols/tests/fixtures/test_simple.beam");

#[test]
fn test_simple_beam_parses_to_module() {
    // --- 1. Parse the BEAM IFF container. ---
    let parsed = ParsedBeam::parse(BEAM).expect("ParsedBeam::parse failed on test_simple.beam");

    // --- 2. Extract the Dbgi chunk. ---
    let dbgi = parsed
        .dbgi()
        .expect("test_simple.beam must have a Dbgi chunk")
        .expect("Dbgi chunk decode failed");

    // --- 3. Pull out the abstract_code Term. ---
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!(
            "expected DebugInfo::Erlang, got {other:?}. \
             Was test_simple.beam compiled without +debug_info?"
        ),
    };

    // --- 4. Parse through rizer-erl-ast. ---
    let module =
        parse_forms(abstract_code).expect("parse_forms failed on test_simple.beam abstract_code");

    // --- 5. Structural assertions. ---

    // Module name must be test_simple (matching the .beam filename).
    assert_eq!(
        module.name.as_str(),
        "test_simple",
        "module name should be test_simple"
    );

    // At least one Form::Module entry must be present.
    let has_module_form = module
        .forms
        .iter()
        .any(|f| matches!(f, Form::Module { .. }));
    assert!(
        has_module_form,
        "parsed module must contain a Form::Module entry"
    );

    // At least one Form::Function must be present. OTP always emits
    // at least the auto-generated module_info/0 and module_info/1 stubs.
    let function_count = module
        .forms
        .iter()
        .filter(|f| matches!(f, Form::Function { .. }))
        .count();
    assert!(
        function_count >= 1,
        "expected at least one Form::Function (OTP emits module_info stubs), got 0"
    );

    // --- 6. Printer round-trip check. ---
    let printed = print_module(&module);
    assert!(
        !printed.is_empty(),
        "print_module should produce non-empty output"
    );
    assert!(
        printed.contains("-module(test_simple)."),
        "printed output should contain '-module(test_simple).', got:\n{printed}"
    );
}
