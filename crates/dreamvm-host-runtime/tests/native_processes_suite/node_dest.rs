//! Calls and sends reach processes by handle, name, `{Name, Node}`, and registry.

use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    AtomInternError, CallError, HandleCall, NoMessage, NodeDest, NodeDestError, ReferenceMintError,
    ResolveError, SendError, ServiceContext, ServiceSpec, ShutdownOutcome, TypedCallReply,
    TypedGenServer, Vm, VmConfig, WaitError, atom,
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
        .call_blocking((atom("echoer"), remote.clone()), Echo, timeout)
        .unwrap_err();
    assert!(matches!(
        error,
        CallError::Destination(NodeDestError::RemoteUnsupported { .. })
    ));

    // Without distribution, a send to another node fails rather than vanishing.
    let error = node
        .send_blocking((atom("echoer"), remote.clone()), atom("hi"))
        .unwrap_err();
    assert!(matches!(
        error,
        SendError::Destination(NodeDestError::RemoteUnsupported { .. })
    ));
    // The sender waits for `go` so a watcher can monitor it first: a monitor
    // armed after the exit would see `noproc` instead of the exit reason.
    let remote_pid = erly_symbols::Pid::new(atom("elsewhere@nohost"), 1, 0, 1);
    let sender = node
        .spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            match ctx.send(&remote_pid, atom("hi")) {
                Err(SendError::Destination(NodeDestError::RemotePidUnsupported { pid }))
                    if pid == remote_pid =>
                {
                    Ok(())
                }
                other => Err(dreamvm_host_runtime::ProcessExit::stop(format!(
                    "{other:?}"
                ))),
            }
        }))
        .expect("sender starts");
    let (tx, rx) = std::sync::mpsc::channel();
    let sender_pid = sender.pid();
    node.spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::thread(move |mut ctx| {
        let _monitor = ctx.monitor(&sender_pid).expect("sender is alive");
        ctx.ready();
        ctx.send(sender_pid.clone(), atom("go"))
            .expect("sender is alive");
        while let Some(delivery) = ctx.recv::<OwnedTerm>() {
            if let dreamvm_host_runtime::Delivery::Down { reason, .. } = delivery {
                let _ = tx.send(reason);
                break;
            }
        }
        Ok(())
    }))
    .expect("watcher starts");
    let sent = rx.recv_timeout(timeout).expect("sender exits");
    assert_eq!(sent.as_atom(), Some(atom("normal")), "{sent:?}");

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

#[test]
fn multi_call_keeps_input_order_and_isolates_failures() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let handle = node
        .spawn_service_blocking(ServiceSpec::typed(|| Echoer).named("multi_echoer"))
        .expect("service starts");

    let dests = [
        NodeDest::process(handle.clone()),
        NodeDest::local_name(atom("nobody_here")),
        NodeDest::local_name(atom("multi_echoer")),
    ];
    let outcomes = node.multi_call_blocking(dests, Echo, Duration::from_secs(5));
    assert_eq!(outcomes.len(), 3);
    assert!(outcomes[0].destination().as_process().is_some());
    assert_eq!(outcomes[0].result().as_ref().unwrap(), &atom("pong"));
    let (missing, result) = outcomes.into_iter().nth(1).unwrap().into_parts();
    assert_eq!(missing.as_local_name(), Some(&atom("nobody_here")));
    assert!(is_noproc(&result.unwrap_err()));

    assert!(handle.exit("shutdown"));
    drop(handle);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn refs_are_unique_and_atom_names_are_bounded() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let first = node.make_ref().expect("ref");
    let second = node.make_ref().expect("ref");
    assert_ne!(first, second);
    assert_eq!(first.node(), node.name().as_atom());

    assert_eq!(node.intern_atom("fresh_atom").unwrap(), atom("fresh_atom"));
    assert_eq!(
        node.intern_atom(&"a".repeat(256)),
        Err(AtomInternError::NameTooLong)
    );
    let too_long = "a".repeat(256);
    assert!(matches!(
        node.send_blocking(too_long.as_str(), 1_i64),
        Err(SendError::Destination(NodeDestError::InvalidName { name })) if name == too_long
    ));
    assert!(matches!(
        node.call_blocking(too_long.as_str(), Echo, Duration::from_secs(1)),
        Err(CallError::Destination(NodeDestError::InvalidName { .. }))
    ));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(node.make_ref(), Err(ReferenceMintError::VmStopped));
    assert_eq!(node.intern_atom("late"), Err(AtomInternError::VmStopped));
}

