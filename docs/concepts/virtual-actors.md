# Virtual actors (grains)

Virtual actors ("grains") let you address a stateful entity such as an account,
shopping cart, or device directly by its key (`{GrainType, GrainId}`) instead
of manually spawning and tracking process IDs (`Pid`). DREAM activates the
grain on its first message or reminder, processes one turn at a time inside a
lightweight VM actor, persists state when durability is enabled, and unloads it
from memory after an optional idle timeout. For durable workloads, DREAM also
protects against stale writers with monotonic epochs and replays recorded side
effects from a write-ahead log on recovery.

To build one right away, walk through the
[durable grains guide](../guides/grains/README.md) or run
[`examples/04-rust-durable-grains/`](../../examples/04-rust-durable-grains/).

## Address-identified processes vs. identity-addressed grains

Ordinary BEAM processes (`Pid`) and spawned Rust tasks are **address-identified**:
you start the process, hold its `Pid` or `ProcessHandle`, and handle lookup,
concurrent startup races, and retries yourself if it dies.

Grains invert that contract. A grain is **identity-addressed** by
`{GrainType, GrainId}`. The type is an atom. For an account with a binary ID,
the key is `{ledger_grain, <<"acct-alice">>}` in Erlang or
`{:ledger_grain, "acct-alice"}` in Elixir. The Rust caller supplies the
grain type as a type parameter.

```rust,ignore
// No spawn step precedes the call: DREAM wakes "acct-alice" on first use
// and reloads its persisted state if it was passivated or moved.
let alice = node.grain::<LedgerGrain>("acct-alice");
let balance = alice
    .call_with_id(RequestId(1001), LedgerCall::Deposit { cents: 10_000 })
    .await?;
```

- While resident in memory, the grain is a standard DREAM actor with a real
  `Pid`, private mailbox, links, monitors, `process_info`, native state
  inspection, and flight-ring tracing.
- When the grain sits idle past `idle_timeout`, DREAM buffers late arrivals,
  writes a fenced snapshot if durable, and reclaims its memory. The next
  message wakes it transparently at a higher epoch.

For Rust developers, grains act like sharded single-writer state machines
backed by fenced persistence instead of shared lock tables. For Erlang and
Elixir developers, a grain handles requests like an Erlang `gen_server` or
Elixir `GenServer`. The VM handles placement, passivation, split-brain fencing,
and workflow replay.

## How VM-native grains avoid common failure modes

Registries such as OTP's `global`, `Horde`, `Swarm`, and `syn` run above ERTS, so
registry gossip, process creation, message dispatch, and persistence happen in
separate steps. Putting grain placement and fencing inside DREAM closes five
recurring failure modes:

| Failure mode | Userland registries above ERTS | DREAM VM-native grains |
| --- | --- | --- |
| **Cold lookup-or-spawn race** | Lookup and `DynamicSupervisor` start run separately; concurrent cold calls can spawn duplicates that later collide. | Local lookup, activation, and enqueue happen atomically, serialized across nodes by a consistent-hash arbiter ring. |
| **Topology-change migration storms** | Tying actor residence directly to hash ownership forces mass kills and state transfers whenever a node joins or leaves. | **Authority** (which node arbitrates activations) is decoupled from **residence** (where a live grain runs); active grains stay put across ring resizes until idle or explicit migration. |
| **Unfenced zombies and split-brain writes** | Partitioned nodes can keep running stale workers that overwrite database rows after a replacement starts elsewhere. | Every wake claims a higher monotonic epoch; storage rejects stale writers immediately, `Consistency` grains hold majority-quorum leases, and opt-in `Availability` grains isolate minority writes for `merge`. |
| **Call-cycle deadlocks and duplicate replay effects** | `gen_server:call` deadlocks on `A -> B -> A` cycles, and restarting a workflow re-runs external I/O calls. | `CallChain` reentrancy allows safe nested callbacks along one call chain, `RequestId` deduplicates retries, and `Journal` mode replays recorded `effect` results without re-running external I/O. |
| **Checkpointing overhead and idle RAM** | Frequent term-graph encoding and registry metadata add overhead for idle entities. | Passivated grains consume no actor RAM, and durable checkpoints use fast binary snapshots for same-build restores and live migration with portable ETF fallback across releases. |

```mermaid
flowchart LR
    Caller["Caller (Rust or BEAM)"] -->|"1. Address {GrainType, GrainId}"| Dir["Local Residence Cache"]
    Dir -->|"Hit: live {Pid, Node, Epoch}"| Resident["Active Grain Actor (stays put across ring resizes)"]
    Dir -->|"Miss or stale epoch"| Arb["Consistent-Hash Arbiter"]
    Arb -->|"2. Adopt live host or bump Epoch N+1"| Store["Epoch-Fenced Storage (InMemory / FsWal / Custom)"]
    Arb -->|"3. Spawn or adopt"| Resident
    Arb -.->|"4. Update residence"| Dir
```

