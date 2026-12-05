//! Real-fixture tests for erly-syntax's childspec extractor.
//!
//! Loads committed Core Erlang ETF fixtures from
//! `crates/xtask/oracles/core-erlang/outputs/`, decodes each into a
//! typed `Module` via `erly_syntax::core_erlang::from_term`, and asserts
//! per-fixture child-spec extraction properties.
//!
//! This crate inherits the erly-syntax core_erlang oracle: the
//! `Module` values are already validated against the OTP compiler's cerl
//! output, so no childspec-specific differential oracle is needed. The
//! fixtures added to the oracle inputs are:
//!
//! - `sup_map_form.erl` -- map-form specs with all fields explicit.
//! - `sup_tuple_form.erl` -- legacy 6-tuple specs with two children.
//! - `sup_simple_one_for_one.erl` -- simple_one_for_one with modules=>dynamic.
//! - `sup_partial.erl` -- one literal branch + one helper-built branch (Partial).

use erly_etf::Term;
use erly_symbols::Atom;
use erly_syntax::childspec::{
    ChildSpec, ChildType, Completeness, Modules, Resolved, RestartType, Shutdown, StartMfa,
    SupervisorChildSpecs, extract_child_specs,
};
use erly_syntax::core_erlang::{Module, from_term};

const ORACLE_OUTPUTS: &str = "crates/xtask/oracles/core-erlang/outputs";

fn workspace_root() -> std::path::PathBuf {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root not found")
        .to_path_buf()
}

fn load_etf_hex(name: &str) -> Option<Vec<u8>> {
    let path = workspace_root()
        .join(ORACLE_OUTPUTS)
        .join(format!("{name}.cmodule.etf.hex"));
    if !path.exists() {
        return None;
    }
    let hex = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let hex = hex.trim();
    Some(
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("invalid hex"))
            .collect(),
    )
}

fn load_module(name: &str) -> Option<Module> {
    let bytes = load_etf_hex(name)?;
    let term = erly_etf::decode_with_prefix(&bytes)
        .unwrap_or_else(|e| panic!("ETF decode failed for {name}: {e}"));
    Some(from_term(&term).unwrap_or_else(|e| panic!("from_term failed for {name}: {e}")))
}

fn start_mfa(module: &str, function: &str, arity: usize) -> Resolved<StartMfa> {
    Resolved::Known(StartMfa {
        module: Atom::known(module),
        function: Atom::known(function),
        arity,
    })
}

// ---------------------------------------------------------------------------
// sup_map_form: two children with all map-form fields explicit
// ---------------------------------------------------------------------------

#[test]
fn sup_map_form_finds_two_children() {
    let Some(module) = load_module("sup_map_form") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let result = extract_child_specs(&module);
    let specs = result.expect("expected Some(SupervisorChildSpecs)");
    assert_eq!(
        specs.children.len(),
        2,
        "expected 2 children, got {}: {:?}",
        specs.children.len(),
        specs.children
    );
    assert_eq!(specs.completeness, Completeness::Complete);
}

