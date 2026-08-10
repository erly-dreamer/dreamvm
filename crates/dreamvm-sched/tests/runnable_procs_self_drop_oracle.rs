//! Differential oracle: a self-registered `[runnable_procs]` profiler never
//! receives `{profile, Self, ...}` messages about its OWN runnable transitions.
//!
//! # OTP semantics
//!
//! OTP's system-profile messages are enqueued to a global system-message queue
//! (`enqueue_sys_msg_unlocked(SYS_MSG_TYPE_SYSPROF, from, ...)`,
//! `erts/emulator/beam/erl_trace.c:2405`) and delivered by the dedicated
//! `sys_msg_dispatcher` thread. At DELIVERY the dispatcher resolves the receiver
//! (`receiver = erts_get_system_profile()`, `erl_trace.c:2766`) and applies the
//! `from == receiver` drop (`erl_trace.c:2769`, `goto drop_sys_msg`): a message
//! whose `from` (the profiled process) equals the profiler is discarded. For
//! `runnable_procs`, `from = p->common.id`, so a process that registered ITSELF
//! as the profiler never receives profile messages about its own
//! runnable<->non-runnable transitions.
//!
//! Empirically confirmed against OTP 29.0.5 (mise-pinned): a self-registered
//! `[runnable_procs]` profiler that spawns a busy worker collects only
//! `{profile, Worker, ...}` messages -- `self_msgs = 0`.
//!
//! # What this pins
//!
//! DREAM's emit sites deliver profile messages inline via `deliver_external`,
//! which enqueues onto the profiler's mailbox (delivered on the profiler's own
//! schedule -- the OTP `erts_queue_message` final step). This oracle pins the
//! missing dispatcher semantic: the emit must be SUPPRESSED when the profiled
//! process is itself the registered profiler, so DREAM's profile message SET
//! matches OTP's (no self-messages) rather than looping the profiler's own wakes
//! back into its mailbox.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Pid, ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
}

/// Build a scheduler with the `fairness_balanced` fixture (the `spin/1`
/// CPU-bound countdown) loaded.
fn build_sched() -> (Scheduler, DreamModule) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_balanced");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.register_module(Arc::new(module.clone()));
    (sched, module)
}

/// Spawn a process that parks immediately (an infinite `receive`) so its mailbox
/// accumulates every profile message delivered to it without being consumed. It
/// is woken (Waiting -> Runnable -> scheduled) each time a profile message is
/// delivered, so it undergoes its OWN runnable transitions -- exactly the case
/// OTP's `from == receiver` drop suppresses.
fn spawn_parked(sched: &mut Scheduler) -> Pid {
    use dreamvm_ir::{FunctionIr, Instruction, Label, LabelOffsets, Register};

    let at = sched.atom_table();
    let mod_name = at.intern("parked_profiler").expect("intern");
    let func_name = at.intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let m = DreamModule::with_defaults(
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    sched.register_module(Arc::new(m.clone()));
    sched.spawn(
        m,
        EntryPoint {
            function: func_name,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

/// The pid in element 2 of a `{profile, Pid, Activity, Where, Ts}` 5-tuple;
/// `None` for any other message (scheduler 6-tuples, non-profile messages).
fn runnable_proc_pid(t: &Term) -> Option<dreamvm_term::Pid> {
    let ReprView::Tuple(e) = t.view() else {
        return None;
    };
    if e.len() != 5 {
        return None;
    }
    let lead = matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "profile");
    if !lead {
        return None;
    }
    match e[1].view() {
        ReprView::Pid(p) => Some(p.clone()),
        _ => None,
    }
}

#[test]
fn system_profile_runnable_procs_drops_self_messages() {
    let (mut sched, module) = build_sched();
    let profiler = spawn_parked(&mut sched);

    // Register the parked process as the [runnable_procs] profiler of ITSELF.
    // Install the scheduler's per-VM registries so the BIF (via
    // current_or_fallback) writes to THIS scheduler's system_profile slot, the
    // same slot the schedule-IN/OUT hooks read via _on.
    dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
    let profiler_term = Term::pid(profiler.clone());
    let options = Term::cons(atom("runnable_procs"), Term::nil());
    {
        let mut resident_ops = dreamvm_process::ResidentOps::bind(sched.process_table_mut(), None);
        dreamvm_bif_erlang::trace::bif_system_profile_2_inner(
            &profiler,
            profiler_term,
            options,
            &mut resident_ops,
        )
        .expect("system_profile(Profiler, [runnable_procs]) must register");
    }
    dreamvm_bif_erlang::vm_registries::clear_current_vm();

    // A CPU-bound worker whose runnable transitions generate `{profile, Worker,
    // ...}` messages to the profiler. Delivering those wakes the profiler, which
    // is then scheduled in -- the moment a naive emitter would fire a
    // `{profile, Profiler, active}` self-message.
    let spin = sched.atom_table().intern("spin").expect("intern");
    let worker = sched.spawn(
        module,
        EntryPoint {
            function: spin,
            args: vec![Term::int(20_000)],
        },
        SpawnOpts::default(),
    );

    let mut worker_exited = false;
    for _ in 0..200_000 {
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
    {
        let mut resident_ops = dreamvm_process::ResidentOps::bind(sched.process_table_mut(), None);
        dreamvm_bif_erlang::trace::bif_system_profile_2_inner(
            &profiler,
            atom("undefined"),
            Term::nil(),
            &mut resident_ops,
        )
        .expect("clearing system_profile must succeed");
    }
    dreamvm_bif_erlang::vm_registries::clear_current_vm();

    let msgs = sched
        .process_table_mut()
        .get(&profiler)
        .expect("profiler exists")
        .inbox
        .peek_all();

    let profile_pids: Vec<dreamvm_term::Pid> = msgs.iter().filter_map(runnable_proc_pid).collect();
    let self_msgs = profile_pids.iter().filter(|p| *p == &profiler).count();
    let worker_msgs = profile_pids.iter().filter(|p| *p == &worker).count();

    // OTP's `from == receiver` drop: a self-registered profiler receives ZERO
    // profile messages about its own runnable transitions.
    assert_eq!(
        self_msgs, 0,
        "a self-registered [runnable_procs] profiler must NOT receive \
         {{profile, Self, ...}} messages about its own transitions (OTP \
         from == receiver drop, erl_trace.c:2769); got {self_msgs} self-messages"
    );
    // Sanity: the profiler DOES observe the worker (proves emission is live and
    // the self-drop did not over-suppress).
    assert!(
        worker_msgs >= 1,
        "the profiler must still observe the worker's runnable transitions; \
         got {worker_msgs} worker messages"
    );
}
