//! The canonical map from native-call rejections to Erlang exceptions for the
//! crypto leaves whose failure type is a bare [`ExceptionSpec`].
//!
//! An allocation or capacity refusal is `system_limit`; every other rejection
//! is an implementation fault reported as `rust_panic`.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};

pub(crate) fn raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a rejected crypto request leaves the exception terminal available")
}

pub(crate) fn projection_exception(rejection: RegionSetTermProjectionRejection) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        RegionSetTermProjectionRejection::OwnerStorageMalformed
        | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
        | RegionSetTermProjectionRejection::TraversalControlMismatch => ExceptionSpec::RustPanic,
    }
}

pub(crate) fn access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => projection_exception(rejection),
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    }
}

pub(crate) fn install_exception(rejection: NativeCallInstallRejection) -> ExceptionSpec {
    match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    }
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
