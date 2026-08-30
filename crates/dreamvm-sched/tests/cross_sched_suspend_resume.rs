//! Cross-scheduler `erlang:suspend_process/1,2` + `resume_process/1` of a
//! SIBLING-owned target (#218/#123, the K-A 5f request/reply RESUME leg).
//!
//! # The gap this guards
//!
//! At the N=CPU default a debugger / `dbg` / `int` process homed on scheduler A
//! suspends a process homed on a SIBLING scheduler B. The per-suspender suspend
//! COUNT lives on the target's `Process` record (`Process::suspenders`), which is
//! only mutable under B's owning-scheduler callback. Before the fix,
//! `suspend_process/1` looked the target up in A's Store, missed the
//! sibling-owned record, and raised `badarg` because `is_alive` was false for a
//! non-resident pid. C BEAM returns `true` and actually suspends the process. A latent correctness
//! bug in the N=CPU default.
//!
//! # The primitive
//!
//! Reuses the `process_info` cross-scheduler request/reply machinery (K-A 5f):
//! the suspender registers a per-`req_ref` reply slot (`introspect_reply_waiters`)
//! and routes a `CrossSchedSignal::SuspendProcess` / `ResumeProcess` to the
//! target's home, then TRAPS; the owner applies the suspend / resume against its
//! exact Store resident through the same callback operations the local path
//! uses, then routes a `CrossSchedSignal::
//! IntrospectReply` back; A's drain fills the slot and the trapped suspender
//! resumes with the boolean. A dequeue-time skip of `Suspended` targets holds a
//! suspended sibling off the CPU so it stops progressing until resumed.
//!
//! # Why the caller is one long-lived process
//!
//! OTP tracks the suspend COUNT per SUSPENDER (a resume only counts against the
//! process that took the matching suspend). So the suspend and the matching
//! resume must be issued by the SAME process. The `seq_probe` module is one
//! process that suspends the sibling, parks in a `receive` checkpoint the test
//! drives it through with a `go` message, then resumes -- exactly a debugger's
//! suspend / inspect / resume loop.
//!
//! # Why these tests are deterministic
//!
//! Real `Scheduler`s built by `SchedulerSet::build_with_home_of` over
//! one shared `Environment`, with an explicit resolver pinning the caller A to
//! scheduler 0 and the target B to a sibling. Fixed residency keeps both on
//! those owners.
//! Driving both schedulers a bounded number of slots settles the request ->
//! apply -> ack -> resume round-trip with no thread races. The
//! `cross_sched_process_info_resume.rs` harness shape.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, Operand,
    PortableModuleAtomImage, Register,
};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}
use erly_symbols::Atom;

const SCHED_A: usize = 0;
const SCHED_B: usize = 1;

