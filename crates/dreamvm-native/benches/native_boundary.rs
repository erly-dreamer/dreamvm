//! Codec and resident-process costs at DREAM's public Rust boundary.
//!
//! One request protocol is driven through a typed gen_server and the async,
//! thread, and fiber process homes. Everything comes from
//! `dreamvm_native::prelude` plus named SDK modules. Each service runs in its
//! own single-scheduler VM so an idle service from one home cannot affect
//! another row.
//!
//! The control shape is a small tagged variant. The typed binary shape carries
//! 64 KiB as `Bytes`; its typed encoding and decoding copy the bytes. The codec
//! rows encode the request into an `OwnedTerm`, decode it, and do the same for
//! the reply, without a VM. Full round-trip rows use eight concurrent caller
//! tasks against one resident service and include public call encoding,
//! mailbox delivery, scheduling, service decoding, reply encoding, reply
//! routing, and caller decoding.
//!
//! Full round-trip samples create and join the eight caller tasks once; that
//! setup is included and amortized across the sample's calls. The VM uses one
//! scheduler and a four-worker Tokio runtime.
//!
//! With the `beam` feature, the same-pid apply group uses loaded, committed
//! BEAM fixtures from the async and fiber homes. The first-in-process row
//! starts a fresh native process per operation; VM, module loading and
//! process setup are outside its duration. Warm rows reuse one process after
//! an untimed identity apply. All apply rows time the complete public
//! `apply` and its typed result decoding and checks. The queued row also
//! includes sending one compound message to self and its consumption by the
//! applied BEAM receive. The original pid is checked, and each sample checks
//! that no unread mail remains outside timing. A bounded Rust control channel
//! carries sample sizes only, never BEAM mail. Fiber sleeps through its
//! scheduler-aware operation while waiting and checks that each apply resumes
//! on its original scheduler thread. Isolated `Node::eval` preloads the
//! fixture modules during setup and is not timed as same-pid work.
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

#[cfg(feature = "beam")]
#[path = "native_boundary/mixed.rs"]
mod mixed;

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, Throughput};
use dreamvm_native::prelude::*;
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

fn encode_owned<T: Encode>(value: &T) -> OwnedTerm {
    OwnedTerm::encode(value).expect("benchmark value encodes")
}

fn decode_owned<T: for<'a> Decode<'a>>(source: &OwnedTerm) -> T {
    source.decode().expect("benchmark value decodes")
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

fn codec_round_trip(request: &BoundaryCall) -> BoundaryReply {
    let request = decode_owned::<BoundaryCall>(&encode_owned(request));
    decode_owned::<BoundaryReply>(&encode_owned(&reply_for(request)))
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
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<BoundaryReply, Self> {
        TypedCallReply::Reply(reply_for(request))
    }
}

#[derive(Clone, Copy)]
enum Home {
    TypedGenServer,
    AsyncTask,
    Thread,
    Fiber,
}

impl Home {
    const ALL: [Self; 4] = [
        Self::TypedGenServer,
        Self::AsyncTask,
        Self::Thread,
        Self::Fiber,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::TypedGenServer => "typed_gen_server",
            Self::AsyncTask => "async_task",
            Self::Thread => "thread",
            Self::Fiber => "fiber",
        }
    }
}

fn start_service(home: Home) -> (Vm, ProcessHandle) {
    let vm = Vm::start_blocking(VmConfig::new().schedulers(1).thread_ceiling(1))
        .expect("benchmark VM starts");
    let node = vm.node();
    let name = atom(home.id());

    let handle = match home {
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
                black_box(codec_round_trip(&shape.request(black_box(sequence))))
            });
        });
    }
    group.finish();
}

