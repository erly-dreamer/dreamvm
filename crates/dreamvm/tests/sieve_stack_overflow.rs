//! Regression: deep body-recursion under the live leaf JIT, driven through the
//! scheduler (the `dreamvm run` path), must not overflow the native machine stack
//! (a crash on VALID input `resilience.md` rules out).
//!
//! `sieve:run/1` is `[P | sieve([X || X <- Rest, X rem P =/= 0])]` -- a non-tail
//! self-recursion whose result is consed, so the recursive call is NOT a fused
//! shape and the JIT lowers it as a generic `call_function` call-out. Under the
//! scheduler each BEAM level bounces `execute_jit -> call_function ->
//! dispatch_loop -> run_slot -> try_jit_local_leaf -> execute_jit` on the MACHINE
//! stack with no depth bound, so `sieve:run(N)` for a few-thousand-prime N
//! overflows the thread stack -- observed on the `dreamvm run` path between N=9500
//! (safe) and N=10000 (abort). The `JIT_STACK_RED_ZONE` guard (in
//! dreamvm-jit-cranelift) defers the callee to the interpreter -- which carries
//! the recursion on its heap-allocated `call_stack`, no machine-stack growth,
//! exactly as C BEAM keeps recursion on the heap-allocated process stack -- once
//! native headroom is low.
//!
//! ## Reproduction requires a RELEASE build
//!
//! In a debug build the JIT deopt-re-runs `sieve/1` in the interpreter (a
//! debug-only spec-miss path) rather than running it natively, so the native
//! bounce -- and the overflow -- does not occur; the recursion completes on the
//! heap regardless of the fix. Only an OPTIMISED build runs the compiled body
//! natively and bounces. So this test is a genuine failing-first guard only when
//! built `--release`: run it in CI via
//! `cargo test -p dreamvm --release --features unsafe-jit --test
//! sieve_stack_overflow`. In a debug build it still runs (as a correctness check
//! -- the sieve must return pi(N) primes), it simply cannot exercise the
//! overflow. The end-to-end failing-first proof: with `DREAM_JIT_STACK_RED_ZONE=0`
//! (guard inert) a release build aborts with a stack overflow; with the default
//! red-zone it returns pi(N).
//!
//! N and the run thread's stack are env-overridable (`SIEVE_OVERFLOW_N`,
//! `SIEVE_OVERFLOW_STACK_KB`) for re-tuning against frame-size drift. The run
//! happens on a deliberately MODEST stack so the release crash reproduces at a
//! small (CI-fast) N.
#![cfg(feature = "unsafe-jit")]

use dreamvm::Vm;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

/// Proper-list length via an iterative cons walk (the result itself can be long;
/// no native recursion in the checker).
fn list_len(t: dreamvm::VmRunValue) -> usize {
    match selected_value::into_etf(t) {
        EtfTerm::Nil => 0,
        EtfTerm::List { elements, tail } if matches!(*tail, EtfTerm::Nil) => elements.len(),
        other => panic!("sieve must return a proper list, got {other:?}"),
    }
}

/// pi(N): count primes up to N by an independent trial-division sieve, so the
/// assertion does not merely echo DREAM's own arithmetic.
fn prime_count(n: usize) -> usize {
    if n < 2 {
        return 0;
    }
    let mut is_prime = vec![true; n + 1];
    is_prime[0] = false;
    is_prime[1] = false;
    let mut p = 2;
    while p * p <= n {
        if is_prime[p] {
            let mut m = p * p;
            while m <= n {
                is_prime[m] = false;
                m += p;
            }
        }
        p += 1;
    }
    is_prime.iter().filter(|&&b| b).count()
}

/// A recursion depth (`pi(N)`) whose native bounce overflows the `RUN_STACK`
/// below pre-fix. `run_entry` drives the process INLINE on the calling thread,
/// so the run thread's stack is the bound. N is large (well past the ~9000-prime
/// floor that overflows an 8 MiB stack) so the crash is reliable despite JIT
/// warm-up timing jitter -- a marginal N sometimes compiles the native body a
/// few frames later and misses the cliff. Overridable via `SIEVE_OVERFLOW_N`.
/// The guard-ON compute is ~0.8s (release); the guard-OFF run aborts mid-descent.
fn sieve_n() -> i64 {
    std::env::var("SIEVE_OVERFLOW_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30_000)
}

/// The run thread's stack: 8 MiB, matching the `dreamvm run` main thread where the
/// crash was first observed. `run_entry` runs inline here, so this IS the bound
/// the native bounce overflows pre-fix. Comfortably larger than the
/// `JIT_STACK_RED_ZONE` (512 KiB) plus the interpreter tail the guard falls back
/// to, so the FIXED path fits with margin. Overridable via
/// `SIEVE_OVERFLOW_STACK_KB`.
fn run_stack_bytes() -> usize {
    std::env::var("SIEVE_OVERFLOW_STACK_KB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|kb| kb * 1024)
        .unwrap_or(8 * 1024 * 1024)
}

#[test]
fn deep_sieve_recursion_under_scheduler_does_not_overflow_the_stack() {
    // Register the live leaf JIT (process-global). The scheduled process is now
    // hook-backed, so under an optimised build the recursion bounces interp<->JIT
    // natively -- the path that overflowed.
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    let n = sieve_n();
    let expected = prime_count(n as usize);

    // Run on a deliberately MODEST stack. Pre-fix (release) this aborts with a
    // stack overflow; with the red-zone guard it stays bounded by falling back to
    // the interpreter once headroom is low.
    let jit_len = std::thread::Builder::new()
        .name("sieve-deep-recursion".into())
        .stack_size(run_stack_bytes())
        .spawn(move || {
            let mut vm = Vm::new();
            vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("sieve"))
                .expect("sieve.beam must load");
            let result = selected_value::run_i64(&vm, "sieve", "run", &[n])
                .expect("sieve:run/1 must not overflow the stack or raise");
            list_len(result)
        })
        .expect("spawn sieve thread")
        .join()
        .expect("sieve:run/1 must not overflow the stack");

    assert_eq!(
        jit_len, expected,
        "scheduler-driven sieve:run({n}) must return pi(N)={expected} primes; a \
         divergence -- or the pre-fix stack overflow -- fails here"
    );
}
