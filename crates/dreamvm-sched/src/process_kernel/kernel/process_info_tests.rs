//! Real BEAM calls and complete resident flights at the probe movement boundary.

use super::*;
use crate::{RunResult, Scheduler, SchedulerExitReason, SchedulerSet};
use dreamvm_process::SpawnOpts;
use dreamvm_term::OwnedTerm;
use erly_etf::Term as Etf;

const STEPS: usize = 4_000;

fn schedulers() -> Vec<Scheduler> {
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut primary = Scheduler::new(AtomTable::default(), bifs).unwrap();
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_info_selected_transport",
    ))
    .unwrap();
    let module =
        dreamvm_ir::lower(&beam, primary.arc_environment().bifs.bif_table.as_ref()).unwrap();
    primary.activate_portable_module(Arc::new(module)).unwrap();
    SchedulerSet::build_with_online(primary, 2, 2).into_schedulers()
}

fn spawn(scheduler: &mut Scheduler, function: &str, arguments: Vec<Etf>) -> DreamPid {
    let module = scheduler
        .atom_table()
        .intern("process_info_selected_transport")
        .unwrap();
    let owner = scheduler.acquire_current_dispatch_module(&module).unwrap();
    let function = scheduler.atom_table().intern(function).unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(function, &arguments)
        .unwrap();
    scheduler.spawn_activated_module(owner, entry, SpawnOpts::default())
}

fn query(scheduler: &mut Scheduler, target: &DreamPid) -> DreamPid {
    spawn(
        scheduler,
        "probe_tail",
        vec![
            Etf::Pid(target.to_erly()),
            Etf::Atom(erly_symbols::Atom::known("reductions")),
        ],
    )
}

fn park_target(scheduler: &mut Scheduler) -> DreamPid {
    let target = spawn(scheduler, "await_one", Vec::new());
    for _ in 0..STEPS {
        if scheduler.test_with_resident(&target, |process| process.status.clone())
            == Some(ProcessStatus::Waiting)
        {
            return target;
        }
        let _ = scheduler.run_one();
    }
    panic!("the real target never reached its receive wait");
}

fn park_query(scheduler: &mut Scheduler, caller: &DreamPid) {
    for _ in 0..STEPS {
        if scheduler.test_at_process_info_owner_query_boundary(caller) {
            return;
        }
        match scheduler.run_one() {
            RunResult::Exited(pid, _, _) | RunResult::Exception(pid, _) if &pid == caller => {
                panic!("the original caller completed before its owner query")
            }
            _ => {}
        }
    }
    panic!("the real caller never retained its private owner query");
}

fn begin_move(scheduler: &mut Scheduler, pid: &DreamPid, destination: usize) {
    // Use the same explicit binding nomination and composite handoff as
    // process_flag(scheduler, N). No Process, Task, heap or route is replaced.
    scheduler
        .kernel
        .with_resident_mut(pid, |process| {
            process.set_scheduler_binding(destination + 1)
        })
        .unwrap();
    let home = scheduler.kernel.migration_home.as_mut().unwrap();
    home.binding_nominations.try_reserve(1).unwrap();
    home.binding_nominations.push_back(pid.clone());
    let environment = scheduler.arc_environment();
    scheduler
        .kernel
        .service_offline_owner_transfers(true, &environment.halt_cell);
    assert!(scheduler.kernel.owner_route_is_moving(pid));
}

