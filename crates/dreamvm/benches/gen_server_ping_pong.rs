// Criterion and fixed-work consumers for Erlang and typed-native gen_server calls.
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
// Set DREAM_GEN_SERVER_ROW to call-1, call-64, call-4096, cast-64,
// foreign-cast-64, or foreign-info-64 for one deterministic native workload.
//
// Performance budget: within 1.5x C BEAM for per-call latency.
//   C BEAM baseline: TODO -- add `scripts/perf-throughput.sh` ping-pong timer.
//   See `docs/perf/status.md`.

#![allow(missing_docs)]

use std::hint::black_box;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Duration;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group};
use dreamvm::{OwnedTerm, Vm as BeamVm};
use dreamvm_host_runtime::{
    HandleCall, NoMessage, ProcessHandle, SchedulerRuntime, ServiceSpec, ShutdownOutcome,
    TypedAction, TypedCallReply, TypedGenServer, calls,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, OwnedTerm as NifOwnedTerm};
use erly_symbols::Atom;

const NATIVE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Decode, Encode, Request, PartialEq, Eq)]
#[term(tuple)]
#[reply(Counters)]
struct Tick {
    amount: u64,
}

#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply(Counters)]
struct Finish;

#[derive(Clone, Debug, Default, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct Counters {
    calls: u64,
    casts: u64,
    foreign_casts: u64,
    foreign_infos: u64,
    total: u64,
}

struct NativeCounter {
    counters: Counters,
    stop_reason: NifOwnedTerm,
    terminated_tx: SyncSender<()>,
}

impl TypedGenServer for NativeCounter {
    type Calls = calls![Tick, Finish];
    type Cast = Tick;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        message: Self::Cast,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> TypedAction<Self> {
        self.counters.casts += 1;
        self.counters.total += message.amount;
        TypedAction::Continue
    }

