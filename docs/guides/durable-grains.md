# Build durable virtual actors (grains)

Many backend services manage thousands or millions of keyed stateful entities:
financial accounts, workflow sagas, IoT device twins, or user sessions. Managing
process startup, lock tables, cluster routing, crash recovery, and idle cleanup
for every entity by hand is error-prone.

DREAM virtual actors ("grains") let you address an entity directly by its
logical identity (such as `("wallet_grain", "acct-alice")`) in Rust, Elixir, or
Erlang. DREAM wakes the grain on first message, serializes its state changes,
protects storage against stale duplicates, replays recorded side effects after
a crash, and passivates idle grains automatically.

For the architectural model, failure-mode comparison against userland OTP
registries, and eight workload archetypes, read
[Virtual actors (grains)](../concepts/virtual-actors.md). For every Rust trait
signature and error variant, see the
[grains Rust SDK contract](../reference/rust-sdk/grains.md).

## Run the checked example

Run the standalone payment ledger saga example on DREAM's `actors` + `grains`
profile:

```console
mise exec -- cargo run --manifest-path examples/durable-grains/Cargo.toml
```

Expected output:

```text
deposit_idem: balance=10000 duplicate_balance=10000
transfer: status=Settled alice=7475 bob=2500 fee=25 receipt=RCPT-acct-alice-acct-bob-2500
crash_replay: alice=7475 audit_side_effects=1
reminder: alice_notices=1
shutdown: Drained
```

See [`examples/durable-grains/`](../../examples/durable-grains/README.md) for the
complete project and tests.

## Choose a Cargo profile

Enable `grains` alongside the runtime profile your binary needs. Until the
crates are published to crates.io, select **one** profile using
`path = "<dreamvm-checkout>/crates/dreamvm"`:

```toml
[dependencies]
# 1. Local Rust grains (async GrainSpec and sync SyncGrainSpec)
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors", "grains"] }

# 2. Multi-node clustered Rust grains (quorum leases and live migration)
# dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors", "cluster", "grains"] }

# 3. Embedded synchronous BEAM and Rust grains (SyncGrainSpec and :dreamvm_grain)
# dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["beam-core", "grains"] }

# 4. Full polyglot OTP, Elixir, Cranelift JIT, and clustered Rust + BEAM grains (default)
# dreamvm = { path = "../dreamvm/crates/dreamvm" }
```

When both Rust `GrainSpec` types and BEAM `dreamvm_grain` / `DreamVm.Grain`
modules run in the `full` profile, they share the same grain directory, cluster
routing, call-chain tracking, and fenced storage.

## Write an async `GrainSpec` in Rust

When `tokio` is active (included in `actors`, `cluster`, and default `full`
profiles), implement `dreamvm::grain::GrainSpec`.

In `#![forbid(unsafe_code)]` Rust, holding `&mut State` across `.await` would be
unsound whenever a reentrant `CallChain` (`A -> B -> A`) or `Interleave` turn
runs while the outer turn is suspended. `GrainCtx<Self>` owns the state cell and
exposes synchronous, borrow-bounded `ctx.state(|s| ...)` and
`ctx.update(|s| ...)` closures, so the Rust compiler guarantees that no state
borrow ever crosses an `.await` point.

