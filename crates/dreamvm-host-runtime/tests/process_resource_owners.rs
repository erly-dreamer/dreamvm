//! Resource-owner lifecycle through every native process home.

mod common;

use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime, SpawnError};
#[cfg(feature = "beam")]
use dreamvm_node_substrate::query_kill_process;
use dreamvm_resources::{NifResource, OnOwnerDown, Resource, ResourceOwnerError};
use dreamvm_sched::Scheduler;
use dreamvm_term::Pid;
use erly_symbols::Atom;

static LIVE_PROBES: AtomicUsize = AtomicUsize::new(0);

struct OwnerProbe {
    home: &'static str,
    down: mpsc::Sender<(&'static str, Pid)>,
}

impl NifResource for OwnerProbe {
    const RESOURCE_NAME: &'static str = "process_home_owner_probe";

    fn live_count() -> &'static AtomicUsize {
        &LIVE_PROBES
    }
}

impl OnOwnerDown for OwnerProbe {
    fn on_owner_down(&self, owner: &Pid) {
        self.down
            .send((self.home, owner.clone()))
            .expect("owner-down observer remains live");
    }
}

fn booted_scheduler() -> Scheduler {
    #[cfg(feature = "beam")]
    let scheduler = common::scheduler_on_node(
        AtomTable::default(),
        BifTable::new(),
        Some("resource-owners@127.0.0.1"),
    );
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new().expect("qualified test VM clock");
    scheduler
}

fn booted_vm() -> SchedulerRuntime {
    SchedulerRuntime::spawn(booted_scheduler()).expect("scheduler runtime starts")
}

fn fail_body_construction() {
    panic!("constructor failed before returning its future");
}

#[test]
fn every_process_home_exposes_a_revoked_owner_capability() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (created_tx, created_rx) = mpsc::channel();
    let (down_tx, down_rx) = mpsc::channel();

    let async_created = created_tx.clone();
    let async_down = down_tx.clone();
    node.spawn_process_blocking(ProcessSpec::async_task(move |ctx| async move {
        let owner = ctx.resource_owner();
        let resource = Resource::new_owned(
            OwnerProbe {
                home: "async",
                down: async_down,
            },
            owner,
        )
        .expect("track async process owner");
        async_created
            .send(("async", owner.pid().clone(), resource, owner.clone()))
            .expect("report async resource");
        Ok(())
    }))
    .expect("spawn async resource owner");

    let thread_created = created_tx.clone();
    let thread_down = down_tx.clone();
    node.spawn_process_blocking(ProcessSpec::thread(move |ctx| {
        let owner = ctx.resource_owner();
        let resource = Resource::new_owned(
            OwnerProbe {
                home: "thread",
                down: thread_down,
            },
            owner,
        )
        .expect("track thread process owner");
        thread_created
            .send(("thread", owner.pid().clone(), resource, owner.clone()))
            .expect("report thread resource");
        Ok(())
    }))
    .expect("spawn thread resource owner");

    let fiber_down = down_tx;
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let owner = fiber.resource_owner();
        let resource = Resource::new_owned(
            OwnerProbe {
                home: "fiber",
                down: fiber_down,
            },
            owner,
        )
        .expect("track fiber process owner");
        created_tx
            .send(("fiber", owner.pid().clone(), resource, owner.clone()))
            .expect("report fiber resource");
        Ok(())
    }))
    .expect("spawn fiber resource owner");

    let mut resources = Vec::new();
    let mut owners = Vec::new();
    for _ in 0..3 {
        let (home, owner, resource, capability) = created_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("process reports owner-tracked resource");
        owners.push((home, owner));
        resources.push((resource, capability));
    }

    let mut down = Vec::new();
    for _ in 0..3 {
        let event = down_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| {
                panic!("owner-down hook missing while resources remain live; observed {down:?}")
            });
        down.push(event);
    }
    owners.sort_by_key(|(home, _)| *home);
    down.sort_by_key(|(home, _)| *home);
    assert_eq!(down, owners);

    for (resource, capability) in &resources {
        assert_eq!(
            resource.track_owner(capability),
            Err(ResourceOwnerError::OwnerExited),
            "a retained capability must not revive its exited owner"
        );
    }

    drop(resources);
    drop(vm);
}

#[test]
fn async_constructor_panic_revokes_the_owner_and_releases_the_name() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let name = Atom::from_utf8(b"panicking_owner_constructor").expect("valid atom");
    let (owner_tx, owner_rx) = mpsc::channel();

    let result = node.spawn_process_blocking(
        ProcessSpec::async_task(move |ctx| {
            owner_tx
                .send(ctx.resource_owner().clone())
                .expect("retain owner capability");
            fail_body_construction();
            async { Ok(()) }
        })
        .registered(name.clone()),
    );
    assert!(matches!(
        result,
        Err(SpawnError::FactoryPanicked { message })
            if message.contains("constructor failed before returning its future")
    ));

    let capability = owner_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("constructor exposes its owner before panicking");
    let (down_tx, _down_rx) = mpsc::channel();
    let resource = Resource::new(OwnerProbe {
        home: "failed-constructor",
        down: down_tx,
    });
    assert_eq!(
        resource.track_owner(&capability),
        Err(ResourceOwnerError::OwnerExited)
    );

    node.spawn_process_blocking(ProcessSpec::async_task(|_| async { Ok(()) }).registered(name))
        .expect("rollback releases the failed process's registered name");
    drop(vm);
}

#[cfg(feature = "beam")]
#[test]
fn fatal_kill_of_a_parked_fiber_revokes_its_owner_exactly_once() {
    let scheduler = booted_scheduler();
    let query_tx = scheduler.substrate_query_sender();
    let vm = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
    let node = vm.node().clone();
    let (created_tx, created_rx) = mpsc::channel();
    let (down_tx, down_rx) = mpsc::channel();

    let process = node
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let owner = fiber.resource_owner().clone();
            let resource = Resource::new_owned(
                OwnerProbe {
                    home: "fatal-fiber",
                    down: down_tx,
                },
                &owner,
            )
            .expect("track parked fiber owner");
            created_tx
                .send((fiber.self_pid(), resource, owner))
                .expect("report parked fiber resource");
            let _ = fiber.recv::<i64>();
            Ok(())
        }))
        .expect("spawn resource-owning fiber");

    let (pid, resource, owner) = created_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("fiber reports its resource before parking");
    assert_eq!(process.pid(), &pid);
    assert!(
        query_kill_process(&query_tx, pid.clone()),
        "break-style kill reaches the live fiber"
    );

    let (home, down_pid) = down_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("fatal trap interruption fires owner-down");
    assert_eq!(home, "fatal-fiber");
    assert_eq!(down_pid, pid);
    assert!(
        down_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "owner-down hook fires exactly once"
    );
    assert_eq!(
        resource.track_owner(&owner),
        Err(ResourceOwnerError::OwnerExited),
        "fatal trap interruption revokes retained owner clones"
    );
    assert!(
        process
            .summary_blocking()
            .expect("scheduler answers after the fatal exit")
            .is_none(),
        "owner-down precedes complete physical process removal"
    );

    drop(vm);
}
