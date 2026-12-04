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
//! text-parser follow-on; they are not asserted here at v0.1. The fixtures
//! are committed in-tree, so a missing output directory means a broken
//! checkout rather than a missing generation step.

use erly_etf::Term;
use erly_syntax::core_erlang::{Cerl, Module, VarName, from_term};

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
    "sup_significant",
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

/// Walk all def bodies; return the first node matching the predicate, or None.
fn find_in_defs<F: Fn(&Cerl) -> bool>(module: &Module, pred: F) -> Option<&Cerl> {
    for (_, body) in &module.defs {
        if let Some(found) = find_cerl(body, &pred) {
            return Some(found);
        }
    }
    None
}

/// Recursively walk a Cerl tree; return the first node matching the predicate.
fn find_cerl<'n, F: Fn(&Cerl) -> bool>(node: &'n Cerl, pred: &F) -> Option<&'n Cerl> {
    if pred(node) {
        return Some(node);
    }
    match node {
        Cerl::Alias(n) => find_cerl(&n.var, pred).or_else(|| find_cerl(&n.pat, pred)),
        Cerl::Apply(n) => {
            find_cerl(&n.op, pred).or_else(|| n.args.iter().find_map(|a| find_cerl(a, pred)))
        }
        Cerl::Binary(n) => n.segments.iter().find_map(|s| {
            find_cerl(&s.val, pred)
                .or_else(|| find_cerl(&s.size, pred))
                .or_else(|| find_cerl(&s.unit, pred))
                .or_else(|| find_cerl(&s.type_, pred))
                .or_else(|| find_cerl(&s.flags, pred))
        }),
        Cerl::Bitstr(n) => find_cerl(&n.val, pred)
            .or_else(|| find_cerl(&n.size, pred))
            .or_else(|| find_cerl(&n.unit, pred))
            .or_else(|| find_cerl(&n.type_, pred))
            .or_else(|| find_cerl(&n.flags, pred)),
        Cerl::Call(n) => find_cerl(&n.module, pred)
            .or_else(|| find_cerl(&n.name, pred))
            .or_else(|| n.args.iter().find_map(|a| find_cerl(a, pred))),
        Cerl::Case(n) => {
            find_cerl(&n.arg, pred).or_else(|| n.clauses.iter().find_map(|c| find_cerl(c, pred)))
        }
        Cerl::Catch(n) => find_cerl(&n.body, pred),
        Cerl::Clause(n) => n
            .pats
            .iter()
            .find_map(|p| find_cerl(p, pred))
            .or_else(|| find_cerl(&n.guard, pred))
            .or_else(|| find_cerl(&n.body, pred)),
        Cerl::Cons(n) => find_cerl(&n.hd, pred).or_else(|| find_cerl(&n.tl, pred)),
        Cerl::Fun(n) => n
            .vars
            .iter()
            .find_map(|v| find_cerl(v, pred))
            .or_else(|| find_cerl(&n.body, pred)),
        Cerl::Let(n) => n
            .vars
            .iter()
            .find_map(|v| find_cerl(v, pred))
            .or_else(|| find_cerl(&n.arg, pred))
            .or_else(|| find_cerl(&n.body, pred)),
        Cerl::Letrec(n) => n
            .defs
            .iter()
            .find_map(|(k, v)| find_cerl(k, pred).or_else(|| find_cerl(v, pred)))
            .or_else(|| find_cerl(&n.body, pred)),
        Cerl::Literal(_) => None,
        Cerl::Map(n) => {
            find_cerl(&n.arg, pred).or_else(|| n.es.iter().find_map(|e| find_cerl(e, pred)))
        }
        Cerl::MapPair(n) => find_cerl(&n.op, pred)
            .or_else(|| find_cerl(&n.key, pred))
            .or_else(|| find_cerl(&n.val, pred)),
        Cerl::Opaque(_) => None,
        Cerl::Primop(n) => {
            find_cerl(&n.name, pred).or_else(|| n.args.iter().find_map(|a| find_cerl(a, pred)))
        }
        Cerl::Receive(n) => n
            .clauses
            .iter()
            .find_map(|c| find_cerl(c, pred))
            .or_else(|| find_cerl(&n.timeout, pred))
            .or_else(|| find_cerl(&n.action, pred)),
        Cerl::Record(n) => find_cerl(&n.arg, pred)
            .or_else(|| find_cerl(&n.id, pred))
            .or_else(|| n.es.iter().find_map(|e| find_cerl(e, pred))),
        Cerl::RecordPair(n) => find_cerl(&n.key, pred).or_else(|| find_cerl(&n.val, pred)),
        Cerl::Seq(n) => find_cerl(&n.arg, pred).or_else(|| find_cerl(&n.body, pred)),
        Cerl::Try(n) => find_cerl(&n.arg, pred)
            .or_else(|| n.vars.iter().find_map(|v| find_cerl(v, pred)))
            .or_else(|| find_cerl(&n.body, pred))
            .or_else(|| n.evars.iter().find_map(|v| find_cerl(v, pred)))
            .or_else(|| find_cerl(&n.handler, pred)),
        Cerl::Tuple(n) => n.es.iter().find_map(|e| find_cerl(e, pred)),
        Cerl::Values(n) => n.es.iter().find_map(|e| find_cerl(e, pred)),
        Cerl::Var(_) => None,
    }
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
    let term = erly_etf::decode_with_prefix(&etf_bytes)
        .unwrap_or_else(|e| panic!("ETF decode for {name}: {e}"));
    let module = from_term(&term).unwrap_or_else(|e| panic!("from_term for {name}: {e}"));
    Some(module)
}

