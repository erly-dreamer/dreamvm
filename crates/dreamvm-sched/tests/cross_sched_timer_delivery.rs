//! Cross-scheduler timer delivery (multi-scheduler K-A cluster sweep).
//!
//! # The bug
//!
//! The timer wheel (`erlang:start_timer/3,4`, `erlang:send_after`) is
//! per-scheduler: a timer fires on whatever scheduler armed it. But timer
//! delivery once resolved the destination via a bare send against the arming
//! scheduler's Store. At N=1 every local pid is self-owned so the send
//! always hits; at N>1 the target may be owned by a SIBLING and the timeout is
//! silently dropped. `send_after(T, Pid, Msg)` / `start_timer(T, Pid, Msg)`
//! where `Pid` (or a
//!    registered name) is a process homed on another scheduler: the timer goes
//!    into the ARMING process's home wheel, fires there, and the bare `send`
//!    misses the sibling-owned target.
//!
//! The fix routes the fire-time delivery through `deliver_to_local_pid_routed`
//! (the same cross-scheduler send seam `!` / `op_send` use). At N=1 (no outbox)
//! the delivery takes the same local resident-operation path.
//!
//! # Determinism
//!
//! Two real `Scheduler`s over one shared `Environment`, with Q fixed on
//! scheduler 1. A due-now timer targeting Q is armed directly in scheduler 0's
//! wheel; `expire_timers` runs on scheduler 0 (the arming side); scheduler 1
//! drains its inbox and Q observes the timeout. No thread races.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid as DreamPid, ReprView, Term};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;

fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom = format!("xtimer_recv_{suffix}")
        .parse()
        .expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image =
        dreamvm_ir::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Wait { start: Label(2) },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: func_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, atoms.intern("loop").expect("entry atom"))
}

fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_loop_module(sched.atom_table(), suffix);
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate parked receiver module");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    pid
}

fn two_scheds_with_pinned_pair() -> (Vec<Scheduler>, DreamPid, DreamPid) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&0)
        }),
    );
    let mut scheds = set.into_schedulers();

    let p = spawn_parked_receiver(&mut scheds[SCHED_P], "p");
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_P].vm_identity_domain()),
        SCHED_P,
    );
    let q = spawn_parked_receiver(&mut scheds[SCHED_Q], "q");
    placement.lock().unwrap().insert(
        local_pid_key(&q, scheds[SCHED_Q].vm_identity_domain()),
        SCHED_Q,
    );

    assert!(scheds[SCHED_Q].test_contains_resident(&q));
    assert!(!scheds[SCHED_P].test_contains_resident(&q));

    (scheds, p, q)
}

fn settle(sched: &mut Scheduler) {
    for _ in 0..8 {
        let _ = sched.run_one();
    }
}

/// A due-now timer armed in scheduler 0's wheel but targeting Q (homed on
/// scheduler 1) must deliver `{timeout, Ref, 99}` into Q's mailbox. Pre-fix the
/// bare owner-local send against scheduler 0's Store missed and the timeout
/// dropped.
#[test]
fn timer_delivers_to_sibling_scheduler_target() {
    let (mut scheds, _p, q) = two_scheds_with_pinned_pair();

    // Arm a due-now timer in scheduler 0's wheel addressed to Q (sibling-owned).
    let now = dreamvm_timer::now_ms();
    let q_dest = OffHeapTerm::detach(&Term::pid(q.clone()));
    let payload = OffHeapTerm::detach(&Term::from(99i64));
    let timer_ref = scheds[SCHED_P].test_with_resident_ops(|residents| {
        residents.start_timer(
            now,
            0, // delay 0 -> already due
            q_dest,
            payload,
            dreamvm_timer::DeliveryKind::Wrapped,
        )
    });

    // Fire the wheel on scheduler 0 (the arming side). This must ROUTE the
    // timeout to Q's home inbox rather than dropping it on a bare local miss.
    let fired = scheds[SCHED_P].test_expire_timers(now + 1);
    assert_eq!(fired, 1, "the due timer must fire on the arming scheduler");

    // Scheduler 1 drains its inbox; Q observes the timeout.
    settle(&mut scheds[SCHED_Q]);

    let got_timeout = scheds[SCHED_Q]
        .test_with_resident(&q, |q_proc| {
            q_proc.inbox.message_iter().any(|m| {
                let ReprView::Tuple(t) = m.view() else {
                    return false;
                };
                t.len() == 3
                    && matches!(t.first().map(|e| e.view()), Some(ReprView::Atom(a)) if a.atom().as_str() == "timeout")
                    && matches!(t.get(1).map(|e| e.view()), Some(ReprView::Ref(r)) if r == &timer_ref)
                    && matches!(t.get(2).map(|e| e.view()), Some(ReprView::Int(99)))
            })
        })
        .expect("Q still alive on its scheduler");
    assert!(
        got_timeout,
        "a timer armed on scheduler 0 targeting a sibling-owned process must \
         deliver {{timeout, Ref, 99}} across schedulers; the cross-scheduler \
         timer delivery dropped it"
    );
}
