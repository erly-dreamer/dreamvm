//! Codec and resident-process costs at DREAM's public Rust boundary.
//!
//! One request protocol is driven through raw and typed gen_servers and the
//! async, thread, and fiber process homes. The ordinary SDK surface comes from
//! `dreamvm_native::prelude`; the raw gen_server row deliberately imports the
//! specialist ETF callback vocabulary from `dreamvm_native::process`. Each
//! service runs in its own single-scheduler VM so an idle service from one home
//! cannot affect another row.
//!
//! The control shape is a small tagged tuple containing a named map. The typed
//! binary shape carries 64 KiB as `Bytes`; its owned typed encoding and decoding
//! copy the bytes. The separate retained-send rows share an `OwnedTerm` binary
//! backing. The codec rows perform the
//! same request-decode/reply-encode cycle without a VM. Full round-trip rows
//! use eight concurrent caller tasks against one resident service and include
//! public call encoding, mailbox delivery, scheduling, service decoding,
//! reply encoding, alias routing, and caller decoding.
//!
//! A separate retained-send group compares the generic
//! `ProcessHandle::send(OwnedTerm)` path with `send_owned` for a small value, a
//! deep list, and a shared 64 KiB binary. Both rows clone the same detached
//! template before each send. A receiver-side call drains each sample outside
//! the timed section, so the result isolates ingress and redundant term
//! traversal rather than unbounded mailbox growth.
//!
//! Each Criterion sample creates and joins the eight caller tasks once; that
//! setup is included and amortized across the sample's calls. The VM uses one
//! scheduler and a four-worker Tokio runtime.
//!
//! VM boot, service spawn, and shutdown are outside the timed sections. The
//! benchmark does not measure tail latency, memory, startup, useful handler
//! work, blocking-library work, distribution, or an equivalent C BEAM service.
//!
//! Run with `just native-boundary-bench`. `cargo bench` uses the optimized
//! bench profile; debug-build timings are not performance evidence.

#![allow(missing_docs)]

use dreamvm_native::process::ServiceContext as SvcCtx;

use dreamvm_native::process::raw::Context as Ctx;

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, Throughput};
use dreamvm_native::prelude::*;
use dreamvm_native::process::raw::{Call, CallReply, CastReply, EtfTerm, GenServer, InfoReply};
use tokio::runtime::Runtime;
use tokio::task::JoinSet;

const BINARY_BYTES: usize = 64 * 1024;
const CALLER_CONCURRENCY: usize = 8;
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Decode, Encode, Request)]
#[reply(BoundaryReply)]
enum BoundaryCall {
    Control {
        sequence: u64,
    },
    #[term(rename = "shared_binary")]
    CopiedBinary {
        sequence: u64,
        payload: Bytes,
    },
}

#[derive(Clone, Debug, Decode, Encode)]
enum BoundaryReply {
    Control {
        sequence: u64,
    },
    #[term(rename = "shared_binary")]
    CopiedBinary {
        sequence: u64,
        payload: Bytes,
    },
}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(())]
struct Drain;

#[derive(Clone)]
enum Shape {
    Control,
    CopiedBinary(Bytes),
}

impl Shape {
    fn id(&self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::CopiedBinary(_) => "copied_binary_64k",
        }
    }

    fn request(&self, sequence: u64) -> BoundaryCall {
        match self {
            Self::Control => BoundaryCall::Control { sequence },
            Self::CopiedBinary(payload) => BoundaryCall::CopiedBinary {
                sequence,
                payload: payload.clone(),
            },
        }
    }
}

fn encode_owned<T: Encode + Send + 'static>(value: T) -> OwnedTerm {
    use core::convert::Infallible;
    use dreamvm_nif::SelectedEncodeRecipe;
    use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry};

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime
        .claim_term_domain_owner()
        .expect("benchmark codec owner");
    let recipe = SelectedEncodeRecipe::try_from_owned(value)
        .unwrap_or_else(|_| panic!("benchmark value encodes"));
    let (roles, plan) = recipe.into_parts();
    assert!(
        roles.is_empty(),
        "benchmark fixtures have no imported owned roles"
    );
    let (value, incident) =
        dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(&lease, plan, |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .expect("benchmark selected recipe publishes");
    assert!(!incident);
    value
}

