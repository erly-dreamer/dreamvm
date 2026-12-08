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

For the architectural model and when not to use grains, read
[Virtual actors (grains)](../concepts/virtual-actors.md). For every Rust trait
signature, error variant, and storage format detail, see the
[grains Rust SDK contract](../reference/rust-sdk/grains.md).

## Run the checked examples

Run the standalone Rust payment ledger saga example on DREAM's `actors` +
`grains` profile:

```console
cd examples/04-rust-durable-grains
dreamvm run
```

See [`examples/04-rust-durable-grains/`](../../examples/04-rust-durable-grains/README.md)
for Rust grains, [`examples/08-elixir-durable-grains/`](../../examples/08-elixir-durable-grains/README.md)
for Elixir `use DreamVM.Grain`, and
[`examples/11-distributed-cluster-and-grains/`](../../examples/11-distributed-cluster-and-grains/README.md)
for 3-node clustered grains and live migration.

## Enable the `grains` feature

Add `grains` alongside the `dreamvm` profile your binary uses (see
[DREAM features](../features.md) for all four profiles):

```toml
[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors", "grains"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Add `"cluster"` for multi-node quorum leases and live migration, use
`["beam-core", "grains"]` for synchronous Tokio-free Rust and BEAM grains, or
keep the default `full` profile to share one grain directory, cluster ring, and
fenced storage across Rust `GrainSpec`, Elixir `DreamVM.Grain`, and Erlang
`dreamvm_grain` modules.

## Write an async `GrainSpec` in Rust

When Tokio is active (`actors`, `cluster`, or default `full`), implement
`dreamvm::grain::GrainSpec`. Each grain owns its state through `GrainCtx<Self>`:
read state with `ctx.state(|s| ...)` and update it with `ctx.update(|s| ...)`,
for example crediting an account balance in one synchronous closure:

```rust,ignore
WalletCall::Credit(cents) if cents > 0 => Ok(ctx.update(|s| {
    let balance = s.balance_cents.checked_add(cents)?;
    s.balance_cents = balance;
    Some(balance)
})),
```

Keeping state access inside synchronous closures matters as soon as a grain
awaits an outbound call (such as calling another grain):
holding `&mut State` across `.await` would be unsound if a reentrant
`CallChain` (`A -> B -> A`) or `Interleave` turn runs while the outer turn is
suspended. `GrainCtx<Self>` ensures no state borrow ever crosses an `.await`
point:

```rust,no_run
use std::sync::Arc;
use std::time::Duration;

