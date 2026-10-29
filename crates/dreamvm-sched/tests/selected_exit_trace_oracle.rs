#![cfg(feature = "beam")]

//! Real-BEAM evidence for the selected process-exit trace route.
//!
//! Both tracees execute committed fixtures compiled by the pinned OTP. The
//! tracer is a real parked resident, and the assertions inspect the resulting
//! selected mailbox through a scalar-only test observation.

#![cfg(feature = "test-observability")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{
    EntryPoint, RunResult, Scheduler, SchedulerExitReason, SelectedExitTraceObservation,
};
use dreamvm_term::Pid as DreamPid;
use dreamvm_trace::flags as trace_flags;

fn load_fixture(scheduler: &mut Scheduler, name: &str) -> Arc<ActivatedExecutionModule> {
    let bytes = dreamvm_test_fixtures::fixture_bytes(name);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse BEAM fixture");
    let module = lower(&repr, &BifTable::new()).expect("lower BEAM fixture");
    scheduler
        .activate_portable_module(Arc::new(module))
        .expect("publish the fixture through joined activation")
}

fn spawn_parked(scheduler: &mut Scheduler) -> DreamPid {
    use dreamvm_ir::{FunctionIr, Instruction, Label, LabelOffsets, Register};

    let module_atom = erly_symbols::Atom::known("selected_exit_trace_observer");
    let function_atom = erly_symbols::Atom::known("run");
    let atom_image =
        dreamvm_ir::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
            .expect("portable tracer atoms");
    let module_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let function_name = scheduler.atom_table().intern("run").expect("entry atom");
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
    for (index, instruction) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instruction {
            label_offsets.insert(Label(*n), index);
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
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("publish the parked tracer through joined activation");
    scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function: function_name,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

fn run_fixture_exit(
    fixture: &str,
    function: &str,
    extra_flags: u32,
) -> (
    DreamPid,
    SchedulerExitReason,
    Vec<SelectedExitTraceObservation>,
) {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut scheduler = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let module = load_fixture(&mut scheduler, fixture);
    let tracer = spawn_parked(&mut scheduler);
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern entry function");
    let tracee = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let flags = trace_flags::TRACE_PROCS | extra_flags;
    scheduler
        .test_with_resident_mut_preserving_membership(&tracee, |process| {
            process.flags.trace_flags |= flags;
            process.flags.tracer = Some(tracer.clone());
        })
        .expect("tracee remains resident before its first slot");
    {
        let registries = scheduler.vm_registries();
        let mut trace = registries
            .trace
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reservation = trace
            .reserve_selected_tracee(0, 1)
            .expect("reserve selected tracee");
        drop(
            trace
                .publish_selected_tracee(
                    &reservation,
                    tracee.clone(),
                    dreamvm_trace::registry::SelectedTraceePublication::Set {
                        flags,
                        association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                            dreamvm_trace::registry::SelectedTraceDestination::Process(
                                tracer.clone(),
                            ),
                        ),
                    },
                )
                .expect("publish exact selected tracee"),
        );
    }

    let reason = (0..50_000)
        .find_map(|_| match scheduler.run_one() {
            RunResult::Exited(pid, reason, _) if pid == tracee => Some(reason),
            RunResult::Exception(
                pid,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(error),
            ) if pid == tracee => {
                assert_eq!(error.class(), dreamvm_error::Class::Exit);
                assert!(
                    !scheduler.test_contains_resident(&tracee),
                    "uncaught exit closes its owner"
                );
                Some(SchedulerExitReason::Abnormal(error.reason().clone()))
            }
            RunResult::Exception(pid, error) if pid == tracee => {
                panic!("selected tracee escaped owner-exit closure: {error:?}")
            }
            _ => None,
        })
        .expect("the selected tracee reaches its physical close");
    let observations = scheduler.test_selected_exit_trace_observations(&tracer);
    (tracee, reason, observations)
}

#[test]
fn normal_real_beam_exit_publishes_one_timestamped_trace_tuple() {
    let (tracee, reason, observations) =
        run_fixture_exit("trace_events", "do_nothing_exit", trace_flags::TRACE_TS_NOW);
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert_eq!(
        observations,
        vec![SelectedExitTraceObservation {
            tracee,
            reason_atom: Some("normal".to_owned()),
            timestamp: observations
                .first()
                .and_then(|observation| observation.timestamp),
        }]
    );
    let timestamp = observations[0]
        .timestamp
        .expect("timestamp tracing builds the OTP three-integer tuple");
    assert!(timestamp.into_iter().all(|part| part >= 0));
}

#[test]
fn abnormal_real_beam_exit_publishes_the_exact_reason() {
    let (tracee, reason, observations) =
        run_fixture_exit("cross_module_try_callee", "raise_exit", 0);
    assert!(matches!(reason, SchedulerExitReason::Abnormal(_)));
    assert_eq!(
        observations,
        vec![SelectedExitTraceObservation {
            tracee,
            reason_atom: Some("boom".to_owned()),
            timestamp: None,
        }]
    );
}
