//! BEAM-COMPAT: `exit(Pid, kill)` on a TRAP-PARKED process must kill it where
//! it stands -- its continuation must NOT run.
//!
//! OTP's `kill` is unconditional and untrappable: the target dies and no
//! further user code executes in it. DREAM's exit-interrupt path
//! (`interrupt_trap_with_exit_signal`) polls the trap once and, when it cannot
//! resolve, ABANDONS it with `{error, closed}` as the BIF's *return value* and
//! resumes the process -- so the code AFTER the trapping call ran before the
//! process finally died at its next receive. Both call sites gated on
//! `has_pending_observable_exit()`, which folds `trap_exit` into observability
//! but never distinguished `ExitReason::Kill` from a trappable exit.
//!
//! The abandon-and-resume behaviour is CORRECT for a trappable exit (the
//! documented promptness deviation, substrate 1.5 / ADR 0030: a supervisor's
//! `exit(Pid, shutdown)` must reach a process blocked in `gen_tcp:accept
//! infinity`). It is WRONG for a fatal signal, where OTP runs nothing at all.
//!
//! Found by the v0.8 E5 acceptance demo: a `kill` mid-dirty-BIF resumed the
//! victim, which then `send`-ed to a LiveView from beyond the grave.
//!
//! The instrument here is a WATCHER's mailbox: the victim's continuation is a
//! `send` to it. A fatal kill => the watcher receives nothing. A trappable
//! exit to a trapping process => the process survives and the send DOES land
//! (the second test pins that the fix did not over-reach).

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, ModuleValue, Operand,
    PortableModuleAtomImage, Register,
};
use dreamvm_process::{ExitReason, ProcessStatus, Signal, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Term};
use erly_symbols::Atom;

/// A BIF that parks forever: it returns a `Trap` future that never resolves.
/// The purest stand-in for "blocked in a dirty NIF / socket read".
fn never_resolving_bif(_args: &[Term]) -> NativeOutcome {
    NativeOutcome::Trap(Box::pin(std::future::pending()))
}

fn bif_table_with_park() -> BifTable {
    let mut t = BifTable::new();
    let f: BifFn = never_resolving_bif;
    t.extend_entries(std::iter::once(dreamvm_error::BifRegistration::manual(
        "test_park",
        "park",
        0u32,
        0u32,
        f,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )));
    t
}

