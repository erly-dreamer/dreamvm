//! Real-fixture tests for rizer-callgraph.
//!
//! Loads the committed Core Erlang ETF fixtures from
//! `crates/xtask/oracles/core-erlang/outputs/`, decodes each into a
//! typed `Module` via `rizer_core_erlang::from_term`, and asserts
//! per-fixture call-graph properties. Per ADR 0010 this crate
//! inherits the rizer-core-erlang oracle: the `Module` value the
//! tests build the graph from is already validated against OTP's
//! cerl output, so a callgraph-specific oracle would be redundant.

use rizer_callgraph::build;
use rizer_core_erlang::{Module, from_term};
use rizer_symbols::{Atom, FunctionRef, ModuleRef};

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
    let term = rizer_etf::decode_with_prefix(&bytes)
        .unwrap_or_else(|e| panic!("ETF decode failed for {name}: {e}"));
    Some(from_term(&term).unwrap_or_else(|e| panic!("from_term failed for {name}: {e}")))
}

fn fref(module: &str, name: &str, arity: u8) -> FunctionRef {
    let m: Atom = module.parse().expect("atom");
    let n: Atom = name.parse().expect("atom");
    FunctionRef::new(ModuleRef::Erlang(m), n, arity)
}

#[test]
fn arith_add_calls_erlang_plus() {
    let Some(module) = load_module("arith") else {
        eprintln!("skipping: oracle outputs absent");
        return;
    };
    let graph = build(&module);

    let add = fref("arith", "add", 2);
    assert!(graph.defined.contains(&add));

    // arith:add/2's body compiles to `call 'erlang':'+' (X, Y)`.
    let plus = fref("erlang", "+", 2);
    let callees: Vec<_> = graph.direct_callees(&add).cloned().collect();
    assert!(
        callees.contains(&plus),
        "expected arith:add/2 -> erlang:+/2 in {callees:?}"
    );
}

#[test]
fn arith_double_calls_erlang_plus() {
    let Some(module) = load_module("arith") else {
        return;
    };
    let graph = build(&module);
    let double = fref("arith", "double", 1);
    let plus = fref("erlang", "+", 2);
    let callees: Vec<_> = graph.direct_callees(&double).cloned().collect();
    assert!(
        callees.contains(&plus),
        "expected arith:double/1 -> erlang:+/2 in {callees:?}"
    );
}

#[test]
fn funs_apply_twice_records_dynamic_calls() {
    // funs:apply_twice(F, X) -> F(F(X))
    // Both calls go through `Cerl::Apply` of a plain variable F (not
    // an fname), so both classify as dynamic.
    let Some(module) = load_module("funs") else {
        return;
    };
    let graph = build(&module);
    let apply_twice = fref("funs", "apply_twice", 2);
    assert!(graph.defined.contains(&apply_twice));
    assert!(
        graph.dynamic_count(&apply_twice) >= 2,
        "expected >=2 dynamic call sites in apply_twice/2, got {}",
        graph.dynamic_count(&apply_twice)
    );
}

#[test]
fn every_fixture_loads_and_builds_without_panic() {
    // Coverage gate: every committed core-erlang fixture should
    // produce a graph without panics or trait-bound surprises. Per-
    // fixture edge expectations land in the targeted tests above.
    for name in [
        "arith",
        "funs",
        "case_expr",
        "try_catch",
        "binary",
        "map",
        "receive_block",
        "records",
    ] {
        let Some(module) = load_module(name) else {
            continue;
        };
        let graph = build(&module);
        assert_eq!(
            graph.module,
            ModuleRef::Erlang(name.parse().expect("atom")),
            "module name mismatch for {name}"
        );
        // Auto-generated module_info/0 and module_info/1 land in defs.
        let mi0 = fref(name, "module_info", 0);
        let mi1 = fref(name, "module_info", 1);
        assert!(
            graph.defined.contains(&mi0),
            "fixture {name} missing module_info/0"
        );
        assert!(
            graph.defined.contains(&mi1),
            "fixture {name} missing module_info/1"
        );
    }
}
