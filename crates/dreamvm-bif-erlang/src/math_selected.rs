//! Native `math` functions over the selected execution word and heap.
//!
//! OTP's `math.erl` calls NIF stubs for these functions. Numeric arguments are
//! projected while the caller owns them; only an `f64` crosses into libm. The
//! result is installed in the caller's destination transaction.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome, TermNumber};

#[cfg(not(feature = "small-integer-math-float"))]
fn argument(args: BifArgs<'_>, index: usize) -> Result<f64, ExceptionSpec> {
    let number = match args.with_term_ref(index, |value| value.as_number()) {
        Ok(Ok(Some(number))) => number,
        Ok(Ok(None)) => return Err(ExceptionSpec::Badarg),
        Ok(Err(rejection)) => return Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
    };
    match number {
        TermNumber::Integer(value) => {
            crate::arith::selected_bigint_to_f64(&value).ok_or(ExceptionSpec::Badarith)
        }
        TermNumber::Float(value) => Ok(value),
    }
}

#[cfg(feature = "small-integer-math-float")]
fn argument(args: BifArgs<'_>, index: usize) -> Result<f64, ExceptionSpec> {
    let number = match args.with_term_ref(index, |value| {
        if let Some(small) = value.as_small() {
            // A Small occupies at most one magnitude limb on the supported
            // 64-bit host: the same single rounding without that allocation.
            return Ok(Some(TermNumber::Float(small as f64)));
        }
        value.as_number()
    }) {
        Ok(Ok(Some(number))) => number,
        Ok(Ok(None)) => return Err(ExceptionSpec::Badarg),
        Ok(Err(rejection)) => return Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
    };
    match number {
        TermNumber::Integer(value) => {
            crate::arith::selected_bigint_to_f64(&value).ok_or(ExceptionSpec::Badarith)
        }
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

/// Selected `math:sin/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "sin", arity = 1, cost = 1)]
pub fn bif_math_sin_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::sin)
}

/// Selected `math:cos/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "cos", arity = 1, cost = 1)]
pub fn bif_math_cos_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::cos)
}

/// Selected `math:tan/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "tan", arity = 1, cost = 1)]
pub fn bif_math_tan_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::tan)
}

/// Selected `math:asin/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "asin", arity = 1, cost = 1)]
pub fn bif_math_asin_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::asin)
}

/// Selected `math:acos/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "acos", arity = 1, cost = 1)]
pub fn bif_math_acos_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::acos)
}

/// Selected `math:atan/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "atan", arity = 1, cost = 1)]
pub fn bif_math_atan_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::atan)
}

/// Selected `math:sinh/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "sinh", arity = 1, cost = 1)]
pub fn bif_math_sinh_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::sinh)
}

/// Selected `math:cosh/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "cosh", arity = 1, cost = 1)]
pub fn bif_math_cosh_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::cosh)
}

/// Selected `math:tanh/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "tanh", arity = 1, cost = 1)]
pub fn bif_math_tanh_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::tanh)
}

/// Selected `math:asinh/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "asinh", arity = 1, cost = 1)]
pub fn bif_math_asinh_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::asinh)
}

/// Selected `math:acosh/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "acosh", arity = 1, cost = 1)]
pub fn bif_math_acosh_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::acosh)
}

/// Selected `math:atanh/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "atanh", arity = 1, cost = 1)]
pub fn bif_math_atanh_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::atanh)
}

/// Selected `math:exp/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "exp", arity = 1, cost = 1)]
pub fn bif_math_exp_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::exp)
}

/// Selected `math:log/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "log", arity = 1, cost = 1)]
pub fn bif_math_log_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::ln)
}

/// Selected `math:log2/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "log2", arity = 1, cost = 1)]
pub fn bif_math_log2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::log2)
}

/// Selected `math:log10/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "log10", arity = 1, cost = 1)]
pub fn bif_math_log10_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::log10)
}

/// Selected `math:sqrt/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "sqrt", arity = 1, cost = 1)]
pub fn bif_math_sqrt_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::sqrt)
}

/// Selected `math:erf/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "erf", arity = 1, cost = 1)]
pub fn bif_math_erf_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, crate::math_libm_ffi::erf)
}

/// Selected `math:erfc/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "erfc", arity = 1, cost = 1)]
pub fn bif_math_erfc_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, crate::math_libm_ffi::erfc)
}

/// Selected `math:ceil/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "ceil", arity = 1, cost = 1)]
pub fn bif_math_ceil_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::ceil)
}

/// Selected `math:floor/1` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "floor", arity = 1, cost = 1)]
pub fn bif_math_floor_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    unary(call, args, f64::floor)
}

/// Selected `math:atan2/2` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "atan2", arity = 2, cost = 1)]
pub fn bif_math_atan2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    binary(call, args, f64::atan2)
}

/// Selected `math:pow/2` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "pow", arity = 2, cost = 1)]
pub fn bif_math_pow_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    binary(call, args, f64::powf)
}

/// Selected `math:fmod/2` NIF.
#[dreamvm_bif_macro::bif(module = "math", name = "fmod", arity = 2, cost = 1)]
pub fn bif_math_fmod_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    binary(call, args, |left, right| left % right)
}