use dreamvm::codec::{Decode, Encode};
use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::grain::storage::{GrainStorageAdapter, decode_grain_bytes, encode_grain_bytes};
use dreamvm::grain::{
    DurabilityMode, FsWalGrainStore, GrainCtx, GrainError, GrainOptions, GrainSpec,
    ReentrancyPolicy, ReminderDelivery, ReminderSchedule, RequestId,
};
use dreamvm::process::NoMessage;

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
    Withdraw {
        withdrawal_id: String,
        cents: i64,
        statement_due_ms: u64,
    },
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
    type Reply = Option<i64>;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> Self::State {
        WalletState {
            balance_cents: 0,
            audit_log: Vec::new(),
        }
    }

    fn upcast_entry(from_schema: u32, entry_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        // Schema 1 journal entries need no rewrite for this wallet.
        match from_schema {
            1 => Ok(entry_bytes.to_vec()),
            _ => Err(GrainError::MissingJournalUpcast {
                from_schema,
                target_schema: Self::OPTIONS.schema,
            }),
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

    async fn handle_call(req: WalletCall, ctx: &GrainCtx<Self>) -> Result<Option<i64>, GrainError> {
        match req {
            // `None` is the explicit reply for a request the wallet declines.
            WalletCall::Credit(cents) if cents > 0 => Ok(ctx.update(|s| {
                let balance = s.balance_cents.checked_add(cents)?;
                s.balance_cents = balance;
                Some(balance)
            })),
            WalletCall::Credit(_) => Ok(None),
            WalletCall::Withdraw { withdrawal_id, cents, statement_due_ms } => {
                // Decline without changing anything.
                if cents <= 0 || ctx.state(|s| s.balance_cents < cents) {
                    return Ok(None);
                }

                // `effect` records its result in the journal once the closure returns
                // and replays that recorded receipt across later recoveries. Pass a
                // deterministic idempotency key so external calls stay safe if a
                // crash happens before the journal write commits.
                let idempotency_key = format!("withdraw:{withdrawal_id}:{cents}");
                let receipt_tag: String =
                    ctx.effect(|| Ok(format!("rcpt:{idempotency_key}"))).await?;

                let schedule = ReminderSchedule::OneShot { due_epoch_ms: statement_due_ms };
                let payload = receipt_tag.as_bytes().to_vec();
                let _rem_id = ctx
                    .schedule_reminder("monthly_statement", schedule, payload)
                    .await?;

                // Change local state last, once every step that can fail has run.
                Ok(Some(ctx.update(|s| {
                    s.balance_cents -= cents;
                    s.audit_log.push(receipt_tag);
                    s.balance_cents
                })))
            }
            WalletCall::Balance => Ok(Some(ctx.state(|s| s.balance_cents))),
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
    assert_eq!(bal, Some(5_000));

    // Overdrawing is declined with an explicit `None` reply.
    let declined = alice
        .call_with_id(
            RequestId(1002),
            WalletCall::Withdraw {
                withdrawal_id: "w-1".into(),
                cents: 9_000,
                statement_due_ms: 0,
            },
        )
        .await?;
    assert_eq!(declined, None);

    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

A turn that returns `Err` is not committed: recovery skips it, the running
grain goes back to the state it had before the turn, and the caller gets the
`GrainError`. A call retried with the same `RequestId` runs again. Only the
grain's own state is put back, so do every step that can fail first and change
local state last, as `Withdraw` does above. (An Erlang or Elixir grain keeps the
error reply for such a retry instead; see
[failed BEAM turns](#failed-beam-turns).)

With `ReentrancyPolicy::CallChain` or `Interleave`, another turn can run while
one waits on an outbound call:

- `ctx.update` is visible to the other turn at once. If the turn that made the
  change then fails, its change is undone only when no other turn has changed
  the state since. Otherwise the newer state, which was built on it, stays.
- In `Journal` mode, turns that overlap are journaled in the order they commit,
  and recovery replays them one after another in that order. To keep that replay
  short, the grain writes a snapshot as soon as no turn is running. After a crash
  before that snapshot, a turn that read another turn's uncommitted change can
  replay to a different state, so use interleaving where the order of turns does
  not change the result.

### Key `GrainCtx` operations

- `ctx.state(|s| ...)` and `ctx.update(|s| ...)`: synchronous closures for
  reading and mutating state safely without holding a borrow across `.await`.
  Using `ctx.state`, `ctx.update`, or `ctx.persist` inside one of these closures
  panics.
- `ctx.call_grain::<Target, _>(&id, req).await`: calls another grain while
  forwarding the active call chain for deadlock-free `A -> B -> A` reentrancy,
  with a `RequestId` unique to the call, and recording the reply or error in
  `Journal` mode. An error from the target, even `StaleEpoch` or
  `MinorityPartition`, is only that call's result; it does not stop the caller.
- `ctx.effect(|| -> Result<T, GrainError> { ... }).await`,
  `ctx.effect_async(|| async { ... }).await`, and `ctx.now_ms().await`: run a
  synchronous or async external side effect or read epoch milliseconds, persist
  the returned value or error in the journal, and replay that recorded outcome
  verbatim across subsequent wakes and crash recoveries. If the process or host crashes before
  the journal write commits, the callback runs again on recovery, so external
  side effects (such as charging a card or issuing a payment) should carry a
  deterministic idempotency key. If a turn diverges from recorded effects
  during replay, activation fails with
  `GrainError::Storage(StorageError::CorruptData(..))`. Run a journaled turn's
  effects and calls one at a time: a second one started while the first runs
  (with `join!`, for example) is refused, because replay could not tell them
  apart. To run work concurrently, do it inside one `effect_async`, whose inner
  effects and calls are part of it. Put a timeout inside the effect as well:
  dropping the effect while its result is being written stops the activation.
  In `Journal` mode, `ctx.persist`, `ctx.schedule_reminder`, and
  `ctx.cancel_reminder` fail inside an effect with `GrainError::NestedInEffect`,
  because replay skips the effect and would lose them. Call them from the
  handler, before or after the effect.
- `ctx.persist().await`: writes an immediate fenced snapshot (`DurabilityMode::Snapshot`),
  or compacts the journal into a fresh snapshot when the current turn commits
  (`DurabilityMode::Journal`). The journaled turn is durable once it commits, so
  a transient compaction error, such as a full disk, does not fail it: the call
  keeps its reply and the next turn to finish writes the snapshot. The same holds
  when the turn is replayed as the grain wakes: the activation still starts. A
  compaction that finds the grain fenced is different: another activation has
  taken over, so this one stops and the call gets `GrainError::StaleEpoch`, even
  though its turn committed. Retry with the same request ID to get the committed
  reply without running the turn again. A turn that fails drops its request.
- `ctx.schedule_reminder(name, schedule, payload).await` and
  `ctx.cancel_reminder(reminder_id).await`: manage durable `OneShot` and `Repeating`
  timers. Journal replay passes the original reminder metadata and firing time,
  and committed deliveries retry storage acknowledgements without re-running
  the handler. Reminders belong to the main copy: a turn running on a branch
  (while its node is cut off) gets `GrainError::MinorityPartition` instead, and
  a reminder due on a cut-off node waits for the majority. Reminders are stored
  whatever the grain's durability. With `DurabilityMode::None` or `Snapshot`,
  each one is acknowledged as soon as its handler succeeds, so a crash right
  after that keeps the acknowledgement and loses the handler's unsaved state
  changes. Await both methods to the end: a write that has started happens even
  if a timeout or `select!` drops it. The turn then fails, and a
  `DurabilityMode::Journal` activation stops so that the next one resumes the
  turn. A turn that runs again, resumed after a crash or retried with the same
  `RequestId`, replaces the reminders it scheduled before instead of adding
  more. A serial journaled turn that resumes gets the result its first
  `cancel_reminder` got. In the other modes, and with `ReentrancyPolicy::CallChain`
  or `Full`, a retry runs from the start and gets `false` for a reminder its
  first run cancelled.
- `ctx.deactivate_on_idle()`: requests clean passivation once the current turn
  ends, whether it commits or fails, and no further messages are queued.
- `upcast(from_schema, raw_bytes)` and `upcast_entry(from_schema, entry_bytes)`:
  migrate stored snapshot and pending turn payloads step by step from
  `from_schema` to `from_schema + 1` before replay.
- `const MERGE: Option<MergeFn<Self::State>>`: required when
  `PartitionPolicy::Availability` is selected (`register_grain` rejects missing
  handlers at startup with `GrainError::MissingMergeHandler`).

`SyncGrainCtx` has the same operations without `.await`, except `effect_async`
and calls to other grains.

A grain that receives requests faster than it handles them holds up to
`max_queued_requests` (8192 by default). It refuses more with
`GrainError::ActivationQueueFull`, which an Erlang or Elixir caller sees as
`{error, activation_queue_full}`. Treat it as a sign to slow down, and retry
after a short delay.

On a VM, each resident Rust grain takes one place in the process table. It shows
up in `erlang:processes/0` with the initial call `dreamvm_grain:GrainType/1` and
counts toward the process limit. Messages sent to that PID are discarded: call
the grain through its reference instead. Killing the process, as with
`exit(Pid, kill)`, stops the grain without saving it. A running `GrainSpec` turn
fails with `GrainError::HandoffFailed`, a running `SyncGrainSpec` turn finishes
first, and waiting or later calls start the grain again.

## Write a synchronous `SyncGrainSpec` in Rust

For synchronous binaries built on `beam-core,grains`, implement `SyncGrainSpec`
and call grains with `SyncGrainRef::call_blocking`:

```rust,no_run
use std::sync::Arc;
use std::time::Duration;

use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::grain::{
    DurabilityMode, GrainError, GrainOptions, InMemoryGrainStore, SyncGrainCtx, SyncGrainSpec,
};
use dreamvm::process::NoMessage;

struct CounterGrain;

impl SyncGrainSpec for CounterGrain {
    const GRAIN_TYPE: &'static str = "sync_counter";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

    type Key = u64;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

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

    let counter = vm.node().sync_grain::<CounterGrain>(&42);
    let total = counter.call_blocking(10, Duration::from_secs(2))?;
    assert_eq!(total, 10);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

## Write grains in Elixir and Erlang

On BEAM-enabled profiles (`beam-core,grains` and default `full`), Elixir modules
use `DreamVM.Grain` and Erlang modules implement `-behaviour(dreamvm_grain)`.

### Elixir (`use DreamVM.Grain`)

Configure `storage_dir` on `use DreamVM.Grain` (or pass it to
`MyApp.LedgerGrain.register_type/1` / `register_grain/1`) so snapshots, journals, and recorded
receipts persist to disk across restarts. Wrap external receipt or payment-ID
calls in `:dreamvm_grain.effect/2` (`DreamVM.Grain.effect/2`): DREAM records
the returned receipt in the journal and replays that recorded value across
subsequent recoveries. Because a crash before the journal write commits causes
recovery to re-invoke the callback, pass a deterministic idempotency key to any
external system:

```elixir
defmodule MyApp.LedgerGrain do
  use DreamVM.Grain,
    mode: :single,
    durability: :journal,
    partition: :consistency,
    reentrancy: :call_chain,
    idle_timeout: 300_000,
    storage_dir: "var/ledger-grains",
    schema: 2

  @impl true
  def activate(account_id, :fresh),
    do: {:ok, %{id: account_id, balance: 0, notices: []}}

  def activate(_account_id, {:snapshot, state}),
    do: {:ok, state}

  @impl true
  def handle_call({:deposit, cents}, _from, state) when cents <= 0,
    do: {:reply, {:error, :invalid_amount}, state}

  def handle_call({:deposit, cents}, _from, state) do
    next = %{state | balance: state.balance + cents}
    {:reply, {:ok, next.balance}, next}
  end

  def handle_call({:withdraw, withdrawal_id, cents}, _from, %{balance: bal} = state)
      when cents > 0 and bal >= cents do
    # Pass a deterministic idempotency key in case a crash occurs before the
    # journal write commits; once committed, recovery replays the recorded receipt.
    idempotency_key = "withdraw-#{state.id}-#{withdrawal_id}"

    receipt =
      :dreamvm_grain.effect(:audit_receipt, fn ->
        "RCPT-#{idempotency_key}-#{cents}"
      end)

    next = %{state | balance: bal - cents, notices: [receipt | state.notices]}
    {:reply, {:ok, receipt}, next}
  end

  def handle_call({:withdraw, _withdrawal_id, _cents}, _from, state),
    do: {:reply, {:error, :declined}, state}

  @impl true
  def handle_reminder(%{name: name, payload: payload}, state) do
    {:ok, %{state | notices: ["#{name}:#{payload}" | state.notices]}}
  end

  @impl true
  def upcast(1, v1_map), do: {:ok, Map.put_new(v1_map, :notices, [])}

  # Schema-1 journal entries use the same payload shape as schema 2, so they
  # carry over unchanged. A real schema change rewrites each stored entry here.
  @impl true
  def upcast_entry(1, entry), do: {:ok, entry}
end
```

### Erlang (`-behaviour(dreamvm_grain)`)

```erlang
-module(counter_grain).
-behaviour(dreamvm_grain).

-export([register/0, activate/2, handle_call/3, handle_cast/2]).

register() ->
    dreamvm_grain:register_type(
        ?MODULE,
        #{mode => single, durability => snapshot, idle_timeout => 60000, schema => 1}
    ).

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

`:dreamvm_grain` (mirrored on `DreamVM.Grain`) provides:

- `register_type(GrainType)` and `register_type(GrainType, Opts)`: register a
  BEAM grain type and its options (defaults `module => GrainType`, overridable
  via `#{module => Mod}`, with optional `storage_dir` for persistent WAL
  storage). Erlang modules pass their options map explicitly to
  `register_type/2`; in Elixir, `use DreamVM.Grain` embeds the module's options
  and generates `MyGrain.register_grain/0` and `MyGrain.register_grain/1`.
  When a module's `__grain_options__/0` callback returns a non-map,
  `register_type` raises `error:{invalid_grain_options, Module, Value}`
  instead of registering the type with empty options. A type name already
  registered as a Rust grain is refused with
  `{error, {invalid_key, Reason}}`.
- `call({GrainType, GrainId}, Request)` and `call({GrainType, GrainId}, Request, TimeoutOrOpts)`:
  invoke a grain by identity (accepting optional `request_id` for deduplication).
  A `handle_call/3` that returns `noreply` or `{noreply, NewState}` answers its
  caller with `ok`; there is no later reply to send.
- `cast({GrainType, GrainId}, Message)`: send an asynchronous cast, waking the
  grain if cold.
- `state()` and `put_state(NewState)`: read or update the actor-owned state cell
  during a turn; `put_state` applies immediately and the updated state persists
  when the turn commits.
- `persist()` and `persist(NewState)`: write a fenced snapshot mid-turn with
  `durability => snapshot`. If that write fails, they return `{error, Reason}`
  and `state()` is unchanged. With `durability => journal` they compact the
  journal into a snapshot when the turn commits. As in Rust, a transient
  compaction error leaves the turn's reply standing and the next turn to finish
  writes the snapshot, while a compaction that finds the grain fenced stops the
  activation and the call returns `{error, {stale_epoch, _, _}}`. Retry with the
  same `request_id` to get the committed reply.
- `effect(Label, Fun)`: run `Fun`, journal its return value, and replay the
  recorded result during `journal` crash recovery (pass a deterministic
  idempotency key for external side effects in case a crash occurs before the
  journal commits). Calls, casts, and other effects made inside `Fun` belong to
  that one effect: they are not journaled on their own, and replay skips them
  with `Fun`. With `durability => journal`, `persist`, `schedule_reminder/3`, and
  `cancel_reminder/1` return `{error, nested_in_effect}` inside `Fun`; call them
  from the callback instead. Recovery replays committed turns without running `Fun`,
  outbound `call/2,3`, `cast/2`, `persist`, or reminder changes again: each
  returns the result the turn recorded, errors included, so a replayed
  `cast/2` or `schedule_reminder/3` returns the outcome it had when it first
  ran. A replayed turn that asks for different
  effects than it recorded, or whose recorded result can no longer be read
  back, fails activation with `{error, {replay_diverged, TurnSeq}}`; from that
  point its effects return `{error, replay_diverged}` and none runs live. A
  turn interrupted before it committed
  replays its recorded effects, runs the rest live, and commits once, or fails
  like any other turn. If a live effect's result, or the turn's commit, cannot
  be journaled, the activation stops before the turn commits, and the next
  activation resumes the turn.
- `schedule_reminder(Name, Schedule, Payload)` and `cancel_reminder(ReminderId)`:
  manage durable timers from inside a grain turn. A turn running on a branch
  (while its node is cut off) gets `{error, minority_partition}` instead, and a
  reminder due there waits until the node is back in the majority. As in Rust,
  a turn that runs again replaces the reminders it scheduled before.
- `passivate()`: request cooperative passivation once the current turn ends,
  whether it commits or fails.
  If the optional `passivate/1` callback returns `{error, Reason}` or raises,
  or the passivation snapshot cannot be written, the grain keeps running with
  its unsaved state and a blocking passivation request returns the error.
  A `passivate/1` callback that calls its own grain gets `{error, calling_self}`,
  as a `gen_server` calling itself would deadlock.
- `passivate(Target, Timeout)`: force-passivate a specific grain `{GrainType, Id}`
  and wait up to `Timeout` milliseconds for the barrier to complete. `Timeout`
  may be a non-negative integer or the atom `infinity`. Returns
  `{ok, {passivated, Epoch}}` on success, `{ok, already_cold}` if no
  activation exists, `{ok, evicted}`, `{ok, {fenced, Reason}}`,
  `{ok, {migrated, Node}}`, or `{error, timeout}` if the barrier does not
  complete in time. A failed hook or lease check returns `{error, Reason}`.
  A timeout ends the caller's wait. A passivation already underway can finish
  later.
- `await_passivation(Target)` and `await_passivation(Target, Timeout)` observe
  the current activation and return when it departs. The default timeout is
  5000 ms. Pass a non-negative integer in milliseconds or `infinity`.
  The result has the same shape as `passivate/2`.
- `drain(TargetNode)`: migrate active local grains to `TargetNode` with their
  queued calls and casts. It returns `{error, timeout}` after 15
  seconds. The moves then go on, and no late answer reaches the caller's mailbox.
  A grain that fails to move ends the drain with `{error, Reason}`; the grains
  moved before it stay on `TargetNode`, so run the drain again for the rest. A
  grain that moved but lost queued mail on the way also ends the drain.
- `rewrite(GrainType)`: compact stored old-schema snapshots and journals to the
  current code schema in bounded batches in the calling process, returning
  `{ok, RewrittenKeys}` once every stored key has been visited. A grain stored
  only as a journal is rewritten through `upcast_entry/2` alone and keeps having
  no snapshot, so `activate/2` is not called. A grain being rewritten starts
  only once its rewrite is done, so `upcast/2` and `upcast_entry/2` must not call
  grains of the type being rewritten. A stored schema newer than the code fails
  with `{error, {newer_schema, Stored, Code}}`. Registering the type again
  during a rewrite fails the rewrite before it converts another grain. On `{error, Reason}`, keys
  rewritten before the error
  stay rewritten and a rerun skips them, so retry once the cause is fixed.
- `info()` and `info(GrainType)`: inspect active counts, activation rates,
  stale-epoch fencing counts, reminder backlogs, and hot grains. Each
  `hot_grains` entry gives `execution_us`, the microseconds the grain's process
  has spent executing; `reductions` is `undefined`, as they are not counted per
  grain.

A process that waits for storage in one of these functions is suspended: it
blocks no scheduler, its mail stays queued, and `exit(Pid, kill)` ends it at once.
Suspending needs one level of nested native calls. Where async Rust functions and
BEAM callbacks already call each other 64 levels deep, such a storage call raises
`error:system_limit` and writes nothing. So does an `effect/2`, `call/2,3` or
`cast/2` whose result the turn would have to journal, before its function runs or
its message is sent. A grain turn that catches the error still fails.

A grain that is killed while its turn is being stored answers the turn's caller at
once with `{error, {handoff_failed, Reason}}`. The turn may or may not have been
stored, so retry such a call with its `request_id`.

With `partition => consistency` or `{consistency, TtlMs}`, a `lease_ttl` option
sets the lease and wins over `TtlMs`. A lease shorter than 30 ms lasts 30 ms.
A node renews its lease in rounds, one at a time. The next round is due a third
of the shortest lease after the last one started, or 500 ms if that is sooner,
but it waits until the running round has a majority or has failed. With slow
peers, rounds are therefore further apart, and a very short lease can run out
between two of them. A majority that answers after the lease it would renew has
run out renews nothing.

**Avoiding lost updates during reentrant BEAM calls:** under
`reentrancy => none`, only one turn runs at a time, so returning
`{reply, Reply, NewState}` works like `gen_server`. Under
`reentrancy => call_chain` or `interleave`, a nested reentrant call may update
the grain's state while an outer turn awaits an outbound
`:dreamvm_grain.call/3`. Commit pre-call changes with
`:dreamvm_grain.put_state/1`, reload the latest state with
`:dreamvm_grain.state/0` (and return `{reply, Reply}`), or return
`{call_and_continue, Target, Req, Timeout, Tag}` to resume inside
`handle_continue({Tag, OutRes}, LatestState)`. A module without
`handle_continue/2` fails the turn with `{error, missing_handle_continue}`
before the outbound call is made. If the state revision changed
while the outer call was suspended and the handler tries to overwrite it with a
stale 3-tuple `{reply, Reply, StaleState}`, DREAM rejects the lost update with
`{error, {reentrant_state_conflict, StartRev, CurrentRev}}`.

#### Failed BEAM turns

A callback that returns `{error, Reason}` or raises fails its turn. The caller
gets `{error, Reason}` (`{error, {callback_exception, Class, Reason}}` for a
raise), and the running grain goes straight back to the state it had before
the turn: changes made with `put_state/1` are dropped, unless `persist/1`
already wrote them to a snapshot or another reentrant turn changed the state
meanwhile. Recovery skips the failed turn, and a call retried with the same
`request_id` gets the same error reply without running again. A call whose
reply or error reply is too large for the grain store fails with
`{error, reply_too_large}`, for the caller and for retries, and its state
changes are dropped. A reply that cannot be stored or sent, such as a fun, also
fails the call and drops the turn's changes; the activation stops, and the next
call starts a new one. A failed reminder occurrence is delivered again.

### Call BEAM grains from Rust (`call_dynamic_grain` and `cast_dynamic_grain`)

Rust host code and `GrainSpec` handlers can call or cast BEAM-implemented
(`dreamvm_grain` and `DreamVM.Grain`) or dynamically named grains by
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
  Share an open adapter with `Arc` (opening the same directory twice returns a
  storage I/O error until the first handle drops; BEAM grain types within one
  VM share an adapter automatically when their `storage_dir` resolves to the
  same directory).
- Custom `GrainStorageAdapter`: implement `fence_bump_and_load`, `put_snapshot`,
  `append_journal`, `replace_snapshot_and_journal`, `current_epoch`, the
  conditional fences `claim_fence`, `fence_bump_and_load_if_rewrite_needed` and
  `fence_bump_and_snapshot_if_epoch`,
  reminder persistence, and branch persistence against SQLite, PostgreSQL, or
  FoundationDB while
  preserving DREAM's epoch-fencing contract. `merge_branches` must be one
  transaction: check the branches are unchanged, write the snapshot, delete the
  branches, and remember their IDs so a later `put_branch` for one of them
  fails. `replace_snapshot_and_journal` must also be one transaction: schema
  rewrite replaces a key's snapshot and its whole retained journal with it, so
  a failure must leave the old records in place.
  `fence_bump_and_load_if_rewrite_needed` must not fence a grain that needs no
  rewrite, `ack_or_advance_reminder` must change nothing unless the stored
  deadline is the one being acknowledged, and `cancel_reminder` must delete the
  reminder and append the receipt it is given in one transaction; the
  [adapter contract](../reference/rust-sdk/grains.md#storage-adapter-contract-grainstorageadapter)
  gives each method's rules. `store_id` names the stored
  records: create a random 128-bit ID (a UUID, for example) once, when the
  adapter first initializes its database, keep it there, and return it as
  `StoreId::Shared(id)` from then on, so every node that reaches the same
  database reports the same ID.

Run a storage-wide schema rewrite while other writers are stopped, because
built-in store pagination uses numeric offsets.

### Multi-node clusters and live migration

In distributed builds (`features = ["actors", "cluster", "grains"]` or `full`),
attach cluster grain routing to each `NamedVm` and pass the voter nodes used
for `PartitionPolicy::Consistency` majority quorum. Register a durable grain
type with one store shared by every node that can host it: a grain may run on
any of those nodes over its lifetime, and each activation reads the store of
the node it starts on. With a store per node, a grain that passivates, moves,
or fails over on one node and later activates on another reads the older state
in that other node's store.

Nodes check this as they exchange lease heartbeats: every node sends one to
each connected cluster member, naming the store of every durable grain type it
hosts, and voters answer with their own. Once a node learns that a peer hosts
one of its durable types with a different store, it refuses to activate grains
of that type, and to move one of them in or out, with
`GrainError::StoreMismatch { grain_type, node }` (`{error, {store_mismatch,
GrainType, Node}}` for Erlang and Elixir code). The refusal lasts until that
peer reports the same store, even after the peer disconnects, since it may have
written state this node's store lacks. Grains already running keep serving. A
type with `durability: none` keeps no state to compare.

```rust,no_run
use dreamvm::distribution::NamedVm;
use dreamvm::prelude::NodeName;

async fn wire_cluster_member(
    vm: &NamedVm,
    voters: Vec<NodeName>,
) -> Result<(), dreamvm::grain::GrainError> {
    let _coord = vm.enable_cluster_grains(voters).await?;
    Ok(())
}
```

To move a live resident grain to another node before maintenance, along with its
waiting calls and casts, call `grain_ref.migrate_to(&target_node).await?`
from Rust or `:dreamvm_grain.drain(target_node)` from BEAM. Recent request
deduplication history travels with the grain so post-move retries remain
idempotent.

The grain runs the mail that reached it on its old node first, in order, and
then the mail of callers on its new node. If the grain stops on its new node
before it has all of that mail, its next activation there gets the rest in the
same order.

While a grain moves, each node has up to two queues for it: the grain's own, and
one for requests that arrive while the grain is closed to callers. Each holds at
most `max_queued_requests` requests. A request that finds its queue full fails
with `GrainError::ActivationQueueFull` (`{error, activation_queue_full}`). Once
the grain opens, it takes the requests of the second queue even if its own is
full. Mail from the old node waits up to 30 seconds for room in the grain's
queue.

A move completes only after the grain has restored its state and started on
the target node, which for a Rust grain includes `on_activate`. A start that
takes more than five seconds fails the move, so keep `on_activate` short on
grains you migrate. What a failed move leaves behind:

- **A grain that fails early in the move** resumes on its old node with its
  state and its waiting mail, and its stored epoch is unchanged. A BEAM grain
  does so in a new process, which runs `activate/2` with the state it had.
- **A durable grain that fails late in the move** has its state stored. It
  starts again from there, the waiting casts run first, and the calls that were
  waiting get the error.
- **A grain that does not pause for the move within five seconds**, because a
  turn takes longer, fails the move. A Rust grain keeps running. A BEAM grain
  stops: its pending work gets the error, and it starts again from storage on
  the next call, so one with `durability => none` loses its state.
- **If mail is lost after the grain moved**, or the target node does not
  confirm that it has all of it, the move returns an error that names the node
  the grain now runs on. Calls that were lost get the error too.
- **If the target node stops answering** before it says whether it has the
  grain, the grain may be running there. The old node then neither resumes it
  nor sends its waiting casts again, so nothing runs twice, but a cast can be
  lost. The waiting calls get the error.
- **If the old node goes away** while the grain starts on the target node, the
  target cancels the start. A durable grain starts again from its stored state
  on its next call; one without durability loses its state.
- **If the old node goes away** after the grain started on the target node, the
  target opens the grain to its callers by itself: a durable grain if no later
  activation has taken its stored epoch, and one without durability once
  the old node has left the cluster.

A passivation request that finds the grain moving gets the error of a failed
move, unless a Rust grain resumes: it then runs the request.

See
[examples/11-distributed-cluster-and-grains](../../examples/11-distributed-cluster-and-grains/README.md)
for a runnable 3-node cluster demonstrating quorum leases, live migration, and
partition-branch reconciliation.

#### Availability grains across a network split

`PartitionPolicy::Availability` is experimental. Keep the default
`PartitionPolicy::Consistency` unless a grain must keep accepting writes on a
cut-off node and its `MERGE` can combine the copies; see
[known limitations](../reference/known-limitations.md#durable-grains).

A grain with `PartitionPolicy::Availability` keeps serving on a node that has
lost the majority: that node records its turns in a side copy, a branch, which
is saved in the grain store after every turn. As soon as the node is back in
the majority, it stops sending work to the branch and its next call or cast
goes to the grain's main copy, so callers there never see the branch's partial
state. Calls and casts the branch accepted before the heal still run once, on
the branch. A branch cannot be moved with `migrate_to`, and draining a node
leaves its branches in the store.

A branch starts from the stored branch, or from `initial_state`
(`activate(Id, fresh)` for an Erlang or Elixir grain), so `MERGE` and
`merge/3` see only what happened while the node was cut off. If the cut-off
node was running the grain's main copy, that copy keeps its own state aside
while the branch serves, so calls on the cut-off node see only the branch's
state. The main copy resumes its own state after the heal, and passivating it
while cut off saves the main copy, not the branch. Reminders belong to the main
copy: an Erlang or Elixir branch turn that schedules or cancels one gets
`{error, minority_partition}`. If the node changes sides while a reentrant
Erlang or Elixir turn waits on an outbound call, a call that arrives meanwhile
fails with `{error, minority_partition}` rather than running on the other side
of the split.

If saving a Rust grain's branch turn fails, the call fails with the storage
error and its reply is not kept for a retry with the same request id. The
turn's update is dropped: the next branch turn starts again from the stored
branch. A branch activation also stops, so calls already queued behind the
failed turn fail instead of building on it, while a retry sent after the
failure, even at once, reaches a fresh activation that starts from the stored
branch.

After the heal, each stored branch is folded into the grain's main copy with
`MERGE` (`merge/3` for an Erlang or Elixir grain). Rust, Erlang, and Elixir
grains follow one rule: branches merge when the main copy next activates,
automatically after a heal, and on demand with `reconcile_branches`.

- **When the main copy activates.** It recovers its own state and runs
  `on_activate` (`activate/2`) first, then folds in each stored branch, saves
  the merged state (`Snapshot` and `Journal`), and deletes the merged branches
  in one storage operation, all before it runs a turn, so its first call
  already sees every branch. If the activation fails, including a failing
  `on_activate` or `MERGE`, it fails with that error and the branches stay
  stored for the next activation, so no turn runs on a state that is missing a
  branch and no branch is lost.
- **After a heal.** Once a node with cluster routing
  (`NamedVm::enable_cluster_grains`) that wrote branches is back in the majority, it
  sends a merge for each of those grains, a few at a time, to its main copy,
  wherever that copy runs, so a main copy that stayed active through the split
  converges without waiting to activate again. A main copy that is not running is left
  alone: it merges the branches when it next activates, so a heal never starts
  a burst of activations. If the merge fails, the branches stay stored for the
  main copy's next activation.
- **On demand.** Call `node.grain_host().reconcile_branches(&key).await` (or
  `reconcile_branches_blocking`) from any node to merge now. Like a call, the
  request goes to the main copy wherever it runs, following it if it moves to
  another node, and activates it there if it is not running anywhere, so it
  never starts a second copy that would fence the running one. A request that
  activates the main copy returns once that activation has finished, or with
  the error it failed with. It returns the number of branches this request
  merged, which is `0` when an activation or a heal merged them first.

A merge into a running main copy runs between its turns, like a call: turns
that started before it finish first, including an Erlang or Elixir turn that
waits on an outbound call, and calls that arrive after the merge starts wait
for it, so they see the merged state. The merge keeps updates the main copy
has made but not yet saved. If `MERGE` (or `merge/3`) fails, the request gets
the error, the main copy keeps its state, and the branches stay stored. A
crash or a retried reconciliation never merges a branch twice. A branch write
that lands while a merge runs makes it start over, so the write is merged
rather than deleted. A branch turn that commits after its branch was merged
fails with `StorageError::BranchSealed` instead of recreating the branch. With
`DurabilityMode::None` the merged state lives only in that activation, as any
`None` grain's state does.

`reconcile_sync_branches` merges into a `SyncGrainSpec` grain without Tokio. A
synchronous call cannot reach another node, so on a host with cluster routing
it merges only into a main copy running on the calling node and otherwise
returns `ReconcileRefused(ReconcileRefusal::MainCopyNotLocal)`; use
`reconcile_branches` there. Any reconciliation called from inside one of the
same grain's turns returns `ReconcileRefused(ReconcileRefusal::OwnTurn)`, since
the merge would wait on that turn.

### Inspect live grains (`dreamvm top --grains`)

Query grain metrics programmatically via `node.grain_info()` and
`node.grain_host().top_hot_grains(limit)` in Rust or `:dreamvm_grain.info()` in
BEAM, or inspect a running node over Erlang distribution RPC from the CLI
(offline CBOR crashdump files do not carry grain host counters):

```console
dreamvm top --grains --node my_app@127.0.0.1 --cookie local-dev
dreamvm top --grains --json --node my_app@127.0.0.1 --cookie local-dev
```

Running `dreamvm top --grains` without `--node` boots an ephemeral local VM
instead of attaching to an existing daemon. `--grains` reports registered grain
types, active resident and forwarder counts, total activations and
passivations, active durable reminders, stale-epoch and quorum-lease fencing
events, and hot grains ranked by turns, mailbox depth, memory, and execution
time (Rust grains report turns only; the other three are measured for BEAM
grains).
For storage layout, fast-lane transfer frames, and admission internals, see the
[grains Rust SDK contract](../reference/rust-sdk/grains.md).
