//! Compile the resident callback registration at distinct BEAM arities.
use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
#[bif(module = "demo", arity = 0, wants_process = true)]
fn caller<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("registered callback reservation")
}
#[bif(module = "demo", arity = 1, wants_process = true, cost = "len(arg1)")]
fn echo<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
#[bif(module = "demo", arity = 3, wants_process = true)]
fn triple<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    call.return_argument(args, 0)
        .expect("registered callback reservation")
}
fn main() {
    let _: dreamvm_process::SelectedProcessBifFn = caller_shim;
    let _: dreamvm_process::SelectedProcessBifFn = echo_shim;
    let _: dreamvm_process::SelectedProcessBifFn = triple_shim;
    let _: dreamvm_bif_traits::BifDeclaration = CALLER_BIF;
    assert_eq!(TRIPLE_ARITY, 3);
}
