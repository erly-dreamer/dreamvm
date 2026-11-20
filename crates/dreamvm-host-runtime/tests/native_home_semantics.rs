//! Native homes and typed services share BEAM process semantics: a panic exits
//! only its own process with `{rust_panic, Message}`, `trap_exit` holds from the
//! first instruction, and a registered name is visible before the body runs.
//!
//! These run in both `beam` and Rust-only `native-processes` builds.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{
    CallError, Delivery, HandleCall, NoMessage, Node, ProcessHandle, ProcessSpec, ServiceContext,
    ServiceSpec, ShutdownOutcome, SpawnError, ThreadCtx, TypedCallReply, TypedGenServer, Vm,
    VmConfig, atom,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnDecoder,
};
use erly_symbols::{Atom, Pid, Ref};

const TIMEOUT: Duration = Duration::from_secs(5);

fn boot() -> Vm {
    Vm::start_blocking(VmConfig::new()).expect("VM boots")
}

/// The `{rust_panic, Message}` reason, as `(tag, message)`.
fn panic_reason(reason: &OwnedTerm) -> (Atom, String) {
    reason
        .decode::<(Atom, String)>()
        .unwrap_or_else(|e| panic!("{reason:?} is not {{rust_panic, Message}}: {e:?}"))
}

/// Exit reason of `target`. A watcher monitors it, then runs `trigger`; one
/// sender's signals arrive in order, so the monitor precedes the trigger.
fn exit_reason(
    node: &Node,
    target: &ProcessHandle,
    trigger: impl FnOnce(&mut ThreadCtx<'_, '_>, &Pid) + Send + 'static,
) -> OwnedTerm {
    let (tx, rx) = mpsc::channel();
    let pid = target.pid().clone();
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        let _monitor = ctx.monitor(&pid).expect("target is alive");
        ctx.ready();
        trigger(&mut ctx, &pid);
        while let Some(delivery) = ctx.recv::<OwnedTerm>() {
            if let Delivery::Down { reason, .. } = delivery {
                let _ = tx.send(reason);
                break;
            }
        }
        Ok(())
    }))
    .expect("watcher starts");
    rx.recv_timeout(TIMEOUT).expect("DOWN arrives")
}

/// Trigger: send `go` to the target.
fn send_go(ctx: &mut ThreadCtx<'_, '_>, pid: &Pid) {
    ctx.send(pid.clone(), atom("go")).expect("target is alive");
}

fn assert_rust_panic(reason: &OwnedTerm, message: &str) {
    assert_eq!(
        panic_reason(reason),
        (atom("rust_panic"), message.to_owned())
    );
}

/// The VM keeps scheduling after a contained panic.
fn assert_vm_serves(node: &Node) {
    let echo = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            Ok(())
        }))
        .expect("VM still spawns");
    let reason = exit_reason(node, &echo, send_go);
    assert_eq!(reason.as_atom(), Some(atom("normal")));
}

// ---------------------------------------------------------------------------
// Panic containment and one reason shape per home
// ---------------------------------------------------------------------------

struct Explode;

impl BeamEncode for Explode {
    fn encode_beam<S: TermSink>(
        &self,
        sink: &mut S,
    ) -> Result<dreamvm_core_word::RawWord, CoreEncodeError> {
        atom("explode").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Explode {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        match Atom::decode_beam(dec, word)? {
            name if name.as_str() == "explode" => Ok(Self),
            _ => Err(CoreDecodeError::WrongType {
                expected: "explode",
                actual: "atom",
            }),
        }
    }
}

impl Request for Explode {
    type Reply = Atom;
}

struct Fragile;

impl TypedGenServer for Fragile {
    type Calls = Explode;
    type Cast = NoMessage;
    type Info = Atom;