#[test]
fn a_pid_from_a_message_scopes_to_a_handle_without_a_liveness_check() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let handle = node
        .spawn_service_blocking(ServiceSpec::typed(|| Echoer))
        .expect("service starts");
    let scoped = node.try_assume_pid_scope(&handle.pid()).expect("local pid");
    assert_eq!(
        node.call_blocking(&scoped, Echo, Duration::from_secs(5))
            .unwrap(),
        atom("pong")
    );

    let remote = erly_symbols::Pid::new(atom("elsewhere@nohost"), 1, 0, 0);
    assert!(matches!(
        node.try_assume_pid_scope(&remote),
        Err(dreamvm_host_runtime::PidScopeError::NotLocal { .. })
    ));
    assert!(handle.exit("shutdown"));
    drop((handle, scoped));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn supervisor_specs_follow_otp_validation() {
    use dreamvm_host_runtime::{
        AutoShutdown, Child, ProcessSpec, RestartType, SpecError, SupervisorSpec,
    };
    let worker = |id: &str| Child::process(atom(id), || ProcessSpec::thread(|_| Ok(())));
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();

    let zero_period = SupervisorSpec::new()
        .intensity(1, Duration::ZERO)
        .child(worker("a"));
    assert!(matches!(
        node.spawn_supervisor_blocking(zero_period),
        Err(SpecError::InvalidRestartPeriod)
    ));

    let significant = worker("s")
        .restart(RestartType::Transient)
        .significant(true);
    let never = SupervisorSpec::new().child(significant);
    assert!(matches!(
        never.validate(),
        Err(SpecError::SignificantRequiresAutoShutdown { ref id }) if id == &atom("s")
    ));

    let permanent = SupervisorSpec::new()
        .auto_shutdown(AutoShutdown::AnySignificant)
        .child(
            worker("p")
                .restart(RestartType::Permanent)
                .significant(true),
        );
    assert!(matches!(
        permanent.validate(),
        Err(SpecError::SignificantChildCannotBePermanent { ref id }) if id == &atom("p")
    ));

    let duplicate = SupervisorSpec::new()
        .registered(atom("dup_sup"))
        .child(worker("x"))
        .child(worker("x"));
    assert!(matches!(
        node.spawn_supervisor_blocking(duplicate),
        Err(SpecError::DuplicateChildId(ref id)) if id == &atom("x")
    ));
    // A rejected spec releases its registered name, as OTP's supervisor does.
    assert!(node.whereis("dup_sup").is_none());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A `gen_server:call/3` from another node arrives as a `$gen_call` whose
/// caller pid is a boxed external pid and whose tag carries that node's
/// reference, so neither of the immediate reply's local routes (alias, plain
/// local pid) matches it. The reply routes by the caller's decoded pid and
/// reaches the caller's `gen_server:call`.
/// Two named VMs: `vm2` serves `service` as `echoer`, and `vm1` loads the BEAM
/// module `probe_module` compiled from `probe_source` and is connected to it.
/// Both autoload the pinned OTP applications, which `gen_server` needs.
#[cfg(all(feature = "cluster", feature = "beam-core"))]
struct CrossNodePair {
    vm1: dreamvm_host_runtime::embedded_node::NamedVm,
    _vm2: dreamvm_host_runtime::embedded_node::NamedVm,
    _lease: dreamvm_cluster::epmd::EpmdLease,
}

#[cfg(all(feature = "cluster", feature = "beam-core"))]
async fn cross_node_pair(
    cookie: &str,
    names: (&str, &str),
    service: ServiceSpec,
    probe_module: &str,
    probe_source: &str,
) -> CrossNodePair {
    use std::net::SocketAddr;

    use dreamvm_cluster::epmd::{EpmdLease, EpmdStrategy};
    use dreamvm_host_runtime::embedded_node::{NamedNodeConfig, NamedVm};
    use dreamvm_test_toolchain::OtpInstallation;

    let lease = EpmdLease::start(EpmdStrategy::Private, SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("isolated EPMD");
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let n1 = NodeName::parse(names.0).expect("node name");
    let n2 = NodeName::parse(names.1).expect("node name");
    let otp_lib = otp.root().join("lib");
    let vm2 = NamedVm::start(
        VmConfig::new().library_dir(&otp_lib),
        NamedNodeConfig::new(n2.clone(), cookie).epmd(EpmdStrategy::External, lease.address()),
    )
    .await
    .expect("vm2 starts");
    vm2.node()
        .spawn_service_blocking(service)
        .expect("service starts");

    let tmp = tempfile::tempdir().expect("tmp");
    let ebin = tmp.path().join("ebin");
    std::fs::create_dir_all(&ebin).expect("create ebin");
    let src = ebin.join(format!("{probe_module}.erl"));
    std::fs::write(&src, probe_source).expect("write caller source");
    let compiled = std::process::Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(&ebin)
        .arg(&src)
        .output()
        .expect("run erlc");
    assert!(
        compiled.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let probe = std::fs::read(ebin.join(format!("{probe_module}.beam"))).expect("probe beam");

    let vm1 = NamedVm::start(
        VmConfig::new().library_dir(&otp_lib).with_beam_bytes(probe),
        NamedNodeConfig::new(n1, cookie).epmd(EpmdStrategy::External, lease.address()),
    )
    .await
    .expect("vm1 starts");
    assert!(vm1.connect(&n2).await.expect("vm1 connects"), "connected");
    CrossNodePair {
        vm1,
        _vm2: vm2,
        _lease: lease,
    }
}

/// A `gen_server:call/3` from another node arrives as a `$gen_call` whose
/// caller pid is a boxed external pid and whose tag carries that node's
/// reference, so neither of the immediate reply's local routes (alias, plain
/// local pid) matches it. The reply routes by the caller's decoded pid and
/// reaches the caller's `gen_server:call`.
// The nodes autoload OTP's `gen_server`, which needs the BEAM runtime.
#[cfg(all(feature = "cluster", feature = "beam-core"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_from_another_node_receives_the_typed_reply() {
    // The caller is BEAM on vm1: `gen_server:call({echoer, Node2}, echo,
    // 2000)`. Without the foreign-pid reply route the reply is dropped and the
    // call exits with `timeout` after its 2000 ms; with it the caller receives
    // `pong`.
    let pair = cross_node_pair(
        "typed-foreign-reply-cookie",
        ("typed_call_n1@127.0.0.1", "typed_call_n2@127.0.0.1"),
        ServiceSpec::typed(|| Echoer).named("echoer"),
        "dream_cross_node_call_probe",
        r#"
-module(dream_cross_node_call_probe).
-export([call/2]).
call(Name, Node) -> gen_server:call({Name, Node}, echo, 2000).
"#,
    )
    .await;

    let reply: Atom = pair
        .vm1
        .node()
        .eval_blocking(
            "dream_cross_node_call_probe",
            "call",
            &[atom("echoer"), atom("typed_call_n2@127.0.0.1")],
            Duration::from_secs(15),
        )
        .expect("the cross-node call is answered");
    assert_eq!(reply.as_str(), "pong");
}

/// A call whose `From` names a process on the server's own node but whose tag
/// is an `[alias | Ref]` minted on another node (a forwarded call) is answered
/// through that alias, as `gen:reply/2` does, not sent to the local pid.
// The nodes autoload OTP's `gen_server`, which needs the BEAM runtime.
#[cfg(all(feature = "cluster", feature = "beam-core"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forwarded_call_with_an_external_alias_is_answered_through_the_alias() {
    // `Forwarder` lives on the server's node, so the `$gen_call` caller pid is
    // local there; the tag's alias belongs to the probe on vm1.
    let pair = cross_node_pair(
        "typed-forwarded-alias-cookie",
        ("typed_fwd_n1@127.0.0.1", "typed_fwd_n2@127.0.0.1"),
        ServiceSpec::typed(|| Echoer).named("fwd_echoer"),
        "dream_cross_node_forward_probe",
        r#"
-module(dream_cross_node_forward_probe).
-export([call/2]).
call(Name, Node) ->
    Forwarder = spawn(Node, timer, sleep, [infinity]),
    Alias = alias([reply]),
    {Name, Node} ! {'$gen_call', {Forwarder, [alias | Alias]}, echo},
    receive
        {[alias | Alias], Reply} -> {answered, Reply}
    after 3000 -> timeout
    end.
"#,
    )
    .await;

    let outcome: (Atom, Atom) = pair
        .vm1
        .node()
        .eval_blocking(
            "dream_cross_node_forward_probe",
            "call",
            &[atom("fwd_echoer"), atom("typed_fwd_n2@127.0.0.1")],
            Duration::from_secs(15),
        )
        .expect("the probe returns");
    assert_eq!(outcome.0.as_str(), "answered");
    assert_eq!(outcome.1.as_str(), "pong");
}

/// Answers an `echo` call only after its caller has given up.
#[cfg(all(feature = "cluster", feature = "beam-core"))]
struct LateEchoer;

#[cfg(all(feature = "cluster", feature = "beam-core"))]
impl TypedGenServer for LateEchoer {
    type Calls = Echo;
    type Cast = NoMessage;
    type Info = NoMessage;
}

#[cfg(all(feature = "cluster", feature = "beam-core"))]
impl HandleCall<Echo> for LateEchoer {
    fn handle_call(&mut self, _: Echo, _: &mut ServiceContext<'_>) -> TypedCallReply<Atom, Self> {
        std::thread::sleep(Duration::from_millis(500));
        TypedCallReply::Reply(atom("pong"))
    }
}

/// The reply to a call from another node goes to the `[alias | Ref]` that
/// call minted, as `gen:reply/2` sends it, so the caller's node drops it once
/// the call timed out. Sent to the caller's pid instead, it would land in the
/// caller's mailbox as a stray `{[alias | Ref], pong}`.
// The nodes autoload OTP's `gen_server`, which needs the BEAM runtime.
#[cfg(all(feature = "cluster", feature = "beam-core"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_reply_to_a_timed_out_call_from_another_node_is_dropped() {
    let pair = cross_node_pair(
        "typed-late-reply-cookie",
        ("typed_late_n1@127.0.0.1", "typed_late_n2@127.0.0.1"),
        ServiceSpec::typed(|| LateEchoer).named("late_echoer"),
        "dream_cross_node_late_probe",
        r#"
-module(dream_cross_node_late_probe).
-export([call/2]).
call(Name, Node) ->
    {'EXIT', {timeout, _}} = (catch gen_server:call({Name, Node}, echo, 100)),
    receive _Stray -> stray after 1500 -> none end.
"#,
    )
    .await;

    let outcome: Atom = pair
        .vm1
        .node()
        .eval_blocking(
            "dream_cross_node_late_probe",
            "call",
            &[atom("late_echoer"), atom("typed_late_n2@127.0.0.1")],
            Duration::from_secs(15),
        )
        .expect("the probe returns");
    assert_eq!(outcome.as_str(), "none", "the late reply was dropped");
}

