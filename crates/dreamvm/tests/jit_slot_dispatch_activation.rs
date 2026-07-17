//! Activation proof for the Gate-2 A0 dispatch-slot bench workload
//! (`jit_slot_drv:run/1` -> `jit_slot_caller:hot/1` -> `jit_slot_callee:mix/2`).
//!
//! The bench `crates/dreamvm/benches/jit_call_paths.rs` `jit_slotcall` leg is
//! only a meaningful A/B if `hot/1` actually native-lowers its cross-module
//! sites AND the callee is a genuine own-frame call: `mix/2` is deliberately
//! past the `ExtRawFixnumOp` summary (a multi-op body), so a lowered site is
//! an epoch guard + slot-entry load + `call_indirect` under the default slot
//! mode -- not inlined arithmetic. This test drives the SAME committed
//! fixtures through `Vm::call` and asserts `ext_caller_lowerings()` increased
//! under `--features unsafe-jit`, with the result pinned against the closed
//! form. Without it, a silent activation miss would make the bench's `/jit`
//! leg measure the interpreter.

use dreamvm::Vm;
use dreamvm_term::{ReprView, Term};

/// Rust mirror of `jit_slot_callee:mix/2` (masked multi-op integer body).
fn mix(a: i64, b: i64) -> i64 {
    let x = a & 0xFFFF;
    let y = x ^ (b & 0xFFFF);
    (x + y) & 0x3FFF
}

/// Rust mirror of `jit_slot_caller:hot/1` (K=4 chained cross-module calls).
fn hot(n: i64) -> i64 {
    mix(mix(mix(mix(n, 3), 5), 7), 11)
}

/// run(N) = sum(hot(k) for k in 1..N).
fn expected(n: i64) -> i64 {
    (1..=n).map(hot).sum()
}

fn load_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_slot_drv"))
        .expect("jit_slot_drv.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_slot_caller"))
        .expect("jit_slot_caller.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_slot_callee"))
        .expect("jit_slot_callee.beam must load");
    vm
}

#[test]
fn slot_dispatch_bench_workload_activates_the_native_path() {
    let vm = load_vm();

    // A modest N warms mix (4 calls per hot invocation) and hot past the JIT
    // hotness threshold, so both compile and hot lowers its sites through the
    // dispatch slots.
    let n = 2000_i64;
    let arg = Term::from(n);

    #[cfg(feature = "unsafe-jit")]
    {
        dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);
        let before = dreamvm_jit_cranelift::ext_caller_lowerings();
        let r = vm
            .call("jit_slot_drv", "run", std::slice::from_ref(&arg))
            .expect("run/1 must not fail");
        let after = dreamvm_jit_cranelift::ext_caller_lowerings();
        match r.view() {
            ReprView::Int(got) => assert_eq!(
                got,
                expected(n),
                "run/1 result must match the mirrored closed form"
            ),
            other => panic!("run/1 must return an int, got {other:?}"),
        }
        assert!(
            after > before,
            "the A0 bench workload must activate the native cross-module path \
             (ext_caller_lowerings went {before} -> {after}); otherwise the \
             bench's /jit leg is silently measuring the interpreter"
        );
    }

    #[cfg(not(feature = "unsafe-jit"))]
    {
        let r = vm
            .call("jit_slot_drv", "run", std::slice::from_ref(&arg))
            .expect("run/1 must not fail");
        match r.view() {
            ReprView::Int(got) => assert_eq!(got, expected(n)),
            other => panic!("run/1 must return an int, got {other:?}"),
        }
    }
}
