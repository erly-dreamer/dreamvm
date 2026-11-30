//! Real-fixture tests for erly-config.
//!
//! Loads committed sys.config / vm.args fixtures from
//! `crates/erly-config/tests/fixtures/` and asserts per-fixture
//! parsed shape.
//!
//! Per ADR 0010 (view-crate inheritance), sys.config inherits its
//! oracle from `erly_etf::consult`: the parse-Term path is already
//! oracle-validated upstream, and this crate's structural validator
//! is exercised by the assertions below plus the per-error unit
//! tests in `src/sys_config.rs`. vm.args is structurally novel; the
//! ADR 0008 oracle for it (driving `erl -args_file` and capturing
//! `init:get_arguments/0`) is deferred per the scope doc with an
//! engineering reason.

use erly_release::config::{SysConfigEntry, parse_sys_config, parse_vm_args};
use erly_symbols::Atom;

fn fixture_bytes(name: &str) -> Vec<u8> {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest.join("tests/fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn sys_empty_parses_to_no_entries() {
    let cfg = parse_sys_config(&fixture_bytes("sys-empty.config")).expect("parses");
    assert!(cfg.entries.is_empty());
    assert!(cfg.merged_env().is_empty());
}

#[test]
fn sys_typical_three_apps_visible() {
    let cfg = parse_sys_config(&fixture_bytes("sys-typical.config")).expect("parses");
    assert_eq!(cfg.entries.len(), 3);
    let merged = cfg.merged_env();
    let kernel: Atom = "kernel".parse().unwrap();
    let sasl: Atom = "sasl".parse().unwrap();
    let myapp: Atom = "myapp".parse().unwrap();
    assert!(merged.contains_key(&kernel));
    assert!(merged.contains_key(&sasl));
    assert!(merged.contains_key(&myapp));

    let port: Atom = "port".parse().unwrap();
    let myapp_env = merged.get(&myapp).unwrap();
    assert!(myapp_env.contains_key(&port));
}

#[test]
fn sys_with_include_surfaces_include_entry() {
    let cfg = parse_sys_config(&fixture_bytes("sys-with-include.config")).expect("parses");
    assert_eq!(cfg.entries.len(), 3);
    let includes: Vec<&str> = cfg.includes().collect();
    assert_eq!(includes, vec!["extras.config"]);
    // App entries are still present.
    let app_count = cfg
        .entries
        .iter()
        .filter(|e| matches!(e, SysConfigEntry::App { .. }))
        .count();
    assert_eq!(app_count, 2);
}

#[test]
fn vmargs_typical_carries_expected_flags() {
    let v = parse_vm_args(&fixture_bytes("vmargs-typical.args")).expect("parses");
    // 9 flags after comments / blanks elided: -name, -setcookie, +K,
    // +P, +W, two -pa, -noshell. Plus blank lines, no flag.
    assert_eq!(
        v.flags.len(),
        8,
        "expected 8 flags, got {}: {:?}",
        v.flags.len(),
        v.flags.iter().map(|f| &f.name).collect::<Vec<_>>()
    );

    let names: Vec<&str> = v.flags.iter().map(|f| f.name.as_str()).collect();
    assert!(names.contains(&"-name"));
    assert!(names.contains(&"-setcookie"));
    assert!(names.contains(&"+K"));
    assert!(names.contains(&"+P"));
    assert!(names.contains(&"+W"));
    assert!(names.contains(&"-noshell"));

    let pa: Vec<_> = v.flags_named("-pa").collect();
    assert_eq!(pa.len(), 2, "expected two -pa entries");
}
