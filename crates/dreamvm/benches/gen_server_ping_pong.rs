// Criterion benchmark: gen_server ping-pong round-trip latency.
//
// Workload: a driver process starts a g1_counter gen_server and sends N
// `increment` calls via `gen_server:call/2`, then reads the final count and
// stops the server. Each round-trip exercises:
//   - gen_server:call/2 send path (cast to mailbox + selective receive)
//   - handle_call/3 dispatch in the gen_server loop
//   - reply path (gen_server:reply/2 back to the calling process)
//
// Fixture: `crates/dreamvm-test-fixtures/sources/ping_pong_bench.erl`
//   ping_pong_bench:run(N) -> FinalCount  (FinalCount = N on success)
//
// OTP behaviour stack required:
//   g1_counter, gen_server, gen, proc_lib, sys, logger, logger_config,
//   logger_backend, logger_filters, error_logger, maps, lists.
//
// Sizes measured:
//   gen_server_ping_pong/n10    -- 10 round-trips
//   gen_server_ping_pong/n100   -- 100 round-trips
//   gen_server_ping_pong/n1000  -- 1000 round-trips
//
// Performance budget: within 1.5x C BEAM for per-call latency.
//   C BEAM baseline: TODO -- add `scripts/perf-throughput.sh` ping-pong timer.
//   See `docs/perf/status.md`.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm::{OwnedTerm, Vm};

// ---------------------------------------------------------------------------
// Vm setup (outside the timed region)
// ---------------------------------------------------------------------------

/// Load the full module set needed for gen_server end-to-end.
///
/// Mirrors `build_gen_server_vm` from `crates/dreamvm/src/lib.rs` (the
/// production acceptance test helper). The driver module `ping_pong_bench`
/// is added on top.
fn build_ping_pong_vm() -> Vm {
    let mut vm = Vm::new();

    // Benchmark driver + callback module.
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ping_pong_bench"))
        .expect("ping_pong_bench.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
        .expect("g1_counter.beam must load");

    // OTP behaviour stack: gen_server -> gen -> proc_lib -> sys -> logger chain.
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/gen_server"))
        .expect("otp/gen_server.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/gen"))
        .expect("otp/gen.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/proc_lib"))
        .expect("otp/proc_lib.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/sys"))
        .expect("otp/sys.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/logger"))
        .expect("otp/logger.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/logger_config"))
        .expect("otp/logger_config.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/logger_backend"))
        .expect("otp/logger_backend.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/logger_filters"))
        .expect("otp/logger_filters.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/error_logger"))
        .expect("otp/error_logger.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/maps"))
        .expect("otp/maps.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/lists"))
        .expect("otp/lists.beam must load");

    vm
}

// ---------------------------------------------------------------------------
// Benchmark
// ---------------------------------------------------------------------------

fn bench_gen_server_ping_pong(c: &mut Criterion) {
    let vm = build_ping_pong_vm();

    let mut group = c.benchmark_group("gen_server_ping_pong");

    let sizes: &[(i64, &str)] = &[(10, "n10"), (100, "n100"), (1_000, "n1000")];

    for &(n, label) in sizes {
        let arg =
            OwnedTerm::portable_small(n).expect("ping-pong count is a portable small integer");
        group.bench_with_input(BenchmarkId::new("run", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let result = vm
                        .run_scheduled(
                            black_box("ping_pong_bench"),
                            black_box("run"),
                            black_box(std::slice::from_ref(&arg)),
                        )
                        .expect("ping_pong_bench:run/1 must not fail");
                    let _ = black_box(result);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_gen_server_ping_pong);
criterion_main!(benches);
