//! Typed services stop with full OTP reason terms, observed from stock OTP calls.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    CompiledNativeChildRegistration, HandleCall, NoMessage, ServiceContext, ServiceSpec,
    ShutdownOutcome, TypedCallReply, TypedGenServer, Vm, VmConfig, atom,
    prepare_registered_service,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnDecoder,
};
use erly_symbols::{Atom, Pid};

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
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(
                dreamvm_test_support::fixtures::fixture_bytes("typed_stop_contract").to_vec(),
            ),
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

/// `{finish, Observer}`: stop with reply `stopped`; `terminate` tells `Observer`.
struct FinishFor {
    observer: Pid,
}

impl BeamEncode for FinishFor {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        (atom("finish"), self.observer.clone()).encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for FinishFor {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        match <(Atom, Pid)>::decode_beam(dec, word)? {
            (tag, observer) if tag.as_str() == "finish" => Ok(Self { observer }),
            _ => Err(CoreDecodeError::WrongType {
                expected: "{finish, Pid}",
                actual: "tuple",
            }),
        }
    }
}

impl Request for FinishFor {
    type Reply = Atom;
}

/// Reports its own `terminate` to the observer the stop request named.
struct ReportingFinisher {
    observer: Option<Pid>,
}

impl TypedGenServer for ReportingFinisher {
    type Calls = FinishFor;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, _reason: OwnedTerm, context: &mut ServiceContext<'_>) {
        if let Some(observer) = self.observer {
            dreamvm_host_runtime::internal_seams::node_core(context.node())
                .send(observer, &atom("terminated"))
                .expect("observer is alive");
        }
    }
}

impl HandleCall<FinishFor> for ReportingFinisher {
    fn handle_call(
        &mut self,
        request: FinishFor,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        self.observer = Some(request.observer);
        TypedCallReply::stop(atom("stopped"), atom("normal"))
    }
}

/// Runs `contract` against the OTP reference server `reference` under pinned
/// `erl` and returns what it printed with `~0p`.
fn otp_reference(contract: &str) -> String {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    // Only this module joins OTP's code path; the fixture directory shadows OTP.
    let code_dir = tempfile::tempdir().expect("scratch code directory");
    std::fs::write(
        code_dir.path().join("typed_stop_contract.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("typed_stop_contract"),
    )
    .expect("write the contract module");
    let oracle = std::process::Command::new(otp.executable("erl").expect("pinned erl"))
        .arg("-noshell")
        .arg("-pa")
        .arg(code_dir.path())
        .arg("-eval")
        .arg(format!(
            "logger:set_primary_config(level, none), \
             ok = typed_stop_contract:start_reference(reference), \
             io:format(\"~0p\", [{contract}]), halt()."
        ))
        .output()
        .expect("run the OTP reference");
    String::from_utf8(oracle.stdout).expect("UTF-8 output")
}

/// What the OTP reference server shows the contract: terminate, reply, exit.
const OTP_STOP_ORDER: &str = "{normal,[terminated,{reply,stopped}]}";

#[test]
fn typed_stop_with_reply_terminates_before_replying_like_otp() {
    assert_eq!(
        otp_reference("typed_stop_contract:stop_order(reference)"),
        OTP_STOP_ORDER
    );

    let vm = boot();
    let node = vm.node();
    node.spawn_service_blocking(
        ServiceSpec::typed(|| ReportingFinisher { observer: None }).named("reporter"),
    )
    .expect("typed service starts");
    let (down, arrivals): (Atom, (Atom, (Atom, Atom))) = node
        .eval_blocking(
            "typed_stop_contract",
            "stop_order",
            &[atom("reporter")],
            Duration::from_secs(10),
        )
        .map(|(down, [first, second]): (Atom, [OwnedTerm; 2])| {
            let first = first.decode::<Atom>().expect("terminate's message");
            let second = second.decode::<(Atom, Atom)>().expect("the reply");
            (down, (first, second))
        })
        .expect("contract runs");
    assert_eq!(
        (down, arrivals),
        (
            atom("normal"),
            (atom("terminated"), (atom("reply"), atom("stopped")))
        ),
        "DREAM matches {OTP_STOP_ORDER}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Started by `dreamvm_native:spawn_link/2` with the pid its `terminate` tells;
/// traps exits when `TRAP` is true.
struct ParentLinked<const TRAP: bool> {
    observer: Pid,
}

impl<const TRAP: bool> TypedGenServer for ParentLinked<TRAP> {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn trap_exit() -> bool {
        TRAP
    }

    fn terminate(self, _reason: OwnedTerm, context: &mut ServiceContext<'_>) {
        dreamvm_host_runtime::internal_seams::node_core(context.node())
            .send(self.observer, &atom("terminated"))
            .expect("observer is alive");
    }
}

fn parent_linked<const TRAP: bool>(observer: &Pid) -> ServiceSpec {
    let observer = observer.clone();
    ServiceSpec::typed(move || ParentLinked::<TRAP> {
        observer: observer.clone(),
    })
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "parent_exit_trapping",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation, parent_linked::<true>,
            )
        },
    }
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "parent_exit_plain",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation, parent_linked::<false>,
            )
        },
    }
}

