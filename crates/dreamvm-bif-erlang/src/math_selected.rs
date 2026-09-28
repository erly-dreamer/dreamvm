//! Native `math` functions over the selected execution word and heap.
//!
//! OTP's `math.erl` calls NIF stubs for these functions. Numeric arguments are
//! projected while the caller owns them; only an `f64` crosses into libm. The
//! result is installed in the caller's destination transaction.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome, TermNumber};
use dreamvm_term::bigint_to_f64;

fn argument(args: BifArgs<'_>, index: usize) -> Result<f64, ExceptionSpec> {
    let number = match args.with_term_ref(index, |value| value.as_number()) {
        Ok(Ok(Some(number))) => number,
        Ok(Ok(None)) => return Err(ExceptionSpec::Badarg),
        Ok(Err(rejection)) => return Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
    };
    match number {
        TermNumber::Integer(value) => bigint_to_f64(&value).ok_or(ExceptionSpec::Badarith),
        TermNumber::Float(value) => Ok(value),
    }
}

fn result<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: Result<f64, ExceptionSpec>,
) -> NativeOutcome<'call> {
    let value = match value {
        Ok(value) if value.is_finite() => value,
        Ok(_) => {
            return call
                .raise(ExceptionSpec::Badarith)
                .expect("nonfinite math result leaves the exception terminal available");
        }
        Err(exception) => {
            return call
                .raise(exception)
                .expect("rejected math argument leaves the exception terminal available");
        }
    };
    match call.return_built(args, &[], move |builder| {
        let value = builder.float(value)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected math build leaves the exception terminal available"),
    }
}

fn unary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    operation: fn(f64) -> f64,
) -> NativeOutcome<'call> {
    result(call, args, argument(args, 0).map(operation))
}

fn binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    operation: fn(f64, f64) -> f64,
) -> NativeOutcome<'call> {
    result(
        call,
        args,
        argument(args, 0).and_then(|left| argument(args, 1).map(|right| operation(left, right))),
    )
}

macro_rules! unary_math {
    ($rust_name:ident, $otp_name:literal, $operation:expr) => {
        #[doc = concat!("Selected `math:", $otp_name, "/1` NIF.")]
        #[dreamvm_bif_macro::bif(module = "math", name = $otp_name, arity = 1, cost = 1)]
        pub fn $rust_name<'call>(
            call: &mut NativeCall<'call>,
            args: BifArgs<'call>,
        ) -> NativeOutcome<'call> {
            unary(call, args, $operation)
        }
    };
}

macro_rules! binary_math {
    ($rust_name:ident, $otp_name:literal, $operation:expr) => {
        #[doc = concat!("Selected `math:", $otp_name, "/2` NIF.")]
        #[dreamvm_bif_macro::bif(module = "math", name = $otp_name, arity = 2, cost = 1)]
        pub fn $rust_name<'call>(
            call: &mut NativeCall<'call>,
            args: BifArgs<'call>,
        ) -> NativeOutcome<'call> {
            binary(call, args, $operation)
        }
    };
}

unary_math!(bif_math_sin_selected, "sin", f64::sin);
unary_math!(bif_math_cos_selected, "cos", f64::cos);
unary_math!(bif_math_tan_selected, "tan", f64::tan);
unary_math!(bif_math_asin_selected, "asin", f64::asin);
unary_math!(bif_math_acos_selected, "acos", f64::acos);
unary_math!(bif_math_atan_selected, "atan", f64::atan);
binary_math!(bif_math_atan2_selected, "atan2", f64::atan2);
unary_math!(bif_math_sinh_selected, "sinh", f64::sinh);
unary_math!(bif_math_cosh_selected, "cosh", f64::cosh);
unary_math!(bif_math_tanh_selected, "tanh", f64::tanh);
unary_math!(bif_math_asinh_selected, "asinh", f64::asinh);
unary_math!(bif_math_acosh_selected, "acosh", f64::acosh);
unary_math!(bif_math_atanh_selected, "atanh", f64::atanh);
unary_math!(bif_math_exp_selected, "exp", f64::exp);
unary_math!(bif_math_log_selected, "log", f64::ln);
unary_math!(bif_math_log2_selected, "log2", f64::log2);
unary_math!(bif_math_log10_selected, "log10", f64::log10);
binary_math!(bif_math_pow_selected, "pow", f64::powf);
unary_math!(bif_math_sqrt_selected, "sqrt", f64::sqrt);
unary_math!(bif_math_erf_selected, "erf", crate::math_libm_ffi::erf);
unary_math!(bif_math_erfc_selected, "erfc", crate::math_libm_ffi::erfc);
unary_math!(bif_math_ceil_selected, "ceil", f64::ceil);
unary_math!(bif_math_floor_selected, "floor", f64::floor);
binary_math!(bif_math_fmod_selected, "fmod", |left, right| left % right);
