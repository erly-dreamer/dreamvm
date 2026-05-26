//! Compile-fail: `#[bif]` without `cost`.

use dreamvm_bif_macro::bif;

#[bif(module = "erlang", name = "abs", arity = 1)]
fn bif_abs(n: u32) -> u32 {
    n
}

fn main() {}
