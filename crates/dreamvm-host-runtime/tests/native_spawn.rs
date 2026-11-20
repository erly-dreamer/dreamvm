//! BEAM code starts registered Rust services through `dreamvm:spawn_native/2,3`.
//!
//! The committed `native_spawn_contract` bytecode calls the public BIFs; this
//! test binary links the `typed_planner` registration it expects.

#![cfg(feature = "beam")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    CompiledNativeChildRegistration, EvalError, HandleCall, ServiceContext, ServiceSpec,
    ShutdownOutcome, TypedCallReply, TypedGenServer, Vm, VmConfig, atom,
    prepare_registered_service,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnDecoder,
};
use dreamvm_resources::core_resource::CoreResource;
use erly_symbols::Atom;

/// `gen_server:call(Planner, ping)` returns the planner's initial value.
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
    type Reply = i64;
}

struct Planner {
    value: i64,
}

impl TypedGenServer for Planner {
    type Calls = Ping;
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;
}

impl HandleCall<Ping> for Planner {
    fn handle_call(&mut self, _: Ping, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(self.value)
    }
}

fn planner(value: &i64) -> ServiceSpec {
    let value = *value;
    ServiceSpec::typed_with_init(move |_| {
        if value < 0 {
            Err("negative_plan".to_owned())
        } else {
            Ok(Planner { value })
        }
    })
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "typed_planner",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation, planner,
            )
        },
    }
}

/// Released by the test once it has observed the scheduler running meanwhile.
static SLOW_RELEASE: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>> =
    std::sync::Mutex::new(None);

fn slow_planner(_: &Atom) -> ServiceSpec {
    ServiceSpec::typed_with_init(move |_| {
        let release = SLOW_RELEASE.lock().unwrap().take().expect("one slow start");
        release.recv().expect("the test releases initialization");
        Planner { value: 0 }
    })
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "slow_planner",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation, slow_planner,
            )
        },
    }
}

/// `gen_server:call(Service, get)` returns the service's initialization graph.
struct Get;

impl BeamEncode for Get {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("get").encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for Get {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        match Atom::decode_beam(dec, word)? {
            name if name.as_str() == "get" => Ok(Self),
            _ => Err(CoreDecodeError::WrongType {
                expected: "get",
                actual: "atom",
            }),
        }
    }
}

impl Request for Get {
    type Reply = OwnedTerm;
}

struct GraphService {
    graph: OwnedTerm,
}

impl TypedGenServer for GraphService {
    type Calls = Get;
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;
}

impl HandleCall<Get> for GraphService {
    fn handle_call(
        &mut self,
        _: Get,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm, Self> {
        TypedCallReply::Reply(self.graph.clone())
    }
}

fn graph_service(graph: &OwnedTerm) -> ServiceSpec {
    let graph = graph.clone();
    ServiceSpec::typed(move || GraphService {
        graph: graph.clone(),
    })
}

fn graph_rejection(graph: &OwnedTerm) -> ServiceSpec {
    let graph = graph.clone();
    ServiceSpec::typed(move || Err::<GraphService, _>((atom("rejected"), graph.clone())))
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "native_graph_service",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation, graph_service,
            )
        },
    }
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "native_graph_rejection",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation, graph_rejection,
            )
        },
    }
}

struct GraphResource {
    drops: Arc<AtomicUsize>,
}