/// A parent's `shutdown` runs `terminate` only in a server that traps exits:
/// gen_server.erl stops on `{'EXIT', Parent, Reason}` through terminate, and
/// without trap_exit the exit signal ends the process at once.
#[test]
fn a_parent_shutdown_runs_terminate_only_when_the_service_traps_exits_like_otp() {
    for (trap, expected) in [(true, "{shutdown,[terminated]}"), (false, "{shutdown,[]}")] {
        assert_eq!(
            otp_reference(&format!(
                "typed_stop_contract:parent_shutdown(\
                 typed_stop_contract:start_linked_reference({trap}))"
            )),
            expected,
            "OTP reference with trap_exit {trap}"
        );
    }

    let vm = boot();
    for (service, expected) in [
        ("parent_exit_trapping", vec![atom("terminated")]),
        ("parent_exit_plain", vec![]),
    ] {
        let observed: (Atom, Vec<Atom>) = vm
            .node()
            .eval_blocking(
                "typed_stop_contract",
                "native_parent_shutdown",
                &[atom(service)],
                Duration::from_secs(10),
            )
            .expect("contract runs");
        assert_eq!(observed, (atom("shutdown"), expected), "{service}");
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// How often each suspended-parent probe's `trap_exit` hook was consulted.
static TYPED_TRAP_EXIT_CALLS: AtomicUsize = AtomicUsize::new(0);
static SERIALIZED_TRAP_EXIT_CALLS: AtomicUsize = AtomicUsize::new(0);
static RAW_TRAP_EXIT_CALLS: AtomicUsize = AtomicUsize::new(0);

/// Traps exits on the first call only, so a start that consults the hook
/// again sees a different answer.
fn traps_on_first_call(calls: &AtomicUsize) -> bool {
    calls.fetch_add(1, Ordering::SeqCst) == 0
}

/// [`ParentLinked`] with a first-call-only `trap_exit` hook, on the
/// synchronous typed home.
struct TypedParentLinked {
    observer: Pid,
}

impl TypedGenServer for TypedParentLinked {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn trap_exit() -> bool {
        traps_on_first_call(&TYPED_TRAP_EXIT_CALLS)
    }

    fn terminate(self, _reason: OwnedTerm, context: &mut ServiceContext<'_>) {
        dreamvm_host_runtime::internal_seams::node_core(context.node())
            .send(self.observer, &atom("terminated"))
            .expect("observer is alive");
    }
}

/// [`ParentLinked`] with an asynchronous call handler, so it runs on the
/// serialized service loop.
struct SerializedParentLinked {
    observer: Pid,
}

impl TypedGenServer for SerializedParentLinked {
    type Calls = dreamvm_host_runtime::async_calls!(Finish);
    type Cast = NoMessage;
    type Info = NoMessage;

    fn trap_exit() -> bool {
        traps_on_first_call(&SERIALIZED_TRAP_EXIT_CALLS)
    }

    fn terminate(self, _reason: OwnedTerm, context: &mut ServiceContext<'_>) {
        dreamvm_host_runtime::internal_seams::node_core(context.node())
            .send(self.observer, &atom("terminated"))
            .expect("observer is alive");
    }
}

impl dreamvm_host_runtime::AsyncHandleCall<Finish> for SerializedParentLinked {
    async fn handle_call(
        &mut self,
        _: Finish,
        _: &mut dreamvm_host_runtime::SerializedServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        TypedCallReply::Reply(atom("finished"))
    }
}

/// A raw gen_server that traps exits; its `terminate` tells the observer
/// its init arguments name.
struct RawParentLinked;

impl dreamvm_host_runtime::raw_gen_server::GenServer for RawParentLinked {
    type State = dreamvm_host_runtime::raw_gen_server::EtfTerm;

    fn init(
        observer: dreamvm_host_runtime::raw_gen_server::EtfTerm,
    ) -> Result<Self::State, dreamvm_host_runtime::raw_gen_server::EtfTerm> {
        Ok(observer)
    }

    fn handle_call(
        observer: Self::State,
        call: dreamvm_host_runtime::raw_gen_server::Call,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::CallReply<Self::State> {
        call.reply(dreamvm_host_runtime::raw_gen_server::EtfTerm::Nil, observer)
    }

    fn handle_cast(
        observer: Self::State,
        _: dreamvm_host_runtime::raw_gen_server::EtfTerm,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        dreamvm_host_runtime::raw_gen_server::Action::Continue { state: observer }
    }

    fn handle_info(
        observer: Self::State,
        _: dreamvm_host_runtime::raw_gen_server::EtfTerm,
        _: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) -> dreamvm_host_runtime::raw_gen_server::Action<Self::State> {
        dreamvm_host_runtime::raw_gen_server::Action::Continue { state: observer }
    }

    fn trap_exit() -> bool {
        traps_on_first_call(&RAW_TRAP_EXIT_CALLS)
    }

    fn terminate(
        _reason: &dreamvm_host_runtime::raw_gen_server::EtfTerm,
        observer: Self::State,
        context: &mut dreamvm_host_runtime::raw_gen_server::Context<'_>,
    ) {
        context
            .send(
                &observer,
                &dreamvm_host_runtime::raw_gen_server::EtfTerm::Atom(atom("terminated")),
            )
            .expect("observer is alive");
    }
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "suspended_parent_exit_typed",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation,
                |observer: &Pid| {
                    let observer = observer.clone();
                    ServiceSpec::typed(move || TypedParentLinked {
                        observer: observer.clone(),
                    })
                },
            )
        },
    }
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "suspended_parent_exit_serialized",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation,
                |observer: &Pid| {
                    let observer = observer.clone();
                    ServiceSpec::typed(move || SerializedParentLinked {
                        observer: observer.clone(),
                    })
                },
            )
        },
    }
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "suspended_parent_exit_raw",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation,
                |observer: &Pid| {
                    ServiceSpec::gen_server::<RawParentLinked>(
                        dreamvm_host_runtime::raw_gen_server::EtfTerm::Pid(observer.clone()),
                    )
                },
            )
        },
    }
}

