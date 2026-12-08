//! Three pure-Rust DREAM nodes sharing clustered grains: routing from any
//! node, live migration before maintenance, and partition behaviour for a
//! credit wallet (consistency) and a hit counter (availability).
//!
//! `main` runs the four steps described in `README.md`.

mod cluster_topology;
mod hit_counter_grain;
mod wallet_grain;

use std::time::{Duration, Instant};

const CALL_TIMEOUT: Duration = Duration::from_secs(5);

use cluster_topology::{Nodes, id_owned_by, start_cluster, wait_for_majority_lease};
use dreamvm::distribution::{NamedVm, VmCluster};
use dreamvm::grain::{GrainError, RequestId};
use dreamvm::prelude::*;
use hit_counter_grain::{ApiHitCounter, CounterCall, HitsByNode};
use wallet_grain::{QuotaWallet, WalletCall, WalletReply};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// The retry key a client attaches to its "spend 30 credits" request.
const SPEND_REQUEST: RequestId = RequestId(7002);

/// What the walkthrough observed, so the test below can check it.
#[derive(Debug, PartialEq, Eq)]
struct Report {
    wallet_first_owner: NodeName,
    first_spend: WalletReply,
    migrated_to: NodeName,
    retried_spend: WalletReply,
    balance_after_move: WalletReply,
    minority_wallet: Result<WalletReply, GrainError>,
    majority_wallet: WalletReply,
    minority_counter: HitsByNode,
    majority_counter: HitsByNode,
    reconciled_counter: HitsByNode,
    wallet_after_heal: WalletReply,
    shutdown: Vec<ShutdownOutcome>,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Error> {
    run().await?;
    Ok(())
}

async fn run() -> Result<Report, Error> {
    // Step 1: Form a 3-node cluster, enable clustered grains on each member,
    // and call a wallet from a node that does not own it.
    let nodes = Nodes::new()?;
    let cluster = start_cluster(&nodes).await?;
    let (alpha, beta, gamma) = members(&cluster, &nodes);
    let tenant = id_owned_by::<QuotaWallet>(alpha, "tenant", &nodes.beta)?;
    let counter = id_owned_by::<ApiHitCounter>(alpha, "endpoint", &nodes.beta)?;

    let wallet_from_alpha = alpha.node().grain::<QuotaWallet>(&tenant);
    wallet_from_alpha
        .call(WalletCall::TopUp { credits: 100 }, CALL_TIMEOUT)
        .await?;
    let first_spend = wallet_from_alpha
        .call_with_id(SPEND_REQUEST, WalletCall::Spend { credits: 30 })
        .await?;
    let wallet_first_owner = resident_node(&cluster)?;
    println!("Step 1: {tenant} called from alpha runs on {wallet_first_owner}: {first_spend:?}");

    // A few API hits arrive at alpha and beta before anything goes wrong.
    for ingress in ["alpha", "alpha", "beta"] {
        hit(member(&cluster, ingress), &counter, ingress).await?;
    }

    // Step 2: Drain beta for maintenance by moving the wallet to gamma. The
    // move starts on beta, the node where the wallet is running.
    let residence = beta
        .node()
        .grain::<QuotaWallet>(&tenant)
        .migrate_to(&nodes.gamma)
        .await?;
    let migrated_to = residence.node;
    // The client's spend request times out on its side and is retried. The
    // wallet's retry history moved with it, so the retry returns the original
    // reply instead of charging a second time.
    let retried_spend = wallet_from_alpha
        .call_with_id(SPEND_REQUEST, WalletCall::Spend { credits: 30 })
        .await?;
    let balance_after_move = wallet_from_alpha
        .call(WalletCall::Balance, CALL_TIMEOUT)
        .await?;
    println!(
        "Step 2: moved {tenant} to {migrated_to}; retried spend -> {retried_spend:?}, {balance_after_move:?}"
    );

    // Step 3: Cut alpha off from beta and gamma. Once alpha's majority lease
    // runs out, alpha refuses wallet calls while beta and gamma keep serving,
    // and both sides keep counting hits. The connections stay open, but each
    // node drops the messages that arrive from the other side, which is what a
    // broken switch or a firewall rule looks like: peers stop answering, and
    // nobody is told why.
    cluster.partition(
        std::slice::from_ref(&nodes.alpha),
        &[nodes.beta.clone(), nodes.gamma.clone()],
    )?;
    wait_for_majority_lease(alpha, false).await?;
    let minority_wallet = wallet_from_alpha
        .call(WalletCall::Spend { credits: 10 }, CALL_TIMEOUT)
        .await;
    let majority_wallet = gamma
        .node()
        .grain::<QuotaWallet>(&tenant)
        .call(WalletCall::Spend { credits: 20 }, CALL_TIMEOUT)
        .await?;
    println!("Step 3: alpha (1 of 3) wallet spend -> {minority_wallet:?}");
    println!("Step 3: gamma (2 of 3) wallet spend -> {majority_wallet:?}");
    for _ in 0..3 {
        hit(alpha, &counter, "alpha").await?;
    }
    let minority_counter = hit(alpha, &counter, "alpha").await?;
    let majority_counter = hit(beta, &counter, "beta").await?;
    println!("Step 3: hits seen on alpha {minority_counter:?}, on beta {majority_counter:?}");

    // Step 4: Restore message delivery to alpha. Back in the majority, alpha
    // merges its branch into the counter's main copy, still running on beta,
    // by itself. Read the merged totals from alpha, and stop all three nodes.
    cluster.heal();
    wait_for_majority_lease(alpha, true).await?;
    let every_hit = total(&minority_counter) + total(&majority_counter);
    let reconciled_counter = wait_for_hits(alpha, &counter, every_hit).await?;
    let wallet_after_heal = wallet_from_alpha
        .call(WalletCall::Balance, CALL_TIMEOUT)
        .await?;
    println!(
        "Step 4: alpha's branch merged; alpha reads {reconciled_counter:?}; wallet {wallet_after_heal:?}"
    );

    let mut shutdown = Vec::new();
    for (_name, outcome) in cluster.stop().await {
        shutdown.push(outcome?);
    }
    println!("Step 4: stopped all nodes: {shutdown:?}");

    Ok(Report {
        wallet_first_owner,
        first_spend,
        migrated_to,
        retried_spend,
        balance_after_move,
        minority_wallet,
        majority_wallet,
        minority_counter,
        majority_counter,
        reconciled_counter,
        wallet_after_heal,
        shutdown,
    })
}

fn members<'a>(cluster: &'a VmCluster, nodes: &Nodes) -> (&'a NamedVm, &'a NamedVm, &'a NamedVm) {
    let get = |name| cluster.member(name).expect("declared member");
    (get(&nodes.alpha), get(&nodes.beta), get(&nodes.gamma))
}

