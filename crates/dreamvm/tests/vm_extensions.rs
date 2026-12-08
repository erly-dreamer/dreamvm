//! Every kind of native function reads the VM's extensions and clocks, through the public
//! `dreamvm` facade.

#![cfg(all(feature = "actors", feature = "beam-core", feature = "fiber"))]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm::bif::{
    AtomMapSchema, BifAsyncCtx, BifCallError, BifEnv, BifErr, BifFiberCtx, BifRet, BifThreadCtx,
    BifVal, bif,
};
use dreamvm::codec::Bytes;
use dreamvm::prelude::*;
use dreamvm::sandbox::{ClockEntropyProvider, ScriptSandbox};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Offset(i64);

struct Point(AtomMapSchema);

fn add(offset: Option<Arc<Offset>>, n: i64) -> Option<i64> {
    offset.map(|offset| n + offset.0)
}

#[bif(module = "vm_extensions")]
async fn add_async(cx: &mut BifAsyncCtx<'_>, n: i64) -> Result<Option<i64>, BifCallError> {
    Ok(add(cx.extension(), n))
}

#[bif(module = "vm_extensions", schedule = "fiber")]
fn add_fiber(cx: &mut BifFiberCtx<'_>, n: i64) -> Result<Option<i64>, BifCallError> {
    Ok(add(cx.extension(), n))
}

#[bif(module = "vm_extensions", schedule = "thread")]
fn add_thread(cx: &mut BifThreadCtx<'_>, n: i64) -> Result<Option<i64>, BifCallError> {
    Ok(add(cx.extension(), n))
}

#[bif(raw, module = "vm_extensions", arity = 2)]
fn point<'call>(env: &mut BifEnv<'_, 'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    let Some(point) = env.extension::<Point>() else {
        return BifRet::err(BifErr::BadArg);
    };
    match env.alloc_map_with_schema_input_order(&point.0, args) {
        Ok(map) => BifRet::ok(map),
        Err(err) => BifRet::err(err),
    }
}

#[derive(Default)]
struct ClockSamples(Mutex<Vec<i64>>);

/// Records what both public clock interfaces read in this call.
#[bif(raw, module = "vm_extensions", arity = 0)]
fn sample_clocks<'call>(env: &mut BifEnv<'_, 'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    let Some(samples) = env.extension::<ClockSamples>() else {
        return BifRet::err(BifErr::BadArg);
    };
    samples.0.lock().expect("samples").extend([
        env.monotonic_ns(),
        dreamvm::time::monotonic_ns(),
        env.system_time_ns(),
        dreamvm::time::system_time_ns(),
        i64::try_from(env.elapsed_monotonic_ns()).expect("elapsed"),
        i64::try_from(dreamvm::time::elapsed_monotonic_ns()).expect("elapsed"),
    ]);
    match env.tuple(args) {
        Ok(empty) => BifRet::ok(empty),
        Err(err) => BifRet::err(err),
    }
}

#[test]
fn native_functions_read_the_sandbox_clock() {
    const SECOND: i64 = 1_000_000_000;
    let samples = Arc::new(ClockSamples::default());
    let mut sandbox = ScriptSandbox::builder()
        .with_clock_entropy(ClockEntropyProvider::CoarsenedClock {
            resolution_ns: SECOND as u64,
        })
        .with_extension_arc(Arc::clone(&samples))
        .build()
        .expect("sandbox");
    assert!(Arc::ptr_eq(
        &samples,
        &sandbox.try_extension::<ClockSamples>().unwrap().unwrap()
    ));
    let (): () = sandbox
        .eval_call("vm_extensions", "sample_clocks", (), 10_000)
        .expect("sample clocks");
    let seen = samples.0.lock().expect("samples").clone();
    assert_eq!(seen.len(), 6);
    assert!(seen.iter().all(|ns| ns % SECOND == 0), "{seen:?}");

    // Outside the sandbox the same functions read the host clock.
    let host = [(); 8].map(|()| dreamvm::time::system_time_ns());
    assert!(host.iter().any(|ns| ns % SECOND != 0), "{host:?}");

    let weak = Arc::downgrade(&samples);
    drop((samples, sandbox));
    assert!(weak.upgrade().is_none(), "the sandbox drops its extensions");
}

#[test]
fn native_functions_read_their_own_vms_extensions() {
    let start = |offset| {
        Vm::start_blocking(
            VmConfig::new()
                .with_extension(Offset(offset))
                .with_extension_init(|ctx| {
                    assert!(ctx.extension::<Offset>().is_some());
                    ctx.pin_atom_map_schema(&[atom("y"), atom("x")]).map(Point)
                }),
        )
        .expect("VM")
    };
    let vms = [(start(10), 10), (start(20), 20)];
    for (vm, offset) in &vms {
        for function in ["add_async", "add_fiber", "add_thread"] {
            let sum: Option<i64> = vm
                .node()
                .eval_blocking("vm_extensions", function, [1_i64], TIMEOUT)
                .expect(function);
            assert_eq!(sum, Some(1 + offset), "{function}");
        }
    }

    let node = vms[0].0.node();
    let map: BTreeMap<Atom, i64> = node
        .eval_blocking("vm_extensions", "point", [1_i64, 2], TIMEOUT)
        .expect("point");
    assert_eq!(map, BTreeMap::from([(atom("y"), 1), (atom("x"), 2)]));
    for (vm, _) in vms {
        let _ = vm.stop_blocking();
    }
}

