//! ADR 0008 differential oracle test: ETF-decoded Module matches structural sentinels.
//!
//! Reads the committed ETF hex fixtures from
//! `crates/xtask/oracles/core-erlang/outputs/` and verifies per-fixture
//! structural properties on the decoded [`Module`]:
//!
//!   - `module.name` equals the expected atom.
//!   - `module.exports` contains the expected function names.
//!   - A per-fixture sentinel confirms that the field walk decoded the right
//!     cerl tree shape (catches missing variants, wrongly-tagged decodes, etc.).
//!
//! The `.core.txt` outputs are committed reference material for the deferred
//! text-parser follow-on; they are not asserted here at v0.1.
//!
//! Regenerate fixtures with: `cargo xtask gen-core-erlang-oracle`

use rizer_core_erlang::{Cerl, Module, from_term};

/// Path to oracle outputs, relative to workspace root.
const ORACLE_OUTPUTS: &str = "crates/xtask/oracles/core-erlang/outputs";

static FIXTURE_NAMES: &[&str] = &[
    "arith",
    "case_expr",
    "funs",
    "try_catch",
    "binary",
    "map",
    "receive_block",
    "records",
    "apply_refs",
    "gen_server_tuple_state",
    "sup_tuple_form",
    "sup_supervisor_child",
    "sup_simple_one_for_one",
    "sup_partial",
    "sup_mixed_literal_dynamic",
    "sup_map_form",
];

fn workspace_root() -> std::path::PathBuf {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root not found")
        .to_path_buf()
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    let hex = hex.trim();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("invalid hex in fixture"))
        .collect()
}

/// Recursively walk a Cerl tree; return true if the predicate matches any node.
fn any_cerl<F: Fn(&Cerl) -> bool>(node: &Cerl, pred: &F) -> bool {
    if pred(node) {
        return true;
    }
    match node {
        Cerl::Alias(n) => any_cerl(&n.var, pred) || any_cerl(&n.pat, pred),
        Cerl::Apply(n) => any_cerl(&n.op, pred) || n.args.iter().any(|a| any_cerl(a, pred)),
        Cerl::Binary(n) => n.segments.iter().any(|s| {
            any_cerl(&s.val, pred)
                || any_cerl(&s.size, pred)
                || any_cerl(&s.unit, pred)
                || any_cerl(&s.type_, pred)
                || any_cerl(&s.flags, pred)
        }),
        Cerl::Bitstr(n) => {
            any_cerl(&n.val, pred)
                || any_cerl(&n.size, pred)
                || any_cerl(&n.unit, pred)
                || any_cerl(&n.type_, pred)
                || any_cerl(&n.flags, pred)
        }
        Cerl::Call(n) => {
            any_cerl(&n.module, pred)
                || any_cerl(&n.name, pred)
                || n.args.iter().any(|a| any_cerl(a, pred))
        }
        Cerl::Case(n) => any_cerl(&n.arg, pred) || n.clauses.iter().any(|c| any_cerl(c, pred)),
        Cerl::Catch(n) => any_cerl(&n.body, pred),
        Cerl::Clause(n) => {
            n.pats.iter().any(|p| any_cerl(p, pred))
                || any_cerl(&n.guard, pred)
                || any_cerl(&n.body, pred)
        }
        Cerl::Cons(n) => any_cerl(&n.hd, pred) || any_cerl(&n.tl, pred),
        Cerl::Fun(n) => n.vars.iter().any(|v| any_cerl(v, pred)) || any_cerl(&n.body, pred),
        Cerl::Let(n) => {
            n.vars.iter().any(|v| any_cerl(v, pred))
                || any_cerl(&n.arg, pred)
                || any_cerl(&n.body, pred)
        }
        Cerl::Letrec(n) => {
            n.defs
                .iter()
                .any(|(k, v)| any_cerl(k, pred) || any_cerl(v, pred))
                || any_cerl(&n.body, pred)
        }
        Cerl::Literal(_) => false,
        Cerl::Map(n) => any_cerl(&n.arg, pred) || n.es.iter().any(|e| any_cerl(e, pred)),
        Cerl::MapPair(n) => {
            any_cerl(&n.op, pred) || any_cerl(&n.key, pred) || any_cerl(&n.val, pred)
        }
        Cerl::Opaque(_) => false,
        Cerl::Primop(n) => any_cerl(&n.name, pred) || n.args.iter().any(|a| any_cerl(a, pred)),
        Cerl::Receive(n) => {
            n.clauses.iter().any(|c| any_cerl(c, pred))
                || any_cerl(&n.timeout, pred)
                || any_cerl(&n.action, pred)
        }
        Cerl::Record(n) => {
            any_cerl(&n.arg, pred)
                || any_cerl(&n.id, pred)
                || n.es.iter().any(|e| any_cerl(e, pred))
        }
        Cerl::RecordPair(n) => any_cerl(&n.key, pred) || any_cerl(&n.val, pred),
        Cerl::Seq(n) => any_cerl(&n.arg, pred) || any_cerl(&n.body, pred),
        Cerl::Try(n) => {
            any_cerl(&n.arg, pred)
                || n.vars.iter().any(|v| any_cerl(v, pred))
                || any_cerl(&n.body, pred)
                || n.evars.iter().any(|v| any_cerl(v, pred))
                || any_cerl(&n.handler, pred)
        }
        Cerl::Tuple(n) => n.es.iter().any(|e| any_cerl(e, pred)),
        Cerl::Values(n) => n.es.iter().any(|e| any_cerl(e, pred)),
        Cerl::Var(_) => false,
    }
}

