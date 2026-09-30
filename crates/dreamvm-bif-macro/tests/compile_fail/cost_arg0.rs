//! Compile-fail: DSL cost expression with `arg0` (invalid; 1-indexed).

use dreamvm_bif_macro::bif;

#[bif(module = "lists", name = "length", arity = 1, cost = "len(arg0)")]
fn bif_length<'call>(call: &mut dreamvm_bif_traits::NativeCall<'call>, args: dreamvm_bif_traits::BifArgs<'call>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_argument(args, 0).expect("declared argument")
}

fn main() {}