## Core mechanics in brief

- **Decoupled authority and residence:** The consistent-hash ring chooses one
  arbiter per `{GrainType, GrainId}` to serialize cold wakes and epoch bumps,
  while live grains stay on their current node across cluster resizes. Planned
  drains (`migrate_to` / `drain`) freeze the source grain, transfer state to
  the target at a higher epoch, and preserve per-sender FIFO delivery.
- **Epoch fencing and partition policy:** Every durable wake bumps the grain's
  epoch before loading state; any late write from an evicted incarnation fails
  with `StaleEpoch` and terminates the zombie immediately. Multi-node clusters
  default to `PartitionPolicy::Consistency` (majority-quorum leases).
  Experimental `PartitionPolicy::Availability` lets an isolated minority
  accept updates and requires a merge function (`MERGE` in Rust, `merge/3`
  on the BEAM). Even with a merge function, an update can be lost or counted
  twice during [partition recovery](../reference/known-limitations.md#durable-grains).
- **Cycle-safe reentrancy and replay:** Under `ReentrancyPolicy::CallChain`, a
  grain awaiting an outbound grain call (`ctx.grain::<Target>(&id).call(...)`
  in Rust) admits reentrant calls carrying the same chain ID while keeping
  unrelated callers queued FIFO. Rust enforces safe state access at compile
  time via borrow-bounded `ctx.state` / `ctx.update` closures. BEAM checks
  state revisions at runtime to catch lost updates. In
  `DurabilityMode::Journal`, external steps wrapped in `effect` record their
  results in the log so crash recovery replays completed steps instead of
  repeating external side effects.

## Matching workloads to grain options

| Workload | `activation` | `durability` | `reentrancy` | `partition` |
| --- | --- | --- | --- | --- |
| **Durable AI agents and tool sessions** | `Single` | `Journal` | `CallChain` | `Consistency` |
| **Order, payment, and provisioning sagas** | `Single` | `Journal` | `CallChain` | `Consistency` |
| **Multiplayer rooms and live presence** | `Single` | `Snapshot` or `None` | `Interleave` or `None` | `Consistency` |
| **IoT device twins** (pair with a separate `StatelessWorker` grain for stateless telemetry rollups) | `Single` | `Snapshot` or filtered `Journal` | `None` | `Consistency` |
| **Financial ledgers, wallets, and escrows** | `Single` | `Journal` | `CallChain` | `Consistency` (`lease_ttl`) |
| **Rate limiting, fraud scoring, and windows** | `Single` | `None` or `Snapshot` | `None` | `Consistency` for exact counts. Experimental `Availability` only for approximate counts. |
| **Stream sessionization and watermarks** | `Single` | `Snapshot` | `None` | `Consistency` |
| **Per-workspace compilers and tenant daemons** | `Single` | `Snapshot` | `None` | `Consistency` |

## When not to use grains

Choose a simpler primitive in three cases:

1. **Ad-hoc relational queries and full-directory scans:** grains are not a
   database, and DREAM does not provide a `SELECT * FROM grains WHERE ...` scan
   API over the directory. Maintain set membership in dedicated index grains or
   project searchable columns into ETS, SQLite, or PostgreSQL when persisting.
2. **Purely stateless transformations:** if work carries no keyed state across
   calls, use ordinary Rust functions or `#[bif]` exports directly; reserve
   `ActivationMode::StatelessWorker` for stateless fan-in stages that benefit
   from uniform grain routing and bounded pools.
3. **Connection-bound or supervisor-coupled ephemeral workers:** a socket
   reader, HTTP request handler, or helper process whose lifetime should end
   permanently when its supervisor or TCP connection closes belongs in a
   standard [`TypedGenServer`](../guides/start/02-start-from-rust.md),
   [`ProcessSpec`](../guides/actors/04-process-homes.md), or OTP `gen_server`.

## Next steps

- Follow the [durable grains guide](../guides/grains/README.md) to write Rust
  `GrainSpec`, synchronous `SyncGrainSpec`, Elixir `DreamVM.Grain`, and Erlang
  `dreamvm_grain` modules.
- Consult the [grains Rust SDK contract](../reference/rust-sdk/grains.md) for
  exact trait signatures, option defaults, storage adapter invariants, and
  `GrainError` variants.
- Run [`examples/04-rust-durable-grains/`](../../examples/04-rust-durable-grains/)
  or [`examples/08-elixir-durable-grains/`](../../examples/08-elixir-durable-grains/).
