//! Calls and sends reach processes by handle, name, `{Name, Node}`, and registry.

use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    CallError, HandleCall, NoMessage, NodeDest, NodeDestError, ResolveError, SendError,
    ServiceContext, ServiceSpec, ShutdownOutcome, TypedCallReply, TypedGenServer, Vm, VmConfig,
    WaitError, atom,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnDecoder,
};
use erly_symbols::{Atom, NodeName};

struct Echo;

impl BeamEncode for Echo {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("echo").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Echo {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        Atom::decode_beam(dec, word).map(|_| Self)
    }
}

impl Request for Echo {
    type Reply = Atom;
}

struct Echoer;

impl TypedGenServer for Echoer {
    type Calls = Echo;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Echo> for Echoer {
    fn handle_call(&mut self, _: Echo, _: &mut ServiceContext<'_>) -> TypedCallReply<Atom, Self> {
        TypedCallReply::Reply(atom("pong"))
    }
}

fn is_noproc(error: &CallError) -> bool {
    matches!(error, CallError::ServerDown(reason)
        if reason.as_atom().is_some_and(|a| a.as_str() == "noproc"))
}

#[test]
fn destinations_follow_otp_naming() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let handle = node
        .spawn_service_blocking(ServiceSpec::typed(|| Echoer).named("echoer"))
        .expect("service starts");
    let timeout = Duration::from_secs(5);

    // By handle, by local name, and as {Name, LocalNode}.
    assert_eq!(
        node.call_blocking(&handle, Echo, timeout).unwrap(),
        atom("pong")
    );
    assert_eq!(
        node.call_blocking(atom("echoer"), Echo, timeout).unwrap(),
        atom("pong")
    );
    let local = (atom("echoer"), node.name().clone());
    assert_eq!(
        node.call_blocking(local, Echo, timeout).unwrap(),
        atom("pong")
    );

    // A missing server ends the call with `noproc`; a remote name needs distribution.
    let missing = node
        .call_blocking("nobody_here", Echo, timeout)
        .unwrap_err();
    assert!(is_noproc(&missing), "{missing:?}");
    let remote = NodeName::from_atom(atom("elsewhere@nohost")).expect("node name");
    let error = node
        .call_blocking((atom("echoer"), remote), Echo, timeout)
        .unwrap_err();
    assert!(matches!(
        error,
        CallError::Destination(NodeDestError::RemoteUnsupported { .. })
    ));

    // A send to an unregistered name fails like `Name ! Msg`; a dead pid drops it.
    let error = node.send_blocking("nobody_here", atom("hi")).unwrap_err();
    assert!(matches!(error, SendError::NotRegistered { ref name } if name == &atom("nobody_here")));

    // A handle from another VM is refused rather than misdelivered.
    let other = Vm::start_blocking(VmConfig::new()).expect("second VM boots");
    let error = other
        .node()
        .call_blocking(&handle, Echo, timeout)
        .unwrap_err();
    assert!(matches!(
        error,
        CallError::Destination(NodeDestError::ForeignProcessHandle { .. })
    ));

    // A `via` registry that knows no such name resolves to no pid.
    let error = node
        .call_blocking(
            NodeDest::via(atom("global"), OwnedTerm::from_atom(atom("nobody_here"))),
            Echo,
            timeout,
        )
        .unwrap_err();
    assert!(
        matches!(
            error,
            CallError::Resolve(ResolveError::Eval { .. } | ResolveError::NotPid { .. })
        ),
        "{error:?}"
    );

    // A live process outlasts a short wait; a gone one reports `noproc`.
    assert!(matches!(
        handle.wait_timeout_blocking(Duration::from_millis(20)),
        Err(WaitError::Timeout)
    ));
    assert!(handle.exit("shutdown"));
    while handle.is_alive() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let reason = handle.wait_timeout_blocking(timeout).expect("exit reason");
    assert_eq!(reason.as_atom(), Some(atom("noproc")));
    drop(handle);
    assert_eq!(other.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
