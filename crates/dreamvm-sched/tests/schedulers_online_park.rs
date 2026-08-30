//! `schedulers_online` is reporting-only under pinned residency.
//!
//! A physical worker above the reported online count still owns and fully
//! drives its residents, timers, distribution ingress, and fresh children. It
//! does not evacuate that work or pull work from a sibling. An empty worker
//! reports `Drained` and follows the ordinary bounded park path.

use std::sync::atomic::Ordering;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
    lower,
};
use dreamvm_process::ProcessStatus;
use dreamvm_resources::DistEvent;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::{OffHeapTerm, ReprView, Term};

fn busy_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom: erly_symbols::Atom = format!("pinned_busy_{suffix}")
        .parse()
        .expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image =
        PortableModuleAtomImage::deduplicated([module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let module_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let function = atoms.intern("loop").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallOnly {
            arity: 0,
            label: Label(1),
        },
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, function)
}

fn receive_once_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom: erly_symbols::Atom = format!("pinned_receive_{suffix}")
        .parse()
        .expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image =
        PortableModuleAtomImage::deduplicated([module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let module_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let function = atoms.intern("loop").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 4);
    let module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, function)
}

fn spawn_parked_receiver(scheduler: &mut Scheduler, suffix: &str) -> dreamvm_term::Pid {
    let (module, function) = receive_once_module(scheduler.atom_table(), suffix);
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate parked receiver module");
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }
    assert_eq!(
        scheduler
            .test_with_resident(&pid, |process| process.status.clone())
            .expect("receiver remains resident"),
        ProcessStatus::Waiting
    );
    pid
}

fn build_schedulers(count: usize) -> Vec<Scheduler> {
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    SchedulerSet::build(primary, count).into_schedulers()
}

fn set_online(scheduler: &Scheduler, count: usize) {
    scheduler
        .vm_registries()
        .online_schedulers
        .store(count, Ordering::Relaxed);
}

#[test]
fn reported_offline_owner_runs_pinned_runnable_residue() {
    let mut schedulers = build_schedulers(2);
    let (module, function) = busy_loop_module(schedulers[1].atom_table(), "offline");
    let module = schedulers[1]
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate offline-owner module");
    let pid = schedulers[1].spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );

    set_online(&schedulers[0], 1);
    assert!(!schedulers[1].is_online());
    assert!(schedulers[1].test_contains_resident(&pid));
    assert!(!schedulers[0].test_contains_resident(&pid));

    for _ in 0..8 {
        let _ = schedulers[1].run_one();
    }

    let reductions = schedulers[1]
        .test_with_resident(&pid, |process| process.reductions)
        .expect("reported-offline owner retains its admitted resident");
    assert!(
        reductions > 0,
        "pinned runnable residue must make progress on its reported-offline owner"
    );
    assert!(
        !schedulers[0].test_contains_resident(&pid),
        "online-count reporting must not transfer the resident to a sibling"
    );
}

#[test]
fn empty_reported_offline_owner_drains_and_online_readback_changes() {
    let mut schedulers = build_schedulers(2);
    set_online(&schedulers[0], 1);
    assert!(!schedulers[1].is_online());
    assert!(matches!(schedulers[1].run_one(), RunResult::Drained));

    set_online(&schedulers[0], 2);
    assert!(schedulers[1].is_online());
    let (module, function) = busy_loop_module(schedulers[1].atom_table(), "reported_online");
    let module = schedulers[1]
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate online-owner module");
    let pid = schedulers[1].spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    for _ in 0..8 {
        let _ = schedulers[1].run_one();
    }
    assert!(
        schedulers[1]
            .test_with_resident(&pid, |process| process.reductions)
            .expect("reported-online scheduler retains its resident")
            > 0
    );
}

#[test]
fn reported_offline_owner_drains_due_timer_for_waiting_resident() {
    let mut schedulers = build_schedulers(2);
    let pid = spawn_parked_receiver(&mut schedulers[1], "timer");
    set_online(&schedulers[0], 1);

    schedulers[1]
        .test_with_resident_ops(|residents| {
            residents.arm_native_timer(&Term::pid(pid.clone()), 0, &Term::from(73i64), true)
        })
        .expect("arm resident timer");

    let mut exited = false;
    for _ in 0..8 {
        if matches!(schedulers[1].run_one(), RunResult::Exited(ref p, _, _) if p == &pid) {
            exited = true;
            break;
        }
    }
    assert!(exited, "a reported-offline owner must fire its due timer");
}

#[test]
fn reported_offline_owner_drains_distribution_ingress_for_waiting_resident() {
    let mut schedulers = build_schedulers(2);
    let pid = spawn_parked_receiver(&mut schedulers[1], "dist");
    set_online(&schedulers[0], 1);
    schedulers[1].dist_inbox_sender().push(DistEvent::Send {
        to: pid.clone(),
        msg: OffHeapTerm::detach(&Term::from(91i64)),
        trace_token: None,
    });

    let mut returned = None;
    for _ in 0..8 {
        if let RunResult::Exited(exited, _, value) = schedulers[1].run_one()
            && exited == pid
        {
            returned = Some(value);
            break;
        }
    }
    assert!(
        matches!(returned.as_ref().map(Term::view), Some(ReprView::Int(91))),
        "a reported-offline owner must drain distribution ingress and run the target"
    );
}

#[test]
fn reported_offline_resident_can_admit_a_local_child() {
    let mut schedulers = build_schedulers(2);
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fairness_spawn_burst"))
            .expect("parse fairness_spawn_burst");
    let module = lower(&repr, &BifTable::new()).expect("lower fairness_spawn_burst");
    let module = schedulers[1]
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("spawn burst fixture activates");
    let baseline = schedulers[1].test_resident_pids();
    let function = schedulers[1]
        .atom_table()
        .intern("run")
        .expect("intern run");
    let parent = schedulers[1].spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![Term::int(1)],
        },
        SpawnOpts::default(),
    );
    set_online(&schedulers[0], 1);

    let mut children = Vec::new();
    for _ in 0..64 {
        let _ = schedulers[1].run_one();
        children = schedulers[1]
            .test_resident_pids()
            .into_iter()
            .filter(|pid| !baseline.contains(pid) && pid != &parent)
            .collect();
        if !children.is_empty() {
            break;
        }
    }
    assert!(
        !children.is_empty(),
        "the reported-offline parent's real BEAM slice must admit its child"
    );
    for child in children {
        assert!(schedulers[1].test_contains_resident(&child));
        assert!(schedulers[1].has_task(&child));
        assert!(!schedulers[0].test_contains_resident(&child));
    }
}
