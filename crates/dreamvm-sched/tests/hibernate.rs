//! Faithful `erlang:hibernate/3` through the real interpreter + scheduler.
//!
//! These tests drive the genuine interp dispatch loop and scheduler park/resume
//! machinery -- no mocking the VM. They build small IR modules (the same shape
//! `dreamvm-loader` produces from `.beam` bytes) and run them end-to-end.
//!
//! The contract under test (OTP `bif.c` `hibernate_3` -> `beam_common.c`
//! `erts_hibernate`): `erlang:hibernate(Module, Function, Args)` DISCARDS the
//! call stack, GC-shrinks the heap, and becomes purely message-driven; on the
//! next message the process resumes by applying `Module:Function(Args)` from a
//! collapsed stack -- it NEVER returns to its caller. `proc_lib:hibernate/3`
//! (which gen_server's `{ok, State, hibernate}` path uses) routes through this
//! BIF, so Phoenix channels and idle LiveView processes depend on it.
//!
//! Before this work `hibernate/3` was entirely unimplemented: the dispatch loop
//! had no intercept, so it fell through to the BIF table, found nothing, and the
//! process died with `undef`. `undef` on the steady-state idle path would fail
//! the v0.5 acceptance ("connection stays up after idle"); the
//! `undef`-without-resume failure mode is exactly what `resumes_*` asserts is
//! gone.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, ModuleValue, Operand,
    PortableModuleAtomImage, Register,
};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, ReprView, Term};
use erly_symbols::Atom;

fn literal(value: ModuleValue) -> Operand {
    Operand::Literal(Box::new(value))
}

#[derive(Clone)]
enum TestLiteral {
    Small(i64),
    Atom(Atom),
}

impl TestLiteral {
    fn module_value(&self, image: &PortableModuleAtomImage) -> ModuleValue {
        match self {
            Self::Small(value) => ModuleValue::Small(*value),
            Self::Atom(atom) => {
                ModuleValue::Atom(image.locus_of(atom).expect("literal atom locus"))
            }
        }
    }
}

