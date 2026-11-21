//! `unicode:bin_is_7bit/1`, `erts_debug:size_shared/1` against
//! `erts_debug:flat_size/1`, OTP's gated `erts_debug` internal-state test
//! interface, and the `erts_debug` term-inspection and build-feature BIFs
//! (`map_info/1`, `copy_shared/2`, `unaligned_bitstring/2`,
//! `dist_ext_to_term/2`, `lcnt_*`, `interpreter_size/0`, `disassemble/1` and
//! the normal-scheduler `dirty/3` operations), against the pinned OTP.
//!
//! Two answers differ from OTP by design and are pinned on DREAM alone:
//! `instructions/0` lists none of OTP's instructions, and the dirty-scheduler
//! test BIFs raise `notsup` where OTP runs them on a dirty scheduler.

mod support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "erts_debug_surface";

fn compact(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn compare_entry(entry: &str) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("erts-debug-surface");
    std::fs::write(
        directory.join(format!("{MODULE}.beam")),
        dreamvm_test_fixtures::fixture_bytes(MODULE),
    )
    .expect("stage the committed erts_debug_surface fixture");
    // `internal_state` logs a warning, so both engines boot the ordinary node.
    let eval = format!("io:format(\"~0p~n\", [{MODULE}:run({entry})]), halt(0).");

    let mut reference = Command::new(otp.executable("erl").expect("pinned erl"));
    reference
        .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&directory)
        .args(["-eval", &eval]);
    let oracle = support::run_bounded(reference, WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        oracle.status,
        oracle.timed_out,
        oracle.stdout,
        oracle.stderr
    );

    let mut command = Command::new(support::dream_bin());
    command
        .args(["erl", "-noshell", "-pz"])
        .arg(&directory)
        .args(["-eval", &eval])
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        dream.timed_out,
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact(&dream.stdout),
        compact(&oracle.stdout),
        "erts_debug_surface {entry} differs\nDREAM stderr:\n{}\nC BEAM stderr:\n{}",
        dream.stderr,
        oracle.stderr
    );
}

#[test]
fn bin_is_7bit_matches_otp() {
    compare_entry("bin_is_7bit");
}

#[test]
fn size_shared_counts_shared_subterms_once_like_otp() {
    compare_entry("size_shared");
}

#[test]
fn internal_state_interface_is_gated_like_otp() {
    compare_entry("internal_state");
}

#[test]
fn map_info_reports_the_large_map_trie_like_otp() {
    compare_entry("map_info");
}

#[test]
fn copy_shared_keeps_sharing_and_literals_like_otp() {
    compare_entry("copy_shared");
}

#[test]
fn unaligned_bitstring_matches_otp() {
    compare_entry("unaligned_bitstring");
}

#[test]
fn dist_ext_to_term_resolves_atom_cache_refs_like_otp() {
    compare_entry("dist_ext_to_term");
}

#[test]
fn build_feature_queries_and_normal_dirty_ops_match_otp() {
    compare_entry("build_features");
}

#[test]
fn instructions_and_dirty_scheduler_tests_refuse_on_dream() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let eval = "io:format(\"~0p~n\", [[erts_debug:instructions()] ++ \
                [try F() catch C:R -> {C, R} end || F <- \
                 [fun() -> erts_debug:dirty_cpu(scheduler, type) end, \
                  fun() -> erts_debug:dirty_io(scheduler, type) end, \
                  fun() -> erts_debug:dirty(dirty_cpu, scheduler, type) end, \
                  fun() -> erts_debug:dirty(normal, copy, x) end, \
                  fun() -> erts_debug:dirty(normal, wait, 1) end]]]), halt(0).";
    let mut command = Command::new(support::dream_bin());
    command
        .args(["erl", "-noshell", "-eval", eval])
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact(&dream.stdout),
        "[[],{error,notsup},{error,notsup},{error,notsup},{error,notsup},{error,notsup}]"
    );
}
