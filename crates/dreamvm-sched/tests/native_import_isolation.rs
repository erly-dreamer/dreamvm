#![cfg(feature = "beam")]

//! Per-VM ownership and reload behavior for native import diagnostics.

use std::sync::Arc;

use dreamvm_ir::{DreamModule, LabelOffsets, PortableModuleAtomImage};
use dreamvm_nif::imports::{BeamImportRegistration, ImportTargetStatus};
use dreamvm_sched::{PortableModuleBatchActivationError, Scheduler};

dreamvm_nif::inventory::submit! {
    BeamImportRegistration {
        module: "isolation_import_target",
        function: "required",
        arity: 1,

    }
}

fn scheduler() -> Scheduler {
    Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
    .expect("qualified test VM clock")
}

fn import_target_module(exports_required: bool) -> DreamModule {
    let module_atom: erly_symbols::Atom = "isolation_import_target".parse().unwrap();
    let required_atom: erly_symbols::Atom = "required".parse().unwrap();
    let atom_image =
        PortableModuleAtomImage::deduplicated([module_atom.clone(), required_atom.clone()])
            .unwrap();
    let module_name = atom_image.locus_of(&module_atom).unwrap();
    let required = atom_image.locus_of(&required_atom).unwrap();
    let mut module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![],
        vec![],
        LabelOffsets::default(),
    );
    if exports_required {
        module.metadata.exports = vec![(required, 1)];
    }
    module
}

#[test]
fn native_import_diagnostics_and_strict_mode_are_per_vm() {
    let vm_a = scheduler();
    let vm_b = scheduler();
    let state_a = vm_a.native_import_state();
    let state_b = vm_b.native_import_state();

    assert!(!Arc::ptr_eq(&state_a, &state_b));
    state_a.set_strict_imports(false);
    state_b.set_strict_imports(false);
    state_a.set_strict_imports(true);
    state_a.revalidate_module("isolation_import_target", |_, _, _| {
        ImportTargetStatus::MissingExport
    });

    assert!(state_a.strict_imports());
    assert!(!state_b.strict_imports());
    assert_eq!(state_a.dangling_imports().len(), 1);
    assert!(state_b.dangling_imports().is_empty());
}

#[test]
fn dropping_and_recreating_a_vm_does_not_reuse_import_state() {
    let old = {
        let vm = scheduler();
        let state = vm.native_import_state();
        assert!(!state.strict_imports());
        state.set_strict_imports(true);
        state.revalidate_module("isolation_import_target", |_, _, _| {
            ImportTargetStatus::MissingExport
        });
        state
    };

    let recreated = scheduler().native_import_state();
    assert!(!Arc::ptr_eq(&old, &recreated));
    assert!(!recreated.strict_imports());
    assert!(recreated.dangling_imports().is_empty());
}

#[test]
fn registering_a_new_generation_revalidates_only_its_vm() {
    let mut vm_a = scheduler();
    let vm_b = scheduler();
    vm_a.native_import_state().set_strict_imports(false);
    vm_b.native_import_state().set_strict_imports(false);

    vm_a.activate_portable_module(Arc::new(import_target_module(false)))
        .expect("non-strict missing export publishes");
    assert_eq!(vm_a.native_import_state().dangling_imports().len(), 1);
    assert!(vm_b.native_import_state().dangling_imports().is_empty());

    vm_a.activate_portable_module(Arc::new(import_target_module(true)))
        .expect("replacement export publishes");
    assert!(vm_a.native_import_state().dangling_imports().is_empty());
}

#[test]
fn strict_registration_returns_actionable_context_without_overwriting_peer_state() {
    let mut vm_a = scheduler();
    let vm_b = scheduler();
    vm_a.native_import_state().set_strict_imports(true);
    vm_b.native_import_state().set_strict_imports(false);

    let error = vm_a
        .activate_portable_module(Arc::new(import_target_module(false)))
        .expect_err("strict mode rejects a generation missing required/1");
    let PortableModuleBatchActivationError::Registration(
        dreamvm_sched::SchedulerModuleRegistrationError::StrictImport(error),
    ) = error
    else {
        panic!("strict native import validation must precede callable admission");
    };
    assert_eq!(error.module, "isolation_import_target");
    assert_eq!(error.missing.len(), 1);
    assert_eq!(error.missing[0].function, "required");
    assert!(
        error
            .to_string()
            .contains("isolation_import_target:required/1")
    );
    assert!(vm_a.native_import_state().dangling_imports().is_empty());
    assert!(vm_b.native_import_state().dangling_imports().is_empty());

    let module_idx = vm_a
        .atom_table()
        .existing("isolation_import_target")
        .expect("rejected activation still admitted the canonical atom");
    assert!(!vm_a.is_module_dispatchable(&module_idx));
}
