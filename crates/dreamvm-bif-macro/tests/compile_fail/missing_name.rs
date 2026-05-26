//! Compile-fail: `#[bif]` without `name = "..."`.

use dreamvm_bif_macro::bif;

#[bif(module = "erlang", arity = 1, cost = 1)]
fn bif_abs(n: u32) -> u32 {
    n
}

fn main() {}
