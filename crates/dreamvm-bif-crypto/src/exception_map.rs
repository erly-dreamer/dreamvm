//! The canonical map from native-call rejections to Erlang exceptions for the
//! crypto leaves whose failure type is a bare [`ExceptionSpec`].
//!
//! An allocation or capacity refusal is `system_limit`; every other rejection
//! is an implementation fault reported as `rust_panic`.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::RegionSetTermProjectionRejection;

pub(crate) fn raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a rejected crypto request leaves the exception terminal available")
}

pub(crate) fn projection_exception(rejection: RegionSetTermProjectionRejection) -> ExceptionSpec {
    ExceptionSpec::from(rejection)
}

pub(crate) fn access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    ExceptionSpec::from(rejection)
}

pub(crate) fn install_exception(rejection: NativeCallInstallRejection) -> ExceptionSpec {
    ExceptionSpec::from(rejection)
}

pub(crate) fn return_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    bytes: Vec<u8>,
) -> NativeOutcome<'call> {
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}