fn bench_round_trips(c: &mut Criterion, runtime: &Runtime) {
    let mut group = c.benchmark_group("native_boundary_roundtrip_c8");
    group.throughput(Throughput::Elements(CALLER_CONCURRENCY as u64));

    for home in Home::ALL {
        let (vm, handle) = start_service(home);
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

#[cfg(feature = "beam")]
mod same_pid_apply {
    use std::sync::mpsc;

    use super::*;

    const IDENTITY: &str = "convergence_apply_identity";
    const MAILBOX: &str = "convergence_apply_mailbox";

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
            assert_eq!(sample.pid, self.handle.pid());
            sample.elapsed
        }

        fn finish(self) {
            drop(self.commands);
            let reason = self
                .handle
                .wait_timeout_blocking(CALL_TIMEOUT)
                .expect("original native process exits after sample commands close");
            // This address is not a join handle: a wait registered after the
            // native body's normal exit reports noproc.
            assert!(
                reason
                    .as_atom()
                    .is_some_and(|reason| matches!(reason.as_str(), "normal" | "noproc"))
            );
        }
    }

    fn tag() -> Atom {
        atom("boundary_sample")
    }

    fn start(node: &Node, home: Home, case: ApplyCase) -> ApplyProcess {
        let (commands, mut requests) = tokio::sync::mpsc::channel::<u64>(1);
        let (completed, samples) = mpsc::sync_channel(1);
        let handle = match home {
            Home::AsyncTask => node
                .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                    let pid = ctx.self_pid();
                    if case == ApplyCase::FirstMfa {
                        assert!(ctx.recv_timeout::<()>(Duration::ZERO).await.is_err());
                    } else {
                        let identity: Pid = ctx
                            .apply(IDENTITY, "target_self", &[] as &[Atom])
                            .await
                            .expect("warm process enters loaded BEAM as itself");
                        assert_eq!(identity, pid);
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
                                ctx.send(pid.clone(), (tag(), (pid.clone(), sequence)))
                                    .await
                                    .expect("bounded self message is accepted");
                                let value: (Pid, u64) = ctx
                                    .apply(MAILBOX, "take", &[tag()])
                                    .await
                                    .expect("original async process receives its message");
                                assert_eq!(black_box(value), (pid.clone(), sequence));
                            } else {
                                let value: Pid = ctx
                                    .apply(IDENTITY, "target_self", &[] as &[Atom])
                                    .await
                                    .expect("original async process applies loaded MFA");
                                assert_eq!(black_box(value), pid);
                            }
                        }
                        let elapsed = started.elapsed();
                        assert!(
                            ctx.recv_timeout::<()>(Duration::ZERO).await.is_err(),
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
                            let identity: Pid = ctx
                                .apply(IDENTITY, "target_self", &[] as &[Atom])
                                .expect("warm fiber enters loaded BEAM as itself");
                            assert_eq!(identity, pid);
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
                                    ctx.send(pid.clone(), (tag(), (pid.clone(), sequence)))
                                        .expect("bounded self message is accepted");
                                    let value: (Pid, u64) = ctx
                                        .apply(MAILBOX, "take", &[tag()])
                                        .expect("original fiber receives its message");
                                    assert_eq!(black_box(value), (pid.clone(), sequence));
                                } else {
                                    let value: Pid = ctx
                                        .apply(IDENTITY, "target_self", &[] as &[Atom])
                                        .expect("original fiber applies loaded MFA");
                                    assert_eq!(black_box(value), pid);
                                }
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
            Home::TypedGenServer | Home::Thread => {
                unreachable!("same-pid process rows cover the async and fiber homes")
            }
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

    pub(super) fn bench(c: &mut Criterion) {
        let mut group = c.benchmark_group("native_boundary_same_pid_apply");
        group.throughput(Throughput::Elements(1));
        for home in [Home::AsyncTask, Home::Fiber] {
            let vm = Vm::start_blocking(
                VmConfig::new()
                    .schedulers(1)
                    .thread_ceiling(1)
                    .with_beam_bytes(dreamvm_test_support::fixtures::fixture_bytes(IDENTITY))
                    .with_beam_bytes(dreamvm_test_support::fixtures::fixture_bytes(MAILBOX)),
            )
            .expect("apply benchmark VM starts");
            // Isolated eval checks the loaded modules only during untimed setup.
            // It is never substituted for the resident apply being measured.
            let _: Pid = vm
                .node()
                .eval_blocking(IDENTITY, "target_self", &[] as &[u64], CALL_TIMEOUT)
                .expect("identity module is loaded");
            let queue: u64 = vm
                .node()
                .eval_blocking(MAILBOX, "queue_len", &[] as &[u64], CALL_TIMEOUT)
                .expect("mailbox module is loaded");
            assert_eq!(queue, 0);
            for case in ApplyCase::ALL {
                let id = BenchmarkId::new(home.id(), case.id());
                if case == ApplyCase::FirstMfa {
                    group.bench_function(id, |bench| {
                        bench.iter_custom(|iterations| {
                            let mut elapsed = Duration::ZERO;
                            for _ in 0..iterations {
                                let process = start(vm.node(), home, case);
                                elapsed += process.sample();
                                process.finish();
                            }
                            elapsed
                        })
                    });
                } else {
                    let process = start(vm.node(), home, case);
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
    #[cfg(feature = "beam")]
    {
        same_pid_apply::bench(&mut criterion);
        mixed::bench(&mut criterion, &runtime);
    }
    criterion.final_summary();
}
