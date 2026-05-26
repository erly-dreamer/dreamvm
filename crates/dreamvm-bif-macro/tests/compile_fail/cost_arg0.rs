//! Compile-fail: DSL cost expression with `arg0` (invalid; 1-indexed).

use dreamvm_bif_macro::bif;

#[bif(module = "lists", name = "length", arity = 1, cost = "len(arg0)")]
fn bif_length(list: u32) -> u32 {
    list
}

fn main() {}