fn decode_owned<T: Decode>(source: OwnedTerm) -> T {
    use dreamvm_nif::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};

    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        match session.resume(256) {
            OwnedDecodeProgress::Pending { session: next, .. } => session = next,
            OwnedDecodeProgress::NeedCapacity {
                session: next,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = next
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("benchmark decode cursor capacity"))
            }
            OwnedDecodeProgress::NeedCapacity { .. } => {
                panic!("benchmark decode storage admission")
            }
            OwnedDecodeProgress::Ready { value, .. } => return value,
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("benchmark decode: {rejection:?}")
            }
        }
    }
}

// The drain observes ordering and reply capabilities, then discards message
// values after the runtime's bounded semantic-document projection completes.
struct DrainInput;

impl Decode for DrainInput {
    type State = ();

    fn begin_decode(
        _: &dreamvm_native::codec::SelectedTermDocument,
        _: dreamvm_native::codec::SelectedNodeId,
    ) -> Result<Self::State, dreamvm_native::codec::ConvError> {
        Ok(())
    }

    fn resume_decode(
        _: &mut Self::State,
        _: &dreamvm_native::codec::SelectedTermDocument,
        budget: usize,
    ) -> dreamvm_native::codec::SelectedDecodeProgress<Self> {
        if budget == 0 {
            dreamvm_native::codec::SelectedDecodeProgress::Pending { work_charged: 0 }
        } else {
            dreamvm_native::codec::SelectedDecodeProgress::Ready {
                value: Self,
                work_charged: 1,
            }
        }
    }
}

fn shapes() -> [Shape; 2] {
    let payload = Bytes::from(vec![0xA5; BINARY_BYTES]);
    assert_eq!(payload.as_slice().len(), BINARY_BYTES);
    [Shape::Control, Shape::CopiedBinary(payload)]
}

fn reply_for(request: BoundaryCall) -> BoundaryReply {
    match request {
        BoundaryCall::Control { sequence } => BoundaryReply::Control { sequence },
        BoundaryCall::CopiedBinary { sequence, payload } => {
            BoundaryReply::CopiedBinary { sequence, payload }
        }
    }
}

fn assert_reply(reply: BoundaryReply, expected_sequence: u64) {
    match reply {
        BoundaryReply::Control { sequence } => assert_eq!(sequence, expected_sequence),
        BoundaryReply::CopiedBinary { sequence, payload } => {
            assert_eq!(sequence, expected_sequence);
            assert_eq!(payload.as_slice().len(), BINARY_BYTES);
        }
    }
}

fn codec_round_trip(request: BoundaryCall) -> BoundaryReply {
    let request = decode_owned::<BoundaryCall>(encode_owned(request));
    decode_owned::<BoundaryReply>(encode_owned(reply_for(request)))
}

struct EchoService;

