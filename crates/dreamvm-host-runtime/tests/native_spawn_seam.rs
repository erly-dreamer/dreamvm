//! End-to-end coverage for BEAM-to-Rust native child spawning.
//!
//! A child type is registered at link time, found through the type-erased
//! `NativeSpawner` hook, created on the scheduler, and returned as a registered,
//! linked, callable pid.
//!
//! These tests use a real scheduler, process table, inventory registry, native
//! host, and `$gen_call` round trip.
//!
//! The shipped-binary assembly path is covered separately because the stock
//! binary intentionally registers no application-native child types.

#![cfg(feature = "beam")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    NativeFiber, NoMessage, SchedulerRuntime, TypedAction, TypedGenServer, install_native_spawner,
    register_native_fiber, register_native_gen_server, register_native_typed_gen_server,
};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_mailbox::RecvResult;
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{Decode, Encode, OwnedTerm, Resource, resource};
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, OffHeapTerm, ReprView, Term as DreamTerm};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

fn empty_init() -> OffHeapTerm {
    OffHeapTerm::detach(&DreamTerm::nil())
}

/// The native service a third-party crate would ship: an echo server that
/// answers `ping` with `pong`. Registered as a spawnable child type below.
struct Planner;

impl GenServer for Planner {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        let reply_term = match &envelope.request {
            EtfTerm::Atom(a) if a.as_str() == "ping" => EtfTerm::Atom(atom("pong")),
            _ => EtfTerm::Atom(atom("bad_request")),
        };
        CallReply::Reply { reply_term, state }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

// The one line a native crate writes to make its service spawnable from BEAM.
// No first-party VM source is edited; the registration is collected at link time.
register_native_gen_server!(planner, Planner);

struct TypedPlanner;

impl TypedGenServer for TypedPlanner {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: dreamvm_nif::TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

fn typed_planner(value: i64) -> Result<TypedPlanner, (Atom, i64)> {
    if value < 0 {
        Err((atom("rejected"), value))
    } else {
        Ok(TypedPlanner)
    }
}

register_native_typed_gen_server!(typed_planner, TypedPlanner, typed_planner);

#[resource(name = "native_init_contract_probe")]
struct NativeInitProbe {
    value: i64,
}

struct ResourcePlanner;

impl TypedGenServer for ResourcePlanner {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: dreamvm_nif::TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

fn resource_planner(resource: Resource<NativeInitProbe>) -> Result<ResourcePlanner, Atom> {
    resource
        .with_value_mut(|probe| probe.value += 1)
        .map_err(|_| atom("closed_resource"))?;
    Ok(ResourcePlanner)
}

register_native_typed_gen_server!(resource_planner, ResourcePlanner, resource_planner);

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn load_fixture(sched: &mut Scheduler, name: &str) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .expect("fixture parses");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("fixture lowers");
    sched.register_module(Arc::new(module));
}

fn whereis(sched: &Scheduler, name: &str) -> Option<ErlPid> {
    match sched
        .process_table()
        .whereis_name(&AtomIndex::pack(atom(name), 0, 0))
    {
        Some(RegName::Pid(p)) => Some(p),
        _ => None,
    }
}

/// Drive the scheduler until `f` answers, or give up. `run_one` is what drains
/// the `SpawnChildRequest` queue at its slot boundary, so this is the pump the
/// whole seam turns on.
fn pump_until<T>(
    sched: &mut Scheduler,
    tries: usize,
    mut f: impl FnMut(&mut Scheduler) -> Option<T>,
) -> Option<T> {
    for _ in 0..tries {
        let _ = sched.run_one();
        if let Some(v) = f(sched) {
            return Some(v);
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    None
}

fn pump_spawn_reply(
    sched: &mut Scheduler,
    mut reply: tokio::sync::oneshot::Receiver<dreamvm_bif_traits::NativeSpawnReply>,
) -> dreamvm_bif_traits::NativeSpawnReply {
    pump_until(sched, 400, |_sched| match reply.try_recv() {
        Ok(reply) => Some(reply),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => None,
        Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
            panic!("the native spawn reply channel closed")
        }
    })
    .expect("native spawn must resolve")
}

#[test]
fn typed_native_start_decodes_input_and_preserves_failure_terms() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    install_native_spawner(&mut sched, rt.handle());
    let spawner = Arc::clone(
        sched
            .process_table()
            .native_spawner()
            .expect("the native spawner is installed"),
    );
    let caller = sched.process_table_mut().spawn(SpawnOpts::default());

    let valid = spawner
        .request_spawn(
            "typed_planner",
            OffHeapTerm::detach(&DreamTerm::int(7)),
            Some(atom("typed_planner_valid")),
            caller.clone(),
        )
        .expect("registered typed service issues a request");
    let pid = pump_spawn_reply(&mut sched, valid).expect("valid typed init starts a child");
    assert_eq!(whereis(&sched, "typed_planner_valid"), Some(pid));

    let decode_failure = spawner
        .request_spawn(
            "typed_planner",
            OffHeapTerm::detach(&DreamTerm::atom(atom("bad"))),
            Some(atom("typed_planner_bad_decode")),
            caller.clone(),
        )
        .expect("registered typed service issues a request");
    let decode_reason = pump_spawn_reply(&mut sched, decode_failure)
        .expect_err("an atom cannot initialize an i64 constructor");
    let expected_decode_reason = DreamTerm::tuple(vec![
        DreamTerm::atom(atom("native_init_decode_error")),
        DreamTerm::atom(atom("undefined")),
        DreamTerm::tuple(vec![
            DreamTerm::atom(atom("wrong_type")),
            DreamTerm::binary(b"integer".to_vec()),
            DreamTerm::binary(b"atom \"bad\"".to_vec()),
        ]),
    ]);
    assert_eq!(decode_reason.as_term(), &expected_decode_reason);
    assert!(whereis(&sched, "typed_planner_bad_decode").is_none());

    let constructor_failure = spawner
        .request_spawn(
            "typed_planner",
            OffHeapTerm::detach(&DreamTerm::int(-4)),
            Some(atom("typed_planner_rejected")),
            caller,
        )
        .expect("registered typed service issues a request");
    let constructor_reason = pump_spawn_reply(&mut sched, constructor_failure)
        .expect_err("the constructor rejects negative values");
    assert_eq!(
        constructor_reason.as_term(),
        &DreamTerm::tuple2(DreamTerm::atom(atom("rejected")), DreamTerm::int(-4))
    );
    assert!(whereis(&sched, "typed_planner_rejected").is_none());
}

#[test]
fn typed_native_start_preserves_a_public_non_etf_resource() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    install_native_spawner(&mut sched, rt.handle());
    let spawner = Arc::clone(
        sched
            .process_table()
            .native_spawner()
            .expect("the native spawner is installed"),
    );
    let caller = sched.process_table_mut().spawn(SpawnOpts::default());

