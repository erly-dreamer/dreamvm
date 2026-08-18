//! The cross-home public compile shapes for "call BEAM from a live native
//! process", recorded as UNRESOLVED.
//!
//! R1 item 6 of `docs/plans/rust-beam-process-convergence.md` asks for these
//! to be recorded as fixtures and is explicit that placeholder method names
//! must NOT be blessed as API. So this file only exercises shapes that exist
//! today, and states the absent capability by naming the TYPE that lacks it
//! rather than by inventing the method it will one day have. Nothing here
//! proposes a name.
//!
//! ## Current shapes, by home
//!
//! | Home | Compiling shape today | Caller identity | Endpoint shape |
//! | --- | --- | --- | --- |
//! | Fiber | `Fiber::eval` / `eval_mfa` / `eval_terms` | transient helper pid | UNRESOLVED |
//! | Async task | none on `AsyncCtx`; a captured `Node` | off-VM `Node` caller, then a transient helper pid | UNRESOLVED |
//! | OS thread | none on `ThreadCtx`; a captured `Node` | off-VM `Node` caller, then a transient helper pid | UNRESOLVED |
//! | Typed / raw service | none on the callback context; a captured `Node` | as above | UNRESOLVED |
//! | External Rust scope | does not exist | n/a | UNRESOLVED |
//! | Off-VM `Node` | `Node::eval*` | deliberately off-VM | RETAINED as an explicit isolated operation |
//!
//! Only the last row is settled: ADR 0045 keeps `Node` as the off-VM entry and
//! keeps explicit isolated eval on it. Every other row is a shape the
//! activation package (R8) chooses, and choosing it early here would bless a
//! name before the semantics exist.
//!
//! The load-bearing observation is the middle column. The fiber has SOME
//! process-owned apply verb; the async and thread homes have none at all, so
//! their only route into BEAM is a cloned `Node`, and a `Node` does not
//! identify a caller. That is the plan's `High` finding "Native process calls
//! and registry callbacks can lose caller identity through `Node`", and these
//! tests are its committed evidence.

#![cfg(feature = "beam")]

mod common;

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_term::{AtomIndex, Pid as DreamPid};
use erly_symbols::Atom;

const NODE: &str = "dream@127.0.0.1";
const EVAL_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn booted_vm() -> SchedulerRuntime {
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let bytes = dreamvm_test_fixtures::fixture_bytes("convergence_apply_identity");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse convergence fixture");
    let lowered: DreamModule = lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new())
        .expect("lower convergence fixture");
    sched.register_module(Arc::new(lowered));
    SchedulerRuntime::spawn(sched).expect("scheduler runtime starts")
}

/// The fiber home is the ONLY native process home with a process-owned apply
/// verb today. Its shape compiles; its semantics are a transient helper.
///
/// UNRESOLVED: whether the converged verb keeps this signature, gains a
/// process-context receiver, or is replaced by a generated import. This test
/// records the shape, not a choice.
#[test]
fn the_fiber_home_has_an_apply_verb_whose_target_is_not_the_fiber() {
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
        "the fiber's apply now runs as the fiber. Record the resolved shape in \
         this file's table and move the plan's cross-home acceptance row for \
         the fiber from `current` to `proof`."
    );
}

/// The async-task home has NO apply verb on its process context. The only
/// shape that compiles is capturing a `Node` and using its off-VM entry, which
/// is a deliberate off-VM operation rather than a call by this process.
///
/// UNRESOLVED: what an async process's own apply looks like. Naming one here
/// would bless a placeholder, so this test proves only that the compiling
/// route today goes through a value that does not identify the caller.
#[test]
fn the_async_home_must_borrow_an_off_vm_node_to_reach_beam() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let home_pid = ctx.self_pid();
            ctx.ready();
            // The shape: a captured Node, not the process context. `AsyncCtx`
            // has no apply of its own.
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
        "an async process's BEAM call now reports its own identity. Record the \
         resolved shape in this file's table and move the plan's cross-home \
         acceptance row for the async task."
    );
}

/// The OS-thread home is the same story with the blocking entry: no apply verb
/// on `ThreadCtx`, so the compiling route is a captured `Node`.
///
/// UNRESOLVED, for the same reason as the async home.
#[test]
fn the_thread_home_must_borrow_an_off_vm_node_to_reach_beam() {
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
        "a thread process's BEAM call now reports its own identity. Record the \
         resolved shape in this file's table and move the plan's cross-home \
         acceptance row for the OS thread."
    );
}

/// Every native home reaches BEAM through a route that mints a fresh process,
/// so no two homes' applies share an identity with each other or with their
/// callers.
///
/// This is the row that makes the three above more than a coincidence: it is
/// the structural consequence of one shared `spawn_apply_trampoline`, and it
/// is what the convergence has to remove. It is also the cheapest early
/// warning that a partial convergence landed for one home only.
#[test]
fn no_native_home_shares_an_apply_identity_with_its_caller_today() {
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
            "the {label} home now applies as itself; convergence has landed for \
             at least one home, so update this file's table and the plan's \
             cross-home acceptance matrix rather than leaving a partial state \
             unrecorded"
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
        "each home's apply admitted its own transient process today"
    );
}