#[test]
fn sup_map_form_worker_a_fields() {
    let Some(module) = load_module("sup_map_form") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let worker_a = &specs.children[0];

    assert_eq!(
        worker_a.id,
        Resolved::Known(Term::Atom(Atom::known("worker_a")))
    );
    assert_eq!(worker_a.start, start_mfa("my_worker", "start_link", 0));
    assert_eq!(worker_a.restart, Resolved::Known(RestartType::Permanent));
    assert_eq!(worker_a.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
    assert_eq!(worker_a.child_type, Resolved::Known(ChildType::Worker));
    assert_eq!(
        worker_a.modules,
        Resolved::Known(Modules::List(vec![Atom::known("my_worker")]))
    );
    // `significant` is absent from the source: OTP default is false.
    assert_eq!(worker_a.significant, Resolved::Known(false));
}

#[test]
fn sup_map_form_worker_b_fields() {
    let Some(module) = load_module("sup_map_form") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let worker_b = &specs.children[1];

    assert_eq!(
        worker_b.id,
        Resolved::Known(Term::Atom(Atom::known("worker_b")))
    );
    assert_eq!(worker_b.start, start_mfa("other_worker", "start_link", 1));
    assert_eq!(worker_b.restart, Resolved::Known(RestartType::Transient));
    assert_eq!(worker_b.shutdown, Resolved::Known(Shutdown::BrutalKill));
    assert_eq!(worker_b.child_type, Resolved::Known(ChildType::Worker));
    assert_eq!(
        worker_b.modules,
        Resolved::Known(Modules::List(vec![Atom::known("other_worker")]))
    );
}

// ---------------------------------------------------------------------------
// sup_tuple_form: legacy 6-tuple child specs
// ---------------------------------------------------------------------------

#[test]
fn sup_tuple_form_finds_two_children() {
    let Some(module) = load_module("sup_tuple_form") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let specs = extract_child_specs(&module).expect("expected Some");
    assert_eq!(
        specs.children.len(),
        2,
        "expected 2 children, got {}",
        specs.children.len()
    );
    assert_eq!(specs.completeness, Completeness::Complete);
}

#[test]
fn sup_tuple_form_worker_a_fields() {
    let Some(module) = load_module("sup_tuple_form") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let worker_a = &specs.children[0];

    assert_eq!(
        worker_a.id,
        Resolved::Known(Term::Atom(Atom::known("worker_a")))
    );
    assert_eq!(worker_a.start, start_mfa("my_worker", "start_link", 0));
    assert_eq!(worker_a.restart, Resolved::Known(RestartType::Permanent));
    assert_eq!(worker_a.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
    assert_eq!(worker_a.child_type, Resolved::Known(ChildType::Worker));
    assert_eq!(
        worker_a.modules,
        Resolved::Known(Modules::List(vec![Atom::known("my_worker")]))
    );
}

#[test]
fn sup_tuple_form_worker_b_dynamic_modules() {
    let Some(module) = load_module("sup_tuple_form") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let worker_b = &specs.children[1];

    assert_eq!(
        worker_b.id,
        Resolved::Known(Term::Atom(Atom::known("worker_b")))
    );
    assert_eq!(worker_b.start, start_mfa("another_worker", "start_link", 1));
    assert_eq!(worker_b.restart, Resolved::Known(RestartType::Transient));
    assert_eq!(worker_b.shutdown, Resolved::Known(Shutdown::BrutalKill));
    assert_eq!(worker_b.child_type, Resolved::Known(ChildType::Worker));
    // `modules => dynamic` in the source: should resolve to Dynamic variant.
    assert_eq!(worker_b.modules, Resolved::Known(Modules::Dynamic));
    // Tuple form has no `significant` slot; OTP injects `false` during
    // tuple->map conversion (`supervisor.erl::check_childspec/2`).
    assert_eq!(worker_b.significant, Resolved::Known(false));
}

// ---------------------------------------------------------------------------
// sup_simple_one_for_one: one template child, modules => dynamic
// ---------------------------------------------------------------------------

#[test]
fn sup_simple_one_for_one_one_child() {
    let Some(module) = load_module("sup_simple_one_for_one") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let specs = extract_child_specs(&module).expect("expected Some");
    assert_eq!(specs.children.len(), 1, "expected 1 template child");
    assert_eq!(specs.completeness, Completeness::Complete);
}

#[test]
fn sup_simple_one_for_one_modules_dynamic() {
    let Some(module) = load_module("sup_simple_one_for_one") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let child = &specs.children[0];

    assert_eq!(
        child.id,
        Resolved::Known(Term::Atom(Atom::known("dynamic_child")))
    );
    assert_eq!(child.start, start_mfa("my_worker", "start_link", 0));
    // `modules => dynamic` explicitly set.
    assert_eq!(child.modules, Resolved::Known(Modules::Dynamic));
    // Omitted fields take OTP defaults.
    assert_eq!(child.restart, Resolved::Known(RestartType::Permanent));
    assert_eq!(child.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
    assert_eq!(child.child_type, Resolved::Known(ChildType::Worker));
}

// ---------------------------------------------------------------------------
// sup_partial: one literal branch + one helper-function branch
// ---------------------------------------------------------------------------

#[test]
fn sup_partial_finds_one_child_and_marks_partial() {
    let Some(module) = load_module("sup_partial") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let specs = extract_child_specs(&module).expect("expected Some");
    // Only the `static` branch contributes a resolved child spec.
    assert_eq!(
        specs.children.len(),
        1,
        "expected 1 child from static branch, got {}",
        specs.children.len()
    );
    // The `dynamic` branch uses a helper function -> Partial.
    assert!(
        matches!(specs.completeness, Completeness::Partial(_)),
        "expected Partial, got {:?}",
        specs.completeness
    );
}

#[test]
fn sup_partial_static_branch_child_fields() {
    let Some(module) = load_module("sup_partial") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let child = &specs.children[0];

    assert_eq!(
        child.id,
        Resolved::Known(Term::Atom(Atom::known("worker_a")))
    );
    assert_eq!(child.start, start_mfa("my_worker", "start_link", 0));
    // Optional fields absent in map form -> OTP defaults.
    assert_eq!(child.restart, Resolved::Known(RestartType::Permanent));
    assert_eq!(child.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
    assert_eq!(child.child_type, Resolved::Known(ChildType::Worker));
    // modules absent, start is known -> default [start_module]
    assert_eq!(
        child.modules,
        Resolved::Known(Modules::List(vec![Atom::known("my_worker")]))
    );
}

// ---------------------------------------------------------------------------
// Non-supervisor: existing fixtures should return None
// ---------------------------------------------------------------------------

#[test]
fn non_supervisor_returns_none() {
    // None of these general Core Erlang fixtures export supervisor-shaped
    // init/1. Verify that non-supervisor modules return None.
    for name in [
        "apply_refs",
        "arith",
        "binary",
        "case_expr",
        "funs",
        "map",
        "receive_block",
        "records",
        "try_catch",
    ] {
        let Some(module) = load_module(name) else {
            continue;
        };
        let result = extract_child_specs(&module);
        assert!(
            result.is_none(),
            "expected None for non-supervisor module {name}, got Some"
        );
    }
}

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// sup_seq_body: supervisor init/1 with a side-effect expression before the
// return -- the OTP compiler wraps the body in a c_seq node.
// ---------------------------------------------------------------------------

#[test]
fn sup_seq_body_finds_child() {
    let Some(module) = load_module("sup_seq_body") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    // The c_seq arm in analyse_with_env must recurse into the body so that
    // the let-chain continuation (with the supervisor return) is reached.
    let specs = extract_child_specs(&module)
        .expect("expected Some(SupervisorChildSpecs) -- seq-wrapped body should be visible");
    assert_eq!(
        specs.children.len(),
        1,
        "expected 1 child, got {}: {:?}",
        specs.children.len(),
        specs.children
    );
    assert_eq!(specs.completeness, Completeness::Complete);
}

#[test]
fn sup_seq_body_worker_a_fields() {
    let Some(module) = load_module("sup_seq_body") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let child = &specs.children[0];

    assert_eq!(
        child.id,
        Resolved::Known(Term::Atom(Atom::known("worker_a")))
    );
    assert_eq!(child.start, start_mfa("my_worker", "start_link", 0));
    assert_eq!(child.restart, Resolved::Known(RestartType::Permanent));
    assert_eq!(child.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
    assert_eq!(child.child_type, Resolved::Known(ChildType::Worker));
    assert_eq!(
        child.modules,
        Resolved::Known(Modules::List(vec![Atom::known("my_worker")]))
    );
    assert_eq!(child.significant, Resolved::Known(false));
}

// ---------------------------------------------------------------------------
// sup_partial_map_cerl: partial-Cerl Map arm (head resolved via let-env)
// ---------------------------------------------------------------------------
//
// A non-literal value (the `Shutdown` parameter) forces the spec map into a
// `Cerl::Map` node; the OTP compiler SSA-names the map via a `c_let`
// wrapper, so the cons-spine head is a `Cerl::Var` bound to the
// `Cerl::Map`. The extractor must env-resolve the head before matching to
// reach the partial-Cerl::Map arm and produce a ChildSpec with the literal
// fields Known and `shutdown=Unknown`.

#[test]
fn sup_partial_map_cerl_finds_one_partial_child() {
    let Some(module) = load_module("sup_partial_map_cerl") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let specs = extract_child_specs(&module).expect("expected Some");
    assert_eq!(
        specs.children.len(),
        1,
        "expected 1 partial child from the Cerl::Map arm, got {}: {:?}",
        specs.children.len(),
        specs.children
    );
    // The spec itself resolves; completeness stays Complete (the child list
    // is fully reachable; only one of its fields is Unknown).
    assert_eq!(specs.completeness, Completeness::Complete);
    let child = &specs.children[0];
    assert_eq!(
        child.id,
        Resolved::Known(Term::Atom(Atom::known("my_worker")))
    );
    assert_eq!(child.start, start_mfa("my_worker", "start_link", 0));
    assert_eq!(child.restart, Resolved::Known(RestartType::Permanent));
    // Shutdown is the dynamic parameter -> Unknown.
    assert_eq!(child.shutdown, Resolved::Unknown);
    assert_eq!(child.child_type, Resolved::Known(ChildType::Worker));
    assert_eq!(
        child.modules,
        Resolved::Known(Modules::List(vec![Atom::known("my_worker")]))
    );
}

// ---------------------------------------------------------------------------
// sup_partial_tuple_cerl: partial-Cerl Tuple(6) arm with element env-resolve
// ---------------------------------------------------------------------------
//
// The `Id` parameter forces the 6-tuple into a `Cerl::Tuple` node. The
// cons-spine head is the tuple itself (not always SSA'd via a separate
// let), and the first element is a `Cerl::Var` (`Id`) that must be
// env-resolved at the element level inside `extract_partial_tuple_cerl`.

#[test]
fn sup_partial_tuple_cerl_finds_one_partial_child() {
    let Some(module) = load_module("sup_partial_tuple_cerl") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let specs = extract_child_specs(&module).expect("expected Some");
    assert_eq!(
        specs.children.len(),
        1,
        "expected 1 partial child from the Cerl::Tuple(6) arm, got {}: {:?}",
        specs.children.len(),
        specs.children
    );
    let child = &specs.children[0];
    // Id is the dynamic parameter -> Unknown.
    assert_eq!(child.id, Resolved::Unknown);
    // Literal positional fields come through Known.
    assert_eq!(child.start, start_mfa("my_worker", "start_link", 0));
    assert_eq!(child.restart, Resolved::Known(RestartType::Permanent));
    assert_eq!(child.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
    assert_eq!(child.child_type, Resolved::Known(ChildType::Worker));
    assert_eq!(
        child.modules,
        Resolved::Known(Modules::List(vec![Atom::known("my_worker")]))
    );
}

// ---------------------------------------------------------------------------
// Coverage gate: every supervisor fixture loads and extracts without panic
// ---------------------------------------------------------------------------

#[test]
fn all_supervisor_fixtures_load_without_panic() {
    for name in [
        "sup_map_form",
        "sup_tuple_form",
        "sup_simple_one_for_one",
        "sup_partial",
        "sup_supervisor_child",
        "sup_mixed_literal_dynamic",
        "sup_seq_body",
        "sup_partial_map_cerl",
        "sup_partial_tuple_cerl",
    ] {
        let Some(module) = load_module(name) else {
            continue;
        };
        let result = extract_child_specs(&module);
        assert!(
            result.is_some(),
            "expected Some for supervisor fixture {name}"
        );
    }
}

// ---------------------------------------------------------------------------
// OTP defaults: map form with omitted optional fields
// ---------------------------------------------------------------------------

#[test]
fn map_form_defaults_restart_is_permanent() {
    // sup_partial's static branch has a child with only `id` and `start`.
    let Some(module) = load_module("sup_partial") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let child = &specs.children[0];
    // restart omitted -> Known(Permanent) per OTP default.
    assert_eq!(child.restart, Resolved::Known(RestartType::Permanent));
}

#[test]
fn map_form_defaults_shutdown_is_5000_for_worker() {
    let Some(module) = load_module("sup_partial") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let child = &specs.children[0];
    // shutdown omitted, type=worker (default) -> Known(Timeout(5000)).
    assert_eq!(child.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
}

#[test]
fn map_form_defaults_type_is_worker() {
    let Some(module) = load_module("sup_partial") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let child = &specs.children[0];
    // type omitted -> Known(Worker) per OTP default.
    assert_eq!(child.child_type, Resolved::Known(ChildType::Worker));
}

// ---------------------------------------------------------------------------
// sup_supervisor_child: shutdown defaults by child type
// ---------------------------------------------------------------------------

#[test]
fn supervisor_child_shutdown_defaults_to_infinity() {
    let Some(module) = load_module("sup_supervisor_child") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let specs = extract_child_specs(&module).expect("expected Some");
    assert_eq!(
        specs.children.len(),
        2,
        "expected 2 children, got {}",
        specs.children.len()
    );
    let child_a = &specs.children[0];
    // type => supervisor, shutdown omitted -> OTP default: infinity.
    assert_eq!(child_a.child_type, Resolved::Known(ChildType::Supervisor));
    assert_eq!(child_a.shutdown, Resolved::Known(Shutdown::Infinity));
}

#[test]
fn worker_child_shutdown_defaults_to_5000() {
    let Some(module) = load_module("sup_supervisor_child") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let child_b = &specs.children[1];
    // type omitted (defaults to worker), shutdown omitted -> OTP default: 5000.
    assert_eq!(child_b.child_type, Resolved::Known(ChildType::Worker));
    assert_eq!(child_b.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
}

// ---------------------------------------------------------------------------
// gen_server_tuple_state: must return None, not Some
// ---------------------------------------------------------------------------

#[test]
fn gen_server_tuple_state_returns_none() {
    // A gen_server returning {ok, {self(), make_ref()}} must NOT be identified
    // as a supervisor. The inner {Pid, Ref} 2-tuple has a non-list second
    // element; the shape check must reject it and return None.
    let Some(module) = load_module("gen_server_tuple_state") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let result = extract_child_specs(&module);
    assert!(
        result.is_none(),
        "gen_server_tuple_state should return None, got Some({result:?})"
    );
}

// ---------------------------------------------------------------------------
// sup_mixed_literal_dynamic: Cons-spine sibling extraction
// ---------------------------------------------------------------------------

#[test]
fn sup_mixed_literal_dynamic_extracts_literal_siblings() {
    // A child list with 2 literal specs + 1 dynamic (variable) element.
    // The extractor must yield both literal ChildSpecs and mark Partial.
    let Some(module) = load_module("sup_mixed_literal_dynamic") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let specs = extract_child_specs(&module).expect("expected Some");
    assert_eq!(
        specs.children.len(),
        2,
        "expected 2 literal siblings extracted, got {}: {:?}",
        specs.children.len(),
        specs.children
    );
    assert!(
        matches!(specs.completeness, Completeness::Partial(_)),
        "expected Partial (dynamic element), got {:?}",
        specs.completeness
    );
}

#[test]
fn sup_mixed_literal_dynamic_worker_a_fields() {
    let Some(module) = load_module("sup_mixed_literal_dynamic") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let worker_a = &specs.children[0];
    assert_eq!(
        worker_a.id,
        Resolved::Known(Term::Atom(Atom::known("worker_a")))
    );
    assert_eq!(worker_a.start, start_mfa("my_worker", "start_link", 0));
    assert_eq!(worker_a.restart, Resolved::Known(RestartType::Permanent));
    assert_eq!(worker_a.shutdown, Resolved::Known(Shutdown::Timeout(5000)));
    assert_eq!(worker_a.child_type, Resolved::Known(ChildType::Worker));
    assert_eq!(
        worker_a.modules,
        Resolved::Known(Modules::List(vec![Atom::known("my_worker")]))
    );
}

#[test]
fn sup_mixed_literal_dynamic_worker_b_fields() {
    let Some(module) = load_module("sup_mixed_literal_dynamic") else {
        return;
    };
    let specs = extract_child_specs(&module).expect("Some");
    let worker_b = &specs.children[1];
    assert_eq!(
        worker_b.id,
        Resolved::Known(Term::Atom(Atom::known("worker_b")))
    );
    assert_eq!(worker_b.start, start_mfa("other_worker", "start_link", 1));
    assert_eq!(worker_b.restart, Resolved::Known(RestartType::Transient));
    assert_eq!(worker_b.shutdown, Resolved::Known(Shutdown::BrutalKill));
    assert_eq!(worker_b.child_type, Resolved::Known(ChildType::Worker));
    assert_eq!(
        worker_b.modules,
        Resolved::Known(Modules::List(vec![Atom::known("other_worker")]))
    );
}

// ---------------------------------------------------------------------------
// sup_significant: three children covering significant => true,
// significant => false, and significant absent (OTP default false).
// ---------------------------------------------------------------------------

#[test]
fn sup_significant_three_children_resolved() {
    let Some(module) = load_module("sup_significant") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let specs = extract_child_specs(&module).expect("expected Some");
    assert_eq!(specs.children.len(), 3);
    assert_eq!(specs.completeness, Completeness::Complete);

    let sig_true = &specs.children[0];
    assert_eq!(
        sig_true.id,
        Resolved::Known(Term::Atom(Atom::known("sig_true")))
    );
    assert_eq!(sig_true.significant, Resolved::Known(true));

    let sig_false = &specs.children[1];
    assert_eq!(
        sig_false.id,
        Resolved::Known(Term::Atom(Atom::known("sig_false")))
    );
    assert_eq!(sig_false.significant, Resolved::Known(false));

    let sig_default = &specs.children[2];
    assert_eq!(
        sig_default.id,
        Resolved::Known(Term::Atom(Atom::known("sig_default")))
    );
    // Absent `significant` key takes the OTP default of `false`.
    assert_eq!(sig_default.significant, Resolved::Known(false));
}

// ---------------------------------------------------------------------------
// Verify that the `SupervisorChildSpecs` type implements Debug and Clone.
#[test]
fn types_implement_debug_and_clone() {
    let spec = ChildSpec {
        id: Resolved::Known(Term::Atom(Atom::known("test"))),
        start: start_mfa("mod", "start_link", 0),
        restart: Resolved::Known(RestartType::Permanent),
        shutdown: Resolved::Known(Shutdown::Timeout(5000)),
        child_type: Resolved::Known(ChildType::Worker),
        modules: Resolved::Known(Modules::List(vec![Atom::known("mod")])),
        significant: Resolved::Known(false),
    };
    let container = SupervisorChildSpecs {
        children: vec![spec.clone()],
        completeness: Completeness::Complete,
    };
    let _ = format!("{container:?}");
    let cloned = container.clone();
    assert_eq!(cloned.children.len(), 1);
}
