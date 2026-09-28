//! Regression: two recursion SCCs that share one literal-building call-out must
//! not corrupt that call-out's pinned literals.
//!
//! This is the second JIT-side miscompile behind the DREAM-hosted `dialyzer
//! --build_plt` crash. `insert_compiled_with_siblings` drained a recursion
//! entry's whole `_native_callees` into per-`(module,name,arity)` cache entries.
//! That list mixes SCC siblings (which want their own entry) with non-member
//! CALL-OUTS. When two SCCs share a call-out, each compiles its own native copy
//! (distinct code + pinned literals); the second copy's insert DROPPED the first
//! while the first SCC's baked `FuncId` call still dereferenced its pinned
//! literals -- a use-after-free (`shim_put_tuple` reading a dangling
//! `*const Term`), surfacing in dialyzer as an `erl_types` `#c{}` record built
//! from nil/garbage fields (`case_clause {[],[],[],[]}`).
//!
//! The fixture (`sources/jit_shared_callout_literals.erl`) mirrors that shape:
//! `wrap/1` is `t_atom/1` (guard + a `put_tuple2` of ATOM LITERALS), and
//! `list_a/1` + `list_b/1` are two identical `[wrap(A) || A <- L]` comprehensions
//! -- two self-recursion SCCs that both call `wrap/1`. `warm/1` drives both hot
//! so both compile and collide on the shared call-out key; `check/2` then scans
//! every produced tuple. Before the fix a dropped copy's freed literals surface
//! as a corrupted element (`{bug, Index, Element}`).

use dreamvm::Vm;
#[path = "support/selected_value.rs"]
mod selected_value;

fn check(rounds: i64, len: i64) {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_shared_callout_literals",
    ))
    .expect("jit_shared_callout_literals.beam must load");

    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // Warm wrap/1 and BOTH comprehensions past the JIT hotness threshold, so the
    // two SCCs each compile a native copy of the shared wrap/1 call-out.
    let warm = selected_value::run_i64(&vm, "jit_shared_callout_literals", "warm", &[64])
        .expect("warm/1 must not fail");
    assert_eq!(
        selected_value::atom(&warm),
        Some("ok"),
        "warmup must complete"
    );

    // Long homogeneous runs over both comprehensions under natural GC / compile
    // pressure. Any wrap tuple whose literals were freed surfaces as
    // `{bug, Index, Element}`.
    let r = selected_value::run_i64(&vm, "jit_shared_callout_literals", "check", &[rounds, len])
        .expect("check/2 must not fail");
    assert_eq!(
        selected_value::atom(&r),
        Some("ok"),
        "every wrapped element must be exactly {{tag, marker, leaf, done}}; a \
         {{bug, I, E}} result means a shared recursion call-out's pinned literals \
         were freed while its baked code still referenced them (the dialyzer \
         erl_types `#c{{}}` use-after-free)"
    );
}

#[test]
fn shared_recursion_call_out_literals_survive() {
    check(400, 1023);
}

#[test]
fn shared_recursion_call_out_literals_survive_small_heap_sizes() {
    // Different lengths shift the heap-check / compile interleaving so the freed
    // literal is read at many offsets; sweep a few.
    for len in [3, 17, 255, 4097] {
        check(40, len);
    }
}
