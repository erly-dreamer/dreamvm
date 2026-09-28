//! Selected private `crypto:strong_rand_bytes_nif/1` producer.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::RegionSetTermBuildRejection;
use ring::rand::SecureRandom;

fn raise<'call>(call: &mut NativeCall<'call>, reason: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a rejected random-byte request leaves the exception terminal available")
}

fn return_false<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    match call.return_bool(args, false) {
        Ok(outcome) => outcome,
        Err(_) => raise(call, ExceptionSpec::SystemLimit),
    }
}

/// Produce random bytes through the same private stub OTP's wrapper invokes.
///
/// `rand.c` accepts an unsigned count up to `INT_MAX`. It returns `false` on
/// allocation or entropy failure; `crypto.beam:strong_rand_bytes/1` converts
/// that value to `error:low_entropy`.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "strong_rand_bytes_nif",
    arity = 1,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_strong_rand_bytes_nif_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let count = match args.with_term_ref(0, |value| value.as_small()) {
        Ok(Some(count)) if (0..=i64::from(i32::MAX)).contains(&count) => count as usize,
        Ok(_) => return raise(call, ExceptionSpec::Badarg),
        Err(BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return raise(call, ExceptionSpec::SystemLimit),
        Err(_) => return raise(call, ExceptionSpec::RustPanic),
    };

    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(count).is_err() {
        return return_false(call, args);
    }
    bytes.resize(count, 0);
    if crate::rand::system_random().fill(&mut bytes).is_err() {
        return return_false(call, args);
    }
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(
            NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ),
        ) => return_false(call, args),
        Err(_) => raise(call, ExceptionSpec::RustPanic),
    }
}