```rust,no_run
use std::sync::Arc;
use std::time::Duration;

use dreamvm::codec::{Decode, Encode};
use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::grain::{
    DurabilityMode, FsWalGrainStore, GrainCtx, GrainError, GrainOptions, GrainSpec,
    GrainStorageAdapter, ReentrancyPolicy, ReminderDelivery, ReminderSchedule, RequestId,
    decode_grain_bytes, encode_grain_bytes,
};

#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
struct WalletStateV1 {
    balance_cents: i64,
}

#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
struct WalletState {
    balance_cents: i64,
    audit_log: Vec<String>,
}

#[derive(Clone, Debug, Encode, Decode)]
enum WalletCall {
    Credit(i64),
    Transfer { to: String, cents: i64, statement_due_ms: u64 },
    Balance,
}

struct WalletGrain;

impl GrainSpec for WalletGrain {
    const GRAIN_TYPE: &'static str = "wallet_grain";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Journal)
        .reentrancy(ReentrancyPolicy::CallChain)
        .idle_timeout(Some(Duration::from_secs(300)))
        .schema(2);

    type Key = String;
    type State = WalletState;
    type Call = WalletCall;
    type Reply = i64;
    type Cast = ();

    fn initial_state(_key: &String) -> Self::State {
        WalletState {
            balance_cents: 0,
            audit_log: Vec::new(),
        }
    }

    fn upcast(from_schema: u32, raw_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        match from_schema {
            1 => {
                let v1: WalletStateV1 = decode_grain_bytes(raw_bytes)?;
                encode_grain_bytes(&WalletState {
                    balance_cents: v1.balance_cents,
                    audit_log: vec!["migrated-from-v1".into()],
                })
            }
            _ => Err(GrainError::MissingUpcast {
                from_schema,
                target_schema: Self::OPTIONS.schema,
            }),
        }
    }

    async fn on_reminder(
        reminder: ReminderDelivery,
        ctx: &GrainCtx<Self>,
    ) -> Result<(), GrainError> {
        ctx.update(|s| s.audit_log.push(format!("reminder:{}", reminder.name)));
        Ok(())
    }

    async fn handle_call(req: WalletCall, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
        match req {
            WalletCall::Credit(cents) => Ok(ctx.update(|s| {
                s.balance_cents += cents;
                s.balance_cents
            })),
            WalletCall::Transfer { to, cents, statement_due_ms } => {
                let enough = ctx.update(|s| {
                    if s.balance_cents >= cents {
                        s.balance_cents -= cents;
                        true
                    } else {
                        false
                    }
                });
                if !enough {
                    return Ok(ctx.state(|s| s.balance_cents));
                }

                // `&mut WalletState` was dropped before `.await`.
                // `call_grain` propagates `ctx.chain_id()` and journals its reply.
                let _ = ctx
                    .call_grain::<WalletGrain, _>(&to, WalletCall::Credit(cents))
                    .await?;

                // `effect` runs once when live and replays its recorded result after a crash.
                let receipt_tag: String = ctx.effect(|| Ok(format!("xfer:{to}:{cents}")))?;

                let _rem_id = ctx.schedule_reminder(
                    "monthly_statement",
                    ReminderSchedule::OneShot { due_epoch_ms: statement_due_ms },
                    receipt_tag.as_bytes().to_vec(),
                )?;

                Ok(ctx.update(|s| {
                    s.audit_log.push(receipt_tag);
                    s.balance_cents
                }))
            }
            WalletCall::Balance => Ok(ctx.state(|s| s.balance_cents)),
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store: Arc<dyn GrainStorageAdapter> =
        Arc::new(FsWalGrainStore::open("./var/grain-wal")?);
    let vm = Vm::start(VmConfig::new()).await?;
    let node = vm.node();
    node.register_grain::<WalletGrain>(store)?;

    let alice = node.grain::<WalletGrain>("acct-alice");
    let bal = alice
        .call_with_id(RequestId(1001), WalletCall::Credit(5_000))
        .await?;
    assert_eq!(bal, 5_000);

    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

### Key `GrainCtx` operations

- `ctx.state(|s| ...)` and `ctx.update(|s| ...)`: synchronous closures for
  reading and mutating state safely without holding a borrow across `.await`.
- `ctx.call_grain::<Target, _>(&id, req).await`: calls another grain while
  forwarding the active call chain for deadlock-free `A -> B -> A` reentrancy,
  minting a deterministic `RequestId`, and recording the reply in `Journal`
  mode.
- `ctx.effect(|| -> Result<T, GrainError> { ... })` and `ctx.now_ms()`: execute
  a synchronous external side effect or read epoch milliseconds once during live
  execution and return the logged value verbatim during crash replay.
  If a Rust turn leaves a recorded effect unused, or a committed turn requests
  an unrecorded effect during replay, activation fails with
  `GrainError::Storage(StorageError::CorruptData(..))`.
- `ctx.persist()`: writes an immediate fenced snapshot (`DurabilityMode::Snapshot`),
  or compacts the journal into a fresh snapshot when the current turn commits
  (`DurabilityMode::Journal`).
- `ctx.schedule_reminder(name, schedule, payload)` and
  `ctx.cancel_reminder(reminder_id)`: manage durable timers
  (`ReminderSchedule::OneShot { due_epoch_ms }` or
  `ReminderSchedule::Repeating { next_due_epoch_ms, interval_ms }`).
  Rust journal replay passes the original reminder ID, name, schedule, payload,
  and firing time to the callback. The host retries failed dispatch. After a
  committed delivery, it retries failed storage acknowledgements without
  calling the handler again.
- `ctx.deactivate_on_idle()`: requests clean passivation once the current turn
  commits and no further messages are queued.
- `upcast(from_schema, raw_bytes)` and `upcast_entry(from_schema, entry_bytes)`:
  migrate stored snapshot and pending turn payloads step by step from
  `from_schema` to `from_schema + 1` before replay. Keep older recorded effect
  results and cached replies readable by the new code.
- `const MERGE: Option<MergeFn<Self::State>>`: required when
  `PartitionPolicy::Availability` is selected (`register_grain` rejects missing
  handlers at startup with `GrainError::MissingMergeHandler`).

## Write a Tokio-free `SyncGrainSpec` in Rust

For embedded binaries built without Tokio
(`--no-default-features --features beam-core,grains`), implement `SyncGrainSpec`
and call grains with `SyncGrainRef::call_blocking`:

```rust,no_run
use std::sync::Arc;
use std::time::Duration;