/// A service `sys:suspend/1` suspended still stops through `terminate` on
/// its parent's `EXIT` once it traps exits: OTP's suspended loop takes the
/// parent's `EXIT` along with system messages (sys.erl `suspend_loop/6`).
#[test]
fn a_suspended_service_still_terminates_on_its_parent_exit_like_otp() {
    assert_eq!(
        otp_reference(
            "typed_stop_contract:suspended_parent_shutdown(\
             typed_stop_contract:start_linked_reference(true))"
        ),
        "{shutdown,[terminated]}",
        "OTP reference"
    );

    let vm = boot();
    for service in [
        "suspended_parent_exit_typed",
        "suspended_parent_exit_serialized",
        "suspended_parent_exit_raw",
    ] {
        let observed: (Atom, Vec<Atom>) = vm
            .node()
            .eval_blocking(
                "typed_stop_contract",
                "native_suspended_parent_shutdown",
                &[atom(service)],
                Duration::from_secs(10),
            )
            .expect("contract runs");
        assert_eq!(
            observed,
            (atom("shutdown"), vec![atom("terminated")]),
            "{service}"
        );
    }
    for (home, calls) in [
        ("typed", &TYPED_TRAP_EXIT_CALLS),
        ("serialized", &SERIALIZED_TRAP_EXIT_CALLS),
        ("raw", &RAW_TRAP_EXIT_CALLS),
    ] {
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "a {home} start reads the trap_exit hook once"
        );
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Panics in its call handler.
struct Exploding;

impl TypedGenServer for Exploding {
    type Calls = Explode;
    type Cast = NoMessage;
    type Info = NoMessage;
}

/// The request `explode`.
struct Explode;

impl BeamEncode for Explode {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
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

impl HandleCall<Explode> for Exploding {
    fn handle_call(
        &mut self,
        _: Explode,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        panic!("call callback panicked");
    }
}

/// An OTP server that exits with the same reason inside `handle_call`.
const OTP_CALL_CRASH: &str =
    "{{rust_panic,<<\"call callback panicked\">>},{rust_panic,<<\"call callback panicked\">>}}";

#[test]
fn a_panicking_typed_call_fails_a_stock_gen_server_call_like_an_otp_crash() {
    assert_eq!(
        otp_reference("typed_stop_contract:call_crash(reference, explode)"),
        OTP_CALL_CRASH
    );

    let vm = boot();
    let node = vm.node();
    node.spawn_service_blocking(ServiceSpec::typed(|| Exploding).named("exploding"))
        .expect("typed service starts");
    let (call_reason, down): ((Atom, String), (Atom, String)) = node
        .eval_blocking(
            "typed_stop_contract",
            "call_crash",
            &[atom("exploding"), atom("explode")],
            Duration::from_secs(10),
        )
        .expect("contract runs");
    let panic = (atom("rust_panic"), "call callback panicked".to_owned());
    assert_eq!(
        (call_reason, down),
        (panic.clone(), panic),
        "DREAM matches {OTP_CALL_CRASH}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

// ---------------------------------------------------------------------------
// `sys` requests reach a typed service as they reach a gen_server
// ---------------------------------------------------------------------------

/// Counts casts and replies with the count.
struct Tally {
    count: i64,
}

/// `count`: the number of casts handled so far.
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
        match Atom::decode_beam(dec, word)? {
            name if name.as_str() == "count" => Ok(Self),
            _ => Err(CoreDecodeError::WrongType {
                expected: "count",
                actual: "atom",
            }),
        }
    }
}

impl Request for Count {
    type Reply = i64;
}

impl TypedGenServer for Tally {
    type Calls = Count;
    type Cast = Atom;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        _cast: Atom,
        _context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        self.count += 1;
        dreamvm_host_runtime::TypedAction::Continue
    }
}

impl HandleCall<Count> for Tally {
    fn handle_call(&mut self, _: Count, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(self.count)
    }
}

fn sys<R: for<'a> BeamDecode<'a>>(
    node: &dreamvm_host_runtime::Node,
    function: &str,
    args: &[OwnedTerm],
) -> R {
    node.eval_blocking("sys", function, args, Duration::from_secs(10))
        .unwrap_or_else(|e| panic!("sys:{function} answers: {e}"))
}

#[test]
fn typed_services_answer_sys_like_a_gen_server() {
    let vm = boot();
    let node = vm.node();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(|| Tally { count: 0 }).named("tally"))
        .expect("typed service starts");
    let name = OwnedTerm::from_atom(atom("tally"));

    let ok: Atom = sys(node, "suspend", std::slice::from_ref(&name));
    assert_eq!(ok, atom("ok"));
    // While suspended, ordinary messages wait (sys.erl suspend_loop).
    service.cast_blocking(atom("bump")).expect("cast");
    let status: (Atom, Pid, (Atom, Atom), Vec<OwnedTerm>) =
        sys(node, "get_status", std::slice::from_ref(&name));
    assert_eq!(status.0, atom("status"));
    assert_eq!(status.1, service.pid());
    assert_eq!(status.2, (atom("module"), atom("dreamvm_native_service")));
    let [pdict, sys_state, parent, debug, misc] =
        <[OwnedTerm; 5]>::try_from(status.3).expect("[PDict, SysState, Parent, Debug, Misc]");
    assert!(!pdict.decode::<Vec<OwnedTerm>>().expect("PDict").is_empty());
    assert_eq!(
        [sys_state, parent, misc].map(|term| term.as_atom()),
        [
            Some(atom("suspended")),
            Some(atom("undefined")),
            Some(atom("$opaque"))
        ]
    );
    assert!(debug.decode::<Vec<OwnedTerm>>().expect("Debug").is_empty());
    let state: Atom = sys(node, "get_state", std::slice::from_ref(&name));
    assert_eq!(state, atom("$opaque"));

    let ok: Atom = sys(node, "resume", std::slice::from_ref(&name));
    assert_eq!(ok, atom("ok"));
    assert_eq!(
        service
            .call_blocking(Count, Duration::from_secs(5))
            .expect("call"),
        1
    );

    let ok: Atom = sys(
        node,
        "terminate",
        &[name, OwnedTerm::from_atom(atom("normal"))],
    );
    assert_eq!(ok, atom("ok"));
    // The reply precedes the exit (sys.erl handle_system_msg); a call after it
    // sees the service down.
    assert!(matches!(
        service.call_blocking(Count, Duration::from_secs(5)),
        Err(dreamvm_host_runtime::CallError::ServerDown(_))
    ));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

struct DormantCounter(i64);

impl dreamvm_host_runtime::TypedHibernate for DormantCounter {
    type Dormant = i64;

    fn hibernate(self) -> Self::Dormant {
        self.0
    }

    fn resume(dormant: Self::Dormant) -> Result<Self, OwnedTerm> {
        Ok(Self(dormant))
    }
}

impl TypedGenServer for DormantCounter {
    type Calls = Count;
    type Cast = Atom;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        cast: Atom,
        _: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        if cast == atom("bump") {
            self.0 += 1;
        }
        dreamvm_host_runtime::TypedAction::Hibernate
    }
}

