//! Integration tests for `dreamvm_test::core_test` exercising:
//! - `CoreTestVm` against real committed `.beam` fixtures (`factorial`, `arith`,
//!   bignum returns, and caught `badarith` exceptions),
//! - `CoreLiveTestVm` sink message assertions (`receive`, `try_receive`,
//!   `assert_received_within`, `ensure_no_message`),
//! - Closure-backed `stub_server` and stateful `spawn_service` (`CoreTypedService`),
//! - `CoreResource` live-count & `CoreOnOwnerDown` lifecycle assertions, and
//! - `CoreSimTestVm` + `assert_deterministic_across_seeds`.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_host_runtime::core_host::{
    CoreCallReply, CoreCastAction, CoreShutdownOutcome, CoreTypedService, GenCallFrom,
};
use dreamvm_resources::core_resource::{CoreOnOwnerDown, CorePid, CoreResource, NifResource};
use dreamvm_test::core_test::{
    BeamDecode, BeamEncode, CORE_SINK_NAME, CoreLiveTestVm, CoreRequest, CoreSimTestVm,
    CoreTestError, CoreTestVm, alloc_owned_resource, assert_deterministic_across_seeds,
    assert_resource_live_count, assert_resource_live_delta, eval_mfa, live_resource_count,
    stub_server,
};

#[test]
fn core_test_vm_evaluates_real_beam_fixtures_and_catches_exceptions() {
    let mut vm = CoreTestVm::new();
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
        .expect("factorial.beam loads");
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("arith.beam loads");

    let f0: i64 = vm
        .eval_mfa("factorial", "fact", &[0_i64])
        .expect("fact(0) succeeds");
    assert_eq!(f0, 1);

    let f10: i64 = eval_mfa(
        &vm,
        "factorial",
        "fact",
        &[10_i64],
        Duration::from_millis(500),
    )
    .expect("fact(10) succeeds");
    assert_eq!(f10, 3_628_800);

    // `20! = 2_432_902_008_176_640_000` exceeds `TAG_SMALL` (`i61`), exercising `HDR_BIG_INT`!
    let f20: u64 = vm
        .eval_mfa_with_timeout("factorial", "fact", &[20_i64], Duration::from_millis(500))
        .expect("fact(20) bignum succeeds");
    assert_eq!(f20, 2_432_902_008_176_640_000);

    let sum: i64 = vm
        .eval_mfa_with_timeout(
            "arith",
            "add",
            &[19_i64, 23_i64],
            Duration::from_millis(500),
        )
        .expect("arith:add(19, 23)");
    assert_eq!(sum, 42);

    // `arith:div_(10, 0)` raises `error:badarith` in real BEAM bytecode!
    let caught = vm
        .eval_mfa_caught::<i64, i64>("arith", "div_", &[10, 0], Duration::from_millis(500))
        .expect("eval_mfa_caught returns structured result");
    let err = caught.expect_err("division by zero must raise badarith");
    assert_eq!(err.class, "error");
    assert_eq!(err.reason_atom.as_deref(), Some("badarith"));
}

#[derive(BeamEncode, BeamDecode, Clone, Copy, Debug, PartialEq, Eq)]
struct MultiplyAndAccumulate {
    factor: i64,
}

impl CoreRequest for MultiplyAndAccumulate {
    type Reply = (i64, i64);
}

struct SinkNotifierService {
    prefix: String,
    sink_pid: dreamvm_core_word::RawWord,
}

impl CoreTypedService for SinkNotifierService {
    type CallReq = i64;
    type CallReply = i64;
    type CastMsg = String;

    fn handle_call(
        &mut self,
        _from: GenCallFrom,
        request: Self::CallReq,
        ctx: &mut dreamvm_host_runtime::core_host::CoreServiceCtx<'_>,
    ) -> CoreCallReply<Self::CallReply> {
        let _ = ctx.send(self.sink_pid, &(self.prefix.clone(), request));
        CoreCallReply::Reply(request + 100)
    }

    fn handle_cast(
        &mut self,
        msg: Self::CastMsg,
        ctx: &mut dreamvm_host_runtime::core_host::CoreServiceCtx<'_>,
    ) -> CoreCastAction {
        let _ = ctx.send(self.sink_pid, &format!("{}:{msg}", self.prefix));
        CoreCastAction::Continue
    }
}