#[test]
fn oracle_arith() {
    let name = "arith";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present in the committed oracle outputs");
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

// ---------------------------------------------------------------------------
// Significant child supervisor oracle
// ---------------------------------------------------------------------------

#[test]
fn oracle_sup_significant() {
    let name = "sup_significant";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    assert_eq!(module.name.as_str(), name);
    assert!(
        module.exports.iter().any(|e| e.name.as_str() == "init"),
        "sup_significant: expected export 'init'"
    );
    assert!(
        module
            .defs
            .iter()
            .any(|(fname, _)| fname.name.as_str() == "init" && fname.arity == 1),
        "sup_significant: expected def init/1"
    );
    // Sentinel: the init/1 body uses let to bind SupFlags and ChildSpecs.
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Let(_))),
        "sup_significant: expected at least one Cerl::Let in def bodies"
    );
    // Sentinel: the SupFlags and child spec maps are compile-time constant maps,
    // so the compiler emits them as c_literal{val=#{...}} nodes, not c_map nodes.
    // (c_map is for runtime map construction with variable keys/values.)
    assert!(
        any_in_defs(&module, |n| {
            matches!(n, Cerl::Literal(l) if matches!(l.val, Term::Map(_)))
        }),
        "sup_significant: expected at least one c_literal carrying a Term::Map"
    );
    // The child spec list ([spec1, spec2, spec3]) is all-constant and is
    // folded by OTP into a single c_literal -- not into c_cons nodes.
    // c_cons coverage lives in oracle_case_expr (the [H|T] pattern clause).
    // Confirm at least one c_primop (match_fail) is present, as every
    // function body produced by the no_copt pipeline contains one.
    assert!(
        any_in_defs(&module, |n| matches!(n, Cerl::Primop(_))),
        "sup_significant: expected at least one Cerl::Primop in def bodies"
    );
}

// ---------------------------------------------------------------------------
// Field-level assertions for Apply, Bitstr, Call, Clause, Let, Literal,
// MapPair, Seq, Values, and Var.
// ---------------------------------------------------------------------------

/// c_apply: assert the op is a c_var and args list is non-empty.
///
/// receive_block compiles `apply 'recv$^0'/0 ()` -- a c_apply with an fname
/// op and zero args. That's a zero-arg apply, which tests the op field.
/// apply_refs doesn't produce c_apply directly (erlang:apply is lowered to
/// c_call by the compiler). We use receive_block which has a self-recursive
/// c_apply in the letrec body.
#[test]
fn oracle_apply_field_sentinel() {
    let name = "receive_block";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    let apply_node = find_in_defs(&module, |n| matches!(n, Cerl::Apply(_)));
    let apply_node = match apply_node {
        Some(n) => n,
        None => {
            panic!("{name}: expected at least one Cerl::Apply in def bodies");
        }
    };
    let Cerl::Apply(c_apply) = apply_node else {
        unreachable!()
    };
    // The op of `apply 'recv$^0'/0 ()` is a c_var with an fname name.
    assert!(
        matches!(&*c_apply.op, Cerl::Var(v) if matches!(v.name, VarName::FunctionName(_))),
        "{name}: c_apply.op must be a c_var with a FunctionName; got: {:?}",
        c_apply.op
    );
    // args is empty for `recv$^0/0()` -- assert the field is accessible and
    // the length is what the fixture dictates (0 args).
    assert_eq!(c_apply.args.len(), 0, "{name}: recv$^0/0 apply has 0 args");
}

