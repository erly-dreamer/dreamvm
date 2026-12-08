# 3. Clustered grains and migration

Enable clustered grain routing so a client can spend from the same wallet
before and after you move it to another node. You'll choose which writes
must stop when the network splits, merge the ones that can continue, and
test lease expiry without sleeping through a network timeout.

Run the [three-node billing example](../../../examples/11-distributed-cluster-and-grains/README.md)
from a checkout with Cargo installed. It starts three connected DREAM nodes
in one Rust program. Erlang and Elixir grains use the same routing once the
host enables it. To implement the callbacks in either language, follow the
[BEAM ledger chapter](../grains/05-elixir-and-erlang-grains.md).

```sh
cd examples/11-distributed-cluster-and-grains
cargo run
```

Look at the first two spends. Alpha receives a request to spend 30 from a
100-credit wallet on beta. When the client retries after the wallet moves
to gamma, the balance is still 70.

## Give each node the same voters and store

For your own Rust host, enable the SDK features used by the example.

```toml
[dependencies]
dreamvm = { version = "0.1", default-features = false, features = ["actors", "cluster", "grains"] }
```

Start the named nodes and connect them as in [Connecting nodes](01-connecting-nodes.md).
In the example's `start_cluster`, each connected member registers both
types against the same store and calls `enable_cluster_grains`. A **voter**
is a node whose heartbeat counts toward the majority needed to serve
consistent grains. Give every member the same voter list, including its
own name in this three-voter cluster.

```rust,ignore
let store = Arc::new(InMemoryGrainStore::new());
for member in cluster.members() {
    member.node().register_grain::<QuotaWallet>(Arc::clone(&store))?;
    member.node().register_grain::<ApiHitCounter>(Arc::clone(&store))?;
    member.enable_cluster_grains(nodes.all()).await?;
}
```

The example shares one store object because all three VMs are in the same
program. On separate machines, every host for a durable type needs access
to the same backing records. Separate local directories can hold different
balances for the same key. If a peer reports a different store identity for
the type, new activations and moves can fail with `GrainError::StoreMismatch`.

Cluster routing maps a key onto a node for placement and tracks where its
worker actually runs. The example picks a tenant whose key initially maps
to beta, so a call from alpha wakes the wallet on beta.

## Move a resident wallet before maintenance

Use `migrate_to` on **the node running the wallet**. In the example's
`run` function, `wallet_from_alpha` is the client's original reference
and `SPEND_REQUEST` identifies the spend that already succeeded.

```rust,ignore
let residence = beta.node().grain::<QuotaWallet>(&tenant)
    .migrate_to(&nodes.gamma).await?;
assert_eq!(residence.node, nodes.gamma);

let retry = wallet_from_alpha
    .call_with_id(SPEND_REQUEST, WalletCall::Spend { credits: 30 }).await?;
assert_eq!(retry, WalletReply::Charged { balance: 70 });
```

The handoff transfers live state, recent request IDs and replies, and active
reminders. Gamma takes ownership at a higher epoch, and mail queued at the
source is forwarded. Alpha can reuse its original reference because routing
follows the new residence. Reuse the same request ID when retrying an
unanswered spend so a retained reply can settle the retry.

## Decide what each side may write

A **lease** gives a node a limited time to serve consistent grains after
hearing from a majority of its voters. With three voters, two can form a
majority. Example 11 cuts alpha off from beta and gamma while leaving the
connections open, so the nodes have to detect the loss of replies.

| Policy | On isolated alpha | After communication resumes |
| --- | --- | --- |
| `PartitionPolicy::Consistency { lease_ttl }` (default policy) | When its quorum lease expires, alpha loses authority and refuses wallet calls. Beta and gamma can still agree on a single writer. | Alpha needs a renewed majority lease to serve wallet requests again. A new activation recovers committed state. |
| `PartitionPolicy::Availability` ([experimental](../../reference/known-limitations.md#durable-grains)) | Alpha accepts counter updates on a stored local branch. The majority keeps updating the main counter. | A merge callback folds branch updates into the main state. Reads converge after the merge. |

A counter branch starts from its own prior branch state or an empty counter.
That's why the example's `GrainSpec::MERGE` can add the counts by ingress
node. Alpha records four hits during the split, while the main copy holds
two earlier alpha hits and two beta hits. After merging, the totals are six
for alpha and two for beta. Independent wallet debits couldn't use that
rule because both sides might spend the last credit. The wallet therefore uses
a 400 ms consistency lease.

## Reconcile a branch after the split

Once a node regains a majority, its stored branches can merge automatically
into live main copies. A cold main copy folds in its branches on its next
activation. To request reconciliation explicitly, use the same counter key
from any connected member after `cluster.heal()` and lease renewal.

```rust,ignore
let hits = alpha.node().grain::<ApiHitCounter>(&counter);
let merged = alpha.node().grain_host().reconcile_branches(hits.key()).await?;
let totals = hits.call(CounterCall::Totals, Duration::from_secs(5)).await?;
assert_eq!(totals.get("alpha"), Some(&6));
println!("{merged} branches merged by this request");
```

A return of zero is expected if the automatic merge got there first.
The main copy processes the merge between turns. With the example's journal
store, saving the merged state and retiring the branch happen together,
so repeating the request leaves the totals unchanged.

## Test lease expiry on the owner

To exercise fencing independently of network timing, enable the
`test-observability` feature on the `dreamvm` dependency in your test
build alongside `actors`, `cluster`, and `grains`. Start with a healthy
three-voter cluster and a wallet running on beta, as in the example
immediately after the first spend, **before migration**. On a multithreaded
Tokio runtime, use `block_in_place` for the blocking test hook.

```rust,ignore
let wait = Duration::from_secs(5);
let wallet = beta.node().grain::<QuotaWallet>(&tenant);
let departed = tokio::task::block_in_place(|| {
    beta.expire_grain_lease_now(Duration::from_secs(5))
})?;
assert!(departed.iter().any(|(key, _epoch)| key == wallet.key()));
assert_eq!(wallet.call(WalletCall::Balance, wait).await, Err(GrainError::LeaseExpired));

beta.restore_grain_lease_heartbeats();
wait_for_majority_lease(beta, true).await?;
assert_eq!(wallet.call(WalletCall::Balance, wait).await?, WalletReply::Balance(70));
```

The hook pauses lease renewal, forces expiry, and returns the local
consistent grains' departed `(key, epoch)` pairs. Success means those
epochs have left both the resident set and the host's grain directory.
A waiter already attached to the wallet sees
`PassivationOutcome::Fenced(GrainError::LeaseExpired)`. Fencing skips
the clean passivation hook, so the final balance of 70 checks that a
new worker can recover the committed spend after renewal.
