//! Selected private `crypto:do_exor/2` leaf.
//!
//! OTP's `crypto:exor/2` bytecode flattens both iodata arguments and chunks
//! large requests before calling this NIF. The leaf therefore receives two
//! whole binaries and keeps the NIF's equal-length validation and bytewise
//! XOR result.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};

fn raise<'call>(call: &mut NativeCall<'call>, reason: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a rejected XOR request leaves the exception terminal available")
}

fn projection_exception(rejection: RegionSetTermProjectionRejection) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        RegionSetTermProjectionRejection::OwnerStorageMalformed
        | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
        | RegionSetTermProjectionRejection::TraversalControlMismatch => ExceptionSpec::RustPanic,
    }
}

fn access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => projection_exception(rejection),
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    }
}

fn install_exception(rejection: NativeCallInstallRejection) -> ExceptionSpec {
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

/// XOR equal-length binary chunks after OTP's public wrapper validates iodata.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "do_exor",
    arity = 2,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_do_exor_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let result = match args.with_term_ref_pair(0, 1, |left, right| {
        left.with_binary_bytes(|first| {
            right
                .with_binary_bytes(|second| {
                    if first.len() != second.len() {
                        return Err(ExceptionSpec::Badarg);
                    }
                    let mut result = Vec::new();
                    result
                        .try_reserve_exact(first.len())
                        .map_err(|_| ExceptionSpec::SystemLimit)?;
                    result.extend(first.iter().zip(second).map(|(a, b)| a ^ b));
                    Ok(result)
                })
                .map_err(projection_exception)?
                .ok_or(ExceptionSpec::Badarg)?
        })
        .map_err(projection_exception)?
        .ok_or(ExceptionSpec::Badarg)?
    }) {
        Ok(Ok(result)) => result,
        Ok(Err(exception)) => return raise(call, exception),
        Err(rejection) => return raise(call, access_exception(rejection)),
    };
    match call.return_binary(args, result) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}
