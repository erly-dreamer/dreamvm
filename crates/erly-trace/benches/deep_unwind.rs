//! Deep fprof call-stack unwind benchmark.

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use erly_trace::fprof::{FprofAnalysis, FprofEvent};
use erly_symbols::{Atom, Mfa, Pid};
use erly_trace::events::Timestamp;

fn timestamp(micro_seconds: u32) -> Timestamp {
    Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 0,
        micro_seconds,
    }
}

fn events(depth: usize) -> Vec<FprofEvent> {
    let pid = Pid::new(Atom::known("nonode@nohost"), 1, 0, 1);
    let functions: Vec<Mfa> = (0..depth)
        .map(|index| Mfa {
            module: Atom::known("bench"),
            function: format!("f{index}")
                .parse()
                .expect("benchmark function atom is valid"),
            arity: 0,
        })
        .collect();
    let mut events = Vec::with_capacity(depth + 1);
    for (index, callee) in functions.iter().enumerate() {
        events.push(FprofEvent::Call {
            pid: pid.clone(),
            callee: callee.clone(),
            caller: index.checked_sub(1).map(|caller| functions[caller].clone()),
            timestamp: timestamp(index as u32),
        });
    }
    events.push(FprofEvent::ReturnTo {
        pid,
        target: None,
        timestamp: timestamp(depth as u32),
    });
    events
}

fn bench_deep_unwind(c: &mut Criterion) {
    let mut group = c.benchmark_group("fprof_deep_unwind");
    for depth in [64, 2_048] {
        let events = events(depth);
        group.throughput(Throughput::Elements(depth as u64));
        group.bench_with_input(BenchmarkId::from_parameter(depth), &events, |b, events| {
            b.iter(|| {
                std::hint::black_box(
                    FprofAnalysis::compute(std::hint::black_box(events))
                        .expect("benchmark trace is well formed"),
                );
            });
        });
    }
    group.finish();
}

criterion_group!(benches, bench_deep_unwind);
criterion_main!(benches);
