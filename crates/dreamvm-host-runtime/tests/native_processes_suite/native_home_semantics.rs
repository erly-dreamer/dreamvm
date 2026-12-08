//! Native homes and typed services share BEAM process semantics: a panic exits
//! only its own process with `{rust_panic, Message}`, `trap_exit` holds from the
//! first instruction, and a registered name is visible before the body runs.
//!
//! These run in both `beam` and Rust-only `native-processes` builds.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{
    CallError, Delivery, HandleCall, NoMessage, Node, ProcessExit, ProcessHandle, ProcessSpec,
    ServiceContext, ServiceSpec, ShutdownOutcome, SpawnError, ThreadCtx, TypedCallReply,
    TypedGenServer, Vm, VmConfig, atom,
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
    let pid = target.pid();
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
    let reason = exit_reason(node, &service, move |ctx, pid| {
        let _ = call_tx.send(ctx.call(pid.clone(), Explode, TIMEOUT));
    });
    match call_rx.recv_timeout(TIMEOUT).expect("call returns") {
        Err(CallError::ServerDown(down)) => assert_rust_panic(&down, "call callback panicked"),
        other => panic!("a panicking call fails its caller with the exit reason: {other:?}"),
    }
    assert_rust_panic(&reason, "call callback panicked");
    assert_vm_serves(node);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn typed_service_info_panic_exits_with_rust_panic() {
    let vm = boot();
    let node = vm.node();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(|| Fragile))
        .expect("service starts");
    let reason = exit_reason(node, &service, send_go);
    assert_rust_panic(&reason, "info callback panicked");
    assert_vm_serves(node);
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
    #[cfg_attr(not(feature = "fiber"), allow(unused_mut))]
    let mut homes = vec![
        (async_home, "async body panicked"),
        (thread_home, "thread body panicked"),
    ];
    #[cfg(feature = "fiber")]
    homes.push((
        node.spawn_process_blocking(ProcessSpec::fiber(|fiber| {
            let _ = fiber.recv::<OwnedTerm>();
            panic!("fiber body panicked");
        }))
        .expect("fiber starts"),
        "fiber body panicked",
    ));
    for (home, message) in &homes {
        let reason = exit_reason(node, home, send_go);
        assert_rust_panic(&reason, message);
    }
    assert_vm_serves(node);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn shutdown_delivery_preserves_the_reason_in_each_home() {
    let vm = boot();
    let node = vm.node();
    let long_detail = "x".repeat(256);
    for detail in [
        None,
        Some("drain_timeout"),
        Some("shutdown"),
        Some(""),
        Some(&long_detail),
    ] {
        let exit = detail.map_or_else(ProcessExit::shutdown, ProcessExit::shutdown_with);
        let async_exit = exit.clone();
        let thread_exit = exit.clone();
        let async_home = node
            .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
                let _ = ctx.recv::<OwnedTerm>().await;
                Err(async_exit)
            }))
            .expect("async starts");
        let thread_home = node
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                let _ = ctx.recv::<OwnedTerm>();
                Err(thread_exit)
            }))
            .expect("thread starts");
        #[cfg_attr(not(feature = "fiber"), allow(unused_mut))]
        let mut homes = vec![async_home, thread_home];
        #[cfg(feature = "fiber")]
        homes.push(
            node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let _ = fiber.recv::<OwnedTerm>();
                Err(exit)
            }))
            .expect("fiber starts"),
        );
        for home in &homes {
            let reason = exit_reason(node, home, send_go);
            match detail {
                None => assert_eq!(reason.as_atom(), Some(atom("shutdown"))),
                Some(detail) if detail == long_detail => assert_eq!(
                    reason
                        .decode::<(Atom, String)>()
                        .expect("shutdown binary detail"),
                    (atom("shutdown"), long_detail.clone()),
                ),
                Some(detail) => assert_eq!(
                    reason
                        .decode::<(Atom, Atom)>()
                        .expect("shutdown atom detail"),
                    (atom("shutdown"), atom(detail)),
                ),
            }
        }
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn shutdown_during_init_preserves_the_detail_in_each_home() {
    let vm = boot();
    let node = vm.node();
    let async_home = node.spawn_process_blocking(ProcessSpec::async_task(|_| async {
        Err(ProcessExit::shutdown_with("drain_timeout"))
    }));
    let thread_home = node.spawn_process_blocking(ProcessSpec::thread(|_| {
        Err(ProcessExit::shutdown_with("drain_timeout"))
    }));
    #[cfg_attr(not(feature = "fiber"), allow(unused_mut))]
    let mut results = vec![async_home, thread_home];
    #[cfg(feature = "fiber")]
    results.push(node.spawn_process_blocking(ProcessSpec::fiber(|_| {
        Err(ProcessExit::shutdown_with("drain_timeout"))
    })));
    for result in results {
        let Err(SpawnError::InitFailed { reason }) = result else {
            panic!("expected init failure, got {result:?}");
        };
        assert_eq!(
            reason
                .decode::<(Atom, Atom)>()
                .expect("structured init reason"),
            (atom("shutdown"), atom("drain_timeout")),
        );
    }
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
    let from_async = trapped_reason(node, |tx| {
        ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            if let Some(Delivery::Exit { reason_atom, .. }) = ctx.recv::<OwnedTerm>().await {
                let _ = tx.send(reason_atom);
            }
            Ok(())
        })
        .trap_exit(true)
    });
    let from_thread = trapped_reason(node, |tx| {
        ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            if let Some(Delivery::Exit { reason_atom, .. }) = ctx.recv::<OwnedTerm>() {
                let _ = tx.send(reason_atom);
            }
            Ok(())
        })
        .trap_exit(true)
    });
    #[cfg_attr(not(feature = "fiber"), allow(unused_mut))]
    let mut trapped_by_home = vec![from_async, from_thread];
    #[cfg(feature = "fiber")]
    trapped_by_home.push(trapped_reason(node, |tx| {
        ProcessSpec::fiber(move |fiber| {
            if let Delivery::Exit { reason_atom, .. } = fiber.recv::<OwnedTerm>() {
                let _ = tx.send(reason_atom);
            }
            Ok(())
        })
        .trap_exit(true)
    }));
    for trapped in trapped_by_home {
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
                let own = thread_node.whereis("named_thread").map(|h| h.pid());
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
                let own = async_node.whereis("named_async").map(|h| h.pid());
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

#[cfg(feature = "fiber")]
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
    #[cfg_attr(not(feature = "fiber"), allow(unused_mut))]
    let mut failures = vec![
        node.spawn_process_blocking(ProcessSpec::async_task(|_ctx| async move {
            panic!("async init panicked")
        })),
        node.spawn_process_blocking(ProcessSpec::thread(|_ctx| panic!("thread init panicked"))),
    ];
    #[cfg(feature = "fiber")]
    failures.push(
        node.spawn_process_blocking(ProcessSpec::fiber(|_fiber| panic!("fiber init panicked"))),
    );
    for failure in failures {
        match failure {
            Err(SpawnError::InitFailed { reason }) => {
                assert_eq!(reason.as_atom(), Some(atom("rust_panic")));
            }
            other => panic!(
                "expected InitFailed(rust_panic), got {:?}",
                other.map(|h| h.pid())
            ),
        }
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

// ---------------------------------------------------------------------------
// A pid sent from any home decodes as a pid in every other home
// ---------------------------------------------------------------------------

/// Spawns one echo home.
type SpawnEcho = Box<dyn FnOnce(&Node) -> ProcessHandle>;

/// Answers `{From, Text}` by sending `Text` back to the pid `From`.
fn echo_specs() -> Vec<(&'static str, SpawnEcho)> {
    #[cfg_attr(not(feature = "fiber"), allow(unused_mut))]
    let mut specs: Vec<(&'static str, SpawnEcho)> = vec![
        (
            "thread",
            Box::new(|node: &Node| {
                node.spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
                    ctx.ready();
                    while let Some(delivery) = ctx.recv::<(Pid, String)>() {
                        if let Delivery::Info((from, text)) = delivery {
                            let _ = ctx.send(from, text);
                        }
                    }
                    Ok(())
                }))
                .expect("thread echo")
            }),
        ),
        (
            "async",
            Box::new(|node: &Node| {
                node.spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
                    ctx.ready();
                    while let Some(delivery) = ctx.recv::<(Pid, String)>().await {
                        if let Delivery::Info((from, text)) = delivery {
                            let _ = ctx.send(from, text);
                        }
                    }
                    Ok(())
                }))
                .expect("async echo")
            }),
        ),
    ];
    #[cfg(feature = "fiber")]
    specs.push((
        "fiber",
        Box::new(|node: &Node| {
            node.spawn_process_blocking(ProcessSpec::fiber(|fiber| {
                loop {
                    if let Delivery::Info((from, text)) = fiber.recv::<(Pid, String)>() {
                        let _ = fiber.send(from, text);
                    }
                }
            }))
            .expect("fiber echo")
        }),
    ));
    specs
}