/// A module whose 0-arity `spin/0` tail-calls itself forever: a live, RUNNABLE
/// target that burns reductions every slot it is dispatched. Its
/// `Process::reductions` climb while it is scheduled and FREEZE while it is
/// suspended -- the runtime progress observable.
fn spin_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: Atom = format!("xsr_spin_{suffix}").parse().expect("module atom");
    let function_atom: Atom = "spin".parse().expect("function atom");
    let atom_image =
        PortableModuleAtomImage::deduplicated([module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_name = atoms.intern("spin").expect("intern spin");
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

/// A single-caller module `seq/1` that runs a SEQUENCE of `erlang:<bif>(B)` calls
/// against the target B (in X0 at entry), parking in a `receive` (any message)
/// BEFORE each call so the test can drive it one operation at a time and inspect
/// B between operations. The last call is a tail call whose result (or raise)
/// becomes the process's exit -- so the final BIF's `true` / `badarg` is
/// observable as the exit.
///
/// Shape (B saved in Y0 across the calls):
/// ```text
///   allocate; move X0 -> Y0
///   <for each op k:>
///     recv(go)            % LoopRec/RemoveMessage, else Wait
///     move Y0 -> X0
///     call_ext[_only last] erlang:<op_k>/1
/// ```
fn seq_probe(atoms: &AtomTable, suffix: &str, bifs: &[&str]) -> (DreamModule, AtomIndex) {
    assert!(!bifs.is_empty(), "seq_probe needs at least one op");
    let module_atom: Atom = format!("xsr_seq_{suffix}").parse().expect("module atom");
    let function_atom: Atom = "seq".parse().expect("function atom");
    let erlang_atom: Atom = "erlang".parse().expect("erlang atom");
    let bif_atoms: Vec<Atom> = bifs
        .iter()
        .map(|name| name.parse().expect("BIF atom"))
        .collect();
    let mut image_atoms = vec![
        module_atom.clone(),
        function_atom.clone(),
        erlang_atom.clone(),
    ];
    image_atoms.extend(bif_atoms.iter().cloned());
    let atom_image =
        PortableModuleAtomImage::deduplicated(image_atoms).expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let erlang = atom_image.locus_of(&erlang_atom).expect("erlang locus");
    let func_name = atoms.intern("seq").expect("intern seq");

    // Label numbering: 1 = entry; per op k (0-based) uses recv-head 10+k*2 and
    // wait 11+k*2.
    let recv_head = |k: usize| Label((10 + k * 2) as u32);
    let wait_lbl = |k: usize| Label((11 + k * 2) as u32);

    let mut instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        // Save B (X0) into Y0 -- it survives the non-tail calls.
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
    ];

    let last = bifs.len() - 1;
    // Pass 1: the op blocks, contiguous. A non-tail `CallExt` falls through to the
    // NEXT op's recv-head; the final `CallExtOnly` tail-calls out. The paired
    // `Wait` blocks live at the end (pass 2) so the non-tail fall-through never
    // re-parks on the same receive.
    for (k, bif_atom) in bif_atoms.iter().enumerate() {
        let bif_locus = atom_image.locus_of(bif_atom).expect("BIF locus");
        instructions.push(Instruction::Label { n: recv_head(k).0 });
        instructions.push(Instruction::LoopRec {
            fail: wait_lbl(k),
            dst: Register::X(0),
        });
        instructions.push(Instruction::RemoveMessage);
        // Restore B into X0 for the call.
        instructions.push(Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        });
        if k == last {
            // Tail call: deallocate then call_ext_only; its result is the exit.
            instructions.push(Instruction::Deallocate { n: 1 });
            instructions.push(Instruction::CallExtOnly {
                arity: 1,
                dest: ExtFunc {
                    module: erlang.clone(),
                    function: bif_locus,
                    arity: 1,
                    bif_slot: None,
                },
            });
        } else {
            // Non-tail call: returns here, X0 = result (ignored); falls through to
            // the next op's recv-head.
            instructions.push(Instruction::CallExt {
                arity: 1,
                dest: ExtFunc {
                    module: erlang.clone(),
                    function: bif_locus,
                    arity: 1,
                    bif_slot: None,
                },
            });
        }
    }
    // Pass 2: the receive Wait blocks, reached only via each `LoopRec`'s fail
    // jump. A `Wait` parks the process; on a message it retries its recv-head.
    for k in 0..bifs.len() {
        instructions.push(Instruction::Label { n: wait_lbl(k).0 });
        instructions.push(Instruction::Wait {
            start: recv_head(k),
        });
    }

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
            name: function_locus,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

fn n_scheds(n: usize) -> (Vec<Scheduler>, Arc<Mutex<HashMap<LocalPidKey, usize>>>) {
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        n,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&0)
        }),
    );
    (set.into_schedulers(), placement)
}

/// Spawn the `spin/0` loop on scheduler `sched` and drive it a few slots so it is
/// a live, running target with a non-zero reduction count.
fn spawn_spin_on(
    scheds: &mut [Scheduler],
    placement: &Arc<Mutex<HashMap<LocalPidKey, usize>>>,
    sched: usize,
    suffix: &str,
) -> DreamPid {
    let (module, func) = spin_module(scheds[sched].atom_table(), suffix);
    let module = scheds[sched]
        .activate_portable_module(Arc::new(module))
        .expect("spinner fixture activates");
    let b = scheds[sched].spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let b = b;
    placement
        .lock()
        .unwrap()
        .insert(local_pid_key(&b, scheds[sched].vm_identity_domain()), sched);
    for _ in 0..3 {
        let _ = scheds[sched].run_one();
    }
    b
}

