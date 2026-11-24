# Virtual actors (grains)

Virtual actors ("grains") let you address stateful entities directly by logical
identity (`{GrainType, GrainId}`) instead of managing ephemeral process handles
(`Pid`), registries, and restart races by hand. Every grain conceptually always
exists: DREAM activates it on demand when a message or reminder arrives, runs it
as a real `128 B` VM `Actor` while active, fences storage writes with monotonic
incarnation epochs, and passivates it out of RAM when idle.

To build one right away, walk through the [durable grains guide](../guides/durable-grains.md)
or run [`examples/durable-grains/`](../../examples/durable-grains/README.md).

## Address-identified processes vs. identity-addressed grains

Ordinary BEAM processes (`Pid`) and spawned Rust tasks are **address-identified**:

- You explicitly start the process and hold its `Pid` or `ProcessHandle`.
- When the process crashes, stops, or drains on node shutdown, that `Pid` dies
  permanently.
- Routing a request for `"acct-alice"` requires looking up whether a process is
  currently registered for `"acct-alice"`, starting one if absent, resolving
  races if two callers do this at once, and retrying if the process died while
  your message was in flight.

Grains invert that contract. A grain is **identity-addressed** by
`{GrainType, GrainId}` (for example, `{"payment_ledger", "acct-alice"}`):

- Callers hold a lightweight `GrainRef<LedgerGrain>` in Rust or call
  `:dreamvm_grain.call({MyApp.Ledger, "acct-alice"}, req)` from Elixir or Erlang.
  No spawn step precedes the call.
- If `"acct-alice"` is cold, DREAM atomically claims the identity, loads its
  latest snapshot and any trailing journal entries, runs `on_activate` /
  `activate`, and delivers the message.
- While resident in memory, the grain is a standard DREAM `Actor`: it has a real
  `Pid`, a private mailbox, links, monitors, `process_info`, native state
  inspection, and flight-ring tracing.
- When `"acct-alice"` sits idle past `idle_timeout` (or requests
  `deactivate_on_idle`), DREAM buffers any late arrivals, writes a fenced
  snapshot if durable, and reclaims its memory. The next message wakes it
  transparently at a higher `GrainEpoch`.

If you come from Rust and Tokio, think of grains as sharded, single-writer state
machines that replace `Arc<Mutex<HashMap<Key, State>>>` and external distributed
locks with location-transparent actors backed by fenced persistence. If you come
from Erlang or Elixir, think of grains as `GenServer` processes whose
registration, placement, passivation, split-brain fencing, and workflow replay
are owned directly by the VM rather than stitched together above ERTS.

## Why userland OTP libraries hit a structural ceiling

In stock Erlang and Elixir, libraries such as `Horde`, `Swarm`, `syn`, and
`:global` build virtual-actor patterns in userland *above* ERTS. Because
userland libraries cannot hook local message delivery, process table slots, or
heap checkpointing inside the VM, registration (gossip or CRDT state), message
dispatch, and persistence execute across separate processes and ETS tables.
Under concurrency, topology churn, or network partitions, five structural failure
modes appear.

| Failure mode | Stock OTP + userland registries (`Horde`, `Swarm`, `syn`, `:global`) | DREAM VM-native grains (`dreamvm::grain` & `:dreamvm_grain`) |
| --- | --- | --- |
| **Cold lookup-or-spawn race** | Registry lookup and `DynamicSupervisor` start run in separate steps; concurrent cold calls can spawn duplicate processes that later fight via name-conflict kills. | `GrainHost` + `PidSlotDirectory` execute atomic node-local `lookup-or-spawn-and-enqueue` over `DetachedTerm` envelopes, serialized cluster-wide by a 128-vnode `(NodeName, creation)` Arbiter ring. |
| **Topology-change migration storms** | Tying actor residence directly to a hash ring forces mass process kills or state migrations whenever a node joins or leaves. | **Authority** (Consistent-Hash Arbiter) is decoupled from **residence** (`GrainDirectory` cache): arbitership moves with the ring (adopting surviving grains in 1 RTT) while active grains stay put until idle passivation or planned `drain` / `migrate_to`. |
| **Unfenced zombies and split-brain writes** | Partitioned or GC-stalled nodes keep running stale `gen_server` instances that overwrite external database rows after a replacement starts elsewhere; stale volatile reads persist until `net_ticktime`. | Monotonic `(grain_key, epoch, seq)` storage fencing rejects stale writers with `Err(StaleEpoch)` and evicts zombies immediately without running `on_passivate`; `Consistency` renews majority-quorum `lease_ttl` heartbeats, while `Availability` isolates minority branches for mandatory `merge`. |
| **Call-cycle deadlocks and duplicate replay effects** | `gen_server:call` deadlocks on `A -> B -> A` cycles, and restarting a crashed workflow re-runs external HTTP or payment gateway calls. | `128`-bit `ChainId` enables causal `CallChain` reentrancy (checked at compile time in Rust via borrow-bounded closures and at runtime in BEAM via `state_rev`), `RequestId(u128)` deduplicates retries across snapshots, and `Journal` mode replays recorded `EffectCompletion` steps without re-executing I/O. |
| **Serialization tax and memory footprint** | Checkpointing or migrating processes walks term graphs through `:erlang.term_to_binary/1`, and userland registry metadata inflates per-actor overhead. | Each active grain has a `128 B` `ActorHot` scheduler prefix and compact `RegionOwner` young heap (measuring ~`2.1 KiB` PSS/process at `1,000` idle workers and ~`5.6 KiB` PSS/process at `100,000` idle workers on Linux `x86_64` `--release`, while passivated grains consume `0 B` of actor RAM), and `DREAM_GRAIN_SNAP_V1` packs pure-data BEAM heaps (`SPACE_LITERAL` included) into pointer-free `[RawWord]` slices for `< 50 us` `--release` `memcpy` restores on multi-kilobyte pure-data heaps and ETF-free live cluster teleportation. |

