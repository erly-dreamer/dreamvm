//! Compile lexical stateless registration and dynamic cost callbacks.
use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
#[bif(module = "erlang", arity = 1, cost = 1)]
fn echo<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
#[bif(module = "lists", arity = 1, cost = "len(arg1) / 16")]
fn flatlen<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
#[bif(module = "lists", arity = 2, cost = "len(arg1) * len(arg2) + 1")]
fn zip<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
fn main() {
    let _: dreamvm_bif_traits::BifFn = echo_shim;
    let _: dreamvm_bif_traits::BifCostFn = flatlen_selected_cost;
    let _: dreamvm_bif_traits::BifCostFn = zip_selected_cost;
    assert_eq!(ECHO_ARITY, 1);
}
