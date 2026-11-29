//! The coordinator: a `Fiber` process that runs each ingestion job step by step.
//!
//! A fiber's `recv` and `call` look like blocking calls, but they pause only
//! this fiber; the scheduler thread runs other processes meanwhile. That keeps
//! a multi-step workflow readable as straight-line code.

use std::time::{Duration, Instant};

use dreamvm::prelude::*;
use dreamvm::process::{Fiber, FiberCallError, FiberProcessSpec};

use crate::async_fetcher::FETCHER;
use crate::blocking_hasher::HASHER;
use crate::protocol::{FetchDocument, IngestJob, IngestReceipt, VerifyDigest};

const STEP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_ATTEMPTS: u32 = 3;

pub fn coordinator_spec(node: Node) -> FiberProcessSpec {
    ProcessSpec::fiber(move |fiber| {
        loop {
            // Jobs arrive one at a time; other deliveries, such as the exit of
            // a hasher this fiber linked to earlier, are skipped here.
            if let Delivery::Call { msg, from } = fiber.recv::<IngestJob>() {
                let receipt = ingest(fiber, &node, msg.doc_id)?;
                let _ = fiber.reply(from, receipt);
            }
        }
    })
    // Turn a linked process's exit into a `Delivery::Exit` message instead of
    // stopping this fiber too.
    .trap_exit(true)
    // Fiber stacks are small and fixed; size them for the work they do.
    .stack_size(128 * 1024)
}

/// Fetch, then verify. If the hasher crashes, wait for its replacement and
/// start over with a fresh download.
fn ingest(
    fiber: &mut Fiber<'_>,
    node: &Node,
    doc_id: String,
) -> Result<IngestReceipt, ProcessExit> {
    let mut crashed: Option<Pid> = None;
    let mut worker_exits = Vec::new();
    for attempt in 1..=MAX_ATTEMPTS {
        let fetch = FetchDocument {
            doc_id: doc_id.clone(),
        };
        let document = fiber
            .call(atom(FETCHER), fetch, STEP_TIMEOUT)
            .map_err(failed)?;
        let size = document.body.len() as u64;

        // Link to the current hasher so that its exit reaches this fiber as a
        // message.
        let hasher = current_hasher(fiber, node, crashed.as_ref())?;
        fiber.link(&hasher).map_err(failed)?;
        let verify = VerifyDigest {
            body: document.body,
        };
        match fiber.call(hasher.clone(), verify, STEP_TIMEOUT) {
            Ok(report) => {
                return Ok(IngestReceipt {
                    doc_id,
                    size,
                    digest: report.digest,
                    attempts: attempt,
                    worker_exits,
                });
            }
            // The hasher died before replying. Collect its exit message, then
            // try again with the replacement.
            Err(FiberCallError::ServerDown(_)) => {
                worker_exits.push(linked_exit_reason(fiber, &hasher)?);
                crashed = Some(hasher);
            }
            Err(error) => return Err(failed(error)),
        }
    }
    Err(ProcessExit::stop("ingest_retries_exhausted"))
}

/// Receives the trapped exit message for `hasher` and returns its reason. The
/// walkthrough sends one job at a time, so nothing else is waiting here.
fn linked_exit_reason(fiber: &mut Fiber<'_>, hasher: &Pid) -> Result<String, ProcessExit> {
    loop {
        let delivery = fiber
            .recv_timeout::<IngestJob>(STEP_TIMEOUT)
            .map_err(failed)?;
        if let Delivery::Exit {
            pid, reason_atom, ..
        } = delivery
            && &pid == hasher
        {
            return Ok(reason_atom.unwrap_or_default());
        }
    }
}

/// The pid registered as the hasher, other than one that just crashed. The
/// supervisor registers a replacement shortly after a crash, so look the name
/// up again after a short pause until it does.
fn current_hasher(
    fiber: &mut Fiber<'_>,
    node: &Node,
    crashed: Option<&Pid>,
) -> Result<Pid, ProcessExit> {
    let deadline = Instant::now() + STEP_TIMEOUT;
    loop {
        if let Some(hasher) = node.whereis(HASHER)
            && Some(&hasher.pid()) != crashed
        {
            return Ok(hasher.pid());
        }
        if Instant::now() >= deadline {
            return Err(ProcessExit::stop("no_replacement_hasher"));
        }
        fiber.sleep(Duration::from_millis(2));
    }
}

fn failed(error: impl std::fmt::Display) -> ProcessExit {
    ProcessExit::stop(format!("ingest_failed: {error}"))
}