impl HandleCall<Count> for DormantCounter {
    fn handle_call(&mut self, _: Count, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(self.0)
    }
}

#[test]
fn hibernating_service_spec_is_repeatable_and_once_spawns_work_directly() {
    let vm = boot();
    let node = vm.node();
    let spec = ServiceSpec::hibernating_typed(
        || DormantCounter(41),
        dreamvm_host_runtime::HibernateAfter::After(Duration::from_millis(5)),
    )
    .registered(atom("repeatable_hib_counter"));

    let handle = node
        .spawn_service_blocking(spec.clone())
        .expect("first spawn of hibernating_typed succeeds");
    assert_eq!(
        node.whereis("repeatable_hib_counter").map(|h| h.pid()),
        Some(handle.pid())
    );

    node.cast_blocking(atom("repeatable_hib_counter"), atom("bump"))
        .expect("cast registered hibernating service");
    let total: i64 = node
        .call_blocking(
            atom("repeatable_hib_counter"),
            Count,
            Duration::from_secs(5),
        )
        .expect("call registered hibernating service after wake");
    assert_eq!(total, 42);

    let second = node
        .spawn_service_blocking(spec.named("repeatable_hib_counter_2"))
        .expect("cloning a ServiceSpec spawns a fresh independent instance");
    assert_ne!(second.pid(), handle.pid());
    let second_total: i64 = node
        .call_blocking(
            atom("repeatable_hib_counter_2"),
            Count,
            Duration::from_secs(5),
        )
        .expect("call second hibernating service");
    assert_eq!(second_total, 41);

    let hib_once = node
        .spawn_hibernating_service_once_blocking(
            DormantCounter(10),
            dreamvm_host_runtime::HibernateAfter::After(Duration::from_millis(5)),
        )
        .expect("spawn_hibernating_service_once_blocking succeeds");
    let hib_once_val: i64 = hib_once
        .call_blocking(Count, Duration::from_secs(5))
        .expect("call direct hibernating once service");
    assert_eq!(hib_once_val, 10);

    let _plain = node
        .spawn_named_service_once_blocking(atom("once_plain_tally"), Tally { count: 7 })
        .expect("spawn_named_service_once_blocking succeeds");
    let plain_val: i64 = node
        .call_blocking(atom("once_plain_tally"), Count, Duration::from_secs(5))
        .expect("call registered one-shot service");
    assert_eq!(plain_val, 7);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// `log`: the info messages a [`TypedRecorder`] handled, in arrival order.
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
        match Atom::decode_beam(dec, word)? {
            name if name.as_str() == "log" => Ok(Self),
            _ => Err(CoreDecodeError::WrongType {
                expected: "log",
                actual: "atom",
            }),
        }
    }
}