/// Sends `{self(), Text}` to each echo from a `kind` home; returns the echoes
/// whose answer came back.
fn ping_from(node: &Node, kind: &str, echoes: Vec<Pid>) -> Vec<bool> {
    let wait = Duration::from_secs(2);
    let (tx, rx) = mpsc::channel();
    match kind {
        "thread" => {
            node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                let answers = echoes
                    .iter()
                    .map(|echo| {
                        ctx.send(echo.clone(), (ctx.self_pid(), "ping".to_owned()))
                            .expect("send");
                        matches!(ctx.recv_timeout::<String>(wait), Ok(Delivery::Info(t)) if t == "ping")
                    })
                    .collect::<Vec<_>>();
                let _ = tx.send(answers);
                Ok(())
            }))
            .expect("thread pinger");
        }
        "async" => {
            node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                let mut answers = Vec::new();
                for echo in &echoes {
                    ctx.send(echo.clone(), (ctx.self_pid(), "ping".to_owned()))
                        .expect("send");
                    answers.push(matches!(
                        ctx.recv_timeout::<String>(wait).await,
                        Ok(Delivery::Info(t)) if t == "ping"
                    ));
                }
                let _ = tx.send(answers);
                Ok(())
            }))
            .expect("async pinger");
        }
        #[cfg(feature = "fiber")]
        "fiber" => {
            node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let mut answers = Vec::new();
                for echo in &echoes {
                    let me = fiber.self_pid();
                    fiber
                        .send(echo.clone(), (me, "ping".to_owned()))
                        .expect("send");
                    answers.push(matches!(
                        fiber.recv_timeout::<String>(wait),
                        Ok(Delivery::Info(t)) if t == "ping"
                    ));
                }
                let _ = tx.send(answers);
                Ok(())
            }))
            .expect("fiber pinger");
        }
        "with_process" => {
            let caller = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("caller runtime");
            let answers = caller
                .block_on(node.with_process(async |ctx| {
                    let mut answers = Vec::new();
                    for echo in &echoes {
                        let me = ctx.self_pid();
                        ctx.send(echo.clone(), (me, "ping".to_owned()))
                            .expect("send");
                        answers.push(matches!(
                            ctx.recv_timeout::<String>(wait).await,
                            Ok(Delivery::Info(t)) if t == "ping"
                        ));
                    }
                    answers
                }))
                .expect("borrowed process");
            let _ = tx.send(answers);
        }
        other => unreachable!("{other}"),
    }
    rx.recv_timeout(Duration::from_secs(10))
        .expect("pinger reports")
}