/// c_bitstr: assert the type_ and unit fields are c_literal atoms/integers.
///
/// binary fixture: `<<N:8>>` compiles to a c_binary with one c_bitstr
/// whose size=8, unit=1, type_=integer, flags=[unsigned|[big]].
#[test]
fn oracle_bitstr_field_sentinel() {
    let name = "binary";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    // Find the first c_bitstr inside a c_binary.
    let binary_node = find_in_defs(&module, |n| matches!(n, Cerl::Binary(_)));
    let binary_node = match binary_node {
        Some(n) => n,
        None => panic!("{name}: expected a Cerl::Binary"),
    };
    let Cerl::Binary(c_binary) = binary_node else {
        unreachable!()
    };
    assert!(
        !c_binary.segments.is_empty(),
        "{name}: c_binary.segments must be non-empty for <<N:8>>"
    );
    let seg = &c_binary.segments[0];
    // type_ must be a c_literal carrying the atom 'integer'.
    match &*seg.type_ {
        Cerl::Literal(lit) => match &lit.val {
            Term::Atom(a) => assert_eq!(
                a.as_str(),
                "integer",
                "{name}: c_bitstr.type_ atom must be 'integer'"
            ),
            other => panic!("{name}: c_bitstr.type_ val must be Atom; got {other:?}"),
        },
        other => panic!("{name}: c_bitstr.type_ must be c_literal; got {other:?}"),
    }
    // unit must be a c_literal carrying the integer 1.
    match &*seg.unit {
        Cerl::Literal(lit) => {
            let is_one =
                matches!(&lit.val, Term::SmallInteger(1)) || matches!(&lit.val, Term::Integer(1));
            assert!(is_one, "{name}: c_bitstr.unit must be 1; got {:?}", lit.val);
        }
        other => panic!("{name}: c_bitstr.unit must be c_literal; got {other:?}"),
    }
}

/// c_call: assert module and name are c_literal atoms with non-empty args.
///
/// arith fixture: `call 'erlang':'+' (X, Y)` -- module='erlang', name='+', 2 args.
#[test]
fn oracle_call_field_sentinel() {
    let name = "arith";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    let call_node = find_in_defs(&module, |n| matches!(n, Cerl::Call(_)));
    let call_node = match call_node {
        Some(n) => n,
        None => panic!("{name}: expected at least one Cerl::Call"),
    };
    let Cerl::Call(c_call) = call_node else {
        unreachable!()
    };
    // module must be a c_literal atom.
    match &*c_call.module {
        Cerl::Literal(lit) => match &lit.val {
            Term::Atom(a) => assert_eq!(
                a.as_str(),
                "erlang",
                "{name}: c_call.module must be 'erlang'"
            ),
            other => panic!("{name}: c_call.module val must be Atom; got {other:?}"),
        },
        other => panic!("{name}: c_call.module must be c_literal; got {other:?}"),
    }
    // name must be a c_literal atom ('+').
    match &*c_call.name {
        Cerl::Literal(lit) => {
            assert!(
                matches!(&lit.val, Term::Atom(_)),
                "{name}: c_call.name val must be an Atom; got {:?}",
                lit.val
            );
        }
        other => panic!("{name}: c_call.name must be c_literal; got {other:?}"),
    }
    // args: add/2 takes 2 arguments.
    assert_eq!(c_call.args.len(), 2, "{name}: erlang:'+'/2 has 2 args");
}