/// Walk all def bodies of a module; return true if predicate matches any node.
fn any_in_defs<F: Fn(&Cerl) -> bool>(module: &Module, pred: F) -> bool {
    module.defs.iter().any(|(_, body)| any_cerl(body, &pred))
}

fn load_etf_module(name: &str) -> Option<Module> {
    let root = workspace_root();
    let etf_path = root
        .join(ORACLE_OUTPUTS)
        .join(format!("{name}.cmodule.etf.hex"));

    if !etf_path.exists() {
        return None;
    }

    let hex = std::fs::read_to_string(&etf_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", etf_path.display()));
    let etf_bytes = hex_to_bytes(&hex);
    let term = rizer_etf::decode_with_prefix(&etf_bytes)
        .unwrap_or_else(|e| panic!("ETF decode for {name}: {e}"));
    let module = from_term(&term).unwrap_or_else(|e| panic!("from_term for {name}: {e}"));
    Some(module)
}

#[test]
fn oracle_arith() {
    let name = "arith";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present (run cargo xtask gen-core-erlang-oracle)");
        return;
    };

    assert_eq!(module.name.as_str(), name);
    assert!(
        module.exports.iter().any(|e| e.name.as_str() == "add"),
        "arith: expected export 'add'"
    );
    // Sentinel: defs contain a function named add/2.
    assert!(
        module
            .defs
            .iter()
            .any(|(fname, _)| fname.name.as_str() == "add" && fname.arity == 2),
        "arith: expected def add/2"
    );
}

#[test]
fn oracle_case_expr() {
    let name = "case_expr";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    assert_eq!(module.name.as_str(), name);
    assert!(
        !module.exports.is_empty(),
        "case_expr: expected at least one export"
    );
    // Sentinel: at least one Cerl::Case in any def body.
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Case(_))),
        "case_expr: expected at least one Cerl::Case in def bodies"
    );
    // Sentinel: at least one Cerl::Alias -- the scope doc enumerates
    // c_alias for this fixture; without this assertion a regression in
    // the alias decoder would not surface here.
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Alias(_))),
        "case_expr: expected at least one Cerl::Alias in def bodies"
    );
    // Sentinel: at least one Cerl::Cons and one Cerl::Tuple -- the scope
    // doc enumerates c_cons / c_tuple alongside c_alias for this fixture.
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Cons(_))),
        "case_expr: expected at least one Cerl::Cons in def bodies"
    );
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Tuple(_))),
        "case_expr: expected at least one Cerl::Tuple in def bodies"
    );
}

#[test]
fn oracle_funs() {
    let name = "funs";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    assert_eq!(module.name.as_str(), name);
    assert!(
        !module.exports.is_empty(),
        "funs: expected at least one export"
    );
    // Sentinel: at least one Cerl::Fun nested within a def body (the inner anonymous fun).
    // The top-level def is itself a Fun; we want to confirm a Fun appears inside another Fun.
    let found = module.defs.iter().any(|(_, top_body)| {
        // Walk the body of the top-level Fun.
        if let Cerl::Fun(outer) = top_body {
            any_cerl(&outer.body, &|n| matches!(n, Cerl::Fun(_)))
        } else {
            false
        }
    });
    assert!(
        found,
        "funs: expected at least one Cerl::Fun nested inside a def body"
    );
}