impl Request for Log {
    type Reply = Vec<Atom>;
}

/// Records every atom info message.
struct TypedRecorder(Vec<Atom>);

impl TypedGenServer for TypedRecorder {
    type Calls = Log;
    type Cast = NoMessage;
    type Info = Atom;

    fn handle_info(
        &mut self,
        message: Atom,
        _context: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        self.0.push(message);
        dreamvm_host_runtime::TypedAction::Continue
    }
}

impl HandleCall<Log> for TypedRecorder {
    fn handle_call(
        &mut self,
        _: Log,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Vec<Atom>, Self> {
        TypedCallReply::Reply(self.0.clone())
    }
}

/// Mail that arrives while a typed service is suspended is handled after
/// `sys:resume/1`, in arrival order and ahead of later mail, as OTP's
/// suspended loop leaves it in the mailbox.
#[test]
fn a_resumed_typed_service_handles_deferred_mail_first_in_order() {
    let vm = boot();
    let node = vm.node();
    let recorder = node
        .spawn_service_blocking(
            ServiceSpec::typed(|| TypedRecorder(Vec::new())).named("typed_recorder"),
        )
        .expect("typed service starts");
    let name = OwnedTerm::from_atom(atom("typed_recorder"));
    let ok: Atom = sys(node, "suspend", std::slice::from_ref(&name));
    assert_eq!(ok, atom("ok"));
    for message in ["one", "two", "three"] {
        recorder.send_blocking(atom(message)).expect("send");
    }
    let ok: Atom = sys(node, "resume", std::slice::from_ref(&name));
    assert_eq!(ok, atom("ok"));
    // No other mail arrives: the service wakes itself for each deferred message.
    let log = recorder
        .call_blocking(Log, Duration::from_secs(5))
        .expect("log");
    assert_eq!(log, [atom("one"), atom("two"), atom("three")]);
    recorder.send_blocking(atom("four")).expect("send");
    let log = recorder
        .call_blocking(Log, Duration::from_secs(5))
        .expect("log");
    assert_eq!(log, [atom("one"), atom("two"), atom("three"), atom("four")]);
    drop(recorder);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A serialized service whose `terminate` panics.
struct PanickingTerminate;

impl TypedGenServer for PanickingTerminate {
    type Calls = dreamvm_host_runtime::async_calls!(Finish);
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, _reason: OwnedTerm, _context: &mut ServiceContext<'_>) {
        panic!("terminate panicked");
    }
}

impl dreamvm_host_runtime::AsyncHandleCall<Finish> for PanickingTerminate {
    async fn handle_call(
        &mut self,
        _: Finish,
        _: &mut dreamvm_host_runtime::SerializedServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        TypedCallReply::Reply(atom("finished"))
    }
}

/// Starts `spec` under `name`, casts it `bump` first when `cast_first`, ends
/// it with `sys:terminate(Name, normal)`, and returns the reason its monitor
/// reports.
fn sys_terminate_exit_reason(spec: ServiceSpec, name: &str, cast_first: bool) -> OwnedTerm {
    use dreamvm_host_runtime::{Delivery, ProcessSpec};

    let vm = boot();
    let node = vm.node();
    let service = node
        .spawn_service_blocking(spec.named(name))
        .expect("service starts");
    let (down_tx, down) = std::sync::mpsc::channel();
    let (armed_tx, armed) = std::sync::mpsc::channel();
    let target = service.pid();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        ctx.monitor(&target).expect("monitor");
        let _ = armed_tx.send(());
        while let Some(delivery) = ctx.recv::<OwnedTerm>().await {
            if let Delivery::Down { reason, .. } = delivery {
                let _ = down_tx.send(reason);
                break;
            }
        }
        Ok(())
    }))
    .expect("observer starts");
    armed
        .recv_timeout(Duration::from_secs(5))
        .expect("monitor armed");
    if cast_first {
        service.cast_blocking(atom("bump")).expect("cast");
    }
    let ok: Atom = sys(
        node,
        "terminate",
        &[
            OwnedTerm::from_atom(atom(name)),
            OwnedTerm::from_atom(atom("normal")),
        ],
    );
    assert_eq!(ok, atom("ok"));
    let reason = down
        .recv_timeout(Duration::from_secs(5))
        .expect("the service exits");
    drop(service);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    reason
}

