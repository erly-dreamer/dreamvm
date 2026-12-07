//! A `typed_async` service's init runs without blocking a scheduler, inside the
//! VM's Tokio context, even when a supervisor starts it on its own shard.

use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    Child, HandleCall, NoMessage, ServiceContext, ServiceSpec, ShutdownOutcome, SupervisorSpec,
    TypedCallReply, TypedGenServer, Vm, VmConfig, atom,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TermSink, TurnDecoder,
};
use erly_symbols::Atom;

struct Ping;

impl BeamEncode for Ping {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("ping").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Ping {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        Atom::decode_beam(dec, word).map(|_| Self)
    }
}

impl Request for Ping {
    type Reply = Atom;
}

/// Ready only after an awaited Tokio timer.
struct Warmed;

impl TypedGenServer for Warmed {
    type Calls = Ping;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ping> for Warmed {
    fn handle_call(&mut self, _: Ping, _: &mut ServiceContext<'_>) -> TypedCallReply<Atom, Self> {
        TypedCallReply::Reply(atom("warm"))
    }
}

fn warmed_spec() -> ServiceSpec {
    ServiceSpec::typed_async(|_ctx| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Warmed
        })
    })
}

#[test]
fn a_supervisor_on_one_scheduler_starts_an_async_init_service() {
    let vm = Vm::start_blocking(VmConfig::new().schedulers(1)).expect("VM boots");
    let node = vm.node();
    let _sup = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .child(Child::service(
                    atom("first"),
                    warmed_spec().named("warm_first"),
                ))
                .child(Child::service(
                    atom("second"),
                    warmed_spec().named("warm_second"),
                )),
        )
        .expect("both async inits finish");
    for name in ["warm_first", "warm_second"] {
        let reply = node
            .call_blocking(atom(name), Ping, Duration::from_secs(5))
            .expect("the service answers");
        assert_eq!(reply, atom("warm"));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_host_thread_starts_an_async_init_service() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let handle = vm
        .node()
        .spawn_service_blocking(warmed_spec())
        .expect("the async init finishes");
    let reply = vm
        .node()
        .call_blocking(&handle, Ping, Duration::from_secs(5))
        .expect("the service answers");
    assert_eq!(reply, atom("warm"));
    drop(handle);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn the_init_awaits_a_process_on_the_same_scheduler() {
    use std::sync::{Arc, Mutex};
    // With one scheduler, the sibling that releases the init can only run if
    // the init's wait leaves that scheduler free.
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let release = Arc::new(Mutex::new(Some(release)));
    let released = Arc::new(Mutex::new(Some(released)));
    let vm = Vm::start_blocking(VmConfig::new().schedulers(1)).expect("VM boots");
    let releaser = Child::process(atom("releaser"), move || {
        let release = Arc::clone(&release);
        dreamvm_host_runtime::ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            ctx.sleep(Duration::from_millis(20)).await;
            let release = release.lock().unwrap().take().expect("one releaser");
            release.send(()).expect("the init is waiting");
            while ctx
                .recv::<dreamvm_nif::core_codec::OwnedTerm>()
                .await
                .is_some()
            {}
            Ok(())
        })
    });
    let waiting = ServiceSpec::typed_async_with_init_timeout(
        move |_ctx| {
            let released = released.lock().unwrap().take().expect("one init");
            Box::pin(async move {
                released.await.expect("the sibling releases the init");
                Warmed
            })
        },
        Duration::from_secs(3),
    )
    .named("released_service");
    let _sup = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .child(releaser)
                .child(Child::service(atom("waiting"), waiting)),
        )
        .expect("the init finishes once its sibling runs");
    let reply = vm
        .node()
        .call_blocking(atom("released_service"), Ping, Duration::from_secs(5))
        .expect("the service answers");
    assert_eq!(reply, atom("warm"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A service with an asynchronous call handler whose `trap_exit` panics.
struct PanickingTrap;

impl TypedGenServer for PanickingTrap {
    type Calls = dreamvm_host_runtime::async_calls!(Ping);
    type Cast = NoMessage;
    type Info = NoMessage;

    fn trap_exit() -> bool {
        panic!("trap_exit panicked");
    }
}

impl dreamvm_host_runtime::AsyncHandleCall<Ping> for PanickingTrap {
    async fn handle_call(
        &mut self,
        _: Ping,
        _: &mut dreamvm_host_runtime::SerializedServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        TypedCallReply::Reply(atom("pong"))
    }
}

/// A start that panics in a service callback reports the panic and leaves
/// the reserved name free for the next start.
#[test]
fn a_panicking_service_start_releases_its_name() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let started = node.spawn_service_blocking(ServiceSpec::typed(|| PanickingTrap).named("trap"));
    assert!(
        matches!(
            started,
            Err(dreamvm_host_runtime::SpawnError::FactoryPanicked { .. })
        ),
        "the start reports the panic"
    );
    assert!(node.whereis("trap").is_none());
    let handle = node
        .spawn_service_blocking(warmed_spec().named("trap"))
        .expect("the name is free again");
    drop(handle);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Answers each call and asks to wait for the next message with no
/// practical receive timeout.
struct WaitsForever;

impl TypedGenServer for WaitsForever {
    type Calls = dreamvm_host_runtime::async_calls!(Ping);
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl dreamvm_host_runtime::AsyncHandleCall<Ping> for WaitsForever {
    async fn handle_call(
        &mut self,
        _: Ping,
        _: &mut dreamvm_host_runtime::SerializedServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        TypedCallReply::ReplyTimeout {
            reply: atom("pong"),
            after: Duration::MAX,
        }
    }
}

/// A receive timeout too long for the clock waits indefinitely instead of
/// failing the service.
#[test]
fn a_serialized_service_accepts_an_unbounded_receive_timeout() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let service = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| WaitsForever))
        .expect("service starts");
    for _ in 0..2 {
        let reply = vm
            .node()
            .call_blocking(&service, Ping, Duration::from_secs(5))
            .expect("the service answers");
        assert_eq!(reply, atom("pong"));
    }
    drop(service);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// The init deadline of an async service counts the factory's own
/// synchronous work, not only the future it returns.
#[test]
fn an_async_init_deadline_counts_the_factorys_synchronous_work() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    // The returned future is ready at once, so only a deadline checked after
    // the initializer returns catches the slow factory.
    let slow = ServiceSpec::typed_async_with_init_timeout(
        |_ctx| {
            std::thread::sleep(Duration::from_millis(300));
            Box::pin(async { Warmed })
        },
        Duration::from_millis(100),
    );
    let started = vm.node().spawn_service_blocking(slow);
    assert!(
        matches!(
            started,
            Err(dreamvm_host_runtime::SpawnError::InitTimeout { .. })
        ),
        "the 300 ms factory exceeds the 100 ms deadline"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A panic payload whose destructor panics too.
struct PanicsWhenDropped;

impl Drop for PanicsWhenDropped {
    fn drop(&mut self) {
        panic!("the panic payload's destructor panicked");
    }
}

/// A service factory's panic is reported as `FactoryPanicked` even when its
/// payload panics as it is dropped.
#[test]
fn a_factory_panic_with_a_panicking_payload_is_reported() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let started = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| -> Warmed {
            std::panic::panic_any(PanicsWhenDropped)
        }));
    assert!(
        matches!(
            started,
            Err(dreamvm_host_runtime::SpawnError::FactoryPanicked { .. })
        ),
        "the spawn reports the panic"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Two supervisors on one scheduler start children from clones of one async
/// specification. The shared initializer is locked only while it runs, so
/// the second supervisor never blocks the scheduler the first one's
/// initializer needs.
#[test]
fn two_supervisors_on_one_scheduler_share_an_async_service_spec() {
    let vm = Vm::start_blocking(VmConfig::new().schedulers(1)).expect("VM boots");
    let spec = warmed_spec();
    let (done, finished) = std::sync::mpsc::channel();
    for n in 0..2 {
        let node = vm.node().clone();
        let spec = spec.clone();
        let done = done.clone();
        std::thread::spawn(move || {
            let started = node.spawn_supervisor_blocking(SupervisorSpec::new().child(
                Child::service(atom("shared"), spec.named(format!("shared_{n}"))),
            ));
            let _ = done.send(started.map(|_| ()));
        });
    }
    for _ in 0..2 {
        finished
            .recv_timeout(Duration::from_secs(10))
            .expect("both supervisors finish starting")
            .expect("the supervisor starts");
    }
    for n in 0..2 {
        let reply = vm
            .node()
            .call_blocking(atom(&format!("shared_{n}")), Ping, Duration::from_secs(5))
            .expect("the service answers");
        assert_eq!(reply, atom("warm"));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Asks the watcher to monitor, kill and demonitor its victim in one callback.
struct Go;

impl BeamEncode for Go {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("go").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Go {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        match Atom::decode_beam(dec, word) {
            Ok(a) if a.as_str() == "go" => Ok(Self),
            _ => Err(CoreDecodeError::WrongType {
                expected: "go",
                actual: "term",
            }),
        }
    }
}

impl Request for Go {
    type Reply = Atom;
}

/// Asks how many `DOWN`-like messages the watcher received.
struct Received;

impl BeamEncode for Received {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("received").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Received {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        match Atom::decode_beam(dec, word) {
            Ok(a) if a.as_str() == "received" => Ok(Self),
            _ => Err(CoreDecodeError::WrongType {
                expected: "received",
                actual: "term",
            }),
        }
    }
}

impl Request for Received {
    /// The plain `{'DOWN', Ref}` messages and the real `DOWN` notifications.
    type Reply = (i64, i64);
}

/// A serialized service that counts the messages it receives: plain
/// `{'DOWN', Ref}` tuples apart from complete `DOWN` notifications.
struct DownWatcher {
    victim: dreamvm_host_runtime::ProcessHandle,
    plain: i64,
    downs: i64,
}

impl TypedGenServer for DownWatcher {
    type Calls = dreamvm_host_runtime::async_calls!(Go, Received);
    type Cast = NoMessage;
    type Info = dreamvm_nif::core_codec::OwnedTerm;

    fn handle_info(
        &mut self,
        info: Self::Info,
        _: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        if info.to_string().contains(",process,") {
            self.downs += 1;
        } else {
            self.plain += 1;
        }
        dreamvm_host_runtime::TypedAction::Continue
    }
}

impl dreamvm_host_runtime::AsyncHandleCall<Go> for DownWatcher {
    async fn handle_call(
        &mut self,
        _: Go,
        cx: &mut dreamvm_host_runtime::SerializedServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        let monitor = cx.monitor(&self.victim.pid()).expect("monitor");
        // Queue the plain two-element tuple ahead of the kill so it reaches
        // the mailbox before the real 5-tuple DOWN while the marker is live.
        cx.send_self((atom("DOWN"), monitor.reference().clone()))
            .expect("self send");
        assert!(self.victim.exit("kill"), "the victim is alive");
        cx.demonitor(&monitor).expect("demonitor");
        TypedCallReply::Reply(atom("ok"))
    }
}

impl dreamvm_host_runtime::AsyncHandleCall<Received> for DownWatcher {
    async fn handle_call(
        &mut self,
        _: Received,
        _: &mut dreamvm_host_runtime::SerializedServiceContext<'_>,
    ) -> TypedCallReply<(i64, i64), Self> {
        TypedCallReply::Reply((self.plain, self.downs))
    }
}

/// A serialized service never receives the `DOWN` of a monitor it removed
/// while the monitored process was exiting, as a stepped service does not, but
/// it still receives a plain `{'DOWN', Ref}` message naming that monitor.
/// Only the complete five-element notification spends the suppression.
#[test]
fn a_serialized_service_never_receives_a_down_after_demonitor() {
    let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
    let node = vm.node();
    let victim = node
        .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<dreamvm_nif::core_codec::OwnedTerm>();
            Ok(())
        }))
        .expect("victim starts");
    let watcher = node
        .spawn_service_blocking(ServiceSpec::typed(move || DownWatcher {
            victim: victim.clone(),
            plain: 0,
            downs: 0,
        }))
        .expect("watcher starts");
    let timeout = Duration::from_secs(5);
    assert_eq!(
        node.call_blocking(&watcher, Go, timeout).expect("go"),
        atom("ok")
    );
    std::thread::sleep(Duration::from_millis(300));
    let (plain, downs) = node
        .call_blocking(&watcher, Received, timeout)
        .expect("received");
    assert_eq!(plain, 1, "the plain two-element message is delivered");
    assert_eq!(downs, 0, "no DOWN follows a demonitor");
    drop(watcher);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