/// Takes longer to encode than the calls that send it allow.
struct SlowEcho;

impl BeamEncode for SlowEcho {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        std::thread::sleep(Duration::from_millis(30));
        atom("echo").encode_beam(sink)
    }
}

impl Request for SlowEcho {
    type Reply = Atom;
}

struct CountingEchoer(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl TypedGenServer for CountingEchoer {
    type Calls = Echo;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Echo> for CountingEchoer {
    fn handle_call(&mut self, _: Echo, _: &mut ServiceContext<'_>) -> TypedCallReply<Atom, Self> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        TypedCallReply::Reply(atom("pong"))
    }
}

/// Encoding counts against a call's timeout, and a call that has expired by the
/// time it could be sent never reaches the server.
#[test]
fn a_call_that_expires_before_it_is_sent_never_reaches_the_server() {
    use dreamvm_host_runtime::ProcessSpec;

    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&served);
    let server = node
        .spawn_service_blocking(
            ServiceSpec::typed(move || CountingEchoer(counter.clone())).named("counting"),
        )
        .expect("service starts");
    let short = Duration::from_millis(10);
    let runtime = tokio::runtime::Runtime::new().expect("runtime");

    let results = [
        node.call_blocking(&server, SlowEcho, short),
        node.call_blocking(&server, Echo, Duration::ZERO),
        server.call_blocking(Echo, Duration::ZERO),
        runtime.block_on(node.call(&server, SlowEcho, short)),
        runtime.block_on(server.call(SlowEcho, short)),
        runtime.block_on(server.call(Echo, Duration::ZERO)),
    ];
    for result in results {
        assert!(matches!(result, Err(CallError::Timeout)), "{result:?}");
    }
    let dests = [NodeDest::process(server.clone())];
    for outcome in node.multi_call_blocking(dests, SlowEcho, short) {
        assert!(matches!(outcome.result(), Err(CallError::Timeout)));
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let thread_tx = tx.clone();
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        let result = ctx.call(atom("counting"), SlowEcho, short);
        let _ = thread_tx.send(matches!(result, Err(CallError::Timeout)));
        Ok(())
    }))
    .expect("thread starts");
    let async_tx = tx.clone();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        ctx.ready();
        let result = ctx.call(atom("counting"), SlowEcho, short).await;
        let _ = async_tx.send(matches!(result, Err(CallError::Timeout)));
        Ok(())
    }))
    .expect("task starts");
    #[cfg(feature = "fiber")]
    node.spawn_process_blocking(ProcessSpec::fiber(move |ctx| {
        let result = ctx.call(atom("counting"), SlowEcho, short);
        let timed_out = matches!(result, Err(dreamvm_host_runtime::FiberCallError::Timeout));
        let _ = tx.send(timed_out);
        Ok(())
    }))
    .expect("fiber starts");
    for _ in 0..if cfg!(feature = "fiber") { 3 } else { 2 } {
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
    }

    // The server has answered everything sent to it once it answers this.
    let pong = server.call_blocking(Echo, Duration::from_secs(5));
    assert_eq!(pong.expect("server is alive"), atom("pong"));
    assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Refuses to encode, and counts how often it was asked to.
