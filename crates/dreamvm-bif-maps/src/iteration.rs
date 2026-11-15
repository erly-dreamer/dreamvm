//! Selected lexical `maps:keys/1` and `maps:values/1` snapshot admissions.

use dreamvm_bif_traits::{BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall};
use dreamvm_error::YieldingMapSnapshotRole;
use dreamvm_term::{LexicalTermClass, RegionSetTermProjectionRejection};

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
    const FLATMAP_LIMIT: usize = 32;
    let mut pins: Vec<dreamvm_bif_traits::NativePinned<'call>> = Vec::new();
    let mut fast_pair_count: Option<usize> = None;

    let terminal = args.with_term_ref(0, |map| match map.class()? {
        LexicalTermClass::Map { pairs } => {
            if pairs == 0 {
                fast_pair_count = Some(0);
                return Ok(None);
            }
            if pairs <= FLATMAP_LIMIT && pins.try_reserve_exact(pairs).is_ok() {
                let mut pin_failed = false;
                let visited = map.visit_map_entries(|key, value| {
                    let elem = match role {
                        YieldingMapSnapshotRole::Key => key,
                        YieldingMapSnapshotRole::Value => value,
                        YieldingMapSnapshotRole::Association => return false,
                    };
                    match call.pin(elem) {
                        Ok(pinned) => {
                            pins.push(pinned);
                            true
                        }
                        Err(_) => {
                            pin_failed = true;
                            false
                        }
                    }
                })?;
                if !pin_failed && visited == Some(pairs) && pins.len() == pairs {
                    fast_pair_count = Some(pairs);
                    return Ok(None);
                }
            }
            Ok(Some(Ok(
                dreamvm_bif_traits::NativeOutcome::YieldingBifStart(
                    crate::next::selected_map_enumeration_start(role),
                ),
            )))
        }
        _ => Ok(Some(call.raise_badmap(map))),
    });
    match terminal {
        Ok(Ok(Some(Ok(outcome)))) => outcome,
        Ok(Ok(Some(Err(failure)))) => crate::selected_install_failure(call, failure),
        Ok(Ok(None)) => match fast_pair_count {
            Some(0) => match call.return_nil(args) {
                Ok(outcome) => outcome,
                Err(failure) => crate::selected_install_failure(call, failure),
            },
            Some(count) => {
                match call.return_built_with_pins(args, &[], &pins, move |builder| {
                    let mut list = builder.nil()?;
                    for index in (0..count).rev() {
                        let elem = builder.pinned(index)?;
                        list = builder.cons(elem, list)?;
                    }
                    builder.select(list)
                }) {
                    Ok(outcome) => outcome,
                    Err(_) => dreamvm_bif_traits::NativeOutcome::YieldingBifStart(
                        crate::next::selected_map_enumeration_start(role),
                    ),
                }
            }
            None => dreamvm_bif_traits::NativeOutcome::YieldingBifStart(
                crate::next::selected_map_enumeration_start(role),
            ),
        },
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            crate::selected_raise(call, ExceptionSpec::SystemLimit)
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ))
        | Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => crate::selected_raise(call, ExceptionSpec::RustPanic),
    }
}