fn finish_move(schedulers: &mut [Scheduler], pid: &DreamPid, destination: usize) {
    for _ in 0..STEPS {
        for scheduler in &mut *schedulers {
            let environment = scheduler.arc_environment();
            scheduler
                .kernel
                .service_offline_owner_transfers(false, &environment.halt_cell);
        }
        // Destination publication is not the source acknowledgement. Drain
        // the complete transfer before later assertions or scheduler teardown.
        let acknowledged = schedulers.iter().all(|scheduler| {
            scheduler
                .kernel
                .migration_home
                .as_ref()
                .unwrap()
                .source
                .is_none()
        });
        if acknowledged
            && !schedulers[destination].kernel.owner_route_is_moving(pid)
            && schedulers[destination]
                .kernel
                .with_beam_task(pid, |_| ())
                .is_some()
        {
            assert!(
                schedulers[1 - destination]
                    .kernel
                    .with_beam_task(pid, |_| ())
                    .is_none()
            );
            return;
        }
    }
    panic!("the complete original body never settled at its destination");
}

fn answer_queued_probe(scheduler: &mut Scheduler) {
    // Select the actual query before allowing this home's movement lane to
    // seat another resident. The production owner read performs all checks.
    let environment = scheduler.arc_environment();
    let mut answered = false;
    for query in scheduler.kernel.take_queries() {
        match query {
            dreamvm_node_substrate::SubstrateQuery::ProcessInfoProbe(request) => {
                scheduler.kernel.complete_process_info_probe(
                    request,
                    &environment.bifs.process_bif_table,
                    Some(&scheduler.io.port_table),
                );
                answered = true;
            }
            query => {
                assert!(scheduler.kernel.query_tx.send(query).is_ok());
            }
        }
    }
    assert!(
        answered,
        "the original fixed-home query was actually queued"
    );
}

fn take_completion(
    scheduler: &mut Scheduler,
    caller: &DreamPid,
) -> (
    dreamvm_process::DirectoryGeneration,
    ProcessInfoProbeCompletion,
) {
    let mut other = Vec::new();
    let mut selected = None;
    while let Ok(operation) = scheduler.kernel.host_op_rx.try_recv() {
        match operation {
            HostOp::Resident {
                subject,
                generation,
                op,
            } if &subject == caller => {
                let dreamvm_node_substrate::ResidentHostOp::ProcessInfoProbeCompleted(completion) =
                    *op
                else {
                    other.push(HostOp::Resident {
                        subject,
                        generation,
                        op,
                    });
                    continue;
                };
                assert!(selected.is_none());
                selected = Some((generation, completion));
            }
            operation => other.push(operation),
        }
    }
    for operation in other {
        assert!(scheduler.kernel.host_op_tx.send(operation).is_ok());
    }
    selected.expect("one real captured completion reached its original ingress")
}

fn frozen(completion: &ProcessInfoProbeCompletion) -> &OwnedTerm {
    let ProcessInfoProbeResult::Ready {
        owned: Some(owned), ..
    } = &completion.result
    else {
        panic!("the actual quiet target must produce a frozen Ready reply");
    };
    assert_eq!(owned.len(), 1);
    &owned[0]
}

fn exit_value(schedulers: &mut [Scheduler], caller: &DreamPid) -> OwnedTerm {
    for _ in 0..STEPS {
        for scheduler in &mut *schedulers {
            match scheduler.run_one() {
                RunResult::Exited(pid, reason, value) if &pid == caller => {
                    assert!(matches!(reason, SchedulerExitReason::Normal));
                    return value;
                }
                RunResult::Exception(pid, error) if &pid == caller => {
                    panic!("original caller failed: {error:?}")
                }
                _ => {}
            }
        }
    }
    panic!("the original query failed to install its sole result");
}

