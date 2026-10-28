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
//! Full round-trip samples create and join the eight caller tasks once; that
//! setup is included and amortized across the sample's calls. The VM uses one
//! scheduler and a four-worker Tokio runtime.
//!
//! The same-pid apply group uses loaded, committed BEAM fixtures from async and
//! thread and fiber homes. The first-in-process row starts a fresh native
//! process per operation; VM, module loading and process setup are outside its duration.
//! Warm rows reuse one process after an untimed identity apply. All apply rows
//! time the complete public ctx.apply and owned-result decoding and checks.
//! The queued row also includes sending one compound message to self and its
//! consumption by the applied BEAM receive. The original pid and thread are
//! checked, and each sample checks that no unread mail remains outside timing.
//! A bounded Rust control channel carries sample sizes only, never BEAM mail.
//! First-receive readiness and command waiting are outside timing. Fiber
//! sleeps through its scheduler-aware operation while waiting; each apply
//! resumes on its original scheduler thread.
//! Isolated Node eval loads the fixture modules during setup and is not timed
//! as same-pid work.
//!
//! The service-apply group uses typed and raw callback actions. Its durations
//! include the incoming host call, same-pid apply, owned-result checks, and
//! reply delivery and decoding. First-in-service and warm rows use the same
//! identity target; queued rows include one self-send and its BEAM receive.
//! The caller-owned row runs gen_server:call/3 under the service pid and checks
//! the actual caller observed by a separate reply target. Required committed
//! OTP modules are explicitly admitted outside timing. An untimed queue probe
//! checks every sample, and stop-with-reply plus exit waiting retires each
//! service before its replacement. Other benchmark groups retain their empty
//! code configuration, so native-only operations do not trigger OTP loading.
//!
//! VM boot, service spawn, and shutdown are outside the timed sections. The
//! ordinary boundary groups do not measure substantial handler work. The
//! mixed group adds bounded BEAM work, GC and sibling progress at configured
//! scheduler counts 1 and 4; its module documents the complete-operation
//! timing and actual placement observations. No group measures tail latency,
//! memory, VM startup, blocking-library work, or distribution.
//!
//! Run with `just native-boundary-bench`. `cargo bench` uses the optimized
//! bench profile; debug-build timings are not performance evidence.

#![allow(missing_docs)]
#![recursion_limit = "256"]

#[cfg(feature = "beam")]
#[path = "native_boundary/mixed.rs"]
mod mixed;

use dreamvm_native::process::ServiceContext as SvcCtx;

use dreamvm_native::process::raw::Context as Ctx;

use std::hint::black_box;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, Throughput};
use dreamvm_native::prelude::*;
use dreamvm_native::process::raw::{Action, Call, CallReply, EtfTerm, GenServer};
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
    use dreamvm_nif::EncodeRecipe;
    use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry};

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime
        .claim_term_domain_owner()
        .expect("benchmark codec owner");
    let recipe =
        EncodeRecipe::try_from_owned(value).unwrap_or_else(|_| panic!("benchmark value encodes"));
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
// values through the same bounded cursor used by typed decoders.
struct DrainInput;

impl Decode for DrainInput {
    type State = dreamvm_native::codec::DecodeSkipState;

