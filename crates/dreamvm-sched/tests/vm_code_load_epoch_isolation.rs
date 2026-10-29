#![cfg(feature = "beam")]

//! VM ownership tests for code-load invalidation generations.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Label, LabelOffsets, PortableModuleAtomImage};
use dreamvm_sched::{Scheduler, SchedulerId};

fn module(scheduler: &Scheduler, name: &str) -> Arc<DreamModule> {
    let _ = scheduler;
    let module_atom: erly_symbols::Atom = name.parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "value".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let module = atom_image.locus_of(&module_atom).expect("module locus");
    let function = atom_image.locus_of(&function_atom).expect("function locus");
    Arc::new(DreamModule::with_defaults(
        atom_image,
        module,
        vec![FunctionIr {
            name: function,
            arity: 0,
            entry: Label(1),
        }],
        Vec::new(),
        LabelOffsets::new(),
    ))
}

#[test]
fn independent_vms_do_not_share_code_load_epochs() {
    let mut a =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let b = Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let a_epoch = Arc::clone(&a.arc_environment().code_load_epoch);
    let b_epoch = Arc::clone(&b.arc_environment().code_load_epoch);

    assert!(!Arc::ptr_eq(&a_epoch, &b_epoch));
    let a_start = a_epoch.load();
    let b_start = b_epoch.load();
    assert_eq!(
        a_start, b_start,
        "equivalent fresh VMs start at the same generation"
    );

    a.activate_portable_module(module(&a, "epoch_a"))
        .expect("activate exact epoch owner");

    assert!(
        a_epoch.load() > a_start,
        "a load advances its own VM's epoch"
    );
    assert_eq!(b_epoch.load(), b_start);
}

#[test]
fn scheduler_siblings_share_the_vm_epoch() {
    let mut primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let sibling = primary.new_sibling(SchedulerId(2));
    let primary_epoch = Arc::clone(&primary.arc_environment().code_load_epoch);
    let sibling_epoch = Arc::clone(&sibling.arc_environment().code_load_epoch);

    assert!(Arc::ptr_eq(&primary_epoch, &sibling_epoch));
    let start = sibling_epoch.load();
    primary
        .activate_portable_module(module(&primary, "sibling_visible"))
        .expect("activate exact sibling-visible owner");
    assert!(
        sibling_epoch.load() > start,
        "a load on one scheduler advances the epoch its sibling reads"
    );
}

#[test]
fn recreated_vm_starts_with_a_fresh_epoch() {
    let (old_epoch, fresh_generation) = {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let epoch = Arc::clone(&scheduler.arc_environment().code_load_epoch);
        let fresh_generation = epoch.load();
        scheduler
            .activate_portable_module(module(&scheduler, "old_vm"))
            .expect("activate exact old-VM owner");
        assert!(epoch.load() > fresh_generation);
        (epoch, fresh_generation)
    };

    let recreated =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let recreated_epoch = Arc::clone(&recreated.arc_environment().code_load_epoch);
    assert!(!Arc::ptr_eq(&old_epoch, &recreated_epoch));
    assert_eq!(recreated_epoch.load(), fresh_generation);
}