impl TypedGenServer for EchoService {
    type Calls = BoundaryCall;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<BoundaryCall> for EchoService {
    fn handle_call(
        &mut self,
        request: BoundaryCall,
        _: &mut SvcCtx<'_>,
    ) -> TypedCallReply<BoundaryReply> {
        TypedCallReply::Reply(reply_for(request))
    }
}

struct RawEchoService;

impl GenServer for RawEchoService {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        // BoundaryCall and BoundaryReply intentionally have the same wire
        // shape. Returning the request by value is the least-work raw ETF echo
        // and leaves the host boundary conversions visible in this row.
        call.echo(state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

#[derive(Clone, Copy)]
enum Home {
    RawGenServer,
    TypedGenServer,
    AsyncTask,
    Thread,
    Fiber,
}

impl Home {
    const ALL: [Self; 5] = [
        Self::RawGenServer,
        Self::TypedGenServer,
        Self::AsyncTask,
        Self::Thread,
        Self::Fiber,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::RawGenServer => "raw_gen_server",
            Self::TypedGenServer => "typed_gen_server",
            Self::AsyncTask => "async_task",
            Self::Thread => "thread",
            Self::Fiber => "fiber",
        }
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("benchmark process names are valid atoms")
}

fn start_service(runtime: &Runtime, home: Home) -> (Vm, ProcessHandle) {
    let vm = Vm::start_blocking(
        VmConfig::new()
            .tokio_handle(runtime.handle().clone())
            .thread_ceiling(1),
    )
    .expect("benchmark VM starts");
    let node = vm.node();
    let name = atom(home.id());

    let handle = match home {
        Home::RawGenServer => node
            .spawn_service_blocking(
                ServiceSpec::gen_server::<RawEchoService>(EtfTerm::Nil).registered(name),
            )
            .expect("raw gen_server starts"),
        Home::TypedGenServer => node
            .spawn_service_blocking(ServiceSpec::typed(|| EchoService).registered(name))
            .expect("typed gen_server starts"),
        Home::AsyncTask => node
            .spawn_process_blocking(
                ProcessSpec::async_task(move |mut ctx| async move {
                    loop {
                        match ctx.recv::<BoundaryCall>().await {
                            Some(Delivery::Call { msg, from }) => {
                                let _ = ctx.reply(from, reply_for(msg));
                            }
                            Some(_) => {}
                            None => return Ok(()),
                        }
                    }
                })
                .registered(name),
            )
            .expect("async process starts"),
        Home::Thread => node
            .spawn_process_blocking(
                ProcessSpec::thread(move |mut ctx| {
                    loop {
                        match ctx.recv::<BoundaryCall>() {
                            Some(Delivery::Call { msg, from }) => {
                                let _ = ctx.reply(from, reply_for(msg));
                            }
                            Some(_) => {}
                            None => return Ok(()),
                        }
                    }
                })
                .registered(name),
            )
            .expect("thread process starts"),
        Home::Fiber => node
            .spawn_process_blocking(
                ProcessSpec::fiber(move |fiber| {
                    loop {
                        if let Delivery::Call { msg, from } = fiber.recv::<BoundaryCall>() {
                            let _ = fiber.reply(from, reply_for(msg));
                        }
                    }
                })
                .registered(name)
                .stack_size(128 * 1024),
            )
            .expect("fiber process starts"),
    };

    (vm, handle)
}

fn start_send_drain(runtime: &Runtime) -> (Vm, ProcessHandle) {
    let vm = Vm::start_blocking(
        VmConfig::new()
            .tokio_handle(runtime.handle().clone())
            .thread_ceiling(1),
    )
    .expect("send benchmark VM starts");
    let handle = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            loop {
                match ctx.recv::<DrainInput>().await {
                    Some(Delivery::Call { from, .. }) => {
                        let _ = ctx.reply(from, ());
                    }
                    Some(Delivery::Info(_)) => {}
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
        }))
        .expect("send benchmark drain starts");
    (vm, handle)
}

#[derive(Clone, Copy)]
enum SendPath {
    Generic,
    Owned,
}

impl SendPath {
    const ALL: [Self; 2] = [Self::Generic, Self::Owned];

    fn id(self) -> &'static str {
        match self {
            Self::Generic => "generic_send_owned_term",
            Self::Owned => "send_owned",
        }
    }
}

fn retained_template<T: Encode + Send + 'static>(node: &Node, value: T) -> OwnedTerm {
    node.eval_selected_sources_blocking(
        "erlang",
        "hd",
        vec![dreamvm_nif::SelectedEncodeSource::from_owned(vec![value])],
        CALL_TIMEOUT,
    )
    .expect("the target VM publishes the retained template owner")
}