impl Drop for GraphResource {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn boot() -> Vm {
    Vm::start_blocking(
        VmConfig::new().with_beam_bytes(
            dreamvm_test_fixtures::fixture_bytes("native_spawn_contract").to_vec(),
        ),
    )
    .expect("VM boots with the contract fixture")
}

#[test]
fn beam_starts_registered_rust_service_and_observes_start_failures() {
    let vm = boot();
    let node = vm.node();

    let (started, constructor_error, constructor_cleanup, decode_error, decode_cleanup): (
        bool,
        (Atom, String),
        Atom,
        (Atom, Atom),
        Atom,
    ) = node
        .eval_blocking(
            "native_spawn_contract",
            "run",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("contract runs");
    assert!(started, "spawn_native/2 returns {{ok, Pid}}");
    assert_eq!(
        constructor_error,
        (atom("error"), "negative_plan".to_owned())
    );
    assert_eq!(constructor_cleanup, atom("undefined"));
    assert_eq!(decode_error, (atom("error"), atom("badarg")));
    assert_eq!(decode_cleanup, atom("undefined"));

    // spawn_native/2 registers the child under its type name, and the child
    // outlives the caller's normal exit.
    let value = node
        .call_blocking("typed_planner", Ping, Duration::from_secs(5))
        .expect("the registered service answers");
    assert_eq!(value, 7);

    // A BEAM-started child belongs to its BEAM owner, not to `Vm::stop`.
    let planner = node.whereis("typed_planner").expect("still registered");
    assert!(planner.exit("shutdown"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn unknown_native_type_raises_and_registers_nothing() {
    let vm = boot();
    let outcome: Result<Atom, EvalError> = vm.node().eval_blocking(
        "dreamvm",
        "spawn_native",
        &[
            atom("no_such_native_type"),
            atom("init"),
            atom("no_such_name"),
        ],
        Duration::from_secs(5),
    );
    let Err(EvalError::Raised { class, reason }) = outcome else {
        panic!("an unknown type raises, got {outcome:?}");
    };
    assert_eq!(class.as_str(), "error");
    let (tag, requested, _known): (Atom, Atom, dreamvm_nif::core_codec::OwnedTerm) = reason
        .decode()
        .expect("{unknown_native_type, Type, KnownTypes}");
    assert_eq!(
        (tag, requested),
        (atom("unknown_native_type"), atom("no_such_native_type"))
    );
    let unregistered: Atom = vm
        .node()
        .eval_blocking(
            "erlang",
            "whereis",
            &[atom("no_such_name")],
            Duration::from_secs(5),
        )
        .expect("whereis answers");
    assert_eq!(unregistered, atom("undefined"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn initialization_runs_off_the_calling_scheduler() {
    let (release, released) = std::sync::mpsc::channel();
    *SLOW_RELEASE.lock().unwrap() = Some(released);
    let vm =
        Vm::start_blocking(VmConfig::new().schedulers(1).with_beam_bytes(
            dreamvm_test_fixtures::fixture_bytes("native_spawn_contract").to_vec(),
        ))
        .expect("single-scheduler VM boots");
    let node = vm.node().clone();
    let starter = std::thread::spawn(move || {
        let started: (Atom, RawWord) = node
            .eval_blocking(
                "dreamvm",
                "spawn_native",
                &[atom("slow_planner"), atom("ignored"), atom("slow_planner")],
                Duration::from_secs(10),
            )
            .expect("spawn_native returns after initialization");
        started.0
    });

    // Once the initializer is blocked, other BEAM work still runs on the
    // only scheduler: the caller waits in `receive`, not inside the BIF.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while SLOW_RELEASE.lock().unwrap().is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "initialization starts"
        );
        std::thread::yield_now();
    }
    // As with OTP's gen:start, the name already belongs to the initializing child.
    let _owner: erly_symbols::Pid = vm
        .node()
        .eval_blocking(
            "erlang",
            "whereis",
            &[atom("slow_planner")],
            Duration::from_secs(2),
        )
        .expect("the scheduler keeps running during Rust initialization");
    release.send(()).expect("initializer waits");
    assert_eq!(starter.join().expect("starter"), atom("ok"));
    let planner = vm
        .node()
        .whereis("slow_planner")
        .expect("registered after init");
    assert!(planner.exit("shutdown"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn initialization_graph_and_failure_reason_round_trip_exactly() {
    let vm = boot();
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = CoreResource::new_unregistered(GraphResource {
        drops: Arc::clone(&drops),
    });
    // The contract passes a map holding the resource, a closure, nested
    // references and a large binary through both registrations. It checks the
    // live service returns the identical graph, the rejection reason is
    // `{rejected, Graph}`, the failed name stays free, an occupied name is
    // `already_started`, and an unknown type raises with the caller's frame.
    let observed: bool = vm
        .node()
        .eval_blocking(
            "native_spawn_contract",
            "native_graph_contract",
            std::slice::from_ref(&resource),
            Duration::from_secs(5),
        )
        .expect("graph contract runs");
    assert!(observed);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        0,
        "the resource is still shared"
    );

    // A process handle keeps its VM's tables alive, so release it before the VM.
    let live = vm
        .node()
        .whereis("native_graph_live")
        .expect("live graph service");
    assert!(live.exit("shutdown"));
    drop(live);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    drop(resource);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "the resource retires once after the service and the failure reason"
    );
}

/// A BIF registered in the `dreamvm` module next to the loaded `dreamvm`
/// support module, which exports only `spawn_native/2,3`.
fn probe_dreamvm_bif<'call>(
    env: &mut dreamvm_core_bif::registry::CoreBifEnv<'_, 'call, '_>,
    _args: &[dreamvm_core_bif::BifVal<'call>],
) -> dreamvm_core_bif::BifRet<'call> {
    let probed = env.ctx.brand_raw(RawWord::atom(env.atoms.intern("probed")));
    dreamvm_core_bif::BifRet::ok(probed)
}

inventory::submit! {
    dreamvm_core_bif::registry::CoreBifRegistration {
        module: "dreamvm",
        function: "native_spawn_probe",
        arity: 0,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: probe_dreamvm_bif,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::probe_dreamvm_bif"),
    }
}

#[test]
fn the_dreamvm_module_does_not_shadow_other_dreamvm_bifs() {
    let vm = boot();
    let probed: Atom = vm
        .node()
        .eval_blocking(
            "dreamvm",
            "native_spawn_probe",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("a BIF-registered dreamvm function still resolves");
    assert_eq!(probed, atom("probed"));
    let outcome: Result<Atom, EvalError> = vm.node().eval_blocking(
        "dreamvm",
        "spawn_native",
        &[
            atom("no_such_native_type"),
            atom("init"),
            atom("no_such_name"),
        ],
        Duration::from_secs(5),
    );
    assert!(matches!(outcome, Err(EvalError::Raised { .. })));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
