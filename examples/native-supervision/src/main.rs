//! A supervised Rust worker in a native-only DREAM VM.
//!
//! Adds a transient `Child::process` (an `async_task` body) to a running
//! Rust-authored supervisor, lets the first instance fail, and reaches the
//! restarted replacement through the same registered name. Then terminates the
//! child and deletes its retained spec. Configures `RestartType`,
//! `Shutdown::Timeout`, and supervisor `intensity`; calls resolve the
//! registered name to the replacement pid without caller-side churn.
//!
//! See `README.md` for the runnable story and
//! `docs/guides/coming-from-rust.md` for the process APIs and
//! feature sets.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::time::Duration;

use dreamvm_native::prelude::*;
use dreamvm_native::process::{
    Child, RestartType, Shutdown, SupervisorChildStatus, SupervisorSpec,
};

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Completed)]
struct Run {
    value: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct Completed {
    value: u64,
    generation: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct RunReport {
    first: Completed,
    after_restart: Completed,
    shutdown: ShutdownOutcome,
}

fn run() -> Result<RunReport, Box<dyn std::error::Error>> {
    // The native-processes build starts with no OTP bundle or filesystem code
    // path. DREAM owns the Tokio runtime used by the async worker below.
    let vm = Vm::start_blocking(VmConfig::new())?;
    let node = vm.node().clone();
    let generations = Arc::new(AtomicU64::new(0));
    let (started_tx, started_rx) = mpsc::channel();

    let child_generations = Arc::clone(&generations);
    let worker = Child::process(atom("job_worker"), move || {
        // The supervisor calls this factory for the initial child and every
        // restart. Each invocation must return a fresh FnOnce process body.
        let generation = child_generations.fetch_add(1, Ordering::SeqCst) + 1;
        let started_tx = started_tx.clone();

        ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            started_tx.send(generation).ok();

            loop {
                match ctx.recv::<Run>().await {
                    Some(Delivery::Call { msg, from }) => {
                        let _ = ctx.reply(
                            from,
                            Completed {
                                value: msg.value * 2,
                                generation,
                            },
                        );

                        // Simulate one failed worker. A transient child restarts
                        // after an abnormal exit, then remains alive normally.
                        if generation == 1 {
                            return Err(SelectedNativeExitSource::stop(
                                "simulated_failure".to_owned(),
                            ));
                        }
                    }
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
        })
        .registered(atom("job_worker"))
        .init_timeout(Duration::from_secs(1))
    })
    .restart(RestartType::Transient)
    .shutdown(Shutdown::Timeout(Duration::from_secs(5)));

    let supervisor = node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .named(atom("job_supervisor"))
            .intensity(3, Duration::from_secs(60)),
    )?;
    let first_worker = supervisor.start_child_blocking(worker)?;

    assert_eq!(started_rx.recv_timeout(Duration::from_secs(1))?, 1);
    let first = node.call_blocking(
        atom("job_worker"),
        Run { value: 21 },
        Duration::from_secs(2),
    )?;

    // The registered name resolves to the replacement process. Callers do not
    // need to learn its new pid or rebuild their channels after the failure.
    assert_eq!(started_rx.recv_timeout(Duration::from_secs(1))?, 2);
    let after_restart = node.call_blocking(
        atom("job_worker"),
        Run { value: 11 },
        Duration::from_secs(2),
    )?;
    let children = supervisor.children_blocking()?;
    assert!(matches!(
        &children[0].status,
        SupervisorChildStatus::Running(handle) if handle.pid() != first_worker.pid()
    ));

    supervisor.terminate_child_blocking(atom("job_worker"))?;
    supervisor.delete_child_blocking(atom("job_worker"))?;

    let shutdown = vm.stop_blocking();
    Ok(RunReport {
        first,
        after_restart,
        shutdown,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let report = run()?;
    println!(
        "first worker: {} (generation {})",
        report.first.value, report.first.generation
    );
    println!(
        "after restart: {} (generation {})",
        report.after_restart.value, report.after_restart.generation
    );
    println!("shutdown: {:?}", report.shutdown);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_restarts_the_failed_worker_behind_its_registered_name() {
        assert_eq!(
            run().expect("example runs"),
            RunReport {
                first: Completed {
                    value: 42,
                    generation: 1,
                },
                after_restart: Completed {
                    value: 22,
                    generation: 2,
                },
                shutdown: ShutdownOutcome::Drained,
            }
        );
    }
}