    fn handle_foreign_cast(
        &mut self,
        _: NifOwnedTerm,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> TypedAction<Self> {
        self.counters.foreign_casts += 1;
        TypedAction::Continue
    }

    fn handle_foreign_info(
        &mut self,
        _: NifOwnedTerm,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> TypedAction<Self> {
        self.counters.foreign_infos += 1;
        TypedAction::Continue
    }

    fn terminate(
        self,
        _: NifOwnedTerm,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) {
        let _ = self.terminated_tx.send(());
    }
}

impl HandleCall<Tick> for NativeCounter {
    fn handle_call(
        &mut self,
        request: Tick,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> TypedCallReply<Counters, Self> {
        self.counters.calls += 1;
        self.counters.total += request.amount;
        TypedCallReply::Reply(self.counters.clone())
    }
}

impl HandleCall<Finish> for NativeCounter {
    fn handle_call(
        &mut self,
        _: Finish,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> TypedCallReply<Counters, Self> {
        TypedCallReply::stop(self.counters.clone(), self.stop_reason.clone())
    }
}

struct NativeRuntime {
    runtime: SchedulerRuntime,
    process: ProcessHandle,
    node: dreamvm_host_runtime::Node,
    terminated_rx: Receiver<()>,
    _seed: BeamVm,
}

impl NativeRuntime {
    fn start() -> Self {
        let seed = BeamVm::new();
        let scheduler = seed
            .build_persistent_scheduler()
            .expect("persistent scheduler seed activates");
        let runtime = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
        let node = runtime.node().clone();
        let (terminated_tx, terminated_rx) = sync_channel(1);
        let process = node
            .spawn_service_blocking(ServiceSpec::typed(move || NativeCounter {
                counters: Counters::default(),
                stop_reason: NifOwnedTerm::portable_atom(atom("normal")),
                terminated_tx,
            }))
            .expect("typed counter service starts");
        Self {
            runtime,
            process,
            node,
            terminated_rx,
            _seed: seed,
        }
    }

    fn call(&self, amount: u64) -> Counters {
        self.node
            .call_blocking(self.process.clone(), Tick { amount }, NATIVE_TIMEOUT)
            .expect("typed Node call completes")
    }

    fn finish(self) -> Counters {
        let final_counters = self
            .node
            .call_blocking(self.process.clone(), Finish, NATIVE_TIMEOUT)
            .expect("typed Finish call returns the final service counters");
        self.terminated_rx
            .recv_timeout(NATIVE_TIMEOUT)
            .expect("normal typed stop runs the service termination callback");
        let Self {
            runtime,
            process,
            node,
            terminated_rx: _,
            _seed,
        } = self;
        drop(process);
        drop(node);
        assert_eq!(runtime.shutdown(), ShutdownOutcome::Drained);
        final_counters
    }
}

#[derive(Clone, Copy)]
enum FixedRow {
    Call(usize),
    Cast(usize),
    ForeignCast(usize),
    ForeignInfo(usize),
}

impl FixedRow {
    fn parse(name: &str) -> Self {
        match name {
            "call-1" => Self::Call(1),
            "call-64" => Self::Call(64),
            "call-4096" => Self::Call(4096),
            "cast-64" => Self::Cast(64),
            "foreign-cast-64" => Self::ForeignCast(64),
            "foreign-info-64" => Self::ForeignInfo(64),
            _ => panic!("unknown DREAM_GEN_SERVER_ROW: {name}"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Call(1) => "call-1",
            Self::Call(64) => "call-64",
            Self::Call(4096) => "call-4096",
            Self::Call(_) => "call-other",
            Self::Cast(_) => "cast-64",
            Self::ForeignCast(_) => "foreign-cast-64",
            Self::ForeignInfo(_) => "foreign-info-64",
        }
    }

    fn count(self) -> usize {
        match self {
            Self::Call(count)
            | Self::Cast(count)
            | Self::ForeignCast(count)
            | Self::ForeignInfo(count) => count,
        }
    }
}

// ---------------------------------------------------------------------------
// Vm setup (outside the timed region)
// ---------------------------------------------------------------------------

/// Load the full module set needed for gen_server end-to-end.
///
/// Mirrors `build_gen_server_vm` from `crates/dreamvm/src/lib.rs` (the
/// production acceptance test helper). The driver module `ping_pong_bench`
/// is added on top.
fn build_ping_pong_vm() -> BeamVm {
    let mut vm = BeamVm::new();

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

fn bench_native_typed_gen_server(c: &mut Criterion) {
    let runtime = NativeRuntime::start();
    let mut group = c.benchmark_group("native_typed_gen_server");

    group.bench_function("call", |b| {
        b.iter(|| black_box(runtime.call(black_box(1))))
    });

    group.bench_function("cast-64-and-flush", |b| {
        b.iter(|| {
            for _ in 0..64 {
                runtime
                    .node
                    .cast_blocking(runtime.process.clone(), Tick { amount: 1 })
                    .expect("typed cast is accepted");
            }
            black_box(runtime.call(0))
        });
    });

    group.finish();
    let _final_state = runtime.finish();
}

fn run_fixed_native_row(row_name: &str) {
    let row = FixedRow::parse(row_name);
    let runtime = NativeRuntime::start();
    let count = row.count();

    match row {
        FixedRow::Call(_) => {
            for _ in 0..count {
                let _reply = runtime.call(1);
            }
        }
        FixedRow::Cast(_) => {
            for _ in 0..count {
                runtime
                    .node
                    .cast_blocking(runtime.process.clone(), Tick { amount: 1 })
                    .expect("typed cast is accepted");
            }
        }
        FixedRow::ForeignCast(_) => {
            let message = atom("f2_foreign_cast");
            for _ in 0..count {
                runtime
                    .node
                    .cast_blocking(runtime.process.clone(), message.clone())
                    .expect("foreign cast is accepted");
            }
        }
        FixedRow::ForeignInfo(_) => {
            let message = atom("f2_foreign_info");
            for _ in 0..count {
                runtime
                    .node
                    .send_blocking(runtime.process.clone(), message.clone())
                    .expect("foreign info is accepted");
            }
        }
    }
    // Finish returns the final state, replies to this same sender after the
    // admitted work, and requests an orderly service stop.
    let counters = runtime.finish();

    let expected = match row {
        FixedRow::Call(count) => Counters {
            calls: count as u64,
            total: count as u64,
            ..Counters::default()
        },
        FixedRow::Cast(count) => Counters {
            casts: count as u64,
            total: count as u64,
            ..Counters::default()
        },
        FixedRow::ForeignCast(count) => Counters {
            foreign_casts: count as u64,
            ..Counters::default()
        },
        FixedRow::ForeignInfo(count) => Counters {
            foreign_infos: count as u64,
            ..Counters::default()
        },
    };
    assert_eq!(counters, expected, "fixed-work state and completion");

    println!(
        "schema=dreamvm-gen-server-envelope-role:v1 row={} operations={} calls={} casts={} foreign_casts={} foreign_infos={} total={} stop=normal-reply shutdown=drained",
        row.name(),
        count,
        counters.calls,
        counters.casts,
        counters.foreign_casts,
        counters.foreign_infos,
        counters.total,
    );
    println!(
        "work_digest=dreamvm-gen-server-envelope-role:v1:{}:{}:{}:{}:{}:{}:{}",
        row.name(),
        count,
        counters.calls,
        counters.casts,
        counters.foreign_casts,
        counters.foreign_infos,
        counters.total,
    );
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("benchmark atom is valid")
}

criterion_group!(benches, bench_gen_server_ping_pong, bench_native_typed_gen_server);

fn main() {
    match std::env::var("DREAM_GEN_SERVER_ROW") {
        Ok(row) => run_fixed_native_row(&row),
        Err(std::env::VarError::NotPresent) => {
            benches();
            Criterion::default()
                .configure_from_args()
                .final_summary();
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            panic!("DREAM_GEN_SERVER_ROW must be valid UTF-8")
        }
    }
}
