//! Supervised webhook delivery workers that callers reach by name.
//!
//! `main` runs the four steps described in `README.md`.

mod protocol;
mod supervisor_tree;
mod webhook_worker;

use std::time::Duration;

use dreamvm::prelude::*;
use dreamvm::process::CallError;
use protocol::{DeliverWebhook, DeliveryReceipt, SimulatedUpstream};
use supervisor_tree::{PRIORITY_WORKER, WEBHOOK_WORKER};

type Error = Box<dyn std::error::Error>;

const CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// What the walkthrough observed, so the tests below can check it.
#[derive(Debug, PartialEq, Eq)]
struct Report {
    first: DeliveryReceipt,
    queued_on_worker: u32,
    crash_reason: String,
    worker_pid_changed: bool,
    after_restart: DeliveryReceipt,
    priority: DeliveryReceipt,
    children_after_cleanup: usize,
    shutdown: ShutdownOutcome,
}

fn main() -> Result<(), Error> {
    let report = run()?;
    if report.shutdown != ShutdownOutcome::Drained {
        return Err(format!("DREAM stopped without draining: {:?}", report.shutdown).into());
    }
    Ok(())
}

fn run() -> Result<Report, Error> {
    // Step 1: Boot the supervision tree.
    let vm = Vm::start_blocking(VmConfig::new())?;
    let node = vm.node().clone();
    let supervisor = supervisor_tree::start_webhook_supervisor(&node)?;
    let first_pid = supervisor_tree::running_pid(&supervisor, WEBHOOK_WORKER)?
        .ok_or("the webhook worker did not start")?;
    println!("Step 1: webhook_supervisor started {WEBHOOK_WORKER}");

    // Step 2: Deliver a healthy webhook by registered name.
    let first = deliver(&node, WEBHOOK_WORKER, 1, SimulatedUpstream::Healthy)?;
    let worker = node
        .whereis(WEBHOOK_WORKER)
        .ok_or("worker is not registered")?;
    let summary = worker.summary_blocking()?.ok_or("worker exited")?;
    println!(
        "Step 2: delivered event {} with status {} (worker generation {}, {} queued)",
        first.event_id, first.status, first.worker_generation, summary.message_queue_len
    );

    // Step 3: Recover after an upstream response crashes the worker.
    // The in-flight call fails with the worker's exit reason.
    let crashed = deliver(&node, WEBHOOK_WORKER, 2, SimulatedUpstream::CorruptResponse);
    let Err(CallError::ServerDown(reason)) = crashed else {
        return Err(format!("expected the worker to crash, got {crashed:?}").into());
    };
    let crash_reason = reason
        .as_portable_atom()
        .ok_or("exit reason is not an atom")?
        .to_string();
    // The supervisor notices the exit and starts a replacement under the same
    // name. Wait until it reports the new worker before calling again.
    let new_pid = supervisor_tree::wait_for_replacement(&supervisor, WEBHOOK_WORKER, &first_pid)?;
    let after_restart = deliver(&node, WEBHOOK_WORKER, 3, SimulatedUpstream::Healthy)?;
    println!(
        "Step 3: worker exited with {crash_reason}; the replacement delivered event {} \
         (worker generation {})",
        after_restart.event_id, after_restart.worker_generation
    );

    // Step 4: Attach a dynamic worker for a priority tenant, then retire it.
    supervisor.start_child_blocking(supervisor_tree::worker_child(PRIORITY_WORKER))?;
    let priority = deliver(&node, PRIORITY_WORKER, 4, SimulatedUpstream::Healthy)?;
    supervisor.terminate_child_blocking(atom(PRIORITY_WORKER))?;
    supervisor.delete_child_blocking(atom(PRIORITY_WORKER))?;
    let children_after_cleanup = supervisor.children_blocking()?.len();
    let shutdown = vm.stop_blocking();
    println!(
        "Step 4: {PRIORITY_WORKER} delivered event {} and was removed; \
         {children_after_cleanup} child left; DREAM stopped ({shutdown:?})",
        priority.event_id
    );

    Ok(Report {
        first,
        queued_on_worker: summary.message_queue_len,
        crash_reason,
        worker_pid_changed: new_pid != first_pid,
        after_restart,
        priority,
        children_after_cleanup,
        shutdown,
    })
}

/// Calls the worker registered under `name`. The name is looked up on every
/// call, so after a restart the same call reaches the replacement.
fn deliver(
    node: &Node,
    name: &str,
    event_id: u64,
    upstream: SimulatedUpstream,
) -> Result<DeliveryReceipt, CallError> {
    let request = DeliverWebhook {
        event_id,
        body: format!(r#"{{"event":"invoice.paid","id":{event_id}}}"#),
        upstream,
    };
    node.call_blocking(name, request, CALL_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm::process::SupervisorOperationError;

    fn receipt(event_id: u64, worker_generation: u64) -> DeliveryReceipt {
        DeliveryReceipt {
            event_id,
            status: 202,
            worker_generation,
        }
    }

    #[test]
    fn worker_restarts_behind_its_name_and_dynamic_child_is_removed() {
        assert_eq!(
            run().expect("walkthrough runs"),
            Report {
                first: receipt(1, 1),
                queued_on_worker: 0,
                crash_reason: "corrupt_upstream_response".to_owned(),
                worker_pid_changed: true,
                after_restart: receipt(3, 2),
                priority: receipt(4, 1),
                children_after_cleanup: 1,
                shutdown: ShutdownOutcome::Drained,
            }
        );
    }

    #[test]
    fn a_fourth_crash_within_a_minute_stops_the_supervisor() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("vm starts");
        let node = vm.node().clone();
        let supervisor = supervisor_tree::start_webhook_supervisor(&node).expect("tree starts");

        // Three crashes are within the restart budget; each gets a replacement.
        for event_id in 1..=3 {
            let crashed = supervisor_tree::running_pid(&supervisor, WEBHOOK_WORKER)
                .expect("supervisor answers")
                .expect("worker running");
            let outcome = deliver(
                &node,
                WEBHOOK_WORKER,
                event_id,
                SimulatedUpstream::CorruptResponse,
            );
            assert!(matches!(outcome, Err(CallError::ServerDown(_))));
            supervisor_tree::wait_for_replacement(&supervisor, WEBHOOK_WORKER, &crashed)
                .expect("replacement starts");
        }

        // The fourth exceeds it: the supervisor stops its worker and exits
        // instead of starting another replacement.
        let crashed = supervisor_tree::running_pid(&supervisor, WEBHOOK_WORKER)
            .expect("supervisor answers")
            .expect("worker running");
        let outcome = deliver(&node, WEBHOOK_WORKER, 4, SimulatedUpstream::CorruptResponse);
        assert!(matches!(outcome, Err(CallError::ServerDown(_))));
        assert!(matches!(
            supervisor_tree::wait_for_replacement(&supervisor, WEBHOOK_WORKER, &crashed),
            Err(SupervisorOperationError::SupervisorStopped)
        ));
        assert!(!supervisor.is_alive());
        assert!(node.whereis(WEBHOOK_WORKER).is_none());
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}
