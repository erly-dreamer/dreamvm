//! The private `crypto:hash_equals_nif/2` binary comparison leaf.
//!
//! OTP's public `hash_equals/2` stays in `crypto.beam` and delegates to this
//! NIF stub. The C implementation inspects two binaries, rejects unequal
//! lengths with `badarg`, then compares every byte with `CRYPTO_memcmp`.

use std::sync::atomic::{Ordering, compiler_fence};

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::RegionSetTermProjectionRejection;

fn raise<'call>(call: &mut NativeCall<'call>, reason: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a rejected hash comparison leaves the exception terminal available")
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
            dreamvm_term::RegionSetTermBuildRejection::Allocation
            | dreamvm_term::RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    }
}

/// Compare exactly two whole binaries without a content-dependent early exit.
///
/// `crypto.beam:hash_equals/2` calls this private NIF. A non-binary or a size
/// mismatch raises `badarg` rather than returning `false`.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_equals_nif",
    arity = 2,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_hash_equals_nif_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let pair = match args.with_term_ref_pair(0, 1, |left, right| {
        let first = left.as_binary_bytes()?;
        let second = if first.is_some() {
            right.as_binary_bytes()?
        } else {
            None
        };
        Ok::<_, RegionSetTermProjectionRejection>((first, second))
    }) {
        Ok(Ok(pair)) => pair,
        Ok(Err(rejection)) => return raise(call, projection_exception(rejection)),
        Err(rejection) => return raise(call, access_exception(rejection)),
    };
    let (Some(left), Some(right)) = pair else {
        return raise(call, ExceptionSpec::Badarg);
    };
    if left.len() != right.len() {
        return raise(call, ExceptionSpec::Badarg);
    }
    let equal = constant_time_eq(&left, &right);
    match call.return_bool(args, equal) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    debug_assert_eq!(left.len(), right.len());
    let mut difference = 0_u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    compiler_fence(Ordering::SeqCst);
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::constant_time_eq;

    #[test]
    fn comparison_reads_full_equal_length() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"xbc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
    }
}
