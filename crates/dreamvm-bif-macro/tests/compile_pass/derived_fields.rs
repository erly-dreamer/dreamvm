//! Name and cost defaults preserve the explicitly declared BEAM arity.
use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
#[bif(module = "demo", arity = 2)]
fn echo<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
#[bif(module = "demo", arity = 2, name = "+")]
fn plus<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
#[bif(module = "demo", arity = 0)]
fn noop<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("registered callback reservation")
}
fn main() {
    assert_eq!(ECHO_NAME, "echo");
    assert_eq!(ECHO_ARITY, 2);
    assert_eq!(PLUS_NAME, "+");
    assert_eq!(NOOP_ARITY, 0);
}
