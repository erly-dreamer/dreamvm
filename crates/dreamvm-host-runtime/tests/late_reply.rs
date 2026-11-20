//! A Rust typed service's deferred reply behaves like `gen_server:reply/2` for a
//! stock OTP caller: it arrives within the call timeout, and after the timeout
//! it is dropped, because `gen:do_call` deactivates its `[alias | Mref]` reply
//! alias on timeout (`gen.erl`).

#![cfg(feature = "beam")]

use std::process::Command;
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

const MODULE: &str = "late_reply_contract";

/// The request `ask`, answered with an integer.
struct Ask;

impl BeamEncode for Ask {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("ask").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Ask {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        match Atom::decode_beam(dec, word)? {
            name if name.as_str() == "ask" => Ok(Self),
            _ => Err(CoreDecodeError::WrongType {
                expected: "ask",
                actual: "atom",
            }),
        }
    }
}

impl Request for Ask {
    type Reply = i64;
}

/// Answers 42 from a helper thread 200 ms after each call, as the fixture's
/// stock `gen_server` does.
struct LateReplier;

impl TypedGenServer for LateReplier {
    type Calls = Ask;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ask> for LateReplier {
    fn handle_call(
        &mut self,
        _: Ask,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        let reply_to = context.take_reply_to().expect("a call has a reply handle");
        let node = context.node().clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            node.reply(reply_to, 42_i64).ok();
        });
        TypedCallReply::NoReply
    }
}

fn boot() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(dreamvm_test_fixtures::fixture_bytes(MODULE).to_vec()),
    )
    .expect("VM boots with OTP on the code path")
}

/// What the stock-`gen_server` control prints on the pinned OTP.
fn otp_late_beam() -> String {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let dir = std::env::temp_dir().join(format!("late-reply-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("fixture dir");
    std::fs::write(
        dir.join(format!("{MODULE}.beam")),
        dreamvm_test_fixtures::fixture_bytes(MODULE),
    )
    .expect("stage fixture");
    let output = Command::new(otp.executable("erl").expect("pinned erl"))
        .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&dir)
        .args([
            "-eval",
            &format!("io:format(\"~0p\", [{MODULE}:late_beam()]), halt(0)."),
        ])
        .output()
        .expect("run pinned erl");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "pinned OTP control failed: {output:?}"
    );
    String::from_utf8(output.stdout).expect("utf-8 output")
}

#[test]
fn deferred_reply_within_the_timeout_reaches_an_otp_caller() {
    let vm = boot();
    let node = vm.node();
    node.spawn_service_blocking(ServiceSpec::typed(|| LateReplier).named("late_replier"))
        .expect("typed service starts");
    let reply: i64 = node
        .eval_blocking(
            MODULE,
            "prompt",
            &[atom("late_replier")],
            Duration::from_secs(10),
        )
        .expect("contract runs");
    assert_eq!(reply, 42);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn deferred_reply_after_the_timeout_is_dropped_like_otp() {
    // The control: a stock gen_server's late gen_server:reply/2 never arrives.
    assert_eq!(otp_late_beam(), "{timeout,[]}");

    let vm = boot();
    let node = vm.node();
    let (result, stray): (Atom, Vec<OwnedTerm>) = node
        .eval_blocking(
            MODULE,
            "late_beam",
            &[] as &[OwnedTerm],
            Duration::from_secs(10),
        )
        .expect("control contract runs");
    assert_eq!(
        result,
        atom("timeout"),
        "the stock gen_server control under DREAM"
    );
    assert_eq!(
        stray.len(),
        0,
        "the control's late reply under DREAM: {stray:?}"
    );

    node.spawn_service_blocking(ServiceSpec::typed(|| LateReplier).named("late_replier"))
        .expect("typed service starts");
    let (result, stray): (Atom, Vec<OwnedTerm>) = node
        .eval_blocking(
            MODULE,
            "late",
            &[atom("late_replier")],
            Duration::from_secs(10),
        )
        .expect("contract runs");
    assert_eq!(result, atom("timeout"));
    assert_eq!(
        stray.len(),
        0,
        "a Rust service's late reply must be dropped: {stray:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
