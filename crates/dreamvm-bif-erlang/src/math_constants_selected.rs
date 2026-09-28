//! Selected resident constants from OTP's `math` module.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};

fn constant<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: f64,
) -> NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let value = builder.float(value)?;
        builder.select(value)
    })
    .unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected math constant leaves the exception terminal available")
    })
}

/// Return OTP's `math:pi/0` literal in the selected destination.
#[dreamvm_bif_macro::bif(module = "math", name = "pi", arity = 0, cost = 1)]
pub fn bif_math_pi_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    constant(call, args, std::f64::consts::PI)
}

/// Return OTP's `math:tau/0` literal in the selected destination.
#[dreamvm_bif_macro::bif(module = "math", name = "tau", arity = 0, cost = 1)]
pub fn bif_math_tau_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    constant(call, args, std::f64::consts::TAU)
}