    fn begin_decode() -> Self::State {
        Self::State::default()
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut dreamvm_native::codec::DecodeCursor,
        budget: usize,
    ) -> dreamvm_native::codec::DecodeProgress<Self> {
        use dreamvm_native::codec::{DecodeCursorProgress, DecodeProgress};
        match cursor.skip_value(state, budget) {
            DecodeCursorProgress::Pending { work_charged } => {
                DecodeProgress::Pending { work_charged }
            }
            DecodeCursorProgress::NeedCapacity {
                work_charged,
                required,
            } => DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            },
            DecodeCursorProgress::Ready { work_charged } => DecodeProgress::Ready {
                value: Self,
                work_charged,
            },
            DecodeCursorProgress::Value { .. } => unreachable!("skip consumes every event"),
            DecodeCursorProgress::Failed {
                rejection,
                work_charged,
            } => DecodeProgress::Rejected {
                rejection,
                work_charged,
            },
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

fn assert_reply(reply: BoundaryReply, expected_shape: &Shape, expected_sequence: u64) {
    match (expected_shape, reply) {
        (Shape::Control, BoundaryReply::Control { sequence }) => {
            assert_eq!(sequence, expected_sequence);
        }
        (
            Shape::CopiedBinary(expected_payload),
            BoundaryReply::CopiedBinary { sequence, payload },
        ) => {
            assert_eq!(sequence, expected_sequence);
            assert_eq!(payload.as_slice(), expected_payload.as_slice());
        }
        _ => panic!("benchmark reply has the wrong variant"),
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
    ) -> TypedCallReply<BoundaryReply, Self> {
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

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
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
        vec![dreamvm_nif::EncodeSource::from_owned(vec![value])],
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
        assert_reply(reply, &shape, sequence);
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

// The host channel carries only Criterion sample sizes and elapsed results.
// Logical mail goes through the resident process and the real BEAM receive.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ApplyCase {
    FirstMfa,
    WarmMfa,
    WarmQueuedReceive,
}

impl ApplyCase {
    const ALL: [Self; 3] = [Self::FirstMfa, Self::WarmMfa, Self::WarmQueuedReceive];

    fn id(self) -> &'static str {
        match self {
            Self::FirstMfa => "first_in_process_mfa",
            Self::WarmMfa => "warm_mfa",
            Self::WarmQueuedReceive => "warm_send_receive",
        }
    }

    fn target(self) -> (Atom, Atom) {
        match self {
            Self::FirstMfa | Self::WarmMfa => {
                (atom("convergence_apply_identity"), atom("target_self"))
            }
            Self::WarmQueuedReceive => (atom("convergence_apply_mailbox"), atom("take")),
        }
    }

    fn arguments(self, tag: &Atom) -> Vec<OwnedTerm> {
        match self {
            Self::FirstMfa | Self::WarmMfa => vec![],
            Self::WarmQueuedReceive => vec![OwnedTerm::portable_atom(tag.clone())],
        }
    }

    fn check(self, value: OwnedTerm, pid: &Pid, sequence: u64) {
        match self {
            Self::FirstMfa | Self::WarmMfa => {
                assert_eq!(black_box(decode_owned::<Pid>(value)), *pid);
            }
            Self::WarmQueuedReceive => {
                assert_eq!(
                    black_box(decode_owned::<(Pid, u64)>(value)),
                    (pid.clone(), sequence)
                );
            }
        }
    }
}

struct ApplySample {
    pid: Pid,
    elapsed: Duration,
}

struct ApplyProcess {
    handle: ProcessHandle,
    commands: tokio::sync::mpsc::Sender<u64>,
    samples: mpsc::Receiver<ApplySample>,
}

impl ApplyProcess {
    fn sample(&self) -> Duration {
        let sample = self
            .samples
            .recv_timeout(Duration::from_secs(30))
            .expect("bounded same-pid sample completes");
        assert_eq!(&sample.pid, self.handle.pid());
        sample.elapsed
    }

    fn finish(self) {
        drop(self.commands);
        let reason = self
            .handle
            .wait_timeout_blocking(CALL_TIMEOUT)
            .expect("original native process exits after sample commands close");
        // This scoped address is not a join handle: registration after the
        // native body's normal exit reports noproc, as documented by wait.
        let reason = decode_owned::<Atom>(reason);
        assert!(matches!(reason.as_str(), "normal" | "noproc"));
    }
}

fn start_apply_process(node: &Node, home: Home, case: ApplyCase) -> ApplyProcess {
    let (commands, mut requests) = tokio::sync::mpsc::channel(1);
    let (completed, samples) = mpsc::sync_channel(1);
    let (module, function) = case.target();
    let tag = atom("boundary_sample");
    let handle = match home {
        Home::AsyncTask => node
            .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                let pid = ctx.self_pid();
                if case == ApplyCase::FirstMfa {
                    assert!(matches!(
                        ctx.recv_timeout::<()>(Duration::ZERO).await,
                        Err(dreamvm_native::process::RecvTimeout::Timeout)
                    ));
                }
                if case != ApplyCase::FirstMfa {
                    let identity = ctx
                        .apply(
                            atom("convergence_apply_identity"),
                            atom("target_self"),
                            vec![],
                        )
                        .await
                        .expect("warm process enters loaded BEAM as itself");
                    ApplyCase::WarmMfa.check(identity, &pid, 0);
                    completed
                        .send(ApplySample {
                            pid: pid.clone(),
                            elapsed: Duration::ZERO,
                        })
                        .expect("host observes warm process readiness");
                }
                loop {
                    let Some(iterations) = requests.recv().await else {
                        return Ok(());
                    };
                    let started = Instant::now();
                    for sequence in 0..iterations {
                        if case == ApplyCase::WarmQueuedReceive {
                            ctx.send(pid.clone(), (tag.clone(), (pid.clone(), sequence)))
                                .expect("bounded self message is accepted");
                        }
                        let value = ctx
                            .apply(module.clone(), function.clone(), case.arguments(&tag))
                            .await
                            .expect("original async process applies loaded MFA");
                        case.check(value, &pid, sequence);
                    }
                    let elapsed = started.elapsed();
                    assert!(
                        matches!(
                            ctx.recv_timeout::<()>(Duration::ZERO).await,
                            Err(dreamvm_native::process::RecvTimeout::Timeout)
                        ),
                        "sample leaves no unread logical mail"
                    );
                    completed
                        .send(ApplySample {
                            pid: pid.clone(),
                            elapsed,
                        })
                        .expect("host receives timed async sample");
                    if case == ApplyCase::FirstMfa {
                        return Ok(());
                    }
                }
            }))
            .expect("apply benchmark async process starts"),
        Home::Thread => node
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                let pid = ctx.self_pid();
                let thread = std::thread::current().id();
                if case == ApplyCase::FirstMfa {
                    assert!(matches!(
                        ctx.recv_timeout::<()>(Duration::ZERO),
                        Err(dreamvm_native::process::RecvTimeout::Timeout)
                    ));
                }
                if case != ApplyCase::FirstMfa {
                    let identity = ctx
                        .apply(
                            atom("convergence_apply_identity"),
                            atom("target_self"),
                            vec![],
                        )
                        .expect("warm thread enters loaded BEAM as itself");
                    ApplyCase::WarmMfa.check(identity, &pid, 0);
                    assert_eq!(std::thread::current().id(), thread);
                    completed
                        .send(ApplySample {
                            pid: pid.clone(),
                            elapsed: Duration::ZERO,
                        })
                        .expect("host observes warm thread readiness");
                }
                loop {
                    let Some(iterations) = requests.blocking_recv() else {
                        return Ok(());
                    };
                    let started = Instant::now();
                    for sequence in 0..iterations {
                        if case == ApplyCase::WarmQueuedReceive {
                            ctx.send(pid.clone(), (tag.clone(), (pid.clone(), sequence)))
                                .expect("bounded self message is accepted");
                        }
                        let value = ctx
                            .apply(module.clone(), function.clone(), case.arguments(&tag))
                            .expect("original thread applies loaded MFA");
                        case.check(value, &pid, sequence);
                        assert_eq!(std::thread::current().id(), thread);
                    }
                    let elapsed = started.elapsed();
                    assert!(
                        matches!(
                            ctx.recv_timeout::<()>(Duration::ZERO),
                            Err(dreamvm_native::process::RecvTimeout::Timeout)
                        ),
                        "sample leaves no unread logical mail"
                    );
                    completed
                        .send(ApplySample {
                            pid: pid.clone(),
                            elapsed,
                        })
                        .expect("host receives timed thread sample");
                    if case == ApplyCase::FirstMfa {
                        return Ok(());
                    }
                }
            }))
            .expect("apply benchmark thread starts"),
        Home::Fiber => node
            .spawn_process_blocking(
                ProcessSpec::fiber(move |ctx| {
                    let pid = ctx.self_pid();
                    let thread = std::thread::current().id();
                    assert!(
                        ctx.try_recv::<()>().is_none(),
                        "fresh fiber mailbox is empty"
                    );
                    if case != ApplyCase::FirstMfa {
                        let identity = ctx
                            .apply(
                                atom("convergence_apply_identity"),
                                atom("target_self"),
                                vec![],
                            )
                            .expect("warm fiber enters loaded BEAM as itself");
                        ApplyCase::WarmMfa.check(identity, &pid, 0);
                        assert_eq!(std::thread::current().id(), thread);
                        completed
                            .send(ApplySample {
                                pid: pid.clone(),
                                elapsed: Duration::ZERO,
                            })
                            .expect("host observes warm fiber readiness");
                    }
                    loop {
                        let iterations = loop {
                            match requests.try_recv() {
                                Ok(iterations) => break iterations,
                                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                                    return Ok(());
                                }
                                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                                    ctx.sleep(Duration::from_millis(1));
                                }
                            }
                        };
                        let started = Instant::now();
                        for sequence in 0..iterations {
                            if case == ApplyCase::WarmQueuedReceive {
                                ctx.send(pid.clone(), (tag.clone(), (pid.clone(), sequence)))
                                    .expect("bounded self message is accepted");
                            }
                            let value = ctx
                                .apply(module.clone(), function.clone(), case.arguments(&tag))
                                .expect("original fiber applies loaded MFA");
                            case.check(value, &pid, sequence);
                            assert_eq!(std::thread::current().id(), thread);
                        }
                        let elapsed = started.elapsed();
                        assert!(
                            ctx.try_recv::<()>().is_none(),
                            "sample leaves no unread logical mail"
                        );
                        completed
                            .send(ApplySample {
                                pid: pid.clone(),
                                elapsed,
                            })
                            .expect("host receives timed fiber sample");
                        if case == ApplyCase::FirstMfa {
                            return Ok(());
                        }
                    }
                })
                .stack_size(128 * 1024),
            )
            .expect("apply benchmark fiber starts"),
        _ => unreachable!("same-pid process rows cover async, thread and fiber homes"),
    };
    let process = ApplyProcess {
        handle,
        commands,
        samples,
    };
    if case == ApplyCase::FirstMfa {
        process
            .commands
            .blocking_send(1)
            .expect("first sample starts after caller accepts readiness");
    } else {
        assert_eq!(process.sample(), Duration::ZERO);
    }
    process
}

