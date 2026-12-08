# Catch two writers and shrink the failing run

Reproduce a double write by cutting the connection between a worker and its
lease coordinator. You'll run the [job lease example](../../../examples/12-deterministic-sim-and-chaos/README.md)
on three simulated nodes, shrink the failing run, and replay it to check
that a stale grant can no longer commit the report.

Start in a DREAM checkout with DREAM, Erlang/OTP, and rebar3 on your path.
The example uses rebar3 to build its Erlang modules. Run the scenarios
directly from the CLI.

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
   fires after 20 seconds. The scenario cuts the link from B to A.
   Messages can still travel from A to B, but B's renewals can't reach A.
2. With B already holding the lease, the scenario advances virtual time by
   65 seconds and yields. From A's point of view the lease has expired,
   so it gives worker C grant 2.
3. Before C commits, the scenario injects `enospc` (disk full) on A for
   the path prefix `/sim/data/reports`. The [coordinator](../../../examples/12-deterministic-sim-and-chaos/src/lease_cluster.erl)
   checks the path before accepting the write. C sees a disk-full error
   and the commit list stays empty. Once the scenario clears the fault, C retries
   with grant 2 and its report is accepted.
4. The network heals. B can finally reach A again and submits its own report
   with grant 1. An unfenced coordinator appends it. Its commit list now
   contains `[{'node_c@sim',2},{'node_b@sim',1}]` in Erlang, or
   `[{:"node_c@sim", 2}, {:"node_b@sim", 1}]` in Elixir.

These are the fault calls from steps 1 and 3, in the order they run on A.
The partition names the sending side first. The disk fault takes the node,
the path prefix, and the error to return. The coordinator checks the full
filename on its write path.

```erlang
ok = dreamvm_sim:partition(['node_b@sim'], [node()], #{asymmetric => true}),
ok = dreamvm_sim:inject_fs_fault(node(), <<"/sim/data/reports">>, enospc),
{error, enospc} = dreamvm_sim:check_fs_fault(<<"/sim/data/reports/daily">>).
```

In an Elixir scenario, load the [simulation wrapper](02-deterministic-simulation.md#advance-virtual-time-from-inside-a-scenario)
and use the same node and paths. An Elixir string already holds the
binary path the coordinator checks.

```elixir
:ok = DreamVM.Sim.partition([:"node_b@sim"], [node()], %{asymmetric: true})
:ok = DreamVM.Sim.inject_fs_fault(node(), "/sim/data/reports", :enospc)
{:error, :enospc} = DreamVM.Sim.check_fs_fault("/sim/data/reports/daily")
```

## Find a failing seed

The example's `dreamvm.toml` includes this entry for the fenced lease.
Each `[[test.sim]]` table selects a zero-argument entry function and the
cluster on which to exercise it. For an Elixir module named `LeaseSimSuite`,
use its full BEAM name, `Elixir.LeaseSimSuite`, both in this table and
when passing `--module` on the command line.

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
the example's compiled module directory. The `--pa` option adds bytecode
to load, and `ebin` is the directory where rebar3 puts compiled modules.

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

In an Elixir lease module, the same two clauses match the current grant and
return the lease alongside the reply.

```elixir
def commit(worker, epoch, %{epoch: epoch, commits: commits} = lease) do
  {:ok, %{lease | commits: commits ++ [{worker, epoch}]}}
end

def commit(_worker, stale, %{epoch: current} = lease) do
  {{:error, {:stale_epoch, stale, current}}, lease}
end
```

The repeated grant number in the first clause requires the two values to
match. When B submits grant 1 against grant 2, the second clause returns
the stale-grant error and leaves C's report in place. In the example,
leave the entry name as `run_buggy_cluster` so the saved case still calls
the function that originally failed.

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
