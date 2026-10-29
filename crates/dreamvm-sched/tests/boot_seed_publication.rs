#![cfg(feature = "beam")]

//! Behavioral evidence for canonical boot configuration publication.

use dreamvm_sched::BootExecError;

#[test]
fn selected_seed_failure_has_a_typed_boot_diagnostic() {
    let error = BootExecError::PrimLoaderConfigUnavailable {
        reason: "allocation refused".to_string(),
    };
    assert_eq!(
        error.to_string(),
        "boot script: erl_prim_loader persistent config is unavailable: allocation refused"
    );
}

#[test]
fn selected_concurrent_canonical_seed_writers_publish_once() {
    use std::sync::{Arc, Barrier, mpsc};

    use dreamvm_persistent_term::PersistentTermTable;
    use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry};
    use erly_symbols::Atom;

    let vm = VmIdentityDomain::new();
    let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
    let (_term_owner, lease) = runtime_owner
        .claim_term_domain_owner()
        .expect("one test VM claims one term domain");
    let key = atom_registry::intern_atom(&Atom::known("erl_prim_loader"));
    let efile = atom_registry::intern_atom(&Atom::known("efile"));
    let undefined = atom_registry::intern_atom(&Atom::known("undefined"));
    let build_seed = || {
        lease
            .build_prim_loader_persistent_term_seed(&key, &efile, &undefined)
            .expect("canonical boot seed")
            .into_parts()
    };
    let first = build_seed();
    let second = build_seed();
    let expected = build_seed();
    let table = Arc::new(PersistentTermTable::new_in_domain(
        _term_owner.fragment_publication_domain(),
    ));
    let start = Arc::new(Barrier::new(3));
    let (sender, receiver) = mpsc::channel();
    let mut writers = Vec::new();

    for (candidate_key, candidate_value) in [first, second] {
        let table = Arc::clone(&table);
        let start = Arc::clone(&start);
        let sender = sender.clone();
        writers.push(std::thread::spawn(move || {
            start.wait();
            sender
                .send(table.put_if_changed(candidate_key, candidate_value))
                .expect("test receiver remains live");
        }));
    }
    start.wait();
    let first_outcome = receiver.recv().unwrap().unwrap();
    let second_outcome = receiver.recv().unwrap().unwrap();
    for writer in writers {
        writer.join().expect("seed writer panicked");
    }

    assert_ne!(
        first_outcome, second_outcome,
        "exactly one identical candidate publishes"
    );
    assert_eq!(table.info().unwrap().0, 1);
    let (expected_key, expected_value) = expected;
    let found = table.lookup(expected_key).unwrap().unwrap();
    assert_eq!(
        dreamvm_etf::owned_to_etf(found).unwrap(),
        dreamvm_etf::owned_to_etf(expected_value).unwrap(),
        "the single published value remains the canonical boot tuple"
    );
}