use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::grain::{
    DurabilityMode, GrainError, GrainOptions, InMemoryGrainStore, SyncGrainCtx, SyncGrainSpec,
};

struct CounterGrain;

impl SyncGrainSpec for CounterGrain {
    const GRAIN_TYPE: &'static str = "sync_counter";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

    type Key = u64;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = ();

    fn initial_state(_key: &u64) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|s| {
            *s += delta;
            *s
        }))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    vm.node()
        .register_sync_grain::<CounterGrain>(Arc::new(InMemoryGrainStore::new()))?;

    let counter = vm.node().sync_grain::<CounterGrain>(&42)?;
    let total = counter.call_blocking(10, Duration::from_secs(2))?;
    assert_eq!(total, 10);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

## Write grains in Elixir and Erlang

On BEAM-enabled profiles (`beam-core,grains` and default `full`), Elixir modules
use `DreamVm.Grain` and Erlang modules implement `-behaviour(dreamvm_grain)`.

### Elixir (`use DreamVm.Grain`)

```elixir
defmodule MyApp.LedgerGrain do
  use DreamVm.Grain,
    mode: :single,
    durability: :journal,
    partition: :consistency,
    reentrancy: :call_chain,
    idle_timeout: 300_000,
    schema: 2

  @impl true
  def activate(account_id, :fresh),
    do: {:ok, %{id: account_id, balance: 0, notices: []}}

  def activate(_account_id, {:snapshot, state}),
    do: {:ok, state}

  @impl true
  def handle_call({:deposit, cents}, _from, state) do
    next = %{state | balance: state.balance + cents}
    {:reply, {:ok, next.balance}, next}
  end

  def handle_call({:transfer, recipient_id, cents}, _from, %{balance: bal} = state)
      when bal >= cents do
    # Commit state to the actor cell BEFORE making a reentrant outbound grain call:
    :ok = :dreamvm_grain.put_state(%{state | balance: bal - cents})

    {:ok, _} =
      :dreamvm_grain.call({MyApp.LedgerGrain, recipient_id}, {:deposit, cents}, 5_000)

    receipt =
      :dreamvm_grain.effect(:audit_receipt, fn ->
        "RCPT-#{state.id}-#{recipient_id}-#{cents}"
      end)

    # Reload the latest cell state in case a reentrant CallChain callback mutated it:
    latest = :dreamvm_grain.state()
    :ok = :dreamvm_grain.put_state(%{latest | notices: [receipt | latest.notices]})
    {:reply, {:ok, receipt}}
  end

  def handle_call({:transfer, _recipient_id, _cents}, _from, state),
    do: {:reply, {:error, :insufficient_funds}, state}

  @impl true
  def handle_reminder(%{name: name, payload: payload}, state) do
    {:ok, %{state | notices: ["#{name}:#{payload}" | state.notices]}}
  end

  @impl true
  def upcast(1, v1_map), do: {:ok, Map.put_new(v1_map, :notices, [])}
end
```

### Erlang (`-behaviour(dreamvm_grain)`)

```erlang
-module(counter_grain).
-behaviour(dreamvm_grain).

-export([options/0, activate/2, handle_call/3, handle_cast/2]).

options() ->
    #{mode => single, durability => snapshot, idle_timeout => 60000, schema => 1}.

activate(_Id, fresh) ->
    {ok, 0};
activate(_Id, {snapshot, Count}) ->
    {ok, Count}.

handle_call({add, Delta}, _From, Count) ->
    Next = Count + Delta,
    {reply, Next, Next};
handle_call(get, _From, Count) ->
    {reply, Count, Count}.

handle_cast(passivate_now, Count) ->
    ok = dreamvm_grain:passivate(),
    {noreply, Count}.
```

