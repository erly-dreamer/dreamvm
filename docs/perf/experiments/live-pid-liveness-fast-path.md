# Live pid liveness fast path

## Status

LANDED (2026-07-06): the node-global live-pid set is sharded into sixteen
independent `RwLock<HashSet<ErlPid>>` buckets behind `Arc<LiveSet>`, so a
`contains` probe (`is_process_alive/1`'s sibling-owned arm) locks ONE shard
instead of the single global `RwLock`. The "Sharded or read-copy-update set"
candidate (lowest-risk option) won; the per-shard lock is the read path, and
the shard key is the low bits of the local pid `id` (round-robin across
shards). See the "Live-set sharded read path" note in
`docs/crates/dreamvm-process.md` and the bench at
`crates/dreamvm-process/benches/live_set_contains.rs`. The remaining
candidates below (packed local pid key, generation-indexed dense table,
logger-local cache, full lock-free / epoch-based reclamation) are NOT
landed; they are open follow-ups for a future lever if the sharded lock
itself becomes the bottleneck.

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, strong-MAYBE
promoted -- full record: `docs/perf/runs/zeek-triage-2026-07-02.md`). The hook:
`is_process_alive/1` reads a node-global `RwLock<HashSet<ErlPid>>`, and
`logger_h_common:log/2` hits it PER LOG EVENT -- a concrete named hot user on
any logging workload. The fix shape reuses the SHIPPED local-pid keying
pattern (packed `(id,serial)` u64 identity keys). Attribute first with a
log-heavy rig; cheap to verify now that perf works in-sandbox.

## Status

Research candidate. This note narrows the identity and registry work to one
specific read-mostly runtime question: answering `erlang:is_process_alive/1`
quickly and safely across schedulers.

## Current shape

`LiveSet` is a node-global `Arc<RwLock<LiveSet>>`
(`crates/dreamvm-process/src/live_set.rs:58`). The set itself is
`HashSet<ErlPid>` (`crates/dreamvm-process/src/live_set.rs:71`,
`crates/dreamvm-process/src/live_set.rs:72`), and `contains` probes that full
pid key (`crates/dreamvm-process/src/live_set.rs:89`).

The file comments call out a concrete hot user: `logger_h_common:log/2` checks
`is_process_alive(OlpPid)` on every log event
(`crates/dreamvm-process/src/live_set.rs:17`). That makes this more than a
diagnostic path when logger traffic is non-trivial.

This overlaps with [[experiments/identity-term-fast-paths]] and
[[experiments/registry-send-fast-path]], but the liveness question has simpler
semantics: local pids are either alive in the current node generation or not.

## Candidate experiments

### Liveness attribution

Add counters for:

- `is_process_alive/1` calls
- local pid versus remote or malformed inputs
- live-set read-lock acquisitions
- hash probes by local pid id
- writes on process spawn and exit
- calls originating from logger paths
- contention or failed try-read events if measurable

Expected upside: high for attribution.

Risk: low if gated.

### Packed local pid key

Avoid hashing the full Erly pid shape for local pids. Convert local pids to a
compact key made from the stable local id and serial, while remote pids retain
the full path. This is the same family as the local-identity work, but scoped to
one set.

Expected upside: medium if liveness probes are frequent.

Risk: medium. Creation and node-local invariants must be enforced at the
conversion boundary.

### Generation-indexed liveness table

Represent local liveness as a dense table keyed by pid id:

- slot stores current serial or generation
- alive check is id bounds check plus serial comparison
- process exit clears or bumps the slot
- stale pids fail without hashing

Expected upside: medium to high for logger-heavy and monitor-heavy workloads.

Risk: medium. Pid reuse and stale serial handling must match OTP-visible
semantics.

### Sharded or read-copy-update set

If dense local ids are not ready, split the current set into shards or use a
read-mostly snapshot:

- shard by local pid id
- write lock only one shard on spawn and exit
- use `ArcSwap` or copy-on-write snapshots if writes are rare enough
- keep full `RwLock<HashSet<ErlPid>>` as the fallback implementation

Expected upside: medium under multi-scheduler logging or liveness-heavy tests.

Risk: low to medium for sharding, medium for snapshot invalidation.

### Logger-local liveness cache

For logger backend paths, cache the handler pid's local liveness generation or
slot id and validate it cheaply before falling back to the global liveness
oracle. This can be paired with [[experiments/logger-backend-hot-path]].

Expected upside: medium if the same handler pid is checked repeatedly.

Risk: medium. Incorrect positive answers would keep a dead handler alive from
the logger's perspective.

## Fastest maintainable track

Start safe:

- counters around `is_process_alive/1`
- local-pid key conversion helper with explicit remote fallback
- `HashSet<LocalPidKey>` or sharded local-key sets
- logger-path attribution before adding a logger-local cache
- tests for stale pid serials and remote pids

## Fastest-period track

After semantics are pinned:

- generation-indexed local liveness table
- lock-free or `ArcSwap` read-mostly snapshots
- logger-local generation cache
- optional per-scheduler liveness shards with merge-free reads

No unsafe is obviously required. If a future dense table uses unchecked indexing,
it should be gated behind validated pid-key construction.

## Attribution plan

Bench:

- logger-heavy workloads
- `is_process_alive/1` loops over live and dead local pids
- monitor-heavy churn with frequent target checks
- spawn and exit churn with concurrent liveness reads
- remote pid inputs to verify fallback cost

Success criteria:

- fewer lock acquisitions or cheaper read probes for local pids
- no stale pid false positives
- no regression on spawn and exit throughput
- logger backend path shows lower liveness overhead when active

## Notes

This should stay narrower than a full process-registry rewrite. If the packed
key or dense table wins here, the same representation can later feed
[[experiments/identity-term-fast-paths]] and registered-name routing.
