//! Per-VM ownership and reload behavior for native import diagnostics.

use std::sync::Arc;

use dreamvm_ir::{DreamModule, LabelOffsets};
use dreamvm_nif::imports::{BeamImportRegistration, ImportTargetStatus};
use dreamvm_sched::Scheduler;
use dreamvm_term::AtomIndex;

dreamvm_nif::inventory::submit! {
    BeamImportRegistration {
        module: "isolation_import_target",
        function: "required",
        arity: 1,
        inline: false,
    }
}

fn scheduler() -> Scheduler {
    Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
}

fn import_target_module(scheduler: &Scheduler, exports_required: bool) -> DreamModule {
    let module = scheduler
        .atom_table()
        .intern("isolation_import_target")
        .unwrap();
    let required = scheduler.atom_table().intern("required").unwrap();
    let mut module = DreamModule::with_defaults(module, vec![], vec![], LabelOffsets::default());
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

    vm_a.register_module(Arc::new(import_target_module(&vm_a, false)));
    assert_eq!(vm_a.native_import_state().dangling_imports().len(), 1);
    assert!(vm_b.native_import_state().dangling_imports().is_empty());

    vm_a.register_module(Arc::new(import_target_module(&vm_a, true)));
    assert!(vm_a.native_import_state().dangling_imports().is_empty());
}

#[test]
fn strict_registration_returns_actionable_context_without_overwriting_peer_state() {
    let mut vm_a = scheduler();
    let vm_b = scheduler();
    vm_a.native_import_state().set_strict_imports(true);
    vm_b.native_import_state().set_strict_imports(false);

    let error = vm_a
        .try_register_module(Arc::new(import_target_module(&vm_a, false)))
        .expect_err("strict mode rejects a generation missing required/1");
    let dreamvm_sched::SchedulerModuleRegistrationError::StrictImport(error) = error else {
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

    let module_idx = AtomIndex::pack(erly_symbols::Atom::known("isolation_import_target"), 0, 0);
    assert!(vm_a.module_table().get(&module_idx).is_none());
}
