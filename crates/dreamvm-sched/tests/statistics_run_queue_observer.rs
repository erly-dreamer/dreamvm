#![cfg(feature = "beam")]

//! The `statistics(run_queue_lengths | active_tasks | total_* | run_queues)`
//! observer wires to REAL per-scheduler run-queue state.
//!
//! Task #159: these keys were "deferred to multi-scheduler". The multi-scheduler
//! runtime (N=CPU) ships, so they are buildable. The scheduler pool installs a
//! live observer into the shared `VmRegistries` at build time; the `statistics/1`
//! reader in `dreamvm-interp` snapshots it. This test proves the observer
//! reflects the actual per-scheduler queue depth: seed processes on a specific
//! scheduler and watch that scheduler's entry -- and no other -- rise.
//!
//! The committed run_queue_probe fixture defines list/tuple lengths,
//! dirty-slot padding, and sum invariants. This test verifies the live
//! scheduler-to-registry wiring over actual crossbeam run queues. The selected
//! statistics result still requires its complete observation/publication join.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
};
use dreamvm_sched::{EntryPoint, Scheduler, SchedulerSet, SpawnOpts};

/// A process that never runs here (we only enqueue it): a single `Jump` self
/// loop is enough to make it a valid runnable entry sitting in the run queue.
fn idle_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom: erly_symbols::Atom = format!("rq_{suffix}").parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_name = atoms.intern("loop").expect("intern function");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Jump { label: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// Enqueue `count` runnable processes on `sched` (they enter its run queue and
/// are not driven, so they stay Runnable == waiting).
fn seed_runnable(sched: &mut Scheduler, count: usize) {
    for i in 0..count {
        let (module, func) = idle_module(sched.atom_table(), &format!("s{i}"));
        let module = sched
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate exact idle owner");
        sched.spawn_activated_module(
            module,
            EntryPoint {
                function: func,
                args: vec![],
            },
            SpawnOpts::default(),
        );
    }
}

#[test]
fn observer_reports_n_entries_and_reflects_live_queue_depth() {
    const N: usize = 3;

    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let mut set = SchedulerSet::build(primary, N);
    assert_eq!(set.len(), N);

    // The observer is installed by `build`. It reaches the shared `VmRegistries`
    // every scheduler in the set carries, so read it back off the primary.
    let vm = set.primary().vm_registries();

    // Cold set: one entry per NORMAL scheduler, every queue empty, nothing
    // dispatched (the pool threads are not spawned in this test).
    let snap0 = vm
        .run_queue_snapshot()
        .expect("scheduler pool must install the run-queue observer");
    assert_eq!(
        snap0.len(),
        N,
        "one (run_queue_len, executing) entry per normal scheduler"
    );
    assert!(
        snap0.iter().all(|&(len, exec)| len == 0 && !exec),
        "cold pool: every run queue empty, no scheduler executing: {snap0:?}"
    );

    // Seed 5 runnable processes on the primary (scheduler-id 1 == index 0).
    seed_runnable(set.primary_mut(), 5);

    let snap1 = vm.run_queue_snapshot().expect("observer still installed");
    assert_eq!(snap1.len(), N, "entry count is stable");
    assert_eq!(
        snap1[0].0, 5,
        "the primary's live run-queue depth must reflect the 5 seeded procs: {snap1:?}"
    );
    assert!(
        snap1[1..].iter().all(|&(len, _)| len == 0),
        "sibling schedulers were not seeded, so their queues stay empty: {snap1:?}"
    );

    // The scalar/sum keys derive from this same snapshot: total == sum.
    let total_len: u64 = snap1.iter().map(|&(len, _)| len).sum();
    assert_eq!(
        total_len, 5,
        "total_run_queue_lengths == sum(run_queue_lengths)"
    );
}
