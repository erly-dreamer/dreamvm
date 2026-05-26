//! Compile-fail: `#[bif]` without `arity = N`.

use dreamvm_bif_macro::bif;

#[bif(module = "erlang", name = "abs", cost = 1)]
fn bif_abs(n: u32) -> u32 {
    n
}

fn main() {}
