// Real-fixture end-to-end tests for rizer-behaviours.
//
// Each test loads a committed .beam file from tests/fixtures/ via the
// rizer-beam-format -> rizer-erl-ast chain, then runs the rizer-behaviours
// entry points against the resulting Module value.
//
// Fixture provenance:
//   gen_server.beam           -- copied from OTP stdlib ebin by gen-behaviours-fixtures.
//                                NOTE: the full gen_server.beam (OTP 28) contains a
//                                `fun Mod:handle_call/3` expression (variable-module fun
//                                reference) in the internal server_data record constructor.
//                                rizer-erl-ast does not yet handle Expr::LocalFun with a
//                                variable module (module field is Option<Atom>, not an
//                                expression). This fixture is included for completeness and
//                                tested via the debug_gen_server_parse test below, but
//                                surface-extraction and validation tests use the stripped
//                                gen_server_callbacks.beam instead.
//   gen_server_callbacks.beam -- compiled from tests/fixtures/sources/gen_server_callbacks.erl.
//                                Declares the same 9 callbacks and optional set as OTP 28
//                                gen_server.erl but without the internal implementation that
//                                triggers the rizer-erl-ast limitation.
//   supervisor.beam           -- copied from OTP stdlib ebin by gen-behaviours-fixtures
//   minimal_gen_server.beam   -- compiled from tests/fixtures/sources/
//   incomplete_gen_server.beam -- compiled from tests/fixtures/sources/

use rizer_beam_format::{DebugInfo, ParsedBeam};
use rizer_behaviours::{FunRef, discover_behaviours, extract_callback_surface, validate};
use rizer_erl_ast::{parse_form, parse_forms};
use rizer_etf::Term;

// Path resolution: tests live in tests/, fixtures are tests/fixtures/.
// gen_server.beam is kept for the debug test; surface tests use gen_server_callbacks.beam.
#[allow(dead_code)]
const GEN_SERVER_BEAM: &[u8] = include_bytes!("fixtures/gen_server.beam");
const GEN_SERVER_CALLBACKS_BEAM: &[u8] = include_bytes!("fixtures/gen_server_callbacks.beam");
const SUPERVISOR_BEAM: &[u8] = include_bytes!("fixtures/supervisor.beam");
const MINIMAL_GEN_SERVER_BEAM: &[u8] = include_bytes!("fixtures/minimal_gen_server.beam");
const INCOMPLETE_GEN_SERVER_BEAM: &[u8] = include_bytes!("fixtures/incomplete_gen_server.beam");

/// Helper: load a .beam file through ParsedBeam -> Dbgi -> parse_forms.
fn load_module(bytes: &[u8], name: &str) -> rizer_erl_ast::Module {
    let parsed = ParsedBeam::parse(bytes)
        .unwrap_or_else(|e| panic!("ParsedBeam::parse failed for {name}: {e}"));
    // dbgi() returns Option<Result<DebugInfo, BeamError>>:
    // None  => no Dbgi chunk present (compiled without +debug_info).
    // Some(Err) => chunk present but decode failed.
    let dbgi = parsed
        .dbgi()
        .unwrap_or_else(|| {
            panic!("{name}.beam: no Dbgi chunk; was it compiled without +debug_info?")
        })
        .unwrap_or_else(|e| panic!("{name}.beam: Dbgi decode error: {e}"));
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!(
            "{name}.beam: expected DebugInfo::Erlang, got {other:?}. \
             Was it compiled without +debug_info?"
        ),
    };
    parse_forms(abstract_code).unwrap_or_else(|e| panic!("parse_forms failed for {name}: {e}"))
}

