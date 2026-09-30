//! A statement binds the default module; per-callback overrides remain local.
use dreamvm_bif_macro::{bif, bif_module};
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
bif_module!("erlang");
#[bif(arity = 1)]
fn echo<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
#[bif(module = "lists", arity = 1, cost = "len(arg1)")]
fn reverse<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
fn main() {
    assert_eq!(ECHO_MODULE, "erlang");
    assert_eq!(REVERSE_MODULE, "lists");
}
