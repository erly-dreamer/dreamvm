//! Selected lexical `maps:keys/1` and `maps:values/1` snapshot admissions.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
};
use dreamvm_error::YieldingMapSnapshotRole;
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};

/// Start a reverse snapshot of the map keys in representation order.
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "keys",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn maps_keys_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_map_snapshot(call, args, YieldingMapSnapshotRole::Key)
}

/// Start a reverse snapshot of the map values in the matching order.
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "values",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn maps_values_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_map_snapshot(call, args, YieldingMapSnapshotRole::Value)
}

fn selected_map_snapshot<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    role: YieldingMapSnapshotRole,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(0, |map| match map.class() {
        Ok(LexicalTermClass::Map { .. }) => {
            Ok(dreamvm_bif_traits::NativeOutcome::YieldingBifStart(
                crate::snapshot::selected_map_snapshot_start(role),
            ))
        }
        Ok(_) => call.raise_badmap(map),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_map_snapshot_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_map_snapshot_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_map_snapshot_exception(call, ExceptionSpec::RustPanic),
    }
}

fn selected_map_snapshot_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_map_snapshot_exception(call, exception)
}

fn selected_map_snapshot_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected map snapshot terminal leaves the exception slot available")
}
