// Real-fixture end-to-end test: parse the Dbgi chunk of test_simple.beam
// through erly-beam-format -> erly-etf Term -> erly-erl-ast parse_forms.
//
// Fixture provenance:
//   crates/erly-symbols/tests/fixtures/test_simple.beam
//   Source: test_simple.erl compiled against OTP 27 (fixture originally sourced from a sibling Rust/BEAM analyser)
//   Compiled by OTP 9.0.4 (Erlang/OTP 27) from test_simple.erl
//
// This test exercises the full pipeline from raw BEAM bytes to a typed
// Module value.  It is the canonical smoke test for the parser against
// real compiler output.

use erly_beam::{DebugInfo, ParsedBeam};
use erly_syntax::erl_ast::{BinOpKind, Expr, Form, parse_forms, print_module};

// Path is relative to this file (crates/erly-erl-ast/tests/).
// The fixture lives two levels up, then into erly-symbols/tests/fixtures/.
const BEAM: &[u8] = include_bytes!("../../../erly-symbols/tests/fixtures/test_simple.beam");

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

    // --- 4. Parse through erly-erl-ast. ---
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

    // The committed test_simple.erl source defines exactly two
    // user-visible functions: hello/0 (returns the atom `world`) and
    // add/2 (returns A + B). OTP also auto-generates module_info/0
    // and module_info/1 stubs in every compiled BEAM, so the total
    // function-form count is 4.
    let functions: Vec<(&erly_symbols::Atom, u32, usize)> = module
        .forms
        .iter()
        .filter_map(|f| match f {
            Form::Function {
                name,
                arity,
                clauses,
                ..
            } => Some((name, *arity, clauses.len())),
            _ => None,
        })
        .collect();
    assert!(
        functions
            .iter()
            .any(|(n, a, _)| n.as_str() == "hello" && *a == 0),
        "expected `hello/0` in parsed forms, got: {functions:?}"
    );
    let add = functions
        .iter()
        .find(|(n, a, _)| n.as_str() == "add" && *a == 2)
        .copied()
        .expect("expected `add/2` in parsed forms");
    assert_eq!(
        add.2, 1,
        "add/2 should have exactly one clause in test_simple.erl"
    );

    // Reach into add/2's first clause: head should bind two variables,
    // there are no guards, and the body is a single `A + B` BinOp::Add.
    let add_clause = match module.forms.iter().find_map(|f| match f {
        Form::Function { name, clauses, .. } if name.as_str() == "add" => Some(clauses),
        _ => None,
    }) {
        Some(cs) => &cs[0],
        None => panic!("add/2 not found"),
    };
    assert_eq!(add_clause.patterns.len(), 2, "add/2 head: A, B");
    assert!(
        matches!(&add_clause.patterns[0], Expr::Var { .. }),
        "add/2 first parameter should be a Var, got {:?}",
        add_clause.patterns[0]
    );
    assert!(
        add_clause.guards.is_empty(),
        "add/2 has no when-guards in the source"
    );
    assert_eq!(add_clause.body.len(), 1, "add/2 body is a single expr");
    let plus = match &add_clause.body[0] {
        Expr::BinOp {
            op: BinOpKind::Add,
            left,
            right,
            ..
        } => (left.as_ref(), right.as_ref()),
        other => panic!("expected `A + B` BinOp::Add, got {other:?}"),
    };
    assert!(matches!(plus.0, Expr::Var { .. }) && matches!(plus.1, Expr::Var { .. }));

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
    // The printer should also emit signatures and bodies for both
    // user-visible functions.
    assert!(printed.contains("hello"), "printed output missing `hello`");
    assert!(printed.contains("add"), "printed output missing `add`");
}

// Cross-toolchain fixture: Gleam-compiled BEAM with erl_abstract_code Dbgi.
//
// Gleam compiles to Erlang source, which then goes through the Erlang
// compiler. The resulting BEAM's Dbgi chunk is `erl_abstract_code`-shaped
// just like a hand-written Erlang module. This test validates that our
// parser handles Gleam-emitted Erlang abstract code end-to-end.
//
// Fixture provenance:
//   crates/erly-symbols/tests/fixtures/cross_lang_calls_gleam.beam
//   Compiled by the Erlang compiler from Gleam-emitted Erlang source.
const GLEAM_BEAM: &[u8] =
    include_bytes!("../../../erly-symbols/tests/fixtures/cross_lang_calls_gleam.beam");

#[test]
fn gleam_compiled_beam_parses_to_module() {
    // --- 1. Parse the BEAM IFF container. ---
    let parsed = ParsedBeam::parse(GLEAM_BEAM)
        .expect("ParsedBeam::parse failed on cross_lang_calls_gleam.beam");

    // --- 2. Extract the Dbgi chunk. ---
    let dbgi = parsed
        .dbgi()
        .expect("cross_lang_calls_gleam.beam must have a Dbgi chunk")
        .expect("Dbgi chunk decode failed");

    // --- 3. Pull out the abstract_code Term. ---
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => {
            // Gleam compiles through the Erlang compiler: its Dbgi is
            // erl_abstract_code-shaped. If this fixture was compiled
            // differently, skip rather than panic.
            panic!(
                "expected DebugInfo::Erlang for Gleam-compiled BEAM, got {other:?}. \
                 Was the fixture compiled without +debug_info?"
            );
        }
    };

    // --- 4. Parse through erly-erl-ast. ---
    let module = parse_forms(abstract_code)
        .expect("parse_forms failed on cross_lang_calls_gleam.beam abstract_code");

    // --- 5. Structural assertions. ---
    // The module must have a name (any atom) and at least one form.
    assert!(
        !module.name.as_str().is_empty(),
        "Gleam module must have a non-empty name"
    );
    assert!(
        !module.forms.is_empty(),
        "Gleam module should have at least one form"
    );
    // At minimum, the form list must contain a -module attribute form.
    let has_module_form = module
        .forms
        .iter()
        .any(|f| matches!(f, Form::Module { .. }));
    assert!(
        has_module_form,
        "Gleam module must contain a Form::Module entry; name={}",
        module.name
    );

    // --- 6. Printer smoke test. ---
    let printed = print_module(&module);
    assert!(
        !printed.is_empty(),
        "print_module should produce non-empty output for Gleam module"
    );
    let expected_module_decl = format!("-module({}).", module.name);
    assert!(
        printed.contains(&expected_module_decl),
        "printed output should contain '{expected_module_decl}'"
    );
}