/// Spawn the `seq/1` caller on scheduler 0 with target B and the op sequence.
fn spawn_seq_probe(
    scheds: &mut [Scheduler],
    placement: &Arc<Mutex<HashMap<LocalPidKey, usize>>>,
    suffix: &str,
    target: &DreamPid,
    bifs: &[&str],
) -> DreamPid {
    let (module, func) = seq_probe(scheds[SCHED_A].atom_table(), suffix, bifs);
    let module = scheds[SCHED_A]
        .activate_portable_module(Arc::new(module))
        .expect("sequence probe fixture activates");
    let target = target.clone();
    let a = scheds[SCHED_A].spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![Term::pid(target)],
        },
        SpawnOpts::default(),
    );
    let a = a;
    placement.lock().unwrap().insert(
        local_pid_key(&a, scheds[SCHED_A].vm_identity_domain()),
        SCHED_A,
    );
    a
}

/// Outcome of driving the caller a step: it either exited (with the last BIF's
/// value or a crash reason), or parked at the next `receive` checkpoint.
#[derive(Debug)]
enum Step {
    Exited(Term),
    Crashed,
    Parked,
}

/// Drive both schedulers until caller A either exits or parks in `receive`.
/// A generous bounded slot count settles any pending cross-scheduler round-trip.
fn drive_step(scheds: &mut [Scheduler], a: &DreamPid) -> Step {
    // Give the round-trip room, then require A to be observably parked
    // (Waiting) or gone. Poll each slot; return the moment A exits.
    for _ in 0..400 {
        match scheds[SCHED_A].run_one() {
            RunResult::Exited(pid, _, value) if pid == *a => {
                return Step::Exited(value);
            }
            RunResult::Exception(pid, _) if pid == *a => return Step::Crashed,
            _ => {}
        }
        for sched in scheds.iter_mut().skip(1) {
            let _ = sched.run_one();
        }
        // Parked at a receive checkpoint: Waiting and no pending trap.
        if scheds[SCHED_A]
            .test_with_resident(a, |p| p.status == ProcessStatus::Waiting)
            .unwrap_or(false)
        {
            return Step::Parked;
        }
    }
    panic!("caller A neither exited nor parked within 400 slots");
}

/// Wake caller A (send it a `go` message) so it advances past its current
/// `receive` checkpoint.
fn send_go(scheds: &mut [Scheduler], a: &DreamPid) {
    let go = Term::atom(Atom::from_utf8(b"go").expect("ascii atom"));
    scheds[SCHED_A].test_with_resident_ops(|residents| residents.deliver_external(a, go));
}

fn is_atom_named(t: &Term, name: &str) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

fn status_of(sched: &Scheduler, pid: &DreamPid) -> ProcessStatus {
    sched
        .test_with_resident(pid, |process| process.status.clone())
        .expect("target still resident")
}

fn reductions_of(sched: &Scheduler, pid: &DreamPid) -> u64 {
    sched
        .test_with_resident(pid, |process| process.reductions)
        .expect("target still resident")
}

/// Headline: A on scheduler 0 suspends B (a spinner) homed on scheduler 1; B
/// stops progressing (reductions freeze, status Suspended); A resumes B (the SAME
/// caller); B progresses again. Both BIF calls return `true`.
#[test]
fn suspend_then_resume_of_sibling_halts_and_releases() {
    let (mut scheds, placement) = n_scheds(2);
    let b = spawn_spin_on(&mut scheds, &placement, SCHED_B, "halt");
    let a = spawn_seq_probe(
        &mut scheds,
        &placement,
        "halt",
        &b,
        &["suspend_process", "resume_process"],
    );

    // Drive A to its first checkpoint (parked BEFORE the suspend). B is a live
    // spinner with a non-zero reduction count.
    assert!(matches!(drive_step(&mut scheds, &a), Step::Parked));
    assert!(
        reductions_of(&scheds[SCHED_B], &b) > 0,
        "spinner must have run before the suspend"
    );

    // go #1: A suspends the sibling B, then parks at the next checkpoint.
    send_go(&mut scheds, &a);
    assert!(matches!(drive_step(&mut scheds, &a), Step::Parked));

    // B is now Suspended in its owner's Store, the authoritative "halted"
    // observable. Before the fix this raised badarg on A instead.
    assert_eq!(
        status_of(&scheds[SCHED_B], &b),
        ProcessStatus::Suspended,
        "sibling B must be Suspended in its owner's Store after a cross-sched suspend"
    );

    // B does not progress: drive scheduler 1 hard; reductions stay frozen (a
    // suspended target is skipped at dequeue, never dispatched).
    let reds_frozen = reductions_of(&scheds[SCHED_B], &b);
    for _ in 0..50 {
        let _ = scheds[SCHED_B].run_one();
    }
    assert_eq!(
        reductions_of(&scheds[SCHED_B], &b),
        reds_frozen,
        "suspended sibling must NOT progress: reductions advanced while suspended"
    );

    // go #2: the SAME caller A resumes B; A exits with the resume result `true`.
    send_go(&mut scheds, &a);
    match drive_step(&mut scheds, &a) {
        Step::Exited(v) => assert!(
            is_atom_named(&v, "true"),
            "resume_process(SiblingPid) by the suspender must return true, got {v:?}"
        ),
        other => panic!("A must exit true after resuming, got {other:?}"),
    }

    // B is schedulable again and progresses.
    assert_ne!(
        status_of(&scheds[SCHED_B], &b),
        ProcessStatus::Suspended,
        "sibling B must no longer be Suspended after a cross-sched resume"
    );
    let reds_released = reductions_of(&scheds[SCHED_B], &b);
    for _ in 0..5 {
        let _ = scheds[SCHED_B].run_one();
    }
    assert!(
        reductions_of(&scheds[SCHED_B], &b) > reds_released,
        "resumed sibling must progress again: reductions did not advance after resume"
    );
}