    let resource = Resource::new(NativeInitProbe { value: 41 });
    let init = OwnedTerm::encode(&resource);
    assert!(
        init.borrow().raw().is_resource(),
        "the control value must be a public opaque resource"
    );
    assert!(
        dreamvm_etf::dream_to_etf_unindexed(init.borrow().raw()).is_err(),
        "a passing test must not be explainable by an ETF-compatible value"
    );

    let reply = spawner
        .request_spawn(
            "resource_planner",
            init.into_off_heap(),
            Some(atom("resource_planner")),
            caller,
        )
        .expect("the registered typed resource service issues a request");
    pump_spawn_reply(&mut sched, reply).expect("the resource initializes the service");

    assert_eq!(
        resource
            .with_value(|probe| probe.value)
            .expect("the original resource remains live"),
        42,
        "the constructor received the same allocation, not a copied value"
    );
}

#[test]
fn real_beam_calls_spawn_native_and_observes_exact_typed_failures() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    install_native_spawner(&mut sched, rt.handle());
    load_fixture(&mut sched, "native_spawn_contract");

    let vm = SchedulerRuntime::spawn_with_handle(sched, rt.handle().clone());
    let result: OwnedTerm = vm
        .node()
        .eval_blocking(
            "native_spawn_contract",
            "run",
            &[] as &[i64],
            std::time::Duration::from_secs(2),
        )
        .expect("the real BEAM fixture completes through both spawn BIF arities");

