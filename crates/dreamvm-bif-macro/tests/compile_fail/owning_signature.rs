//! Compile-fail: a plain Rust signature is not a BIF callback, whatever its arity.

use dreamvm_bif_macro::bif;

#[bif(raw, module = "demo", arity = 1)]
fn owning(value: u32) -> u32 {
    value
}

fn main() {}
