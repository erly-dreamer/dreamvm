//! A timeout too long for the clock is accepted and completes without the
//! `Instant + Duration` overflow panic, as the `infinity` paths do.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    HandleCall, NoMessage, NodeDest, ProcessSpec, ServiceContext, ServiceSpec, ShutdownOutcome,
    TypedCallReply, TypedGenServer, Vm, VmConfig, atom,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TermSink, TurnDecoder,
};
use erly_symbols::Atom;

const FOREVER: Duration = Duration::MAX;

/// `count` replies with the number of calls so far.
struct Count;

impl BeamEncode for Count {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("count").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Count {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let _ = Atom::decode_beam(dec, word)?;
        Ok(Self)
    }
}

impl Request for Count {
    type Reply = i64;
}

struct Counter(i64);

impl TypedGenServer for Counter {
    type Calls = Count;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Count> for Counter {
    fn handle_call(&mut self, _: Count, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        self.0 += 1;
        TypedCallReply::Reply(self.0)
    }
}

#[test]
fn calls_evals_receives_timers_and_waits_accept_duration_max() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let counter = node
        .spawn_service_blocking(ServiceSpec::typed(|| Counter(0)).named("forever_counter"))
        .expect("counter starts");

    assert_eq!(
        counter.call_blocking(Count, FOREVER).expect("handle call"),
        1
    );
    let by_name = NodeDest::local_name(Atom::known("forever_counter"));
    assert_eq!(
        node.call_blocking(by_name, Count, FOREVER)
            .expect("node call"),
        2
    );
    // Evaluating BEAM code needs the `beam` feature.
    #[cfg(feature = "beam-std")]
    {
        let node_name: Atom = node
            .eval_blocking(
                "erlang",
                "node",
                &[] as &[dreamvm_nif::core_codec::OwnedTerm],
                FOREVER,
            )
            .expect("eval");
        assert_eq!(node_name.as_str(), "nonode@nohost");
    }

    // A thread process's call, and a fiber's receive and timer.
    let (tx, rx) = mpsc::channel();
    let counter_pid = counter.pid();
    let thread_tx = tx.clone();
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        let _ = thread_tx.send(("thread call", ctx.call(counter_pid, Count, FOREVER).ok()));
        Ok(())
    }))
    .expect("thread starts");
    #[cfg_attr(not(feature = "fiber"), allow(unused_mut))]
    let mut expected = vec![("thread call", Some(3))];
    #[cfg(feature = "fiber")]
    {
        node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let me = fiber.self_pid();
            let timer = fiber
                .send_after(me.clone(), atom("never"), FOREVER)
                .expect("send_after");
            let pending = fiber.cancel_timer(&timer).expect("cancel_timer");
            fiber.send(me, atom("now")).expect("send to self");
            let got = matches!(
                fiber.recv_timeout::<Atom>(FOREVER),
                Ok(dreamvm_host_runtime::Delivery::Info(a)) if a == atom("now")
            );
            let _ = tx.send(("fiber", Some(i64::from(got && pending.is_some()))));
            Ok(())
        }))
        .expect("fiber starts");
        expected.insert(0, ("fiber", Some(1)));
    }
    let mut seen: Vec<_> = (0..expected.len())
        .map(|_| {
            rx.recv_timeout(Duration::from_secs(10))
                .expect("process reports")
        })
        .collect();
    seen.sort();
    assert_eq!(seen, expected);

    let short = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            Ok(())
        }))
        .expect("short-lived process");
    let reason = short
        .wait_timeout_blocking(FOREVER)
        .expect("the oversized wait resolves without overflow or timeout");
    assert!(
        matches!(reason.as_atom(), Some(a) if a == atom("normal") || a == atom("noproc")),
        "the wait reports the exit reason, or `noproc` when the wait installed \
         after the process already exited: {reason:?}",
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
