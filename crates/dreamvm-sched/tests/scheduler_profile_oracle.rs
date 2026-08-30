//! Differential oracle: `erlang:system_profile(_, [scheduler])` emission is a
//! scheduler-thread SLEEP/WAKE edge, not a per-reduction-slot event.
//!
//! # OTP semantics
//!
//! `profile_scheduler(no, active|inactive)` (`erts/emulator/beam/erl_trace.c`
//! `:1957`) fires only when a scheduler THREAD transitions between running work
//! and the idle wait: `sched_active` (`erl_process.c:2946`) on resume from the
//! wait, `sched_waiting` (`erl_process.c:2941`) when the run queue goes out of
//! work. It does NOT fire per process context switch -- a scheduler that runs
//! many back-to-back slots stays `active` and emits nothing between the wake and
//! the next park. The message is
//! `{profile, scheduler, SchedulerId, Activity, NoOfActiveSchedulers, Ts}`
//! (TUPLE6), where `NoOfActiveSchedulers` is OTP's global `active_sched` counter
//! (incremented on `active`, decremented on `inactive`).
//!
//! # What this pins
//!
//! DREAM previously emitted the scheduler `active`/`inactive` pair PER dispatch
//! slot (a known approximation). This oracle drives a real CPU-bound
//! `fairness_balanced:spin/1` worker that spans MANY scheduler slots through the
//! real scheduler with a `[scheduler]` profiler attached, and asserts the
//! scheduler goes `active` exactly ONCE (when it picks up the backlog) and
//! `inactive` exactly ONCE (when the run queue drains) -- regardless of how many
//! slots the worker's countdown spans. A per-slot emitter would inflate both
//! counts to one-per-slot. The `NoOfActiveSchedulers` element is the single
//! active scheduler on `active` (1) and zero after it parks (0).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
}

/// Build a scheduler with the `fairness_balanced` fixture (the `spin/1`
/// CPU-bound countdown) loaded.
fn build_sched() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_balanced");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, module)
}

/// Spawn a process that parks immediately (an infinite `receive`), so its
/// mailbox accumulates the profile messages without being consumed.
fn spawn_parked(sched: &mut Scheduler) -> dreamvm_term::Pid {
    use dreamvm_ir::{
        FunctionIr, Instruction, Label, LabelOffsets, ModuleValue, Operand,
        PortableModuleAtomImage, Register,
    };

    let module_atom: erly_symbols::Atom = "parked_profiler".parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let never_atom: erly_symbols::Atom = "never".parse().expect("literal atom");
    let atom_image = PortableModuleAtomImage::new(vec![
        module_atom.clone(),
        function_atom.clone(),
        never_atom.clone(),
    ])
    .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let func_name = atom_image.locus_of(&function_atom).expect("function locus");
    let never = atom_image.locus_of(&never_atom).expect("literal locus");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(3),
            dst: Register::X(0),
        },
        // Reject every scheduler profile tuple, advancing the selective-receive
        // save pointer before parking. The messages remain available for the
        // assertion below without making this process runnable forever.
        Instruction::IsEqExact {
            fail: Label(2),
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(Box::new(ModuleValue::Atom(never))),
        },
        Instruction::RemoveMessage,
        Instruction::Label { n: 2 },
        Instruction::LoopRecEnd { start: Label(1) },
        Instruction::Label { n: 3 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let m = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let m = sched
        .activate_portable_module(Arc::new(m))
        .expect("activate exact parked profiler owner");
    let function = sched.atom_table().intern("run").expect("intern run");
    sched.spawn_activated_module(
        m,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

/// Extract the `(Activity, NoScheds)` of a `{profile, scheduler, Id, Activity,
/// NoScheds, Ts}` 6-tuple; `None` for any other message.
fn scheduler_profile(t: &Term) -> Option<(String, i64)> {
    let ReprView::Tuple(e) = t.view() else {
        return None;
    };
    if e.len() != 6 {
        return None;
    }
    let lead = matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "profile");
    let kind = matches!(e[1].view(), ReprView::Atom(a) if a.atom().as_str() == "scheduler");
    if !lead || !kind {
        return None;
    }
    // e[2] is the scheduler id (integer), e[3] activity atom, e[4] NoScheds int.
    let activity = match e[3].view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return None,
    };
    let no_scheds = match e[4].view() {
        ReprView::Int(n) => n,
        _ => return None,
    };
    Some((activity, no_scheds))
}

