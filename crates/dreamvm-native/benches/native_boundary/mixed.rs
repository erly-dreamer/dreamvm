//! Complete warm incoming calls with a separately runnable BEAM sibling.
//!
//! Four callers each keep one operation outstanding. Timing includes caller
//! task creation/join, public request/reply, self-send, same-pid BEAM work,
//! forced GC, selective receive, owned decoding and exact result checks.
//! Boot, code admission, original home/sibling creation, placement probes,
//! post-sample mailbox probes and monitored teardown stay outside timing.
//! Counts 1 and 4 configure schedulers; actual returned scheduler IDs are
//! observed independently and do not imply balanced placement or saturation.
//! These rows report complete-operation mean/throughput, not latency tails.
//! The async and fiber homes are measured; the thread home and typed service
//! callbacks have no same-pid apply operation.
use super::*;
use dreamvm_native::embed::SchedulerTopology;

const CALLERS: usize = 4;
const MODULE: &str = "native_boundary_mixed";

#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply(Reply)]
struct Request {
    mode: u64,
    sequence: u64,
}

#[derive(Debug, Decode, Encode)]
struct Reply {
    pid: Pid,
    sibling: Pid,
    sequence: u64,
    caller_scheduler: u64,
    sibling_scheduler: u64,
}

#[derive(Default)]
struct State {
    sibling: Option<Pid>,
}

fn target(mode: u64, sequence: u64) -> (&'static str, Vec<OwnedTerm>) {
    match mode {
        0 => ("start", vec![]),
        1 => (
            "step",
            vec![OwnedTerm::from_i64(sequence.try_into().unwrap())],
        ),
        2 => ("stop", vec![]),
        3 => ("queue_len", vec![]),
        _ => unreachable!("bounded mixed benchmark protocol"),
    }
}

fn checked(state: &mut State, pid: Pid, request: Request, value: OwnedTerm) -> Reply {
    let mut reply = Reply {
        pid: pid.clone(),
        sibling: pid.clone(),
        sequence: request.sequence,
        caller_scheduler: 0,
        sibling_scheduler: 0,
    };
    match request.mode {
        0 => {
            let sibling = decode_owned::<Pid>(&value);
            assert_ne!(sibling, pid);
            assert!(state.sibling.replace(sibling).is_none());
        }
        1 => {
            let (
                actual,
                sibling,
                sequence,
                (caller_home, sibling_home),
                (work, progress, checksum),
            ) = decode_owned::<(Pid, Pid, u64, (u64, u64), (u64, u64, u64))>(&value);
            assert_eq!(actual, pid);
            assert_eq!(Some(&sibling), state.sibling.as_ref());
            assert_eq!(sequence, request.sequence);
            assert_eq!((work, progress, checksum), (16016000, 4004000, 2016));
            reply.caller_scheduler = caller_home;
            reply.sibling_scheduler = sibling_home;
        }
        2 => assert_eq!(decode_owned::<u64>(&value), request.sequence),
        3 => assert_eq!(decode_owned::<u64>(&value), 0),
        _ => unreachable!(),
    }
    reply.sibling = state.sibling.as_ref().unwrap().clone();
    reply
}

fn payload(sequence: u64) -> (Atom, u64, Vec<u64>) {
    (atom("boundary_payload"), sequence, (0..64).collect())
}

fn start(node: &Node, home: Home) -> ProcessHandle {
    match home {
        Home::AsyncTask => node
            .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
                let pid = ctx.self_pid();
                let mut state = State::default();
                while let Some(delivery) = ctx.recv::<Request>().await {
                    if let Delivery::Call { msg, from } = delivery {
                        if msg.mode == 1 {
                            ctx.send(pid.clone(), payload(msg.sequence)).await.unwrap();
                        }
                        let (function, args) = target(msg.mode, msg.sequence);
                        let stop = msg.mode == 2;
                        let value: OwnedTerm = ctx.apply(MODULE, function, &args).await.unwrap();
                        assert_eq!(ctx.self_pid(), pid);
                        ctx.reply(from, checked(&mut state, pid.clone(), msg, value))
                            .unwrap();
                        if stop {
                            return Ok(());
                        }
                    }
                }
                Ok(())
            }))
            .unwrap(),
        Home::Fiber => node
            .spawn_process_blocking(
                ProcessSpec::fiber(|ctx| {
                    let pid = ctx.self_pid();
                    let thread = std::thread::current().id();
                    let mut state = State::default();
                    loop {
                        if let Delivery::Call { msg, from } = ctx.recv::<Request>() {
                            if msg.mode == 1 {
                                ctx.send(pid.clone(), payload(msg.sequence)).unwrap();
                            }
                            let (function, args) = target(msg.mode, msg.sequence);
                            let stop = msg.mode == 2;
                            let value: OwnedTerm = ctx.apply(MODULE, function, &args).unwrap();
                            assert_eq!(ctx.self_pid(), pid);
                            assert_eq!(std::thread::current().id(), thread);
                            ctx.reply(from, checked(&mut state, pid.clone(), msg, value))
                                .unwrap();
                            if stop {
                                return Ok(());
                            }
                        }
                    }
                })
                .stack_size(128 * 1024),
            )
            .unwrap(),
        Home::TypedGenServer | Home::Thread => {
            unreachable!("the mixed rows cover the async and fiber homes")
        }
    }
}