    let error = |reason| DreamTerm::tuple2(DreamTerm::atom(atom("error")), reason);
    let expected = DreamTerm::tuple(vec![
        DreamTerm::atom(atom("true")),
        error(DreamTerm::tuple2(
            DreamTerm::atom(atom("rejected")),
            DreamTerm::int(-4),
        )),
        DreamTerm::atom(atom("undefined")),
        error(DreamTerm::tuple(vec![
            DreamTerm::atom(atom("native_init_decode_error")),
            DreamTerm::atom(atom("undefined")),
            DreamTerm::tuple(vec![
                DreamTerm::atom(atom("wrong_type")),
                DreamTerm::binary(b"integer".to_vec()),
                DreamTerm::binary(b"atom \"bad\"".to_vec()),
            ]),
        ])),
        DreamTerm::atom(atom("undefined")),
    ]);
    assert_eq!(result.borrow().raw(), &expected);
}

/// The full seam: register -> install -> request -> drain -> live linked pid ->
/// answer a `$gen_call`.
#[test]
fn spawn_native_seam_starts_a_registered_linked_callable_rust_gen_server() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // What the daemon does at boot.
    install_native_spawner(&mut sched, rt.handle());

    // What the BIF does: reach the seam through the erased hook on ProcessTable.
    let spawner = Arc::clone(
        sched
            .process_table()
            .native_spawner()
            .expect("install_native_spawner must install the hook the BIF reads through"),
    );

    assert!(
        spawner.types().iter().any(|t| t == "planner"),
        "register_native_gen_server! must publish the type at link time; got {:?}",
        spawner.types()
    );

    // An unknown type never reaches the scheduler -- it fails at the registry,
    // naming what IS registered (the diagnostic a typo'd child spec needs).
    match spawner.request_spawn(
        "nope",
        empty_init(),
        None,
        sched.process_table_mut().spawn(SpawnOpts::default()),
    ) {
        Err(dreamvm_bif_traits::NativeSpawnError::UnknownType { requested, known }) => {
            assert_eq!(requested, "nope");
            assert!(known.iter().any(|t| t == "planner"));
        }
        other => panic!("an unregistered type must fail at the registry, got {other:?}"),
    }

    // The caller a supervisor would be: the child links to it.
    let caller = sched.process_table_mut().spawn(SpawnOpts::default());

    let rx = spawner
        .request_spawn(
            "planner",
            empty_init(),
            Some(atom("planner")),
            caller.clone(),
        )
        .expect("a registered type issues a request");

    // The factory runs at the scheduler's next slot boundary, NOT here: this is
    // the whole reason the BIF traps instead of blocking.
    let pid = pump_until(&mut sched, 400, |s| whereis(s, "planner"))
        .expect("the drained factory must spawn and register the child");

    // The reply reached the channel the BIF would have trapped over.
    let replied = rt
        .block_on(async { tokio::time::timeout(std::time::Duration::from_secs(5), rx).await })
        .expect("the reply must arrive")
        .expect("the oneshot must not be dropped")
        .expect("the child must start");
    assert_eq!(replied, pid, "the seam hands back the pid it registered");

    // start_link semantics: the link is established INSIDE the factory, so it
    // holds whether or not the caller ever sees the reply.
    assert!(
        sched
            .process_table()
            .get(&caller)
            .expect("caller alive")
            .rare_opt()
            .is_some_and(|r| r.links.contains(&pid)),
        "spawn_native is start_link-shaped: the child must be linked to its caller"
    );

    // And it is a real, live Rust gen_server: a `$gen_call` gets a real answer.
    let client = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .get_mut(&client)
        .expect("client alive")
        .status = ProcessStatus::Waiting;
    let mref = ErlRef::new(atom(NODE), 0, &[7, 0, 0]).expect("ref");

    let envelope = DreamTerm::tuple(vec![
        DreamTerm::atom(atom("$gen_call")),
        DreamTerm::tuple(vec![
            DreamTerm::pid(dreamvm_term::Pid::new(client.clone())),
            DreamTerm::reference(dreamvm_term::Ref::new(mref.clone())),
        ]),
        DreamTerm::atom(atom("ping")),
    ]);
    assert!(
        sched.process_table_mut().send(&pid, envelope),
        "the service takes a gen_call"
    );

    let reply = pump_until(&mut sched, 400, |s| {
        let proc = s
            .process_table_mut()
            .get_mut(&client)
            .expect("client alive");
        match proc.inbox.try_receive(|t| {
            matches!(t.view(), ReprView::Tuple(p) if p.len() == 2
                && matches!(p[0].view(), ReprView::Ref(r) if r.inner() == &mref))
        }) {
            RecvResult::Consumed(msg) => {
                let ReprView::Tuple(pair) = msg.view() else {
                    unreachable!("matched a 2-tuple")
                };
                Some(pair[1].clone())
            }
            _ => None,
        }
    })
    .expect("the spawned service must answer the gen_call");

    assert_eq!(
        reply,
        DreamTerm::atom(atom("pong")),
        "the Rust gen_server spawned through the daemon seam answers real calls"
    );

    drop(rt);
}