fn bench_same_pid_apply(c: &mut Criterion, runtime: &Runtime) {
    let fixture_root = tempfile::tempdir().expect("on-disk fixture staging");
    let ebin = fixture_root.path().join("boundary/ebin");
    std::fs::create_dir_all(&ebin).expect("fixture library layout");
    for name in ["convergence_apply_identity", "convergence_apply_mailbox"] {
        std::fs::write(
            ebin.join(format!("{name}.beam")),
            dreamvm_test_fixtures::fixture_bytes(name),
        )
        .expect("stage unchanged pinned BEAM bytes");
    }
    let mut group = c.benchmark_group("native_boundary_same_pid_apply");
    group.throughput(Throughput::Elements(1));
    for home in [Home::AsyncTask, Home::Thread, Home::Fiber] {
        let vm = Vm::start_blocking(
            VmConfig::new()
                .tokio_handle(runtime.handle().clone())
                .thread_ceiling(1)
                .library_dir(fixture_root.path()),
        )
        .expect("apply benchmark VM starts");
        // Isolated eval loads and checks modules only during untimed setup.
        // It is never substituted for the resident ctx.apply being measured.
        let _: Pid = vm
            .node()
            .eval_blocking(
                "convergence_apply_identity",
                "target_self",
                &[] as &[u64],
                CALL_TIMEOUT,
            )
            .expect("identity module preloads");
        let queue: u64 = vm
            .node()
            .eval_blocking(
                "convergence_apply_mailbox",
                "queue_len",
                &[] as &[u64],
                CALL_TIMEOUT,
            )
            .expect("mailbox module preloads");
        assert_eq!(queue, 0);
        for case in ApplyCase::ALL {
            let id = BenchmarkId::new(home.id(), case.id());
            if case == ApplyCase::FirstMfa {
                group.bench_function(id, |bench| {
                    bench.iter_custom(|iterations| {
                        let mut elapsed = Duration::ZERO;
                        for _ in 0..iterations {
                            let process = start_apply_process(vm.node(), home, case);
                            elapsed += process.sample();
                            process.finish();
                        }
                        elapsed
                    })
                });
            } else {
                let process = start_apply_process(vm.node(), home, case);
                group.bench_function(id, |bench| {
                    bench.iter_custom(|iterations| {
                        process
                            .commands
                            .blocking_send(iterations)
                            .expect("bounded sample command");
                        process.sample()
                    })
                });
                process.finish();
            }
        }
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
    group.finish();
}

// Service rows include the incoming public host call and its reply. They do
// not use the process rows' internal clock or subtract envelope costs.
#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply((Pid, u64))]
struct ServiceApplyRequest {
    mode: u64,
    sequence: u64,
}

#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply(Pid)]
struct CallerIdentity;

struct CallerIdentityService;
impl GenServer for CallerIdentityService {
    type State = ();
    fn init(_: EtfTerm) -> Result<(), EtfTerm> {
        Ok(())
    }
    fn handle_call(state: (), call: Call, _: &mut Ctx<'_>) -> CallReply<()> {
        let caller = call.caller.clone();
        call.reply(EtfTerm::Pid(caller), state)
    }
    fn handle_cast(state: (), _: EtfTerm, _: &mut Ctx<'_>) -> Action<()> {
        Action::Continue { state }
    }
    fn handle_info(state: (), _: EtfTerm, _: &mut Ctx<'_>) -> Action<()> {
        Action::Continue { state }
    }
}

fn service_apply_target(mode: u64) -> (Atom, Atom, Vec<OwnedTerm>) {
    match mode {
        0 => (
            atom("convergence_apply_identity"),
            atom("target_self"),
            vec![],
        ),
        1 => (
            atom("convergence_apply_mailbox"),
            atom("take"),
            vec![OwnedTerm::portable_atom(atom("boundary_sample"))],
        ),
        2 => (atom("convergence_apply_mailbox"), atom("queue_len"), vec![]),
        _ => unreachable!("caller-owned mode has a typed call action"),
    }
}

fn service_apply_reply(mode: u64, sequence: u64, value: OwnedTerm, pid: Pid) -> (Pid, u64) {
    match mode {
        0 => {
            assert_eq!(decode_owned::<Pid>(value), pid);
            (pid, sequence)
        }
        1 => {
            let returned = decode_owned::<(Pid, u64)>(value);
            assert_eq!(returned, (pid, sequence));
            returned
        }
        2 => (pid, decode_owned::<u64>(value)),
        _ => unreachable!(),
    }
}

struct TypedApplyService {
    target: Atom,
}
impl TypedGenServer for TypedApplyService {
    type Calls = ServiceApplyRequest;
    type Cast = NoMessage;
    type Info = NoMessage;
}
impl HandleCall<ServiceApplyRequest> for TypedApplyService {
    fn handle_call(
        &mut self,
        request: ServiceApplyRequest,
        ctx: &mut SvcCtx<'_>,
    ) -> TypedCallReply<(Pid, u64), Self> {
        let pid = ctx.self_pid().clone();
        let ServiceApplyRequest { mode, sequence } = request;
        if mode == 4 {
            return TypedCallReply::stop((pid, 0), OwnedTerm::portable_atom(atom("normal")));
        }
        if mode == 3 {
            return TypedCallReply::call(
                ctx,
                self.target.clone(),
                CallerIdentity,
                CALL_TIMEOUT,
                move |_, result, context| {
                    assert_eq!(*context.self_pid(), pid);
                    assert_eq!(result.unwrap(), pid);
                    TypedCallReply::Reply((pid, sequence))
                },
            );
        }
        if mode == 1 {
            ctx.send_self((atom("boundary_sample"), (pid.clone(), sequence)))
                .expect("one service self message is accepted");
        }
        let (module, function, arguments) = service_apply_target(mode);
        TypedCallReply::apply(module, function, arguments, move |_, result, context| {
            assert_eq!(*context.self_pid(), pid);
            TypedCallReply::Reply(service_apply_reply(mode, sequence, result.unwrap(), pid))
        })
    }
}

fn raw_sequence(value: u64) -> EtfTerm {
    if let Ok(value) = u8::try_from(value) {
        EtfTerm::SmallInteger(value)
    } else if let Ok(value) = i32::try_from(value) {
        EtfTerm::Integer(value)
    } else {
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: value.to_le_bytes().to_vec(),
        })
    }
}