struct Unencodable(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl BeamEncode for Unencodable {
    fn encode_beam<S: TermSink>(&self, _: &mut S) -> Result<RawWord, CoreEncodeError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(CoreEncodeError::SystemLimit)
    }
}

impl Request for Unencodable {
    type Reply = Atom;
}

/// A call with no time left is a timeout, whatever else is wrong with it.
#[test]
fn an_expired_call_is_neither_resolved_nor_encoded() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let server = node
        .spawn_service_blocking(ServiceSpec::typed(|| Echoer))
        .expect("service starts");
    let encoded = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let request = || Unencodable(std::sync::Arc::clone(&encoded));
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let absent = || NodeDest::local_name(atom("nobody_has_this_name"));
    let zero = Duration::ZERO;

    let results = [
        node.call_blocking(absent(), request(), zero),
        runtime.block_on(node.call(absent(), request(), zero)),
        server.call_blocking(request(), zero),
        runtime.block_on(server.call(request(), zero)),
    ];
    for result in results {
        assert!(matches!(result, Err(CallError::Timeout)), "{result:?}");
    }

    // The timeout also covers producing the destinations.
    let slow_dests = || {
        (0..2).map(|_| {
            std::thread::sleep(Duration::from_millis(10));
            absent()
        })
    };
    let short = Duration::from_millis(10);
    let outcomes = [
        node.multi_call_blocking([absent(), absent()], request(), zero),
        runtime.block_on(node.multi_call([absent(), absent()], request(), zero)),
        node.multi_call_blocking(slow_dests(), request(), short),
        runtime.block_on(node.multi_call(slow_dests(), request(), short)),
    ];
    for outcomes in outcomes {
        assert_eq!(outcomes.len(), 2);
        for outcome in outcomes {
            let result = outcome.into_parts().1;
            assert!(matches!(result, Err(CallError::Timeout)), "{result:?}");
        }
    }

    #[cfg(feature = "fiber")]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        let fiber_request = request();
        node.spawn_process_blocking(dreamvm_host_runtime::ProcessSpec::fiber(move |fiber| {
            let result = fiber.call(atom("nobody_has_this_name"), fiber_request, zero);
            let _ = tx.send(matches!(
                result,
                Err(dreamvm_host_runtime::FiberCallError::Timeout)
            ));
            Ok(())
        }))
        .expect("fiber starts");
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
    }
    assert_eq!(encoded.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
