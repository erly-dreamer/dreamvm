# Example 12: Deterministic Simulation and Chaos

## The Everyday Problem

A billing service runs a daily report job on whichever of three nodes holds a
job lease. The holder renews the lease every 20 seconds, and the lease expires
after 60 seconds without a renewal so another node can take over. Now picture a
one-way network fault: the holder can still receive messages but nothing it
sends arrives. Its renewals are lost, the lease expires, a second node takes
over and writes the report, and then the first node, which never noticed
anything, writes its copy too.

Bugs like this need a particular message order, a one-way fault, and a
timer firing at the wrong moment. Integration tests with real sockets and
real sleeps rarely hit that combination, take minutes when they do, and
cannot replay the exact run that failed in CI. This example writes the lease
in Erlang, shows the bug and its fix, and then tests the lease on simulated
nodes where the network and the clock are under the test's control.

## New Concepts in Plain English

- **Fencing with an epoch:** Each lease grant carries a number that goes up by
  one per grant. Storage accepts a result only with the current number, so a
  holder that lost its lease without noticing is refused. Kubernetes and
  ZooKeeper users know this as a fencing token or a resource version; Rust
  developers can think of it as an optimistic version check on write.
- **Deterministic simulation (`dreamvm test --sim`, `[[test.sim]]`):** DREAM
  runs several simulated Erlang nodes (`node_a@sim`, `node_b@sim`, ...) on one
  OS thread. A 64-bit seed decides every scheduling choice and message
  delivery, so the same seed gives the same run every time. `[[test.sim]]` in
  `dreamvm.toml` names the scenarios to run and how many seeds to try.
- **Simulated network, clock, and disk (`dreamvm_sim`):** Inside a simulation,
  Erlang code can split the network one way
  (`dreamvm_sim:partition/3` with `#{asymmetric => true}`), jump the clock
  forward without waiting (`dreamvm_sim:advance_time/1`, which takes effect
  when the calling process next waits), and inject and check disk faults
  such as a full disk (`dreamvm_sim:inject_fs_fault/3`,
  `dreamvm_sim:check_fs_fault/1`).
  With `chaos = "net,vfs"`, each seed also adds its own random network and
  disk faults.
- **Reproducers and Rust simulation tests (`.sim.cbor`, `SimCluster`):** A
  failing seed is saved as a small `.sim.cbor` file that `--replay` runs
  again, twice, and checks for an identical trace. From Rust, `dreamvm-test`
  offers the same simulator as `SimCluster` (several nodes) and `SimVm` (one
  node), plus `assert_matches_otp` to compare a result with the pinned OTP.

## Step-by-Step Walkthrough

`dreamvm run` compiles the rebar3 app and calls
`lease_sim_suite:walkthrough/0`. The walkthrough runs on an ordinary node,
where the simulator's network and clock are not available, so it replays the
two network histories on the pure lease functions with explicit timestamps:

1. **Step 1 - Healthy network:** `worker_b` takes the lease at 0 s and renews
   at 20, 40, and 60 s. When `worker_c` asks at 65 s it is told the lease is
   busy, and only `worker_b` commits. This is the run ordinary tests see,
   and it passes with the unfenced lease too.
2. **Step 2 - Renewals lost:** Same start, but none of `worker_b`'s renewals
   arrive. At 65 s the lease has expired, `worker_c` gets epoch 2 and commits,
   and `worker_b`'s late commit with epoch 1 is accepted as well: two writers.
3. **Step 3 - With fencing:** The same history on `job_lease_fenced`. The
   late commit is refused with `{stale_epoch, 1, 2}` and only `worker_c`'s
   result is kept.

