//! Actual reply-cell lifecycles, including a registered cross-thread waiter.
use super::reply_fence_candidate::{
    ProcessLivenessAck, ProcessSuspensionAck, ResidentIntrospectReplyAck,
};
use super::*;
use std::future::Future;
use std::hint::black_box;
use std::pin::Pin;
use std::sync::atomic::AtomicUsize;
use std::sync::{Barrier, mpsc};
use std::task::{Context, Poll, Wake, Waker};

#[derive(Clone, Copy)]
enum End {
    Complete,
    AckDrop,
    FenceDrop,
}

trait Family: Send + 'static {
    type Ack: Send;
    type Wait: Future + Unpin;
    fn channel() -> (Self::Ack, Self::Wait);
    fn finish(ack: Self::Ack, end: End);
    fn check(result: <Self::Wait as Future>::Output, end: End) -> u64;
}

struct Liveness;
impl Family for Liveness {
    type Ack = ProcessLivenessAck;
    type Wait = ProcessLivenessWait;
    fn channel() -> (Self::Ack, Self::Wait) {
        Self::Ack::channel()
    }
    fn finish(ack: Self::Ack, end: End) {
        if matches!(end, End::AckDrop) {
            drop(black_box(ack));
            return;
        }
        let mut fence = black_box(ack).into_reply_fence();
        fence.mark_alive();
        if matches!(end, End::Complete) {
            black_box(fence).complete();
        } else {
            drop(black_box(fence));
        }
    }
    fn check(result: bool, end: End) -> u64 {
        assert_eq!(result, matches!(end, End::Complete));
        u64::from(result) + 1
    }
}

struct Suspension;
impl Family for Suspension {
    type Ack = ProcessSuspensionAck;
    type Wait = ProcessSuspensionWait;
    fn channel() -> (Self::Ack, Self::Wait) {
        Self::Ack::channel()
    }
    fn finish(ack: Self::Ack, end: End) {
        if matches!(end, End::AckDrop) {
            drop(black_box(ack));
            return;
        }
        let mut fence = black_box(ack).into_reply_fence();
        fence.select(ProcessSuspensionResult::True);
        if matches!(end, End::Complete) {
            black_box(fence).complete();
        } else {
            drop(black_box(fence));
        }
    }
    fn check(result: ProcessSuspensionResult, end: End) -> u64 {
        assert_eq!(
            result,
            if matches!(end, End::Complete) {
                ProcessSuspensionResult::True
            } else {
                ProcessSuspensionResult::Cancelled
            }
        );
        if matches!(end, End::Complete) { 3 } else { 4 }
    }
}

struct Introspection;
impl Family for Introspection {
    type Ack = ResidentIntrospectReplyAck;
    type Wait = ResidentIntrospectReplyWait;
    fn channel() -> (Self::Ack, Self::Wait) {
        Self::Ack::channel()
    }
    fn finish(ack: Self::Ack, end: End) {
        if matches!(end, End::AckDrop) {
            drop(black_box(ack));
            return;
        }
        let mut fence = black_box(ack).into_reply_fence();
        fence.select_trace_info(Ok(ResidentTraceInfoSnapshot {
            flags: 7,
            tracer: None,
            sessions: vec![(erly_symbols::Atom::known("perf_session"), Some(17))],
        }));
        if matches!(end, End::Complete) {
            black_box(fence).complete();
        } else {
            drop(black_box(fence));
        }
    }
    fn check(result: ResidentIntrospectResult, end: End) -> u64 {
        match (result, end) {
            (ResidentIntrospectResult::TraceInfo(Ok(snapshot)), End::Complete) => {
                assert_eq!(snapshot.flags, 7);
                assert!(snapshot.tracer.is_none());
                assert_eq!(snapshot.sessions.len(), 1);
                assert_eq!(snapshot.sessions[0].0.as_str(), "perf_session");
                assert_eq!(snapshot.sessions[0].1, Some(17));
                5
            }
            (ResidentIntrospectResult::Undefined, End::AckDrop | End::FenceDrop) => 6,
            _ => panic!("wrong introspection result"),
        }
    }
}

struct CallerWake {
    count: AtomicUsize,
    caller: Option<std::thread::Thread>,
}
impl Wake for CallerWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.count.fetch_add(1, Ordering::Relaxed);
        if let Some(caller) = &self.caller {
            caller.unpark();
        }
    }
}

