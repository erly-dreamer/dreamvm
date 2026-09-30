//! Selected lexical `maps:get/2` and resident map point transaction rows.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
};
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};

/// Selected `maps:get/2` admission and non-map fallback.
///
/// The interpreter preempts a map argument with the resident point-query
/// transaction. This body owns the OTP `{badmap, Map}` result when argument 2
/// is not a map. A map that reaches it is a dispatch invariant failure.
#[dreamvm_bif_macro::bif(module = "maps", name = "get", arity = 2, cost = 1)]
pub fn maps_get_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_map_value_admission(call, args)
}

fn selected_get_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    };
    selected_get_exception(call, exception)
}

fn selected_get_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected maps:get/2 terminal leaves the exception terminal available")
}

/// Inventory row for the selected resident `maps:put/3` transaction.
///
/// The interpreter preempts this row while the source map and arguments retain
/// their resident roots. Reaching the body means that owner transaction was
/// bypassed, so the call fails closed.
#[dreamvm_bif_macro::bif(module = "maps", name = "put", arity = 3, cost = 2)]
pub fn maps_put_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::RustPanic)
        .expect("an unconsumed put/3 row retains its exception terminal")
}

/// Inventory row for the selected resident `maps:update/3` transaction.
///
/// The interpreter preempts this row and settles the exact-key decision under
/// the resident map root. The body is an invariant failure if that route is
/// skipped.
#[dreamvm_bif_macro::bif(module = "maps", name = "update", arity = 3, cost = 2)]
pub fn maps_update_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::RustPanic)
        .expect("an unconsumed update/3 row retains its exception terminal")
}

/// Inventory row for the selected resident `maps:remove/2` transaction.
///
/// The interpreter preempts this row. Reaching the body means the key and map
/// lost their resident owner before the point-delete terminal could run.
#[dreamvm_bif_macro::bif(module = "maps", name = "remove", arity = 2, cost = 2)]
pub fn maps_remove_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::RustPanic)
        .expect("an unconsumed remove/2 row retains its exception terminal")
}

/// Take one exact-key association, returning `error` when it is absent.
///
/// The interpreter retains the found value through its resident point-delete
/// transaction. This body raises `{badmap, Map}` for a non-map operand.
#[dreamvm_bif_macro::bif(module = "maps", name = "take", arity = 2, cost = 2)]
pub fn maps_take_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_map_value_admission(call, args)
}

fn selected_map_value_admission<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(1, |map| match map.class() {
        Ok(LexicalTermClass::Map { .. }) => call.raise(ExceptionSpec::RustPanic),
        Ok(_) => call.raise_badmap(map),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(_) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_get_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_get_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(_) => selected_get_exception(call, ExceptionSpec::RustPanic),
    }
}
