// Criterion benchmark: the off-VM `Node::eval` round-trip on the LANDED path
// (v0.8 C3).
//
// Workload: a persistent `SchedulerRuntime` with the `arith` fixture loaded; the bench
// thread (the off-VM caller) drives
// `Node::eval_blocking("arith", "add", [a, b], timeout)`
// while the scheduler thread runs the eval. Each iteration exercises the whole
// eval seam:
//   - push `HostOp::Eval` onto the bounded external-ingress lane + poke the
//     idle-wake `Notify` (so the parked scheduler drains within one loop trip,
//     not the <=1ms backstop);
//   - register the channel alias, spawn the transient BEAM-visible runner, run
//     `arith:add/2`, route `{Ref, Outcome}` back through the alias;
//   - decode the reply into an `i64` on the caller thread.
//
// This is a WALL-time landed-path data point + a regression guard for the eval
// hop. The `06-imports.md` 0.8-0.9x cost figure is an instructions:u ratio vs
// the resident gen_call hop (the counters-not-wall discipline); re-pinning THAT
// number is a `perf stat` A/B over this same workload vs `gen_server_ping_pong`,
// a perf-harness follow-on -- not a criterion wall number.

#![allow(missing_docs)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm::Vm;
use dreamvm_host_runtime::SchedulerRuntime;

fn bench_eval_roundtrip(c: &mut Criterion) {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("arith.beam must load");
    let scheduler = vm
        .build_persistent_scheduler()
        .expect("scheduler seed activation");
    let runtime = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
    let node = runtime.node().clone();

    c.bench_function("eval_roundtrip/arith_add", |b| {
        b.iter(|| {
            let result: i64 = node
                .eval_blocking(
                    "arith",
                    "add",
                    black_box(&[20_i64, 22]),
                    Duration::from_secs(1),
                )
                .expect("arith:add/2 eval must not fail");
            black_box(result);
        });
    });

    drop(runtime);
}

criterion_group!(benches, bench_eval_roundtrip);
criterion_main!(benches);
