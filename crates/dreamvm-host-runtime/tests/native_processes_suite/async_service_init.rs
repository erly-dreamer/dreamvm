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
            if let Some(release) = release.lock().unwrap().take() {
                let _ = release.send(());
            }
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
            let released = released.lock().unwrap().take();
            Box::pin(async move {
                if let Some(released) = released {
                    let _ = released.await;
                }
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