#[test]
fn a_pid_sent_from_any_home_decodes_as_a_pid_in_every_home() {
    let vm = boot();
    let node = vm.node();
    let (names, echoes): (Vec<_>, Vec<_>) = echo_specs()
        .into_iter()
        .map(|(name, spawn)| (name, spawn(node).pid()))
        .unzip();
    let mut failures = Vec::new();
    // The echoes and the senders are the same homes, plus a borrowed process.
    for sender in names.iter().copied().chain(["with_process"]) {
        for (echo, answered) in names.iter().zip(ping_from(node, sender, echoes.clone())) {
            if !answered {
                failures.push(format!("{sender} -> {echo}"));
            }
        }
    }
    assert!(failures.is_empty(), "pid did not round-trip: {failures:?}");
}

// ---------------------------------------------------------------------------
// Handle equality includes the VM
// ---------------------------------------------------------------------------

#[test]
// Hash and equality read only the VM pointer and pid, never the handle's
// interior-mutable VM state.
#[allow(clippy::mutable_key_type)]
fn handles_compare_by_vm_and_pid() {
    let first = boot();
    let second = boot();
    let idle = |node: &Node| {
        node.spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            Ok(())
        }))
        .expect("idle process")
    };
    let a = idle(first.node());
    let b = idle(second.node());
    assert_eq!(a, a.clone());
    assert_eq!(first.node(), &first.node().clone());
    assert_ne!(first.node(), second.node());
    // The two VMs may hand out the same pid value; the handles still differ.
    assert_ne!(a, b);
    let set: std::collections::HashSet<ProcessHandle> = [a.clone(), a.clone(), b.clone()].into();
    assert_eq!(set.len(), 2);
    for handle in [a, b] {
        handle.send_blocking(atom("stop")).expect("send");
    }
}

// ---------------------------------------------------------------------------
// Fiber errors carry exact reasons, as CallError and EvalError do
// ---------------------------------------------------------------------------

