//! Compile-fail: the retired owning signature is rejected regardless of arity.
use dreamvm_bif_macro::bif;
#[bif(module = "demo", arity = 1)]
fn owning(value: u32) -> u32 { value }
fn main() {}
