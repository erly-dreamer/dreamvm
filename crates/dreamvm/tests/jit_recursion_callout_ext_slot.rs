//! Gate-2 A1 regression: a recursion SCC whose non-member call-out makes a
//! multi-arg cross-module call must not be silently miscompiled.
//!
//! `jit_recursion_callout_ext:wrap_all/1` is a self-recursion SCC; its
//! non-member call-out `wrap/1` makes a 2-arg cross-module call
//! (`jit_recursion_callout_leaf:combine(tag, A)`) whose first argument is a
//! fresh literal, so staging it OVERWRITES the call-out's input register (X0)
//! before the ext call. That is the `inet_dns` `hexstr/1` ->
//! `io_lib:format("~2.16.0b", [X])` shape: when such a call-out was admitted as
//! native recursion, a cold-callee dispatch-slot trampoline deopt re-executed
//! the `Call` reading the clobbered X0 and passed the literal as the argument --
//! a silent wrong result that only a real differential (`dream_inet_dns_codec_diff`)
//! caught. DREAM now keeps an ext-calling recursion call-out on the interpreter,
//! so `run/1` returns the exact interpreter result.

use dreamvm::Vm;
#[path = "support/selected_value.rs"]
mod selected_value;

fn load_and_warm() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_recursion_callout_leaf",
    ))
    .expect("jit_recursion_callout_leaf.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_recursion_callout_ext",
    ))
    .expect("jit_recursion_callout_ext.beam must load");

    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // Warm wrap_all/1 (the SCC) and wrap/1 (its ext call-out) past the JIT
    // hotness threshold. wrap/1 makes a cross-module call, so the SCC stays on
    // the interpreter -- but only if the admission guard holds; a miscompile
    // surfaces below as a wrong element.
    let warm = selected_value::run_i64(&vm, "jit_recursion_callout_ext", "warm", &[64])
        .expect("warm/1 must not fail");
    assert_eq!(
        selected_value::atom(&warm),
        Some("ok"),
        "warmup must complete"
    );
    vm
}

fn run_len(vm: &mut Vm, len: i64) {
    let r = selected_value::run_i64(vm, "jit_recursion_callout_ext", "run", &[len])
        .expect("run/1 must not fail");
    assert_eq!(
        selected_value::small(&r),
        Some(len),
        "every element must be exactly {{tag, x}} so run/1 counts all {len} of \
         them; a {{bug, E}} or short count means the recursion call-out's \
         cross-module argument was clobbered (the hexstr/io_lib:format miscompile)"
    );
}

/// The recursion call-out's cross-module call produces interpreter-equivalent
/// results across a length sweep (many heap-check / compile interleavings) and
/// in both feature modes (JIT and interpreter-only).
#[test]
fn recursion_callout_ext_results_match_interpreter() {
    let mut vm = load_and_warm();
    for len in [3_i64, 17, 255, 4097] {
        run_len(&mut vm, len);
    }
}
