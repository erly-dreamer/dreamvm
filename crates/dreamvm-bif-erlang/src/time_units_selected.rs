//! Native-clock units returned through the selected lexical BIF boundary.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};

const NATIVE_TIME_UNIT: i64 = 1_000_000_000;

fn return_native_time_unit<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_small(args, NATIVE_TIME_UNIT)
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected time unit leaves the exception terminal available")
        })
}

/// Return nanosecond ticks per second for the native clock.
///
/// OTP's `erts_internal:time_unit/0` is a NIF stub called by `erlang.erl`
/// when converting `native` time values. DREAM's native clock uses the same
/// nanosecond unit.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "time_unit", arity = 0, cost = 1)]
pub fn bif_erts_internal_time_unit_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    return_native_time_unit(call, args)
}

/// Return nanosecond ticks per second for the performance counter.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "perf_counter_unit",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_perf_counter_unit_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    return_native_time_unit(call, args)
}
