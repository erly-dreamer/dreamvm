//! Selected private random NIF leaves behind OTP's `crypto.beam` wrappers.

use std::sync::OnceLock;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
use num_bigint::BigUint;
use num_traits::Zero;
use ring::rand::{SecureRandom, SystemRandom};

fn system_random() -> &'static SystemRandom {
    static RNG: OnceLock<SystemRandom> = OnceLock::new();
    RNG.get_or_init(SystemRandom::new)
}

fn raise<'call>(call: &mut NativeCall<'call>, reason: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a rejected random request leaves the exception terminal available")
}

fn return_false<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    match call.return_bool(args, false) {
        Ok(outcome) => outcome,
        Err(_) => raise(call, ExceptionSpec::SystemLimit),
    }
}

fn access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::Projection(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    }
}

fn binary_install_is_allocation(rejection: &NativeCallInstallRejection) -> bool {
    matches!(
        rejection,
        NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity
            )
    )
}

fn read_binary_arg(args: BifArgs<'_>, index: usize) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_binary_bytes()) {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => Err(ExceptionSpec::SystemLimit),
        Ok(Err(_)) => Err(ExceptionSpec::RustPanic),
        Err(rejection) => Err(access_exception(rejection)),
    }
}

/// Sample an integer below a positive bound. The callers select the
/// OTP-specific terminal on allocation or entropy failure.
fn rand_below(bound: &BigUint) -> Option<BigUint> {
    if bound.is_zero() {
        return None;
    }
    let byte_len = usize::try_from(bound.bits().div_ceil(8)).ok()?;
    let extra_bits = byte_len
        .checked_mul(8)?
        .checked_sub(bound.bits() as usize)?;
    let mask = 0xff_u8 >> extra_bits;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(byte_len).ok()?;
    bytes.resize(byte_len, 0);
    loop {
        system_random().fill(&mut bytes).ok()?;
        bytes[0] &= mask;
        let candidate = BigUint::from_bytes_be(&bytes);
        if candidate < *bound {
            return Some(candidate);
        }
    }
}

fn bn_bytes(value: &BigUint) -> Vec<u8> {
    if value.is_zero() {
        Vec::new()
    } else {
        value.to_bytes_be()
    }
}

/// OTP `rand.c` accepts an unsigned count through `INT_MAX` and returns
/// `false` on allocation or entropy failure. The public wrapper owns
/// `low_entropy`.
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
        Err(rejection) => return raise(call, access_exception(rejection)),
    };

    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(count).is_err() {
        return return_false(call, args);
    }
    bytes.resize(count, 0);
    if system_random().fill(&mut bytes).is_err() {
        return return_false(call, args);
    }
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(rejection) if binary_install_is_allocation(&rejection) => return_false(call, args),
        Err(_) => raise(call, ExceptionSpec::RustPanic),
    }
}

/// OTP `rand.c` returns a minimal unsigned binary. A zero range returns
/// `false`, which the public wrapper translates to `badarg`.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "strong_rand_range_nif",
    arity = 1,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_strong_rand_range_nif_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let range = match read_binary_arg(args, 0) {
        Ok(Some(bytes)) if bytes.len() <= i32::MAX as usize => bytes,
        Ok(_) => return raise(call, ExceptionSpec::Badarg),
        Err(reason) => return raise(call, reason),
    };
    let bound = BigUint::from_bytes_be(&range);
    let Some(result) = rand_below(&bound) else {
        return return_false(call, args);
    };
    match call.return_binary(args, bn_bytes(&result)) {
        Ok(outcome) => outcome,
        Err(rejection) if binary_install_is_allocation(&rejection) => return_false(call, args),
        Err(_) => raise(call, ExceptionSpec::RustPanic),
    }
}

/// OTP `bn.c:get_bn_from_mpint` checks a signed 32-bit length but imports
/// the payload with `BN_bin2bn`, without a sign interpretation.
fn unsigned_mpint(bytes: &[u8]) -> Option<BigUint> {
    if bytes.len() < 4 || bytes.len() > i32::MAX as usize - 4 {
        return None;
    }
    let length = i32::from_be_bytes(bytes[..4].try_into().ok()?);
    if length < 0 || length as usize != bytes.len() - 4 {
        return None;
    }
    Some(BigUint::from_bytes_be(&bytes[4..]))
}

/// OTP `rand.c` maps every `rand_uniform_nif/2` failure to `badarg`,
/// including an empty interval, allocation failure, and entropy failure.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "rand_uniform_nif",
    arity = 2,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_rand_uniform_nif_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let from = match read_binary_arg(args, 0) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return raise(call, ExceptionSpec::Badarg),
        Err(reason) => return raise(call, reason),
    };
    let to = match read_binary_arg(args, 1) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return raise(call, ExceptionSpec::Badarg),
        Err(reason) => return raise(call, reason),
    };
    let (Some(from), Some(to)) = (unsigned_mpint(&from), unsigned_mpint(&to)) else {
        return raise(call, ExceptionSpec::Badarg);
    };
    if from >= to {
        return raise(call, ExceptionSpec::Badarg);
    }
    let Some(offset) = rand_below(&(&to - &from)) else {
        return raise(call, ExceptionSpec::Badarg);
    };
    let result = bn_bytes(&(from + offset));
    let Ok(length) = u32::try_from(result.len()) else {
        return raise(call, ExceptionSpec::Badarg);
    };
    let mut mpint = Vec::new();
    if mpint.try_reserve_exact(result.len() + 4).is_err() {
        return raise(call, ExceptionSpec::Badarg);
    }
    mpint.extend_from_slice(&length.to_be_bytes());
    mpint.extend_from_slice(&result);
    match call.return_binary(args, mpint) {
        Ok(outcome) => outcome,
        Err(rejection) if binary_install_is_allocation(&rejection) => {
            raise(call, ExceptionSpec::Badarg)
        }
        Err(_) => raise(call, ExceptionSpec::RustPanic),
    }
}
