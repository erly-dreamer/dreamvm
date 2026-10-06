//! One job through DREAM's three receive-loop process homes.
//!
//! Runs the same typed `JobProtocol` through a thread process (a transient
//! supervised child that fails and is restarted), an async process that
//! awaits the worker, and a linked fiber whose straight-line `recv` traps the
//! worker's exit as a typed delivery. Sets `thread_ceiling(1)` to show
//! immediate admission rejection (`SpawnError::ThreadPoolSaturated`) and
//! exercises the native gen-call envelope from a fiber.
//!
//! See `README.md` for the runnable story and
//! `docs/reference/rust-sdk/lifecycle.md` for links, exit reasons, init
//! timeouts, and supervision.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_native::prelude::*;
use dreamvm_native::process::{Child, RestartType, SpawnError, SupervisorSpec};

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct JobResult {
    value: u64,
}

#[derive(Clone, Decode, Encode, Request)]
#[reply(JobResult)]
enum JobProtocol {
    Run(u64),
    Block(u64),
    Await,
    Completed(JobResult),
}

#[derive(Debug, PartialEq, Eq)]
struct RunReport {
    result: JobResult,
    thread_overflow_rejected: bool,
    worker_exit_observed: bool,
    worker_restarted: bool,
    shutdown: ShutdownOutcome,
}

