//! Selected private modular exponentiation NIF called by `crypto.beam:mod_pow/3`.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
use num_bigint::BigUint;
use num_traits::Zero;

fn raise<'call>(call: &mut NativeCall<'call>, reason: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a rejected modular exponentiation leaves the exception terminal available")
}

fn read_binary(args: BifArgs<'_>, index: usize) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_binary_bytes()) {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => Err(ExceptionSpec::SystemLimit),
        Ok(Err(_)) => Err(ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

fn return_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    bytes: Vec<u8>,
) -> NativeOutcome<'call> {
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(
            NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ),
        ) => raise(call, ExceptionSpec::SystemLimit),
        Err(_) => raise(call, ExceptionSpec::RustPanic),
    }
}

/// OTP `bn.c:mod_exp_nif` accepts three unsigned big-endian binaries and a
/// result-format selector. Format 0 returns a plain binary. Format 4 returns
/// an SSH mpint with a four-byte length and a sign-protecting zero when needed.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "mod_exp_nif",
    arity = 4,
    cost = 50,
    visibility = "private_nif"
)]
pub fn bif_mod_exp_nif_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let base = match read_binary(args, 0) {
        Ok(Some(bytes)) if bytes.len() <= i32::MAX as usize => bytes,
        Ok(_) => return raise(call, ExceptionSpec::Badarg),
        Err(reason) => return raise(call, reason),
    };
    let exponent = match read_binary(args, 1) {
        Ok(Some(bytes)) if bytes.len() <= i32::MAX as usize => bytes,
        Ok(_) => return raise(call, ExceptionSpec::Badarg),
        Err(reason) => return raise(call, reason),
    };
    let modulus = match read_binary(args, 2) {
        Ok(Some(bytes)) if bytes.len() <= i32::MAX as usize => bytes,
        Ok(_) => return raise(call, ExceptionSpec::Badarg),
        Err(reason) => return raise(call, reason),
    };
    let format = match args.with_term_ref(3, |value| value.as_small()) {
        Ok(Some(format @ (0 | 4))) => format,
        Ok(_) => return raise(call, ExceptionSpec::Badarg),
        Err(_) => return raise(call, ExceptionSpec::RustPanic),
    };

    let modulus = BigUint::from_bytes_be(&modulus);
    if modulus.is_zero() {
        return raise(call, ExceptionSpec::Badarg);
    }
    let result = BigUint::from_bytes_be(&base).modpow(&BigUint::from_bytes_be(&exponent), &modulus);
    let digits = if result.is_zero() {
        Vec::new()
    } else {
        result.to_bytes_be()
    };
    if digits.len() > (i32::MAX as usize / 8) {
        return raise(call, ExceptionSpec::Badarg);
    }
    if format == 0 {
        return return_binary(call, args, digits);
    }

    let extra_zero = digits.first().is_some_and(|byte| byte & 0x80 != 0);
    let encoded_len = digits.len() + usize::from(extra_zero);
    let Ok(encoded_len_u32) = u32::try_from(encoded_len) else {
        return raise(call, ExceptionSpec::Badarg);
    };
    let mut encoded = Vec::new();
    if encoded.try_reserve_exact(4 + encoded_len).is_err() {
        return raise(call, ExceptionSpec::SystemLimit);
    }
    encoded.extend_from_slice(&encoded_len_u32.to_be_bytes());
    if extra_zero {
        encoded.push(0);
    }
    encoded.extend_from_slice(&digits);
    return_binary(call, args, encoded)
}
