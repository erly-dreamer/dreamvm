//! Compile-fail: DSL cost expression references arg3 on an arity-2 BIF.
//!
//! `len(arg3)` is out of range: the function has 2 parameters (arg1 and arg2
//! are valid; arg3 is not). The macro must emit a compile error, not silently
//! emit `1u32`.

use dreamvm_bif_macro::bif;

#[bif(module = "erlang", name = "foo", arity = 2, cost = "len(arg3)")]
fn bif_foo<'call>(call: &mut dreamvm_bif_traits::NativeCall<'call>, args: dreamvm_bif_traits::BifArgs<'call>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_argument(args, 0).expect("declared argument")
}

fn main() {}
