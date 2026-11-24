//! Deep non-tail BEAM recursion through the scheduler uses the process stack.
//!
//! The committed sieve fixture runs on a bounded host thread stack. Its result
//! is checked against an independent prime count.

#![cfg(feature = "beam")]

use dreamvm_host_runtime::core_vm::Vm;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

/// Proper-list length via an iterative cons walk (the result itself can be long;
/// no native recursion in the checker).
fn list_len(t: dreamvm_host_runtime::core_vm::VmRunValue) -> usize {
    let value = selected_value::into_etf(t);
    match &value {
        EtfTerm::Nil => 0,
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => elements.len(),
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

/// Input size for the deep recursion regression.
fn sieve_n() -> i64 {
    std::env::var("SIEVE_OVERFLOW_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30_000)
}

/// Host thread stack bound for scheduled bytecode execution.
fn run_stack_bytes() -> usize {
    std::env::var("SIEVE_OVERFLOW_STACK_KB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|kb| kb * 1024)
        .unwrap_or(8 * 1024 * 1024)
}

#[test]
fn deep_sieve_recursion_under_scheduler_does_not_overflow_the_stack() {
    let n = sieve_n();
    let expected = prime_count(n as usize);

    let actual_len = std::thread::Builder::new()
        .name("sieve-deep-recursion".into())
        .stack_size(run_stack_bytes())
        .spawn(move || {
            let mut vm = Vm::new();
            // `lists:seq/2` runs from OTP's lists.beam.
            vm.load_bytes(
                dreamvm_test_support::fixtures::fixture_bytes("otp/lists"),
                "lists",
            )
            .expect("otp/lists must load");
            vm.load_bytes(
                dreamvm_test_support::fixtures::fixture_bytes("sieve"),
                "sieve",
            )
            .expect("sieve.beam must load");
            let result = selected_value::run_i64(&mut vm, "sieve", "run", &[n])
                .expect("sieve:run/1 must not overflow the stack or raise");
            list_len(result)
        })
        .expect("spawn sieve thread")
        .join()
        .expect("sieve:run/1 must not overflow the stack");

    assert_eq!(
        actual_len, expected,
        "scheduler-driven sieve:run({n}) must return pi(N)={expected} primes"
    );
}
