# Deterministic simulation (`dreamvm test --sim`)

Distributed tests that spawn multiple OS processes and wait on wall-clock
timers are slow and flaky: a race condition that triggers once in a hundred CI
runs is almost impossible to reproduce locally. Running a multi-node cluster on
a single OS thread under a seeded virtual clock eliminates timing jitter,
advances past multi-minute timeouts without wall-clock sleeps, and replays any
failure bit for bit.

Given a 64-bit master seed and fault schedule, DREAM executes Erlang, Elixir,
Gleam, and native Rust nodes deterministically across scheduler interleavings,
cross-node ETF wire messages, monitor and `nodedown` signals, and virtual-clock
jumps. See [the deterministic simulation and chaos example](../../examples/12-deterministic-sim-and-chaos/README.md)
for a runnable project that catches a lease split-brain bug and shrinks it into
a replayable bundle.

## Declare simulation scenarios in `dreamvm.toml`

Add one or more `[[test.sim]]` entries to `dreamvm.toml`:

```toml
[project]
name = "lease-sim"
runtime = "otp"
beam = { kind = "rebar3" }

[[test.sim]]
module = "lease_sim_suite"
function = "run_fenced_cluster"
nodes = 3
schedulers = 2
seeds = 100
max_turns = 50_000
chaos = "net,vfs"
```

Then run every configured simulation scenario with one command:

```console
$ dreamvm test --sim
```

`dreamvm test --sim` compiles your project, prepends its `ebin` directories
automatically, and runs all `[[test.sim]]` entries. You can also run a one-off
multi-seed simulation from the command line without editing `dreamvm.toml`:

```console
$ dreamvm test --sim --seeds 100 --nodes 3 --chaos net,vfs \
    --pa _build/test/lib/my_app/ebin --module my_app_sim --function run_suite
```

Under the hood, `MultiNodeSimCluster` drives every simulated node on one
thread. When all simulated processes across the cluster are waiting, virtual
monotonic time advances directly to the next scheduled timer or in-flight
`SimNetFabric` frame deadline without wall-clock sleeps, so execution speed
depends only on the CPU work the scenario performs.

## Control partitions, time, and faults from BEAM

Inside simulation runs, the `dreamvm_sim` module in Erlang (mirrored on
`DreamVM.Sim` in Elixir) exposes programmatic network, clock, and VFS fault
injection:

```erlang
true = dreamvm_sim:is_active(),
Nodes = dreamvm_sim:node_names(),

%% One-way partition: block node_a@sim -> node_b@sim while node_b@sim -> node_a@sim flows:
ok = dreamvm_sim:partition([node_a@sim], [node_b@sim], #{asymmetric => true}),

%% Jump virtual monotonic time forward by 65 seconds without sleeping; the
%% jump applies at the next scheduler boundary, so wait one tick to reach it:
ok = dreamvm_sim:advance_time(65000),
receive after 1 -> ok end,

%% Inject deterministic disk-full on a path prefix:
ok = dreamvm_sim:inject_fs_fault(node_a@sim, <<"/var/lib/state">>, enospc),
{error, enospc} = dreamvm_sim:check_fs_fault(<<"/var/lib/state/wal.001">>),

%% Restore full mesh connectivity or reset a link to trigger {nodedown, Peer}:
ok = dreamvm_sim:heal_network(),
ok = dreamvm_sim:reset_link(node_a@sim, node_b@sim).
```

`SimNetFabric` enforces BEAM's per-pair causal FIFO guarantee: even under random
link jitter, messages from `PidA` to `PidB` never reorder on a live connection
unless the link is reset. `dreamvm_sim:advance_time/1` returns `ok`
immediately and takes effect at the next scheduler boundary: the simulator
moves the virtual clock and fires due timers before it runs the next turn. The
calling process sees the new time only after it yields, so follow the call
with a short wait such as `receive after 1 -> ok end`. Prefer that to
`timer:sleep/1`, which raises `undef` in a simulation unless `timer.beam` is on
the simulated nodes' code path. Outside simulation, `dreamvm_sim:is_active/0` returns
`false` and mutating calls return `{error, not_in_simulation}`.

Simulated nodes carry no OTP library code beyond the built-ins and the
`dreamvm_sim` helper, so a call to a function that OTP defines in Erlang rather
than as a built-in raises `undef`. `erlang:suspend_process/1,2`,
`erlang:resume_process/1`, and `erlang:spawn/2` are examples. They are wrappers
in OTP's `erlang.beam`. Add the directory that holds it (`lib/erts-*/ebin` in your
OTP install, or `code:lib_dir(erts)` plus `/ebin` from a shell) to `--pa` and they behave as on a real node: suspending another
process returns `true`, and suspending the calling process raises `badarg`.

## Automatic counterexample shrinking and `.sim.cbor` replay

When a seed fails, `dreamvm test --sim` minimizes the failing schedule before
writing a compact `.sim.cbor` counterexample bundle:

1. **Fault delta debugging (`ddmin`):** binary-searches injected network and VFS
   faults to strip irrelevant faults while preserving the failure.
2. **Prefix horizon truncation:** binary-searches `max_turns` down to the
   shortest failing execution prefix.
3. **Schedule-switch coalescing:** removes unnecessary scheduler context
   switches while keeping actor-internal randomness reproducible.

Replay a saved `.sim.cbor` counterexample to verify bit-identical trace digests
during debugging or regression checks:

```console
$ dreamvm test --sim --pa _build/test/lib/my_app/ebin --replay counterexample.sim.cbor --json
```

Once setup succeeds, replay runs the scenario twice and reports an `"outcome"`:

| `outcome` | Meaning | Exit |
|---|---|---|
| `reproduced` | Both runs fail with the recorded `failure_reason`. `"reproduced": true`; `"bit_identical_digest"` says whether both traces also match the recorded digest. | `1` |
| `different_failure` | Both runs fail, but not with the recorded reason. `failure_reason` is the replayed reason and `recorded_failure_reason` the saved one. | `1` |
| `nondeterministic` | The two runs disagree (one passes, or they fail differently). | `1` |
| `resolved` | Both runs pass; the fix holds. | `0` |

A scenario that cannot be set up (a missing `--pa` path, a module that does not
load, an entrypoint the code does not export) is reported on stderr as a setup
error with exit status `1`, with no JSON outcome, and never as a failing seed or
a counterexample. `--chaos` accepts only `net`, `vfs`, or `net,vfs`. An
entrypoint run fails when it raises or returns a tuple headed by `error`; it
also fails when it does not finish, and the message says whether the turn limit,
a pending timer, or quiescence stopped it.

You can also bisect a saved `.sim.cbor` failure across git history with
`dreamvm debug bisect` (see [Debugging across BEAM and Rust](debugging.md)).

## Related guides

- [Deterministic simulation and chaos example](../../examples/12-deterministic-sim-and-chaos/README.md):
  runnable `rebar3` + Rust simulation suite with `[[test.sim]]` and shrinking.
- [Test from Rust](testing-from-rust.md) for `#[dreamvm_test::test(sim)]`,
  `SimVm`, and `SimCluster` Rust integration tests.
- [Debugging across BEAM and Rust](debugging.md) for `dreamvm debug replay`,
  `dreamvm debug bisect`, `ShadowRing`, and `dreamvm mcp`.