/// `sys:terminate/2` on a serialized service whose `terminate` panics ends
/// it with the panic, as a stop on a receive timeout does.
#[test]
fn a_panicking_serialized_terminate_is_the_sys_terminate_exit_reason() {
    let reason = sys_terminate_exit_reason(
        ServiceSpec::typed(|| PanickingTerminate),
        "panicking_terminate",
        false,
    );
    let (tag, _message): (Atom, OwnedTerm) = reason.decode().expect("{rust_panic, Message}");
    assert_eq!(tag, atom("rust_panic"));
}

/// A synchronous service whose `terminate` panics.
struct SyncPanickingTerminate;

impl TypedGenServer for SyncPanickingTerminate {
    type Calls = Finish;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, _reason: OwnedTerm, _context: &mut ServiceContext<'_>) {
        panic!("terminate panicked");
    }
}

impl HandleCall<Finish> for SyncPanickingTerminate {
    fn handle_call(&mut self, _: Finish, _: &mut ServiceContext<'_>) -> TypedCallReply<Atom, Self> {
        TypedCallReply::Reply(atom("finished"))
    }
}

/// `sys:terminate/2` on a synchronous service whose `terminate` panics ends it
/// with the panic, as a stop from a callback does.
#[test]
fn a_panicking_sync_terminate_is_the_sys_terminate_exit_reason() {
    let reason = sys_terminate_exit_reason(
        ServiceSpec::typed(|| SyncPanickingTerminate),
        "sync_panicking_terminate",
        false,
    );
    let (tag, _message): (Atom, OwnedTerm) = reason.decode().expect("{rust_panic, Message}");
    assert_eq!(tag, atom("rust_panic"));
}