```mermaid
flowchart LR
    Caller["Caller (Rust or BEAM)"] -->|"1. Lookup {GrainType, GrainId}"| Dir["Local GrainDirectory Cache (0-hop lock-striped shard)"]
    Dir -->|"Cache hit: {Pid, Node, Epoch}"| Resident["Active Grain Actor (128 B hot prefix, stays put across ring resizes)"]
    Dir -->|"Cold miss or stale epoch"| Arb["128-vnode Consistent-Hash Arbiter (NodeName, creation)"]
    Arb -->|"2. 1-RTT probe or fence_bump_and_load -> Epoch N+1"| Store["Epoch-Fenced Storage (InMemory / FsWal / Custom)"]
    Arb -->|"3. Spawn or adopt"| Resident
    Arb -.->|"4. Populate residence"| Dir
```

### 1. Atomic lookup-or-spawn instead of dual-activation races

When two callers send the first message to a cold key on stock OTP, both observe
`:undefined` in ETS or a CRDT registry before either `start_child` finishes, or
two nodes in a gossip cluster each spawn local instances before convergence
kills one of them.

In DREAM, local activation and message enqueue happen inside one lock-striped
`GrainHost` + `PidSlotDirectory` critical section over zero-copy `DetachedTerm`
envelopes. Across a cluster, a 128-vnode consistent-hash ring keyed on
`(NodeName, creation)` designates exactly one **Arbiter** for each
`{GrainType, GrainId}`. Because `creation` participates in the ring view, even an
instant node crash and restart under the same `NodeName` increments
`ring_view_epoch`, preventing stale arbiter state from admitting duplicate wakes.

### 2. Decoupled authority vs. residence (zero migration storms)

Systems that equate the consistent-hash owner of a key with the physical host of
the actor suffer cascading latency spikes whenever autoscaling or a rolling
deploy adds a node: thousands of live actors must serialize, stop, transfer, and
restart at once.

DREAM separates **authority** from **residence**:

- **The Consistent-Hash Ring owns authority:** it decides which node arbitrates
  cold activations, epoch minting, and handoffs for `{GrainType, GrainId}`, and
  provides the default placement for brand-new activations.
- **`GrainDirectory` caches residence:** once activated, a grain stays on its
  current host node even when ring membership changes. If a node crash shifts
  arbitership for `{GrainType, GrainId}` to a new Arbiter, that Arbiter runs a
  1-RTT cluster residence probe; if the grain is still alive on a surviving peer
  at `Epoch E`, the Arbiter adopts that existing `{Pid, Node, Epoch E}` with zero
  interruption.
- **Planned live migration (`migrate_to` / `drain`):** when an operator drains a
  node for maintenance, the source grain freezes into a forwarding buffer,
  streams its state to `to_node` at `Epoch N+1`, and holds direct external mail
  on `to_node` behind a `HandoffFlushed` barrier until pre-handoff messages drain
  in strict per-sender FIFO order.

### 3. Monotonic epoch fencing, quorum leases, and minority branches

Preventing dual activation at startup is not enough: a VM thread can stall, or an
asymmetric network partition can isolate a host while the rest of the cluster
activates a replacement incarnation. Without storage and read fencing, the old
incarnation becomes an unfenced zombie that corrupts external state.