/// The suspend COUNT is nested: two suspends of a sibling need two resumes. After
/// the FIRST resume the sibling stays Suspended; the SECOND releases it. All four
/// ops are by the SAME caller.
#[test]
fn nested_sibling_suspend_needs_matching_resumes() {
    let (mut scheds, placement) = n_scheds(2);
    let b = spawn_spin_on(&mut scheds, &placement, SCHED_B, "nest");
    let a = spawn_seq_probe(
        &mut scheds,
        &placement,
        "nest",
        &b,
        &[
            "suspend_process",
            "suspend_process",
            "resume_process",
            "resume_process",
        ],
    );

    // Park before op 0.
    assert!(matches!(drive_step(&mut scheds, &a), Step::Parked));

    // Two suspends (go #1, go #2) -> Suspended (count 2).
    send_go(&mut scheds, &a);
    assert!(matches!(drive_step(&mut scheds, &a), Step::Parked));
    send_go(&mut scheds, &a);
    assert!(matches!(drive_step(&mut scheds, &a), Step::Parked));
    assert_eq!(
        status_of(&scheds[SCHED_B], &b),
        ProcessStatus::Suspended,
        "two suspends -> Suspended"
    );

    // First resume (go #3): count 2 -> 1, still Suspended.
    send_go(&mut scheds, &a);
    assert!(matches!(drive_step(&mut scheds, &a), Step::Parked));
    assert_eq!(
        status_of(&scheds[SCHED_B], &b),
        ProcessStatus::Suspended,
        "one resume of a doubly-suspended sibling keeps it Suspended (count 2 -> 1)"
    );

    // Second resume (go #4): count 1 -> 0, released; A exits true.
    send_go(&mut scheds, &a);
    match drive_step(&mut scheds, &a) {
        Step::Exited(v) => assert!(is_atom_named(&v, "true"), "final resume returns true"),
        other => panic!("A must exit true after the second resume, got {other:?}"),
    }
    assert_ne!(
        status_of(&scheds[SCHED_B], &b),
        ProcessStatus::Suspended,
        "second resume releases the sibling (count 1 -> 0)"
    );
}

/// `resume_process/1` of a sibling the caller never suspended is `badarg` -- the
/// owner's `resume_target` returns `None` ("no previous suspend"), acked back and
/// raised on the caller. A single-op caller that never suspended B crashes.
#[test]
fn resume_of_never_suspended_sibling_is_badarg() {
    let (mut scheds, placement) = n_scheds(2);
    let b = spawn_spin_on(&mut scheds, &placement, SCHED_B, "nosusp");
    let a = spawn_seq_probe(&mut scheds, &placement, "nosusp", &b, &["resume_process"]);

    // Park before the resume.
    assert!(matches!(drive_step(&mut scheds, &a), Step::Parked));
    // go: resume a never-suspended sibling -> badarg -> A crashes.
    send_go(&mut scheds, &a);
    assert!(
        matches!(drive_step(&mut scheds, &a), Step::Crashed),
        "resume of a never-suspended sibling must raise badarg on the caller"
    );
    // B was untouched: still a live, schedulable spinner.
    assert_ne!(
        status_of(&scheds[SCHED_B], &b),
        ProcessStatus::Suspended,
        "a badarg resume must not have suspended B"
    );
}