// ----------------------------------------------------------------
// gen_server surface extraction
//
// Tests use gen_server_callbacks.beam (compiled from
// tests/fixtures/sources/gen_server_callbacks.erl) rather than the
// OTP-installed gen_server.beam. Both carry the same 9 callbacks and
// 6-entry optional set (OTP 28). The full gen_server.beam is not
// parseable by rizer-erl-ast because it contains `fun Mod:handle_call/3`
// expressions (variable-module external fun references) which require
// `Expr::LocalFun.module` to be an `Option<Box<Expr>>` rather than
// `Option<Atom>` -- a rizer-erl-ast design gap, not a rizer-behaviours
// gap. See the debug_gen_server_forms_parse_individually test below.
// ----------------------------------------------------------------

#[test]
fn gen_server_surface_callback_count() {
    let m = load_module(GEN_SERVER_CALLBACKS_BEAM, "gen_server_callbacks");
    let surface = extract_callback_surface(&m);
    assert_eq!(
        surface.behaviour.as_str(),
        "gen_server_callbacks",
        "surface behaviour name should match module name"
    );
    // OTP 28 gen_server declares 9 callbacks:
    //   init/1, handle_call/3, handle_cast/2, handle_info/2,
    //   handle_continue/2, terminate/2, code_change/3,
    //   format_status/1, format_status/2
    assert_eq!(
        surface.callbacks.len(),
        9,
        "gen_server should declare 9 callbacks in OTP 28"
    );
}

#[test]
fn gen_server_required_callbacks() {
    let m = load_module(GEN_SERVER_CALLBACKS_BEAM, "gen_server_callbacks");
    let surface = extract_callback_surface(&m);

    let optional_names: Vec<&str> = surface.optional.iter().map(|fr| fr.name.as_str()).collect();

    // Required (not in optional set): init/1, handle_call/3, handle_cast/2
    let required_callbacks: Vec<_> = surface
        .callbacks
        .iter()
        .filter(|cb| !optional_names.contains(&cb.name.as_str()))
        .collect();

    let required_names: Vec<&str> = required_callbacks
        .iter()
        .map(|cb| cb.name.as_str())
        .collect();

    assert!(
        required_names.contains(&"init"),
        "init should be required; required={required_names:?}"
    );
    assert!(
        required_names.contains(&"handle_call"),
        "handle_call should be required; required={required_names:?}"
    );
    assert!(
        required_names.contains(&"handle_cast"),
        "handle_cast should be required; required={required_names:?}"
    );
}

#[test]
fn gen_server_optional_callbacks() {
    let m = load_module(GEN_SERVER_CALLBACKS_BEAM, "gen_server_callbacks");
    let surface = extract_callback_surface(&m);

    let opt_names: Vec<&str> = surface.optional.iter().map(|fr| fr.name.as_str()).collect();

    // Optional in OTP 28: handle_info/2, terminate/2, code_change/3,
    //                     format_status/1, format_status/2, handle_continue/2
    for expected in &[
        "handle_info",
        "terminate",
        "code_change",
        "format_status",
        "handle_continue",
    ] {
        assert!(
            opt_names.contains(expected),
            "{expected} should be optional; optional={opt_names:?}"
        );
    }
}

// ----------------------------------------------------------------
// supervisor surface extraction
// ----------------------------------------------------------------

#[test]
fn supervisor_sole_callback_is_init() {
    let m = load_module(SUPERVISOR_BEAM, "supervisor");
    let surface = extract_callback_surface(&m);
    assert_eq!(
        surface.behaviour.as_str(),
        "supervisor",
        "surface behaviour name should be supervisor"
    );
    assert_eq!(
        surface.callbacks.len(),
        1,
        "supervisor should declare exactly one callback"
    );
    assert_eq!(surface.callbacks[0].name.as_str(), "init");
    assert_eq!(surface.callbacks[0].arity, 1);
    assert!(
        surface.optional.is_empty(),
        "supervisor has no optional callbacks"
    );
}

// ----------------------------------------------------------------
// minimal_gen_server validation
// ----------------------------------------------------------------

