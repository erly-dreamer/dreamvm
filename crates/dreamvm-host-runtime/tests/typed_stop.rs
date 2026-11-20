//! Typed services stop with full OTP reason terms, observed from stock OTP calls.

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    HandleCall, NoMessage, ServiceContext, ServiceSpec, ShutdownOutcome, TypedCallReply,
    TypedGenServer, Vm, VmConfig, atom,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnDecoder,
};
use erly_symbols::Atom;

/// The only request this service accepts: `finish`.
struct Finish;

impl BeamEncode for Finish {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("finish").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Finish {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        match Atom::decode_beam(dec, word)? {
            name if name.as_str() == "finish" => Ok(Self),
            _ => Err(CoreDecodeError::WrongType {
                expected: "finish",
                actual: "atom",
            }),
        }
    }
}

impl Request for Finish {
    type Reply = Atom;
}

struct Finisher;

impl TypedGenServer for Finisher {
    type Calls = Finish;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Finish> for Finisher {
    fn handle_call(&mut self, _: Finish, _: &mut ServiceContext<'_>) -> TypedCallReply<Atom, Self> {
        let reason = OwnedTerm::encode(&(atom("shutdown"), atom("done"))).expect("reason term");
        TypedCallReply::stop(atom("stopped"), reason)
    }
}

fn boot() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(dreamvm_test_fixtures::fixture_bytes("typed_stop_contract").to_vec()),
    )
    .expect("VM boots with OTP on the code path")
}

#[test]
fn unknown_typed_call_stops_with_bad_call() {
    let vm = boot();
    let node = vm.node();
    node.spawn_service_blocking(ServiceSpec::typed(|| Finisher).named("finisher"))
        .expect("typed service starts");
    let (call_reason, down): ((Atom, Atom), (Atom, Atom)) = node
        .eval_blocking(
            "typed_stop_contract",
            "unknown_call",
            &[atom("finisher")],
            Duration::from_secs(10),
        )
        .expect("contract runs");
    assert_eq!(call_reason, (atom("bad_call"), atom("not_a_request")));
    assert_eq!(down, (atom("bad_call"), atom("not_a_request")));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn typed_stop_with_reply_keeps_the_full_reason() {
    let vm = boot();
    let node = vm.node();
    node.spawn_service_blocking(ServiceSpec::typed(|| Finisher).named("finisher"))
        .expect("typed service starts");
    let (reply, down): (Atom, (Atom, Atom)) = node
        .eval_blocking(
            "typed_stop_contract",
            "stop_reason",
            &[atom("finisher"), atom("finish")],
            Duration::from_secs(10),
        )
        .expect("contract runs");
    assert_eq!(reply, atom("stopped"));
    assert_eq!(down, (atom("shutdown"), atom("done")));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
