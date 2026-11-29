//! The coordinator: a `Fiber` process that runs each ingestion job step by step.
//!
//! A fiber's `recv` and `call` look like blocking calls, but they pause only
//! this fiber; the scheduler thread runs other processes meanwhile. That keeps
//! a multi-step workflow readable as straight-line code.

use std::time::{Duration, Instant};

use dreamvm::prelude::*;
use dreamvm::process::{Fiber, FiberCallError, FiberProcessSpec};

use crate::async_fetcher::FETCHER;
use crate::protocol::{CoordinatorMessage, FetchDocument, IngestReceipt, VerifyDigest};

/// The registered name of the coordinator.
pub const COORDINATOR: &str = "ingest_coordinator";

const STEP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_ATTEMPTS: u32 = 3;

/// `hasher` is the pid of the hasher that is running when the coordinator
/// starts.
pub fn coordinator_spec(mut hasher: Pid) -> FiberProcessSpec {
    ProcessSpec::fiber(move |fiber| {
        loop {
            match fiber.recv::<CoordinatorMessage>() {
                Delivery::Call {
                    msg: CoordinatorMessage::Ingest(doc_id),
                    from,
                } => {
                    let receipt = ingest(fiber, &mut hasher, doc_id)?;
                    let _ = fiber.reply(from, receipt);
                }
                // A hasher restarted while no job was running.
                Delivery::Info(CoordinatorMessage::HasherReady(pid)) => hasher = pid,
                // Exits of hashers that crashed between jobs need no action;
                // their replacement announces itself as above.
                _ => {}
            }
        }
    })
    .registered(atom(COORDINATOR))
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
    hasher: &mut Pid,
    doc_id: String,
) -> Result<IngestReceipt, ProcessExit> {
    let mut worker_exits = Vec::new();
    for attempt in 1..=MAX_ATTEMPTS {
        let fetch = FetchDocument {
            doc_id: doc_id.clone(),
        };
        let document = fiber
            .call(atom(FETCHER), fetch, STEP_TIMEOUT)
            .map_err(failed)?;
        let size = document.body.len() as u64;

        // Link to the hasher so that its exit reaches this fiber as a message.
        fiber.link(hasher).map_err(failed)?;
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
                    second_thread_refused_at: report.second_thread_refused_at,
                });
            }
            // The hasher died before replying. Wait for its exit message and
            // its replacement, then try again.
            Err(FiberCallError::ServerDown(_)) => {
                let (reason, replacement) = await_replacement(fiber, hasher)?;
                worker_exits.push(reason);
                *hasher = replacement;
            }
            Err(error) => return Err(failed(error)),
        }
    }
    Err(ProcessExit::stop("ingest_retries_exhausted"))
}

/// Waits, under one deadline, for the crashed hasher's exit message and the
/// replacement's `HasherReady` message. They can arrive in either order. The
/// walkthrough sends one job at a time, so no other call is waiting here.
fn await_replacement(fiber: &mut Fiber<'_>, crashed: &Pid) -> Result<(String, Pid), ProcessExit> {
    let deadline = Instant::now() + STEP_TIMEOUT;
    let mut exit_reason = None;
    let mut replacement = None;
    while exit_reason.is_none() || replacement.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match fiber
            .recv_timeout::<CoordinatorMessage>(remaining)
            .map_err(failed)?
        {
            Delivery::Exit {
                pid, reason_atom, ..
            } if &pid == crashed => {
                exit_reason = Some(reason_atom.unwrap_or_default());
            }
            Delivery::Info(CoordinatorMessage::HasherReady(pid)) if &pid != crashed => {
                replacement = Some(pid);
            }
            _ => {}
        }
    }
    exit_reason
        .zip(replacement)
        .ok_or_else(|| ProcessExit::stop("no_replacement_hasher"))
}

fn failed(error: impl std::fmt::Display) -> ProcessExit {
    ProcessExit::stop(format!("ingest_failed: {error}"))
}
