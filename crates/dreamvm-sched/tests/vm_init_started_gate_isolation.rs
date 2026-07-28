//! Per-VM routing of `init:notify_when_started/1` subscriptions.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerId};
use dreamvm_term::{Pid, ReprView};

fn scheduler_with_notifier(name: &str) -> (Scheduler, Pid) {
    let atoms = AtomTable::default();
    let module_name = atoms.intern(&format!("init_gate_{name}")).expect("module");
    let function = atoms.intern("run").expect("function");
    let erlang = atoms.intern("erlang").expect("erlang");
    let self_fn = atoms.intern("self").expect("self");
    let init = atoms.intern("init").expect("init");
    let notify = atoms
        .intern("notify_when_started")
        .expect("notify_when_started");
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        module_name,
        vec![FunctionIr {
            name: function.clone(),
            arity: 0,
            entry: Label(1),
        }],
        vec![
            Instruction::Label { n: 1 },
            Instruction::CallExt {
                arity: 0,
                dest: ExtFunc {
                    module: erlang,
                    function: self_fn,
                    arity: 0,
                    bif_slot: None,
                },
            },
            Instruction::CallExt {
                arity: 1,
                dest: ExtFunc {
                    module: init,
                    function: notify,
                    arity: 1,
                    bif_slot: None,
                },
            },
            Instruction::Return,
        ],
        labels,
    );
    let mut scheduler = Scheduler::new(atoms, BifTable::new());
    let pid = scheduler.spawn(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    (scheduler, pid)
}

fn run_to_atom(scheduler: &mut Scheduler, expected_pid: &Pid) -> String {
    for _ in 0..10 {
        if let RunResult::Exited(pid, _, result) = scheduler.run_one()
            && &pid == expected_pid
        {
            let ReprView::Atom(atom) = result.view() else {
                panic!("notify_when_started result must be an atom, got {result:?}");
            };
            return atom.atom().as_str().to_owned();
        }
    }
    panic!("notifier did not exit");
}

#[test]
fn independently_booting_vms_route_subscribers_to_their_exact_gate() {
    let (mut a, pid_a) = scheduler_with_notifier("a");
    let (mut b, pid_b) = scheduler_with_notifier("b");
    assert_eq!(pid_a, pid_b, "independent nonode pid spaces overlap");
    assert!(
        pid_a
            .local_parts(a.process_table().identity_domain())
            .is_some()
    );
    assert!(
        pid_a
            .local_parts(b.process_table().identity_domain())
            .is_none(),
        "matching visible pid fields must not confer authority in another VM"
    );
    assert!(
        pid_b
            .local_parts(b.process_table().identity_domain())
            .is_some()
    );
    assert!(
        pid_b
            .local_parts(a.process_table().identity_domain())
            .is_none(),
        "each subscriber must retain its originating VM identity"
    );

    let gate_a = a.init_started_gate();
    let gate_b = b.init_started_gate();
    assert!(!Arc::ptr_eq(&gate_a, &gate_b));
    gate_a.arm();

    assert_eq!(run_to_atom(&mut a, &pid_a), "ok");
    assert!(
        dreamvm_bif_erlang::vm_registries::current_vm().is_none(),
        "scheduler context must be clear before CLI completion"
    );
    assert_eq!(run_to_atom(&mut b, &pid_b), "started");

    assert_eq!(gate_a.mark_started(), vec![pid_a.clone()]);
    assert!(
        gate_b.mark_started().is_empty(),
        "draining A must not discover B's colliding pid"
    );

    gate_b.arm();
    assert!(!gate_b.notify_when_started(pid_b.clone()));
    assert!(gate_a.mark_started().is_empty());
    assert_eq!(
        gate_b.mark_started(),
        vec![pid_b],
        "marking A must not drain or wake B's subscriber"
    );
}

#[test]
fn siblings_share_the_gate_and_recreated_vms_start_disarmed() {
    let (a, _pid) = scheduler_with_notifier("a");
    let gate_a = a.init_started_gate();
    let sibling = a.new_sibling(SchedulerId(2));
    assert!(Arc::ptr_eq(&gate_a, &sibling.init_started_gate()));
    drop(sibling);
    drop(a);

    let (recreated, pid) = scheduler_with_notifier("recreated");
    let recreated_gate = recreated.init_started_gate();
    assert!(!Arc::ptr_eq(&gate_a, &recreated_gate));
    assert!(
        recreated_gate.notify_when_started(pid),
        "a recreated VM must begin disarmed"
    );
}
