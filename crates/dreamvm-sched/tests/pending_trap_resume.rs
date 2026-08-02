//! Chunk 3 bridge test: `NativeOutcome::Trap(future)` routes through
//! `InterpError::Trapped { future: Some(...) }` → `Process.pending_trap` → resume.
//!
//! Constructs a synthetic BIF that returns `NativeOutcome::Trap` directly (an
//! immediately-ready async block), feeds it through the real interpreter +
//! scheduler, and asserts:
//!
//! 1. The process parks in `TrapWaiting`.
//! 2. `Process.pending_trap` is `Some` (the future was installed).
//! 3. After `resume_completed_traps` runs (via the drive loop), the process
//!    resumes with `X[0] = Term::int(42)`.
//!
//! This test covers the NEW path added in chunk 3 of the
//! `trap-state-on-process` refactor; the OLD `async_bif::arm()` path is
//! covered by `async_bif_trap.rs`.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid, Term};

/// Synthetic trapping BIF: returns `NativeOutcome::Trap(future)` where the future
/// resolves immediately to `Ok(Term::int(42))`. No captures; fits `fn(&[Term])`.
fn trapping_bif(_args: &[Term]) -> NativeOutcome {
    let future = Box::pin(async { Ok(Term::from(42i64)) });
    NativeOutcome::Trap(future)
}

#[cfg(all(feature = "test-observability", feature = "unsafe-arena"))]
fn generic_compound_trapping_bif(_args: &[Term]) -> NativeOutcome {
    NativeOutcome::Trap(Box::pin(async {
        Ok([1_i64, 2, 3]
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, value| {
                Term::cons(Term::int(value), tail)
            }))
    }))
}

#[cfg(feature = "test-observability")]
fn process_local_trapping_bif(_args: &[Term]) -> NativeOutcome {
    fn dead() -> Result<Term, dreamvm_error::Exception> {
        Ok(Term::nil())
    }

    dreamvm_resources::native_trap::trap_future_with_process_local_build(
        async { [1_i64, 2, 3] },
        |values| {
            Ok(values.into_iter().rev().fold(Term::nil(), |tail, value| {
                Term::cons(Term::int(value), tail)
            }))
        },
        dead,
    )
    .expect("test runs inside an entered Tokio runtime")
}

#[cfg(all(feature = "test-observability", feature = "unsafe-arena"))]
fn large_process_local_trapping_bif(_args: &[Term]) -> NativeOutcome {
    fn dead() -> Result<Term, dreamvm_error::Exception> {
        Ok(Term::nil())
    }

    dreamvm_resources::native_trap::trap_future_with_process_local_build(
        async { (0_i64..512).collect::<Vec<_>>() },
        |values| {
            Ok(values.into_iter().rev().fold(Term::nil(), |tail, value| {
                Term::cons(Term::int(value), tail)
            }))
        },
        dead,
    )
    .expect("test runs inside an entered Tokio runtime")
}

/// Build a module whose single function calls `test:trap_bif/0` via `CallExt`.
///
/// IR shape:
///   label 1: CallExt(test, trap_bif, 0); Return
///
/// The `Return` is unreachable if the BIF traps successfully (the scheduler
/// resumes at IP = the Return instruction, which then exits cleanly).
fn trap_bif_module(atoms: &AtomTable) -> (DreamModule, AtomIndex) {
    let mod_idx = atoms.intern("trap_test").unwrap();
    let fun_idx = atoms.intern("run").unwrap();
    let test_mod = atoms.intern("test").unwrap();
    let trap_fun = atoms.intern("trap_bif").unwrap();

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc {
                module: test_mod,
                function: trap_fun,
                arity: 0,
                bif_slot: None,
            },
        },
        // Resume point: after trap completes, execution continues here.
        // X[0] already holds the future result (42); Return exits cleanly.
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);

    let module = DreamModule::with_defaults(
        mod_idx,
        vec![FunctionIr {
            name: fun_idx.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, fun_idx)
}

/// Drive `run_one` up to `max_slots` times; return the process exit value
/// if it exits within budget, else panic.
fn drive_to_exit(sched: &mut Scheduler, pid: &Pid, max_slots: usize) -> Term {
    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(p, _, val) if p == *pid => return val,
            _ => {}
        }
    }
    panic!("process did not exit within {max_slots} slots");
}

