//! Census guard for the first explicit reduction charge-owner annotations.

use dreamvm_error::{BifCostMetadata, BifSchedule, ReductionChargeOwner};

fn explicit(owner: ReductionChargeOwner) -> BifCostMetadata {
    BifCostMetadata::explicit(owner, BifSchedule::Normal)
}

fn assert_explicit(actual: BifCostMetadata, owner: ReductionChargeOwner, context: &str) {
    assert_eq!(
        actual.origin,
        dreamvm_error::CostOrigin::Explicit,
        "{context}"
    );
    assert_eq!(actual.charge_owner, owner, "{context}");
    assert_eq!(actual.schedule, BifSchedule::Normal, "{context}");
}

#[test]
fn annotated_plain_registrations_keep_mfa_cost_and_owner() {
    let table = dreamvm::build_bif_table();
    let body = ReductionChargeOwner::DispatchDescriptorAndBody;
    let continuation = ReductionChargeOwner::DispatchDescriptorAndContinuation;
    let expected = [
        ("erlang", "phash2", 1, 1, body),
        ("erlang", "phash2", 2, 1, body),
        ("erlang", "binary_to_list", 1, 0, continuation),
        ("lists", "member", 2, 1, continuation),
        ("lists", "reverse", 1, 1, continuation),
        ("lists", "reverse", 2, 1, continuation),
        ("lists", "subtract", 2, 1, continuation),
        ("lists", "keyfind", 3, 3, continuation),
        ("lists", "keysearch", 3, 3, continuation),
        ("lists", "keymember", 3, 3, continuation),
        ("jiffy", "encode", 1, 10, continuation),
        ("jiffy", "encode", 2, 10, continuation),
        ("jiffy", "decode", 1, 10, continuation),
        ("jiffy", "decode", 2, 10, continuation),
    ];

    for (module, function, arity, cost, owner) in expected {
        let bif_ref = table
            .lookup(module, function, arity)
            .unwrap_or_else(|| panic!("missing {module}:{function}/{arity}"));
        let view = table.entry_view(bif_ref).expect("resolved entry view");
        assert_eq!(
            view.cost, cost,
            "cost changed for {module}:{function}/{arity}"
        );
        assert_explicit(
            view.cost_metadata,
            owner,
            &format!("owner changed for {module}:{function}/{arity}"),
        );
        assert_eq!(
            table.reduction_cost(bif_ref, &[]),
            cost,
            "metadata changed descriptor accounting for {module}:{function}/{arity}",
        );
    }
}

#[test]
fn annotated_process_registrations_keep_mfa_cost_and_owner() {
    let body = ReductionChargeOwner::DispatchDescriptorAndBody;
    let expected = [
        ("erlang", "send", 2, 0),
        ("erlang", "!", 2, 0),
        ("erlang", "send", 3, 0),
        ("erlang", "binary_to_term", 1, 1),
        ("erlang", "binary_to_term", 2, 1),
    ];
    let process_table = dreamvm_bif_erlang::ProcessBifTable::new();

    for (module, function, arity, cost) in expected {
        let matches: Vec<_> = dreamvm_bif_erlang::PROCESS_BIF_REGISTRY
            .iter()
            .filter(|reg| reg.module == module && reg.function == function && reg.arity == arity)
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "expected one process registration for {module}:{function}/{arity}",
        );
        assert_eq!(matches[0].cost, cost);
        assert_explicit(matches[0].cost_metadata, body, "process metadata changed");

        let slot = process_table
            .lookup(module, function, arity)
            .expect("annotated process BIF resolves");
        assert_eq!(
            process_table.cost(slot, &[]),
            Some(cost),
            "metadata changed process descriptor accounting",
        );
    }
}

#[test]
fn persistent_term_fallback_metadata_survives_aggregate_view() {
    let table = dreamvm::build_bif_table();
    for entry in dreamvm_persistent_term::BIF_REGISTRY {
        assert_eq!(
            entry.cost_metadata,
            explicit(ReductionChargeOwner::RuntimeIntercept),
        );
        let bif_ref = table
            .lookup(entry.module, entry.function, entry.arity)
            .expect("persistent_term fallback resolves");
        assert_eq!(
            table
                .entry_view(bif_ref)
                .expect("persistent_term aggregate view")
                .cost_metadata,
            entry.cost_metadata,
        );
    }
}