struct RawApplyService;
impl GenServer for RawApplyService {
    type State = ();
    fn init(_: EtfTerm) -> Result<(), EtfTerm> {
        Ok(())
    }
    fn handle_call(state: (), call: Call, ctx: &mut Ctx<'_>) -> CallReply<()> {
        let EtfTerm::Tuple(fields) = &call.request else {
            panic!("service request tuple")
        };
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0], EtfTerm::Atom(atom("service_apply_request")));
        let mode = erly_etf::term_to_u64(&fields[1]).unwrap();
        let sequence = erly_etf::term_to_u64(&fields[2]).unwrap();
        let pid = ctx.self_pid();
        if mode == 4 {
            return call.stop(
                EtfTerm::Tuple(vec![EtfTerm::Pid(pid), raw_sequence(0)]),
                EtfTerm::Atom(atom("normal")),
                state,
            );
        }
        if mode == 3 {
            return CallReply::call(
                state,
                ctx,
                atom("boundary_caller_identity"),
                CallerIdentity,
                CALL_TIMEOUT,
                move |state, result, context| {
                    assert_eq!(context.self_pid(), pid);
                    assert_eq!(result.unwrap().to_erly(), pid);
                    call.reply(
                        EtfTerm::Tuple(vec![EtfTerm::Pid(pid), raw_sequence(sequence)]),
                        state,
                    )
                },
            );
        }
        if mode == 1 {
            ctx.send_self(EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("boundary_sample")),
                EtfTerm::Tuple(vec![EtfTerm::Pid(pid.clone()), raw_sequence(sequence)]),
            ]))
            .expect("one raw service self message is accepted");
        }
        let (module, function, arguments) = service_apply_target(mode);
        CallReply::apply(
            state,
            module,
            function,
            arguments,
            move |state, result, context| {
                assert_eq!(context.self_pid(), pid);
                let value = result.unwrap();
                let returned_sequence = match mode {
                    0 => {
                        assert_eq!(decode_owned::<Pid>(value).to_erly(), pid);
                        sequence
                    }
                    1 => {
                        let (returned_pid, returned_sequence) = decode_owned::<(Pid, u64)>(value);
                        assert_eq!(returned_pid.to_erly(), pid);
                        assert_eq!(returned_sequence, sequence);
                        returned_sequence
                    }
                    2 => decode_owned::<u64>(value),
                    _ => unreachable!(),
                };
                call.reply(
                    EtfTerm::Tuple(vec![EtfTerm::Pid(pid), raw_sequence(returned_sequence)]),
                    state,
                )
            },
        )
    }
    fn handle_cast(state: (), _: EtfTerm, _: &mut Ctx<'_>) -> Action<()> {
        Action::Continue { state }
    }
    fn handle_info(state: (), _: EtfTerm, _: &mut Ctx<'_>) -> Action<()> {
        Action::Continue { state }
    }
}

