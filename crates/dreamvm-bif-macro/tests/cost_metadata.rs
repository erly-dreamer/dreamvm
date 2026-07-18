//! Executable contract for the cold cost metadata emitted by `#[bif]`.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::EnvOps;
use dreamvm_error::{
    BifCostMetadata, BifRegistration, BifSchedule, CostOrigin, ReductionChargeOwner,
};
use dreamvm_process::{ProcessBifRegistration, ProcessTable};
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::{Pid, Term};

const MODULE: &str = "cost_metadata_test";

#[bif(module = "cost_metadata_test", name = "default_descriptor", arity = 0)]
fn default_descriptor() -> i64 {
    11
}

#[bif(
    module = "cost_metadata_test",
    name = "body",
    arity = 0,
    cost = 3,
    charge_owner = "body"
)]
fn body_owned() -> i64 {
    12
}

#[bif(
    module = "cost_metadata_test",
    name = "continuation",
    arity = 0,
    cost = 4,
    charge_owner = "continuation"
)]
fn continuation_owned() -> i64 {
    13
}

#[bif(
    module = "cost_metadata_test",
    name = "intercept",
    arity = 0,
    cost = 5,
    charge_owner = "intercept"
)]
fn intercept_owned() -> i64 {
    14
}

#[bif(
    module = "cost_metadata_test",
    name = "dirty_cpu",
    arity = 0,
    cost = 6,
    schedule = "dirty_cpu"
)]
fn dirty_cpu(_cancel: CancelToken) -> i64 {
    15
}

#[bif(
    module = "cost_metadata_test",
    name = "dirty_io",
    arity = 0,
    cost = 7,
    schedule = "dirty_io"
)]
fn dirty_io(_cancel: CancelToken) -> i64 {
    16
}

#[bif(
    module = "cost_metadata_process_test",
    name = "process",
    arity = 0,
    charge_owner = "body",
    wants_process = true
)]
fn process_owned(_caller: &Pid, _table: &mut ProcessTable) -> Term {
    Term::nil()
}

#[bif(
    module = "cost_metadata_env_test",
    name = "env",
    arity = 0,
    cost = 8,
    charge_owner = "continuation",
    wants_env = true
)]
fn env_owned(_env: &mut dyn EnvOps) -> Term {
    Term::nil()
}

fn registration(function: &str) -> BifRegistration {
    inventory::iter::<BifRegistration>()
        .find(|reg| reg.module == MODULE && reg.function == function)
        .copied()
        .unwrap_or_else(|| panic!("missing generated registration for {MODULE}:{function}/0"))
}

fn assert_metadata(
    actual: BifCostMetadata,
    origin: CostOrigin,
    charge_owner: ReductionChargeOwner,
    schedule: BifSchedule,
) {
    assert_eq!(actual, BifCostMetadata::new(origin, charge_owner, schedule));
}

#[test]
fn plain_registrations_preserve_defaults_owners_schedules_and_costs() {
    let default = registration("default_descriptor");
    assert_eq!(default.cost, 1);
    assert_metadata(
        default.cost_metadata,
        CostOrigin::Default,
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
        assert_eq!(reg.cost, cost);
        assert_metadata(
            reg.cost_metadata,
            CostOrigin::Explicit,
            owner,
            BifSchedule::Normal,
        );
    }

    for (function, cost, schedule) in [
        ("dirty_cpu", 6, BifSchedule::DirtyCpu),
        ("dirty_io", 7, BifSchedule::DirtyIo),
    ] {
        let reg = registration(function);
        assert_eq!(reg.cost, cost);
        assert_metadata(
            reg.cost_metadata,
            CostOrigin::Explicit,
            ReductionChargeOwner::DispatchDescriptor,
            schedule,
        );
    }

    let module_entries = inventory::iter::<BifRegistration>()
        .filter(|reg| reg.module == MODULE)
        .count();
    assert_eq!(
        module_entries, 6,
        "metadata must not duplicate inventory rows"
    );

    let result = (default.func)(&[])
        .into_sync_result()
        .expect("metadata must not alter ordinary dispatch");
    assert_eq!(result.as_int(), Some(11));
}

#[test]
fn process_and_env_registrations_preserve_cold_metadata() {
    let process = inventory::iter::<ProcessBifRegistration>()
        .find(|reg| reg.module == "cost_metadata_process_test" && reg.function == "process")
        .expect("generated process registration");
    assert_eq!(process.cost, 1);
    assert_metadata(
        process.cost_metadata,
        CostOrigin::Default,
        ReductionChargeOwner::DispatchDescriptorAndBody,
        BifSchedule::Normal,
    );

    let env = inventory::iter::<dreamvm_bif_traits::EnvBifRegistration>()
        .find(|reg| reg.module == "cost_metadata_env_test" && reg.function == "env")
        .expect("generated env registration");
    assert_eq!(env.cost, 8);
    assert_metadata(
        env.cost_metadata,
        CostOrigin::Explicit,
        ReductionChargeOwner::DispatchDescriptorAndContinuation,
        BifSchedule::Normal,
    );
}
