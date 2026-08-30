//! Delivery behavior at permanent scheduler-residency boundaries.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::{DistSpawnReplyState, RoutedPidSignal, SpawnOpts};
use dreamvm_resources::DistEvent;
use dreamvm_sched::{CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, Term};
use erly_symbols::Pid as ErlPid;

fn off(term: Term) -> OffHeapTerm {
    OffHeapTerm::detach(&term)
}

fn fixed_schedulers(home: usize) -> Vec<Scheduler> {
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    SchedulerSet::build_with_home_of(primary, 2, Arc::new(move |_| home)).into_schedulers()
}

fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom: erly_symbols::Atom = format!("pinned_recv_{suffix}")
        .parse()
        .expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image =
        dreamvm_ir::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let module = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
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
    let mut labels = LabelOffsets::new();
    for (index, instruction) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instruction {
            labels.insert(Label(*n), index);
        }
    }
    (
        DreamModule::with_defaults(
            atom_image,
            module,
            vec![FunctionIr {
                name: function_locus,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            labels,
        ),
        atoms.intern("loop").expect("entry atom"),
    )
}

fn spawn_parked_receiver(scheduler: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, function) = recv_loop_module(scheduler.atom_table(), suffix);
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate parked receiver module");
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }
    pid
}

#[test]
fn send_to_dead_pid_at_its_fixed_home_is_a_no_op() {
    const HOME: usize = 1;
    let mut schedulers = fixed_schedulers(HOME);
    let ghost = schedulers[HOME]
        .vm_identity_domain()
        .mint_pid(4_242, 0)
        .expect("scheduler-owned test pid");
    assert!(schedulers[HOME].migration_override().get(&ghost).is_none());

    schedulers[HOME]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Send {
            target: ghost.clone(),
            msg: off(Term::from(99i64)),
            token: dreamvm_sched::StagedToken::Preserve,
            priority: false,
        });
    let _ = schedulers[HOME].run_one();
    assert!(!schedulers[HOME].test_contains_resident(&ghost));
}

#[test]
fn distributed_spawn_reply_cannot_add_unrequested_relationships() {
    const HOME: usize = 0;
    let mut schedulers = fixed_schedulers(HOME);
    let requester = spawn_parked_receiver(&mut schedulers[HOME], "dist_spawn_flags");
    let request_ref = schedulers[HOME]
        .vm_identity_domain()
        .mint_ref([804, 0, 0])
        .expect("valid spawn request ref");
    let reply_tag = Term::atom_indexed(
        schedulers[HOME]
            .atom_table()
            .intern("spawn_reply")
            .expect("intern spawn_reply"),
    );
    schedulers[HOME].test_with_resident_ops(|residents| {
        residents.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                reply_tag: off(reply_tag),
                no_smsg: false,
                no_emsg: false,
                link: false,
                monitor: false,
                monitor_tag: None,
            },
        );
    });

    let child = DreamPid::external(ErlPid::new(
        "peer@host".parse().expect("valid peer node"),
        44,
        0,
        0,
    ));
    schedulers[HOME]
        .dist_inbox_sender()
        .push(DistEvent::SpawnReply {
            to: requester.clone(),
            request_id: request_ref.clone(),
            ok: true,
            pid: child.clone(),
            error_reason: String::new(),
            link: true,
            monitor: true,
        });
    let _ = schedulers[HOME].run_one();

    let (message_len, has_link, has_monitor) = schedulers[HOME]
        .test_with_resident(&requester, |process| {
            (
                process.inbox.message_len(),
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&child)),
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_out.contains_key(&request_ref)),
            )
        })
        .expect("requester remains resident");
    assert_eq!(message_len, 1);
    assert!(!has_link);
    assert!(!has_monitor);
    assert!(schedulers[HOME].dist_outbox().take_spawn_links().is_empty());
}

#[test]
fn exact_wake_for_closed_generation_terminalizes_without_action() {
    const HOME: usize = 0;
    let mut schedulers = fixed_schedulers(HOME);
    let pid = spawn_parked_receiver(&mut schedulers[HOME], "closed_exact_wake");
    let stale_route = schedulers[HOME]
        .test_resolve_resident_route(&pid)
        .expect("the live receiver has an exact route");

    schedulers[HOME].terminate_process(&pid, dreamvm_process::ExitReason::Kill);
    schedulers[HOME].routed_pid_inbox_sender().send(
        RoutedPidSignal::new(
            stale_route,
            CrossSchedSignal::Wake {
                target: pid.clone(),
            },
        )
        .expect("wake target matches the closed route observation"),
    );
    let _ = schedulers[HOME].run_one();
    assert!(!schedulers[HOME].test_contains_resident(&pid));

    #[cfg(feature = "test-observability")]
    {
        let terminal = schedulers[HOME].scheduler_authority_observation();
        assert_eq!(terminal.routed_wake_observations(), 1);
        assert_eq!(terminal.routed_wake_not_live(), 1);
        assert_eq!(terminal.routed_wake_applied(), 0);
        assert_eq!(terminal.routed_wake_reposts(), 0);
        assert_eq!(terminal.routed_wake_classifications_conserve(), Some(true));
        assert_eq!(terminal.routed_wake_actions_conserve(), Some(true));
    }
}
