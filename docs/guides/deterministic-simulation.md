# Deterministic simulation (`dreamvm test --sim`)

DREAM runs multi-node Erlang, Elixir, Gleam, and native Rust clusters
deterministically on a single OS thread. Given the same 64-bit master seed and
fault schedule, scheduler interleavings, cross-node ETF wire messages, monitor
and `nodedown` signals, and virtual-clock timer jumps execute bit-for-bit
identically without wall-clock sleeps.

## Run a multi-seed simulation from the CLI

Explore multiple seeds with network and filesystem chaos from the command line:

```console
$ dreamvm test --sim --seeds 100 --nodes 3 --chaos net,vfs \
    --pa _build/test/lib/my_app/ebin --module my_app_sim --function run_suite
```

When all runnable queues across the simulated cluster drain, `MultiNodeSimCluster`
queries the earliest active timer or in-flight `SimNetFabric` frame deadline in
`O(1)` and advances virtual monotonic time immediately. A 65-second supervision
backoff or `net_ticktime` expiry completes in sub-millisecond wall time.

## Control partitions, time, and faults from BEAM (`dreamvm_sim`)

Inside simulation runs, the additive `dreamvm_sim` module exposes programmatic
network, clock, and VFS fault injection:

```erlang
true = dreamvm_sim:is_active(),
Nodes = dreamvm_sim:node_names(),

%% One-way partition: block node_a@sim -> node_b@sim while node_b@sim -> node_a@sim flows:
ok = dreamvm_sim:partition([node_a@sim], [node_b@sim], #{asymmetric => true}),

%% Jump virtual monotonic time forward by 65 seconds in O(1):
ok = dreamvm_sim:advance_time(65000),

%% Inject deterministic disk-full on a path prefix:
ok = dreamvm_sim:inject_fs_fault(node_a@sim, <<"/var/lib/state">>, enospc),
{error, enospc} = dreamvm_sim:check_fs_fault(<<"/var/lib/state/wal.001">>),

%% Restore full mesh connectivity or reset a link to trigger {nodedown, Peer}:
ok = dreamvm_sim:heal_network(),
ok = dreamvm_sim:reset_link(node_a@sim, node_b@sim).
```

`SimNetFabric` enforces BEAM's per-pair causal FIFO guarantee: even under random
link jitter, messages from `PidA` to `PidB` never reorder on a live connection
unless the link is reset. Outside simulation (`RealDriver`), `dreamvm_sim:is_active/0`
returns `false` and mutating calls return `{error, not_in_simulation}`.

## Automatic counterexample shrinking and `.sim.cbor` replay

When a seed fails, `dreamvm test --sim` automatically minimizes the failure
before writing a compact `.sim.cbor` counterexample bundle:

1. **Fault delta debugging (`ddmin`):** binary-searches injected network and VFS
   faults to strip irrelevant faults while preserving the failure.
2. **Prefix horizon truncation:** binary-searches `max_turns` down to the
   shortest failing execution prefix.
3. **Schedule-switch coalescing:** derives independent hierarchical PRNG streams
   (`SchedChoice`, `NetDelivery`, `VfsFault`, `ActorRng`) from
   `(master_seed, epoch_id, stream_tag)` and coalesces unnecessary context
   switches without perturbing actor-internal randomness.

Replay a saved `.sim.cbor` counterexample to verify bit-identical trace digests
during debugging or regression verification:

```console
$ dreamvm test --sim --pa _build/test/lib/my_app/ebin --replay counterexample.sim.cbor
```

## Determinism hygiene in `dreamvm-core-*`

`cargo xtask check-determinism-hygiene` (part of `just integrity-core` and
`just preflight`) scans `crates/dreamvm-core-*/src/` and rejects unapproved
ambient wall-clock (`Instant::now`, `SystemTime::now`) or unseeded OS RNG calls
outside the explicit `RealDriver` boundary.

## Related guides

- [Test from Rust](testing-from-rust.md) for single-VM `#[dreamvm_test::test(sim)]`
  and `MultiNodeSimCluster` Rust integration tests.
- [Debugging across BEAM and Rust](debugging.md) for inspecting crashes with
  `ShadowRing` and `dreamvm mcp`.