DREAM closes both write and read split-brain windows:

- **Monotonic `(grain_key, epoch, seq)` storage fencing:** every durable wake
  calls `fence_bump_and_load(key, min_next_epoch)` to claim a strictly higher
  `GrainEpoch`. Every subsequent `put_snapshot`, `append_journal`, and
  `put_reminder` checks `epoch == fence.max_epoch`. If a replacement woke
  elsewhere, storage returns `Err(StaleEpoch)` and `GrainHost` immediately aborts
  the zombie turn, wakes any queued local callers with `Err(StaleEpoch)`, skips
  `on_passivate` (so the zombie cannot flush stale state), invalidates its
  directory entry, and terminates the actor.
- **Bounded `Consistency` quorum leases (`lease_ttl`):** in multi-node clusters
  (`configured_voters > 1`), `PartitionPolicy::Consistency` requires majority
  voter quorum (`live_voters * 2 > configured_voters`) and renews periodic lease
  heartbeats (`DEFAULT_LEASE_TTL = 5s`). If a partitioned node fails to renew
  its lease within `lease_ttl`, it immediately halts local `Consistency` grains,
  bounding stale reads even for volatile (`None`) or `Snapshot` grains that
  perform no disk writes on read turns.
- **Opt-in `Availability` branches with mandatory `merge`:** grain types that
  must stay writable on isolated edge or minority nodes opt into
  `PartitionPolicy::Availability` and supply a compile-time checked `MERGE`
  function (`merge/3` in BEAM). Minority turns write to isolated `BranchRecord`s
  rather than overwriting the primary timeline. When majority quorum heals, DREAM
  folds any trailing branch journal entries into the branch state (initializing
  never-activated primary keys via `initial_state`), invokes `MERGE`, writes a
  fenced snapshot at a new epoch, and deletes the reconciled branch.

### 4. Cycle-safe `CallChain` reentrancy, `RequestId` dedup, and deterministic replay

