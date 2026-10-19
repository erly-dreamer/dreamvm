use std::sync::mpsc::{self, Receiver, TryRecvError};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, Timeout};
use dreamvm_messaging::Delivery;
use dreamvm_process::{FiberPark, RegName, SpawnOpts};
use dreamvm_sched::fiber::spawn_fiber;
use dreamvm_sched::{RootRustHostConfig, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{NodeIdentityReservation, OwnedTerm, Pid as DreamPid};
use erly_symbols::{Atom, NodeName};
use std::time::{Duration, Instant};

const MAX_SCHEDULER_SLOTS: usize = 200_000;

#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub initial_members: usize,
    pub join_events: usize,
    pub leave_events: usize,
    pub decoded_pids: usize,
    pub checksum: u64,
}

enum FiberNotice {
    Subscribed { members: Vec<DreamPid> },
    Complete(Summary),
}

struct FiberLifecycle {
    pid: DreamPid,
    normal_exit_seen: bool,
}

struct PgBatchMember;

impl dreamvm_rust_process::RustProcess for PgBatchMember {
    fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
        Vec::new()
    }
}

/// Drive a real host-backed PG membership notification through the installed
/// service, scheduler mailbox, and selected Fiber receive classifier.
pub fn run(batch_size: usize, cycles: usize) -> Summary {
    assert!(batch_size > 0 && batch_size <= 4096);
    assert!(cycles > 0 && cycles <= 1024);

    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs)
        .expect("PG consumer scheduler clock is available");

    // Keep the VM identity owner alive until Tokio has finished dropping its
    // detached PG host task. ScopeState's destructor queues its final exit
    // through this scheduler-owned identity domain.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("PG consumer runtime builds");

    let identity_domain = scheduler.vm_identity_domain().clone();
    let token = identity_domain
        .begin_distribution_incarnation()
        .expect("PG consumer reserves its distribution incarnation");
    let mut identity = NodeIdentityReservation::select(
        NodeName::parse("pg_cursor_consumer@127.0.0.1").expect("valid test node"),
        37,
    );
    identity_domain
        .activate_distribution(&token, &mut identity)
        .expect("PG consumer activates its wire identity");

    // Claim the scheduler home before handing its lanes to the async host.
    let _ = scheduler.run_one();
    let (pg_host, events) = dreamvm_host_runtime::PgHostHandle::spawn_in_domain(
        identity_domain,
        Atom::known("pg"),
        dreamvm_host_runtime::PgSchedulerWiring::from_scheduler(&scheduler),
        runtime.handle().clone(),
    )
    .expect("real selected PG host starts");
    dreamvm_bif_pg::install_selected_pg_service(
        &scheduler.vm_registries().services,
        std::sync::Arc::new(dreamvm_bif_pg::SelectedPgService::new(
            pg_host.clone(),
            events,
        )),
    )
    .unwrap_or_else(|_| panic!("the VM installs only one selected PG service"));

    // PgHostHandle::spawn_in_domain schedules task::run; it does not wait for
    // the host task to finish registering its initial scope. Complete a real
    // read first so Fiber::pg_monitor cannot race that asynchronous startup.
    let ready_group = Atom::known("tail_cursor_host_ready");
    let ready_host = pg_host.clone();
    let ready_read = runtime.spawn(async move {
        ready_host
            .get_members(erly_etf::Term::Atom(ready_group))
            .await
    });
    for _ in 0..MAX_SCHEDULER_SLOTS {
        if ready_read.is_finished() {
            break;
        }
        match scheduler.run_one() {
            RunResult::NodeTerminated(reason) => {
                panic!("PG consumer VM terminated during host startup: {reason:?}");
            }
            RunResult::HaltRequested(code) => {
                panic!("PG consumer VM halted during host startup: {code}");
            }
            _ => {}
        }
        runtime.block_on(tokio::task::yield_now());
    }
    assert!(
        ready_read.is_finished(),
        "the real PG host readiness read completes within the bounded scheduler loop",
    );
    assert!(
        runtime
            .block_on(ready_read)
            .expect("the PG host readiness task completes")
            .expect("the PG host accepts its readiness read")
            .is_empty()
    );

    let group = Atom::known("tail_cursor_workers");
    let members: Vec<_> = (0..batch_size)
        .map(|_| {
            scheduler
                .admit_root_rust_host(
                    PgBatchMember,
                    RootRustHostConfig::new(SpawnOpts::default(), "pg-fiber-cursor-member"),
                )
                .expect("member process uses ordinary scheduler admission")
        })
        .collect();
    let (notice_tx, notice_rx) = mpsc::channel();
    let fiber_members = members.clone();
    let fiber_group = group.clone();
    let fiber_tx = notice_tx.clone();
    let event_count = cycles * 2;
    let fiber = FiberFuture::from_body(
        FiberBuild {
            label: "selected-pg-tail-cursor-consumer".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            let (reference, snapshot) = fiber
                .pg_monitor(Atom::known("pg"), fiber_group.clone(), Timeout::infinity())
                .expect("Fiber subscribes through the actual local PG scope");
            let initial_members = snapshot.len();
            fiber_tx
                .send(FiberNotice::Subscribed { members: snapshot })
                .expect("consumer observes its PG snapshot");

            let mut join_events = 0usize;
            let mut leave_events = 0usize;
            let mut decoded_pids = 0usize;
            let mut checksum = 0u64;
            for event_index in 0..event_count {
                let expected_join = event_index % 2 == 0;
                let delivery = fiber.recv::<i64>();
                let (is_join, event_reference, event_group, pids) = match delivery {
                    Delivery::PgJoin {
                        subscription,
                        group,
                        pids,
                    } => (true, subscription, group, pids),
                    Delivery::PgLeave {
                        subscription,
                        group,
                        pids,
                    } => (false, subscription, group, pids),
                    other => panic!("unexpected selected PG consumer delivery: {other:?}"),
                };
                assert_eq!(is_join, expected_join, "real host event order is retained");
                assert_eq!(
                    event_reference, reference,
                    "the subscription ref is retained"
                );
                assert_eq!(event_group.as_portable_atom(), Some(&fiber_group));
                assert_eq!(
                    pids, fiber_members,
                    "member order and identity are retained"
                );

                if is_join {
                    join_events += 1;
                } else {
                    leave_events += 1;
                }
                decoded_pids += pids.len();
                checksum = checksum
                    .wrapping_mul(131)
                    .wrapping_add(pids.len() as u64 + if is_join { 1 } else { 2 });
            }

            fiber_tx
                .send(FiberNotice::Complete(Summary {
                    initial_members,
                    join_events,
                    leave_events,
                    decoded_pids,
                    checksum,
                }))
                .expect("consumer reports its completed notification batch");
            dreamvm_fiber::selected_normal_completion()
        },
    )
    .expect("Fiber coroutine stack allocates");
    let fiber_pid = spawn_fiber(&mut scheduler, fiber);
    let mut fiber_lifecycle = FiberLifecycle {
        pid: fiber_pid.clone(),
        normal_exit_seen: false,
    };
    drop(notice_tx);

    let subscribed = next_notice(&mut scheduler, &runtime, &notice_rx, &mut fiber_lifecycle);
    match subscribed {
        FiberNotice::Subscribed {
            members: initial, ..
        } => {
            assert!(
                initial.is_empty(),
                "the new group has no preexisting members"
            );
        }
        FiberNotice::Complete(_) => panic!("Fiber completed before subscribing"),
    }
    assert_fiber_waiting(&scheduler, &fiber_pid);

    // The successful real Fiber subscription proves the host-created scope is
    // ready. Retain its exact resident identity for the shutdown fence below.
    let scope_name = Atom::known("pg");
    let scope_pid = match scheduler.process_services().whereis_name(&scope_name) {
        Some(RegName::Pid(pid)) => pid,
        Some(RegName::Port(_)) => panic!("the PG scope name resolves to a process"),
        None => panic!("the subscribed PG scope remains registered"),
    };
    assert!(
        scheduler.test_contains_resident(&scope_pid),
        "the subscribed PG scope PID is physically resident",
    );

    // The host accepts empty join/leave operations but emits no membership
    // event for either. The Fiber remains parked on its ordinary mailbox.
    let empty_join_host = pg_host.clone();
    let empty_join_group = group.clone();
    let empty_join = runtime.spawn(async move {
        empty_join_host
            .join(erly_etf::Term::Atom(empty_join_group), Vec::new())
            .await
    });
    drive_until_finished(&mut scheduler, &runtime, &empty_join, &mut fiber_lifecycle);
    runtime
        .block_on(empty_join)
        .expect("empty join task completes")
        .expect("empty join is accepted");
    assert_no_pg_event(
        &mut scheduler,
        &runtime,
        &fiber_pid,
        &notice_rx,
        &mut fiber_lifecycle,
    );

    let empty_leave_host = pg_host.clone();
    let empty_leave_group = group.clone();
    let empty_leave = runtime.spawn(async move {
        empty_leave_host
            .leave(erly_etf::Term::Atom(empty_leave_group), Vec::new())
            .await
    });
    drive_until_finished(&mut scheduler, &runtime, &empty_leave, &mut fiber_lifecycle);
    assert!(
        !runtime
            .block_on(empty_leave)
            .expect("empty leave task completes")
            .expect("empty leave is accepted"),
        "an empty leave has no existing member",
    );
    assert_no_pg_event(
        &mut scheduler,
        &runtime,
        &fiber_pid,
        &notice_rx,
        &mut fiber_lifecycle,
    );

    let producer_host = pg_host.clone();
    let producer = runtime.spawn(async move {
        for _ in 0..cycles {
            producer_host
                .join(erly_etf::Term::Atom(group.clone()), members.clone())
                .await
                .expect("host accepts the whole local join batch");
            assert!(
                producer_host
                    .leave(erly_etf::Term::Atom(group.clone()), members.clone())
                    .await
                    .expect("host accepts the whole local leave batch"),
                "the preceding join made every leave batch applicable",
            );
        }
    });

    let summary = match next_notice(&mut scheduler, &runtime, &notice_rx, &mut fiber_lifecycle) {
        FiberNotice::Complete(summary) => summary,
        FiberNotice::Subscribed { .. } => panic!("Fiber subscribed more than once"),
    };
    drive_until_finished(&mut scheduler, &runtime, &producer, &mut fiber_lifecycle);
    runtime
        .block_on(producer)
        .expect("PG producer task completes");

    assert_eq!(summary.initial_members, 0);
    assert_eq!(summary.join_events, cycles);
    assert_eq!(summary.leave_events, cycles);
    assert_eq!(summary.decoded_pids, event_count * batch_size);
    for _ in 0..MAX_SCHEDULER_SLOTS {
        if fiber_lifecycle.normal_exit_seen {
            break;
        }
        scheduler_step(&mut scheduler, &runtime, &mut fiber_lifecycle);
    }
    assert!(
        fiber_lifecycle.normal_exit_seen,
        "the Fiber returns normally after reporting the exact notification batch",
    );
    assert!(
        !scheduler.test_contains_resident(&fiber_pid),
        "the normally completed Fiber is no longer resident",
    );

    pg_host.shutdown();
    let shutdown_fence = runtime.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            pg_host.get_members(erly_etf::Term::Atom(Atom::known("shutdown_fence"))),
        )
        .await
    });
    assert!(
        matches!(
            shutdown_fence,
            Ok(Err(dreamvm_host_runtime::HostRuntimeError::HostGone))
        ),
        "the host task completes shutdown before the bounded fence: {shutdown_fence:?}",
    );

    let shutdown_deadline = Instant::now() + Duration::from_secs(5);
    let mut scope_retired = false;
    for _ in 0..MAX_SCHEDULER_SLOTS {
        if !scheduler.test_contains_resident(&scope_pid) {
            scope_retired = true;
            break;
        }
        assert!(
            Instant::now() < shutdown_deadline,
            "the PG scope physically retires within five seconds after host shutdown",
        );
        scheduler_step(&mut scheduler, &runtime, &mut fiber_lifecycle);
    }
    assert!(
        scope_retired,
        "the exact registered PG scope PID is physically absent after shutdown",
    );
    assert!(
        scheduler
            .process_services()
            .whereis_name(&scope_name)
            .is_none(),
        "the PG scope name is withdrawn after its resident exits",
    );
    summary
}

