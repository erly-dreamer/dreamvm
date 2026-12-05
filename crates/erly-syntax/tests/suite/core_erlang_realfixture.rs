//! Real-fixture tests for the core_erlang module of erly-syntax.
//!
//! Reads the committed ETF fixtures from
//! `crates/xtask/oracles/core-erlang/outputs/` and asserts structural
//! properties on each decoded Module. The fixtures were compiled against
//! the mise.toml-pinned OTP and are committed in-tree.
//!
//! The `.core.txt` outputs are committed reference material for the deferred
//! text-parser follow-on and are not exercised here at v0.1.

use erly_syntax::core_erlang::{Module, from_term};

/// Path to the oracle output directory (relative to workspace root).
const ORACLE_OUTPUTS: &str = "crates/xtask/oracles/core-erlang/outputs";

struct FixtureMeta {
    name: &'static str,
    min_exports: usize,
    min_defs: usize,
}

static FIXTURES: &[FixtureMeta] = &[
    FixtureMeta {
        name: "arith",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "case_expr",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "funs",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "try_catch",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "binary",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "map",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "receive_block",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "records",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "apply_refs",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "gen_server_tuple_state",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "sup_tuple_form",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "sup_supervisor_child",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "sup_simple_one_for_one",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "sup_partial",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "sup_mixed_literal_dynamic",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "sup_map_form",
        min_exports: 1,
        min_defs: 1,
    },
    FixtureMeta {
        name: "sup_significant",
        min_exports: 1,
        min_defs: 1,
    },
];

fn workspace_root() -> std::path::PathBuf {
    // Walk up from CARGO_MANIFEST_DIR to find the workspace root.
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // CARGO_MANIFEST_DIR is crates/erly-syntax; workspace is two levels up.
    manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root not found")
        .to_path_buf()
}

fn load_etf_fixture(name: &str) -> Option<Vec<u8>> {
    let root = workspace_root();
    let path = root
        .join(ORACLE_OUTPUTS)
        .join(format!("{name}.cmodule.etf.hex"));
    if !path.exists() {
        return None;
    }
    let hex = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let hex = hex.trim();
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("invalid hex"))
        .collect();
    Some(bytes)
}

fn decode_etf_module(name: &str) -> Option<Module> {
    let bytes = load_etf_fixture(name)?;
    let term = erly_etf::decode_with_prefix(&bytes)
        .unwrap_or_else(|e| panic!("ETF decode failed for {name}: {e}"));
    Some(from_term(&term).unwrap_or_else(|e| panic!("from_term failed for {name}: {e}")))
}

#[test]
fn all_fixtures_load_etf() {
    let root = workspace_root();
    let outputs_dir = root.join(ORACLE_OUTPUTS);
    if !outputs_dir.exists() {
        eprintln!(
            "skipping: the committed oracle fixtures at {} are missing from this checkout",
            outputs_dir.display()
        );
        return;
    }

    for fixture in FIXTURES {
        if let Some(module) = decode_etf_module(fixture.name) {
            assert_eq!(
                module.name.as_str(),
                fixture.name,
                "module name mismatch for {}",
                fixture.name
            );
            assert!(
                module.exports.len() >= fixture.min_exports,
                "fixture {} has {} exports, expected >= {}",
                fixture.name,
                module.exports.len(),
                fixture.min_exports
            );
            assert!(
                module.defs.len() >= fixture.min_defs,
                "fixture {} has {} defs, expected >= {}",
                fixture.name,
                module.defs.len(),
                fixture.min_defs
            );
        } else {
            eprintln!("skipping fixture {}: ETF file not present", fixture.name);
        }
    }
}