#[cfg(feature = "fiber")]
#[test]
fn fiber_calls_report_server_down_with_the_exit_reason() {
    let vm = boot();
    let node = vm.node();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(|| Fragile))
        .expect("service starts");
    let (tx, rx) = mpsc::channel();
    let target = service.pid();
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let crashed = fiber.call(target.clone(), Explode, TIMEOUT);
        let gone = fiber.call(target, Explode, TIMEOUT);
        let _ = tx.send((crashed, gone));
        Ok(())
    }))
    .expect("fiber starts");
    let (crashed, gone) = rx.recv_timeout(TIMEOUT).expect("fiber reports");
    match crashed {
        Err(dreamvm_host_runtime::FiberCallError::ServerDown(reason)) => {
            assert_rust_panic(&reason, "call callback panicked");
        }
        other => panic!("expected ServerDown, got {other:?}"),
    }
    match gone {
        Err(dreamvm_host_runtime::FiberCallError::ServerDown(reason)) => {
            assert_eq!(reason.as_atom(), Some(atom("noproc")));
        }
        other => panic!("expected ServerDown(noproc), got {other:?}"),
    }
}

#[cfg(feature = "beam-std")]
#[test]
fn fiber_apply_errors_carry_the_reason_and_reject_invalid_names() {
    use dreamvm_host_runtime::FiberApplyError;
    use dreamvm_nif::ExceptionClass;

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(
                dreamvm_test_support::fixtures::fixture_bytes("typed_stop_contract").to_vec(),
            ),
    )
    .expect("VM boots with OTP on the code path");
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        // Monitoring an unregistered name raises `error:badarg`.
        let caught = fiber.apply_caught::<_, OwnedTerm>(
            "typed_stop_contract",
            "stop_order",
            &[atom("nobody")],
        );
        let long = "m".repeat(300);
        let bad_module = fiber.apply_caught::<Atom, OwnedTerm>(&long, "f", &[]);
        let bad_function = fiber.apply_caught::<Atom, OwnedTerm>("erlang", &long, &[]);
        let _ = tx.send((caught, bad_module, bad_function));
        Ok(())
    }))
    .expect("fiber starts");
    let (caught, bad_module, bad_function) = rx.recv_timeout(TIMEOUT).expect("fiber reports");
    match caught {
        Err(FiberApplyError::Caught { class, reason, .. }) => {
            assert_eq!(class, ExceptionClass::Error);
            assert_eq!(reason.as_atom(), Some(atom("badarg")));
        }
        other => panic!("expected Caught, got {other:?}"),
    }
    assert!(matches!(
        bad_module,
        Err(FiberApplyError::InvalidModuleName { .. })
    ));
    assert!(matches!(
        bad_function,
        Err(FiberApplyError::InvalidFunctionName { .. })
    ));
}

// ---------------------------------------------------------------------------
// Typed services monitor like the other contexts
// ---------------------------------------------------------------------------

/// `{watch, Pid}` monitors `Pid`; `{unwatch, Pid}` demonitors it.
struct Watch {
    keep: bool,
    pid: Pid,
}

impl BeamEncode for Watch {
    fn encode_beam<S: TermSink>(
        &self,
        sink: &mut S,
    ) -> Result<dreamvm_core_word::RawWord, CoreEncodeError> {
        let tag = atom(if self.keep { "watch" } else { "unwatch" });
        (tag, self.pid.clone()).encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Watch {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let (tag, pid) = <(Atom, Pid)>::decode_beam(dec, word)?;
        Ok(Self {
            keep: tag.as_str() == "watch",
            pid,
        })
    }
}

/// Reports each `DOWN` it receives with whether its reference was the one
/// `monitor` returned.
struct Watcher {
    monitors: Vec<dreamvm_host_runtime::ProcessMonitor>,
    downs: mpsc::Sender<(Pid, bool, OwnedTerm)>,
    handled: mpsc::Sender<()>,
}

impl TypedGenServer for Watcher {
    type Calls = NoMessage;
    type Cast = Watch;
    type Info = (Atom, Ref, Atom, Pid, OwnedTerm);

    fn handle_cast(
        &mut self,
        watch: Watch,
        context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        if watch.keep {
            self.monitors
                .push(context.monitor(&watch.pid).expect("monitor"));
        } else if let Some(at) = self.monitors.iter().position(|m| m.target() == &watch.pid) {
            context
                .demonitor(&self.monitors.remove(at))
                .expect("demonitor");
        }
        let _ = self.handled.send(());
        dreamvm_host_runtime::TypedAction::Continue
    }

