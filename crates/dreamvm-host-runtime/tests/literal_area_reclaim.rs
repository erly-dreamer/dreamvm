//! Releasing a literal area frees what it held.
//!
//! Each purge, and each erased or replaced `persistent_term` binding, retires a
//! literal block; the BEAM literal-area collector has every process copy what it
//! holds and the pool frees the block. The next load reuses that range, or the
//! arena shrinks when the range ended it, so reload cycles leave the arena the size
//! it was after the first one instead of growing by the module's literals each time.
//! A resource the block named lives on exactly in the terms that still name it,
//! as on the pinned OTP.

#![cfg(feature = "beam-std")]

use dreamvm_host_runtime::core_vm::{CodePath, VmIsolate};
use std::time::Duration;

use dreamvm_test::toolchain::{OtpInstallation, OtpOracleOutcome, OtpOraclePool};
use erly_etf::Term;
#[path = "support/selected_value.rs"]
mod selected_value;

fn run_cycles(vm: &mut VmIsolate, target: &[u8], cycles: u8) {
    let result = selected_value::run_etf(
        vm,
        "literal_reload_probe",
        "cycles",
        &[Term::Binary(target.to_vec()), Term::SmallInteger(cycles)],
    )
    .expect("reload cycles complete");
    assert!(
        matches!(&result, Term::Atom(atom) if atom.as_str() == "ok"),
        "cycles/2 returned {result:?}"
    );
}

#[test]
fn reload_cycles_reclaim_purged_module_literals() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let mut vm = VmIsolate::new();
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("OTP ebin directories"),
    ));
    vm.ensure_kernel_io()
        .expect("boot processes, the literal-area collector among them");
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("literal_reload_probe"),
        "literal_reload_probe",
    )
    .expect("literal_reload_probe.beam must load");
    let target = dreamvm_test_support::fixtures::fixture_bytes("literal_reload_target");

    run_cycles(&mut vm, target, 2);
    let warm = vm_pool_stats(&vm);
    run_cycles(&mut vm, target, 20);
    let after = vm_pool_stats(&vm);

    let cycles = after.reclaims - warm.reclaims;
    assert!(
        cycles >= 20,
        "each purge releases the old instance's literals: {warm:?} -> {after:?}"
    );
    assert_eq!(
        after.block_words, warm.block_words,
        "only the current instance's literals stay live: {warm:?} -> {after:?}"
    );
    assert_eq!(
        after.arena_words, warm.arena_words,
        "reload cycles must not grow the literal arena: {warm:?} -> {after:?}"
    );
}

const RELEASE_PROBE: &str = "persistent_term_release_probe";

/// A booted VM, its literal-area collector running, with the release probe loaded.
fn release_probe_vm() -> VmIsolate {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let mut vm = VmIsolate::new();
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("OTP ebin directories"),
    ));
    vm.ensure_kernel_io()
        .expect("boot processes, the literal-area collector among them");
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes(RELEASE_PROBE),
        RELEASE_PROBE,
    )
    .expect("persistent_term_release_probe.beam must load");
    vm
}

fn run_release_probe(vm: &mut VmIsolate, function: &str, args: &[Term]) -> Term {
    selected_value::run_etf(vm, RELEASE_PROBE, function, args)
        .unwrap_or_else(|e| panic!("{function} failed: {e}"))
}

fn assert_ok(function: &str, result: &Term) {
    assert!(
        matches!(result, Term::Atom(atom) if atom.as_str() == "ok"),
        "{function} returned {result:?}"
    );
}

#[test]
fn erasing_a_binding_releases_its_resource_past_parked_processes() {
    let mut vm = release_probe_vm();
    let live = |vm: &VmIsolate| {
        vm.drain_resource_finalizers();
        vm.code_server().resources.live_count()
    };

    let before = live(&vm);
    let setup = run_release_probe(&mut vm, "setup", &[Term::SmallInteger(4)]);
    assert_ok("setup", &setup);
    assert_eq!(live(&vm), before + 1, "the binding holds the resource");
    let erase = run_release_probe(&mut vm, "erase", &[]);
    assert_ok("erase", &erase);
    assert_eq!(
        live(&vm),
        before,
        "once the collector frees the area, no parked process keeps the resource"
    );
}

/// Runs a probe case on the pinned OTP and on DREAM: the resource the erased
/// binding held stays alive in what still names it.
fn assert_holder_keeps_resource(case: &str) {
    let oracle = OtpOraclePool::global().expect("pinned C-BEAM oracle");
    let bytes = dreamvm_test_support::fixtures::fixture_bytes(RELEASE_PROBE);
    let OtpOracleOutcome::Value(etf) = oracle
        .apply_etf(
            &[(RELEASE_PROBE, bytes)],
            RELEASE_PROBE,
            case,
            &[],
            Duration::from_secs(30),
        )
        .expect("the oracle runs the probe")
    else {
        panic!("{case} raised on the pinned OTP");
    };
    let otp = erly_etf::decode_with_prefix(&etf).expect("decode the oracle's result");
    assert_ok(case, &otp);

    let mut vm = release_probe_vm();
    assert_eq!(
        run_release_probe(&mut vm, case, &[]),
        otp,
        "{case} differs from OTP"
    );
}

#[test]
fn an_ets_row_keeps_an_erased_bindings_resource() {
    assert_holder_keeps_resource("ets_case");
}

#[test]
fn an_exit_reason_keeps_an_erased_bindings_resource() {
    assert_holder_keeps_resource("exit_case");
}

#[test]
fn a_parked_holder_keeps_an_erased_bindings_resource() {
    assert_holder_keeps_resource("hold_case");
}

fn vm_pool_stats(vm: &VmIsolate) -> dreamvm_core_heap::literal_pool::LiteralPoolStats {
    vm.code_server().literal_pool().stats()
}