/// #138: a suspender that DIES while holding a suspend on a SIBLING-owned target
/// must release it -- a dead debugger cannot leave a worker frozen forever (OTP
/// auto-resumes via the suspend-monitor DOWN). A on scheduler 0 suspends spinner B
/// on scheduler 1, then A EXITS (its only op is the suspend, whose tail-call
/// result becomes the exit). After A is gone, B must be RESUMED and progressing
/// again -- the cross-scheduler exit-cleanup that `release_remote_suspends_by`
/// routes as a fire-and-forget `ReleaseSuspend` to B's owner.
#[test]
fn sibling_suspend_released_when_suspender_exits() {
    let (mut scheds, placement) = n_scheds(2);
    let b = spawn_spin_on(&mut scheds, &placement, SCHED_B, "exit");
    // A's ONLY op is the suspend: the tail call's `true` becomes A's exit value,
    // so A dies immediately after suspending B while still holding the suspend.
    let a = spawn_seq_probe(&mut scheds, &placement, "exit", &b, &["suspend_process"]);

    // Park before the suspend; B is a live spinner with a non-zero reduction count.
    assert!(matches!(drive_step(&mut scheds, &a), Step::Parked));
    assert!(
        reductions_of(&scheds[SCHED_B], &b) > 0,
        "spinner must have run before the suspend"
    );

    // go: A suspends B and immediately EXITS with `true`.
    send_go(&mut scheds, &a);
    match drive_step(&mut scheds, &a) {
        Step::Exited(v) => assert!(
            is_atom_named(&v, "true"),
            "A must exit true after suspending the sibling, got {v:?}"
        ),
        other => panic!("A must exit after suspending, got {other:?}"),
    }

    // A's exit routed a `ReleaseSuspend` to B's owner (scheduler 1). Drive both
    // schedulers so scheduler 1 drains + applies it. B must be released.
    for _ in 0..400 {
        let _ = scheds[SCHED_A].run_one();
        let _ = scheds[SCHED_B].run_one();
        if scheds[SCHED_B]
            .test_with_resident(&b, |p| p.status != ProcessStatus::Suspended)
            .unwrap_or(false)
        {
            break;
        }
    }
    assert_ne!(
        status_of(&scheds[SCHED_B], &b),
        ProcessStatus::Suspended,
        "sibling B must be RESUMED after its suspender A exits (dead suspender must not wedge it)"
    );

    // B is schedulable again and its reductions climb -- it is no longer frozen.
    let reds_released = reductions_of(&scheds[SCHED_B], &b);
    for _ in 0..5 {
        let _ = scheds[SCHED_B].run_one();
    }
    assert!(
        reductions_of(&scheds[SCHED_B], &b) > reds_released,
        "released B must progress again: reductions did not advance after the suspender exited"
    );
}

/// The primitive is N-agnostic: at N=4, with A on scheduler 0 and B on scheduler
/// 3, the suspend routes to home index 3, applies there, and the ack routes back
/// to 0. Proves the home-index routing is not hardwired to a two-scheduler pair.
#[test]
fn suspend_of_sibling_resolves_at_n4() {
    let (mut scheds, placement) = n_scheds(4);
    let b = spawn_spin_on(&mut scheds, &placement, 3, "n4");
    let a = spawn_seq_probe(&mut scheds, &placement, "n4", &b, &["suspend_process"]);

    // Park before the suspend, then fire it; A exits with the suspend result.
    assert!(matches!(drive_step(&mut scheds, &a), Step::Parked));
    send_go(&mut scheds, &a);
    match drive_step(&mut scheds, &a) {
        Step::Exited(v) => assert!(
            is_atom_named(&v, "true"),
            "N=4 suspend_process(SiblingPid on sched 3) must return true, got {v:?}"
        ),
        other => panic!("N=4: A must exit true after suspending, got {other:?}"),
    }
    assert_eq!(
        status_of(&scheds[3], &b),
        ProcessStatus::Suspended,
        "N=4: B on scheduler 3 must be Suspended after the cross-sched suspend"
    );
}