fn member<'a>(cluster: &'a VmCluster, short: &str) -> &'a NamedVm {
    let name = NodeName::parse(&format!("{short}@127.0.0.1")).expect("valid node name");
    cluster.member(&name).expect("declared member")
}

/// Records one hit that arrived at `ingress`, calling from `node`.
async fn hit(node: &NamedVm, counter: &str, ingress: &str) -> Result<HitsByNode, GrainError> {
    let ingress = ingress.to_owned();
    node.node()
        .grain::<ApiHitCounter>(counter)
        .call(CounterCall::Hit { ingress }, CALL_TIMEOUT)
        .await
}

fn total(hits: &HitsByNode) -> u64 {
    hits.values().sum()
}

/// Reads the counter from `node` until it holds `expected` hits in all: the
/// healed node merges its branch into the main copy shortly after it is back
/// in the majority.
async fn wait_for_hits(node: &NamedVm, counter: &str, expected: u64) -> Result<HitsByNode, Error> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let hits = node
            .node()
            .grain::<ApiHitCounter>(counter)
            .call(CounterCall::Totals, CALL_TIMEOUT)
            .await?;
        if total(&hits) == expected {
            return Ok(hits);
        }
        if Instant::now() > deadline {
            return Err(format!("the branch was never merged: {hits:?}").into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The node where a wallet grain is currently running.
fn resident_node(cluster: &VmCluster) -> Result<NodeName, Error> {
    cluster
        .members()
        .iter()
        .find(|m| m.node().grain_info().active_grains > 0)
        .map(NamedVm::name)
        .ok_or_else(|| "no node is running the wallet".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(entries: &[(&str, u64)]) -> HitsByNode {
        entries
            .iter()
            .map(|&(node, n)| (node.to_owned(), n))
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cluster_migrates_fences_and_reconciles() {
        let report = run().await.expect("walkthrough runs");
        let beta = NodeName::parse("beta@127.0.0.1").unwrap();
        let gamma = NodeName::parse("gamma@127.0.0.1").unwrap();

        // Step 1: the call from alpha ran on the owner, beta.
        assert_eq!(report.wallet_first_owner, beta);
        assert_eq!(report.first_spend, WalletReply::Charged { balance: 70 });

        // Step 2: the move kept the retry history, so the retry did not charge again.
        assert_eq!(report.migrated_to, gamma);
        assert_eq!(report.retried_spend, WalletReply::Charged { balance: 70 });
        assert_eq!(report.balance_after_move, WalletReply::Balance(70));

        // Step 3: the minority refuses wallet writes; the majority serves them.
        assert!(
            matches!(
                report.minority_wallet,
                Err(GrainError::MinorityPartition | GrainError::LeaseExpired)
            ),
            "{:?}",
            report.minority_wallet
        );
        assert_eq!(report.majority_wallet, WalletReply::Charged { balance: 50 });
        // Each side counts its own hits during the split.
        assert_eq!(report.minority_counter, hits(&[("alpha", 4)]));
        assert_eq!(report.majority_counter, hits(&[("alpha", 2), ("beta", 2)]));

        // Step 4: alpha reads 2 + 4 alpha hits and 2 beta hits, each counted once.
        assert_eq!(
            report.reconciled_counter,
            hits(&[("alpha", 6), ("beta", 2)])
        );
        assert_eq!(report.wallet_after_heal, WalletReply::Balance(50));
        assert_eq!(report.shutdown, vec![ShutdownOutcome::Drained; 3]);
    }
}
