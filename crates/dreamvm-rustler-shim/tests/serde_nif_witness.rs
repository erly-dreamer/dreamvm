//! A generated NIF whose `SerdeTerm` argument does not convert panics, as Rustler's
//! `SerdeTerm::decode` does, so the call raises `error:nif_panicked` rather than
//! `badarg`.

#![cfg(feature = "serde")]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Arc;

use dreamvm_core_bif::nif_rustler_bridge::{CoreVmRustlerCallbacks, attach_core_rustler_vm};
use dreamvm_core_bif::yielding::{BifColdOutcome, ExcClass, take_pending_cold_outcome};
use dreamvm_core_bif::{BIF_RAW, BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_word::{NodeIdentityTable, RawWord};
use rustler::SerdeTerm;
use rustler::core_rustler::runtime::{CoreResourceDomain, lookup_registered_core_bif};

rustler::init!("Elixir.SerdeWitness");

#[rustler::nif]
fn serde_string_len(value: SerdeTerm<String>) -> usize {
    value.0.len()
}

#[test]
fn a_serde_argument_that_does_not_convert_raises_nif_panicked() {
    let nif = lookup_registered_core_bif("Elixir.SerdeWitness", "serde_string_len", 1)
        .expect("#[rustler::nif] emitted its registration");
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(512, 64);
    let lease = attach_core_rustler_vm(
        domain.table.table_id(),
        CoreVmRustlerCallbacks {
            atoms: Arc::clone(&domain.atoms),
            nodes: Arc::new(NodeIdentityTable::new()),
            resources: (*domain.table).clone(),
            is_alive: Arc::new(|_| true),
            whereis: Arc::new(|_| None),
            send_slab: Arc::new(|_, _| true),
            dirty_done: Arc::new(|_| true),
            active_export: Arc::new(|_, _, _| false),
            make_export_stub: Arc::new(|_, _, _| {}),
            local_funs: None,
            local_node: Arc::new(|| "nonode@nohost".to_owned()),
            dev_reload_enabled: Arc::new(|| false),
            allow_nif_upgrade_bypass: Arc::new(|| false),
        },
    )
    .expect("the Rustler runtime adapter is linked");
    assert!(matches!(
        lease.on_module_load(
            "Elixir.SerdeWitness",
            RawWord::pid(1, 0),
            &mut owner,
            RawWord::nil(),
            false,
        ),
        Some(Ok(()))
    ));

    let (outcome, _) = owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &domain.atoms, &ets);
            env.meta.resources = &domain.table;
            // An integer is not a `String`.
            let ret = (nif.func)(&mut env, &[BifVal::small(BIF_RAW, 7)]);
            assert!(ret.is_err());
            take_pending_cold_outcome()
        })
        .expect("with_bif_ctx");
    let Some(outcome) = outcome else {
        panic!("the failed call left no exception");
    };
    let BifColdOutcome::Exception {
        class, reason_raw, ..
    } = *outcome
    else {
        panic!("the failed call raised no exception");
    };
    assert!(matches!(class, ExcClass::Error));
    assert_eq!(
        reason_raw,
        RawWord::atom(domain.atoms.intern("nif_panicked"))
    );
}