#[test]
fn moving_process_info_caller_retains_same_ready_root_and_allowance_through_refusal() {
    for source in [0, 1] {
        let destination = 1 - source;
        let mut schedulers = schedulers();
        let target = park_target(&mut schedulers[destination]);
        let before = schedulers[destination]
            .test_with_resident(&target, |process| process.reductions)
            .unwrap();
        let caller = query(&mut schedulers[source], &target);
        park_query(&mut schedulers[source], &caller);
        let allowance = schedulers[source]
            .test_process_info_probe_allowance(&caller)
            .unwrap();
        assert!(allowance.0 > 0 && allowance.1);
        let generation = schedulers[source]
            .kernel
            .state
            .pid_directory_handle()
            .directory_generation(&caller)
            .unwrap();
        if source == 1 {
            // Evacuation never stops the old physical home's control work.
            schedulers[0]
                .vm_registries()
                .online_schedulers
                .store(1, Ordering::Relaxed);
        }
        begin_move(&mut schedulers[source], &caller, destination);
        answer_queued_probe(&mut schedulers[destination]);
        let (reply_generation, completion) = take_completion(&mut schedulers[source], &caller);
        assert_eq!(reply_generation, generation);
        let original = frozen(&completion).clone();
        assert!(
            schedulers[source]
                .kernel
                .host_op_tx
                .send(HostOp::Resident {
                    subject: caller.clone(),
                    generation,
                    op: Box::new(
                        dreamvm_node_substrate::ResidentHostOp::ProcessInfoProbeCompleted(
                            completion
                        ),
                    ),
                })
                .is_ok()
        );
        let _ = schedulers[source].run_one();
        let head = schedulers[source].kernel.pending_selected_host_relationship.as_ref()
            .expect("the actual control drain must retain Ready while the caller is Moving, including on an offline physical home");
        let Some(HostOp::Resident { op, .. }) = head.0.as_ref() else {
            panic!("the actual original envelope must own the cutoff");
        };
        let dreamvm_node_substrate::ResidentHostOp::ProcessInfoProbeCompleted(retained) = &**op
        else {
            panic!("the actual original envelope must own the cutoff");
        };
        assert!(original.has_same_retained_root(frozen(retained)));
        finish_move(&mut schedulers, &caller, destination);
        assert!(schedulers[destination].test_at_process_info_owner_query_boundary(&caller));
        assert_eq!(
            schedulers[destination].test_process_info_probe_allowance(&caller),
            Some(allowance)
        );
        assert_eq!(
            schedulers[destination]
                .kernel
                .state
                .pid_directory_handle()
                .directory_generation(&caller),
            Some(generation)
        );
        let _ = schedulers[source].run_one();
        assert!(
            schedulers[source]
                .kernel
                .pending_selected_host_relationship
                .is_none(),
            "the old physical home forwards the original envelope after destination publication"
        );
        let (generation, completion) = take_completion(&mut schedulers[destination], &caller);
        assert!(original.has_same_retained_root(frozen(&completion)));
        assert!(
            schedulers[destination]
                .kernel
                .host_op_tx
                .send(HostOp::Resident {
                    subject: caller.clone(),
                    generation,
                    op: Box::new(
                        dreamvm_node_substrate::ResidentHostOp::ProcessInfoProbeCompleted(
                            completion
                        ),
                    ),
                })
                .is_ok()
        );
        schedulers[destination].test_refuse_process_info_probe_install_once();
        let mut refused = false;
        for _ in 0..STEPS {
            match schedulers[destination].run_one() {
                RunResult::Yielded(pid) if pid == caller => {
                    refused = true;
                    break;
                }
                RunResult::Exited(pid, _, _) | RunResult::Exception(pid, _) if pid == caller => {
                    panic!("the caller passed the forced original install refusal")
                }
                _ => {}
            }
        }
        assert!(refused);
        let (retained, remaining, open) = schedulers[destination]
            .test_process_info_probe_frozen_result(&caller)
            .unwrap();
        assert!(original.has_same_retained_root(&retained));
        assert_eq!(
            (remaining, open),
            allowance,
            "movement, forwarding and refusal cannot refill or debit the original turn"
        );
        assert_eq!(
            schedulers[destination].test_with_resident(&target, |process| process.reductions),
            Some(before)
        );
        let expected = dreamvm_etf::owned_to_etf(original).unwrap();
        assert_eq!(
            dreamvm_etf::owned_to_etf(exit_value(&mut schedulers, &caller)).unwrap(),
            expected
        );
        assert!(
            schedulers
                .iter()
                .all(|scheduler| !scheduler.test_contains_resident(&caller))
        );
    }
}