    fn handle_info(
        &mut self,
        _message: Atom,
        _context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        panic!("info callback panicked");
    }
}

impl HandleCall<Explode> for Fragile {
    fn handle_call(
        &mut self,
        _: Explode,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        panic!("call callback panicked");
    }
}

#[test]
fn typed_service_call_panic_exits_the_service_and_fails_the_caller() {
    let vm = boot();
    let node = vm.node();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(|| Fragile))
        .expect("service starts");
    let (call_tx, call_rx) = mpsc::channel();
    let reason = exit_reason(&node, &service, move |ctx, pid| {
        let _ = call_tx.send(ctx.call(pid.clone(), Explode, TIMEOUT));
    });
    match call_rx.recv_timeout(TIMEOUT).expect("call returns") {
        Err(CallError::ServerDown(down)) => assert_rust_panic(&down, "call callback panicked"),
        other => panic!("a panicking call fails its caller with the exit reason: {other:?}"),
    }
    assert_rust_panic(&reason, "call callback panicked");
    assert_vm_serves(&node);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn typed_service_info_panic_exits_with_rust_panic() {
    let vm = boot();
    let node = vm.node();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(|| Fragile))
        .expect("service starts");
    let reason = exit_reason(&node, &service, send_go);
    assert_rust_panic(&reason, "info callback panicked");
    assert_vm_serves(&node);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn async_thread_and_fiber_panics_share_one_reason_shape() {
    let vm = boot();
    let node = vm.node();
    let async_home = node
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>().await;
            panic!("async body panicked");
        }))
        .expect("async starts");
    let thread_home = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            panic!("thread body panicked");
        }))
        .expect("thread starts");
    let fiber_home = node
        .spawn_process_blocking(ProcessSpec::fiber(|fiber| {
            let _ = fiber.recv::<OwnedTerm>();
            panic!("fiber body panicked");
        }))
        .expect("fiber starts");
    for (home, message) in [
        (&async_home, "async body panicked"),
        (&thread_home, "thread body panicked"),
        (&fiber_home, "fiber body panicked"),
    ] {
        let reason = exit_reason(&node, home, send_go);
        assert_rust_panic(&reason, message);
    }
    assert_vm_serves(&node);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_linked_peer_observes_the_panic_reason() {
    let vm = boot();
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    let observer = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                if let Some(Delivery::Exit { reason, .. }) = ctx.recv::<OwnedTerm>() {
                    let _ = tx.send(reason);
                }
                Ok(())
            })
            .trap_exit(true),
        )
        .expect("observer starts");
    let fragile = node
        .spawn_process_blocking(
            ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                let _ = ctx.recv::<OwnedTerm>().await;
                panic!("linked panic");
            })
            .link_to_parent(observer.clone()),
        )
        .expect("linked async starts");
    fragile.send_blocking(atom("go")).expect("send");
    let reason = rx.recv_timeout(TIMEOUT).expect("observer traps the exit");
    assert_eq!(
        panic_reason(&reason),
        (atom("rust_panic"), "linked panic".to_owned())
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

// ---------------------------------------------------------------------------
// `ProcessSpec::trap_exit` on every home
// ---------------------------------------------------------------------------

/// Spawns `spec`, exits it with `boom` from outside, and returns what it trapped.
fn trapped_reason<H: dreamvm_host_runtime::ProcessHome>(
    node: &Node,
    spec: impl FnOnce(mpsc::Sender<Option<String>>) -> ProcessSpec<H>,
) -> Option<String> {
    let (tx, rx) = mpsc::channel();
    let handle = node.spawn_process_blocking(spec(tx)).expect("spawns");
    let reason = exit_reason(node, &handle, |ctx, pid| {
        ctx.exit(pid, atom("boom")).expect("exit signal is sent");
    });
    assert_eq!(
        reason.as_atom(),
        Some(atom("normal")),
        "a trapping process survives the exit signal"
    );
    rx.recv_timeout(TIMEOUT).expect("home reports")
}

#[test]
fn trap_exit_holds_for_async_thread_and_fiber_homes() {
    let vm = boot();
    let node = vm.node();
    let from_async = trapped_reason(&node, |tx| {
        ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            if let Some(Delivery::Exit { reason_atom, .. }) = ctx.recv::<OwnedTerm>().await {
                let _ = tx.send(reason_atom);
            }
            Ok(())
        })
        .trap_exit(true)
    });
    let from_thread = trapped_reason(&node, |tx| {
        ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            if let Some(Delivery::Exit { reason_atom, .. }) = ctx.recv::<OwnedTerm>() {
                let _ = tx.send(reason_atom);
            }
            Ok(())
        })
        .trap_exit(true)
    });
    let from_fiber = trapped_reason(&node, |tx| {
        ProcessSpec::fiber(move |fiber| {
            if let Delivery::Exit { reason_atom, .. } = fiber.recv::<OwnedTerm>() {
                let _ = tx.send(reason_atom);
            }
            Ok(())
        })
        .trap_exit(true)
    });
    for trapped in [from_async, from_thread, from_fiber] {
        assert_eq!(trapped.as_deref(), Some("boom"));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

// ---------------------------------------------------------------------------
// A registered name exists before the body runs
// ---------------------------------------------------------------------------

#[test]
fn registered_names_resolve_from_the_first_instruction() {
    let vm = boot();
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    let thread_tx = tx.clone();
    let thread_node = node.clone();
    let thread_home = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                let own = thread_node.whereis("named_thread").map(|h| h.pid().clone());
                let _ = thread_tx.send(own == Some(ctx.self_pid()));
                ctx.ready();
                Ok(())
            })
            .named("named_thread"),
        )
        .expect("thread starts");
    let async_node = node.clone();
    let async_home = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                let own = async_node.whereis("named_async").map(|h| h.pid().clone());
                let _ = tx.send(own == Some(ctx.self_pid()));
                ctx.ready();
                Ok(())
            })
            .named("named_async"),
        )
        .expect("async starts");
    assert_eq!(rx.recv_timeout(TIMEOUT), Ok(true));
    assert_eq!(rx.recv_timeout(TIMEOUT), Ok(true));
    drop((thread_home, async_home));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