    fn handle_info(
        &mut self,
        (_down, reference, _process, pid, reason): (Atom, Ref, Atom, Pid, OwnedTerm),
        _context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        let known = self.monitors.iter().any(|m| m.reference() == &reference);
        let _ = self.downs.send((pid, known, reason));
        dreamvm_host_runtime::TypedAction::Continue
    }
}

#[test]
fn typed_services_monitor_and_demonitor() {
    let vm = boot();
    let node = vm.node();
    let idle = || {
        node.spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            Ok(())
        }))
        .expect("idle process")
    };
    let (tx, rx) = mpsc::channel();
    let (handled_tx, handled) = mpsc::channel();
    let watcher = node
        .spawn_service_blocking(ServiceSpec::typed(move || Watcher {
            monitors: Vec::new(),
            downs: tx.clone(),
            handled: handled_tx.clone(),
        }))
        .expect("watcher starts");
    let watched = idle();
    let dropped = idle();
    for (keep, target) in [(true, &watched), (true, &dropped), (false, &dropped)] {
        watcher
            .cast_blocking(Watch {
                keep,
                pid: target.pid(),
            })
            .expect("cast");
        handled.recv_timeout(TIMEOUT).expect("cast handled");
    }
    // `dropped` was demonitored before it stops; only `watched` reports.
    dropped.send_blocking(atom("stop")).expect("send");
    watched.send_blocking(atom("stop")).expect("send");
    let (pid, known, reason) = rx.recv_timeout(TIMEOUT).expect("DOWN");
    assert_eq!((pid, known), (watched.pid(), true));
    assert_eq!(reason.as_atom(), Some(atom("normal")));
    // A gone target answers at once with `noproc`.
    watcher
        .cast_blocking(Watch {
            keep: true,
            pid: watched.pid(),
        })
        .expect("cast");
    let (pid, known, reason) = rx.recv_timeout(TIMEOUT).expect("noproc DOWN");
    assert_eq!((pid, known), (watched.pid(), true));
    assert_eq!(reason.as_atom(), Some(atom("noproc")));
    assert!(
        rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "no DOWN for a demonitor"
    );
}

// ---------------------------------------------------------------------------
// Typed receive timeouts, as gen_server's `{reply, Reply, State, Timeout}`
// ---------------------------------------------------------------------------

/// Reply `armed`, then time out after this many milliseconds.
struct ArmFor(i64);

impl BeamEncode for ArmFor {
    fn encode_beam<S: TermSink>(
        &self,
        sink: &mut S,
    ) -> Result<dreamvm_core_word::RawWord, CoreEncodeError> {
        self.0.encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for ArmFor {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        i64::decode_beam(dec, word).map(Self)
    }
}

impl Request for ArmFor {
    type Reply = Atom;
}

/// Reports `timeout` and each cast over a channel; a cast re-arms a 20 ms
/// timeout when it is `rearm`.
struct Patient {
    events: mpsc::Sender<Atom>,
}

impl TypedGenServer for Patient {
    type Calls = ArmFor;
    type Cast = Atom;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        cast: Atom,
        _context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        let rearm = cast.as_str() == "rearm";
        let _ = self.events.send(cast);
        if rearm {
            dreamvm_host_runtime::TypedAction::Timeout {
                after: Duration::from_millis(20),
            }
        } else {
            dreamvm_host_runtime::TypedAction::Continue
        }
    }

    fn handle_timeout(
        &mut self,
        _context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        let _ = self.events.send(atom("timeout"));
        dreamvm_host_runtime::TypedAction::Continue
    }
}

impl HandleCall<ArmFor> for Patient {
    fn handle_call(
        &mut self,
        arm: ArmFor,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        TypedCallReply::ReplyTimeout {
            reply: atom("armed"),
            after: Duration::from_millis(u64::try_from(arm.0).expect("positive")),
        }
    }
}

#[test]
fn typed_receive_timeouts_fire_unless_a_message_arrives() {
    let vm = boot();
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(move || Patient { events: tx.clone() }))
        .expect("service starts");
    let next = || rx.recv_timeout(TIMEOUT).expect("event").as_str().to_owned();

    // No message within 20 ms: the timeout fires once.
    assert_eq!(
        service.call_blocking(ArmFor(20), TIMEOUT).expect("call"),
        atom("armed")
    );
    assert_eq!(next(), "timeout");

    // A message within the window cancels it.
    assert_eq!(
        service.call_blocking(ArmFor(300), TIMEOUT).expect("call"),
        atom("armed")
    );
    service.cast_blocking(atom("poke")).expect("cast");
    assert_eq!(next(), "poke");
    assert!(
        rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "a message cancels the timeout"
    );

    // A cast can arm one too.
    service.cast_blocking(atom("rearm")).expect("cast");
    assert_eq!(next(), "rearm");
    assert_eq!(next(), "timeout");
}

// ---------------------------------------------------------------------------
// Node and pg events arrive typed; anything else stays Foreign
// ---------------------------------------------------------------------------