`dreamvm test --sim` then plays the same story with real processes on three
simulated nodes (`lease_sim_suite:story/1`): the coordinator on `node_a`,
workers on `node_b` and `node_c`, a one-way split from `node_b` to `node_a`,
a 65-second clock jump, a full disk on `node_a` that refuses `worker_c`'s
first commit, and a heal before `worker_b` commits. `run_fenced_story/0`
checks every reply of that story, and `run_fenced_cluster/0` checks the
"one writer" rule while random faults are added.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/job_lease_buggy.erl` | **DREAM (Erlang)** | Pure lease functions that record an epoch but accept any commit |
| `src/job_lease_fenced.erl` | **DREAM (Erlang)** | The same functions with an epoch check on commit |
| `src/lease_sim_suite.erl` | **DREAM (Erlang)** | `walkthrough/0` (Steps 1-3), `timeline/2`, and the `story/1` simulation scenarios (`run_fenced_story/0`, `run_fenced_cluster/0`, `run_buggy_cluster/0`) |
| `src/lease_cluster.erl` | **Cluster Support** | The coordinator and worker processes, the disk-full check, and a request helper that matches each reply to its request |
| `test/job_lease_tests.erl` | **Tests (EUnit)** | Checks both timelines and lease renewal on the pure functions |
| `rust/tests/sim_determinism.rs` | **Tests (Rust)** | `SimCluster` scenario outcomes across seeds, a `#[dreamvm_test::test(sim)]` schedule check, and an OTP comparison |
| `dreamvm.toml` | **Config** | `runtime = "otp"`, the rebar3 app, the `entry`, the Rust tests, and one `[[test.sim]]` scenario |
| `rebar.config`, `src/lease_sim.app.src` | **Build Manifest** | Standard rebar3 configuration and OTP application metadata |
| `rust/Cargo.toml` | **Build Manifest** | A test-only crate with `dreamvm-test` as its one dependency |

The project runs on the `otp` runtime, which loads the standard OTP
applications. The Rust tests use `dreamvm-test`, which embeds the full DREAM
runtime and compiles `src/*.erl` with the pinned OTP `erlc` at test time.

## Run and Test

```bash
cd examples/12-deterministic-sim-and-chaos
dreamvm run
dreamvm test
dreamvm test --sim
```

Expected output from `dreamvm run`, after the rebar3 compile lines:

```text
Step 1: healthy network: worker_c asks at 65 s -> {busy,worker_b}; worker_b commits -> ok; results [{worker_b,1}]
Step 2: renewals lost: worker_c asks at 65 s -> {granted,2}; worker_b's late commit -> ok; results [{worker_c,2},{worker_b,1}] (two writers)
Step 3: with fencing: worker_b's late commit -> {error,{stale_epoch,1,2}}; results [{worker_c,2}]
```

`dreamvm test` runs the EUnit tests, then the Rust tests. `dreamvm test --sim`
runs the two `[[test.sim]]` scenarios from `dreamvm.toml`: the fenced story
with its expected replies across 10 seeds, then the fenced lease across 100
seeds with random network and disk faults, in a few seconds of wall time:

```text
dreamvm test --sim: lease_sim_suite:run_fenced_story
dreamvm test --sim: ok (10 seed(s) across 3 node(s), 310 turns, digest=0x23fee42e1558d440)
dreamvm test --sim: lease_sim_suite:run_fenced_cluster
dreamvm test --sim: ok (100 seed(s) across 3 node(s), 2786 turns, digest=0x20fdc334f3bd388c)
```

### Try It Live

Run the unfenced lease instead. The first seed already breaks the "one
writer" rule, so the run fails and writes a reproducer:

```bash
dreamvm test --sim --seeds 50 --chaos net --module lease_sim_suite --function run_buggy_cluster --out-reproducer split_brain.sim.cbor
dreamvm test --sim --replay split_brain.sim.cbor
```

The shrinker removes all six random faults (`shrunk 6 -> 0 faults`), because
the scenario's own one-way split is enough to cause the bug. It then
shortens the run to the fewest turns that still end in the same split-brain
result, and the replay reports it:

```text
reproduced counterexample (seed=0x0000000051a02026, faults=0, digest=0x035f60e4696ac47b, deterministic=true): invariant_failed:{error,{split_brain,[{'node_c@sim',2},{'node_b@sim',1}]}}
```

`--replay` runs the reproducer twice and confirms the trace digest is
identical (`deterministic=true`). The Rust test
`unfenced_lease_lets_two_workers_commit_after_a_one_way_split` checks the
split-brain result for several seeds.

Standard tools work too: `rebar3 eunit` in this directory, and `cargo test`
in `rust/`.