fn next_notice(
    scheduler: &mut Scheduler,
    runtime: &tokio::runtime::Runtime,
    notices: &Receiver<FiberNotice>,
    fiber_lifecycle: &mut FiberLifecycle,
) -> FiberNotice {
    for _ in 0..MAX_SCHEDULER_SLOTS {
        scheduler_step(scheduler, runtime, fiber_lifecycle);
        match notices.try_recv() {
            Ok(notice) => return notice,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => panic!("Fiber ended before reporting progress"),
        }
    }
    panic!("Fiber did not report progress within the bounded scheduler loop");
}

fn drive_until_finished<T>(
    scheduler: &mut Scheduler,
    runtime: &tokio::runtime::Runtime,
    task: &tokio::task::JoinHandle<T>,
    fiber_lifecycle: &mut FiberLifecycle,
) {
    for _ in 0..MAX_SCHEDULER_SLOTS {
        if task.is_finished() {
            return;
        }
        scheduler_step(scheduler, runtime, fiber_lifecycle);
    }
    panic!("PG host command did not finish within the bounded scheduler loop");
}

fn scheduler_step(
    scheduler: &mut Scheduler,
    runtime: &tokio::runtime::Runtime,
    fiber_lifecycle: &mut FiberLifecycle,
) {
    match scheduler.run_one() {
        RunResult::Exited(pid, SchedulerExitReason::Normal, _) if pid == fiber_lifecycle.pid => {
            assert!(
                !fiber_lifecycle.normal_exit_seen,
                "the Fiber produced only one terminal scheduler result",
            );
            fiber_lifecycle.normal_exit_seen = true;
        }
        RunResult::Exited(pid, SchedulerExitReason::Abnormal(reason), _)
            if pid == fiber_lifecycle.pid =>
        {
            panic!("PG consumer Fiber exited abnormally: {reason:?}");
        }
        RunResult::Exception(pid, error) if pid == fiber_lifecycle.pid => {
            panic!("PG consumer Fiber raised an uncaught exception: {error:?}");
        }
        RunResult::NodeTerminated(reason) => panic!("PG consumer VM terminated: {reason:?}"),
        RunResult::HaltRequested(code) => panic!("PG consumer requested halt: {code}"),
        _ => {}
    }
    runtime.block_on(tokio::task::yield_now());
}

fn assert_fiber_waiting(scheduler: &Scheduler, fiber: &DreamPid) {
    assert!(
        scheduler
            .test_with_resident(fiber, |process| {
                matches!(
                    process.fiber_park(),
                    Some(FiberPark::RecvAny { deadline_ms: None })
                )
            })
            .unwrap_or(false)
    );
}

fn assert_no_pg_event(
    scheduler: &mut Scheduler,
    runtime: &tokio::runtime::Runtime,
    fiber: &DreamPid,
    notices: &Receiver<FiberNotice>,
    fiber_lifecycle: &mut FiberLifecycle,
) {
    for _ in 0..32 {
        scheduler_step(scheduler, runtime, fiber_lifecycle);
    }
    assert_fiber_waiting(scheduler, fiber);
    assert_no_notice(notices);
}

fn assert_no_notice(notices: &Receiver<FiberNotice>) {
    assert!(matches!(notices.try_recv(), Err(TryRecvError::Empty)));
}
