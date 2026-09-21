//! Census guard for the first explicit reduction charge-owner annotations.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_error::{BifCostMetadata, BifSchedule, ReductionChargeOwner};
use dreamvm_term::BifRef;

fn explicit(owner: ReductionChargeOwner) -> BifCostMetadata {
    BifCostMetadata::explicit(owner, BifSchedule::Normal)
}

fn assert_explicit(actual: BifCostMetadata, owner: ReductionChargeOwner, context: &str) {
    assert_eq!(
        actual.declared_provenance,
        dreamvm_error::DeclaredBifCostProvenance::Explicit,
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
            view.cost_model.constant(),
            Some(cost),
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
        assert_eq!(matches[0].cost_model.constant(), Some(cost));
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

#[test]
fn facade_registry_walk_and_manual_fallback_census_stay_stable() {
    let registry_lengths = [
        dreamvm_bif_lists::BIF_REGISTRY.len(),
        dreamvm_bif_maps::BIF_REGISTRY.len(),
        dreamvm_bif_crypto::BIF_REGISTRY.len(),
        dreamvm_bif_zstd::BIF_REGISTRY.len(),
        dreamvm_persistent_term::BIF_REGISTRY.len(),
        dreamvm_bif_asn1::BIF_REGISTRY.len(),
        dreamvm_bif_inet::BIF_REGISTRY.len(),
        dreamvm_bif_ssl::BIF_REGISTRY.len(),
        dreamvm_bif_jiffy::BIF_REGISTRY.len(),
        dreamvm_logging::BIF_REGISTRY.len(),
        dreamvm_bif_file::BIF_REGISTRY.len(),
        dreamvm_bif_password::BIF_REGISTRY.len(),
        dreamvm_bif_os_mon::BIF_REGISTRY.len(),
    ];
    assert_eq!(
        registry_lengths,
        // `dreamvm-bif-inet` moved 103 -> 126 when the classic `gen_sctp`
        // module was hosted natively (open/listen/connect/send/recv/eof/abort/
        // peeloff/close plus the `sctp_*` options), then 126 -> 132 with the
        // modern-socket operations: ioctl, descriptor adoption, `sendv`,
        // `sendmmsg`, and stream `sendmsg`/`recvmsg`.
        [38, 24, 54, 24, 7, 3, 132, 49, 4, 4, 51, 7, 2],
        "the facade registry walk changed; review order, duplicate precedence, and metadata",
    );
    assert_eq!(registry_lengths.into_iter().sum::<usize>(), 399);
    assert_eq!(
        dreamvm_bif_crypto::PRIVATE_NIF_REGISTRY.len(),
        4,
        "crypto's streaming NIF leaves stay outside the public MFA registry"
    );
    #[cfg(unix)]
    assert_eq!(
        dreamvm_bif_file::PRIVATE_NIF_REGISTRY.len(),
        1,
        "private NIF fallbacks stay outside the public MFA registry"
    );

    // These callbacks are hand-written adapters rather than the generated
    // inventory shim for their MFA: seven persistent-term fallbacks, four
    // logging adapters, and seventeen file adapters. Compare callback identity,
    // not just MFA presence, because logging deliberately has both forms.
    let inventory: Vec<_> = inventory::iter::<dreamvm_error::BifRegistration>().collect();
    let is_manual = |module: &str, function: &str, arity: u32, func: dreamvm_error::BifFn| {
        !inventory.iter().any(|registration| {
            registration.module == module
                && registration.function == function
                && registration.arity == arity
                && std::ptr::fn_addr_eq(registration.func, func)
        })
    };
    let declared_manual_callbacks = dreamvm_bif_lists::BIF_REGISTRY
        .iter()
        .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
        .count()
        + dreamvm_bif_maps::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_bif_crypto::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_bif_zstd::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_persistent_term::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_bif_asn1::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_bif_inet::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_bif_ssl::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_bif_jiffy::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_logging::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_bif_file::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_bif_password::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count()
        + dreamvm_bif_os_mon::BIF_REGISTRY
            .iter()
            .filter(|entry| is_manual(entry.module, entry.function, entry.arity, entry.func))
            .count();
    assert_eq!(declared_manual_callbacks, 28);

    let table = dreamvm::build_bif_table();
    let extensions: Vec<_> = (table.inventory_len()..table.total_len())
        .map(|index| {
            table
                .entry_view(BifRef::new(index as u32))
                .expect("extension index must resolve")
        })
        .collect();
    assert_eq!(
        extensions.len(),
        25,
        "the canonical manual set is persistent-term, file, and fiber bootstrap",
    );
    assert_eq!(
        extensions
            .iter()
            .filter(|entry| entry.origin == "dreamvm_persistent_term::dispatch::BIF_REGISTRY")
            .count(),
        7,
    );
    assert_eq!(
        extensions
            .iter()
            .filter(|entry| entry.origin == "dreamvm_bif_file::dispatch::BIF_REGISTRY")
            .count(),
        17,
    );
    assert_eq!(
        extensions
            .iter()
            .filter(|entry| entry.origin == "dreamvm_sched::fiber")
            .count(),
        1,
    );
    assert!(extensions.iter().all(|entry| {
        !entry.native_impl.is_empty()
            && !entry.origin.is_empty()
            && entry.capability.is_none()
            && entry.cost_metadata.authoring_surface
                == dreamvm_error::NativeAuthoringSurface::LegacyManual
    }));
}

#[test]
fn logging_registry_adapters_do_not_displace_inventory_descriptors() {
    let table = dreamvm::build_bif_table();
    for adapter in dreamvm_logging::BIF_REGISTRY {
        let bif_ref = table
            .lookup(adapter.module, adapter.function, adapter.arity)
            .expect("logging MFA resolves from inventory");
        assert!(
            bif_ref.index() < table.inventory_len() as u32,
            "logging adapter unexpectedly displaced its inventory registration",
        );
        let view = table.entry_view(bif_ref).expect("logging entry view");
        assert_ne!(view.origin, "dreamvm_logging::dispatch::BIF_REGISTRY");
    }
}

#[test]
fn ssl_controlling_process_keeps_plain_and_process_costs_distinct() {
    let table = dreamvm::build_bif_table();
    let plain = table
        .lookup("ssl", "controlling_process", 2)
        .expect("plain ssl:controlling_process/2 resolves");
    assert_eq!(
        table
            .entry_view(plain)
            .expect("plain descriptor")
            .cost_model
            .constant(),
        Some(3)
    );
    assert_eq!(table.reduction_cost(plain, &[]), 3);

    let process_table = dreamvm_bif_erlang::ProcessBifTable::new();
    let process = process_table
        .lookup("ssl", "controlling_process", 2)
        .expect("process ssl:controlling_process/2 resolves");
    assert_eq!(process_table.cost(process, &[]), Some(5));
}