#[cfg(feature = "test-observability")]
fn scheduler_with_trap_bif(trap_bif: BifFn) -> (Scheduler, Pid) {
    let atoms = AtomTable::default();
    let mut bif_table = BifTable::new();
    bif_table.extend_entries(std::iter::once(dreamvm_error::BifRegistration::manual(
        "test",
        "trap_bif",
        0u32,
        0u32,
        trap_bif,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )));
    let mut scheduler = Scheduler::new(AtomTable::default(), bif_table);
    let (module, entry_fun) = trap_bif_module(&atoms);
    let pid = scheduler.spawn(
        module,
        EntryPoint {
            function: entry_fun,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    (scheduler, pid)
}

/// Verify that a BIF returning `NativeOutcome::Trap(future)` parks the process in
/// `TrapWaiting` with `pending_trap = Some(...)`, and that the scheduler's
/// `resume_completed_traps` (called inside `run_one`) correctly resumes it
/// with the future's result in `X[0]`.
#[test]
fn bif_return_trap_parks_and_resumes_with_future_result() {
    // Use two separate default AtomTable instances: `atoms` for building the
    // module (establishes AtomIndex values), `sched` for runtime dispatch.
    // Both start from the same default set and intern the same names in the
    // same order, so the indices match (see `hibernate.rs` for the pattern).
    let atoms = AtomTable::default();

    // Register the synthetic trapping BIF under `test:trap_bif/0`.
    let mut bif_table = BifTable::new();
    bif_table.extend_entries(std::iter::once(dreamvm_error::BifRegistration::manual(
        "test",
        "trap_bif",
        0u32,
        0u32,
        trapping_bif as BifFn,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )));

    let mut sched = Scheduler::new(AtomTable::default(), bif_table);

    let (module, entry_fun) = trap_bif_module(&atoms);
    let pid = sched.spawn(
        module,
        EntryPoint {
            function: entry_fun,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Slot 1: the process runs CallExt → trapping_bif → NativeOutcome::Trap.
    // The interpreter raises InterpError::Trapped { future: Some(...) }.
    // The scheduler installs the future on proc.pending_trap and parks.
    let r1 = sched.run_one();
    assert!(
        matches!(r1, RunResult::Waiting(_)),
        "expected Waiting after NativeOutcome::Trap; got {r1:?}"
    );

    // Verify TrapWaiting status and pending_trap presence via process_table.
    {
        let table = sched.process_table();
        let proc = table.get(&pid).expect("process must be alive after trap");
        assert_eq!(
            proc.status,
            ProcessStatus::TrapWaiting,
            "process must be TrapWaiting after installing a pending_trap future"
        );
        assert!(
            proc.pending_trap.is_some(),
            "pending_trap must be Some after NativeOutcome::Trap installation"
        );
    }

    // Slot 2+: `run_one` calls `resume_completed_traps` which polls the future.
    // The future (`async { Ok(Term::from(42i64)) }`) is immediately ready, so
    // the process transitions Runnable and on the next run exits with X[0] = 42.
    let exit_val = drive_to_exit(&mut sched, &pid, 5);

    // The process resumed at the Return instruction and exited with X[0].
    // X[0] was written by `resume_completed_traps` from the future result.
    assert_eq!(
        exit_val,
        Term::from(42i64),
        "process should exit with the future result (42) in X[0]"
    );

    #[cfg(feature = "test-observability")]
    {
        let ownership = sched.trap_result_ownership_observation();
        assert_eq!(ownership.certified_local_adoptions(), 0);
        assert_eq!(ownership.home_copy_operations(), 1);
    }

    // Verify pending_trap is cleared after resume.
    {
        let table = sched.process_table();
        assert!(
            table.get(&pid).is_none(),
            "process must not be in table after clean exit"
        );
    }
}

/// A compound result built by the process-local trap constructor is already in
/// the resuming process's young arena. The scheduler adopts it into X0 without
/// running the generic deep-copy ownership boundary a second time.
#[cfg(feature = "test-observability")]
#[test]
fn process_local_compound_trap_result_is_adopted_once() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _entered = runtime.enter();
    let (mut sched, pid) = scheduler_with_trap_bif(process_local_trapping_bif as BifFn);

    assert!(matches!(sched.run_one(), RunResult::Waiting(_)));
    let exit_val = drive_to_exit(&mut sched, &pid, 10);
    let (_, tail) = exit_val.as_cons().expect("first list cell");
    let (_, tail) = tail.as_cons().expect("second list cell");
    let (_, tail) = tail.as_cons().expect("third list cell");
    assert!(tail.is_nil(), "compound result remains a proper list");

    let ownership = sched.trap_result_ownership_observation();
    assert_eq!(ownership.certified_local_adoptions(), 1);
    assert_eq!(ownership.home_copy_operations(), 0);
    assert_eq!(ownership.home_copy_words(), 0);
}

/// A generic compound trap remains copy-by-default even when its future happens
/// to build while the process arena is installed. Only the explicit
/// process-local constructor may certify direct adoption.
#[cfg(all(feature = "test-observability", feature = "unsafe-arena"))]
#[test]
fn generic_compound_trap_result_keeps_home_copy_boundary() {
    let (mut sched, pid) = scheduler_with_trap_bif(generic_compound_trapping_bif as BifFn);
    assert!(matches!(sched.run_one(), RunResult::Waiting(_)));
    let exit_val = drive_to_exit(&mut sched, &pid, 10);
    assert!(
        exit_val.as_cons().is_some(),
        "generic compound result survives"
    );

    let ownership = sched.trap_result_ownership_observation();
    assert_eq!(ownership.certified_local_adoptions(), 0);
    assert_eq!(ownership.home_copy_operations(), 1);
    assert!(
        ownership.home_copy_words() >= 6,
        "three generic cons cells must allocate at least six home-copy words"
    );
}

/// Adopting a process-local result removes only the redundant ownership copy.
/// Its physical young-region words remain visible to the ordinary GC peak and
/// `max_heap_size` enforcement.
#[cfg(all(feature = "test-observability", feature = "unsafe-arena"))]
#[test]
fn process_local_adoption_still_enforces_max_heap_size() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _entered = runtime.enter();
    let (mut sched, pid) = scheduler_with_trap_bif(large_process_local_trapping_bif as BifFn);
    {
        let process = sched
            .process_table_mut()
            .get_mut(&pid)
            .expect("spawned process");
        process.flags.max_heap_size = Some(128);
        process.flags.max_heap_size_kill = true;
        process.flags.max_heap_size_error_logger = false;
    }

    assert!(matches!(sched.run_one(), RunResult::Waiting(_)));
    let mut killed = false;
    for _ in 0..20 {
        match sched.run_one() {
            RunResult::Exited(exited, dreamvm_process::ExitReason::Abnormal(reason), _)
                if exited == pid
                    && matches!(reason.view(), dreamvm_term::ReprView::Atom(atom)
                    if atom.atom().as_str() == "killed") =>
            {
                killed = true;
                break;
            }
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    assert!(
        killed,
        "the adopted 1,024-word list must exceed max_heap_size=128"
    );
    let ownership = sched.trap_result_ownership_observation();
    assert_eq!(ownership.certified_local_adoptions(), 1);
    assert_eq!(ownership.home_copy_operations(), 0);
}
