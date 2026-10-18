//! Delivery behavior at permanent scheduler-residency boundaries.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{DistSpawnReplyState, SpawnOpts};
use dreamvm_resources::{DistEvent, OwnedMessageEnvelope, SelectedMessageFrom};
use dreamvm_sched::{CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{OwnedTerm, Pid as DreamPid};
use erly_symbols::Pid as ErlPid;

fn fixed_schedulers(home: usize) -> Vec<Scheduler> {
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    SchedulerSet::build_with_home_of(primary, 2, Arc::new(move |_| home)).into_schedulers()
}

fn spawn_parked_receiver(scheduler: &mut Scheduler, _suffix: &str) -> DreamPid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .expect("parse real selective receive fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower receive fixture");
    let function = scheduler
        .atom_table()
        .intern("watched")
        .expect("receive entry atom");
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
            message: OwnedMessageEnvelope::new(
                OwnedTerm::portable_small(99).expect("small message"),
                dreamvm_sched::StagedToken::Preserve,
                false,
                SelectedMessageFrom::Atom(erly_symbols::Atom::known("test_driver")),
            ),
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
    let reply_tag = OwnedTerm::portable_atom(erly_symbols::Atom::known("spawn_reply"));
    schedulers[HOME].test_with_resident_ops(|residents| {
        residents.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                connection_epoch: None,
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                reply_tag,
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
            trace_token: None,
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

fn request_spawn_binding(
    schedulers: &mut [Scheduler],
    requester: &DreamPid,
    request_ref: &dreamvm_term::Ref,
    epoch: &dreamvm_term::VmNodeConnectionEpoch,
) -> dreamvm_sched::SelectedDistSpawnConnectionBinding {
    let (reply, mut receiver) = tokio::sync::oneshot::channel();
    schedulers[0]
        .substrate_query_sender()
        .send(
            dreamvm_node_substrate::SubstrateQuery::BindDistSpawnConnection {
                requester: requester.clone(),
                request_ref: request_ref.clone(),
                epoch: epoch.clone(),
                reply: reply.into(),
            },
        )
        .unwrap();
    let _ = schedulers[0].run_one();
    assert_eq!(
        receiver.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty),
        "the primary cannot answer for the original sibling owner"
    );
    for _ in 0..16 {
        let _ = schedulers[1].run_one();
        if let Ok(binding) = receiver.try_recv() {
            return binding;
        }
    }
    panic!("the original owner must settle the exact binding query");
}

#[test]
fn distributed_spawn_binding_reaches_the_original_sibling_requester() {
    use dreamvm_sched::SelectedDistSpawnConnectionBinding as Binding;

    const HOME: usize = 1;
    let mut schedulers = fixed_schedulers(HOME);
    let requester = spawn_parked_receiver(&mut schedulers[HOME], "dist_spawn_binding");
    assert!(!schedulers[0].test_contains_resident(&requester));
    assert!(schedulers[HOME].test_contains_resident(&requester));
    let peer = erly_symbols::NodeName::parse("peer@host").unwrap();
    let connection = schedulers[HOME]
        .vm_identity_domain()
        .prepare_node_entry(peer.as_atom().clone())
        .unwrap()
        .commit_pending()
        .publish_connection(1, dreamvm_term::VmNodeVisibility::Visible)
        .unwrap();
    let epoch = connection.epoch();
    for (id, original) in [(805, None), (806, Some(epoch.clone()))] {
        let request_ref = schedulers[HOME]
            .vm_identity_domain()
            .mint_ref([id, 0, 0])
            .expect("valid original spawn request ref");
        schedulers[HOME].test_with_resident_ops(|residents| {
            residents.record_dist_spawn_reply_state(
                &requester,
                request_ref.clone(),
                DistSpawnReplyState {
                    connection_epoch: original,
                    peer_node: peer.clone(),
                    reply_tag: OwnedTerm::portable_atom(erly_symbols::Atom::known("spawn_reply")),
                    no_smsg: false,
                    no_emsg: false,
                    link: false,
                    monitor: false,
                    monitor_tag: None,
                },
            );
        });
        assert_eq!(
            request_spawn_binding(&mut schedulers, &requester, &request_ref, &epoch),
            Binding::Bound
        );
        let bound = schedulers[HOME]
            .test_with_resident(&requester, |process| {
                process.rare_opt().unwrap().dist_spawn_reply_state[&request_ref]
                    .connection_epoch
                    .clone()
            })
            .unwrap();
        assert_eq!(bound, Some(epoch.clone()));
        let replacement = schedulers[HOME]
            .vm_identity_domain()
            .prepare_node_entry(peer.as_atom().clone())
            .unwrap()
            .commit_pending()
            .publish_connection(2, dreamvm_term::VmNodeVisibility::Visible)
            .unwrap();
        assert_eq!(
            request_spawn_binding(
                &mut schedulers,
                &requester,
                &request_ref,
                &replacement.epoch()
            ),
            Binding::Changed,
            "a new connection cannot replace this request's original epoch"
        );
        schedulers[HOME].test_with_resident_ops(|residents| {
            drop(residents.take_dist_spawn_reply_state(&requester, &request_ref));
        });
        assert!(schedulers[HOME].test_contains_resident(&requester));
        assert_eq!(
            request_spawn_binding(&mut schedulers, &requester, &request_ref, &epoch),
            Binding::Retired,
            "a live PID cannot revive an abandoned original reference"
        );
    }
    schedulers[HOME].terminate_process(&requester, dreamvm_process::ExitReason::Kill);
    for _ in 0..16 {
        let _ = schedulers[HOME].run_one();
        if !schedulers[HOME].test_contains_resident(&requester) {
            break;
        }
    }
    assert!(!schedulers[HOME].test_contains_resident(&requester));
    let request_ref = schedulers[HOME]
        .vm_identity_domain()
        .mint_ref([805, 0, 0])
        .unwrap();
    assert_eq!(
        request_spawn_binding(&mut schedulers, &requester, &request_ref, &epoch),
        Binding::Retired,
        "an exact old request cannot outlive the original requester"
    );
}

#[test]
fn exact_wake_for_closed_generation_terminalizes_without_action() {
    const HOME: usize = 0;
    let mut schedulers = fixed_schedulers(HOME);
    let pid = spawn_parked_receiver(&mut schedulers[HOME], "closed_exact_wake");
    let (notice_tx, notice_rx) = dreamvm_resources::cross_sched::Channel::new();
    let sibling_sender = schedulers[1].arrival_inbox_sender();
    schedulers[1].install_arrival_cross_sched_outbox(vec![notice_tx, sibling_sender]);
    schedulers[1]
        .host_op_sender()
        .send_selected_system_source(
            pid.clone(),
            dreamvm_node_substrate::SelectedHostSendSource::from_etf(
                &erly_etf::Term::Integer(99),
                schedulers[1].vm_identity_domain(),
            )
            .expect("same-VM small retained arrival source"),
        )
        .unwrap_or_else(|_| panic!("original system-message ingress is admitted"));
    let mut notices = Vec::new();
    for _ in 0..16 {
        let _ = schedulers[1].run_one();
        notices.extend(notice_rx.drain());
        if !notices.is_empty() {
            break;
        }
    }
    assert_eq!(
        notices.len(),
        1,
        "one accepted sibling arrival owns its exact wake"
    );
    let notice = notices.pop().expect("the exact arrival notice is retained");
    schedulers[HOME].terminate_process(&pid, dreamvm_process::ExitReason::Kill);
    for _ in 0..16 {
        if !schedulers[HOME].test_contains_resident(&pid) {
            break;
        }
        let _ = schedulers[HOME].run_one();
    }
    assert!(!schedulers[HOME].test_contains_resident(&pid));
    schedulers[HOME].arrival_inbox_sender().send(notice);
    let _ = schedulers[HOME].run_one();
    assert!(!schedulers[HOME].test_contains_resident(&pid));

    assert!(
        schedulers[HOME].cross_sched_inbox_is_empty(),
        "the exact stale notice is consumed without retaining an Action"
    );
    assert!(!schedulers[HOME].has_runnable_work());
}
