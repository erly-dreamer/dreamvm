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
// Set DREAM_GEN_SERVER_ROW to one deterministic native workload: the six
// gen-server rows below, or node-info-up-2, node-info-down-3, and
// node-info-down-4096 for selected node metadata delivery.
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
    HandleCall, NoMessage, ProcessHandle, ProcessSpec, SchedulerRuntime, ServiceSpec,
    ShutdownOutcome, TypedAction, TypedCallReply, TypedGenServer, calls,
};
use dreamvm_messaging::{Delivery, NodeDownReason, NodeType, Request};
use dreamvm_nif::{Decode, Encode, OwnedTerm as NifOwnedTerm, Resource, SelectedEncodeContext};
use dreamvm_term::{BuiltTerm, RegionSetTermBuildRejection};
use erly_symbols::{Atom, NodeName};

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

    fn terminate(self, _: NifOwnedTerm, _: &mut dreamvm_host_runtime::ServiceContext<'_>) {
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
                terminated_tx: terminated_tx.clone(),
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

    group.bench_function("call", |b| b.iter(|| black_box(runtime.call(black_box(1)))));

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
    if row_name.starts_with("node-info-") {
        run_fixed_node_info_row(row_name);
        return;
    }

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

#[derive(Clone, Copy)]
enum NodeInfoRow {
    UpTwo,
    DownThree,
    Down4096,
}

impl NodeInfoRow {
    fn parse(name: &str) -> Self {
        match name {
            "node-info-up-2" => Self::UpTwo,
            "node-info-down-3" => Self::DownThree,
            "node-info-down-4096" => Self::Down4096,
            _ => panic!("unknown DREAM_GEN_SERVER_ROW: {name}"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::UpTwo => "node-info-up-2",
            Self::DownThree => "node-info-down-3",
            Self::Down4096 => "node-info-down-4096",
        }
    }

    fn is_down(self) -> bool {
        !matches!(self, Self::UpTwo)
    }

    fn info_pairs(self) -> usize {
        match self {
            Self::UpTwo => 2,
            Self::DownThree => 3,
            Self::Down4096 => 4096,
        }
    }

    fn expected_connection_id(self) -> u64 {
        match self {
            Self::UpTwo => 2,
            Self::DownThree => 3,
            Self::Down4096 => 4096,
        }
    }

    fn expected_node_type(self) -> NodeType {
        match self {
            Self::UpTwo => NodeType::Visible,
            Self::DownThree | Self::Down4096 => NodeType::Hidden,
        }
    }

    fn unknown_pairs(self) -> usize {
        match self {
            Self::Down4096 => 4092,
            Self::UpTwo | Self::DownThree => 0,
        }
    }
}

enum NodeInfoValue {
    Small(u64),
    Atom(Atom),
    Resource(Resource<u64>),
}

impl Encode for NodeInfoValue {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Small(value) => value.encode_selected(context),
            Self::Atom(value) => value.encode_selected(context),
            Self::Resource(value) => value.encode_selected(context),
        }
    }
}

#[derive(Encode)]
#[term(tuple)]
struct NodeInfoEvent {
    tag: Atom,
    node: Atom,
    info: Vec<(Atom, NodeInfoValue)>,
}

fn node_info_event(row: NodeInfoRow) -> (NodeInfoEvent, Option<dreamvm_nif::ResourceRef>) {
    let connection_id = atom("connection_id");
    let node_type = atom("node_type");
    let node_down_reason = atom("nodedown_reason");
    let mut info = Vec::with_capacity(row.info_pairs());
    let mut reason_ref = None;

    match row {
        NodeInfoRow::UpTwo => {
            info.push((connection_id, NodeInfoValue::Small(2)));
            info.push((node_type, NodeInfoValue::Atom(atom("visible"))));
        }
        NodeInfoRow::DownThree => {
            info.push((connection_id, NodeInfoValue::Small(3)));
            info.push((node_type, NodeInfoValue::Atom(atom("hidden"))));
            let reason = Resource::new_unregistered(3_u64);
            reason_ref = Some(reason.as_resource_ref());
            info.push((node_down_reason, NodeInfoValue::Resource(reason)));
        }
        NodeInfoRow::Down4096 => {
            info.push((connection_id.clone(), NodeInfoValue::Small(1)));
            let extension = atom("extension");
            for _ in 0..row.unknown_pairs() {
                info.push((extension.clone(), NodeInfoValue::Small(0)));
            }
            info.push((node_type, NodeInfoValue::Atom(atom("hidden"))));
            let reason = Resource::new_unregistered(4096_u64);
            reason_ref = Some(reason.as_resource_ref());
            info.push((node_down_reason, NodeInfoValue::Resource(reason)));
            info.push((connection_id, NodeInfoValue::Small(4096)));
        }
    }

    assert_eq!(info.len(), row.info_pairs(), "fixed NodeInfo input size");
    let tag = atom(if row.is_down() { "nodedown" } else { "nodeup" });
    let node = atom("node_info_peer@127.0.0.1");
    (NodeInfoEvent { tag, node, info }, reason_ref)
}

