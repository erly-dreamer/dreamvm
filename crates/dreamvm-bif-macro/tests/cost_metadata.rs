//! Executable contract for the cold cost metadata emitted by `#[bif]`.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_bif_traits::{
    BifCostMetadata, BifRegistration, BifSchedule, BifVisibility, DeclaredBifCostKind,
    DeclaredBifCostProvenance, NativeAuthoringSurface, ReductionChargeOwner,
};
use dreamvm_process::{ProcessBifContext, SelectedProcessBifRegistration};
use dreamvm_term::Pid;

const MODULE: &str = "cost_metadata_test";
const SHARED_COST: u32 = 9;

#[bif(module = "cost_metadata_test", name = "default_descriptor", arity = 0)]
fn default_descriptor<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(
    module = "cost_metadata_test",
    name = "body",
    arity = 0,
    cost = 3,
    charge_owner = "body"
)]
fn body_owned<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(
    module = "cost_metadata_test",
    name = "continuation",
    arity = 0,
    cost = 4,
    charge_owner = "continuation"
)]
fn continuation_owned<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(
    module = "cost_metadata_test",
    name = "intercept",
    arity = 0,
    cost = 5,
    charge_owner = "intercept"
)]
fn intercept_owned<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(
    module = "cost_metadata_test",
    name = "dirty_cpu",
    arity = 0,
    cost = 6,
    schedule = "dirty_cpu",
    wants_process = true,
    __dreamvm_authoring = "rustler"
)]
fn dirty_cpu<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(
    module = "cost_metadata_test",
    name = "dirty_io",
    arity = 0,
    cost = 7,
    schedule = "dirty_io",
    wants_process = true,
    __dreamvm_authoring = "rustler"
)]
fn dirty_io<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(module = "cost_metadata_test", name = "const_path", arity = 0, cost = SHARED_COST)]
fn const_path<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(
    module = "cost_metadata_test",
    name = "dynamic",
    arity = 1,
    cost = "len(arg1) / 4 + 1"
)]
fn dynamic<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(
    module = "cost_metadata_test",
    name = "constant_arithmetic",
    arity = 0,
    cost = "2 * 4"
)]
fn constant_arithmetic<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(
    module = "cost_metadata_test",
    name = "private_helper",
    arity = 0,
    visibility = "private_nif"
)]
fn private_helper<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

#[bif(
    module = "cost_metadata_process_test",
    name = "process",
    arity = 0,
    charge_owner = "body",
    wants_process = true
)]
fn process_owned<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    call.return_small(args, 11)
        .expect("callback build reservation")
}

fn registration(function: &str) -> BifRegistration {
    inventory::iter::<BifRegistration>()
        .find(|reg| reg.module == MODULE && reg.function == function)
        .copied()
        .unwrap_or_else(|| panic!("missing generated registration for {MODULE}:{function}/0"))
}

fn assert_metadata(
    actual: BifCostMetadata,
    origin: DeclaredBifCostProvenance,
    charge_owner: ReductionChargeOwner,
    schedule: BifSchedule,
) {
    assert_eq!(actual.declared_provenance, origin);
    assert_eq!(actual.charge_owner, charge_owner);
    assert_eq!(actual.schedule, schedule);
    assert_eq!(actual.authoring_surface, NativeAuthoringSurface::DreamBif);
}

#[test]
fn plain_registrations_preserve_defaults_owners_schedules_and_costs() {
    let default = registration("default_descriptor");
    assert_eq!(default.visibility, BifVisibility::Public);
    assert_eq!(default.cost_model.constant(), Some(1));
    assert_eq!(
        default.cost_metadata.declared_cost_kind,
        DeclaredBifCostKind::Default
    );
    assert_eq!(default.cost_metadata.declared_cost, None);
    assert_metadata(
        default.cost_metadata,
        DeclaredBifCostProvenance::Default,
        ReductionChargeOwner::DispatchDescriptor,
        BifSchedule::Normal,
    );

    for (function, cost, owner) in [
        ("body", 3, ReductionChargeOwner::DispatchDescriptorAndBody),
        (
            "continuation",
            4,
            ReductionChargeOwner::DispatchDescriptorAndContinuation,
        ),
        ("intercept", 5, ReductionChargeOwner::RuntimeIntercept),
    ] {
        let reg = registration(function);
        assert_eq!(reg.cost_model.constant(), Some(cost));
        assert_eq!(
            reg.cost_metadata.declared_cost_kind,
            DeclaredBifCostKind::Literal
        );
        assert_eq!(
            reg.cost_metadata.declared_cost,
            Some(cost.to_string().as_str())
        );
        assert_metadata(
            reg.cost_metadata,
            DeclaredBifCostProvenance::Explicit,
            owner,
            BifSchedule::Normal,
        );
    }

    let const_path = registration("const_path");
    assert_eq!(const_path.cost_model.constant(), Some(SHARED_COST));
    assert_eq!(
        const_path.cost_metadata.declared_cost_kind,
        DeclaredBifCostKind::ConstPath
    );
    assert_eq!(const_path.cost_metadata.declared_cost, Some("SHARED_COST"));

    let dynamic = registration("dynamic");
    assert_eq!(dynamic.cost_model.expression(), Some("len(arg1) / 4 + 1"));
    assert_eq!(
        dynamic.cost_metadata.declared_cost_kind,
        DeclaredBifCostKind::DynamicDsl
    );
    assert_eq!(dynamic.cost_metadata.declared_cost, None);

    let arithmetic = registration("constant_arithmetic");
    assert_eq!(arithmetic.cost_model.constant(), None);
    assert_eq!(arithmetic.cost_model.expression(), Some("2 * 4"));

    let private = registration("private_helper");
    assert_eq!(private.visibility, BifVisibility::PrivateNif);
}

#[test]
fn process_and_dirty_registrations_preserve_cold_metadata() {
    let process = inventory::iter::<SelectedProcessBifRegistration>()
        .find(|reg| reg.module == "cost_metadata_process_test" && reg.function == "process")
        .expect("generated process registration");
    assert_eq!(process.cost_model.constant(), Some(1));
    assert_metadata(
        process.cost_metadata,
        DeclaredBifCostProvenance::Default,
        ReductionChargeOwner::DispatchDescriptorAndBody,
        BifSchedule::Normal,
    );

    for (function, cost, schedule) in [
        ("dirty_cpu", 6, BifSchedule::DirtyCpu),
        ("dirty_io", 7, BifSchedule::DirtyIo),
    ] {
        let reg = inventory::iter::<SelectedProcessBifRegistration>()
            .find(|reg| reg.module == MODULE && reg.function == function)
            .expect("generated Rustler worker purpose");
        assert_eq!(reg.cost_model.constant(), Some(cost));
        assert_eq!(reg.cost_metadata.schedule, schedule);
        assert_eq!(
            reg.cost_metadata.authoring_surface,
            NativeAuthoringSurface::Rustler
        );
    }
}
