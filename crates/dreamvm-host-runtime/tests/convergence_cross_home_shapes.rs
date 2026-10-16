//! Explicit isolated evaluation retains a distinct BEAM process identity.
//!
//! Fiber::eval, Node::eval and Node::eval_blocking remain isolated operations
//! even when invoked from a live Fiber, Async or Thread process. These controls
//! verify that each evaluation has its own identity rather than borrowing the
//! native caller. Same-pid apply is a separate process-context operation, covered
//! by the apply, caller-owned call and service integration tests.
//!
//! Capturing a Node gives routing authority, not the identity of the process
//! holding it. These tests preserve that distinction across native homes.

#![cfg(feature = "beam")]

mod common;

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_term::Pid as DreamPid;

const NODE: &str = "dream@127.0.0.1";
const EVAL_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

fn booted_vm() -> SchedulerRuntime {
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let bytes = dreamvm_test_fixtures::fixture_bytes("convergence_apply_identity");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse convergence fixture");
    let lowered: DreamModule = lower(&repr, &BifTable::new()).expect("lower convergence fixture");
    let activated = sched
        .activate_portable_module(Arc::new(lowered))
        .expect("activate convergence fixture through the canonical module owner");
    sched.register_module(activated);
    SchedulerRuntime::spawn(sched).expect("scheduler runtime starts")
}

/// Fiber's explicit eval retains its isolated target identity.
#[test]
fn fiber_eval_retains_an_isolated_target_identity() {
    let vm = booted_vm();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let home_pid = fiber.self_pid();
            let target_pid: DreamPid = fiber
                .eval(
                    "convergence_apply_identity",
                    "target_self",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .expect("fiber apply");
            tx.send((home_pid, target_pid))
                .expect("test receiver remains alive");
            Ok(())
        }))
        .expect("spawn fiber");

    let (home_pid, target_pid) = rx.recv_timeout(REPLY_TIMEOUT).expect("fiber reports");
    assert_ne!(
        home_pid, target_pid,
        "explicit Fiber eval must not adopt the caller identity"
    );
}

/// A Node captured by an Async process still performs isolated evaluation.
#[test]
fn async_captured_node_eval_retains_an_isolated_target_identity() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let home_pid = ctx.self_pid();
            ctx.ready();
            // Explicit Node evaluation does not adopt this process context.
            let target_pid: DreamPid = node
                .eval(
                    "convergence_apply_identity",
                    "target_self",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .await
                .expect("async off-VM apply");
            tx.send((home_pid, target_pid))
                .expect("test receiver remains alive");
            Ok(())
        }))
        .expect("spawn async task");

    let (home_pid, target_pid) = rx.recv_timeout(REPLY_TIMEOUT).expect("async task reports");
    assert_ne!(
        home_pid, target_pid,
        "captured Node eval must not adopt the Async caller identity"
    );
}

/// A Node captured by a Thread process retains blocking isolated evaluation.
#[test]
fn thread_captured_node_eval_retains_an_isolated_target_identity() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            let home_pid = ctx.self_pid();
            ctx.ready();
            let target_pid: DreamPid = node
                .eval_blocking(
                    "convergence_apply_identity",
                    "target_self",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .expect("thread off-VM apply");
            tx.send((home_pid, target_pid))
                .expect("test receiver remains alive");
            Ok(())
        }))
        .expect("spawn thread process");

    let (home_pid, target_pid) = rx
        .recv_timeout(REPLY_TIMEOUT)
        .expect("thread process reports");
    assert_ne!(
        home_pid, target_pid,
        "captured Node eval must not adopt the Thread caller identity"
    );
}

/// Explicit evaluations use distinct targets across the native callers.
#[test]
fn explicit_evaluations_keep_distinct_targets_across_native_homes() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (tx, rx) = channel();

    let fiber_tx = tx.clone();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let home = fiber.self_pid();
            let target: DreamPid = fiber
                .eval(
                    "convergence_apply_identity",
                    "target_self",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .expect("fiber apply");
            fiber_tx.send(("fiber", home, target)).expect("report");
            Ok(())
        }))
        .expect("spawn fiber");

    let async_node = node.clone();
    let async_tx = tx.clone();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let home = ctx.self_pid();
            ctx.ready();
            let target: DreamPid = async_node
                .eval(
                    "convergence_apply_identity",
                    "target_self",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .await
                .expect("async apply");
            async_tx.send(("async", home, target)).expect("report");
            Ok(())
        }))
        .expect("spawn async task");

    vm.node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            let home = ctx.self_pid();
            ctx.ready();
            let target: DreamPid = node
                .eval_blocking(
                    "convergence_apply_identity",
                    "target_self",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .expect("thread apply");
            tx.send(("thread", home, target)).expect("report");
            Ok(())
        }))
        .expect("spawn thread process");

    let mut homes = Vec::new();
    for _ in 0..3 {
        homes.push(rx.recv_timeout(REPLY_TIMEOUT).expect("every home reports"));
    }

    for (label, home, target) in &homes {
        assert_ne!(
            home, target,
            "explicit eval from the {label} home must retain an isolated target"
        );
    }

    // And the three helper pids are distinct from one another, which is what
    // makes "one helper per apply" visible rather than inferred.
    // Compare by rendered identity: a pid is not a valid set key (it carries a
    // node atom with interior mutability), and the rendering is exact here.
    let helpers: std::collections::BTreeSet<String> = homes
        .iter()
        .map(|(_, _, target)| format!("{target:?}"))
        .collect();
    assert_eq!(
        helpers.len(),
        3,
        "each explicit eval admits its own transient process"
    );
}