#[test]
fn node_and_pg_events_classify_into_typed_deliveries() {
    use dreamvm_host_runtime::{NodeDownReason, NodeInfo, NodeType};
    use std::collections::BTreeMap;

    let vm = boot();
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    let receiver = node
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            // `String` matches none of these, so they reach classification.
            while let Some(delivery) = ctx.recv::<String>() {
                let _ = tx.send(delivery);
            }
            Ok(())
        }))
        .expect("receiver");
    let next = || rx.recv_timeout(TIMEOUT).expect("delivery");

    receiver
        .send_blocking((atom("nodeup"), atom("a@host")))
        .expect("send");
    match next() {
        Delivery::NodeUp { node, info } => {
            assert_eq!(node.as_atom(), &atom("a@host"));
            assert_eq!(info, NodeInfo::default());
        }
        other => panic!("expected NodeUp, got {other:?}"),
    }

    let info: BTreeMap<Atom, OwnedTerm> = [
        (atom("connection_id"), OwnedTerm::from_i64(7)),
        (atom("node_type"), OwnedTerm::from_atom(atom("visible"))),
        (
            atom("nodedown_reason"),
            OwnedTerm::from_atom(atom("net_tick_timeout")),
        ),
    ]
    .into();
    receiver
        .send_blocking((atom("nodedown"), atom("b@host"), info))
        .expect("send");
    match next() {
        Delivery::NodeDown { node, info, reason } => {
            assert_eq!(node.as_atom(), &atom("b@host"));
            assert_eq!(
                info,
                NodeInfo {
                    connection_id: Some(7),
                    node_type: Some(NodeType::Visible),
                }
            );
            assert!(matches!(reason, Some(NodeDownReason::NetTickTimeout)));
        }
        other => panic!("expected NodeDown, got {other:?}"),
    }

    let listed = vec![
        (atom("connection_id"), OwnedTerm::from_i64(9)),
        (atom("node_type"), OwnedTerm::from_atom(atom("hidden"))),
    ];
    receiver
        .send_blocking((atom("nodeup"), atom("c@host"), listed))
        .expect("send");
    match next() {
        Delivery::NodeUp { info, .. } => assert_eq!(
            info,
            NodeInfo {
                connection_id: Some(9),
                node_type: Some(NodeType::Hidden),
            }
        ),
        other => panic!("expected NodeUp, got {other:?}"),
    }

    let monitor = node.make_ref().expect("reference");
    let member = receiver.pid();
    receiver
        .send_blocking((
            monitor.clone(),
            atom("join"),
            atom("workers"),
            vec![member.clone()],
        ))
        .expect("send");
    match next() {
        Delivery::PgJoin {
            monitor: got,
            group,
            pids,
        } => {
            assert_eq!(got, monitor);
            assert_eq!(group.as_atom(), Some(atom("workers")));
            assert_eq!(pids, vec![member]);
        }
        other => panic!("expected PgJoin, got {other:?}"),
    }

    // Not a node name: an ordinary foreign message, as before.
    receiver
        .send_blocking((atom("nodeup"), 42_i64))
        .expect("send");
    assert!(matches!(next(), Delivery::Foreign(_)));
    receiver.send_blocking("stop".to_owned()).expect("send");
}

// ---------------------------------------------------------------------------
// Fibers send exit signals with any reason term
// ---------------------------------------------------------------------------

#[cfg(feature = "fiber")]
#[test]
fn a_fiber_exits_a_process_with_a_term_reason() {
    let vm = boot();
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    let trapping = node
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
        .expect("trapping process");
    let target = trapping.pid();
    let (done_tx, done_rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let reason = OwnedTerm::encode(&(atom("shutdown"), 42_i64)).expect("reason");
        let _ = done_tx.send(fiber.exit(&target, reason));
        Ok(())
    }))
    .expect("fiber");
    done_rx
        .recv_timeout(TIMEOUT)
        .expect("fiber reports")
        .expect("exit signal sent");
    let reason = rx.recv_timeout(TIMEOUT).expect("trapped exit");
    assert_eq!(
        reason.decode::<(Atom, i64)>().expect("{shutdown, 42}"),
        (atom("shutdown"), 42)
    );
}

#[test]
#[allow(clippy::mutable_key_type)]
fn node_destinations_compare_by_what_they_name() {
    use dreamvm_host_runtime::NodeDest;
    let global = |name: &str| NodeDest::global(OwnedTerm::from_atom(atom(name)));
    assert_eq!(global("db"), global("db"));
    assert_ne!(global("db"), global("cache"));
    let tuple_name = OwnedTerm::encode(&(atom("db"), 1_i64)).expect("name");
    assert_eq!(
        NodeDest::via(atom("registry"), tuple_name.clone()),
        NodeDest::via(atom("registry"), tuple_name)
    );
    assert_ne!(NodeDest::local_name(atom("db")), global("db"));
    let set: std::collections::HashSet<NodeDest> =
        [global("db"), global("db"), NodeDest::local_name(atom("db"))].into();
    assert_eq!(set.len(), 2);
}