fn send_shapes(node: &Node) -> [(&'static str, OwnedTerm); 3] {
    [
        (
            "small",
            retained_template(node, ("retained".to_owned(), 42_u64)),
        ),
        (
            "deep_list_1024",
            retained_template(node, (0_i64..1_024).collect::<Vec<_>>()),
        ),
        (
            "shared_binary_64k",
            retained_template(node, Bytes::from(vec![0xA5; BINARY_BYTES])),
        ),
    ]
}

async fn retained_sends(
    handle: &ProcessHandle,
    template: &OwnedTerm,
    path: SendPath,
    iterations: u64,
) -> Duration {
    let started = Instant::now();
    for _ in 0..iterations {
        match path {
            SendPath::Generic => handle
                .send(template.clone())
                .await
                .expect("generic retained send"),
            SendPath::Owned => handle
                .send_owned(template.clone())
                .await
                .expect("direct retained send"),
        }
    }
    let elapsed = started.elapsed();
    handle
        .call(Drain, CALL_TIMEOUT)
        .await
        .expect("receiver drains the timed sample");
    elapsed
}

async fn verify_service(handle: &ProcessHandle) {
    for (sequence, shape) in shapes().into_iter().enumerate() {
        let sequence = sequence as u64;
        let reply = handle
            .call(shape.request(sequence), CALL_TIMEOUT)
            .await
            .expect("benchmark service answers its smoke call");
        assert_reply(reply, sequence);
    }
}

async fn concurrent_round_trips(
    handle: ProcessHandle,
    shape: Shape,
    iterations_per_caller: u64,
) -> Duration {
    let started = Instant::now();
    let mut callers = JoinSet::new();

    for caller in 0..CALLER_CONCURRENCY {
        let handle = handle.clone();
        let shape = shape.clone();
        callers.spawn(async move {
            for iteration in 0..iterations_per_caller {
                let sequence = ((caller as u64) << 56) | iteration;
                let reply = handle
                    .call(shape.request(sequence), CALL_TIMEOUT)
                    .await
                    .expect("benchmark call completes");
                black_box(reply);
            }
        });
    }

    while let Some(result) = callers.join_next().await {
        result.expect("benchmark caller task completes");
    }
    started.elapsed()
}

fn bench_codec(c: &mut Criterion) {
    let mut group = c.benchmark_group("native_boundary_codec");
    group.throughput(Throughput::Elements(1));

    for shape in shapes() {
        let id = shape.id();
        let mut sequence = 0_u64;
        group.bench_function(id, move |bench| {
            bench.iter(|| {
                sequence = sequence.wrapping_add(1);
                black_box(codec_round_trip(shape.request(black_box(sequence))))
            });
        });
    }
    group.finish();
}

fn bench_round_trips(c: &mut Criterion, runtime: &Runtime) {
    let mut group = c.benchmark_group("native_boundary_roundtrip_c8");
    group.throughput(Throughput::Elements(CALLER_CONCURRENCY as u64));

    for home in Home::ALL {
        let (vm, handle) = start_service(runtime, home);
        runtime.block_on(verify_service(&handle));

        for shape in shapes() {
            let id = BenchmarkId::new(home.id(), shape.id());
            let handle = handle.clone();
            group.bench_function(id, move |bench| {
                bench.iter_custom(|iterations| {
                    runtime.block_on(concurrent_round_trips(
                        handle.clone(),
                        shape.clone(),
                        iterations,
                    ))
                });
            });
        }

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
    group.finish();
}

fn bench_retained_sends(c: &mut Criterion, runtime: &Runtime) {
    let (vm, handle) = start_send_drain(runtime);
    let mut group = c.benchmark_group("native_boundary_retained_send");
    group.throughput(Throughput::Elements(1));

    for (shape, template) in send_shapes(vm.node()) {
        for path in SendPath::ALL {
            let id = BenchmarkId::new(path.id(), shape);
            group.bench_function(id, |bench| {
                bench.iter_custom(|iterations| {
                    runtime.block_on(retained_sends(&handle, &template, path, iterations))
                });
            });
        }
    }

    group.finish();
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("benchmark Tokio runtime builds");
    let mut criterion = Criterion::default().configure_from_args();

    bench_codec(&mut criterion);
    bench_round_trips(&mut criterion, &runtime);
    bench_retained_sends(&mut criterion, &runtime);
    criterion.final_summary();
}