#[test]
fn dropping_the_native_spawn_reply_reaps_the_unclaimed_child() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    install_native_spawner(&mut sched, rt.handle());
    let spawner = Arc::clone(
        sched
            .process_table()
            .native_spawner()
            .expect("the hook the BIF reads through"),
    );
    let caller = sched.process_table_mut().spawn(SpawnOpts::default());
    let reply = spawner
        .request_spawn(
            "planner",
            empty_init(),
            Some(atom("abandoned_planner")),
            caller,
        )
        .expect("a registered type issues a request");

    // A caller that exits while its BIF is trapped drops this receiver. The
    // bridge must retain cleanup ownership until it has delivered the pid.
    drop(reply);
    let mut observed_child = false;
    let mut reaped = false;
    for _ in 0..400 {
        let _ = sched.run_one();
        match whereis(&sched, "abandoned_planner") {
            Some(_) => observed_child = true,
            None if observed_child => {
                reaped = true;
                break;
            }
            None => {}
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(observed_child, "the scheduler must have created the child");
    assert!(reaped, "an undelivered native spawn must reap its child");

    drop(rt);
}

// ===========================================================================
// The FIBER arm of the same seam (v0.8 E5, acceptance element 8).
//
// `register_native_fiber!` publishes a Home-2 coroutine into the SAME registry
// the gen_server arm uses, so `dreamvm:spawn_native` reaches both. The tier is
// experimental and element 8 does not gate, but the registration + spawn arm is
// ordinary machinery and is tested like it.
// ===========================================================================

/// A fiber that answers `ping` with `pong` from a straight-line receive loop --
/// deliberately the same behaviour as `Planner` above, so the test proves the
/// TIER is different while the observable is identical (which is the point of the
/// element: from BEAM, you cannot tell).
struct Pinger;

impl NativeFiber for Pinger {
    fn run(
        fib: &mut dreamvm_host_runtime::Fiber<'_>,
        _node: dreamvm_host_runtime::Node,
        _init_args: EtfTerm,
    ) -> Result<(), dreamvm_process::ExitReason> {
        loop {
            if let Delivery::Call { msg: _, from } = fib.recv::<PingCall>() {
                let _ = fib.reply(from, PingReply::Pong);
            }
        }
    }
}

/// `ping` -> `pong`, through the codec. A unit VARIANT encodes as a bare atom, so
/// the wire shape is the identical `$gen_call` the gen_server arm answers.
#[derive(Encode, Decode, Request, Clone)]
#[reply(PingReply)]
enum PingCall {
    Ping,
}

#[derive(Encode, Decode, Clone)]
enum PingReply {
    Pong,
}

register_native_fiber!(pinger, Pinger);

/// A fiber whose body fails before its first receive/init acknowledgement.
struct InitFailingFiber;

impl NativeFiber for InitFailingFiber {
    fn run(
        _fib: &mut dreamvm_host_runtime::Fiber<'_>,
        _node: dreamvm_host_runtime::Node,
        _init_args: EtfTerm,
    ) -> Result<(), dreamvm_process::ExitReason> {
        Err(dreamvm_process::ExitReason::Abnormal(DreamTerm::atom(
            atom("fiber_init_failed"),
        )))
    }
}

register_native_fiber!(init_failing_fiber, InitFailingFiber);

#[test]
fn spawn_native_fiber_waits_for_the_body_init_acknowledgement() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    install_native_spawner(&mut sched, rt.handle());
    let spawner = Arc::clone(
        sched
            .process_table()
            .native_spawner()
            .expect("the hook the BIF reads through"),
    );
    let caller = sched.process_table_mut().spawn(SpawnOpts::default());
    let mut rx = spawner
        .request_spawn(
            "init_failing_fiber",
            empty_init(),
            Some(atom("init_failing_fiber")),
            caller.clone(),
        )
        .expect("a registered fiber type issues a request");

    let reply = pump_until(&mut sched, 400, |_sched| match rx.try_recv() {
        Ok(reply) => Some(reply),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => None,
        Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
            panic!("the spawn reply channel closed")
        }
    })
    .expect("the spawn reply must arrive after the body runs");

    let reason = reply.expect_err("a pre-ack body failure is a start failure, not a live pid");
    assert_eq!(
        reason.as_term(),
        &DreamTerm::atom(atom("fiber_init_failed"))
    );
    assert!(
        whereis(&sched, "init_failing_fiber").is_none(),
        "the failed fiber must not remain registered"
    );
    assert!(
        sched.process_table().is_alive(&caller),
        "a pre-ack failure must not become a linked post-start crash"
    );
    drop(rt);
}

