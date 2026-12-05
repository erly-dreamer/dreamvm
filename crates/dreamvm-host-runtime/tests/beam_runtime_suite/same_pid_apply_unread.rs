//! A same-pid apply receives from the process's one mailbox, including mail
//! its Rust home has already taken but not received. Each home sends itself
//! `{pre, 1}` and then waits on a call, which sets that message aside on the
//! Rust side; the applied `convergence_apply_mailbox:take(pre)` must still see
//! it, as it would in a pure BEAM process.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    HandleCall, NoMessage, ProcessSpec, ServiceContext, ServiceSpec, ShutdownOutcome,
    TypedCallReply, TypedGenServer, Vm, VmConfig, atom,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TermSink, TurnDecoder,
};
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(5);
const MODULE: &str = "convergence_apply_mailbox";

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
        match Atom::decode_beam(dec, word)? {
            name if name.as_str() == "ping" => Ok(Self),
            _ => Err(CoreDecodeError::WrongType {
                expected: "ping",
                actual: "atom",
            }),
        }
    }
}

impl Request for Ping {
    type Reply = Atom;
}

struct Ponger;

impl TypedGenServer for Ponger {
    type Calls = Ping;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ping> for Ponger {
    fn handle_call(&mut self, _: Ping, _: &mut ServiceContext<'_>) -> TypedCallReply<Atom, Self> {
        TypedCallReply::Reply(atom("pong"))
    }
}

/// A VM with OTP and the fixture loaded and a `ponger` service to call.
fn vm() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(dreamvm_test_support::fixtures::fixture_bytes(MODULE).to_vec()),
    )
    .expect("VM boots");
    vm.node()
        .spawn_service_blocking(ServiceSpec::typed(|| Ponger).named("ponger"))
        .expect("ponger starts");
    vm
}

/// `(take(pre), queue_len())` as the process saw them.
type Seen = (i64, i64);

fn expect_seen(rx: &mpsc::Receiver<Seen>, home: &str) {
    let seen = rx
        .recv_timeout(TIMEOUT)
        .unwrap_or_else(|_| panic!("{home} reports"));
    assert_eq!(
        seen,
        (1, 0),
        "{home}: the apply takes the set-aside message"
    );
}

#[test]
#[cfg(feature = "tokio")]
fn an_async_apply_receives_mail_the_home_set_aside() {
    let vm = vm();
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |ctx| async move {
            let me = ctx.self_pid();
            ctx.send(me, (atom("pre"), 1_i64)).expect("self-send");
            let pong = ctx.call(atom("ponger"), Ping, TIMEOUT).await;
            assert_eq!(pong.expect("ponger answers"), atom("pong"));
            let taken: i64 = ctx
                .apply(MODULE, "take", &[atom("pre")])
                .await
                .expect("take");
            let left: i64 = ctx
                .apply(MODULE, "queue_len", &[] as &[Atom])
                .await
                .expect("queue_len");
            let _ = tx.send((taken, left));
            Ok(())
        }))
        .expect("async process starts");
    expect_seen(&rx, "async");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_thread_apply_receives_mail_the_home_set_aside() {
    let vm = vm();
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            let me = ctx.self_pid();
            ctx.send(me, (atom("pre"), 1_i64)).expect("self-send");
            let pong = ctx.call(atom("ponger"), Ping, TIMEOUT);
            assert_eq!(pong.expect("ponger answers"), atom("pong"));
            let taken: i64 = ctx.apply(MODULE, "take", &[atom("pre")]).expect("take");
            let left: i64 = ctx
                .apply(MODULE, "queue_len", &[] as &[Atom])
                .expect("queue_len");
            let _ = tx.send((taken, left));
            Ok(())
        }))
        .expect("thread process starts");
    expect_seen(&rx, "thread");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "fiber")]
fn a_fiber_apply_receives_mail_the_home_set_aside() {
    let vm = vm();
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let me = fiber.self_pid();
            fiber.send(me, (atom("pre"), 1_i64)).expect("self-send");
            let pong = fiber.call(atom("ponger"), Ping, TIMEOUT);
            assert_eq!(pong.expect("ponger answers"), atom("pong"));
            let taken: i64 = fiber.apply(MODULE, "take", &[atom("pre")]).expect("take");
            let left: i64 = fiber
                .apply(MODULE, "queue_len", &[] as &[Atom])
                .expect("queue_len");
            let _ = tx.send((taken, left));
            Ok(())
        }))
        .expect("fiber starts");
    expect_seen(&rx, "fiber");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