Standard `gen_server:call` blocks the actor's receive loop on a selective
`receive`, so `Account A -> Account B -> Account A` (for example, `B` checking
`A`'s fee tier during a transfer) deadlocks until timeout. Simply allowing
arbitrary concurrent turns (`Interleave`), however, risks borrow-aliasing bugs
in Rust or silent lost updates in functional BEAM handlers.

DREAM solves reentrancy and crash replay together:

- **Causal `ChainId(u128)` propagation:** under `ReentrancyPolicy::CallChain`,
  top-level grain calls mint a `128`-bit `ChainId` carried across local and
  distributed grain calls (`ctx.call_grain` and `:dreamvm_grain.call`). While a
  turn awaits an outbound grain call, `ReentrancyGate` admits *only* incoming
  calls bearing that exact `ChainId` while keeping unrelated external callers
  queued FIFO.
- **Compile-time borrow safety in Rust and `state_rev` safety in BEAM:** in
  `#![forbid(unsafe_code)]` Rust, `GrainCtx` owns the state cell and exposes
  synchronous `ctx.state(|s| ...)` and `ctx.update(|s| ...)` closures so `&State`
  and `&mut State` never cross `.await`. In Erlang and Elixir, the host tracks
  `state_rev: u64`; if a reentrant callback mutates state while an outer turn is
  suspended and the outer turn returns a stale `{reply, Reply, OldDerivedState}`
  tuple without reloading `:dreamvm_grain.state()`, the host rejects the lost
  update with `{error, {reentrant_state_conflict, StartRev, CurrentRev}}`
  (Elixir `{:error, {:reentrant_state_conflict, start_rev, current_rev}}`).
- **`RequestId(u128)` coalescing and durable deduplication:** callers retrying a
  request with the same `RequestId` while the turn is still running attach to
  the active waiter; retries arriving after commit return the cached reply from a
  bounded `RequestDedupRing` embedded directly inside `SnapshotRecord`, surviving
  WAL compaction, passivation, and live migration.
- **Deterministic `EffectCompletion` journal replay:** in `DurabilityMode::Journal`,
  every inbound turn logs `TurnStart` and every external step (`call_grain`,
  `effect`, `persist`, `schedule_reminder`, `now_ms`) logs `EffectCompletion`
  with its serialized result before `TurnCommit`. If a node crashes mid-turn
  after charging a payment gateway (`effect #0`) but before minting a receipt
  (`effect #1`), recovery replays `effect #0` from the log without calling the
  gateway again, then resumes `effect #1` live.

### 5. Warm resident density and `[RawWord]` slice teleportation

Each active grain runs on a `128 B` cache-aligned `ActorHot` scheduler prefix
and a compact `RegionOwner` young heap (measuring roughly `2.1 KiB` PSS per
process at `1,000` idle workers and `5.6 KiB` PSS per process at `100,000` idle
workers on Linux `x86_64` `--release`), while passivated grains consume `0 B` of
actor RAM. A single node can keep large working sets of active grains warm in
memory while capping cold reconnect bursts through `ActivationSemaphore`
(`DEFAULT_MAX_CONCURRENT_ACTIVATIONS = 256`).

When pure-data BEAM grains checkpoint or migrate across nodes running the same
code hash, `DREAM_GRAIN_SNAP_V1` exploits DREAM's pointer-free `(SpaceId, word_idx)`
heap representation: it evacuates live terms (including cross-module
`SPACE_LITERAL` constants) into a contiguous `[RawWord]` slice verified by
`CRC32C` and safe bounds checks. Live cluster teleportation transmits only that
`[RawWord]` slice without ETF graph encoding, and `--release` restores of
multi-kilobyte pure-data heaps complete in under `50 us` while preserving a
portable ETF payload on disk for cross-release `upcast` migrations.

## Eight core use-case archetypes

Match each workload to the durability, reentrancy, partition, and activation
settings its invariants require:

| Archetype | `activation` | `durability` | `reentrancy` | `partition` |
| --- | --- | --- | --- | --- |
| **1. Durable AI agents & tool sessions** | `Single` | `Journal` | `CallChain` | `Consistency` |
| **2. Order, payment, & provisioning sagas** | `Single` | `Journal` | `CallChain` | `Consistency` |
| **3. Multiplayer rooms & live presence** | `Single` | `Snapshot` or `None` | `Interleave` or `None` | `Consistency` |
| **4. IoT device twins & telemetry rollups** | `Single` (twins) + `StatelessWorker` (rollups) | `Snapshot`, or `Journal` (`CallsAndRemindersOnly`) | `None` | `Consistency` |
| **5. Financial ledgers, wallets, & escrows** | `Single` | `Journal` | `CallChain` | `Consistency` (`lease_ttl`) |
| **6. Rate limiting, fraud scoring, & windows** | `Single` | `None` or `Snapshot` | `None` | `Availability` (`MERGE`) or `Consistency` |
| **7. Stream sessionization & watermarks** | `Single` | `Snapshot` | `None` | `Consistency` |
| **8. Per-workspace compilers & tenant daemons** | `Single` | `Snapshot` | `None` | `Consistency` |

### 1. Durable AI agents and tool-calling sessions

Each conversation or autonomous background agent maps to one grain
(`{"agent_session", session_id}`) configured with `DurabilityMode::Journal`,
`ReentrancyPolicy::CallChain`, and `PartitionPolicy::Consistency`. Wrap LLM
completions and external API calls in `ctx.effect(|| ...)` (or
`:dreamvm_grain.effect/2`) so a crash mid-turn replays already-completed tool
outputs from the journal instead of re-billing external APIs. Between user
messages, `idle_timeout` passivates inactive sessions to disk, while durable
`ReminderId` timers wake the agent hours or days later for scheduled follow-ups.

### 2. Order, payment, and provisioning sagas

Multi-step workflows such as checkout, inventory reservation, and cloud resource
provisioning run directly as cross-grain sagas (`DurabilityMode::Journal`,
`ReentrancyPolicy::CallChain`, `PartitionPolicy::Consistency`) without deploying
a separate external workflow cluster. `ctx.call_grain` propagates the active
`ChainId` across participating grains so callbacks never deadlock, records each
step's reply as an `EffectCompletion` entry, and pairs with caller `RequestId`
tokens for end-to-end idempotency. [`examples/durable-grains/`](../../examples/durable-grains/README.md)
implements this pattern end-to-end.

### 3. Multiplayer game rooms, collaborative docs, and live presence

Assign one grain per match room or document session (`{"game_room", room_id}`)
with `DurabilityMode::Snapshot` (persisting checkpoints at round boundaries via
`ctx.persist()`) or `DurabilityMode::None` for purely ephemeral state, paired
with `ReentrancyPolicy::None` for deterministic simulation ticks or
`ReentrancyPolicy::Interleave` when fan-out broadcasts await slow I/O. Before
draining a host node for a rolling update, call `migrate_to` / `drain` to
teleport live room state to a peer node behind the `HandoffFlushed` FIFO barrier
without dropping connected players.

### 4. IoT device twins and high-fan-in telemetry rollups

Model each field device as a single-activation twin (`{"device_twin", device_id}`).
When devices report sensor frames at `1 Hz`, journaling every telemetry cast
would turn ephemeral readings into unnecessary disk I/O. Use either
`DurabilityMode::Snapshot` (calling `persist` only on confirmed configuration
commands and clean passivation) or `DurabilityMode::Journal` with
`JournalFilter::CallsAndRemindersOnly` so `cast` telemetry updates in-memory
state at zero I/O cost while every `call` command and `ReminderId` maintenance
timer is journaled. To avoid serializing `10,000` devices in one zone behind a
single rollup mailbox, route raw telemetry through an
`ActivationMode::StatelessWorker` aggregator pool that pre-reduces samples on the
local node before flushing periodic summaries to `{zone_summary, zone_id}`.

### 5. Per-account financial ledgers, wallets, and quota escrows

Routing all debits, credits, and holds for `account_id` through one grain
(`DurabilityMode::Journal`, `ReentrancyPolicy::CallChain`,
`PartitionPolicy::Consistency { lease_ttl }`) replaces contended database row
locks with sequential single-writer in-memory execution backed by append-only
fenced WAL commits. Monotonic `GrainEpoch` fencing guarantees an evicted node
cannot commit a late debit, while `lease_ttl` bounds balance reads on
partitioned nodes.

### 6. Per-key rate limiting, fraud scoring, and feature windows

Sliding-window counters and real-time risk scorers (`{"rate_limit", api_key}`)
need microsecond local reads and tolerance for network blips. Configure
`DurabilityMode::None` or `DurabilityMode::Snapshot` with
`PartitionPolicy::Availability` and a commutative `MERGE` function (for example,
summing per-branch token spend or taking per-window maxima). During a partition,
isolated nodes continue enforcing quotas on local branches and automatically
reconcile counts when quorum returns.

### 7. Stateful stream sessionization and windowed aggregation

Partitioned event streams (clickstreams, billing meters, trace spans) map per
entity or window key onto a `DurabilityMode::Snapshot`, `PartitionPolicy::Consistency`
grain. As events arrive, the grain accumulates window state in memory and
registers a `ReminderSchedule::OneShot` watermark timer (`ReminderId`). Even if
the session goes quiet and passivates out of RAM, the arbiter's timer wheel wakes
the grain at watermark expiry to emit and flush the closed window.

### 8. Per-workspace incremental compilers, indexers, and tenant daemons

Developer workspaces and multi-tenant rule engines (`{"workspace", tenant_id}`)
keep warm AST caches or incremental indices in memory while active and passivate
via `DurabilityMode::Snapshot` + `idle_timeout` when the tenant disconnects.
When a tenant grain evaluates untrusted user code, pair it with
[`ScriptSandbox`](../guides/script-sandbox.md) or `SandboxedIsolate` so tenant
state lifecycles are managed by the grain host while untrusted bytecode runs
under strict capability, fuel, atom, and memory quotas.

## When not to use grains

Grains solve keyed, stateful, single-writer identity lifecycles. Choose a
simpler primitive in three cases:

1. **Ad-hoc relational queries and full-directory scans:** grains are not a
   database, and DREAM provides zero `SELECT * FROM grains WHERE balance > 100`
   scan API over `GrainDirectory`. Enumerating all active or stored identities on
   the hot path would stall placement arbitration. Maintain set membership in
   dedicated **Index Grains** (for example, `{"zone_index", zone_id}` updated on
   activate and passivate) or project searchable columns into ETS, SQLite, or
   PostgreSQL when persisting state.
2. **Purely stateless transformations:** if work carries no keyed state across
   calls, use ordinary Rust functions or `#[bif]` exports directly; reserve
   `ActivationMode::StatelessWorker` for stateless fan-in stages that benefit
   from uniform `GrainRef` / `:dreamvm_grain` routing and bounded worker pools.
3. **Connection-bound or supervisor-coupled ephemeral workers:** a socket reader,
   HTTP request handler, or helper process whose lifetime should end permanently
   when its parent supervisor or TCP connection closes belongs in a standard
   [`TypedGenServer`](../guides/getting-started.md), [`ProcessSpec`](../guides/process-homes.md),
   or OTP `gen_server`.

## Next steps

- Follow the [durable grains guide](../guides/durable-grains.md) to write Rust
  `GrainSpec`, Tokio-free `SyncGrainSpec`, Elixir `DreamVm.Grain`, and Erlang
  `dreamvm_grain` modules.
- Consult the [grains Rust SDK contract](../reference/rust-sdk/grains.md) for
  exact trait signatures, option defaults, storage adapter invariants, and
  `GrainError` variants.
- Run and inspect [`examples/durable-grains/`](../../examples/durable-grains/README.md).