#[test]
fn system_profile_scheduler_emits_on_sleep_wake_edge_not_per_slot() {
    let (mut sched, module) = build_sched();
    let profiler = spawn_parked(&mut sched);

    // Register a [scheduler] profiler via the real BIF entry point.
    // Install the scheduler's per-VM registries so the BIF writes to THIS
    // scheduler's system_profile slot, the same slot the schedule-IN/OUT hooks
    // read via _on.
    dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
    let profiler_term = Term::pid(profiler.clone());
    let options = Term::cons(atom("scheduler"), Term::nil());
    sched.test_with_resident_ops(|resident_ops| {
        dreamvm_bif_erlang::trace::bif_system_profile_2_inner(
            &profiler,
            profiler_term,
            options,
            resident_ops,
        )
        .expect("system_profile(Profiler, [scheduler]) must register");
    });
    dreamvm_bif_erlang::vm_registries::clear_current_vm();

    // A CPU-bound countdown that spans many scheduler slots (20_000 recursions
    // >> the 4_000-reduction slot budget), then exits.
    let spin = sched.atom_table().intern("spin").expect("intern");
    let worker = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: spin,
            args: vec![Term::int(20_000)],
        },
        SpawnOpts::default(),
    );

    // Drive until the worker exits, then a few extra slots so the drained run
    // queue triggers the idle (park) edge.
    let mut worker_exited = false;
    for _ in 0..100_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == worker => worker_exited = true,
            RunResult::Exception(pid, err) if pid == worker => panic!("worker raised: {err:?}"),
            RunResult::Drained if worker_exited => {
                break;
            }
            _ => {}
        }
    }
    assert!(worker_exited, "spin worker must run to completion");

    // Clear the profiler so this process-global config does not leak.
    dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
    sched.test_with_resident_ops(|resident_ops| {
        dreamvm_bif_erlang::trace::bif_system_profile_2_inner(
            &profiler,
            atom("undefined"),
            Term::nil(),
            resident_ops,
        )
        .expect("clearing system_profile must succeed");
    });
    dreamvm_bif_erlang::vm_registries::clear_current_vm();

    let msgs = sched
        .test_with_resident(&profiler, |process| process.inbox.peek_all())
        .expect("profiler exists");

    let sched_msgs: Vec<(String, i64)> = msgs.iter().filter_map(scheduler_profile).collect();
    let actives: Vec<i64> = sched_msgs
        .iter()
        .filter(|(a, _)| a == "active")
        .map(|(_, n)| *n)
        .collect();
    let inactives: Vec<i64> = sched_msgs
        .iter()
        .filter(|(a, _)| a == "inactive")
        .map(|(_, n)| *n)
        .collect();

    // The scheduler picks up the backlog once and parks once, no matter how many
    // slots the countdown spans -- a per-slot emitter would inflate these.
    assert_eq!(
        actives.len(),
        1,
        "scheduler must go `active` exactly once (sleep/wake edge, not per slot); \
         got {sched_msgs:?}"
    );
    assert_eq!(
        inactives.len(),
        1,
        "scheduler must go `inactive` exactly once (run-queue drain / park edge); \
         got {sched_msgs:?}"
    );
    // NoOfActiveSchedulers: one active scheduler on the busy edge, zero after park.
    assert_eq!(actives[0], 1, "active must report NoOfActiveSchedulers = 1");
    assert_eq!(
        inactives[0], 0,
        "inactive must report NoOfActiveSchedulers = 0"
    );
}