// ---------------------------------------------------------------------------
// A spawn-time link exists before the child runs, as with spawn_link
// ---------------------------------------------------------------------------

#[test]
fn a_child_that_exits_at_once_still_signals_its_link_parent() {
    let vm = boot();
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    let parent = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                while let Some(delivery) = ctx.recv::<OwnedTerm>() {
                    if let Delivery::Exit { pid, .. } = delivery {
                        let _ = tx.send(pid);
                    }
                }
                Ok(())
            })
            .trap_exit(true),
        )
        .expect("trapping parent");
    for _ in 0..20 {
        let (pid_tx, pid_rx) = mpsc::channel();
        let _ = node.spawn_process_blocking(
            ProcessSpec::thread(move |ctx| {
                let _ = pid_tx.send(ctx.self_pid());
                Err(dreamvm_host_runtime::ProcessExit::stop("early"))
            })
            .link_to_parent(parent.clone()),
        );
        let child = pid_rx.recv_timeout(TIMEOUT).expect("child ran");
        assert_eq!(
            rx.recv_timeout(TIMEOUT),
            Ok(child),
            "the parent sees the exit"
        );
    }
}

// ---------------------------------------------------------------------------
// A call from another node's pid is answered without keeping its heap word
// ---------------------------------------------------------------------------

#[test]
fn a_typed_call_from_a_remote_caller_drops_its_reply_and_the_service_continues() {
    let vm = boot();
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(move || Patient { events: tx.clone() }))
        .expect("service starts");
    // `{'$gen_call', {RemotePid, Tag}, Request}` as a distributed caller sends it.
    let remote = Pid::new(atom("elsewhere@host"), 7, 0, 3);
    let tag = node.make_ref().expect("reference");
    service
        .send_blocking((atom("$gen_call"), (remote, tag), 50_i64))
        .expect("send");
    // The service handled it: its receive timeout fires, and a local call works.
    assert_eq!(
        rx.recv_timeout(TIMEOUT).expect("timeout").as_str(),
        "timeout"
    );
    assert_eq!(
        service
            .call_blocking(ArmFor(1_000), TIMEOUT)
            .expect("local call"),
        atom("armed")
    );
}

// ---------------------------------------------------------------------------
// Fibers have the async and thread contexts' effect surface
// ---------------------------------------------------------------------------

#[cfg(feature = "fiber")]
#[test]
fn fibers_link_monitor_and_time_like_the_other_contexts() {
    use dreamvm_host_runtime::ProcessEffectError;

    let vm = boot();
    let node = vm.node();
    let gone = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            Ok(())
        }))
        .expect("short-lived process");
    let gone_pid = gone.pid();
    let watched = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            Ok(())
        }))
        .expect("watched process");
    let watched_pid = watched.pid();
    // A timer reference from a VM with another node name.
    let other = Vm::start_blocking(VmConfig::new().node_name("other@127.0.0.1")).expect("VM boots");
    let foreign_timer = other.node().make_ref().expect("another VM's reference");
    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        // Wait until the short-lived process is gone.
        let probe = fiber.monitor(&gone_pid).expect("monitor");
        let _ = fiber.recv::<OwnedTerm>();
        fiber.demonitor(&probe).expect("demonitor");
        let dead_link = fiber.link(&gone_pid);
        let monitor = fiber.monitor(&watched_pid).expect("monitor");
        fiber.send(watched_pid.clone(), atom("stop")).expect("send");
        let down = match fiber.recv::<OwnedTerm>() {
            Delivery::Down {
                mref, reason_atom, ..
            } => Some((mref == *monitor.reference(), reason_atom)),
            _ => None,
        };
        let me = fiber.self_pid();
        let timer = fiber
            .send_after(me, atom("later"), Duration::from_secs(60))
            .expect("send_after");
        let left = fiber.cancel_timer(&timer).expect("cancel_timer");
        let foreign = fiber.read_timer(&foreign_timer);
        let _ = tx.send((dead_link, down, left.is_some(), foreign));
        Ok(())
    }))
    .expect("fiber starts");
    let (dead_link, down, cancelled, foreign) = rx.recv_timeout(TIMEOUT).expect("fiber reports");
    assert!(
        matches!(dead_link, Err(ProcessEffectError::NoProcess { .. })),
        "{dead_link:?}"
    );
    assert_eq!(down, Some((true, Some("normal".to_owned()))));
    assert!(cancelled, "a pending timer cancels with time left");
    assert!(
        matches!(foreign, Err(ProcessEffectError::ForeignTimer(_))),
        "{foreign:?}"
    );
}

