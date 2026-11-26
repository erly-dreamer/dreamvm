//! Typed calls and exceptions over real fixtures, Rust services talking to the
//! sink, owner-bound resource lifecycles, and seed-deterministic simulation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{
    HandleCall, NoMessage, ServiceContext, ServiceStart, ShutdownOutcome, TypedAction,
    TypedCallReply, TypedGenServer,
};
use dreamvm_nif::{NifResource, OnOwnerDown, Resource};
use dreamvm_test::{
    Atom, Decode, Encode, EvalError, LiveVm, OwnedTerm, Pid, Request, SimVm, TestVmError, Vm,
    assert_deterministic_across_seeds, assert_resource_live_count, assert_resource_live_delta,
    live_resource_count, stub_server,
};

const STEP: Duration = Duration::from_millis(500);

fn small(value: i64) -> OwnedTerm {
    OwnedTerm::portable_small(value).expect("test value is a small integer")
}

#[test]
fn vm_calls_real_fixtures_and_reports_raised_exceptions() {
    let mut vm = Vm::new();
    vm.load_beam(dreamvm_test_support::fixtures::fixture_bytes("factorial"))
        .expect("factorial.beam loads");
    vm.load_beam(dreamvm_test_support::fixtures::fixture_bytes("arith"))
        .expect("arith.beam loads");

    let f0 = vm.call("factorial", "fact", &[small(0)]).expect("fact(0)");
    assert_eq!(vm.decode::<i64>(&f0).unwrap(), 1);

    // 20! exceeds the small-integer range, so the result is a bignum.
    let f20 = vm
        .call_with_timeout("factorial", "fact", &[small(20)], STEP * 4)
        .expect("fact(20) bignum");
    assert_eq!(vm.decode::<u64>(&f20).unwrap(), 2_432_902_008_176_640_000);

    let sum = vm
        .call("arith", "add", &[small(19), small(23)])
        .expect("arith:add(19, 23)");
    assert_eq!(vm.decode::<i64>(&sum).unwrap(), 42);

    // `arith:div_(10, 0)` raises `error:badarith` in real BEAM bytecode.
    let err = vm
        .call("arith", "div_", &[small(10), small(0)])
        .expect_err("division by zero must raise badarith");
    let TestVmError::Eval(EvalError::Raised { class, reason }) = &err else {
        panic!("expected a raised exception, got {err:?}");
    };
    assert_eq!(*class, dreamvm_nif::ExceptionClass::Error);
    assert_eq!(reason.decode::<Atom>().unwrap().as_str(), "badarith");
}

#[derive(Encode, Decode, Clone, Copy, Debug, PartialEq, Eq)]
#[term(tuple)]
struct MultiplyAndAccumulate {
    factor: i64,
}

impl Request for MultiplyAndAccumulate {
    type Reply = (i64, i64);
}

#[derive(Encode, Decode, Debug)]
#[term(tuple)]
struct Notify {
    value: i64,
}

impl Request for Notify {
    type Reply = i64;
}

/// A typed service that reports every call and cast to the test sink.
struct SinkNotifier {
    prefix: String,
    sink: Atom,
}

impl HandleCall<Notify> for SinkNotifier {
    fn handle_call(
        &mut self,
        request: Notify,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        let _ = context
            .node()
            .send_blocking(&self.sink, (self.prefix.clone(), request.value));
        TypedCallReply::Reply(request.value + 100)
    }
}

impl TypedGenServer for SinkNotifier {
    type Calls = Notify;
    type Cast = String;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        message: String,
        context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        let _ = context
            .node()
            .send_blocking(&self.sink, format!("{}:{message}", self.prefix));
        TypedAction::Continue
    }
}

