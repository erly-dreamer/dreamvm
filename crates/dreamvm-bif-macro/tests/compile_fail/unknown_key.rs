//! Compile-fail: `#[bif]` with an unrecognised key.

use dreamvm_bif_macro::bif;

#[bif(module = "erlang", name = "abs", arity = 1, cost = 1, trapping = true)]
fn bif_abs<'call>(call: &mut dreamvm_bif_traits::NativeCall<'call>, args: dreamvm_bif_traits::BifArgs<'call>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_argument(args, 0).expect("declared argument")
}

fn main() {}