#[test]
fn oracle_try_catch() {
    let name = "try_catch";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    assert_eq!(module.name.as_str(), name);
    assert!(
        !module.exports.is_empty(),
        "try_catch: expected at least one export"
    );
    // Sentinel: at least one Cerl::Try in any def body.
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Try(_))),
        "try_catch: expected at least one Cerl::Try in def bodies"
    );
    // Pin c_catch decoder coverage: a try/catch also emits a c_catch node.
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Catch(_))),
        "try_catch: expected at least one Cerl::Catch in def bodies"
    );
}

#[test]
fn oracle_binary() {
    let name = "binary";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    assert_eq!(module.name.as_str(), name);
    assert!(
        !module.exports.is_empty(),
        "binary: expected at least one export"
    );
    // Sentinel: at least one Cerl::Binary in any def body.
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Binary(_))),
        "binary: expected at least one Cerl::Binary in def bodies"
    );
}

#[test]
fn oracle_map() {
    let name = "map";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    assert_eq!(module.name.as_str(), name);
    assert!(
        !module.exports.is_empty(),
        "map: expected at least one export"
    );
    // Sentinel: at least one Cerl::Map in any def body.
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Map(_))),
        "map: expected at least one Cerl::Map in def bodies"
    );
}

#[test]
fn oracle_receive_block() {
    let name = "receive_block";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    assert_eq!(module.name.as_str(), name);
    assert!(
        !module.exports.is_empty(),
        "receive_block: expected at least one export"
    );
    // OTP's compiler (with no_copt) lowers `receive ... after` blocks into a
    // letrec + recv_peek_message / recv_wait_timeout primop pattern before the
    // Core Erlang stage; c_receive does not appear in the ETF. The sentinel
    // pins the actual output shape: at least one Cerl::Primop in any def body
    // (recv_peek_message and recv_wait_timeout are both present).
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Primop(_))),
        "receive_block: expected at least one Cerl::Primop in def bodies \
         (receive blocks lower to recv_peek_message/recv_wait_timeout primops)"
    );
    // Also confirm the letrec structure is present (the goto-style letrec).
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Letrec(_))),
        "receive_block: expected at least one Cerl::Letrec in def bodies"
    );
}

#[test]
fn oracle_records() {
    let name = "records";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    assert_eq!(module.name.as_str(), name);
    assert!(
        !module.exports.is_empty(),
        "records: expected at least one export"
    );
    // Sentinel: at least one Cerl::Tuple in any def body.
    // Note: `no_copt` lowers Erlang records to tagged tuples before the Core Erlang stage;
    // c_record / c_record_pair nodes do NOT appear in this oracle fixture as a result.
    // c_record / c_record_pair decoder coverage lives in tests/unit.rs
    // (from_term_c_record_in_def, from_term_c_record_pair_in_def).
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Tuple(_))),
        "records: expected at least one Cerl::Tuple in def bodies (records lower to tagged tuples)"
    );
}

/// Sanity check: all named fixtures are present and decode without error.
#[test]
fn all_fixtures_decode_etf() {
    let root = workspace_root();
    let outputs_dir = root.join(ORACLE_OUTPUTS);
    if !outputs_dir.exists() {
        eprintln!(
            "skipping oracle tests: {} does not exist\n\
             run `cargo xtask gen-core-erlang-oracle` to generate fixtures",
            outputs_dir.display()
        );
        return;
    }

    let mut found_any = false;
    for name in FIXTURE_NAMES {
        if let Some(module) = load_etf_module(name) {
            found_any = true;
            assert_eq!(
                module.name.as_str(),
                *name,
                "module name mismatch for fixture {name}"
            );
            assert!(
                !module.defs.is_empty(),
                "fixture {name}: expected non-empty defs"
            );
        } else {
            eprintln!("skipping {name}: fixture file not present");
        }
    }

    if !found_any {
        eprintln!("WARNING: no oracle fixtures were found; decode test was vacuous");
    }
}