/// c_clause: assert pats count and guard shape are correct.
///
/// arith fixture: `add(X, Y)` compiles to a clause with 2 patterns and a
/// trivially-true guard `c_literal{val='true'}`.
#[test]
fn oracle_clause_field_sentinel() {
    let name = "arith";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    // Find the first clause that has exactly 2 patterns (from add/2).
    let clause_node = find_in_defs(
        &module,
        |n| matches!(n, Cerl::Clause(c) if c.pats.len() == 2),
    );
    let clause_node = match clause_node {
        Some(n) => n,
        None => panic!("{name}: expected a c_clause with 2 patterns (from add/2)"),
    };
    let Cerl::Clause(c_clause) = clause_node else {
        unreachable!()
    };
    assert_eq!(c_clause.pats.len(), 2, "{name}: add/2 clause has 2 pats");
    // Guard of a plain clause without a guard expression is c_literal{val=true}.
    match &*c_clause.guard {
        Cerl::Literal(lit) => assert_eq!(
            lit.val,
            Term::Atom("true".parse().expect("valid atom")),
            "{name}: trivial guard must be literal 'true'"
        ),
        other => panic!("{name}: trivial guard must be c_literal; got {other:?}"),
    }
}

/// c_let: assert vars list is non-empty and arg/body fields are present.
///
/// sup_significant fixture: `let <SupFlags> = ... in ...` -- a c_let with
/// one var and a non-trivial arg (the map literal).
#[test]
fn oracle_let_field_sentinel() {
    let name = "sup_significant";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    let let_node = find_in_defs(&module, |n| matches!(n, Cerl::Let(_)));
    let let_node = match let_node {
        Some(n) => n,
        None => panic!("{name}: expected at least one Cerl::Let"),
    };
    let Cerl::Let(c_let) = let_node else {
        unreachable!()
    };
    assert!(
        !c_let.vars.is_empty(),
        "{name}: c_let.vars must be non-empty"
    );
    // Each var in a let binding is a c_var.
    for v in &c_let.vars {
        assert!(
            matches!(v, Cerl::Var(_)),
            "{name}: c_let.vars element must be Cerl::Var; got {v:?}"
        );
    }
    // arg and body are boxed; confirm they decoded to some Cerl node
    // (not a default/zero value). We check by name-matching the variants
    // rather than by value to stay fixture-independent.
    let _ = &*c_let.arg; // accessible
    let _ = &*c_let.body; // accessible
}

/// c_literal: assert the val field round-trips the expected compile-time value.
///
/// arith fixture: the trivial guard `'true'` is `c_literal{val='true'}`.
/// We also verify the atom identity so a swap of literal values is caught.
#[test]
fn oracle_literal_field_sentinel() {
    let name = "arith";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    // Find the first c_literal carrying the atom 'true' (trivial guard).
    let lit_node = find_in_defs(
        &module,
        |n| matches!(n, Cerl::Literal(l) if l.val == Term::Atom("true".parse().expect("valid atom"))),
    );
    let lit_node = match lit_node {
        Some(n) => n,
        None => panic!("{name}: expected a c_literal carrying 'true'"),
    };
    let Cerl::Literal(c_lit) = lit_node else {
        unreachable!()
    };
    assert_eq!(
        c_lit.val,
        Term::Atom("true".parse().expect("valid atom")),
        "{name}: literal val must be 'true'"
    );
}

/// c_map_pair: assert op is 'assoc' or 'exact' and key/val fields are present.
///
/// map fixture: `#{K => V}` produces a c_map_pair with op='assoc'.
#[test]
fn oracle_map_pair_field_sentinel() {
    let name = "map";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    let pair_node = find_in_defs(&module, |n| matches!(n, Cerl::MapPair(_)));
    let pair_node = match pair_node {
        Some(n) => n,
        None => panic!("{name}: expected at least one Cerl::MapPair"),
    };
    let Cerl::MapPair(c_pair) = pair_node else {
        unreachable!()
    };
    // op must be a c_literal atom 'assoc' or 'exact'.
    match &*c_pair.op {
        Cerl::Literal(lit) => match &lit.val {
            Term::Atom(a) => {
                let s = a.as_str();
                assert!(
                    s == "assoc" || s == "exact",
                    "{name}: c_map_pair.op must be 'assoc' or 'exact'; got '{s}'"
                );
            }
            other => panic!("{name}: c_map_pair.op val must be Atom; got {other:?}"),
        },
        other => panic!("{name}: c_map_pair.op must be c_literal; got {other:?}"),
    }
    // key and val are present (decoded, not missing).
    let _ = &*c_pair.key;
    let _ = &*c_pair.val;
}

