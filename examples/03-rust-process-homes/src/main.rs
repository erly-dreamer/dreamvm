//! A document ingestion pipeline spread across DREAM's three process homes.
//!
//! `main` runs the four steps described in `README.md`.

mod async_fetcher;
mod blocking_hasher;
mod fiber_coordinator;
mod protocol;

use std::time::Duration;

use blocking_hasher::HASHER;
use dreamvm::prelude::*;
use protocol::{CoordinatorMessage, IngestReceipt};

type Error = Box<dyn std::error::Error>;

const JOB_TIMEOUT: Duration = Duration::from_secs(5);

/// What the walkthrough observed, so the test below can check it.
#[derive(Debug, PartialEq, Eq)]
struct Report {
    healthy: IngestReceipt,
    /// The ceiling DREAM reported when it refused a second thread process.
    refused_at_ceiling: Option<usize>,
    recovered: IngestReceipt,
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
    // Step 1: Start the three-home pipeline. At most one `Thread` process may
    // run at a time; `Async` and `Fiber` processes do not count toward it.
    let vm = Vm::start_blocking(VmConfig::new().thread_ceiling(1))?;
    let node = vm.node().clone();
    node.spawn_process_blocking(async_fetcher::fetcher_spec())?;
    let _supervisor = node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .registered(atom("pipeline_supervisor"))
            .child(blocking_hasher::hasher_child(node.clone())),
    )?;
    // The supervisor returns once its first hasher is ready.
    let hasher = node.whereis(HASHER).ok_or("the hasher did not start")?;
    let coordinator =
        node.spawn_process_blocking(fiber_coordinator::coordinator_spec(hasher.pid()))?;
    println!("Step 1: started the async fetcher, the thread hasher, and the fiber coordinator");

    // Step 2: Run one document through fetch -> verify -> receipt.
    let healthy = ingest(&coordinator, "invoice-1")?;
    println!(
        "Step 2: ingested {} ({} bytes, digest {:016x}) in {} attempt",
        healthy.doc_id, healthy.size, healthy.digest, healthy.attempts
    );

    // Step 3: While it hashed invoice-1, the hasher held the only thread
    // permit and asked for a second `Thread` process; DREAM refused at once.
    let refused_at_ceiling = healthy.second_thread_refused_at;
    match refused_at_ceiling {
        Some(ceiling) => println!(
            "Step 3: during the hash, a second thread process was refused (thread ceiling {ceiling})"
        ),
        None => println!("Step 3: a second thread process was not refused"),
    }

    // Step 4: The first download of invoice-7 is truncated, which crashes the
    // hasher. The fiber sees the crash through its link, waits for the
    // supervisor's replacement, and downloads the file again.
    let recovered = ingest(&coordinator, "invoice-7")?;
    println!(
        "Step 4: ingested {} in {} attempts after the hasher exited with {:?}",
        recovered.doc_id, recovered.attempts, recovered.worker_exits
    );

    let shutdown = vm.stop_blocking();
    println!("DREAM stopped ({shutdown:?})");
    Ok(Report {
        healthy,
        refused_at_ceiling,
        recovered,
        shutdown,
    })
}

fn ingest(coordinator: &ProcessHandle, doc_id: &str) -> Result<IngestReceipt, Error> {
    let job = CoordinatorMessage::Ingest(doc_id.to_owned());
    Ok(coordinator.call_blocking(job, JOB_TIMEOUT)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_home_does_its_part_and_the_fiber_recovers_from_a_crash() {
        let report = run().expect("walkthrough runs");

        assert_eq!(report.healthy.doc_id, "invoice-1");
        assert_eq!(report.healthy.attempts, 1);
        assert!(report.healthy.worker_exits.is_empty());

        assert_eq!(report.refused_at_ceiling, Some(1));

        assert_eq!(report.recovered.doc_id, "invoice-7");
        assert_eq!(report.recovered.attempts, 2);
        assert_eq!(report.recovered.worker_exits, ["corrupt_pdf"]);
        // The retry hashed the whole file, the same size as invoice-1.
        assert_eq!(report.recovered.size, report.healthy.size);
        assert_ne!(report.recovered.digest, report.healthy.digest);

        assert_eq!(report.shutdown, ShutdownOutcome::Drained);
    }
}
