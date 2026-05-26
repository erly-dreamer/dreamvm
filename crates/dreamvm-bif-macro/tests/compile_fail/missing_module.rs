//! Compile-fail: `#[bif]` without `module = "..."`.

use dreamvm_bif_macro::bif;

#[bif(name = "abs", arity = 1, cost = 1)]
fn bif_abs(n: u32) -> u32 {
    n
}

fn main() {}