async fn sample(
    handles: &[ProcessHandle],
    counters: &mut [u64],
    schedulers: u64,
    iterations: u64,
) -> Duration {
    let started = Instant::now();
    let mut tasks = JoinSet::new();
    for (index, handle) in handles.iter().enumerate() {
        let handle = handle.clone();
        let mut sequence = counters[index];
        tasks.spawn(async move {
            for _ in 0..iterations {
                sequence += 1;
                let reply = handle
                    .call(Request { mode: 1, sequence }, CALL_TIMEOUT)
                    .await
                    .unwrap();
                assert_eq!(reply.pid, handle.pid());
                assert_eq!(reply.sequence, sequence);
                assert!((1..=schedulers).contains(&reply.caller_scheduler));
                assert!((1..=schedulers).contains(&reply.sibling_scheduler));
                black_box(reply);
            }
            (index, sequence)
        });
    }
    while let Some(task) = tasks.join_next().await {
        let (index, sequence) = task.unwrap();
        counters[index] = sequence;
    }
    started.elapsed()
}

pub(super) fn bench(c: &mut Criterion, runtime: &Runtime) {
    let project = [MODULE, "convergence_mixed_target"];
    let otp = [
        "erlang",
        "erts_internal",
        "lists",
        "gen_server",
        "gen",
        "proc_lib",
    ];
    let mut group = c.benchmark_group("native_boundary_mixed_c4");
    group.throughput(Throughput::Elements(CALLERS as u64));
    for count in [1, 4] {
        for home in [Home::AsyncTask, Home::Fiber] {
            let mut config = VmConfig::new()
                .scheduler_topology(SchedulerTopology::new(count).unwrap())
                .thread_ceiling(CALLERS);
            for name in project {
                config =
                    config.with_beam_bytes(dreamvm_test_support::fixtures::fixture_bytes(name));
            }
            for name in otp {
                config = config.with_beam_bytes(
                    dreamvm_test_support::fixtures::otp_fixture_bytes(name).unwrap(),
                );
            }
            let vm = Vm::start_blocking(config).unwrap();
            for name in otp.into_iter().chain(project) {
                let _: OwnedTerm = vm
                    .node()
                    .eval_blocking(name, "module_info", &[] as &[u64], CALL_TIMEOUT)
                    .unwrap();
            }
            let handles: Vec<_> = (0..CALLERS).map(|_| start(vm.node(), home)).collect();
            let mut counters = vec![0; CALLERS];
            for handle in &handles {
                let started = runtime
                    .block_on(handle.call(
                        Request {
                            mode: 0,
                            sequence: 0,
                        },
                        CALL_TIMEOUT,
                    ))
                    .unwrap();
                assert_eq!(started.pid, handle.pid());
            }
            // Untimed complete operation exposes actual placement and warms
            // each process. Scheduler count alone is not placement evidence.
            runtime.block_on(sample(&handles, &mut counters, count as u64, 1));
            for handle in &handles {
                let observed = runtime
                    .block_on(handle.call(
                        Request {
                            mode: 1,
                            sequence: 2,
                        },
                        CALL_TIMEOUT,
                    ))
                    .unwrap();
                eprintln!(
                    "mixed home={} schedulers={} caller={} sibling={} caller_scheduler={} sibling_scheduler={}",
                    home.id(),
                    count,
                    observed.pid,
                    observed.sibling,
                    observed.caller_scheduler,
                    observed.sibling_scheduler
                );
            }
            counters.fill(2);
            group.bench_function(BenchmarkId::new(home.id(), count), |bench| {
                bench.iter_custom(|iterations| {
                    let elapsed =
                        runtime.block_on(sample(&handles, &mut counters, count as u64, iterations));
                    for (handle, sequence) in handles.iter().zip(&counters) {
                        runtime
                            .block_on(handle.call(
                                Request {
                                    mode: 3,
                                    sequence: *sequence,
                                },
                                CALL_TIMEOUT,
                            ))
                            .unwrap();
                    }
                    elapsed
                });
            });
            for (handle, sequence) in handles.iter().zip(counters) {
                runtime
                    .block_on(handle.call(Request { mode: 2, sequence }, CALL_TIMEOUT))
                    .unwrap();
                let reason = handle.wait_timeout_blocking(CALL_TIMEOUT).unwrap();
                assert!(
                    reason
                        .as_atom()
                        .is_some_and(|reason| matches!(reason.as_str(), "normal" | "noproc"))
                );
            }
            drop(handles);
            assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        }
    }
    group.finish();
}
