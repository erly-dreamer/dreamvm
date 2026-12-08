# Catch two writers and shrink the failing run

Two workers committed the same daily report. Each had been granted the lease,
and each could show the coordinator its grant number. The question is what
happened to the first worker's permission when the second worker took over.

You can reproduce both writes in the [job lease example](../../../examples/12-deterministic-sim-and-chaos/README.md).
Start in a working copy of the DREAM checkout with DREAM, Erlang/OTP, and
rebar3 on your path. The scenarios are Erlang functions, so you can run
them from the CLI even if you've never written a Rust test.

```sh
cd examples/12-deterministic-sim-and-chaos
dreamvm test --sim
```

This runs two passing scenarios. The first checks each reply, including a
refused write when the disk is full. The second keeps just the promise a
client cares about, at most one worker commits, and tries it under generated
faults. On each success line the turn count covers the seed sweep and the
digest belongs to its last seed.

## Follow the lost renewal

The [scenario](../../../examples/12-deterministic-sim-and-chaos/src/lease_sim_suite.erl)
runs on `node_a@sim`, where the coordinator owns the lease. The CLI starts
the module's exported `sim_peer_entry/0` on each other node and registers
the worker there as `sim_peer`. A Rust reader can think of that name as the
address at which the test can reach the worker.

1. Worker B gets grant 1. Its lease lasts 60 seconds and its renewal timer
   fires after 20 seconds. The scenario calls
   `dreamvm_sim:partition([B], [node()], #{asymmetric => true})` on A.
   Messages can still travel from A to B, but B's renewals can't reach A.
2. With B already holding the lease, the scenario advances virtual time by
   65 seconds and yields. From A's point of view the lease has expired,
   so it gives worker C grant 2.
3. Before C commits, the scenario injects `enospc` (disk full) on A for
   the path prefix `/sim/data/reports`. The [coordinator](../../../examples/12-deterministic-sim-and-chaos/src/lease_cluster.erl)
   explicitly calls `dreamvm_sim:check_fs_fault(<<"/sim/data/reports/daily">>)`
   on its write path. C sees `{error, enospc}` and the commit list is still
   empty. Once the scenario clears the simulated filesystem fault, C retries
   with grant 2 and its report is accepted.
4. The network heals. B can finally reach A again and submits its own report
   with grant 1. An unfenced coordinator appends it. Its commit list now
   contains `[{'node_c@sim',2},{'node_b@sim',1}]`.

## Find a failing seed

The example's `dreamvm.toml` includes this entry for the fenced lease.
Each `[[test.sim]]` table selects a zero-argument entry function and the
cluster on which to exercise it.

```toml
[[test.sim]]
module = "lease_sim_suite"
function = "run_fenced_cluster"
nodes = 3
schedulers = 2
seeds = 100
max_turns = 50_000
chaos = "net,vfs"
```

Here `net` adds seeded network faults such as a one-way cut, delay, reset,
or heal. The `vfs` family adds a path-prefix fault to the virtual filesystem.
These are in addition to the partition and full disk written into the story.
The project runner compiles and loads the BEAM modules on each simulated
node. Native crates declared under `[rust]` run their tests through ordinary
`dreamvm test`.

Now select the **unfenced** entry directly, giving the CLI up to 50 seeds to
try and a filename for the first failure.

```sh
dreamvm test --sim --nodes 3 --schedulers 2 --seeds 50 --chaos net \
  --module lease_sim_suite --function run_buggy_cluster \
  --out-reproducer split_brain.sim.cbor
```

Look for `split_brain` and the two grants in the failure. The entry returned
a tuple headed by `error`, so the command exits with status 1 and saves the
counterexample. An uncaught exception or an entry that fails to finish
within the run also fails a scenario.

The shrinker tries removing generated faults, shortening the turn horizon,
and grouping consecutive turns into bursts that need fewer scheduler
switches. It keeps candidates that preserve the failure class. In this
example it can reach **zero generated faults** and still show both writes.
The one-way partition is an instruction in the scenario, so it's there each
time the entry runs.

## Verify the failure, then inspect a turn

Keep `split_brain.sim.cbor` with the matching build of the application. The
file records the entry, ordered node names, schedulers per node, 64-bit seed,
remaining fault schedule, work budget per turn, maximum number of turns,
burst settings, failure reason, and trace digest. The application bytecode lives in the separate
`.beam` files. In the example directory, the test command finds the project's
compiled modules for you.

```sh
dreamvm test --sim --replay split_brain.sim.cbor --json
```

With the original code, look for `"outcome":"reproduced"` and
`"bit_identical_digest":true`. The entry failed twice with the recorded
reason, and both trace digests matched the saved one. A reproduced bug
still exits with status 1.

For a closer look, give the interactive debugger the same artifact and
the example's compiled module directory.

```sh
dreamvm debug replay split_brain.sim.cbor \
  --pa _build/test/lib/lease_sim/ebin --interactive
```

Enter `inspect`, then `step-back 1` to see which process ran before the
final turn. You can move forward with `step 1` and leave with `quit`.
Outside the project, `dreamvm test --sim --replay` also accepts `--pa` for
a directory or individual file. A missing entry or unreadable module is a
setup error and produces no replay outcome.

## Fence the write

A fencing token is a grant number checked where the write is accepted. Even
if B never hears that it lost the lease, A knows it has already issued grant
2. In your working copy, replace `commit/3` in `src/job_lease_buggy.erl`
with the two clauses from the [fenced implementation](../../../examples/12-deterministic-sim-and-chaos/src/job_lease_fenced.erl).

```erlang
commit(Worker, Epoch, #{epoch := Epoch, commits := Commits} = Lease) ->
    {ok, Lease#{commits := Commits ++ [{Worker, Epoch}]}};
commit(_Worker, Stale, #{epoch := Current} = Lease) ->
    {{error, {stale_epoch, Stale, Current}}, Lease}.
```

The repeated `Epoch` matches only if the submitted grant equals the current
grant. B now gets `{error,{stale_epoch,1,2}}` and the coordinator keeps C's
report. Leave the entry name as `run_buggy_cluster` so the saved case still
calls the function that originally failed.

```sh
dreamvm test --sim --replay split_brain.sim.cbor --json
```

The project rebuilds the edited module and replay should now report
`"outcome":"resolved"` with exit status 0. Both runs completed successfully
under the saved settings. If you see `different_failure`, the runs agree on
a different error. If you see `nondeterministic`, they disagree on the outcome.

The example's [Rust tests](../../../examples/12-deterministic-sim-and-chaos/rust/tests/sim_determinism.rs)
also exercise the lease with `SimCluster`. They compile the Erlang sources,
start their own workers, and assert on the replies across several seeds.
Keep the saved artifact for the particular run you diagnosed. To follow the
messages and process state behind a failure, take it into
[Time travel and forensics](../observability-and-debugging/03-time-travel-and-forensics.md).