#[test]
fn boot_deferred_fiber_uses_the_explicit_early_ack_exception() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    sched.set_defer_fiber_polls(true);
    install_native_spawner(&mut sched, rt.handle());
    let spawner = Arc::clone(
        sched
            .process_table()
            .native_spawner()
            .expect("the hook the BIF reads through"),
    );
    let caller = sched.process_table_mut().spawn(SpawnOpts::default());
    let mut rx = spawner
        .request_spawn(
            "init_failing_fiber",
            empty_init(),
            Some(atom("boot_deferred_fiber")),
            caller.clone(),
        )
        .expect("a registered fiber type issues a request");

    let pid = pump_until(&mut sched, 400, |_sched| match rx.try_recv() {
        Ok(reply) => Some(reply.expect("deferred boot acknowledges the installed child")),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => None,
        Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
            panic!("the spawn reply channel closed")
        }
    })
    .expect("the boot-deferred spawn must not wait for an illegal first poll");

    assert!(sched.process_table().is_alive(&pid));
    assert!(
        sched
            .process_table()
            .get(&caller)
            .expect("caller alive")
            .rare_opt()
            .is_some_and(|rare| rare.links.contains(&pid)),
        "the early boot acknowledgement is still start_link-shaped"
    );
    drop(rt);
}

