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
use dreamvm::prelude::*;
use dreamvm::sandbox::{ClockEntropyProvider, ScriptSandbox};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Offset(i64);

struct Point(AtomMapSchema);

fn add(offset: Option<Arc<Offset>>, n: i64) -> Option<i64> {
    offset.map(|offset| n + offset.0)
}

#[bif(module = "vm_extensions", typed)]
async fn add_async(cx: &mut BifAsyncCtx<'_>, n: i64) -> Result<Option<i64>, BifCallError> {
    Ok(add(cx.extension(), n))
}

#[bif(module = "vm_extensions", typed, schedule = "fiber")]
fn add_fiber(cx: &mut BifFiberCtx<'_>, n: i64) -> Result<Option<i64>, BifCallError> {
    Ok(add(cx.extension(), n))
}

#[bif(module = "vm_extensions", typed, schedule = "thread")]
fn add_thread(cx: &mut BifThreadCtx<'_>, n: i64) -> Result<Option<i64>, BifCallError> {
    Ok(add(cx.extension(), n))
}

#[bif(module = "vm_extensions", arity = 2)]
fn point<'ctx, 'call, 'vm>(
    env: &mut BifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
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
#[bif(module = "vm_extensions", arity = 0)]
fn sample_clocks<'ctx, 'call, 'vm>(
    env: &mut BifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(samples) = env.extension::<ClockSamples>() else {
        return BifRet::err(BifErr::BadArg);
    };
    samples.0.lock().expect("samples").extend([
        env.ctx.monotonic_ns(),
        dreamvm::time::monotonic_ns(),
        env.ctx.system_time_ns(),
        dreamvm::time::system_time_ns(),
        i64::try_from(env.ctx.elapsed_monotonic_ns()).expect("elapsed"),
        i64::try_from(dreamvm::time::elapsed_monotonic_ns()).expect("elapsed"),
    ]);
    match env.alloc_tuple_val(args) {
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
        .with_extension(Arc::clone(&samples))
        .build()
        .expect("sandbox");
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
        Vm::start_blocking(VmConfig::new().with_extension(Arc::new(Offset(offset)))).expect("VM")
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
    let schema = node
        .pin_atom_map_schema(&[atom("y"), atom("x")])
        .expect("schema");
    node.insert_extension(Point(schema)).expect("VM runs");
    let map: BTreeMap<Atom, i64> = node
        .eval_blocking("vm_extensions", "point", [1_i64, 2], TIMEOUT)
        .expect("point");
    assert_eq!(map, BTreeMap::from([(atom("y"), 1), (atom("x"), 2)]));
    for (vm, _) in vms {
        let _ = vm.stop_blocking();
    }
}
