#![cfg(feature = "beam")]

//! Cross-scheduler `erlang:trace/3` on a concrete pid.
//!
//! # The bug this guards
//!
//! `erlang:trace(Pid, true, Flags)` returns the number of processes it matched
//! as 1 for a live pid. `apply_trace_spec` once resolved the target with a bare
//! lookup in the calling scheduler's Store. At N=1 every live pid is present.
//! At N>1 each scheduler owns a distinct Store, so a process homed on a sibling
//! is absent from the caller's arena, the write found nothing, and the BIF
//! answered `0`, meaning "no process matched", for a process that
//! plainly exists. No flags were applied either, so the caller saw neither a
//! count nor any trace events.
//!
//! This is the same per-scheduler Store split that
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
//! caller routes a typed selected trace-change request to the target owner.
//! The owner publishes the session association and aggregate PCB flags under
//! the same registry transaction, then acknowledges after retiring its lease
//! and guards. The retained caller returns the matched count from that
//! acknowledgement without replaying publication.
//!
//! # Why these tests are deterministic
//!
//! `n_scheds` builds real `Scheduler`s over an explicit per-pid home placement
//! via `SchedulerSet::build_with_home_of`, so "P is owned by scheduler
//! 1" is a fact of the fixture rather than a race. The N=1 case is covered too:
//! it uses the same target-owner request and acknowledgement protocol.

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
/// live resident to trace without it running to completion.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom =
        format!("trace_recv_{suffix}").parse().expect("module atom");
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

fn n_scheds(n: usize) -> (Vec<Scheduler>, Placement) {
    let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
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

fn enable_receive_trace(
    scheds: &mut [Scheduler],
    placement: &Placement,
    target: &DreamPid,
    tracer: &DreamPid,
) -> erly_etf::Term {
    run_trace_fixture(scheds, placement, target, tracer, "enable_receive_trace")
}

fn run_trace_fixture(
    scheds: &mut [Scheduler],
    placement: &Placement,
    target: &DreamPid,
    tracer: &DreamPid,
    function_name: &str,
) -> erly_etf::Term {
    let scheduler = &mut scheds[SCHED_0];
    for name in ["otp/erlang", "otp/lists", "otp/erl_tracer"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse trace fixture");
        let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower trace fixture");
        scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate trace fixture");
    }
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("trace_events"))
        .expect("parse trace caller");
    let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower trace caller");
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate trace caller");
    let function = scheduler
        .atom_table()
        .intern(function_name)
        .expect("entry atom");
    let entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[
                erly_etf::Term::Pid(target.to_erly()),
                erly_etf::Term::Pid(tracer.to_erly()),
            ],
        )
        .expect("qualify trace arguments");
    let caller = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    placement.lock().unwrap().insert(
        local_pid_key(&caller, scheduler.vm_identity_domain()),
        SCHED_0,
    );
    for _ in 0..400 {
        for scheduler in scheds.iter_mut() {
            match scheduler.run_one() {
                RunResult::Exited(pid, _, value) if pid == caller => {
                    return dreamvm_etf::owned_to_etf(value).expect("project trace count");
                }
                RunResult::Exception(pid, error) => {
                    if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) =
                        &error
                    {
                        panic!(
                            "trace caller or peer {pid:?} raised {:?}, reason {:?}, stack {:?}",
                            exception.class(),
                            dreamvm_etf::owned_to_etf(exception.reason().clone()),
                            dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                        );
                    }
                    panic!("trace caller or peer {pid:?} raised {error:?}")
                }
                RunResult::TraceLifecycleWait => scheduler.park_for_io_public(1),
                RunResult::Drained => {
                    // A drained lane can still have an offloaded trap in flight.
                    let _ = scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
        }
    }
    let snapshots = scheds
        .iter_mut()
        .enumerate()
        .map(|(index, scheduler)| {
            format!(
                "scheduler {index}:\n{}",
                scheduler.render_process_snapshot()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    panic!("trace caller did not return within 400 slots\n{snapshots}");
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

    // The premise of the test: P is live but absent from scheduler 0's Store.
    assert!(
        !scheds[SCHED_0].test_contains_resident(&p),
        "the fixture must home P away from the scheduler issuing the trace, \
         otherwise the resident path is what gets exercised"
    );
    assert!(
        scheds[SCHED_0].test_with_resident_ops(|residents| residents.is_alive_observed(&p)),
        "P must read alive from scheduler 0 -- that is what makes answering 0 \
         from the tracer a contradiction rather than a legitimate miss"
    );

    let caller = spawn_parked_receiver(&mut scheds[SCHED_0], "caller");
    let matched = enable_receive_trace(&mut scheds, &placement, &p, &caller);

    assert_eq!(
        matched,
        erly_etf::Term::SmallInteger(1),
        "erlang:trace/3 must count a live sibling-owned process as one match, \
         the way OTP does; returning 0 claims the process does not exist"
    );
}

/// The same call at N=1 keeps taking the resident path and still reports one
/// match, so the fix cannot regress the single-scheduler answer.
#[test]
fn tracing_a_self_owned_process_still_reports_one_match() {
    let (mut scheds, placement) = n_scheds(1);

    let p = spawn_parked_receiver(&mut scheds[SCHED_0], "self");
    assert!(
        scheds[SCHED_0].test_contains_resident(&p),
        "at N=1 every pid is self-owned and resident"
    );

    let caller = spawn_parked_receiver(&mut scheds[SCHED_0], "self_caller");
    let matched = enable_receive_trace(&mut scheds, &placement, &p, &caller);

    assert_eq!(
        matched,
        erly_etf::Term::SmallInteger(1),
        "the resident path must keep answering 1 at N=1"
    );

    // The resident path applies the flags in-hand rather than routing them.
    let flags = scheds[SCHED_0]
        .test_with_resident(&p, |process| process.flags.trace_flags)
        .expect("P is resident");
    assert_ne!(
        flags, 0,
        "the completed trace call must set the target's PCB trace flags"
    );
}

#[test]
fn builtin_module_tracer_preserves_public_wrapper_and_readback() {
    // Run real wrapper execution on the scheduler runtime's production stack.
    std::thread::Builder::new()
        .name("builtin-module-tracer".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let (mut scheds, placement) = n_scheds(2);
            let target = spawn_parked_receiver(&mut scheds[SCHED_1], "builtin_target");
            placement.lock().unwrap().insert(
                local_pid_key(&target, scheds[SCHED_1].vm_identity_domain()),
                SCHED_1,
            );
            let tracer = spawn_parked_receiver(&mut scheds[SCHED_0], "builtin_tracer");
            let result = run_trace_fixture(
                &mut scheds,
                &placement,
                &target,
                &tracer,
                "builtin_module_trace",
            );
            assert_eq!(
                result,
                erly_etf::Term::Atom(erly_symbols::Atom::known("builtin_module_ok"))
            );
        })
        .expect("start the production-stack trace fixture")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}
