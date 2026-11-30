//! Typed service callbacks queue messages, timers, and monitors, and a
//! `typed_async` initializer can call another service.

use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    HandleCall, ProcessMonitor, ServiceContext, ServiceSpec, ShutdownOutcome, TypedAction,
    TypedCallReply, TypedGenServer, Vm, VmConfig, atom,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnDecoder,
};
use erly_symbols::{Atom, Pid, Ref};

/// `log`: the atoms this service has seen, oldest first.
struct Log;

impl BeamEncode for Log {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("log").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Log {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        Atom::decode_beam(dec, word).map(|_| Self)
    }
}

impl Request for Log {
    type Reply = Vec<Atom>;
}

struct Recorder {
    seen: Vec<Atom>,
    /// The monitor of the gone process, once requested.
    watched: Option<ProcessMonitor>,
}

impl TypedGenServer for Recorder {
    type Calls = Log;
    type Cast = OwnedTerm;
    type Info = OwnedTerm;

    fn handle_cast(&mut self, msg: OwnedTerm, ctx: &mut ServiceContext<'_>) -> TypedAction<Self> {
        // Resources this service creates are owned by this very process.
        let me = ctx.self_pid();
        assert_eq!(
            Some(ctx.resource_owner().pid().raw()),
            RawWord::local_pid_from_numbers(me.id(), me.serial())
        );
        if let Ok((_, gone)) = msg.decode::<(Atom, erly_symbols::Pid)>() {
            // A gone pid yields an immediate noproc DOWN.
            self.watched = Some(ctx.monitor(&gone).expect("monitor"));
        } else if msg.as_atom() == Some(atom("echo")) {
            ctx.send_self(atom("echoed")).expect("send_self");
        } else if msg.as_atom() == Some(atom("later")) {
            ctx.send_after(
                ctx.self_pid(),
                atom("timer_fired"),
                Duration::from_millis(5),
            )
            .expect("send_after");
        }
        TypedAction::Continue
    }

    fn handle_info(&mut self, msg: OwnedTerm, _ctx: &mut ServiceContext<'_>) -> TypedAction<Self> {
        if let Some(name) = msg.as_atom() {
            self.seen.push(name);
        } else if let Ok((tag, mref, kind, object, reason)) =
            msg.decode::<(Atom, Ref, Atom, Pid, Atom)>()
        {
            // `{'DOWN', Ref, process, Pid, noproc}` for exactly the requested monitor.
            let ours = self
                .watched
                .as_ref()
                .is_some_and(|monitor| monitor.reference() == &mref && monitor.target() == &object);
            if ours && tag == atom("DOWN") && kind == atom("process") && reason == atom("noproc") {
                self.seen.push(atom("watched_down_noproc"));
            } else {
                self.seen.push(atom("unexpected_down"));
            }
        } else {
            self.seen.push(atom("unrecognised"));
        }
        TypedAction::Continue
    }
}

impl HandleCall<Log> for Recorder {
    fn handle_call(
        &mut self,
        _: Log,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Vec<Atom>, Self> {
        TypedCallReply::Reply(self.seen.clone())
    }
}

fn wait_for_log(vm: &Vm, to: Atom, len: usize) -> Vec<Atom> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let seen = vm
            .node()
            .call_blocking(to.clone(), Log, Duration::from_secs(5))
            .expect("log call");
        if seen.len() >= len || std::time::Instant::now() > deadline {
            return seen;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn service_callbacks_queue_messages_timers_and_monitors() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    node.spawn_service_blocking(
        ServiceSpec::typed(|| Recorder {
            seen: Vec::new(),
            watched: None,
        })
        .named("recorder"),
    )
    .expect("service starts");
    for cast in ["echo", "later"] {
        node.cast_blocking(atom("recorder"), atom(cast))
            .expect("cast");
    }
    // A gone pid yields an immediate noproc DOWN.
    let gone = node
        .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            Ok(())
        }))
        .expect("short-lived process");
    while gone.is_alive() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let watch = OwnedTerm::encode(&(atom("watch"), gone.pid())).expect("watch term");
    node.cast_blocking(atom("recorder"), watch).expect("cast");
    let seen = wait_for_log(&vm, atom("recorder"), 3);
    assert!(seen.contains(&atom("echoed")), "{seen:?}");
    assert!(seen.contains(&atom("timer_fired")), "{seen:?}");
    assert!(seen.contains(&atom("watched_down_noproc")), "{seen:?}");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[cfg(feature = "tokio")]
#[test]
fn an_async_initializer_calls_another_service() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    node.spawn_service_blocking(
        ServiceSpec::typed(|| Recorder {
            seen: vec![atom("from_peer")],
            watched: None,
        })
        .named("peer"),
    )
    .expect("peer starts");
    node.spawn_service_blocking(
        ServiceSpec::typed_async(|ctx| {
            Box::pin(async move {
                let seen = ctx
                    .call(atom("peer"), Log, Duration::from_secs(5))
                    .await
                    .expect("init calls the peer");
                Recorder {
                    seen,
                    watched: None,
                }
            })
        })
        .named("copier"),
    )
    .expect("the async init finishes");
    let seen = node
        .call_blocking(atom("copier"), Log, Duration::from_secs(5))
        .expect("copier answers");
    assert_eq!(seen, [atom("from_peer")]);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