### `:dreamvm_grain` runtime functions and reentrant state safety

`:dreamvm_grain` (mirrored on `DreamVm.Grain`) provides:

- `register_type(GrainType)` and `register_type(GrainType, Opts)`: register a
  BEAM grain type and its options (defaults `module => GrainType`, overridable
  via `#{module => Mod}`). In Elixir, `use DreamVm.Grain` also generates
  `MyGrain.register_grain/0` and `MyGrain.register_grain/1` on the module.
- `call({GrainType, GrainId}, Request)` and `call({GrainType, GrainId}, Request, TimeoutOrOpts)`:
  invoke a grain by identity (accepting optional `request_id` for deduplication).
- `cast({GrainType, GrainId}, Message)`: send an asynchronous cast, waking the
  grain if cold.
- `state()` and `put_state(NewState)`: read or update the actor-owned state cell
  during a turn.
- `persist()` and `persist(NewState)`: write a fenced snapshot mid-turn.
- `effect(Label, Fun)`: execute `Fun` once when live and replay its recorded
  return value during `journal` crash recovery.
- `schedule_reminder(Name, Schedule, Payload)` and `cancel_reminder(ReminderId)`:
  manage durable timers from inside a grain turn.
- `passivate()`: request cooperative passivation after the current turn commits.
- `drain(TargetNode)`: migrate active local grains smoothly to `TargetNode`
  without dropping queued calls or casts.
- `rewrite(GrainType)`: compact stored old-schema snapshots and journals to the
  current code schema in bounded background batches.
- `info()` and `info(GrainType)`: inspect active counts, activation rates,
  stale-epoch fencing counts, reminder backlogs, and hot grains.

**Avoiding lost updates during reentrant BEAM calls:** under
`reentrancy => none`, only one turn runs at a time, so returning
`{reply, Reply, NewState}` works just like `gen_server`. Under
`reentrancy => call_chain` or `interleave`, a nested reentrant call may update
the grain's state while an outer turn is awaiting an outbound
`:dreamvm_grain.call/3`. Commit pre-call changes with
`:dreamvm_grain.put_state/1`, reload the latest state with
`:dreamvm_grain.state/0` (and return `{reply, Reply}`), or return
`{call_and_continue, Target, Req, Timeout, Tag}` to resume inside
`handle_continue({Tag, OutRes}, LatestState)`. If the state revision changed
while the outer call was suspended and the handler tries to overwrite it with a
stale 3-tuple `{reply, Reply, StaleState}`, DREAM rejects the lost update with
`{error, {reentrant_state_conflict, StartRev, CurrentRev}}` (Elixir
`{:error, {:reentrant_state_conflict, start_rev, current_rev}}`).

### Call BEAM grains from Rust (`call_dynamic_grain` and `cast_dynamic_grain`)

Rust host code and `GrainSpec` handlers can call or cast BEAM-implemented
(`dreamvm_grain` and `DreamVm.Grain`) or dynamically named grains by
`(grain_type, id)` while preserving call-chain propagation and journal replay:

```rust,no_run
use dreamvm::grain::{GrainCtx, GrainError, GrainSpec};
use dreamvm::prelude::Atom;
use dreamvm::process::Node;

async fn call_elixir_ledger(node: &Node) -> Result<(Atom, i64), GrainError> {
    let deposit_req = (Atom::from_static("deposit"), 2_500_i64);
    node.call_dynamic_grain::<String, _, (Atom, i64)>(
        "Elixir.MyApp.LedgerGrain",
        "acct-alice",
        &deposit_req,
    )
    .await
}

async fn call_beam_from_grain<G: GrainSpec>(ctx: &GrainCtx<G>) -> Result<i64, GrainError> {
    ctx.cast_dynamic_grain::<u64, _>("counter_grain", &7, &Atom::from_static("passivate_now"))?;
    ctx.call_dynamic_grain::<u64, _, i64>("counter_grain", &7, &Atom::from_static("get"))
        .await
}
```

## Storage backends, clustering, and live inspection

### Built-in and custom storage adapters

- `InMemoryGrainStore::new()`: in-memory store with fault-injection support for
  unit tests and deterministic simulations.
