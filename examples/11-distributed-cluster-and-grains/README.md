# Example 11: Distributed Cluster and Grains

## The Everyday Problem

A usage-billing service keeps one prepaid credit wallet per customer tenant
and one hit counter per API endpoint. Running it on three servers (`alpha`,
`beta`, `gamma`) raises three questions. Any server can receive a request, so
how does it reach the one place a tenant's wallet lives? How do you take a
server down for a rolling deploy without dropping requests or forgetting which
retries were already applied? And when the network splits, which data must
stop accepting writes and which may keep going?

The common answer puts every wallet and counter in a shared database and has
each server lock the row it updates. That is correct, but a busy tenant's row
becomes a queue: every request holds a row lock and a connection-pool slot
across a network round trip. This example keeps each wallet in memory on one
owner node and lets DREAM route requests to it, move it, and fence it.

## New Concepts in Plain English

- **Cluster (`VmCluster`, `NamedVm`):** Several DREAM nodes, each with a name
  such as `alpha@127.0.0.1`, connected over the Erlang distribution protocol
  in pure Rust. Erlang and Elixir developers know this as a set of connected
  `erl -name` nodes; Rust developers can think of it as a mesh of TCP
  connections with built-in naming and failure detection. `VmCluster` starts
  several such nodes in one program, which is handy for examples and tests.
- **Clustered grains (`NamedVm::enable_cluster_grains`):** A grain is an actor
  addressed by a name such as `"tenant-1"`. After every node runs
  `member.enable_cluster_grains(voters)` with the same voter list, all nodes agree on a
  placement ring that says which node owns each grain name, so
  `node.grain::<QuotaWallet>("tenant-1")` works the same from any node.
- **Live migration (`migrate_to`):** The node where a grain is running can
  move it to another node. In-flight calls wait and then continue on the new
  node, and the grain's list of recently answered request ids (`RequestId`)
  moves with it, so a client retry is still answered once.
- **Consistency vs. availability during a split (`PartitionPolicy`):** A
  `Consistency` grain runs only on a node that recently heard from a majority
  of voters (2 of 3 here), so a cut-off node refuses wallet calls. An
  `Availability` grain keeps working on the cut-off node in a side copy (a
  branch). After the network heals, the branch is folded into the main copy
  with the grain's `MERGE` function: the healed node sends the merge to a main
  copy that is still running, a main copy that is not running does it by
  itself when it next starts, and `reconcile_branches`, called from any node,
  does it on demand.

## Step-by-Step Walkthrough

`dreamvm run` executes `src/main.rs`, which prints one or more lines per step:

1. **Step 1 - Form a 3-node cluster and call a remote wallet:** `alpha`,
   `beta`, and `gamma` start and connect, each registers both grain types and
   runs `member.enable_cluster_grains(...)`. The program picks a tenant name the ring
   places on `beta`, then tops up and spends credits from `alpha`. The wallet
   starts and runs on `beta`.
2. **Step 2 - Move the wallet off `beta` before maintenance:** `beta`, the
   node running the wallet, calls `migrate_to(&gamma)`. The client then
   retries its earlier spend with the same `RequestId`; the wallet on `gamma`
   returns the original reply and does not charge again.
3. **Step 3 - Split `alpha` from the other two:** `cluster.partition` drops
   messages between `alpha` and the other nodes. Once `alpha`'s majority lease
   runs out, its wallet call fails with `LeaseExpired` while `gamma` keeps
   serving the wallet. The hit counter keeps counting on both sides: `alpha`
   records hits in its own branch, `beta` in the main copy.
4. **Step 4 - Restore message delivery and merge:** `cluster.heal()` lets
   messages flow again, `alpha` renews its lease and stops using its branch.
   Back in the majority, `alpha` sends the merge of its branch to the counter's
   main copy, still running on `beta`, which folds the branch into its live
   state without restarting. `alpha` reads the counter until it holds every
   hit exactly once. All three nodes then drain.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/wallet_grain.rs` | **DREAM (Rust)** | `QuotaWallet`, a `Consistency` grain with a journal and a 400 ms majority lease |
| `src/hit_counter_grain.rs` | **DREAM (Rust)** | `ApiHitCounter`, an `Availability` grain whose `MERGE` adds per-node hit counts |
| `src/cluster_topology.rs` | **Cluster Support** | Starts the 3-node `VmCluster`, enables clustered grains on each member, finds grain names by owner, and waits on the majority lease |
| `src/main.rs` | **Entrypoint & Tests** | Runs Steps 1-4 and checks every observed value in a test |
| `dreamvm.toml` | **Config** | Marks the directory as a pure-Rust DREAM project (`runtime = "none"`) built from `Cargo.toml` |
| `Cargo.toml` | **Build Manifest** | Depends on `dreamvm` with the `actors`, `cluster`, and `grains` features, plus `tokio` |

The project uses the `dreamvm` `actors`, `cluster`, and `grains` features,
which link processes, Erlang distribution over TCP, and durable grains without
the BEAM bytecode engine, so it needs only Cargo and `rustc`.

The nodes share one in-memory grain store, standing in for the shared database
or object store a real deployment uses. The cut in Step 3 drops application
messages on receipt while the connections stay open, which looks to the nodes
like a failed switch: peers simply stop answering. No `nodedown` fires, and
link and monitor signals still cross.

## Run and Test

```bash
cd examples/11-distributed-cluster-and-grains
dreamvm run
dreamvm test
```

Expected output from `dreamvm run`. The ring position of a name depends on
each node's start-up incarnation number, so the tenant number varies from run
to run:

```text
Step 1: tenant-1 called from alpha runs on beta@127.0.0.1: Charged { balance: 70 }
Step 2: moved tenant-1 to gamma@127.0.0.1; retried spend -> Charged { balance: 70 }, Balance(70)
Step 3: alpha (1 of 3) wallet spend -> Err(LeaseExpired)
Step 3: gamma (2 of 3) wallet spend -> Charged { balance: 50 }
Step 3: hits seen on alpha {"alpha": 4}, on beta {"alpha": 2, "beta": 2}
Step 4: merged 1 branch; alpha reads {"alpha": 6, "beta": 2}; wallet Balance(50)
Step 4: stopped all nodes: [Drained, Drained, Drained]
```

Standard Cargo commands work the same way:

```bash
cargo run
cargo test
```