/// `victim:run/1` -- park in the trapping BIF, then SEND `done` to the watcher
/// pid passed in X[0]. The send is the CONTINUATION: under an unconditional
/// kill it must never execute.
fn victim_module(
    scheduler: &mut Scheduler,
) -> (
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let canonical = ["victim", "run", "test_park", "park", "done"]
        .map(|name| name.parse::<Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [
        module_atom,
        function_atom,
        park_module_atom,
        park_function_atom,
        done_atom,
    ] = &canonical;
    let mod_idx = atom_image.locus_of(module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(function_atom).expect("function locus");
    let park_mod = atom_image
        .locus_of(park_module_atom)
        .expect("park module locus");
    let park_fun = atom_image
        .locus_of(park_function_atom)
        .expect("park function locus");
    let done_idx = atom_image.locus_of(done_atom).expect("done locus");
    let fun_idx = scheduler.atom_table().intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        // A Y-frame to survive the call (BEAM's own shape for a live value
        // across a call_ext).
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        // Stash the watcher pid (X[0]) into Y[0]: the call clobbers X.
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        // Park. On a kill, execution must END here.
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc {
                module: park_mod,
                function: park_fun,
                arity: 0,
                bif_slot: None,
            },
        },
        // ---- THE CONTINUATION (must not run under a kill) ----
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Atom(done_idx))),
            dst: Register::X(1),
        },
        Instruction::Send,
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        mod_idx,
        vec![FunctionIr {
            name: function_locus,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact victim owner");
    (module, fun_idx)
}

/// `watcher:run/0` -- park on an empty `receive`. Its mailbox is the
/// instrument: anything the victim's continuation sends lands here.
fn watcher_module(
    scheduler: &mut Scheduler,
) -> (
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let canonical =
        ["watcher", "run", "ok"].map(|name| name.parse::<Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [module_atom, function_atom, ok_atom] = &canonical;
    let mod_idx = atom_image.locus_of(module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(function_atom).expect("function locus");
    let ok_idx = atom_image.locus_of(ok_atom).expect("ok locus");
    let fun_idx = scheduler.atom_table().intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Atom(ok_idx))),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 5);
    let module = DreamModule::with_defaults(
        atom_image,
        mod_idx,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact watcher owner");
    (module, fun_idx)
}

fn sender_pid(n: u32) -> dreamvm_term::Pid {
    let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
    dreamvm_term::Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
}

/// Spawn watcher + victim, drive until the victim is trap-parked, and return
/// `(scheduler, victim, watcher)`.
fn park_a_victim(trap_exit: bool) -> (Scheduler, dreamvm_term::Pid, dreamvm_term::Pid) {
    let mut sched = Scheduler::new(AtomTable::default(), bif_table_with_park());

    let (w_mod, w_fun) = watcher_module(&mut sched);
    let watcher = sched.spawn_activated_module(
        w_mod,
        EntryPoint {
            function: w_fun,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let (v_mod, v_fun) = victim_module(&mut sched);
    let victim = sched.spawn_activated_module(
        v_mod,
        EntryPoint {
            function: v_fun,
            args: vec![Term::pid(watcher.clone())],
        },
        SpawnOpts::default(),
    );
    if trap_exit {
        sched.test_with_resident_mut_preserving_membership(&victim, |process| {
            process.flags.trap_exit = true;
        });
    }

    let mut parked = false;
    for _ in 0..200 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&victim, |p| p.status == ProcessStatus::TrapWaiting)
            .unwrap_or(false)
        {
            parked = true;
            break;
        }
    }
    assert!(parked, "the victim must park on the trapping BIF");
    let w = sched.test_with_resident(&watcher, |p| p.status.clone());
    assert!(
        matches!(w, Some(ProcessStatus::Waiting)),
        "the watcher must be parked on its receive before the signal; got {w:?}"
    );
    (sched, victim, watcher)
}

/// Drive the scheduler, watching the WATCHER at every slot, and report whether
/// it ever received the victim's continuation message.
///
/// Observing during the drive (not after) is deliberate: once the victim dies
/// and nothing is runnable, the scheduler goes idle and a forever-parked
/// watcher is reaped -- so a post-hoc "is the watcher still there" probe is
/// ambiguous. Delivery is observed at the moment it happens: a queued message,
/// or a watcher that woke out of its `receive` (it consumes and returns).
fn drive_and_watch(sched: &mut Scheduler, watcher: &dreamvm_term::Pid) -> bool {
    for _ in 0..400 {
        if sched
            .test_with_resident(watcher, |p| {
                p.inbox.message_len() > 0 || !matches!(p.status, ProcessStatus::Waiting)
            })
            .unwrap_or(false)
        {
            return true;
        }
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    // One last look after the loop.
    sched
        .test_with_resident(watcher, |p| {
            p.inbox.message_len() > 0 || !matches!(p.status, ProcessStatus::Waiting)
        })
        .unwrap_or(false)
}

/// THE CONTRACT: an unconditional `kill` to a trap-parked process terminates it
/// with NO user code run -- the continuation after the trapping call must not
/// execute, so the watcher's mailbox stays EMPTY.
#[test]
fn a_kill_signal_to_a_trap_parked_process_runs_no_continuation() {
    let (mut sched, victim, watcher) = park_a_victim(false);

    sched
        .test_with_resident_mut_preserving_membership(&victim, |process| {
            process.push_signal(Signal::Exit {
                from: sender_pid(999),
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("victim alive");
    // Drive the wakeup exactly as the production signal path does (this is the
    // `Scheduler::wake_for_signal` route into `interrupt_trap_with_exit_signal`).
    sched.wake_for_signal(victim.clone());

    let received = drive_and_watch(&mut sched, &watcher);

    let status = sched.test_with_resident(&victim, |p| p.status.clone());
    assert!(
        sched
            .test_with_resident(&victim, |p| {
                matches!(p.status, ProcessStatus::Exited | ProcessStatus::Exiting(_))
            })
            .unwrap_or(true),
        "an unconditional kill must terminate the trap-parked victim; status={status:?}"
    );
    assert!(
        !received,
        "BEAM-COMPAT: `exit(Pid, kill)` is unconditional and untrappable -- no user \
         code may run in the target after it. The watcher received the victim's \
         continuation message, i.e. the exit-interrupt path resumed a process it \
         was required to kill."
    );
}

/// The same for an abnormal exit to a NON-trapping process: also fatal, also no
/// continuation. (This is the arm ADR 0030's own comment describes -- "a
/// non-trapping process dies at signal handling even mid-op" -- and which the
/// pre-fix code did not honour.)
#[test]
fn an_abnormal_exit_to_a_non_trapping_parked_process_runs_no_continuation() {
    let (mut sched, victim, watcher) = park_a_victim(false);
    let die = {
        let idx = sched.atom_table().intern("die").expect("intern");
        ExitReason::Abnormal(Term::atom_indexed(idx))
    };

    sched
        .test_with_resident_mut_preserving_membership(&victim, |process| {
            process.push_signal(Signal::Exit {
                from: sender_pid(998),
                reason: die,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("victim alive");
    // Drive the wakeup exactly as the production signal path does (this is the
    // `Scheduler::wake_for_signal` route into `interrupt_trap_with_exit_signal`).
    sched.wake_for_signal(victim.clone());

    assert!(
        !drive_and_watch(&mut sched, &watcher),
        "a fatal abnormal exit to a non-trapping process must run no continuation"
    );
}

/// The fix must NOT over-reach: a TRAPPABLE exit (abnormal, to a process with
/// `trap_exit`) is NOT fatal -- the process legitimately survives, the
/// documented promptness deviation applies (the parked op is abandoned so the
/// process can act on the signal), and its continuation DOES run. This pins the
/// boundary between the two behaviours.
#[test]
fn a_trappable_exit_still_abandons_the_trap_and_resumes() {
    let (mut sched, victim, watcher) = park_a_victim(true);
    let shutdown = {
        let idx = sched.atom_table().intern("shutdown").expect("intern");
        ExitReason::Abnormal(Term::atom_indexed(idx))
    };

    sched
        .test_with_resident_mut_preserving_membership(&victim, |process| {
            process.push_signal(Signal::Exit {
                from: sender_pid(997),
                reason: shutdown,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("victim alive");
    // Drive the wakeup exactly as the production signal path does (this is the
    // `Scheduler::wake_for_signal` route into `interrupt_trap_with_exit_signal`).
    sched.wake_for_signal(victim.clone());

    assert!(
        drive_and_watch(&mut sched, &watcher),
        "a TRAPPABLE exit must still abandon the parked op and resume the process \
         (the documented promptness deviation) -- its continuation RUNS. The fix \
         must not kill a process that OTP would keep alive."
    );
}
