//! Boot code, fun and list BIF regressions through real `.beam` modules compiled by the
//! pinned OTP toolchain and run on DREAM.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_panics_doc)]

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::LoadOrigin;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::bigint::BigInt;
use dreamvm_core_word::{ATOM_TRUE, RawWord};
use dreamvm_test_toolchain::output_bounded;

const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");
/// A module with its own `.beam`, which the probe loads from a binary.
const LOADEE_BEAM: &[u8] = include_bytes!("../fixtures/w1_apply_probe.beam");
const PROBE_BEAM: &[u8] = include_bytes!("../fixtures/w1b_exec_probe.beam");
/// Two generations of `w1b_fun_mod`: same module name, different digests.
const FUN_MOD_ONE: &[u8] = include_bytes!("../fixtures/w1b_fun_mod.beam");
const FUN_MOD_TWO: &[u8] = include_bytes!("../fixtures/w1b_fun_mod_v2.beam");

fn sim() -> SimCluster {
    // Links the standard BIFs, which serve `--/2`.
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let mut sim = SimCluster::new(1, 7);
    let module = load_beam_module(PROBE_BEAM, &sim.atoms).unwrap();
    sim.load_beam_module(module, 100, 100).unwrap();
    sim
}

fn binary_arg(bytes: &[u8]) -> DetachedTerm {
    let mut heap = RegionOwner::with_capacity(16, 0);
    let (word, overflow) = heap
        .with_heap_mut(|heap| dreamvm_core_heap::binary::alloc_binary_raw(heap, bytes))
        .unwrap();
    assert!(overflow.is_none());
    DetachedTerm::from_owner(&mut heap, word)
}

fn assert_true(sim: &SimCluster, pid: RawWord) {
    let result = sim.completed_record(pid).expect("the process must finish");
    assert!(
        matches!(result.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_TRUE)),
        "unexpected result: {result:?}"
    );
}

fn run_true(function: &str, args: &[DetachedTerm]) -> SimCluster {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa("w1b_exec_probe", function, args);
    sim.run_until_quiescent(4_000, 200_000);
    assert_true(&sim, pid);
    sim
}

#[test]
fn the_preloaded_erlang_module_lists_what_function_exported_reports() {
    run_true("erlang_exports", &[]);
}

#[test]
fn code_load_binary_records_the_filename_it_loaded_from() {
    let sim = run_true("load_with_file", &[binary_arg(LOADEE_BEAM)]);
    let module = sim.atoms.intern("w1_apply_probe");
    assert_eq!(
        sim.code_server.autoload_path(module).as_deref(),
        Some("/origin/w1_apply_probe.beam")
    );
}

#[test]
fn code_load_binary_refuses_a_filename_that_is_not_a_string_or_atom() {
    let sim = run_true("load_with_bad_files", &[binary_arg(LOADEE_BEAM)]);
    let module = sim.atoms.intern("w1_apply_probe");
    let cover_compiled = sim.atoms.intern("cover_compiled");
    assert_eq!(
        sim.code_server.load_origin(module),
        Some(LoadOrigin::Marker(cover_compiled)),
        "only the atom load, the last of them, recorded an origin"
    );
    assert_eq!(sim.code_server.autoload_path(module), None);
}

#[test]
fn code_load_binary_keeps_a_list_of_integers_that_is_no_string_as_the_filename() {
    let origins: [&[i128]; 4] = [
        &[-1],
        &[1_114_112],
        &[9_223_372_036_854_775_808],
        &[97, 55_296, 1_114_112],
    ];
    for (case, origin) in (1..).zip(origins) {
        let sim = run_true(
            "load_with_integer_list_origin",
            &[
                binary_arg(LOADEE_BEAM),
                DetachedTerm::immediate(RawWord::small(case)),
            ],
        );
        let module = sim.atoms.intern("w1_apply_probe");
        assert_eq!(
            sim.code_server.load_origin(module),
            Some(LoadOrigin::IntList(
                origin.iter().map(|&int| BigInt::from(int)).collect()
            )),
            "case {case}: the origin is a list of integers, not a file"
        );
        assert_eq!(sim.code_server.autoload_path(module), None);
    }
}

#[test]
fn application_load_does_not_record_a_started_application() {
    let sim = run_true("application_load", &[]);
    let loaded = sim.atoms.intern("w1b_loaded_only");
    let started = sim.atoms.intern("w1b_started");
    assert!(!sim.code_server.is_app_started(loaded));
    assert!(sim.code_server.is_app_started(started));
}

#[test]
fn list_subtraction_removes_the_first_equal_element_per_removal() {
    run_true("subtract_cases", &[]);
}

#[test]
fn list_subtraction_of_long_lists_is_not_quadratic() {
    run_true("subtract_large", &[]);
}

/// The wire form of `w1b_fun_mod:make(7)` as OTP encodes it, from the `.beam` the
/// probe's fun came from.
fn wire_fun_bytes() -> Vec<u8> {
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args(["exec", "--", "erl", "-noshell", "-pa"])
            .arg(Path::new(CRATE_DIR).join("fixtures"))
            .args([
                "-eval",
                "io:put_chars(binary:encode_hex(term_to_binary(w1b_fun_mod:make(7)))), halt().",
            ]),
        Duration::from_secs(10),
    );
    assert!(output.status.success(), "{output:?}");
    let hex = String::from_utf8(output.stdout).unwrap();
    (0..hex.trim().len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex.trim()[i..i + 2], 16).unwrap())
        .collect()
}

/// A fun decoded while its code is unknown is called, and described, once that code has
/// loaded and then been replaced by code with another digest.
#[test]
fn a_wire_fun_runs_and_names_its_own_generation_after_a_reload() {
    let bytes = wire_fun_bytes();

    let mut sim = sim();
    let pid = sim.spawn_beam_mfa("w1b_exec_probe", "wire_fun", &[binary_arg(&bytes)]);
    sim.run_until_quiescent(4_000, 1_000);
    assert!(
        sim.completed_record(pid).is_none(),
        "the process waits for `go`"
    );
    for image in [FUN_MOD_ONE, FUN_MOD_TWO] {
        let module = load_beam_module(image, &sim.atoms).unwrap();
        sim.load_beam_module(module, 100, 100).unwrap();
    }
    let go = RawWord::atom(sim.atoms.intern("go"));
    assert!(sim.send_external(pid, DetachedTerm::immediate(go)));
    sim.run_until_quiescent(4_000, 1_000);
    assert_true(&sim, pid);
}

/// A fun decoded while none of its code is loaded has `[]` for a name, as on OTP.
#[test]
fn a_wire_fun_without_loaded_code_has_no_name() {
    run_true("wire_fun_unloaded", &[binary_arg(&wire_fun_bytes())]);
}
