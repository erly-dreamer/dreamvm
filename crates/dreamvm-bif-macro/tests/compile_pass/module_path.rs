//! Constant paths determine module identity without sibling-item inspection.
use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
const BARE_MODULE: &str = "erlang";
const QUALIFIED_MODULE: &str = "lists";
#[bif(module = BARE_MODULE, arity = 1)]
fn echo<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
#[bif(module = crate::QUALIFIED_MODULE, arity = 1)]
fn reverse<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
fn main() {
    assert_eq!(ECHO_MODULE, "erlang");
    assert_eq!(REVERSE_MODULE, "lists");
}
