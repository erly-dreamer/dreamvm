//! Real-fixture tests for the `config` module.
//!
//! Loads committed sys.config / vm.args fixtures from `tests/fixtures/`
//! and asserts per-fixture parsed shape. These tests do not run OTP.
//!
//! Per ADR 0010 (view-crate inheritance), sys.config inherits its
//! oracle from `erly_etf::consult`: the parse-Term path is already
//! oracle-validated upstream, and this crate's structural validator
//! is exercised by the assertions below plus the per-error unit
//! tests in `src/config/sys_config.rs`. vm.args has its own ADR 0008
//! oracle in `config_oracle.rs`: a committed capture of OTP's
//! `init:get_arguments/0` after `erl -args_file`, compared on the
//! init-visible `-` flags with their arguments in order.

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
    // The include keeps its source position between the two app entries.
    let shape: Vec<&str> = cfg
        .entries
        .iter()
        .map(|e| match e {
            SysConfigEntry::App { name, .. } => name.as_str(),
            SysConfigEntry::Include { path } => path.as_str(),
        })
        .collect();
    assert_eq!(shape, ["kernel", "extras.config", "myapp"]);
    assert!(matches!(&cfg.entries[1], SysConfigEntry::Include { .. }));
    let includes: Vec<&str> = cfg.includes().collect();
    assert_eq!(includes, vec!["extras.config"]);
}

#[test]
fn vmargs_typical_carries_expected_flags() {
    let v = parse_vm_args(&fixture_bytes("vmargs-typical.args")).expect("parses");
    // 8 flags after comments / blanks elided: -name, -setcookie, +K,
    // +P, +W, two -pa, -noshell.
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
