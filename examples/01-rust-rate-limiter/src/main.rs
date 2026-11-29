//! Per-workspace API rate limiting with typed DREAM services, running on the
//! application's own Tokio runtime.
//!
//! `main` runs the four steps described in `README.md`. Each step is a small
//! function so the walkthrough reads top to bottom.

mod rate_limiter;

use std::time::Duration;

use dreamvm::prelude::*;
use dreamvm::process::{CallError, SpawnError};
use rate_limiter::{CheckQuota, GrantBurstCredits, QuotaDecision, RateLimiter};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Every call names how long the caller is willing to wait for a reply.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// What the walkthrough observed, so the test below can check it.
#[derive(Debug, PartialEq, Eq)]
struct Report {
    acme_bursts: Vec<QuotaDecision>,
    globex_first: QuotaDecision,
    after_top_up: QuotaDecision,
    shutdown: ShutdownOutcome,
    host_runtime_alive: bool,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Error> {
    let report = run().await?;
    if report.shutdown != ShutdownOutcome::Drained {
        return Err(format!("DREAM stopped without draining: {:?}", report.shutdown).into());
    }
    Ok(())
}

async fn run() -> Result<Report, Error> {
    // Step 1: Start DREAM on the host Tokio runtime and spawn one rate limiter
    // per workspace.
    // `Vm` owns DREAM's schedulers and its shutdown. `Node` is a cheap,
    // cloneable handle for spawning and calling processes; hand clones of it
    // to the rest of the application.
    let vm = Vm::start(VmConfig::new().tokio_handle(tokio::runtime::Handle::current())).await?;
    let node = vm.node().clone();
    let acme = spawn_limiter(&node).await?;
    let globex = spawn_limiter(&node).await?;
    println!("Step 1: started one rate limiter process each for acme and globex");

    // Step 2: Check quota with calls until acme runs out of tokens.
    let acme_bursts = step_2_spend_bursts(&acme).await?;
    let globex_first = globex.call(CheckQuota { cost: 1 }, CALL_TIMEOUT).await?;
    println!("Step 2: globex is unaffected: {globex_first:?}");

    // Step 3: Top up acme with a cast, then check again.
    acme.cast(GrantBurstCredits { credits: 4 }).await?;
    let after_top_up = acme.call(CheckQuota { cost: 2 }, CALL_TIMEOUT).await?;
    println!("Step 3: after a burst grant, acme gets {after_top_up:?}");

    // Step 4: Stop DREAM. The Tokio runtime it borrowed keeps running.
    let shutdown = vm.stop().await?;
    let host_runtime_alive = tokio::spawn(async { true }).await?;
    println!(
        "Step 4: DREAM stopped ({shutdown:?}); host runtime still running: {host_runtime_alive}"
    );

    Ok(Report {
        acme_bursts,
        globex_first,
        after_top_up,
        shutdown,
        host_runtime_alive,
    })
}

/// A bucket of 5 tokens that refills one token every 10 seconds.
async fn spawn_limiter(node: &Node) -> Result<ProcessHandle, SpawnError> {
    node.spawn_service(ServiceSpec::typed(|| {
        RateLimiter::new(5, Duration::from_secs(10))
    }))
    .await
}

/// Three bursts of two requests each: the third burst finds the bucket short.
async fn step_2_spend_bursts(acme: &ProcessHandle) -> Result<Vec<QuotaDecision>, CallError> {
    let mut decisions = Vec::new();
    for burst in 1..=3 {
        let decision = acme.call(CheckQuota { cost: 2 }, CALL_TIMEOUT).await?;
        println!("Step 2: acme burst {burst}: {decision:?}");
        decisions.push(decision);
    }
    Ok(decisions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quota_runs_out_refills_by_cast_and_drains() {
        let report = run().await.expect("walkthrough runs");

        assert_eq!(
            report.acme_bursts[..2],
            [
                QuotaDecision::Allowed { remaining: 3 },
                QuotaDecision::Allowed { remaining: 1 },
            ]
        );
        // One token is left and two are needed, so the wait is at most one
        // refill interval.
        assert!(matches!(
            report.acme_bursts[2],
            QuotaDecision::RetryAfterMs(ms) if ms > 0 && ms <= 10_000
        ));
        assert_eq!(report.globex_first, QuotaDecision::Allowed { remaining: 4 });
        // 1 left + 4 granted - 2 spent.
        assert_eq!(report.after_top_up, QuotaDecision::Allowed { remaining: 3 });
        assert_eq!(report.shutdown, ShutdownOutcome::Drained);
        assert!(report.host_runtime_alive);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_larger_than_the_bucket_needs_burst_credits() {
        let vm = Vm::start(VmConfig::new().tokio_handle(tokio::runtime::Handle::current()))
            .await
            .expect("vm starts");
        let limiter = spawn_limiter(vm.node()).await.expect("limiter starts");

        // Refill never lifts the bucket above 5 tokens, so a cost of 6 is
        // refused outright rather than told to wait.
        let oversized = CheckQuota { cost: 6 };
        let refused = limiter
            .call(oversized.clone(), CALL_TIMEOUT)
            .await
            .expect("call");
        assert_eq!(refused, QuotaDecision::ExceedsCapacity { capacity: 5 });

        // Burst credits can cover it.
        limiter
            .cast(GrantBurstCredits { credits: 1 })
            .await
            .expect("cast");
        let allowed = limiter.call(oversized, CALL_TIMEOUT).await.expect("call");
        assert_eq!(allowed, QuotaDecision::Allowed { remaining: 0 });

        assert_eq!(vm.stop().await.expect("stop"), ShutdownOutcome::Drained);
    }
}