#[test]
fn live_vm_hosts_stubs_services_and_beam_together() {
    let mut configured = Vm::new();
    configured
        .load_beam(dreamvm_test_support::fixtures::fixture_bytes("arith"))
        .expect("arith.beam loads");
    let live = LiveVm::start(configured).expect("LiveVm starts");

    assert_eq!(live.sink().as_str(), "dreamvm_test_sink");
    assert!(matches!(live.try_receive::<i64>(), Ok(None)));
    live.assert_no_message(Duration::from_millis(10));

    // A closure-backed stub keeps state across calls.
    let mut running_total = 10_i64;
    let stub = stub_server(&live, "acc_stub", move |request: MultiplyAndAccumulate| {
        let product = request.factor * 3;
        running_total += product;
        (product, running_total)
    })
    .expect("stub_server starts");

    let first = live
        .node()
        .call_blocking("acc_stub", MultiplyAndAccumulate { factor: 4 }, STEP)
        .expect("first stub call by name");
    assert_eq!(first, (12, 22));
    let second = stub
        .call_blocking(MultiplyAndAccumulate { factor: 5 }, STEP)
        .expect("second stub call by handle");
    assert_eq!(second, (15, 37));

    // A typed service sends heterogeneous messages to the sink.
    let notifier = live
        .node()
        .spawn_service_once_blocking(
            ServiceStart::typed(SinkNotifier {
                prefix: "svc".to_owned(),
                sink: live.sink(),
            })
            .named("notifier_svc"),
        )
        .expect("the notifier service starts");

    assert_eq!(
        notifier.call_blocking(Notify { value: 7 }, STEP).unwrap(),
        107
    );
    let reported: (String, i64) = live.assert_received_within(STEP);
    assert_eq!(reported, ("svc".to_owned(), 7));

    notifier
        .cast_blocking("hello-cast".to_owned())
        .expect("cast to the notifier");
    let reported: String = live.assert_received_within(STEP);
    assert_eq!(reported, "svc:hello-cast");

    // A direct send and a BEAM evaluation on the same running VM.
    live.node()
        .send_blocking(live.sink(), 999_i64)
        .expect("send to the sink");
    assert_eq!(live.receive::<i64>(STEP).unwrap(), 999);

    let product: i64 = live
        .node()
        .eval_blocking("arith", "mul", &[6_i64, 7_i64], STEP)
        .expect("live evaluation");
    assert_eq!(product, 42);

    assert_eq!(live.stop(), ShutdownOutcome::Drained);
}

struct TrackedResource {
    tag: i64,
    owner_down: Arc<AtomicBool>,
}

static TRACKED_RESOURCE_LIVE: AtomicUsize = AtomicUsize::new(0);

impl NifResource for TrackedResource {
    const RESOURCE_NAME: &'static str = "dreamvm_test_tracked_resource";

    fn live_count() -> &'static AtomicUsize {
        &TRACKED_RESOURCE_LIVE
    }
}

impl OnOwnerDown for TrackedResource {
    fn on_owner_down(&self, _owner: Pid) {
        self.owner_down.store(true, Ordering::SeqCst);
    }
}

#[derive(Encode, Decode)]
#[term(tuple)]
struct HandOff {
    tag: i64,
}

impl Request for HandOff {
    type Reply = bool;
}

/// Allocates an owner-bound resource, ships it to the sink, and stops, so the
/// resource outlives its owner.
struct ResourceOwnerService {
    sink: Atom,
    owner_down: Arc<AtomicBool>,
}