fn run_fixed_node_info_row(row_name: &str) {
    let row = NodeInfoRow::parse(row_name);
    let (event, expected_reason) = node_info_event(row);
    let seed = BeamVm::new();
    let scheduler = seed
        .build_persistent_scheduler()
        .expect("persistent scheduler seed activates");
    let runtime = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
    let node = runtime.node().clone();
    let expected_node = NodeName::parse("node_info_peer@127.0.0.1")
        .expect("fixed benchmark node name is valid");

    let (subscriber_ready_tx, subscriber_ready_rx) = sync_channel(1);
    let (subscriber_done_tx, subscriber_done_rx) = sync_channel(1);
    let subscriber = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context.ready();
            let snapshot = context
                .monitor_nodes()
                .await
                .expect("subscribe to node events");
            subscriber_ready_tx
                .send(snapshot.is_empty())
                .expect("report empty fresh-node snapshot");

            match context.recv::<u64>().await {
                Some(Delivery::NodeUp { node, info }) if !row.is_down() => {
                    assert_eq!(node, expected_node);
                    assert_eq!(info.connection_id, Some(row.expected_connection_id()));
                    assert_eq!(info.node_type, Some(row.expected_node_type()));
                    assert!(info.reason.is_none());
                }
                Some(Delivery::NodeDown { node, info }) if row.is_down() => {
                    assert_eq!(node, expected_node);
                    assert_eq!(info.connection_id, Some(row.expected_connection_id()));
                    assert_eq!(info.node_type, Some(row.expected_node_type()));
                    let Some(NodeDownReason::Foreign(reason)) = info.reason else {
                        panic!("unknown down reason remains a typed foreign owner");
                    };
                    let expected = expected_reason
                        .as_ref()
                        .expect("down rows carry a foreign resource reason");
                    let actual = reason
                        .as_resource_ref()
                        .expect("foreign reason is a resource")
                        .expect("foreign reason resource remains present");
                    assert!(actual.ptr_eq(expected), "foreign reason keeps resource identity");
                }
                other => panic!("expected the selected NodeInfo delivery, got {other:?}"),
            }
            subscriber_done_tx
                .send(())
                .expect("report selected NodeInfo result");

            match context.recv::<u64>().await {
                Some(Delivery::Info(value)) if value == u64::MAX => {}
                other => panic!("expected the normal stop marker, got {other:?}"),
            }
            Ok(())
        }))
        .expect("spawn NodeInfo subscriber");

    let (watcher_ready_tx, watcher_ready_rx) = sync_channel(1);
    let (normal_down_tx, normal_down_rx) = sync_channel(1);
    let subscriber_pid = subscriber.pid().clone();
    let watcher = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context.ready();
            let monitor = context
                .monitor(subscriber_pid)
                .await
                .expect("monitor NodeInfo subscriber");
            watcher_ready_tx
                .send(())
                .expect("report installed exit monitor");
            loop {
                match context.recv::<u64>().await {
                    Some(Delivery::Down { mref, reason, .. })
                        if &mref == monitor.reference() =>
                    {
                        assert_eq!(
                            reason.as_portable_atom().map(Atom::as_str),
                            Some("normal"),
                            "subscriber exits normally after its stop marker"
                        );
                        normal_down_tx
                            .send(())
                            .expect("report normal subscriber DOWN");
                        return Ok(());
                    }
                    Some(other) => panic!("unexpected monitor watcher delivery: {other:?}"),
                    None => panic!("watcher mailbox closed before subscriber DOWN"),
                }
            }
        }))
        .expect("spawn NodeInfo exit watcher");

    assert!(
        subscriber_ready_rx
            .recv_timeout(NATIVE_TIMEOUT)
            .expect("subscriber arms monitor_nodes"),
        "fresh runtime has no connected peers"
    );
    watcher_ready_rx
        .recv_timeout(NATIVE_TIMEOUT)
        .expect("watcher installs subscriber monitor");
    subscriber
        .send_blocking(event)
        .expect("send event-shaped NodeInfo message through process ingress");
    subscriber
        .send_blocking(u64::MAX)
        .expect("send normal subscriber stop marker");
    subscriber_done_rx
        .recv_timeout(NATIVE_TIMEOUT)
        .expect("subscriber classifies the NodeInfo message");
    normal_down_rx
        .recv_timeout(NATIVE_TIMEOUT)
        .expect("watcher observes normal subscriber exit");

    drop(subscriber);
    drop(watcher);
    drop(node);
    assert_eq!(runtime.shutdown(), ShutdownOutcome::Drained);

    let (nodeup, nodedown) = if row.is_down() { (0, 1) } else { (1, 0) };
    let foreign_reason = if row.is_down() { 1 } else { 0 };
    println!(
        "schema=dreamvm-messaging-node-info-list:v1 row={} node_events=1 stop_markers=1 info_pairs={} nodeup={} nodedown={} connection_id={} node_type={} foreign_reason_identity={} unknown_pairs={} stop=normal-down shutdown=drained",
        row.name(),
        row.info_pairs(),
        nodeup,
        nodedown,
        row.expected_connection_id(),
        if row.expected_node_type() == NodeType::Visible {
            "visible"
        } else {
            "hidden"
        },
        foreign_reason,
        row.unknown_pairs(),
    );
    println!(
        "work_digest=dreamvm-messaging-node-info-list:v1:{}:1:1:{}:{}:{}:{}:{}:{}:{}",
        row.name(),
        row.info_pairs(),
        nodeup,
        nodedown,
        row.expected_connection_id(),
        if row.expected_node_type() == NodeType::Visible {
            "visible"
        } else {
            "hidden"
        },
        foreign_reason,
        row.unknown_pairs(),
    );
    drop(seed);
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("benchmark atom is valid")
}

criterion_group!(
    benches,
    bench_gen_server_ping_pong,
    bench_native_typed_gen_server
);

fn main() {
    match std::env::var("DREAM_GEN_SERVER_ROW") {
        Ok(row) => run_fixed_native_row(&row),
        Err(std::env::VarError::NotPresent) => {
            benches();
            Criterion::default().configure_from_args().final_summary();
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            panic!("DREAM_GEN_SERVER_ROW must be valid UTF-8")
        }
    }
}