/// A `DOWN` still in flight when an active monitor is removed never arrives, as
/// OTP drops a `DOWN` signal whose monitor has left the observer's table. The
/// observer monitors, kills, and demonitors in one turn, so the victim's `DOWN`
/// is sent after the demonitor is recorded and before it reaches the victim.
#[test]
fn a_down_in_flight_at_demonitor_never_arrives() {
    let vm = boot();
    let node = vm.node();
    let victim = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            Ok(())
        }))
        .expect("victim starts");
    let victim_pid = victim.pid();
    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        ctx.ready();
        let monitor = ctx.monitor(&victim_pid).expect("monitor");
        ctx.exit(&victim_pid, atom("kill")).expect("exit");
        ctx.demonitor(&monitor).expect("demonitor");
        let me = ctx.self_pid();
        ctx.send(me, atom("marker")).expect("send to self");
        let first = ctx.recv::<Atom>().await;
        let later = ctx.recv_timeout::<Atom>(Duration::from_millis(300)).await;
        let _ = tx.send((
            matches!(first, Some(Delivery::Info(m)) if m == atom("marker")),
            later.is_err(),
        ));
        Ok(())
    }))
    .expect("observer starts");
    let (marker_first, nothing_after) = rx.recv_timeout(TIMEOUT).expect("observer reports");
    assert!(marker_first, "the marker arrives, not a DOWN");
    assert!(nothing_after, "no DOWN follows a demonitor");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A fiber that monitors, kills, and demonitors in one turn receives its
/// self-sent marker first, and no `DOWN` follows the demonitor.
#[cfg(feature = "fiber")]
#[test]
fn a_fiber_never_receives_a_down_after_demonitor() {
    let vm = boot();
    let node = vm.node();
    let victim = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            Ok(())
        }))
        .expect("victim starts");
    let victim_pid = victim.pid();
    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let monitor = fiber.monitor(&victim_pid).expect("monitor");
        fiber.exit(&victim_pid, atom("kill")).expect("exit");
        fiber.demonitor(&monitor).expect("demonitor");
        let me = fiber.self_pid();
        fiber.send(me, atom("marker")).expect("send to self");
        let first = fiber.recv::<Atom>();
        let later = fiber.recv_timeout::<Atom>(Duration::from_millis(300));
        let _ = tx.send((
            matches!(first, Delivery::Info(m) if m == atom("marker")),
            later.is_err(),
        ));
        Ok(())
    }))
    .expect("fiber starts");
    let (marker_first, nothing_after) = rx.recv_timeout(TIMEOUT).expect("fiber reports");
    assert!(marker_first, "the marker arrives, not a DOWN");
    assert!(nothing_after, "no DOWN follows a demonitor");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Monitors, kills, and demonitors its victim in one callback, then reports
/// every `DOWN` it receives.
struct InFlightWatcher {
    victim: ProcessHandle,
    downs: mpsc::Sender<OwnedTerm>,
    handled: mpsc::Sender<()>,
}

impl TypedGenServer for InFlightWatcher {
    type Calls = NoMessage;
    type Cast = Atom;
    type Info = (Atom, Ref, Atom, Pid, OwnedTerm);

    fn handle_cast(
        &mut self,
        _go: Atom,
        context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        let monitor = context.monitor(&self.victim.pid()).expect("monitor");
        assert!(self.victim.exit("kill"), "the victim is alive");
        context.demonitor(&monitor).expect("demonitor");
        let _ = self.handled.send(());
        dreamvm_host_runtime::TypedAction::Continue
    }

    fn handle_info(
        &mut self,
        (_down, _reference, _process, _pid, reason): (Atom, Ref, Atom, Pid, OwnedTerm),
        _context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        let _ = self.downs.send(reason);
        dreamvm_host_runtime::TypedAction::Continue
    }
}

/// A typed service's demonitor drops a `DOWN` it has not yet delivered, as
/// the other contexts' does.
#[test]
fn a_typed_service_never_receives_a_down_after_demonitor() {
    let vm = boot();
    let node = vm.node();
    let victim = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            Ok(())
        }))
        .expect("victim starts");
    let (tx, rx) = mpsc::channel();
    let (handled_tx, handled) = mpsc::channel();
    let watcher = node
        .spawn_service_blocking(ServiceSpec::typed(move || InFlightWatcher {
            victim: victim.clone(),
            downs: tx.clone(),
            handled: handled_tx.clone(),
        }))
        .expect("watcher starts");
    watcher.cast_blocking(atom("go")).expect("cast");
    handled.recv_timeout(TIMEOUT).expect("cast handled");
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "no DOWN follows a demonitor"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
