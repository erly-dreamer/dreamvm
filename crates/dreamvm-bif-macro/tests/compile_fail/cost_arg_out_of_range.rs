//! Compile-fail: DSL cost expression references arg3 on an arity-2 BIF.
//!
//! `len(arg3)` is out of range: the function has 2 parameters (arg1 and arg2
//! are valid; arg3 is not). The macro must emit a compile error, not silently
//! emit `1u32`.

use dreamvm_bif_macro::bif;

#[bif(module = "erlang", name = "foo", arity = 2, cost = "len(arg3)")]
fn bif_foo(a: u32, b: u32) -> u32 {
    a + b
}

fn main() {}
