//! Cross-scheduler `erlang:trace/3` on a concrete pid.
//!
//! # The bug this guards
//!
//! `erlang:trace(Pid, true, Flags)` returns the number of processes it matched
//! -- 1 for a live pid. `apply_trace_spec` resolved the target with
//! `ProcessTable::get_mut`, which reads ONLY the calling scheduler's
//! `processes` map. At N=1 there is one table, so every live pid is present. At
//! N>1 each scheduler owns a distinct table, so a process homed on (or stolen
//! onto) a sibling is absent from the caller's map, the write found nothing,
//! and the BIF answered `0` -- "no process matched" -- for a process that
//! plainly exists. No flags were applied either, so the caller saw neither a
//! count nor any trace events.
//!
//! This is the same per-scheduler-table split that
//! `cross_sched_is_process_alive.rs` documents for `is_process_alive/1`, and
//! the two BIFs disagreed about the same pid: `is_alive_observed` consults the
//! node-global live set on a local miss, while the tracer gave up.
//!
//! Concrete victim: `PortedNif.rustler_logger_dependency_probe/0` asserts
//! `1 = :erlang.trace(logger_proxy, true, [:receive, ...])`. Once a
//! `code:purge/1` sweep had moved `logger_proxy` onto a sibling, the assert
//! died with `{badmatch,0}` and flaked the `ported NIF differential` preflight
//! stage about half of all boots.
//!
//! # The fix these tests pin
//!
//! Trace flags live on the target's PCB, which only its owner may write, so the
//! caller cannot apply them itself the way the liveness fix could just read a
//! shared set. On a local miss for a process that is alive elsewhere, the BIF
//! now routes `CrossSchedSignal::SetTraceFlags` to the owner and counts the
//! match. The count stays synchronous while the write lands on the owner, which
//! is what OTP does: a trace change aimed at another process is delivered as a
//! signal and the matched count returns without waiting for it.
//!
//! # Why these tests are deterministic
//!
//! `n_scheds` builds real `Scheduler`s over an explicit per-pid home placement
//! via `SchedulerSet::build_with_home_of_no_steal`, so "P is owned by scheduler
//! 1" is a fact of the fixture rather than a race. The N=1 case is covered too:
//! there the resident write already succeeds and no signal is ever enqueued.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, VmIdentityDomain};

const SCHED_0: usize = 0;
const SCHED_1: usize = 1;

type Placement = Arc<Mutex<HashMap<(u32, u32), usize>>>;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

/// A module whose single 0-arity function parks forever in `receive`, giving a
/// live table entry to trace without it running to completion.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let mod_name = atoms
        .intern(&format!("trace_recv_{suffix}"))
        .expect("intern module name");
    let func_name = atoms.intern("loop").expect("intern function name");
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
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_loop_module(sched.atom_table(), suffix);
    let pid = sched.spawn(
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

fn n_scheds(n: usize) -> (Vec<Scheduler>, Placement) {
    let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        n,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    (set.into_schedulers(), placement)
}

/// The core repro: tracing a process homed on a sibling must report one match.
///
/// Pre-fix the caller's `get_mut` missed and the BIF returned 0 for the live P.
#[test]
fn tracing_a_sibling_owned_process_reports_one_match() {
    let (mut scheds, placement) = n_scheds(2);

    let p = spawn_parked_receiver(&mut scheds[SCHED_1], "match");
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_1].vm_identity_domain()),
        SCHED_1,
    );

    // The premise of the test: P is live but absent from scheduler 0's table.
    assert!(
        scheds[SCHED_0].process_table().get(&p).is_none(),
        "the fixture must home P away from the scheduler issuing the trace, \
         otherwise the resident path is what gets exercised"
    );
    assert!(
        scheds[SCHED_0].process_table().is_alive_observed(&p),
        "P must read alive from scheduler 0 -- that is what makes answering 0 \
         from the tracer a contradiction rather than a legitimate miss"
    );

    let caller = spawn_parked_receiver(&mut scheds[SCHED_0], "caller");
    let matched = {
        let mut resident_ops =
            dreamvm_process::ResidentOps::bind(scheds[SCHED_0].process_table_mut(), None);
        dreamvm_bif_erlang::trace::bif_erlang_trace_3_inner(
            &caller,
            dreamvm_term::Term::pid(p.clone()),
            dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"true").expect("atom")),
            dreamvm_term::Term::cons(
                dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"receive").expect("atom")),
                dreamvm_term::Term::nil(),
            ),
            &mut resident_ops,
        )
        .expect("trace/3 must not raise for a live local pid")
    };

    assert_eq!(
        matched,
        dreamvm_term::Term::int(1),
        "erlang:trace/3 must count a live sibling-owned process as one match, \
         the way OTP does; returning 0 claims the process does not exist"
    );
}

/// The same call at N=1 keeps taking the resident path and still reports one
/// match, so the fix cannot regress the single-scheduler answer.
#[test]
fn tracing_a_self_owned_process_still_reports_one_match() {
    let (mut scheds, _placement) = n_scheds(1);

    let p = spawn_parked_receiver(&mut scheds[SCHED_0], "self");
    assert!(
        scheds[SCHED_0].process_table().get(&p).is_some(),
        "at N=1 every pid is self-owned and resident"
    );

    let caller = spawn_parked_receiver(&mut scheds[SCHED_0], "self_caller");
    let matched = {
        let mut resident_ops =
            dreamvm_process::ResidentOps::bind(scheds[SCHED_0].process_table_mut(), None);
        dreamvm_bif_erlang::trace::bif_erlang_trace_3_inner(
            &caller,
            dreamvm_term::Term::pid(p.clone()),
            dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"true").expect("atom")),
            dreamvm_term::Term::cons(
                dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"receive").expect("atom")),
                dreamvm_term::Term::nil(),
            ),
            &mut resident_ops,
        )
        .expect("trace/3 must not raise for a live local pid")
    };

    assert_eq!(
        matched,
        dreamvm_term::Term::int(1),
        "the resident path must keep answering 1 at N=1"
    );

    // The resident path applies the flags in-hand rather than routing them.
    let flags = scheds[SCHED_0]
        .process_table()
        .get(&p)
        .expect("P is resident")
        .flags
        .trace_flags;
    assert_ne!(
        flags, 0,
        "the resident write must set the target's PCB trace flags immediately"
    );
}
