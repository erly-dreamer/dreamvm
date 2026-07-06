//! Activation proof for the NATIVE cross-module CallExt bench workload
//! (`jit_callext_native_drv:run/1` -> `jit_callext_native_a:hot/1` -> `b:add/2`).
//!
//! The bench `crates/dreamvm/benches/jit_call_paths.rs` `callext_native` leg is
//! only a meaningful A/B if the workload actually native-lowers its cross-module
//! `CallExt` sites (an acyclic caller head, unlike `jit_callext_a:run/2` whose
//! recursion-mode body + CallExt CANNOT coexist and stays on deopt). This test
//! drives the SAME committed fixtures through `Vm::call` and asserts the global
//! `ext_caller_lowerings()` counter INCREASED under `--features unsafe-jit` --
//! i.e. the hook really did take the P1/P2 native cross-module path, not the
//! interpreter fallback. Without this, a silent activation miss would make the
//! bench's `/jit` leg measure the interpreter and the A/B would be flat for the
//! wrong reason.
//!
//! `crates/dreamvm/tests/jit_callext_reload.rs` already pins activation for the
//! single-CallExt `nontail/0` shape end-to-end; this pins it for the
//! multi-CallExt `hot/1` shape the bench exercises.

use dreamvm::Vm;
use dreamvm_term::{ReprView, Term};

/// run(N) = sum(k + 10 for k in 1..N) = N*(N+1)/2 + 10*N.
fn expected(n: i64) -> i64 {
    n * (n + 1) / 2 + 10 * n
}

#[test]
fn callext_native_bench_workload_activates_the_native_path() {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_callext_native_drv",
    ))
    .expect("jit_callext_native_drv.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_callext_native_a"))
        .expect("jit_callext_native_a.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_callext_b"))
        .expect("jit_callext_b.beam must load");

    // A modest N warms b:add (4 calls per hot invocation) and hot past the JIT
    // hotness threshold, so both compile and hot native-lowers its CallExt sites.
    let n = 2000_i64;
    let arg = Term::from(n);

    #[cfg(feature = "unsafe-jit")]
    {
        dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);
        let before = dreamvm_jit_cranelift::ext_caller_lowerings();
        let r = vm
            .call("jit_callext_native_drv", "run", std::slice::from_ref(&arg))
            .expect("run/1 must not fail");
        let after = dreamvm_jit_cranelift::ext_caller_lowerings();
        match r.view() {
            ReprView::Int(got) => assert_eq!(
                got,
                expected(n),
                "run/1 result must match the documented closed form"
            ),
            other => panic!("run/1 must return an int, got {other:?}"),
        }
        assert!(
            after > before,
            "the bench workload must activate the native cross-module CallExt path \
             (ext_caller_lowerings went {before} -> {after}); otherwise the bench's \
             /jit leg is silently measuring the interpreter"
        );
    }

    #[cfg(not(feature = "unsafe-jit"))]
    {
        let r = vm
            .call("jit_callext_native_drv", "run", std::slice::from_ref(&arg))
            .expect("run/1 must not fail");
        match r.view() {
            ReprView::Int(got) => assert_eq!(got, expected(n)),
            other => panic!("run/1 must return an int, got {other:?}"),
        }
    }
}