/// The fiber arm end to end: link-time registration -> the erased hook -> the C1
/// seam -> a registered, LINKED, callable pid whose body is a coroutine.
#[test]
fn spawn_native_seam_starts_a_registered_linked_callable_rust_fiber() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    install_native_spawner(&mut sched, rt.handle());

    let spawner = Arc::clone(
        sched
            .process_table()
            .native_spawner()
            .expect("the hook the BIF reads through"),
    );
    assert!(
        spawner.types().iter().any(|t| t == "pinger"),
        "register_native_fiber! must publish the fiber type into the SAME link-time \
         registry the gen_server arm uses -- that shared registry is what makes \
         dreamvm:spawn_native tier-agnostic. got {:?}",
        spawner.types()
    );

    let caller = sched.process_table_mut().spawn(SpawnOpts::default());
    let mut rx = spawner
        .request_spawn("pinger", empty_init(), Some(atom("pinger")), caller.clone())
        .expect("a registered fiber type issues a request");

    let pid = pump_until(&mut sched, 400, |s| whereis(s, "pinger"))
        .expect("the drained factory must spawn and register the fiber");

    let replied = pump_until(&mut sched, 400, |_sched| match rx.try_recv() {
        Ok(reply) => Some(reply.expect("the fiber must start")),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => None,
        Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
            panic!("the spawn reply channel closed")
        }
    })
    .expect("the init acknowledgement and scheduler-side link must complete");
    assert_eq!(replied, pid, "the seam hands back the pid it registered");

    // The VM knows it is a FIBER, not a host-runtime task. This flag is what
    // `dreamvm:native_info` types the process from, so it is the load-bearing
    // difference between this test and the gen_server one above.
    assert!(
        sched
            .process_table()
            .get(&pid)
            .expect("fiber alive")
            .flags
            .is_fiber,
        "the spawned process must be on the FIBER tier -- otherwise element 8 is just \
         a second gen_server wearing the word `fiber`"
    );

    // start_link semantics: the C1 seam links the child to its caller inside the
    // factory, the same for both tiers.
    assert!(
        sched
            .process_table()
            .get(&caller)
            .expect("caller alive")
            .rare_opt()
            .is_some_and(|r| r.links.contains(&pid)),
        "the fiber must be linked to its caller, exactly as the gen_server arm is"
    );

    // ...and it answers a real `$gen_call` from its straight-line receive loop.
    let client = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .get_mut(&client)
        .expect("client alive")
        .status = ProcessStatus::Waiting;
    let mref = ErlRef::new(atom(NODE), 0, &[9, 0, 0]).expect("ref");
    let envelope = DreamTerm::tuple(vec![
        DreamTerm::atom(atom("$gen_call")),
        DreamTerm::tuple(vec![
            DreamTerm::pid(dreamvm_term::Pid::new(client.clone())),
            DreamTerm::reference(dreamvm_term::Ref::new(mref.clone())),
        ]),
        DreamTerm::atom(atom("ping")),
    ]);
    assert!(
        sched.process_table_mut().deliver_routed(&pid, envelope),
        "the fiber takes a gen_call"
    );

    let reply = pump_until(&mut sched, 400, |s| {
        let proc = s
            .process_table_mut()
            .get_mut(&client)
            .expect("client alive");
        match proc.inbox.try_receive(|t| {
            matches!(t.view(), ReprView::Tuple(p) if p.len() == 2
                && matches!(p[0].view(), ReprView::Ref(r) if r.inner() == &mref))
        }) {
            RecvResult::Consumed(msg) => {
                let ReprView::Tuple(pair) = msg.view() else {
                    unreachable!("matched a 2-tuple")
                };
                Some(pair[1].clone())
            }
            _ => None,
        }
    })
    .expect("the spawned fiber must answer the gen_call from its receive loop");

    assert_eq!(
        reply,
        DreamTerm::atom(atom("pong")),
        "a fiber spawned through the daemon seam answers a $gen_call exactly as the \
         gen_server tier does -- the caller cannot tell them apart"
    );

    drop(rt);
}