#[test]
fn minimal_gen_server_is_complete() {
    let gen_server_m = load_module(GEN_SERVER_CALLBACKS_BEAM, "gen_server_callbacks");
    let surface = extract_callback_surface(&gen_server_m);

    let impl_m = load_module(MINIMAL_GEN_SERVER_BEAM, "minimal_gen_server");
    let validation = validate(&impl_m, &surface);

    assert!(
        validation.is_complete(),
        "minimal_gen_server exports all required callbacks; missing={:?}",
        validation.missing_required
    );
    assert!(
        validation.missing_required.is_empty(),
        "no required callbacks missing"
    );
}

#[test]
fn minimal_gen_server_present_required() {
    let gen_server_m = load_module(GEN_SERVER_CALLBACKS_BEAM, "gen_server_callbacks");
    let surface = extract_callback_surface(&gen_server_m);

    let impl_m = load_module(MINIMAL_GEN_SERVER_BEAM, "minimal_gen_server");
    let validation = validate(&impl_m, &surface);

    // minimal_gen_server exports init/1, handle_call/3, handle_cast/2.
    let present_names: Vec<&str> = validation
        .present_required
        .iter()
        .map(|fr| fr.name.as_str())
        .collect();
    for name in &["init", "handle_call", "handle_cast"] {
        assert!(
            present_names.contains(name),
            "{name} should be in present_required; present={present_names:?}"
        );
    }
}

#[test]
fn minimal_gen_server_behaviour_declared() {
    let impl_m = load_module(MINIMAL_GEN_SERVER_BEAM, "minimal_gen_server");
    let behaviours = discover_behaviours(&impl_m);
    assert_eq!(behaviours.len(), 1);
    assert_eq!(behaviours[0].name.as_str(), "gen_server");
}

// ----------------------------------------------------------------
// incomplete_gen_server validation
// ----------------------------------------------------------------

#[test]
fn incomplete_gen_server_is_not_complete() {
    let gen_server_m = load_module(GEN_SERVER_CALLBACKS_BEAM, "gen_server_callbacks");
    let surface = extract_callback_surface(&gen_server_m);

    let impl_m = load_module(INCOMPLETE_GEN_SERVER_BEAM, "incomplete_gen_server");
    let validation = validate(&impl_m, &surface);

    assert!(
        !validation.is_complete(),
        "incomplete_gen_server is missing init/1; should not be complete"
    );
}

#[test]
fn incomplete_gen_server_missing_init() {
    let gen_server_m = load_module(GEN_SERVER_CALLBACKS_BEAM, "gen_server_callbacks");
    let surface = extract_callback_surface(&gen_server_m);

    let impl_m = load_module(INCOMPLETE_GEN_SERVER_BEAM, "incomplete_gen_server");
    let validation = validate(&impl_m, &surface);

    let missing = FunRef {
        name: "init".parse().expect("valid atom"),
        arity: 1,
    };
    assert!(
        validation.missing_required.contains(&missing),
        "init/1 should be in missing_required; missing={:?}",
        validation.missing_required
    );
}

// Debug helper: parse each form in gen_server.beam individually to find
// which one fails. This test is left here to help diagnose parse failures
// if rizer-erl-ast is updated to handle new OTP constructs.
#[test]
#[ignore = "debug helper; not part of normal test suite"]
fn debug_gen_server_forms_parse_individually() {
    let parsed =
        ParsedBeam::parse(GEN_SERVER_BEAM).expect("ParsedBeam::parse failed on gen_server.beam");
    let dbgi = parsed
        .dbgi()
        .expect("no Dbgi chunk")
        .expect("Dbgi decode error");
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!("expected DebugInfo::Erlang, got {other:?}"),
    };
    let forms_list = match abstract_code {
        Term::List { elements, .. } => elements,
        other => panic!("expected List, got {other:?}"),
    };
    for (i, form) in forms_list.into_iter().enumerate() {
        match parse_form(form.clone()) {
            Ok(_) => {}
            Err(e) => {
                panic!("Form {i} failed: {e} -- form: {form:?}");
            }
        }
    }
}
