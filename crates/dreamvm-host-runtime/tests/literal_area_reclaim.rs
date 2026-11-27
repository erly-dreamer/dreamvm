//! Reloading and purging a module reclaims its literals.
//!
//! Each purge retires the old instance's literal block; the BEAM literal-area
//! collector has every process copy what it holds and the pool frees the block.
//! The next load reuses that range, or the arena shrinks when the range ended it,
//! so reload cycles leave the arena the size it was after the first one instead of
//! growing by the module's literals each time.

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

fn vm_pool_stats(vm: &VmIsolate) -> dreamvm_core_heap::literal_pool::LiteralPoolStats {
    vm.code_server().literal_pool().stats()
}
