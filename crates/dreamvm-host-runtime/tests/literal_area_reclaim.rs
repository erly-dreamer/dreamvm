//! Releasing a literal area frees what it held.
//!
//! Each purge, and each erased or replaced `persistent_term` binding, retires a
//! literal block; the BEAM literal-area collector has every process copy what it
//! holds and the pool frees the block. The next load reuses that range, or the
//! arena shrinks when the range ended it, so reload cycles leave the arena the size
//! it was after the first one instead of growing by the module's literals each time.
//! A resource the block named lives on only in the processes that copied it.

#![cfg(feature = "beam")]

use dreamvm_host_runtime::core_vm::{CodePath, VmIsolate};
use dreamvm_test::toolchain::OtpInstallation;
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

#[test]
fn erasing_a_binding_releases_its_resource_past_parked_processes() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let mut vm = VmIsolate::new();
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("OTP ebin directories"),
    ));
    vm.ensure_kernel_io()
        .expect("boot processes, the literal-area collector among them");
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("persistent_term_release_probe"),
        "persistent_term_release_probe",
    )
    .expect("persistent_term_release_probe.beam must load");
    let live = |vm: &VmIsolate| {
        vm.drain_resource_finalizers();
        vm.code_server().resources.live_count()
    };
    let run = |vm: &mut VmIsolate, function: &str, args: &[Term]| {
        let result =
            selected_value::run_etf(vm, "persistent_term_release_probe", function, args)
                .unwrap_or_else(|e| panic!("{function} failed: {e}"));
        assert!(
            matches!(&result, Term::Atom(atom) if atom.as_str() == "ok"),
            "{function} returned {result:?}"
        );
    };

    let before = live(&vm);
    run(&mut vm, "setup", &[Term::SmallInteger(4)]);
    assert_eq!(live(&vm), before + 1, "the binding holds the resource");
    run(&mut vm, "erase", &[]);
    assert_eq!(
        live(&vm),
        before,
        "once the collector frees the area, no parked process keeps the resource"
    );
}

fn vm_pool_stats(vm: &VmIsolate) -> dreamvm_core_heap::literal_pool::LiteralPoolStats {
    vm.code_server().literal_pool().stats()
}
