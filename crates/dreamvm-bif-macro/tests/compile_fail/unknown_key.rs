//! Compile-fail: `#[bif]` with an unrecognised key.

use dreamvm_bif_macro::bif;

#[bif(module = "erlang", name = "abs", arity = 1, cost = 1, trapping = true)]
fn bif_abs(n: u32) -> u32 {
    n
}

fn main() {}