// ---------------------------------------------------------------------------
// One timer argument order across homes
// ---------------------------------------------------------------------------

#[test]
fn fiber_timers_take_destination_message_then_delay() {
    let vm = boot();
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let me = fiber.self_pid();
        fiber
            .send_after(me.clone(), atom("bare"), Duration::from_millis(5))
            .expect("send_after arms");
        let timer = fiber
            .start_timer(me, atom("wrapped"), Duration::from_millis(10))
            .expect("start_timer arms");
        let bare = fiber.recv::<Atom>();
        let wrapped = fiber.recv::<(Atom, Ref, Atom)>();
        let _ = tx.send(match (bare, wrapped) {
            (Delivery::Info(bare), Delivery::Info((timeout, tref, msg))) => {
                Some((bare, timeout, tref == timer, msg))
            }
            _ => None,
        });
        Ok(())
    }))
    .expect("fiber starts");
    assert_eq!(
        rx.recv_timeout(TIMEOUT).expect("fiber reports"),
        Some((atom("bare"), atom("timeout"), true, atom("wrapped")))
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_panic_before_ready_fails_the_spawn_with_rust_panic() {
    let vm = boot();
    let node = vm.node();
    let failures = [
        node.spawn_process_blocking(ProcessSpec::async_task(|_ctx| async move {
            panic!("async init panicked")
        })),
        node.spawn_process_blocking(ProcessSpec::thread(|_ctx| panic!("thread init panicked"))),
        node.spawn_process_blocking(ProcessSpec::fiber(|_fiber| panic!("fiber init panicked"))),
    ];
    for failure in failures {
        match failure {
            Err(SpawnError::InitFailed { reason }) => {
                assert_eq!(reason.as_atom(), Some(atom("rust_panic")));
            }
            other => panic!(
                "expected InitFailed(rust_panic), got {:?}",
                other.map(|h| h.pid().clone())
            ),
        }
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
