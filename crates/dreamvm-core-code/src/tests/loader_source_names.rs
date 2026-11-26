#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Loader source-name and companion-metadata contracts:
//! 1. An ordinary Erlang module keeps the source path its compiler recorded in
//!    `CInf`, which is the same key `erly-beam` resolves `LineFile::Source`
//!    from (as OTP's `beam_disasm` does), instead of a synthesized
//!    `{module}.erl`.
//! 2. A malformed Gleam `.cache` sidecar names the cause class instead of one
//!    version-shaped text for every failure.

use std::path::Path;
use std::process::Command;

use crate::beam_loader::{BeamLoadError, load_beam_module, load_beam_module_with_gleam_cache};
use dreamvm_core_word::AtomTable;
use dreamvm_test::toolchain::OtpInstallation;

fn compile_erl(erl_path: &Path, extra_args: &[&str]) -> Vec<u8> {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let out = Command::new(otp.executable("erlc").expect("erlc"))
        .args(extra_args)
        .arg("-o")
        .arg(erl_path.parent().unwrap())
        .arg(erl_path)
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run erlc");
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beam_path = erl_path.with_extension("beam");
    std::fs::read(&beam_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", beam_path.display()))
}

#[test]
fn erlang_line_tables_carry_the_recorded_cinf_source_path() {
    // `+no_debug_info` removes the `Dbgi` fallback, so the `CInf` `source`
    // key is the only carrier of the recorded path (exactly the case where
    // a synthesized `{module}.erl` used to drop it).
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src/nested");
    std::fs::create_dir_all(&src_dir).unwrap();
    let erl_path = src_dir.join("recorded_source_name.erl");
    std::fs::write(
        &erl_path,
        "-module(recorded_source_name).\n-export([f/0]).\nf() -> ok.\n",
    )
    .unwrap();
    let beam = compile_erl(&erl_path, &["+no_debug_info"]);
    let recorded = erl_path.to_str().unwrap();

    let atoms = AtomTable::with_bootstrap();
    let module = load_beam_module(&beam, &atoms).unwrap();

    let mut found = false;
    for file in &*module.line_files {
        if core::str::from_utf8(file).is_ok_and(|name| name == recorded) {
            found = true;
        }
    }
    assert!(
        found,
        "line files must carry the recorded CInf source {recorded}, got {:?}",
        module
            .line_files
            .iter()
            .filter_map(|file| core::str::from_utf8(file).ok())
            .collect::<Vec<_>>()
    );
    let (name, line) = (0..8)
        .find_map(|offset| module.location_at_pc(module.functions[0].entry_pc + offset, 0))
        .expect("an entry span for the single function");
    assert_eq!(name, recorded);
    assert!(line > 0);
}

#[test]
fn malformed_gleam_cache_names_its_cause_class() {
    let dir = tempfile::tempdir().unwrap();
    let erl_path = dir.path().join("cache_error_probe.erl");
    std::fs::write(
        &erl_path,
        "-module(cache_error_probe).\n-export([f/0]).\nf() -> ok.\n",
    )
    .unwrap();
    let beam = compile_erl(&erl_path, &[]);

    let atoms = AtomTable::with_bootstrap();
    let Err(BeamLoadError::MalformedOperand { op, detail }) =
        load_beam_module_with_gleam_cache(&beam, b"not a cache payload", &atoms)
    else {
        panic!("a malformed sidecar must fail the paired load");
    };
    assert_eq!(op, "gleam_cache");
    assert_eq!(
        detail,
        "malformed Gleam 1.19.2 .cache ModuleInterface payload"
    );
}

#[test]
fn oversized_gleam_cache_names_the_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let erl_path = dir.path().join("cache_limit_probe.erl");
    std::fs::write(
        &erl_path,
        "-module(cache_limit_probe).\n-export([f/0]).\nf() -> ok.\n",
    )
    .unwrap();
    let beam = compile_erl(&erl_path, &[]);

    let oversized = vec![0u8; erly_syntax::gleam_cache::MAX_CACHE_BYTES + 1];
    let atoms = AtomTable::with_bootstrap();
    let Err(BeamLoadError::MalformedOperand { op, detail }) =
        load_beam_module_with_gleam_cache(&beam, &oversized, &atoms)
    else {
        panic!("an oversized sidecar must fail the paired load");
    };
    assert_eq!(op, "gleam_cache");
    assert_eq!(
        detail,
        "Gleam .cache ModuleInterface payload exceeds the size limit"
    );
}