#[test]
fn process_homes_read_the_same_vm_extension() {
    let vm = Vm::start_blocking(VmConfig::new().with_extension(Offset(23))).unwrap();
    let node = vm.node();
    let (tx, rx) = std::sync::mpsc::channel();

    let report = tx.clone();
    node.spawn_process_blocking(ProcessSpec::async_task(move |cx| async move {
        report
            .send(cx.extension::<Offset>().map(|value| value.0))
            .unwrap();
        Ok(())
    }))
    .unwrap();

    let report = tx.clone();
    node.spawn_process_blocking(ProcessSpec::thread(move |cx| {
        report
            .send(cx.try_extension::<Offset>().unwrap().map(|value| value.0))
            .unwrap();
        Ok(())
    }))
    .unwrap();

    node.spawn_process_blocking(ProcessSpec::fiber(move |cx| {
        let own = cx.extension::<Offset>().unwrap();
        let host = cx.node().extension::<Offset>().unwrap();
        assert!(Arc::ptr_eq(&own, &host));
        tx.send(Some(own.0)).unwrap();
        Ok(())
    }))
    .unwrap();

    for value in [23, 23, 23] {
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), Some(value));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn memory_snapshot_tracks_only_the_vm_which_allocated() {
    let make = || Vm::start_blocking(VmConfig::new().track_memory(true)).unwrap();
    let first = make();
    let second = make();
    let before = first.node().memory_snapshot().unwrap();
    let other = second.node().memory_snapshot().unwrap();

    let value: Bytes = first
        .node()
        .eval_blocking(
            "binary",
            "copy",
            (Bytes::from(vec![0]), 512 * 1024_i64),
            TIMEOUT,
        )
        .unwrap();
    assert_eq!(value.len(), 512 * 1024);
    let after = first.node().memory_snapshot().unwrap();
    assert!(after.binary_peak_bytes >= before.binary_peak_bytes + value.len());
    assert_eq!(
        second.node().memory_snapshot().unwrap().binary_peak_bytes,
        other.binary_peak_bytes
    );

    let untracked = Vm::start_blocking(VmConfig::new()).unwrap();
    assert!(untracked.node().memory_snapshot().is_none());
    let limited = Vm::start_blocking(VmConfig::new().max_memory(64 * 1024 * 1024)).unwrap();
    assert!(limited.node().memory_snapshot().is_some());
    for vm in [first, second, untracked, limited] {
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}

#[test]
fn service_contexts_read_the_same_vm_extension() {
    #[derive(Encode, Decode, Request)]
    #[term(tuple)]
    #[reply(i64)]
    struct ReadOffset {}

    struct Direct(i64);
    impl TypedGenServer for Direct {
        type Calls = ReadOffset;
        type Cast = NoMessage;
        type Info = NoMessage;
    }
    impl HandleCall<ReadOffset> for Direct {
        fn handle_call(
            &mut self,
            _: ReadOffset,
            cx: &mut ServiceContext<'_>,
        ) -> TypedCallReply<i64, Self> {
            assert_eq!(cx.try_extension::<Offset>().unwrap().unwrap().0, self.0);
            TypedCallReply::Reply(self.0)
        }
    }

    struct Serialized;
    impl TypedGenServer for Serialized {
        type Calls = AsyncCall<ReadOffset>;
        type Cast = NoMessage;
        type Info = NoMessage;
    }
    impl AsyncHandleCall<ReadOffset> for Serialized {
        async fn handle_call(
            &mut self,
            _: ReadOffset,
            cx: &mut SerializedServiceContext<'_>,
        ) -> TypedCallReply<i64, Self> {
            TypedCallReply::Reply(cx.extension::<Offset>().unwrap().0)
        }
    }

    let vm = Vm::start_blocking(VmConfig::new().with_extension(Offset(23))).unwrap();
    let node = vm.node();
    let direct = node
        .spawn_service_blocking(ServiceSpec::typed_with_init(|cx| {
            Direct(cx.extension::<Offset>().unwrap().0)
        }))
        .unwrap();
    let serialized = node
        .spawn_service_blocking(ServiceSpec::typed(|| Serialized))
        .unwrap();
    for handle in [direct, serialized] {
        assert_eq!(handle.call_blocking(ReadOffset {}, TIMEOUT).unwrap(), 23);
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
