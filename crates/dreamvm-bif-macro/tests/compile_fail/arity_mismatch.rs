//! Compile-fail: `#[bif(arity = 2)]` but function has 1 parameter.

use dreamvm_bif_macro::bif;

#[bif(module = "erlang", name = "abs", arity = 2, cost = 1)]
fn bif_abs(n: u32) -> u32 {
    n
}

fn main() {}
