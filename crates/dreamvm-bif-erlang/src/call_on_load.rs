//! `erlang:call_on_load_function/1`.
//!
//! The pinned OTP is built with the BEAM JIT, where the loader turns a call to
//! this function into an instruction and the BIF itself only reports `badarg`
//! (`erts/emulator/beam/beam_bif_load.c`, `call_on_load_function_1`). DREAM
//! runs `on_load` functions from its own module loader, so no `.beam` call ever
//! reaches the BIF, and a direct call gets the same `badarg` a direct call gets
//! on OTP.

use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatExceptionSpec, CompatNativeCall, CompatOutcome,
};

fn impl_call_on_load_function_1<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.raise(CompatExceptionSpec::Badarg)
}

stateless_bif!(
    cbif_call_on_load_function_1,
    impl_call_on_load_function_1,
    "erlang",
    "call_on_load_function",
    1
);

/// Link anchor retaining this registration in the assembled VM.
pub(crate) fn link_anchor() -> usize {
    core::hint::black_box([cbif_call_on_load_function_1 as *const ()]).len()
}