#[test]
fn core_live_test_vm_stub_server_service_and_sink_assertions() {
    let mut builder = CoreTestVm::new();
    builder
        .load_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("arith.beam loads");
    let live = builder.start_live().expect("CoreLiveTestVm starts");

    assert_eq!(live.sink_name(), CORE_SINK_NAME);
    assert_eq!(live.try_receive::<i64>().expect("try_receive empty"), None);
    live.ensure_no_message(Duration::from_millis(10))
        .expect("sink initially quiet");

    // 1. Closure-backed `stub_server` mutating captured state across `$gen_call`s!
    let mut running_total = 10_i64;
    let stub = stub_server(&live, "acc_stub", move |req: MultiplyAndAccumulate| {
        let product = req.factor * 3;
        running_total += product;
        (product, running_total)
    })
    .expect("stub_server starts");

    let r1: (i64, i64) = live
        .node()
        .call_blocking(
            "acc_stub",
            &MultiplyAndAccumulate { factor: 4 },
            Duration::from_millis(500),
        )
        .expect("first stub call");
    assert_eq!(r1, (12, 22));

    let r2: (i64, i64) = stub
        .call_blocking(
            &MultiplyAndAccumulate { factor: 5 },
            Duration::from_millis(500),
        )
        .expect("second stub call via handle");
    assert_eq!(r2, (15, 37));

    // Duplicate registration under the same name fails cleanly.
    let dup = live.stub_server("acc_stub", |req: MultiplyAndAccumulate| (req.factor, 0));
    assert!(matches!(dup, Err(CoreTestError::Spawn(_))));

    // 2. Typed `CoreTypedService` emitting heterogeneous messages to the built-in sink!
    let svc = live
        .spawn_service(
            SinkNotifierService {
                prefix: "svc".to_owned(),
                sink_pid: live.sink_raw_pid(),
            },
            Some("notifier_svc"),
        )
        .expect("spawn_service succeeds");

    let reply: i64 = svc
        .call_blocking(&7_i64, Duration::from_millis(500))
        .expect("call notifier_svc");
    assert_eq!(reply, 107);

    let sink_ev1: (String, i64) = live.assert_received_within(Duration::from_millis(500));
    assert_eq!(sink_ev1, ("svc".to_owned(), 7));

    svc.cast(&"hello-cast".to_owned())
        .expect("cast to notifier_svc");
    let sink_ev2: String = live.assert_received_within(Duration::from_millis(500));
    assert_eq!(sink_ev2, "svc:hello-cast");

    // 3. Direct send + `.beam` evaluation on the same running `CoreLiveTestVm`!
    live.send_to_sink(&999_i64).expect("send_to_sink");
    assert_eq!(
        live.receive::<i64>(Duration::from_millis(500))
            .expect("receive 999"),
        999
    );

    let mul_out: i64 = live
        .eval_mfa("arith", "mul", &[6_i64, 7_i64], Duration::from_millis(500))
        .expect("live eval_mfa");
    assert_eq!(mul_out, 42);

    assert_eq!(live.stop(), CoreShutdownOutcome::Drained);
}

struct TrackedTestResource {
    tag: i64,
    owner_down_fired: Arc<AtomicBool>,
}

static TRACKED_TEST_RESOURCE_LIVE: AtomicUsize = AtomicUsize::new(0);

impl NifResource for TrackedTestResource {
    const RESOURCE_NAME: &'static str = "core_test_smoke_tracked_resource";

    fn live_count() -> &'static AtomicUsize {
        &TRACKED_TEST_RESOURCE_LIVE
    }
}

impl CoreOnOwnerDown for TrackedTestResource {
    fn on_owner_down(&self, _owner: CorePid) {
        self.owner_down_fired.store(true, Ordering::SeqCst);
    }
}

#[test]
fn core_test_resource_lifecycle_and_owner_down_assertions() {
    assert_resource_live_count::<TrackedTestResource>(0);

    let owner_down_flag = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&owner_down_flag);

    assert_resource_live_delta::<TrackedTestResource, _>(0, || {
        let live = CoreLiveTestVm::new().expect("CoreLiveTestVm boots");

        // Allocate an owner-bound resource inside a scoped process, verify live count = 1,
        // ship it through the test sink as an `HDR_COLD_HANDLE` term, and confirm
        // `on_owner_down` runs automatically as soon as `with_scoped_process` exits!
        live.with_scoped_process(|ctx| {
            let res = alloc_owned_resource(
                TrackedTestResource {
                    tag: 777,
                    owner_down_fired: Arc::clone(&flag_clone),
                },
                ctx.resource_owner(),
            )
            .expect("alloc_owned_resource");
            assert_eq!(live_resource_count::<TrackedTestResource>(), 1);
            assert!(!flag_clone.load(Ordering::SeqCst));

            ctx.send(CORE_SINK_NAME, &res)
                .expect("send CoreResource handle to sink");
        })
        .expect("with_scoped_process succeeds");

        assert!(
            owner_down_flag.load(Ordering::SeqCst),
            "on_owner_down must fire when owning scoped process exits"
        );

        let received: CoreResource<TrackedTestResource> =
            live.assert_received_within(Duration::from_millis(500));
        let tag = received
            .with_value(|v| v.tag)
            .expect("resource payload accessible while handle held");
        assert_eq!(tag, 777);
        assert_eq!(live_resource_count::<TrackedTestResource>(), 1);

        drop(received);
        assert_eq!(live.stop(), CoreShutdownOutcome::Drained);
    });

    assert_resource_live_count::<TrackedTestResource>(0);
}

#[test]
fn core_sim_test_vm_replays_deterministically_across_seeds() {
    let fact_bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let arith_bytes = dreamvm_test_fixtures::fixture_bytes("arith");

    let outcome = assert_deterministic_across_seeds(
        &[0xCAFE_0001, 0xCAFE_0002, 0xCAFE_0003],
        4,
        |sim: &mut CoreSimTestVm| {
            sim.load_beam(fact_bytes).expect("load factorial");
            sim.load_beam(arith_bytes).expect("load arith");
            sim.advance_timers_to(50);

            let f12: i64 = sim
                .eval_mfa("factorial", "fact", &[12_i64], 500)
                .expect("sim fact(12)");
            let prod: i64 = sim
                .eval_mfa("arith", "mul", &[f12, 2_i64], 500)
                .expect("sim mul");
            prod
        },
    );

    assert_eq!(outcome, 479_001_600 * 2);
}