fn start_apply_service(node: &Node, home: Home) -> ProcessHandle {
    match home {
        Home::TypedGenServer => {
            let target = atom("boundary_caller_identity");
            node.spawn_service_blocking(ServiceSpec::typed(move || TypedApplyService {
                target: target.clone(),
            }))
            .expect("typed apply service starts")
        }
        Home::RawGenServer => node
            .spawn_service_blocking(ServiceSpec::gen_server::<RawApplyService>(EtfTerm::Nil))
            .expect("raw apply service starts"),
        _ => unreachable!(),
    }
}

fn service_apply_sample(service: &ProcessHandle, mode: u64, iterations: u64) -> Duration {
    let started = Instant::now();
    for sequence in 0..iterations {
        let reply = service
            .call_blocking(ServiceApplyRequest { mode, sequence }, CALL_TIMEOUT)
            .expect("complete service operation returns");
        assert_eq!(black_box(reply), (service.pid().clone(), sequence));
    }
    let elapsed = started.elapsed();
    // One public barrier call probes the real resident queue outside timing.
    let (pid, count) = service
        .call_blocking(
            ServiceApplyRequest {
                mode: 2,
                sequence: 0,
            },
            CALL_TIMEOUT,
        )
        .expect("service mailbox cutoff completes");
    assert_eq!(&pid, service.pid());
    assert_eq!(count, 0, "sample leaves no service mail backlog");
    elapsed
}