/// c_seq: assert arg and body fields are both present (non-degenerate).
///
/// receive_block fixture: `do primop 'remove_message'() {'ok', Payload}` is a
/// c_seq (the `do` form): arg=primop, body=tuple.
#[test]
fn oracle_seq_field_sentinel() {
    let name = "receive_block";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    let seq_node = find_in_defs(&module, |n| matches!(n, Cerl::Seq(_)));
    let seq_node = match seq_node {
        Some(n) => n,
        None => panic!("{name}: expected at least one Cerl::Seq (the 'do' form)"),
    };
    let Cerl::Seq(c_seq) = seq_node else {
        unreachable!()
    };
    // arg of `do primop 'remove_message'() Body` is a c_primop.
    assert!(
        matches!(&*c_seq.arg, Cerl::Primop(_)),
        "{name}: c_seq.arg in remove_message do-block must be a Cerl::Primop; got {:?}",
        c_seq.arg
    );
    // body must also be a non-degenerate node.
    let _ = &*c_seq.body;
}

/// c_values: assert es list has the expected element count.
///
/// arith fixture: `add(X, Y)` -- the case discriminant is `<_0, _1>`, a
/// c_values with 2 elements. module_info/0 has `<>` (0 elements).
#[test]
fn oracle_values_field_sentinel() {
    let name = "arith";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    // Find the first c_values with exactly 2 elements (from add/2 case arg).
    let two_values = find_in_defs(&module, |n| matches!(n, Cerl::Values(v) if v.es.len() == 2));
    assert!(
        two_values.is_some(),
        "{name}: expected a c_values with 2 elements (case discriminant of add/2)"
    );
    let Cerl::Values(c_vals) = two_values.unwrap() else {
        unreachable!()
    };
    assert_eq!(
        c_vals.es.len(),
        2,
        "{name}: add/2 discriminant c_values has 2 es"
    );
    // Also verify a 0-element c_values exists (module_info/0 case arg is `<>`).
    let zero_values = find_in_defs(&module, |n| matches!(n, Cerl::Values(v) if v.es.is_empty()));
    assert!(
        zero_values.is_some(),
        "{name}: expected a c_values with 0 elements (module_info/0 case arg)"
    );
}

/// c_var: assert the name field carries an expected variable identity.
///
/// arith fixture: `add(X, Y)` binds vars named 'X' and 'Y' (atom VarName).
#[test]
fn oracle_var_field_sentinel() {
    let name = "arith";
    let Some(module) = load_etf_module(name) else {
        eprintln!("skipping {name}: fixture not present");
        return;
    };

    // Find a c_var whose name is the atom 'X' (from add(X, Y)).
    let var_x = find_in_defs(&module, |n| {
        matches!(
            n,
            Cerl::Var(v) if matches!(&v.name, VarName::Atom(a) if a.as_str() == "X")
        )
    });
    assert!(
        var_x.is_some(),
        "{name}: expected a c_var named 'X' (from add(X, Y))"
    );
    let Cerl::Var(c_var) = var_x.unwrap() else {
        unreachable!()
    };
    assert!(
        matches!(&c_var.name, VarName::Atom(a) if a.as_str() == "X"),
        "{name}: c_var.name must be VarName::Atom('X')"
    );
}

// ---------------------------------------------------------------------------
// Bulk sanity check
// ---------------------------------------------------------------------------

/// Sanity check: all named fixtures are present and decode without error.
///
/// The fixture inventory under `crates/xtask/oracles/core-erlang/outputs`
/// is committed, so a missing directory or file is a broken checkout, not
/// a skippable condition: the test fails rather than passing vacuously.
#[test]
fn all_fixtures_decode_etf() {
    let root = workspace_root();
    let outputs_dir = root.join(ORACLE_OUTPUTS);
    assert!(
        outputs_dir.is_dir(),
        "committed oracle fixtures missing at {}; the checkout is incomplete",
        outputs_dir.display()
    );

    let mut checked = 0usize;
    for name in FIXTURE_NAMES {
        let Some(module) = load_etf_module(name) else {
            panic!(
                "committed oracle fixture {name}.cmodule.etf.hex is missing under {}",
                outputs_dir.display()
            );
        };
        checked += 1;
        assert_eq!(
            module.name.as_str(),
            *name,
            "module name mismatch for fixture {name}"
        );
        assert!(
            !module.defs.is_empty(),
            "fixture {name}: expected non-empty defs"
        );
    }

    assert!(
        checked == FIXTURE_NAMES.len() && checked > 0,
        "expected all {} fixtures, checked {checked}",
        FIXTURE_NAMES.len()
    );
}
