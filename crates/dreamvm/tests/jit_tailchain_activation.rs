//! Activation proof for the NATIVE tail-call-cycle bench workload
//! (`jit_tailchain:run/1` -> `ping/2` <-> `pong/2`).
//!
//! The bench `crates/dreamvm/benches/jit_call_paths.rs` `tailchain` leg drives
//! `jit_tailchain:run/1`, whose body is a 2-function TAIL CYCLE (`ping`
//! tail-calls `pong`, `pong` tail-calls `ping`). Before the tail-call-cycle
//! increment this ran entirely in the interpreter (the acyclicity guard
//! rejected the cycle); now `ping`/`pong` form a recursion SCC and batch-compile
//! native (budget-checked native tail calls with burst-unwind-to-interp).
//!
//! This test drives the SAME committed fixture through `Vm::call` and asserts
//! the global `recursive_scc_lowerings()` counter INCREASED under
//! `--features unsafe-jit` -- i.e. the hook really did batch-compile the
//! `ping`/`pong` SCC, not silently fall back to the interpreter. Without this,
//! a silent activation miss would make the bench's `/jit` leg measure the
//! interpreter and the A/B would be flat for the wrong reason.

use dreamvm::Vm;
use dreamvm_term::{ReprView, Term};

/// run(N) = N (each ping/pong step adds 1 to the accumulator, N steps total).
#[test]
fn tailchain_bench_workload_activates_the_native_recursion_path() {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("jit_tailchain"))
        .expect("jit_tailchain.beam must load");

    // A large N guarantees many ping/pong cycle iterations past the JIT
    // hotness threshold, so the SCC batch-compiles and the cycle runs native
    // (with burst unwinds) for the bulk of the work.
    let n = 200_000_i64;
    let arg = Term::from(n);

    #[cfg(feature = "unsafe-jit")]
    {
        dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);
        let before = dreamvm_jit_cranelift::recursive_scc_lowerings();
        let r = vm
            .call("jit_tailchain", "run", std::slice::from_ref(&arg))
            .expect("run/1 must not fail");
        let after = dreamvm_jit_cranelift::recursive_scc_lowerings();
        match r.view() {
            ReprView::Int(got) => assert_eq!(
                got, n,
                "run/1 result must equal N (each step adds 1 to the accumulator)"
            ),
            other => panic!("run/1 must return an int, got {other:?}"),
        }
        assert!(
            after > before,
            "the bench workload must activate the native recursion SCC path \
             (recursive_scc_lowerings went {before} -> {after}); otherwise the \
             bench's /jit leg is silently measuring the interpreter"
        );
    }

    #[cfg(not(feature = "unsafe-jit"))]
    {
        let r = vm
            .call("jit_tailchain", "run", std::slice::from_ref(&arg))
            .expect("run/1 must not fail");
        match r.view() {
            ReprView::Int(got) => assert_eq!(got, n),
            other => panic!("run/1 must return an int, got {other:?}"),
        }
    }
}
