//! Group module and capability stamping preserves per-callback overrides and plain helpers.
use dreamvm_bif_macro::{bif, bif_module};
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
bif_module! { module: "erlang",
#[bif(arity = 1)]
fn echo<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0).expect("registered callback reservation")
}
#[bif(module = "lists", arity = 1, cost = "len(arg1)")]
fn reverse<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0).expect("registered callback reservation")
}
#[dreamvm_bif_macro::bif(arity = 1)]
fn qualified<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0).expect("registered callback reservation")
}
mod nested {
    use super::*;
    #[bif(arity = 1)]
    pub fn inner<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
        call.return_argument(args, 0).expect("registered callback reservation")
    }
}
fn helper(value: i64) -> i64 { value + 1 }
}
bif_module! { module: "demo", capability: "test",
#[bif(arity = 1)]
fn probe<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_argument(args, 0).expect("registered callback reservation")
}
}
fn main() {
    assert_eq!(ECHO_MODULE, "erlang");
    assert_eq!(REVERSE_MODULE, "lists");
    assert_eq!(QUALIFIED_MODULE, "erlang");
    assert_eq!(nested::INNER_MODULE, "erlang");
    assert_eq!(PROBE_MODULE, "demo");
    assert_eq!(helper(1), 2);
}