/// Build the hibernator module: `hib:start/0` loads `(M, F, Args)` into
/// `X0/X1/X2` then calls `erlang:hibernate/3`. The BIF never returns; on a
/// later message the process resumes at `M:F(Args)`.
fn hibernator_module(
    atoms: &AtomTable,
    resume_mod: &str,
    resume_fun: &str,
    resume_args: Vec<TestLiteral>,
) -> (DreamModule, AtomIndex) {
    let module_atom: Atom = "hib".parse().unwrap();
    let start_atom: Atom = "start".parse().unwrap();
    let resume_module_atom: Atom = resume_mod.parse().unwrap();
    let resume_function_atom: Atom = resume_fun.parse().unwrap();
    let erlang_atom: Atom = "erlang".parse().unwrap();
    let hibernate_atom: Atom = "hibernate".parse().unwrap();
    let mut image_atoms = vec![
        module_atom.clone(),
        start_atom.clone(),
        resume_module_atom.clone(),
        resume_function_atom.clone(),
        erlang_atom.clone(),
        hibernate_atom.clone(),
    ];
    image_atoms.extend(resume_args.iter().filter_map(|arg| match arg {
        TestLiteral::Atom(atom) => Some(atom.clone()),
        TestLiteral::Small(_) => None,
    }));
    let atom_image = PortableModuleAtomImage::deduplicated(image_atoms).unwrap();
    let name_idx = atom_image.locus_of(&module_atom).unwrap();
    let start_locus = atom_image.locus_of(&start_atom).unwrap();
    let resume_module = atom_image.locus_of(&resume_module_atom).unwrap();
    let resume_function = atom_image.locus_of(&resume_function_atom).unwrap();
    let erlang = atom_image.locus_of(&erlang_atom).unwrap();
    let hibernate = atom_image.locus_of(&hibernate_atom).unwrap();
    let start_idx = atoms.intern("start").unwrap();

    let mut instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Move {
            src: literal(ModuleValue::Atom(resume_module)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: literal(ModuleValue::Atom(resume_function)),
            dst: Register::X(1),
        },
    ];
    for (position, arg) in resume_args.iter().rev().enumerate() {
        instructions.push(Instruction::PutList {
            head: literal(arg.module_value(&atom_image)),
            tail: if position == 0 {
                literal(ModuleValue::Nil)
            } else {
                Operand::Register(Register::X(2))
            },
            dst: Register::X(2),
        });
    }
    if resume_args.is_empty() {
        instructions.push(Instruction::Move {
            src: literal(ModuleValue::Nil),
            dst: Register::X(2),
        });
    }
    instructions.extend([
        Instruction::CallExt {
            arity: 3,
            dest: ExtFunc {
                module: erlang,
                function: hibernate,
                arity: 3,
                bif_slot: None,
            },
        },
        // Unreachable: hibernate/3 never returns. A `Move` of a sentinel the
        // tests assert is NEVER observed -- if the process resumed HERE (the
        // fixture-shaped `ip+1` bug) instead of at the MFA, the exit value would
        // be this sentinel, not the MFA result.
        Instruction::Move {
            src: literal(ModuleValue::Small(-1)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ]);
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: start_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, start_idx)
}

/// Build a one-argument resume module `resume:wake/1` that returns its argument
/// unchanged. The process's exit value is therefore the resume arg, proving the
/// MFA ran with the args carried through the hibernate.
fn resume_module(atoms: &AtomTable) -> Arc<DreamModule> {
    let module_atom: Atom = "resume".parse().unwrap();
    let function_atom: Atom = "wake".parse().unwrap();
    let atom_image =
        PortableModuleAtomImage::deduplicated([module_atom.clone(), function_atom.clone()])
            .unwrap();
    let name_idx = atom_image.locus_of(&module_atom).unwrap();
    let wake_locus = atom_image.locus_of(&function_atom).unwrap();
    let _ = atoms.intern("wake").unwrap();
    let instructions = vec![
        Instruction::Label { n: 1 },
        // X(0) already holds the single arg; just return it.
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    Arc::new(DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: wake_locus,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    ))
}

/// Drive `run_one` up to `slots` times; return the exit value of `pid` if it
/// exits, else `None`.
fn drive_until_exit(sched: &mut Scheduler, pid: &dreamvm_term::Pid, slots: usize) -> Option<Term> {
    for _ in 0..slots {
        if let RunResult::Exited(p, _, val) = sched.run_one()
            && &p == pid
        {
            return Some(val);
        }
    }
    None
}

/// Drive until `pid` raises an uncaught exception; return its `Debug` rendering
/// (which contains the reason atom). Panics if the process exits cleanly or the
/// budget runs out -- both are test failures for an error-path assertion.
fn drive_until_exception(sched: &mut Scheduler, pid: &dreamvm_term::Pid, slots: usize) -> String {
    for _ in 0..slots {
        match sched.run_one() {
            RunResult::Exception(p, err) if &p == pid => return format!("{err:?}"),
            RunResult::Exited(p, _, val) if &p == pid => {
                panic!("process exited cleanly with {val:?}; expected an exception")
            }
            _ => {}
        }
    }
    panic!("process did not raise an exception within {slots} slots");
}

/// hibernate/3 parks the process (Waiting), discards its stack, and -- on the
/// next message -- resumes by applying `Module:Function(Args)`, exiting with the
/// MFA's result. This is the proc_lib hibernate steady-state idle path.
#[test]
fn hibernate3_parks_then_resumes_via_mfa_on_message() {
    let atoms = AtomTable::default();
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());

    let resume = sched
        .activate_portable_module(resume_module(&atoms))
        .expect("resume fixture activates");
    assert_eq!(resume.module().module_name().as_str(), "resume");

    // Resume with the atom `awake` so the exit value uniquely identifies the
    // MFA-resume path (not the unreachable `-1` sentinel after the call).
    let awake_atom: Atom = "awake".parse().unwrap();
    let awake = Term::atom(awake_atom.clone());
    let (hib_mod, start) = hibernator_module(
        &atoms,
        "resume",
        "wake",
        vec![TestLiteral::Atom(awake_atom)],
    );
    let hib_mod = sched
        .activate_portable_module(Arc::new(hib_mod))
        .expect("hibernator fixture activates");
    let pid = sched.spawn_activated_module(
        hib_mod,
        EntryPoint {
            function: start,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Drive to the hibernate park. The process must end up Waiting -- NOT exited
    // with `undef` (the pre-fix behaviour) and NOT resumed at the post-call
    // sentinel.
    for _ in 0..10 {
        match sched.run_one() {
            RunResult::Exited(p, _, val) if p == pid => {
                panic!("process exited at hibernate instead of parking: {val:?}");
            }
            RunResult::Waiting(p) if p == pid => break,
            RunResult::Drained => break,
            _ => {}
        }
    }
    assert_eq!(
        sched.test_with_resident(&pid, |p| p.status.clone()),
        Some(ProcessStatus::Waiting),
        "hibernate/3 must PARK the process (Waiting), not let it exit or undef"
    );
    assert!(
        sched.vm_registries().gc_accounting.totals().0 >= 1,
        "the completed hibernate full sweep must reach this VM's GC aggregate"
    );
    #[cfg(feature = "test-observability")]
    assert_eq!(
        sched.running_process_gc_root_observation(),
        Default::default(),
        "hibernate collection must not be labeled as running-process collection"
    );

    // Send a message and wake the parked process. A real in-VM `send` BIF both
    // delivers to the mailbox AND registers the wakeup; the direct table `send`
    // here only delivers, so `wake_for_signal` supplies the wakeup half (the
    // scheduler is the sole authority on the Waiting -> Runnable transition).
    let msg = Term::atom(erly_symbols::Atom::from_utf8(b"ping").unwrap());
    assert!(
        sched.test_with_resident_ops(|residents| residents.send(&pid, msg)),
        "send to the parked hibernated process must succeed"
    );
    sched.wake_for_signal(pid.clone());

    let result =
        drive_until_exit(&mut sched, &pid, 20).expect("hibernated process must resume + exit");
    assert_eq!(
        result, awake,
        "resume value must be the MFA result (resume:wake/1 returns its arg), \
         proving the process re-entered via the stored MFA -- not at the \
         post-call sentinel and not via undef"
    );
}

/// A non-resolvable `Module:Function/arity` raises `undef`. OTP defers this to
/// the post-wake `apply/3`; DREAM resolves eagerly at park time and raises the
/// same reason rather than parking into a context that can only crash later.
#[test]
fn hibernate3_unresolvable_mfa_raises_undef() {
    let atoms = AtomTable::default();
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());

    // No resume module registered: `ghost:wake/1` cannot resolve.
    let (hib_mod, start) = hibernator_module(&atoms, "ghost", "wake", vec![TestLiteral::Small(7)]);
    let hib_mod = sched
        .activate_portable_module(Arc::new(hib_mod))
        .expect("unresolvable hibernator fixture activates");
    let pid = sched.spawn_activated_module(
        hib_mod,
        EntryPoint {
            function: start,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let rendered = drive_until_exception(&mut sched, &pid, 10);
    assert!(
        rendered.contains("undef"),
        "unresolvable hibernate MFA must raise `undef`, got {rendered}"
    );
}

/// A non-atom Module raises `badarg` (OTP `hibernate_3` `is_not_atom` check),
/// and the process does NOT park.
#[test]
fn hibernate3_non_atom_module_raises_badarg() {
    let atoms = AtomTable::default();
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());

    // Hand-build a hibernator whose X0 (Module) is an integer, not an atom.
    let module_atom: Atom = "badhib".parse().unwrap();
    let start_atom: Atom = "start".parse().unwrap();
    let wake_atom: Atom = "wake".parse().unwrap();
    let erlang_atom: Atom = "erlang".parse().unwrap();
    let hibernate_atom: Atom = "hibernate".parse().unwrap();
    let atom_image = PortableModuleAtomImage::deduplicated([
        module_atom.clone(),
        start_atom.clone(),
        wake_atom.clone(),
        erlang_atom.clone(),
        hibernate_atom.clone(),
    ])
    .unwrap();
    let name_idx = atom_image.locus_of(&module_atom).unwrap();
    let start_locus = atom_image.locus_of(&start_atom).unwrap();
    let wake_locus = atom_image.locus_of(&wake_atom).unwrap();
    let erlang = atom_image.locus_of(&erlang_atom).unwrap();
    let hibernate = atom_image.locus_of(&hibernate_atom).unwrap();
    let start_idx = atoms.intern("start").unwrap();
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Move {
            src: literal(ModuleValue::Small(42)), // Module is NOT an atom
            dst: Register::X(0),
        },
        Instruction::Move {
            src: literal(ModuleValue::Atom(wake_locus)),
            dst: Register::X(1),
        },
        Instruction::Move {
            src: literal(ModuleValue::Nil),
            dst: Register::X(2),
        },
        Instruction::CallExt {
            arity: 3,
            dest: ExtFunc {
                module: erlang,
                function: hibernate,
                arity: 3,
                bif_slot: None,
            },
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let hib_mod = DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: start_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let hib_mod = sched
        .activate_portable_module(Arc::new(hib_mod))
        .expect("badarg hibernator fixture activates");
    let pid = sched.spawn_activated_module(
        hib_mod,
        EntryPoint {
            function: start_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let rendered = drive_until_exception(&mut sched, &pid, 10);
    assert!(
        rendered.contains("badarg"),
        "a non-atom Module must raise `badarg`, got {rendered}"
    );
}

/// `erlang:hibernate/0` (OTP 28 semantics): the process parks awaiting a
/// message and -- crucially -- the instruction AFTER the call is NOT required to
/// be a `receive`. DREAM resumes the caller normally (the documented OTP-28
/// "control resumes normally to the caller" contract) with `X[0] = ok`, so a
/// non-receive follow-on instruction executes with defined behaviour rather than
/// silently corrupting. This is the "non-receive-follows" case the task flags:
/// here the call is followed by a plain `Return`, and the process resumes and
/// returns `ok` -- never a stale register or wrong instruction stream.
#[test]
fn hibernate0_resumes_caller_with_ok_when_no_receive_follows() {
    let atoms = AtomTable::default();
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());

    // `h0:start/0` calls erlang:hibernate/0, then RETURNS (no receive). After a
    // message wakes it, it must resume right after the call and return `ok`.
    let module_atom: Atom = "h0".parse().unwrap();
    let start_atom: Atom = "start".parse().unwrap();
    let erlang_atom: Atom = "erlang".parse().unwrap();
    let hibernate_atom: Atom = "hibernate".parse().unwrap();
    let atom_image = PortableModuleAtomImage::deduplicated([
        module_atom.clone(),
        start_atom.clone(),
        erlang_atom.clone(),
        hibernate_atom.clone(),
    ])
    .unwrap();
    let name_idx = atom_image.locus_of(&module_atom).unwrap();
    let start_locus = atom_image.locus_of(&start_atom).unwrap();
    let erlang = atom_image.locus_of(&erlang_atom).unwrap();
    let hibernate = atom_image.locus_of(&hibernate_atom).unwrap();
    let start_idx = atoms.intern("start").unwrap();
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc {
                module: erlang,
                function: hibernate,
                arity: 0,
                bif_slot: None,
            },
        },
        // A non-receive follow-on: just return whatever hibernate/0 left in X0.
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let h0_mod = DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: start_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let h0_mod = sched
        .activate_portable_module(Arc::new(h0_mod))
        .expect("hibernate/0 fixture activates");
    let pid = sched.spawn_activated_module(
        h0_mod,
        EntryPoint {
            function: start_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Drive to the park: the process must be Waiting (not exited).
    for _ in 0..10 {
        match sched.run_one() {
            RunResult::Exited(p, _, val) if p == pid => {
                panic!("hibernate/0 process exited instead of parking: {val:?}")
            }
            RunResult::Waiting(p) if p == pid => break,
            RunResult::Drained => break,
            _ => {}
        }
    }
    assert_eq!(
        sched.test_with_resident(&pid, |p| p.status.clone()),
        Some(ProcessStatus::Waiting),
        "hibernate/0 must park the process awaiting a message"
    );

    // Wake it: it resumes after the call and returns `ok` -- the OTP-28 return
    // value -- proving the non-receive follow-on path is defined, not corrupt.
    let msg = Term::atom(erly_symbols::Atom::from_utf8(b"ping").unwrap());
    assert!(sched.test_with_resident_ops(|residents| residents.send(&pid, msg)));
    sched.wake_for_signal(pid.clone());

    let result =
        drive_until_exit(&mut sched, &pid, 20).expect("hibernate/0 process must resume + exit");
    assert!(
        matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "hibernate/0 resumes the caller with `ok` (OTP 28), got {result:?}"
    );
}
