//! Scheduler-owned completion of `init:notify_when_started/1` subscriptions.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, PortableModuleAtomImage, Register,
};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerId};
use dreamvm_term::{Pid, ReprView, Term};

fn spawn_notifier(scheduler: &mut Scheduler, name: &str, wait_for_completion: bool) -> Pid {
    let canonical = [
        format!("init_gate_{name}"),
        "run".into(),
        "erlang".into(),
        "self".into(),
        "init".into(),
        "notify_when_started".into(),
    ]
    .map(|atom| atom.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [
        module_atom,
        function_atom,
        erlang_atom,
        self_atom,
        init_atom,
        notify_atom,
    ] = &canonical;
    let module_name = atom_image.locus_of(module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(function_atom).expect("function locus");
    let erlang = atom_image.locus_of(erlang_atom).expect("erlang locus");
    let self_fn = atom_image.locus_of(self_atom).expect("self locus");
    let init = atom_image.locus_of(init_atom).expect("init locus");
    let notify = atom_image
        .locus_of(notify_atom)
        .expect("notify_when_started locus");
    let mut instructions = vec![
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
    ];
    if wait_for_completion {
        instructions.extend([
            Instruction::Label { n: 2 },
            Instruction::LoopRec {
                fail: Label(3),
                dst: Register::X(0),
            },
            Instruction::RemoveMessage,
            Instruction::Return,
            Instruction::Label { n: 3 },
            Instruction::Wait { start: Label(2) },
        ]);
    } else {
        instructions.push(Instruction::Return);
    }

    let mut labels = dreamvm_ir::LabelOffsets::new();
    for (offset, instruction) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instruction {
            labels.insert(Label(*n), offset);
        }
    }
    let module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let function = scheduler.atom_table().intern("run").expect("entry atom");
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate init-gate notifier module");
    scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

fn scheduler_with_notifier(name: &str, wait_for_completion: bool) -> (Scheduler, Pid) {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let pid = spawn_notifier(&mut scheduler, name, wait_for_completion);
    (scheduler, pid)
}

fn run_to_value(scheduler: &mut Scheduler, expected_pid: &Pid) -> Term {
    for _ in 0..16 {
        if let RunResult::Exited(pid, _, result) = scheduler.run_one()
            && &pid == expected_pid
        {
            return result;
        }
    }
    panic!("notifier did not exit");
}

fn run_to_atom(scheduler: &mut Scheduler, expected_pid: &Pid) -> String {
    let result = run_to_value(scheduler, expected_pid);
    let ReprView::Atom(atom) = result.view() else {
        panic!("notify_when_started result must be an atom, got {result:?}");
    };
    atom.atom().as_str().to_owned()
}

fn run_until_waiting(scheduler: &mut Scheduler, pid: &Pid) {
    for _ in 0..16 {
        let _ = scheduler.run_one();
        if scheduler
            .test_with_resident(pid, |process| process.status == ProcessStatus::Waiting)
            .unwrap_or(false)
        {
            return;
        }
    }
    panic!("notifier did not park waiting for init completion");
}

fn assert_started_message(message: &Term) {
    let ReprView::Tuple(elements) = message.view() else {
        panic!("init completion must be a tuple, got {message:?}");
    };
    assert_eq!(elements.len(), 2);
    assert!(matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "init"));
    assert!(
        matches!(elements[1].view(), ReprView::Atom(atom) if atom.atom().as_str() == "started")
    );
}

#[test]
fn independently_booting_vms_complete_only_their_exact_subscribers() {
    let (mut a, pid_a) = scheduler_with_notifier("a", true);
    let (mut b, pid_b) = scheduler_with_notifier("b", false);
    assert_eq!(pid_a, pid_b, "independent nonode pid spaces overlap");
    assert!(pid_a.local_parts(a.vm_identity_domain()).is_some());
    assert!(
        pid_a.local_parts(b.vm_identity_domain()).is_none(),
        "matching visible pid fields must not confer authority in another VM"
    );

    a.arm_interactive_init_started_gate();
    run_until_waiting(&mut a, &pid_a);
    assert_eq!(run_to_atom(&mut b, &pid_b), "started");
    assert!(
        dreamvm_bif_erlang::vm_registries::current_vm().is_none(),
        "scheduler context must be clear before boot completion"
    );

    a.complete_interactive_init_started_gate();
    assert_started_message(&run_to_value(&mut a, &pid_a));
}

#[test]
fn siblings_share_the_transition_and_recreated_vms_start_disarmed() {
    let mut primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let mut sibling = primary.new_sibling(SchedulerId(2));
    primary.arm_interactive_init_started_gate();

    let sibling_pid = spawn_notifier(&mut sibling, "sibling", true);
    run_until_waiting(&mut sibling, &sibling_pid);
    sibling.complete_interactive_init_started_gate();
    assert_started_message(&run_to_value(&mut sibling, &sibling_pid));

    let late_pid = spawn_notifier(&mut primary, "late", false);
    assert_eq!(run_to_atom(&mut primary, &late_pid), "started");
    drop(sibling);
    drop(primary);

    let (mut recreated, recreated_pid) = scheduler_with_notifier("recreated", false);
    assert_eq!(run_to_atom(&mut recreated, &recreated_pid), "started");
}

#[test]
fn completion_ignores_a_subscriber_that_already_exited() {
    let (mut scheduler, pid) = scheduler_with_notifier("dead", false);
    scheduler.arm_interactive_init_started_gate();
    assert_eq!(run_to_atom(&mut scheduler, &pid), "ok");

    scheduler.complete_interactive_init_started_gate();
    let late_pid = spawn_notifier(&mut scheduler, "after_dead", false);
    assert_eq!(run_to_atom(&mut scheduler, &late_pid), "started");
}