fn finish_apply_service(service: ProcessHandle) {
    let reply = service
        .call_blocking(
            ServiceApplyRequest {
                mode: 4,
                sequence: 0,
            },
            CALL_TIMEOUT,
        )
        .expect("service stop returns its promised reply");
    assert_eq!(reply, (service.pid().clone(), 0));
    let reason = service
        .wait_timeout_blocking(CALL_TIMEOUT)
        .expect("sample service retires");
    assert!(matches!(
        decode_owned::<Atom>(reason).as_str(),
        "normal" | "noproc"
    ));
}

fn bench_service_apply(c: &mut Criterion, runtime: &Runtime) {
    let fixture_root = tempfile::tempdir().expect("on-disk service fixture staging");
    let ebin = fixture_root.path().join("boundary/ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    for name in ["convergence_apply_identity", "convergence_apply_mailbox"] {
        std::fs::write(
            ebin.join(format!("{name}.beam")),
            dreamvm_test_fixtures::fixture_bytes(name),
        )
        .unwrap();
    }
    let otp = [
        "gen_server",
        "gen",
        "erlang",
        "erts_internal",
        "lists",
        "proc_lib",
    ];
    for name in otp {
        std::fs::write(
            ebin.join(format!("{name}.beam")),
            dreamvm_test_fixtures::otp_fixture_bytes(name).unwrap(),
        )
        .unwrap();
    }
    let mut group = c.benchmark_group("native_boundary_service_apply");
    group.throughput(Throughput::Elements(1));
    for home in [Home::TypedGenServer, Home::RawGenServer] {
        let vm = Vm::start_blocking(
            VmConfig::new()
                .tokio_handle(runtime.handle().clone())
                .library_dir(fixture_root.path()),
        )
        .expect("service apply VM starts");
        for name in otp
            .into_iter()
            .chain(["convergence_apply_identity", "convergence_apply_mailbox"])
        {
            drop(
                vm.node()
                    .eval_terms_blocking(name, "module_info", vec![], CALL_TIMEOUT)
                    .expect("explicit committed code admission outside timing"),
            );
        }
        let _target = vm
            .node()
            .spawn_service_blocking(
                ServiceSpec::gen_server::<CallerIdentityService>(EtfTerm::Nil)
                    .registered(atom("boundary_caller_identity")),
            )
            .expect("caller identity target starts");
        for (name, mode, first) in [
            ("first_in_service_mfa", 0, true),
            ("warm_mfa", 0, false),
            ("warm_send_receive", 1, false),
            ("warm_caller_owned_call", 3, false),
        ] {
            let id = BenchmarkId::new(home.id(), name);
            if first {
                group.bench_function(id, |bench| {
                    bench.iter_custom(|iterations| {
                        let mut elapsed = Duration::ZERO;
                        for _ in 0..iterations {
                            let service = start_apply_service(vm.node(), home);
                            elapsed += service_apply_sample(&service, mode, 1);
                            finish_apply_service(service);
                        }
                        elapsed
                    })
                });
            } else {
                let service = start_apply_service(vm.node(), home);
                service_apply_sample(&service, mode, 1);
                group.bench_function(id, |bench| {
                    bench.iter_custom(|iterations| service_apply_sample(&service, mode, iterations))
                });
                finish_apply_service(service);
            }
        }
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
    group.finish();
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
    bench_same_pid_apply(&mut criterion, &runtime);
    bench_service_apply(&mut criterion, &runtime);
    #[cfg(feature = "beam")]
    mixed::bench(&mut criterion, &runtime);
    criterion.final_summary();
}