- `FsWalGrainStore::open(root)` / `FsWalGrainStore::open_with_config(root, FsWalConfig)`:
  built-in persistent filesystem store with checksummed write-ahead logs,
  torn-tail crash recovery, atomic snapshots, and automatic log compaction.
  Share the open adapter with `Arc`. Opening the same directory again returns a
  storage I/O error until the first adapter is dropped. BEAM grain types within
  the same VM share an adapter when their `storage_dir` resolves to the same
  directory. Recovery truncates torn tails, including a final frame with a
  bad checksum. With `fsync_on_write` enabled, the filesystem must support
  syncing directory entries. If a failed append cannot be rolled back, drop
  the adapter and reopen it before writing to that shard.
- Custom `GrainStorageAdapter`: implement `fence_bump_and_load`, `put_snapshot`,
  `append_journal`, reminder persistence, and branch persistence against SQLite,
  PostgreSQL, or FoundationDB while preserving DREAM's epoch-fencing contract.

Run a storage-wide schema rewrite while other writers are stopped. Built-in
store pages use numeric offsets, so inserting keys during a rewrite can shift
positions between pages.

### Multi-node clusters and live migration

In distributed builds (`features = ["actors", "cluster", "grains"]` or `full`),
attach cluster grain routing to each `NamedVm` and pass the configured voter
nodes used for `PartitionPolicy::Consistency` majority quorum:

```rust,no_run
use dreamvm::distribution::NamedVm;
use dreamvm::grain::enable_cluster_grains;
use dreamvm::prelude::NodeName;

async fn wire_cluster_member(
    vm: &NamedVm,
    voters: Vec<NodeName>,
) -> Result<(), dreamvm::grain::GrainError> {
    let _coord = enable_cluster_grains(vm, voters).await?;
    Ok(())
}
```

To move a live resident grain to another node before maintenance without
dropping concurrent calls or casts, call `grain_ref.migrate_to(&target_node).await?`
from Rust or `:dreamvm_grain.drain(target_node)` from BEAM. Recent request
deduplication history travels with the grain so post-move retries remain
idempotent.

### Inspect live grains (`dreamvm top --grains`)

Query grain metrics programmatically via `node.grain_info()` and
`node.grain_host().top_hot_grains(limit)` in Rust or `:dreamvm_grain.info()` in
BEAM, or inspect a live local VM or remote `--node` over Erlang distribution RPC
from the CLI (offline CBOR crashdump files do not carry grain host counters):

```console
dreamvm top --grains
dreamvm top --grains --json --node api@127.0.0.1 --cookie local-dev
```

`--grains` reports registered grain types, active resident and forwarder counts,
total activations and passivations, active durable reminders, stale-epoch and
quorum-lease fencing events, and hot grains ranked by turns, mailbox depth,
reductions, and memory.

## Optional internals: storage layout, fast-lane transfer, and metrics

The details below are implementation mechanics; you do not need them to author
or operate grains.

- **Filesystem storage format (`FsWalGrainStore`):** Uses 64 lock-striped
  shards, `CRC32`-framed append-only WAL segments (`GWAL`), torn-tail startup
  truncation, and a single frame for each snapshot and its journal prune.
  After a snapshot commits, the store compacts the shard when superseded data,
  including pruned journal entries and replaced snapshots, exceeds half the log.
  `InMemoryGrainStore` exposes `MemFaultInjector` hooks for unit tests and deterministic simulations.
- **Reentrancy and fencing primitives:** Reentrant async `GrainCtx::update` and
  BEAM grain state updates (`:dreamvm_grain.put_state/1`) increment an internal
  `state_rev` counter (`SyncGrainCtx::update` mutates guarded state
  synchronously without reentrancy interleaving); outbound `call_grain` calls
  forward `ctx.chain_id()` (`ChainId`) and log `EffectCompletion` entries in
  `Journal` mode; `StaleEpoch` and quorum-lease checks fence superseded
  incarnations.
- **Live migration and metrics:** Live migration streams state behind a
  `HandoffFlushed` FIFO barrier in bounded `<= 64 KiB` frames (compact binary
  fast-lane snapshot frames for eligible pure-data BEAM heaps, falling back to
  portable ETF), carrying `RequestDedupRing` entries with the grain.
  The deduplication capacity limits cached reply entries. Each entry retains
  its full serialized reply, and coalesced retries stay enrolled until their
  primary turn completes or shuts down. `dreamvm top --grains --json` also
  exposes fast-lane vs. ETF restore counters and the in-flight activation count.
- **Activation admission** checks the node's total in-flight arbiter wakes
  against the grain type's configured threshold and the shared node limit.
  Saturated arbiter wakes fail immediately.