#[test]
fn moving_process_info_target_uses_original_signal_at_its_settled_home() {
    for finish_before_probe in [false, true] {
        let mut schedulers = schedulers();
        let target = park_target(&mut schedulers[1]);
        let before = schedulers[1]
            .test_with_resident(&target, |process| process.reductions)
            .unwrap();
        let caller = query(&mut schedulers[0], &target);
        park_query(&mut schedulers[0], &caller);
        begin_move(&mut schedulers[1], &target, 0);
        if finish_before_probe {
            finish_move(&mut schedulers, &target, 0);
        }
        answer_queued_probe(&mut schedulers[1]);
        let (generation, completion) = take_completion(&mut schedulers[0], &caller);
        assert!(matches!(
            completion.result,
            ProcessInfoProbeResult::NeedSignal
        ));
        assert!(!schedulers[0].kernel.accept_process_info_probe_completion(
            caller.clone(),
            generation,
            completion
        ));
        if !finish_before_probe {
            finish_move(&mut schedulers, &target, 0);
        }
        let expected =
            dreamvm_test_harness::parse_term_notation(&format!("{{reductions,{}}}", before + 1))
                .unwrap();
        assert_eq!(
            dreamvm_etf::owned_to_etf(exit_value(&mut schedulers, &caller)).unwrap(),
            expected,
            "a moving or moved target forces one real query at its actual new home"
        );
        assert_eq!(
            schedulers[0].test_with_resident(&target, |process| (
                process.reductions,
                process.pending_introspect_is_empty()
            )),
            Some((before + 1, true))
        );
    }
}

#[test]
fn pending_process_info_initial_call_uses_original_signal_after_birth() {
    let mut schedulers = schedulers();
    // Publish the real birth on the other home, then leave that worker
    // stopped until its fixed-home query is consumed. Driving the spawning
    // home here would also activate its local pending child.
    schedulers[1].kernel.claim_resident_home().unwrap();
    let module = schedulers[1]
        .atom_table()
        .intern("process_info_selected_transport")
        .unwrap();
    let function = schedulers[1].atom_table().intern("await_one").unwrap();
    let target = schedulers[1]
        .test_admit_pending_beam(
            SpawnOpts::default(),
            dreamvm_process::SpawnIntent::Mfa {
                module,
                function,
                args: Vec::new(),
            },
        )
        .unwrap();
    let caller = spawn(
        &mut schedulers[0],
        "probe_tail",
        vec![
            Etf::Pid(target.to_erly()),
            Etf::Atom(erly_symbols::Atom::known("initial_call")),
        ],
    );
    park_query(&mut schedulers[0], &caller);
    assert_eq!(
        schedulers[1]
            .kernel
            .residents
            .resident_execution_kind(&target)
            .unwrap(),
        Some(ResidentExecutionKind::PendingSpawn),
        "the real spawn has not installed its Task or initial-call metadata"
    );
    assert_eq!(
        schedulers[1].test_with_resident(&target, |process| process.initial_call.clone()),
        Some(None)
    );
    answer_queued_probe(&mut schedulers[1]);
    let (generation, completion) = take_completion(&mut schedulers[0], &caller);
    assert_eq!(completion.target, target);
    assert!(matches!(
        completion.result,
        ProcessInfoProbeResult::NeedSignal
    ));
    assert!(!schedulers[0].kernel.accept_process_info_probe_completion(
        caller.clone(),
        generation,
        completion,
    ));
    let expected = dreamvm_test_harness::parse_term_notation(
        "{initial_call,{process_info_selected_transport,await_one,0}}",
    )
    .unwrap();
    assert_eq!(
        dreamvm_etf::owned_to_etf(exit_value(&mut schedulers, &caller)).unwrap(),
        expected,
        "the original ordered signal waits for actual birth metadata"
    );
}