impl HandleCall<HandOff> for ResourceOwnerService {
    fn handle_call(
        &mut self,
        request: HandOff,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<bool, Self> {
        let resource = Resource::new_owned(
            TrackedResource {
                tag: request.tag,
                owner_down: Arc::clone(&self.owner_down),
            },
            context.resource_owner(),
        )
        .expect("the running service owns the resource");
        let sent = context.node().send_blocking(&self.sink, &resource).is_ok();
        TypedCallReply::stop(sent, "normal")
    }
}

impl TypedGenServer for ResourceOwnerService {
    type Calls = HandOff;
    type Cast = NoMessage;
    type Info = NoMessage;
}

#[test]
fn owner_bound_resource_survives_its_owner_and_is_released_once() {
    assert_resource_live_count::<TrackedResource>(0);
    let owner_down = Arc::new(AtomicBool::new(false));

    assert_resource_live_delta::<TrackedResource, _>(0, || {
        let live = LiveVm::new();
        let owner = live
            .node()
            .spawn_service_once_blocking(ServiceStart::typed(ResourceOwnerService {
                sink: live.sink(),
                owner_down: Arc::clone(&owner_down),
            }))
            .expect("the owning service starts");

        assert!(
            owner.call_blocking(HandOff { tag: 777 }, STEP).unwrap(),
            "the resource handle reached the sink"
        );

        // The owner stopped after replying; its owner-down hook runs.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !owner_down.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "on_owner_down must fire when the owning process exits"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        let received: Resource<TrackedResource> = live.assert_received_within(STEP);
        assert_eq!(received.with_value(|value| value.tag).unwrap(), 777);
        assert_eq!(live_resource_count::<TrackedResource>(), 1);

        drop(received);
        let _ = live.drain_resource_finalizers();
        assert_eq!(live.stop(), ShutdownOutcome::Drained);
    });

    assert_resource_live_count::<TrackedResource>(0);
}

#[test]
fn sim_vm_replays_deterministically_across_seeds() {
    let factorial = dreamvm_test_support::fixtures::fixture_bytes("factorial");
    let arith = dreamvm_test_support::fixtures::fixture_bytes("arith");

    let outcome = assert_deterministic_across_seeds(
        &[0xCAFE_0001, 0xCAFE_0002, 0xCAFE_0003],
        4,
        |sim: &mut SimVm| {
            sim.load_beam(factorial).expect("load factorial");
            sim.load_beam(arith).expect("load arith");
            sim.advance_timers_to(50);

            let f12: i64 = sim
                .call("factorial", "fact", &[12_i64], 500)
                .expect("simulated fact(12)");
            sim.call::<i64, i64>("arith", "mul", &[f12, 2], 500)
                .expect("simulated mul")
        },
    );

    assert_eq!(outcome, 479_001_600 * 2);
}

#[test]
fn sim_vm_reports_a_raised_exception() {
    let mut sim = SimVm::new(2, 7);
    sim.load_beam(dreamvm_test_support::fixtures::fixture_bytes("arith"))
        .expect("load arith");

    let err = sim
        .call::<i64, i64>("arith", "div_", &[10, 0], 500)
        .expect_err("division by zero raises");
    assert!(
        matches!(&err, TestVmError::Raised { class, reason } if class == "error" && reason == "badarith"),
        "expected error:badarith, got {err:?}"
    );
}

#[test]
fn sim_vm_renders_a_compound_raised_reason() {
    let mut sim = SimVm::new(2, 7);
    sim.load_beam(dreamvm_test_support::fixtures::fixture_bytes("exceptions"))
        .expect("load exceptions");

    // A non-atom reason large enough to leave the immediate forms: the
    // diagnostic must carry the reason term's structure and values, not the
    // detached term's storage metadata.
    let reason = OwnedTerm::encode(&(Atom::known("badmatch"), (1..=8).collect::<Vec<i64>>()))
        .expect("encode a compound reason");
    let err = sim
        .call::<OwnedTerm, i64>("exceptions", "raise_error", &[reason], 500)
        .expect_err("a raised compound reason fails the call");
    let TestVmError::Raised { class, reason } = &err else {
        panic!("expected a raised error, got {err:?}")
    };
    assert_eq!(class, "error");
    assert!(
        reason.contains("badmatch") && reason.contains('8'),
        "the diagnostic must render the reason term's structure and values, got {reason:?}"
    );
    assert!(
        !reason.contains("InlineWords") && !reason.contains("ProcessSlab"),
        "detached-term storage metadata must not leak into the diagnostic, got {reason:?}"
    );
}
