//! Regression: a mid-region heap exit must resume with the ORIGINAL argument
//! registers, never a completed inner call's RESULT.
//!
//! This is the reduced repro for the dialyzer PLT miscompile: DREAM-hosted
//! dialyzer crashed with an `erl_types:t_atom/1` function_clause whose
//! argument was `{c,atom,[alias],unknown}` -- t_atom's own return value,
//! double-wrapped because a heap-exit unwind re-entered the call with the
//! result already in X0. An interpreter-only build passes the full PLT
//! differential byte-for-byte, so any corruption here is JIT-side.
//!
//! The fixture mirrors the failing shape (see
//! `sources/jit_heap_exit_call_args.erl`): `wrap/1` is `t_atom/1`
//! (guard + cons + 4-tuple), `wrap_all/1` is the `tuple_tags/1`
//! comprehension (pending cons across a same-module call, body recursion).
//! `check/2` drives it hot and long so TestHeap shortfalls land at many
//! instruction offsets, and scans every element for the double-wrap.

use dreamvm::Vm;
#[path = "support/selected_value.rs"]
mod selected_value;

fn check(rounds: i64, len: i64) {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_heap_exit_call_args",
    ))
    .expect("jit_heap_exit_call_args.beam must load");

    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // Warm wrap/1 and wrap_all/1 past the JIT hotness threshold.
    let warm = selected_value::run_i64(&vm, "jit_heap_exit_call_args", "warm", &[64])
        .expect("warm/1 must not fail");
    assert_eq!(
        selected_value::atom(&warm),
        Some("ok"),
        "warmup must complete"
    );

    // Long homogeneous runs under natural GC pressure. Any element that is
    // not exactly single-wrapped surfaces as {bug, Index, Element}.
    let r = selected_value::run_i64(&vm, "jit_heap_exit_call_args", "check", &[rounds, len])
        .expect("check/2 must not fail");
    assert_eq!(
        selected_value::atom(&r),
        Some("ok"),
        "every wrapped element must be exactly single-wrapped; a {{bug, I, E}} \
         result means a heap-exit resume corrupted a call argument (the \
         dialyzer erl_types t_atom double-wrap miscompile)"
    );
}

#[test]
fn heap_exit_resume_preserves_call_arguments() {
    check(400, 1023);
}

#[test]
fn heap_exit_resume_preserves_call_arguments_small_heap_sizes() {
    // Different lengths shift which instruction offset the heap check fails
    // at; sweep a few to cover cons-site and tuple-site shortfalls.
    for len in [3, 17, 255, 4097] {
        check(40, len);
    }
}