fn run_job(input: u64) -> Result<RunReport, Box<dyn std::error::Error>> {
    // Thread processes are deliberately scarce. A blocking integration should
    // meet a visible admission limit instead of quietly creating more threads.
    let vm = Vm::start_blocking(VmConfig::new().thread_ceiling(1))?;
    let node = vm.node();

    // This pair exercises the fiber-side gen_call machinery in the native-only
    // kernel. The fiber parks while the async process handles the request; no
    // BEAM interpreter is linked into this example.
    let echo = node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        loop {
            match ctx.recv::<JobProtocol>().await {
                Some(Delivery::Call {
                    msg: JobProtocol::Run(input),
                    from,
                }) => {
                    let _ = ctx.reply(from, JobResult { value: input + 1 });
                }
                Some(_) => {}
                None => return Ok(()),
            }
        }
    }))?;
    let echo_pid = echo.pid().clone();
    let (fiber_call_tx, fiber_call_rx) = mpsc::channel();
    let fiber_call = node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let result = fiber
            .call(echo_pid, JobProtocol::Run(41), Duration::from_millis(1_000))
            .expect("native fiber call succeeds");
        fiber_call_tx.send(result).ok();
        Ok(())
    }))?;
    assert_eq!(
        fiber_call_rx.recv_timeout(Duration::from_secs(1))?,
        JobResult { value: 42 }
    );
    // A ProcessHandle is an address rather than a retained join result. For a
    // short-lived process, the monitor either registers before exit and sees
    // `normal`, or arrives after reclamation and sees `noproc`.
    let fiber_exit = fiber_call.wait_blocking()?;
    let fiber_reason = fiber_exit
        .as_portable_atom()
        .ok_or("fiber exit reason is not an atom")?;
    assert!(matches!(fiber_reason.as_str(), "normal" | "noproc"));

    let (fiber_waiting_tx, fiber_waiting_rx) = mpsc::channel();
    let (worker_exit_tx, worker_exit_rx) = mpsc::channel();
    let (worker_started_tx, worker_started_rx) = mpsc::channel();
    let result_board = node.spawn_process_blocking(
        ProcessSpec::fiber(move |fiber| {
            loop {
                if let Delivery::Call {
                    msg: JobProtocol::Await,
                    from,
                } = fiber.recv::<JobProtocol>()
                {
                    fiber_waiting_tx.send(()).ok();
                    let mut result = None;
                    let mut worker_exited = false;
                    loop {
                        match fiber.recv::<JobProtocol>() {
                            Delivery::Info(JobProtocol::Completed(completed)) => {
                                result = Some(completed);
                            }
                            Delivery::Exit { .. } => {
                                worker_exited = true;
                                worker_exit_tx.send(()).ok();
                            }
                            _ => {}
                        }
                        if let (Some(result), true) = (&result, worker_exited) {
                            let _ = fiber.reply(from, result.clone());
                            break;
                        }
                    }
                }
            }
        })
        // Fiber stacks are cheap but finite. Size them for the straight-line
        // work they actually perform.
        .stack_size(128 * 1024)
        // Links normally propagate exits. This process opts into observing the
        // worker's exit as a typed lifecycle delivery instead.
        .trap_exit(true)
        .init_timeout(Duration::from_secs(1)),
    )?;

    let result_board_parent = result_board.clone();
    let worker_child = Child::process(atom("blocking_worker"), move || {
        let result_board_parent = result_board_parent.clone();
        let worker_started_tx = worker_started_tx.clone();
        ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            worker_started_tx.send(()).ok();
            loop {
                match ctx.recv::<JobProtocol>() {
                    Some(Delivery::Call {
                        msg: JobProtocol::Block(input),
                        from,
                    }) => {
                        // This stands in for a blocking C library or device API.
                        // Blocking is expected in the thread home.
                        std::thread::sleep(Duration::from_millis(20));
                        let result = JobResult { value: input * 2 };
                        let _ = ctx.reply(from, result);

                        // A transient child restarts after this abnormal,
                        // non-shutdown exit. The linked result board observes
                        // the same lifecycle event independently.
                        return Err(SelectedNativeExitSource::stop(
                            "job_worker_retired".to_owned(),
                        ));
                    }
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
        })
        .registered(atom("blocking_worker"))
        .link_to_parent(result_board_parent)
        .init_timeout(Duration::from_secs(1))
    })
    .restart(RestartType::Transient);
    let _supervisor = node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .named(atom("job_supervisor"))
            .intensity(5, Duration::from_secs(60))
            .child(worker_child),
    )?;
    worker_started_rx.recv_timeout(Duration::from_secs(1))?;

    // The worker holds the only thread permit for its lifetime. Admission is
    // immediate and explicit: this second process is rejected, not queued.
    let overflow = ProcessSpec::thread(|mut ctx| {
        ctx.ready();
        Ok(())
    });
    let thread_overflow_rejected = matches!(
        node.spawn_process_blocking(overflow),
        Err(SpawnError::ThreadPoolSaturated { ceiling: 1 })
    );

    let async_node = node.clone();
    let async_result_board = result_board.clone();
    let coordinator = node.spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            loop {
                match ctx.recv::<JobProtocol>().await {
                    Some(Delivery::Call {
                        msg: JobProtocol::Run(input),
                        from,
                    }) => {
                        // The async home can await another process without
                        // occupying a scheduler thread or an OS worker thread.
                        let result = async_node
                            .call(
                                atom("blocking_worker"),
                                JobProtocol::Block(input),
                                Duration::from_secs(1),
                            )
                            .await
                            .map_err(|error| {
                                SelectedNativeExitSource::shutdown(format!(
                                    "blocking worker failed: {error}"
                                ))
                            })?;
                        async_result_board
                            .send(JobProtocol::Completed(result.clone()))
                            .await
                            .map_err(|error| {
                                SelectedNativeExitSource::shutdown(format!(
                                    "result delivery failed: {error}"
                                ))
                            })?;
                        let _ = ctx.reply(from, result);
                    }
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
        })
        .init_timeout(Duration::from_secs(1)),
    )?;

    // The fiber reads like blocking code, but its recv parks only the fiber.
    // While this host thread waits for its reply, the VM remains free to run
    // the coordinator and deliver the completion message.
    let waiting_board = result_board.clone();
    let waiting_host = std::thread::spawn(move || {
        waiting_board.call_blocking(JobProtocol::Await, Duration::from_secs(2))
    });
    fiber_waiting_rx.recv_timeout(Duration::from_secs(1))?;

    let coordinator_result =
        coordinator.call_blocking(JobProtocol::Run(input), Duration::from_secs(2))?;
    let fiber_result = waiting_host
        .join()
        .expect("result waiter thread must not panic")?;
    worker_exit_rx.recv_timeout(Duration::from_secs(1))?;
    assert_eq!(coordinator_result, fiber_result);

    // The supervisor creates a fresh ProcessSpec and a fresh pid after the
    // first worker exits. A second job resolves the registered name again and
    // therefore reaches the restarted instance rather than a stale handle.
    worker_started_rx.recv_timeout(Duration::from_secs(1))?;
    let restarted_result =
        coordinator.call_blocking(JobProtocol::Run(input), Duration::from_secs(2))?;
    assert_eq!(restarted_result, coordinator_result);

    let shutdown = vm.stop_blocking();
    Ok(RunReport {
        result: fiber_result,
        thread_overflow_rejected,
        worker_exit_observed: true,
        worker_restarted: true,
        shutdown,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let report = run_job(21)?;
    println!("job result: {}", report.result.value);
    println!("runtime: minimal");
    println!(
        "thread overflow: {}",
        if report.thread_overflow_rejected {
            "rejected"
        } else {
            "accepted"
        }
    );
    println!("worker exit: observed");
    println!("worker restart: observed");
    println!("shutdown: {:?}", report.shutdown);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_job_uses_each_process_home_and_stops_cleanly() {
        assert_eq!(
            run_job(21).expect("example job completes"),
            RunReport {
                result: JobResult { value: 42 },
                thread_overflow_rejected: true,
                worker_exit_observed: true,
                worker_restarted: true,
                shutdown: ShutdownOutcome::Drained,
            }
        );
    }
}