/// Hibernates after every cast and cannot be resumed.
struct UnresumableCounter;

impl dreamvm_host_runtime::TypedHibernate for UnresumableCounter {
    type Dormant = ();

    fn hibernate(self) -> Self::Dormant {}

    fn resume((): Self::Dormant) -> Result<Self, OwnedTerm> {
        Err(OwnedTerm::from_atom(atom("resume_failed")))
    }
}

impl TypedGenServer for UnresumableCounter {
    type Calls = Count;
    type Cast = Atom;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        _: Atom,
        _: &mut ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        dreamvm_host_runtime::TypedAction::Hibernate
    }
}

impl HandleCall<Count> for UnresumableCounter {
    fn handle_call(&mut self, _: Count, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(0)
    }
}

/// `sys:terminate/2` on a dormant service whose state does not resume exits
/// with the resume error, as `TypedHibernate::resume` documents.
#[test]
fn a_failed_resume_is_the_sys_terminate_exit_reason() {
    let reason = sys_terminate_exit_reason(
        ServiceSpec::hibernating_typed(
            || UnresumableCounter,
            dreamvm_host_runtime::HibernateAfter::Never,
        ),
        "unresumable_counter",
        // The cast makes the service go dormant before the request.
        true,
    );
    assert_eq!(reason.as_atom(), Some(atom("resume_failed")));
}

/// Atoms that look like the service's own internal messages are ordinary
/// mail when another process sends them.
#[test]
fn internal_looking_mail_reaches_a_typed_service() {
    let vm = boot();
    let node = vm.node();
    let recorder = node
        .spawn_service_blocking(ServiceSpec::typed(|| TypedRecorder(Vec::new())))
        .expect("typed service starts");
    for name in ["$dreamvm_gen_resume", "$dreamvm_gen_wake"] {
        recorder.send_blocking(atom(name)).expect("send");
    }
    let log = recorder
        .call_blocking(Log, Duration::from_secs(5))
        .expect("log");
    assert_eq!(
        log,
        [atom("$dreamvm_gen_resume"), atom("$dreamvm_gen_wake")]
    );
    drop(recorder);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