fn pin(cpu: usize) {
    let mut set = rustix::thread::CpuSet::new();
    set.set(cpu);
    rustix::thread::sched_setaffinity(None, &set).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), set);
}

fn owner<F: Family>(
    iterations: usize,
    end: End,
    worker_cpu: Option<usize>,
    barrier: &Barrier,
) -> u64 {
    let wake = Arc::new(CallerWake {
        count: AtomicUsize::new(0),
        caller: worker_cpu.map(|_| std::thread::current()),
    });
    let waker = Waker::from(Arc::clone(&wake));
    let mut cx = Context::from_waker(&waker);
    let (sender, worker) = if let Some(cpu) = worker_cpu {
        let (sender, receiver) = mpsc::sync_channel::<F::Ack>(1);
        let worker = std::thread::spawn(move || {
            pin(cpu);
            for ack in receiver {
                F::finish(ack, end);
            }
        });
        (Some(sender), Some(worker))
    } else {
        (None, None)
    };
    barrier.wait();
    let mut digest = 0;
    for _ in 0..iterations {
        let (ack, mut wait) = black_box(F::channel());
        assert!(Pin::new(&mut wait).poll(&mut cx).is_pending());
        if let Some(sender) = &sender {
            assert!(sender.send(ack).is_ok());
        } else {
            F::finish(ack, end);
        }
        let deadline =
            worker_cpu.map(|_| std::time::Instant::now() + std::time::Duration::from_secs(5));
        let result = loop {
            if let Poll::Ready(result) = Pin::new(&mut wait).poll(&mut cx) {
                break result;
            }
            assert!(std::time::Instant::now() < deadline.unwrap());
            std::thread::park_timeout(std::time::Duration::from_millis(10));
        };
        digest += F::check(black_box(result), end);
    }
    drop(sender);
    if let Some(worker) = worker {
        worker.join().unwrap();
    }
    assert_eq!(wake.count.load(Ordering::Relaxed), iterations);
    digest
}

fn run<F: Family>(iterations: usize, end: End, threaded: bool, cpus: &[usize]) -> u64 {
    assert!(iterations > 0);
    assert!(!threaded || cpus.len().is_multiple_of(2));
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (i, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..i].contains(&cpu));
    }
    let owners = cpus.len() / if threaded { 2 } else { 1 };
    assert!(owners > 0 && iterations.is_multiple_of(owners));
    let barrier = Barrier::new(owners);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..owners)
            .map(|i| {
                let barrier = &barrier;
                scope.spawn(move || {
                    pin(cpus[i * if threaded { 2 } else { 1 }]);
                    owner::<F>(
                        iterations / owners,
                        end,
                        threaded.then(|| cpus[2 * i + 1]),
                        barrier,
                    )
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).sum()
    })
}

#[test]
#[ignore = "fixed-work reply-fence ownership release qualification"]
fn fixed_work() {
    let family = std::env::var("DREAM_REPLY_FAMILY").unwrap();
    let end = match std::env::var("DREAM_REPLY_END").unwrap().as_str() {
        "complete" => End::Complete,
        "ack-drop" => End::AckDrop,
        "fence-drop" => End::FenceDrop,
        _ => panic!("unknown end"),
    };
    let threaded = std::env::var("DREAM_REPLY_THREADED").unwrap() == "1";
    let iterations = std::env::var("DREAM_REPLY_ITERS").unwrap().parse().unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_REPLY_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let digest = match family.as_str() {
        "liveness" => run::<Liveness>(iterations, end, threaded, &cpus),
        "suspension" => run::<Suspension>(iterations, end, threaded, &cpus),
        "introspection" => run::<Introspection>(iterations, end, threaded, &cpus),
        _ => panic!("unknown family"),
    };
    println!("work_digest={iterations}:{digest}");
    println!(
        "ack_sizes={},{},{} fence_sizes={},{},{}",
        std::mem::size_of::<ProcessLivenessAck>(),
        std::mem::size_of::<ProcessSuspensionAck>(),
        std::mem::size_of::<ResidentIntrospectReplyAck>(),
        std::mem::size_of::<ProcessLivenessReplyFence>(),
        std::mem::size_of::<ProcessSuspensionReplyFence>(),
        std::mem::size_of::<ResidentIntrospectReplyFence>()
    );
}
