# Virtual actors (`dreamvm::grain`) reference

**Stability: experimental.** Trait signatures, option knobs, and storage wire
records may change before 1.0.

`dreamvm::grain` (gated on the `grains` Cargo feature, enabled by default in
`full`) provides identity-addressed virtual actors with lazy activation,
monotonic `GrainEpoch` storage fencing, `RequestId` deduplication, deterministic
`DurabilityMode::Journal` replay, durable `ReminderId` timers, schema evolution,
and multi-node cluster arbitration.

For task-oriented walkthroughs in Rust, Elixir, and Erlang, read the
[durable grains guide](../../guides/durable-grains.md). For architectural
rationale and workload selection, see
[Virtual actors (grains)](../../concepts/virtual-actors.md).

## Feature gates and availability

| Cargo feature combination | Exposed `dreamvm::grain` surface |
| --- | --- |
| `grains` (including synchronous `--no-default-features --features beam-core,grains`) | `ActivationMode`, `DurabilityMode`, `FsWalConfig`, `FsWalGrainStore`, `GrainCodec`, `GrainEpoch`, `GrainError`, `GrainHost`, `GrainHostInfo`, `GrainId`, `GrainKey`, `GrainOptions`, `HotGrainSnapshot`, `InMemoryGrainStore`, `JournalFilter`, `MergeFn`, `Node::evict_and_purge_grain_blocking`, `Node::passivate_grain_barrier_blocking`, `Node::await_grain_passivation`, `Node::sweep_idle_grains_now`, `PassivationOutcome`, `SweepOutcome`, `PartitionPolicy`, `ReconcileRefusal`, `ReentrancyPolicy`, `ReminderDelivery`, `ReminderId`, `ReminderSchedule`, `RequestId`, `StorageError`, `SyncGrainCtx`, `SyncGrainRef`, `SyncGrainSpec`; custom storage SPI and fault-injection types live under `dreamvm::grain::storage` (`GrainStorageAdapter`, `StoreId`, `StaleEpoch`, `LoadedGrainRecord`, `RewriteLoadOutcome`, `ListKeysPage`, `SnapshotRecord`, `SnapshotPayloadKind`, `JournalRecord`, `JournalTurnKind`, `ReminderRecord`, `BranchId`, `BranchMeta`, `BranchRecord`, `ChainId`, `DedupEntry`, `DedupKey`, `MemFaultInjector`, `FaultAction`, `FaultOp`, `encode_grain_bytes`, `decode_grain_bytes`) |
| `grains` + `tokio` (included in `actors,grains` and `full`) | Adds async `GrainSpec`, `GrainCtx`, `GrainRef`, `GrainCall`, `Node::register_grain`, `Node::register_grain_in_memory`, `Node::grain`, `Node::call_dynamic_grain`, `Node::call_dynamic_grain_blocking`, `Node::cast_dynamic_grain`, `Node::passivate_grain_barrier`, `Node::sweep_idle_grains_now_async`, `GrainRef::call`, `GrainCtx::call_dynamic_grain`, `GrainCtx::cast_dynamic_grain`, `GrainHost::call_dynamic_grain`, `GrainHost::call_dynamic_grain_blocking`, `GrainHost::call_dynamic_grain_with_id`, `GrainHost::cast_dynamic_grain`, `GrainHost::reconcile_branches`, `GrainHost::reconcile_branches_blocking` |
| `grains` + `cluster` + `tokio` (included in `actors,cluster,grains` and `full`) | Adds `NamedVm::enable_cluster_grains`, `GrainRef::migrate_to`, `GrainRef::migrate_to_blocking`, `ClusterGrainCoordinator`, `ClusterGrainResidence` |

## Identity, tokens, and codec traits

### `GrainKey` and `GrainId`

`GrainKey` pairs a validated `grain_type: Atom` (`<= 255` Unicode characters,
OTP's atom cap) with raw instance key bytes (`grain_id: Box<[u8]>`):

- `GrainKey::new(grain_type: Atom, grain_id: impl Into<Box<[u8]>>) -> Self`
- `GrainKey::from_type_str(grain_type: &str, grain_id: impl AsRef<[u8]>) -> Result<Self, AtomError>`
- `GrainKey::from_static(grain_type: &'static str, grain_id: impl AsRef<[u8]>) -> Self`
- `GrainKey::stable_hash(&self) -> u64` and `shard_index(&self, shard_count: usize) -> usize`

`GrainId` maps typed Rust keys onto canonical `GrainKey` bytes while providing
ergonomic borrowed lookups via its GAT `type Ref<'a>: ?Sized`:

| `G::Key` implementation | Borrowed lookup `&<G::Key as GrainId>::Ref<'_>` | Byte encoding |
| --- | --- | --- |
| `String` | `&str` (accepts `"acct-1"` and `&String`) | UTF-8 bytes |
| `Vec<u8>` | `&[u8]` | Raw byte slice |
| `u32`, `i32`, `u64`, `i64`, `u128`, `i128` | `&u32`, `&i32`, `&u64`, `&i64`, `&u128`, `&i128` | Big-endian fixed-width bytes |

Custom key types implement `GrainId` by defining `Ref<'a>`, `from_lookup`,
`as_lookup`, `encode_grain_id`, and `decode_grain_id` (returning
`Err(GrainError::InvalidKey(_))` on malformed bytes).

### `GrainCodec` and ETF byte helpers

`GrainCodec` is automatically implemented for every `Send + 'static` type that
implements `dreamvm::codec::Encode` and `for<'de> dreamvm::codec::Decode<'de>`
(including types deriving `#[derive(Encode, Decode)]`).

- `dreamvm::grain::storage::encode_grain_bytes<T: Encode>(value: &T) -> Result<Vec<u8>, GrainError>`:
  encodes `value` as canonical ETF v131 bytes (`131` prefix).
- `dreamvm::grain::storage::decode_grain_bytes<T: for<'de> Decode<'de>>(bytes: &[u8]) -> Result<T, GrainError>`:
  decodes canonical ETF v131 bytes into `T` (useful inside `upcast` and
  `upcast_entry`), returning `Err(GrainError::CorruptSnapshot(_))` on malformed
  or mismatched payloads.

### `JsonState<T>`

`dreamvm::grain::JsonState<T>` (re-export of `dreamvm::codec::Json<T>`, `features = ["serde"]`)
wraps `T` in a newtype that serializes/deserializes as JSON text via serde.
A `GrainSpec` or `SyncGrainSpec` with `type State = JsonState<MyState>` stores
and restores its state as JSON.

### `GrainInitContext`

`GrainInitContext<'a>` is passed to `GrainSpec::initial_state_with` and
`SyncGrainSpec::initial_state_with` when a grain activates for the first time
(or loads with no stored state). It carries:

- `config::<C>() -> Option<&C>`: the typed config value passed to
  `register_grain_with` or `register_sync_grain_with`, downcast to `C`.
- `extension::<T>() -> Option<Arc<T>>`: a VM extension from the shared
  `Arc<VmExtensions>`.

### `PassivationOutcome` and `SweepOutcome`

`PassivationOutcome` describes the result of a passivation barrier:

| Variant | Meaning |
|---|---|
| `Passivated { epoch }` | Clean passivation at the given epoch. |
| `AlreadyCold` | No activation existed. |
| `Fenced(GrainError)` | Activation was fenced (zombie kill, lease expiry). |
| `Migrated { epoch, destination }` | Activation migrated to another node. |
| `Evicted { epoch }` | Activation was evicted without passivation. |
| `Shutdown` | The grain host shut down. |

`SweepOutcome` summarizes an idle grain sweep:

- `passivated: usize`: grains that passivated successfully.
- `already_cold: usize`: grains that were already cold.
- `timed_out: usize`: grains that could not complete before the deadline.
- `failed: Vec<(GrainKey, GrainError)>`: grains that failed to passivate.

### Monotonic and causal tokens

- `GrainEpoch(pub u64)`: monotonic incarnation epoch (`GrainEpoch::ZERO` is
  strictly below every live activation epoch `>= 1`). Volatile grains pack
  `GrainEpoch::volatile(ring_view_epoch, arbiter_seq)`; durable grains mint
  epochs via `GrainStorageAdapter::fence_bump_and_load`.
- `ChainId(pub u128)`: causal call-tree token propagated across `ctx.grain`
  to admit `ReentrancyPolicy::CallChain` cycles while queueing unrelated callers.
- `RequestId(pub u128)`: caller-supplied or host-minted idempotency token for
  in-flight coalescing and post-commit duplicate suppression.
- `ReminderId(pub u128)`: unique durable timer identifier.
- `BranchId(pub u128)`: unique minority-partition branch identifier under
  `PartitionPolicy::Availability`.

## `GrainOptions` and policy enums

### Defaults (`GrainOptions::single()`)

| Field | Type | Default |
| --- | --- | --- |
| `activation` | `ActivationMode` | `ActivationMode::Single { max_concurrent_activations: 256 }` |
| `durability` | `DurabilityMode` | `DurabilityMode::None` |
| `journal_filter` | `JournalFilter` | `JournalFilter::All` |
| `partition` | `PartitionPolicy` | `PartitionPolicy::Consistency { lease_ttl: Duration::from_secs(5) }` |
| `reentrancy` | `ReentrancyPolicy` | `ReentrancyPolicy::None` |
| `idle_timeout` | `Option<Duration>` | `None` (stays resident until explicit `deactivate_on_idle` or `passivate_grain_blocking`) |
| `drain_window` | `Duration` | `Duration::from_secs(2)` |
| `schema` | `u32` | `1` |
| `dedup_capacity` | `usize` | `256` |
| `max_journal_entries_before_snapshot` | `usize` | `512` (auto-compacts `DurabilityMode::Journal` logs after this many turns since the last snapshot; `0` disables auto-compaction) |
| `max_queued_requests` | `usize` | `8192` (calls, casts, and reminders one activation holds before it refuses more) |

### `const` builder methods on `GrainOptions`

- `GrainOptions::single()` and `GrainOptions::stateless_worker(max_local_workers: u32)`
- `.durability(DurabilityMode::{None, Snapshot, Journal})`
- `.journal_filter(JournalFilter::{All, CallsAndRemindersOnly})`
- `.partition(PartitionPolicy::{Consistency { lease_ttl }, Availability})`:
  `Consistency` is the default and the recommended policy. `Availability` is
  experimental; see
  [known limitations](../known-limitations.md#durable-grains). A `lease_ttl`
  below 30 ms lasts 30 ms.
- `.reentrancy(ReentrancyPolicy::{None, CallChain, Interleave})`
- `.idle_timeout(Option<Duration>)`
- `.drain_window(Duration)`
- `.schema(u32)`
- `.dedup_capacity(usize)`
- `.max_journal_entries_before_snapshot(usize)`
- `.max_queued_requests(usize)`: a full activation refuses a call or cast with
  `GrainError::ActivationQueueFull`, and the reminder it refuses is retried.
  Passivation, eviction, moves, and branch merges are never refused. A Rust
  grain counts the requests that wait or run, including a nested call back into
  it; an Erlang or Elixir grain (`max_queued_requests => N`) counts those that
  wait. While an Erlang or Elixir grain starts, the same limit applies to the
  casts Rust code sends it; an accepted cast is lost if the grain then fails to
  start.
- `.max_concurrent_activations(u32)`: how many grains of an
  `ActivationMode::Single` type may wake at once on a node

## Asynchronous SDK (`GrainSpec`, `GrainCtx`, `GrainRef`)

Available when `features = ["grains", "tokio"]` are active.

### `GrainSpec`

- `const GRAIN_TYPE: &'static str`: unique atom-compatible type name (`<= 255`
  UTF-8 bytes).
- `const OPTIONS: GrainOptions` and `fn options() -> GrainOptions`: static or
  dynamic configuration.
- Associated types: `Key: GrainId`, `State: GrainCodec`, `Call: GrainCodec`,
  `Reply: GrainCodec`, `Cast: GrainCodec`.
- `fn initial_state(key: &Self::Key) -> Self::State`: constructs initial state
  when no snapshot exists in storage.
- `fn handle_call<'ctx>(req: Self::Call, ctx: &'ctx GrainCtx<Self>) -> impl Future<Output = Result<Self::Reply, GrainError>> + Send + use<'ctx, Self>`:
  handles one request turn.
- `fn handle_cast<'ctx>(msg: Self::Cast, ctx: &'ctx GrainCtx<Self>) -> impl Future<Output = Result<(), GrainError>> + Send + use<'ctx, Self>`:
  optional fire-and-forget cast handler (defaults to `Ok(())`).
- `fn on_activate<'ctx>(ctx: &'ctx GrainCtx<Self>, restored: bool) -> impl Future<Output = Result<(), GrainError>> + Send + use<'ctx, Self>`:
  invoked after snapshot restore and trailing journal replay finish (`restored`
  is `true` when hydrated from a snapshot or journal). Returning `Err` aborts
  activation.
- `fn on_passivate<'ctx>(ctx: &'ctx GrainCtx<Self>) -> impl Future<Output = Result<(), GrainError>> + Send + use<'ctx, Self>`:
  invoked immediately before clean passivation or live migration freeze. Skipped
  when a zombie incarnation is evicted due to `StaleEpoch`, `MinorityPartition`,
  or `LeaseExpired`. During passivation, if it returns `Err` or the passivation
  snapshot cannot be written, the grain keeps running with its unsaved state
  and a blocking passivation request returns the error; only an activation
  whose own write was fenced stops. During a live migration freeze, an error
  fails the move and stops the activation.
- `fn on_reminder<'ctx>(reminder: ReminderDelivery, ctx: &'ctx GrainCtx<Self>) -> impl Future<Output = Result<(), GrainError>> + Send + use<'ctx, Self>`:
  invoked when a durable `ReminderId` fires. Returning `Err` leaves the reminder
  unacknowledged for retry.
- `fn upcast(from_schema: u32, raw_bytes: &[u8]) -> Result<Vec<u8>, GrainError>`:
  migrates a stored snapshot payload from `from_schema` to `from_schema + 1`
  (defaults to `Err(GrainError::MissingUpcast { .. })`).
- `fn upcast_entry(from_schema: u32, entry_bytes: &[u8]) -> Result<Vec<u8>, GrainError>`:
  migrates a stored journal entry payload from `from_schema` to `from_schema + 1`
  (defaults to `Err(GrainError::MissingJournalUpcast { .. })`).
- `const MERGE: Option<MergeFn<Self::State>> = None` and
  `fn merge_fn() -> Option<MergeFn<Self::State>>`: reconciliation callback
  `fn(&mut State, State, &BranchMeta) -> Result<(), GrainError>` required when
  `PartitionPolicy::Availability` is configured.

### `GrainCtx<G>` methods

- `key(&self) -> &GrainKey` and `id(&self) -> &G::Key`
- `epoch(&self) -> GrainEpoch` and `chain_id(&self) -> ChainId`
- `state_rev(&self) -> u64` and `is_replaying(&self) -> bool`
- `state<R>(&self, f: impl FnOnce(&G::State) -> R) -> R`: synchronous shared
  borrow of actor state.
- `update<R>(&self, f: impl FnOnce(&mut G::State) -> R) -> R`: synchronous
  mutable borrow of actor state; increments `state_rev`. Other turns see the
  change at once. If the turn fails, the state from before it is put back, unless
  another turn changed the state since. `state` and `update` panic when called
  inside a `state` or `update` closure of the same grain.
- `ctx.grain::<Target>(&id)` borrows a `ScopedGrainRef` for the turn. Its
  `call(req).await` propagates the causal chain and the remaining time on the
  incoming call. Use `call_with_timeout(req, timeout)` to tighten that bound
  or `call_with_id(id, req)` to supply a stable deduplication ID. Journal mode
  records call results and cast submission outcomes for replay.
- `call_dynamic_grain<K: GrainId, Req: GrainCodec, Resp: GrainCodec>(&self, grain_type: &str, id: &K::Ref<'_>, req: &Req) -> Result<Resp, GrainError>` (`async`):
  invokes a dynamically-typed or BEAM-implemented (`dreamvm_grain` /
  `DreamVM.Grain`) grain by `(grain_type, id)`, propagating `chain_id`,
  `ReentrancyPolicy::CallChain` suspension, a `RequestId` unique to the call,
  and `EffectCompletion` journal replay of the reply or error.
- `cast_dynamic_grain<K: GrainId, Msg: GrainCodec>(&self, grain_type: &str, id: &K::Ref<'_>, msg: &Msg) -> Result<(), GrainError>`:
  sends a fire-and-forget cast to a dynamically-typed or BEAM-implemented grain
  while propagating `chain_id`.
- `effect<T: GrainCodec, F: FnOnce() -> Result<T, GrainError> + Send>(&self, op_fn: F) -> Result<T, GrainError>` (`async`):
  executes `op_fn` once when live, logs its value or error as an
  `EffectCompletion` in `Journal` mode, and returns the logged outcome without
  re-running `op_fn` during crash replay. In `Journal` mode a live effect first
  checks that the activation still owns the grain; `op_fn` still runs before its
  outcome is journaled, so its work can happen even when the journal write then
  fails. If that write fails without saying whether it was stored (an `Io` error,
  for example), the turn cannot run another effect, call another grain, commit,
  or abort: the call fails, the activation stops, and the next activation resumes
  the turn from the journal. A journaled turn runs one effect or call at a time
  and refuses one started while another runs.
- `effect_async<T, F, Fut>(&self, op_fn: F) -> Result<T, GrainError>` (`async`,
  with `F: FnOnce() -> Fut + Send` and
  `Fut: Future<Output = Result<T, GrainError>> + Send`): `effect` for an async
  operation. Effects and calls the operation makes on the same context are part
  of it: they are not recorded on their own and may run concurrently. Dropping
  the future while the operation runs cancels the effect; dropping it while its
  result is being written stops the activation. In `Journal` mode, `persist`,
  `schedule_reminder`, and `cancel_reminder` return `GrainError::NestedInEffect`
  inside `effect` and `effect_async`.
- `now_ms(&self) -> Result<u64, GrainError>` (`async`): reads epoch milliseconds via
  `self.effect(...)` so crash replay observes the original timestamp.
- `persist(&self) -> Result<(), GrainError>` (`async`): does nothing in
  `DurabilityMode::None`, writes an immediate fenced snapshot in
  `DurabilityMode::Snapshot`, or logs an effect step and schedules snapshot +
  WAL compaction at turn commit in `DurabilityMode::Journal` (preventing
  double-application if a crash occurs mid-turn after `persist()`). In a branch
  turn it writes the state to the branch instead.
- `schedule_reminder(&self, name: impl Into<String>, schedule: ReminderSchedule, payload: Vec<u8>) -> Result<ReminderId, GrainError>` (`async`):
  persists and arms a durable reminder as one journaled effect.
- `cancel_reminder(&self, id: ReminderId) -> Result<bool, GrainError>` (`async`): cancels
  a scheduled reminder as one journaled effect. Dropping either future after its
  write has started fails the turn and, in `DurabilityMode::Journal`, stops the
  activation. A turn that is resumed, or retried with the same `RequestId`,
  schedules the same `ReminderId`s again, so it leaves one of each. A serial
  journaled turn that is resumed gets the result its first cancellation got; any
  other retried turn gets `false` for a reminder its first run cancelled.
  Reminders belong to the main
  copy, so in a branch turn both return `GrainError::MinorityPartition`, and a
  reminder due on a cut-off node is delivered once it is back in the majority.
  Storage I/O of every method here runs off the Tokio worker that polls the grain
  when the adapter's `is_blocking_io` is `true`.
- `deactivate_on_idle(&self)`: marks the activation for cooperative passivation
  once the current turn ends, whether it commits or fails, and no messages
  remain queued.

### `GrainRef<G>` and `GrainCall<G>`

`GrainCall<G>` is implemented automatically for `G::Call` (`Reply = G::Reply`)
and may also be implemented for individual request structs to project typed
per-message replies.

- `key(&self) -> &GrainKey`
- `call<Req: GrainCall<G>>(&self, req: Req, timeout: Duration) -> Result<Req::Reply, GrainError>` (`async`)
- `call_with_id<Req: GrainCall<G>>(&self, req_id: RequestId, req: Req) -> Result<Req::Reply, GrainError>` (`async`)
- `call_blocking<Req: GrainCall<G>>(&self, req: Req, timeout: Duration) -> Result<Req::Reply, GrainError>`
- `call_blocking_with_id<Req: GrainCall<G>>(&self, req_id: RequestId, req: Req, timeout: Duration) -> Result<Req::Reply, GrainError>`
  (both wait on the calling thread; when that thread is the only one driving the
  runtime the grain runs on, such as a current-thread Tokio runtime, the grain
  cannot run meanwhile and the call fails after `timeout`, so async code on
  that runtime uses `call`)
- `cast(&self, msg: G::Cast) -> Result<(), GrainError>`
- `passivate(timeout).await` and `passivate_blocking(timeout)` wait for clean
  passivation on this host. `evict_without_passivate(timeout)` discards the
  activation without saving. `purge_persistent(timeout)` also removes the
  stored snapshot, journal, branches, and reminders.
- `migrate_to(&self, target_node: &NodeName) -> Result<ClusterGrainResidence, GrainError>` (`async`, `feature = "cluster"`, and blocking sibling `migrate_to_blocking(&self, target_node: &NodeName, timeout: Duration)`):
  preflights the target node before freezing the source (so a target that
  refuses the grain leaves it running), then transfers state,
  `RequestDedupRing` entries, and active reminders to `target_node` at a higher
  epoch in chunks carrying at most `MAX_TELEPORT_CHUNK_BYTES` (64 KiB) of state
  data each (using compact fast-lane binary snapshots for eligible pure-data
  BEAM heaps and portable ETF otherwise). A durable grain's storage epoch moves
  only once the target has the whole state. After the target confirms that the
  grain started, the source cancels its reminder timers, forwards the mail that
  arrived meanwhile, in order, and keeps a `GrainMoved` redirect hint. The target
  holds its own callers' mail until the source's has arrived.
  Until the target installs the grain or the handoff fails, the source keeps
  ownership of the key: no second activation starts there, and calls and casts
  that reach it wait and then go, in arrival order, to wherever the grain runs.
  While a grain moves, each node has up to two queues for it, the grain's own and
  one for requests that arrive while the grain is closed to callers. Each holds
  at most `max_queued_requests` requests and refuses more with
  `ActivationQueueFull`.
  The target refuses a durable grain with `StoreMismatch` if its type there uses
  another store. A grain that does not pause within five seconds fails the move.
  If mail is lost after the grain started on the target, or the target does not
  confirm that it has all of it, `migrate_to` returns `HandoffFailed` although
  the grain now runs there.
  The move runs to its outcome even if the returned future is dropped. If the
  target stops answering before it says whether it has the grain, the source
  does not resume it: waiting calls get the error, and waiting casts are not
  sent again. The [durable grains guide](../../guides/durable-grains.md#multi-node-clusters-and-live-migration)
  describes what other failed moves leave behind.

## Synchronous SDK (`SyncGrainSpec`, `SyncGrainCtx`, `SyncGrainRef`)

Available on all `grains` builds, including synchronous `beam-core,grains`
configurations without Tokio:

- `SyncGrainSpec`: synchronous counterpart to `GrainSpec` (`handle_call`,
  `handle_cast`, `on_activate`, `on_passivate`, `on_reminder`, `upcast`,
  `upcast_entry`, `MERGE`).
- `SyncGrainCtx<G>`: provides `key`, `id`, `epoch`, `chain_id`, `is_replaying`,
  `state`, `update` (mutating guarded state synchronously without reentrancy
  interleaving), `now_ms`, `effect`, `persist`, `schedule_reminder`,
  `cancel_reminder`, and `deactivate_on_idle`, none of them `async`.
- `SyncGrainRef<G>`: provides `key`, `call_blocking(req, timeout)`,
  `call_blocking_with_id(req_id, req, timeout)`, `cast(msg)`, and the same
  lifecycle methods as `GrainRef`. Synchronous handlers and storage cannot
  be interrupted. A caller waiting for admission can time out, and a handler
  that completes after its deadline returns `GrainError::CallTimedOut`.
- `SyncGrainCtx::grain::<Target>(&id)` provides synchronous scoped calls and
  casts using the turn's remaining deadline and journal.

An unknown type returns `GrainError::UnregisteredGrainType`. Registering
an existing type with a different callback kind returns
`GrainError::RegistrationKindMismatch`. If a persisted snapshot cannot be
decoded into the registered state, `GrainError::StateDecode` reports the
schema version. Bump the version and implement `upcast` when you change the
stored state shape.

## `Node` and `GrainHost` management methods

### On `dreamvm::process::Node`

- `node.register_grain::<G: GrainSpec>(store: impl IntoGrainStore) -> Result<(), GrainError>`:
  accepts an owned store or `Arc` of a store. `register_sync_grain` uses the
  same conversion. Registering a type again with other options, another handler type, or another
  store passivates its resident grains to the store they ran on, once their
  running turns finish; their queued and later calls run on the new registration. A call
  that was starting a grain at that moment can fail with
  `GrainError::HandoffFailed`. Registering it unchanged keeps its grains running.
- `node.register_grain_with::<G: GrainSpec, C: Send + Sync + 'static>(store: impl IntoGrainStore, config: C) -> Result<(), GrainError>`:
  like `register_grain` but attaches a typed `config` value
  that the grain receives through `GrainInitContext::config::<C>()` during `initial_state_with`.
- `node.register_sync_grain_with::<G: SyncGrainSpec, C: Send + Sync + 'static>(store: impl IntoGrainStore, config: C) -> Result<(), GrainError>`:
  sync equivalent.
- `node.register_grain_in_memory::<G: GrainSpec>() -> Result<Arc<InMemoryGrainStore>, GrainError>`
- `node.grain::<G: GrainSpec>(id: &<G::Key as GrainId>::Ref<'_>) -> GrainRef<G>`
- `node.call_dynamic_grain::<K: GrainId, Req: GrainCodec, Resp: GrainCodec>(grain_type: &str, id: &K::Ref<'_>, req: &Req) -> Result<Resp, GrainError>` (`async`, and blocking sibling `call_dynamic_grain_blocking`):
  calls a dynamically-typed or BEAM-implemented (`dreamvm_grain` /
  `DreamVM.Grain`) grain by `(grain_type, id)`.
- `node.cast_dynamic_grain::<K: GrainId, Msg: GrainCodec>(grain_type: &str, id: &K::Ref<'_>, msg: &Msg) -> Result<(), GrainError>`:
  sends a fire-and-forget cast to a dynamically-typed or BEAM-implemented grain.
- `node.evict_and_purge_grain_blocking(key: &GrainKey, timeout: Duration) -> Result<bool, GrainError>`:
  evicts any resident activation for `key` and purges its stored state.
- `node.register_sync_grain::<G: SyncGrainSpec>(store: impl IntoGrainStore) -> Result<(), GrainError>`
- `node.sync_grain::<G: SyncGrainSpec>(id: &<G::Key as GrainId>::Ref<'_>) -> SyncGrainRef<G>`
- `node.grain_host() -> Arc<GrainHost>`
- `node.grain_info() -> GrainHostInfo`
- `vm.enable_cluster_grains(configured_voters) -> Result<Arc<ClusterGrainCoordinator>, GrainError>` on `NamedVm` (`async`, `features = ["grains", "cluster"]`):
  enables distributed consistent-hash grain routing, residence caching, and live
  migration on `vm`. Every node that can host a durable grain type registers it
  with one shared store; with a store per node, a grain that later activates on
  another node reads that node's older state. Every node sends lease heartbeats
  to each connected cluster member, and voters answer them; both carry the
  sender's `StoreId` per durable grain type. A node that learns a peer stores
  one of its durable types elsewhere refuses to activate grains of that type,
  or to move one in or out, with `GrainError::StoreMismatch`, until that peer
  reports the same store, even after it disconnects. Running grains keep
  serving, and types with `DurabilityMode::None` are never compared.

### On `GrainHost`, `GrainHostInfo`, and `HotGrainSnapshot`

- `info(&self) -> GrainHostInfo`: snapshots `registered_types`,
  `active_grains` (single-activation grains in memory; stateless workers are not
  counted), `forwarder_stubs` (passivation or handoff forwarding stubs within
  `drain_window`, plus, on a clustered host, cached records of grains that moved
  to another node; an out-of-date record may stay counted until a lookup removes
  it), `total_activations` (single-activation grains started,
  including grains moved here: one whose record fails to load from its store is
  not counted, an async Rust or BEAM activation counts once its record has
  loaded, even if replay, `on_activate`, or its BEAM boot then fails, a
  synchronous Rust activation once it has finished those, and stateless worker
  launches not at all),
  `total_passivations`,
  `stale_epoch_kills`, `active_reminders`, `activations_in_flight`,
  `fast_lane_restores` (wakes restored via fast-lane binary snapshots), and
  `etf_fallback_restores` (wakes restored via portable ETF v131).
- `top_hot_grains(&self, limit: usize) -> Vec<HotGrainSnapshot>`: returns up to
  `limit` active single-activation grains (stateless worker pools are not
  listed) sorted by `(turns, mailbox_len, memory_bytes,
  execution_us)`, each descending. Each
  `HotGrainSnapshot` reports `key: GrainKey`, `kind: &'static str` (`"beam"`,
  `"rust_async"`, or `"rust_sync"`), `epoch: u64`, `mailbox_len: u64`,
  `turns: u64`, `execution_us: u64`, `reductions: Option<u64>`, and
  `memory_bytes: u64`. Every grain reports its completed `turns`; `mailbox_len`,
  `execution_us` (microseconds its process has spent executing), and
  `memory_bytes` are measured for BEAM grains and are `0` for Rust grains.
  `reductions` is `None` (`undefined` in `dreamvm_grain:info/0`) because they are
  not counted per grain. BEAM code reads the
  backing process of a BEAM grain from the `pid` field of
  `dreamvm_grain:info/0`'s `hot_grains` entries.
- `call_dynamic_grain<K, Req, Resp>(self: &Arc<Self>, grain_type: &str, id: &K::Ref<'_>, req: &Req) -> Result<Resp, GrainError>` (`async`, `feature = "tokio"`),
  `call_dynamic_grain_with_id<K, Req, Resp>(self: &Arc<Self>, grain_type: &str, id: &K::Ref<'_>, request_id: RequestId, req: &Req) -> Result<Resp, GrainError>` (`async`, `feature = "tokio"`),
  and `cast_dynamic_grain<K, Msg>(self: &Arc<Self>, grain_type: &str, id: &K::Ref<'_>, msg: &Msg) -> Result<(), GrainError>` (`feature = "tokio"`):
  polyglot dynamic dispatch across `GrainSpec`, `SyncGrainSpec`, Erlang
  `dreamvm_grain`, and Elixir `DreamVM.Grain` types.
- `rewrite_grain_type(&self, grain_type: &str) -> Result<usize, GrainError>`:
  compacts stored old-schema snapshots and journals for a registered grain type
  to its current code schema on the calling thread, returning the number of
  rewritten grain keys once every stored key has been visited. Only grains that
  need a rewrite are fenced. A grain being rewritten starts only once its rewrite
  is done, so an upcast must not call grains of the type being rewritten. A stored
  schema newer than the code fails with `GrainError::NewerSchema`. On an error, keys rewritten before it stay rewritten and a rerun skips them, so
  retry once the cause is fixed.
- `directory(&self) -> &Arc<GrainDirectory>`, `quorum(&self) -> &Arc<QuorumLease>`,
  and `semaphore(&self) -> &Arc<ActivationSemaphore>`. A waking
  grain counts against its type's `max_concurrent_activations` and against the
  node's limit of 256 until it is ready to take turns, which includes loading,
  replay, and `on_activate`. A wake over either limit fails at once with
  `GrainError::ActivationQueueFull`. So do the requests queued on a grain that
  stopped, if its next activation is over a limit. A stateless Erlang or Elixir
  worker counts against the node's limit while it starts; over the limit, a
  worker of the same key that already runs takes the request. Stateless Rust
  workers are not counted.
- `tick_due_reminders(self: &Arc<Self>, now_epoch_ms: u64) -> usize`: polls due
  reminders up to `now_epoch_ms` and dispatches them, waking cold target grains
  automatically (also driven periodically by the background host ticker).
- `sweep_idle_grains(self: &Arc<Self>, now_mono_ms: u64)`: passivates resident
  grains whose `idle_timeout` has elapsed. A grain keeps the `idle_timeout` it
  was activated with.
- `passivate_grain_barrier_blocking(self: &Arc<Self>, key: &GrainKey, timeout: Duration) -> Result<PassivationOutcome, GrainError>`:
  forces clean passivation (invoking `on_passivate` and writing a fenced
  snapshot when durable) and returns a `PassivationOutcome` once done. Returns
  `PassivationOutcome::AlreadyCold` if no activation exists. The running turn
  finishes first, and so do requests a `GrainSpec` or BEAM grain queued earlier.
  A Rust async grain can keep its activation to run late mail. The barrier
  returns `GrainError::PassivationRefused` in that case. A BEAM grain hands
  later mail to its successor. The barrier reports the original activation's
  departure even if the successor fails to start. With `ReentrancyPolicy::Interleave`,
  later requests can run while a turn is suspended. Passivation waits until all
  running turns finish. A hook failure or a refused quorum lease returns the
  error to the caller. A grain whose own snapshot write is fenced departs
  with `PassivationOutcome::Fenced`.
- `passivate_grain_barrier(self: &Arc<Self>, key: &GrainKey, timeout: Duration) -> Result<PassivationOutcome, GrainError>` (`async`, `features = ["grains", "tokio"]`):
  async twin of `passivate_grain_barrier_blocking`.

  The blocking executor runs synchronous passivation hooks and snapshot writes.
  A synchronous hook or write already underway can finish after the barrier
  returns `GrainError::CallTimedOut`.

- `await_passivation_blocking(self: &Arc<Self>, key: &GrainKey, timeout: Duration) -> Result<PassivationOutcome, GrainError>`:
  waits for the observed activation to depart. Returns `AlreadyCold` when no
  activation exists. Otherwise reports whether that activation passivated,
  moved, was evicted or fenced, or stopped during shutdown. The deadline
  bounds how long the caller waits.
- `await_passivation(self: &Arc<Self>, key: &GrainKey, timeout: Duration) -> Result<PassivationOutcome, GrainError>` (`async`, `features = ["grains", "tokio"]`):
  async twin of `await_passivation_blocking`.
- `sweep_idle_grains_now(self: &Arc<Self>, timeout: Duration) -> SweepOutcome`:
  sweeps resident Sync, Async, and BEAM grains whose `idle_timeout` has
  elapsed and that have no running turn. It attaches to each captured
  activation before dispatching passivation, and collects all settlements
  under one deadline. If new mail keeps an activation resident, its sweep
  entry reports `GrainError::PassivationRefused`.
- `sweep_idle_grains_now_async(self: &Arc<Self>, timeout: Duration) -> SweepOutcome` (`async`, `features = ["grains", "tokio"]`):
  async twin of `sweep_idle_grains_now`.
- `evict_without_passivate_blocking(self: &Arc<Self>, key: &GrainKey, timeout: Duration) -> Result<(), GrainError>`:
  drops the in-memory resident immediately without calling `on_passivate` or
  writing a snapshot (used to test ungraceful crash recovery), and returns once
  the activation has stopped, or `GrainError::CallTimedOut` if it does not
  confirm within `timeout`. A call that would start a new activation of the key
  waits until the old one has stopped or the eviction gives up. That call waits
  on its own thread: when the thread is the only one driving the Tokio runtime
  an async Rust grain runs on, as with a current-thread runtime, the grain
  cannot stop meanwhile, so the eviction fails after `timeout` and the call
  then goes on.
- `reconcile_branches(&self, key: &GrainKey) -> Result<usize, GrainError>` (`async`)
  and `reconcile_branches_blocking`: merge the stored minority branches into the
  main copy now. A main copy also merges them by itself whenever it activates,
  and with cluster routing a node that wrote branches merges them into their
  running main copies once it is back in the majority, so this is only needed
  to merge at a chosen moment. Call it from any node: like a call, the request
  goes to the main copy wherever it runs and activates it there if it is not
  running anywhere, returning once that activation has finished or failed. Each
  branch is replayed and folded with `MERGE` (`merge/3` for Erlang and Elixir
  grains) into the live main copy between its turns, so unsaved updates are
  kept; the result is persisted as a fenced snapshot for `Snapshot` and
  `Journal` grains, and the merged branch records are deleted. A failed merge
  leaves the main copy's state and the stored branches as they were. Returns
  the number of branches this request merged, `0` when an activation or a heal
  merged them first.
- `reconcile_sync_branches(&self, key: &GrainKey) -> Result<usize, GrainError>`:
  the same merge for a `SyncGrainSpec` grain without Tokio. On a host with
  cluster routing it cannot reach another node, so it merges only into a main
  copy running on this node and otherwise returns
  `ReconcileRefused(MainCopyNotLocal)`. Any reconciliation from inside one of the
  same grain's turns returns `ReconcileRefused(OwnTurn)`.

## Durability, deduplication, and zombie teardown invariants

1. **`RequestId` coalescing and snapshot survival:** duplicate calls bearing a
   `RequestId` that is currently executing attach to the in-flight waiter rather
   than running `handle_call` twice, staying enrolled until the primary turn
   completes or shuts down. Once committed, the reply is stored in
   `RequestDedupRing` (`dedup_capacity`, retaining the full serialized reply)
   under `DedupKey::Call(request_id)` and serialized inside
   `SnapshotRecord.dedup_entries` across WAL compaction, passivation, and
   `migrate_to`. Reminder occurrences that already ran are kept under
   `DedupKey::Reminder`, so no call `RequestId` can match one.
2. **Deterministic `Journal` recovery:** `TurnStart` is appended before running
   `handle_call`, `handle_cast`, or `on_reminder` (filtered by `JournalFilter`;
   a turn the filter leaves out journals none of its records).
   Each `effect`, scoped grain call, `call_dynamic_grain`, `now_ms`, `persist`,
   `schedule_reminder`, and `cancel_reminder` records an
   `EffectCompletion { turn_seq, effect_idx, result_bytes }`, followed by
   `TurnCommit { turn_seq, reply_bytes }`, or by
   `TurnAbort { turn_seq, reply_bytes }` when the handler fails. On recovery,
   committed turns replay deterministically from `latest_snapshot` without
   re-executing external effects, and aborted turns are skipped (an Erlang or
   Elixir call's `{error, Reason}` reply stays in the dedup ring); if the final
   tail turn crashed before either record, logged effects `0..=k` replay from
   storage and execution resumes live at step `k + 1`. If the commit or abort
   record cannot be written, the activation stops, and the next activation
   resumes the turn. A compaction snapshot is written after the commit record and
   carries the turn's dedup entry, and a reminder is acknowledged last. If that
   snapshot finds a newer fence, the activation stops and the caller gets
   `StaleEpoch` although the turn committed; a retry with the same `RequestId`
   gets the committed reply. Reentrant
   turns that overlap are each written as one batch when they commit; recovery
   replays them in commit order, and a snapshot is written once none is running.
3. **Wake and schema upcast order:** on wake, `GrainHost` compares stored
   `snap.schema` against `options.schema`. If `stored > code`, activation fails
   with `GrainError::NewerSchema { stored, code }`. If `stored < code`,
   `upcast(s, bytes)` chains step-by-step from `stored` to `code` before
   decoding `G::State`, and `upcast_entry(e, bytes)` chains step-by-step on each
   trailing journal entry before replay.
4. **Zombie eviction and waiter wakeup:** if any fenced storage write returns
   `StaleEpoch`, or if `PartitionPolicy::Consistency` loses majority quorum or
   exceeds `lease_ttl` without heartbeat renewal, the grain marks itself
   zombie-killed, skips `on_passivate`, invalidates its `GrainDirectory` entry,
   increments `stale_epoch_kills`, and immediately wakes both the active caller
   and all queued async or blocking callers with the fencing error instead of
   waiting for caller timeouts.

## Storage adapter contract (`GrainStorageAdapter`)

Custom persistence backends implement `GrainStorageAdapter` (`Send + Sync + 'static`):

- `store_id(&self) -> StoreId`: names the records the adapter reads and
  writes; two adapters return the same ID exactly when they share those
  records. An adapter over a database or service returns
  `StoreId::Shared(id)`: create a random 128-bit `id` (a UUID, for example)
  once, when the adapter first initializes its database, persist it there (for
  example as a row), and return that stored ID from then on, so every node and
  every restart reports the same ID. An adapter whose records only this process
  reaches returns `StoreId::process_local()`, taken once when it is created.
  `InMemoryGrainStore` and `FsWalGrainStore` (which holds its directory open
  for one process) do so, so nodes share them only by sharing one store
  value.

- `current_epoch(&self, key: &GrainKey) -> Result<u64, StorageError>`: reads the
  key's fence, `0` if it has none, without changing it.
- `claim_fence(&self, key: &GrainKey, epoch: u64) -> Result<(), StorageError>`:
  in one atomic step, raises the fence to `epoch`, or changes nothing when it is
  already there. It writes nothing and returns `StaleEpoch` when the fence is
  higher. A `DurabilityMode::None` grain claims its epoch before it changes a
  reminder, so a replaced activation cannot change one. A live move claims it
  before the grain starts on the target, and an error fails the move.
- `fence_bump_and_load(&self, key: &GrainKey, min_next_epoch: u64) -> Result<LoadedGrainRecord, StorageError>`:
  atomically sets `max_epoch = max(max_epoch + 1, min_next_epoch)` and returns
  `(epoch, snapshot, journal, reminders)`. Every activation calls it, except
  stateless workers without durability, so a grain without durability also needs
  its store to be reachable when it activates.
- `fence_bump_and_load_if_rewrite_needed(&self, key: &GrainKey, target_schema: u32, min_next_epoch: u64) -> Result<RewriteLoadOutcome, StorageError>`:
  in one atomic step, compares the schema of the snapshot and of every retained
  `JournalRecord::TurnStart` with `target_schema`. When one is older and none is
  newer, it advances the fence as `fence_bump_and_load` does and returns
  `RewriteLoadOutcome::FencedForRewrite(record)`. Otherwise the fence stays where
  it is: `NewerSchema { found_schema }` when a stored schema is newer, and
  `UpToDate` when nothing needs a rewrite or the key is absent.
- `fence_bump_and_snapshot_if_epoch(&self, key: &GrainKey, expected_from_epoch: u64, new_epoch: u64, prune_through: u64, snapshot: &SnapshotRecord) -> Result<(), StorageError>`:
  in one atomic step, moves the fence from `expected_from_epoch` to `new_epoch`,
  stores `snapshot`, and prunes the journal through `prune_through`, so a crash
  during a live handoff leaves either the old owner's records or the new
  owner's. It writes nothing and returns `StaleEpoch` when the fence is not at
  `expected_from_epoch`, or `CorruptData` when `new_epoch` is not
  `expected_from_epoch + 1`, `snapshot.epoch` is not `new_epoch`, the snapshot
  sequence regresses, or `prune_through` exceeds `snapshot.last_turn_seq`.
- `put_snapshot(&self, key: &GrainKey, epoch: u64, snapshot: &SnapshotRecord, prune_journal_through: u64) -> Result<(), StorageError>`:
  writes `snapshot` and prunes journal entries with
  `turn_seq <= prune_journal_through` if and only if `epoch == max_epoch`
  (returning `Err(StorageError::StaleEpoch(_))` otherwise). It writes nothing and
  returns `CorruptData` when `prune_journal_through` exceeds
  `snapshot.last_turn_seq`, since that would drop turns the snapshot lacks.
- `append_journal(&self, key: &GrainKey, epoch: u64, records: &[JournalRecord]) -> Result<(), StorageError>`:
  verifies `epoch == max_epoch` and strictly monotonic `(turn_seq, step_order)`
  before appending `records` (`Err(StorageError::NonMonotonicJournal { .. })` on
  out-of-order steps). An empty `records` only checks the fence. Return
  `StaleEpoch` or `RecordTooLarge` only when nothing was written: after any other
  error from writing an effect's result, the host assumes it may be stored and
  stops the activation.
- `replace_snapshot_and_journal(&self, key: &GrainKey, epoch: u64, snapshot: Option<&SnapshotRecord>, journal: &[JournalRecord]) -> Result<(), StorageError>`:
  in one atomic step under the `epoch` fence, replaces the whole retained
  journal with `journal` and, when given, the snapshot. Schema rewrite
  (`rewrite_grain_type` and `rewrite/1`) uses it, so a failed or interrupted
  rewrite leaves either the old records or the rewritten ones. It writes
  nothing when the snapshot sequence regresses or `journal` is not strictly
  ordered after the resulting snapshot.
- `put_reminder(&self, key: &GrainKey, epoch: u64, reminder: &ReminderRecord) -> Result<(), StorageError>`
  and `list_shard_reminders(&self, shard_idx: usize, shard_count: usize) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError>`:
  store a `ReminderId`-keyed timer under the `epoch` fence, and list the stored
  timers of one shard.
- `ack_or_advance_reminder(&self, key: &GrainKey, epoch: u64, reminder_id: ReminderId, expected_due_epoch_ms: u64, next_due_ms: Option<u64>) -> Result<bool, StorageError>`:
  acknowledges the one occurrence due at `expected_due_epoch_ms`. `None` deletes
  the reminder; `Some(next)` moves a `Repeating` one to its next deadline. It
  returns `Ok(false)`, writing nothing, when the reminder is absent, its stored
  deadline is not `expected_due_epoch_ms`, or `next` is earlier than that
  deadline, so a late acknowledgement never consumes a later occurrence. An
  acknowledgement from a deadline to itself returns `Ok(true)`: the host uses it
  to confirm an advance whose result was lost.
- `cancel_reminder(&self, key: &GrainKey, epoch: u64, reminder_id: ReminderId, receipt: Option<&CancelReceipt<'_>>) -> Result<bool, StorageError>`:
  deletes the reminder under the `epoch` fence, whichever occurrence is stored,
  and returns `Ok(false)` when it is absent. With a `receipt`, append the journal
  record `receipt(found)` in the same atomic step, under the rules of
  `append_journal`, even when the reminder is absent. If the record is refused,
  the reminder stays.
- `put_branch` and `list_branches`: store and list `BranchRecord` timelines
  for `PartitionPolicy::Availability`. `put_branch` fails with
  `StorageError::BranchSealed` for a branch that was already merged.
- `merge_branches(&self, key, epoch, snapshot: Option<(&SnapshotRecord, u64)>, merged: &[BranchRecord])`:
  in one atomic step, checks that every branch in `merged` is still stored
  exactly as given (else `StorageError::BranchChanged`, writing nothing),
  writes the merged snapshot under the `epoch` fence, deletes the branches, and
  seals their IDs. A crash therefore leaves either the whole merge or none of
  it.
- `list_keys_by_type(&self, grain_type: &Atom, cursor: u64, limit: usize) -> Result<ListKeysPage, StorageError>`:
  paginates stored keys of one `grain_type` for background schema compaction
  (`rewrite/1`), never for unbounded hot-path scans.

Built-in `#![forbid(unsafe_code)]` implementations:

- `InMemoryGrainStore`: lock-striped in-memory adapter with `MemFaultInjector`
  hooks for unit tests and deterministic simulations.
- `FsWalGrainStore`: 64 lock-striped shards backed by `CRC32`-framed append-only
  WAL segments (`GWAL` frames carrying a format version) with `fsync_on_write`
  enabled by default, torn-tail startup truncation, and single-frame atomic
  snapshot-and-prune commits and journal replacements. After a snapshot
  commits, the shard compacts when superseded data (pruned journal entries and
  replaced snapshots) exceeds half the shard's log. It writes format version 5
  and also reads versions 3 and 4. Opening a store whose frames carry another
  format version, including a store written before frames carried one, fails
  with `StorageError::CorruptData`.

## `GrainError`

| Variant | Cause |
| --- | --- |
| `StaleEpoch(StaleEpoch { attempted_epoch, current_epoch })` | Another incarnation bumped the storage fence past `attempted_epoch`, or a zombie activation aborted queued waiters |
| `Storage(StorageError)` | Underlying storage failure (`NonMonotonicJournal`, `CorruptData`, `Io`, `NotFound`, `InjectedFault`, or `RecordTooLarge` for a write over the store's record limit, including a call whose reply is too large to journal, which fails instead of committing), a branch rewritten while it was merging (`BranchChanged`, after reconciliation retried), or a branch turn that committed after its branch was merged (`BranchSealed`) |
| `MinorityPartition` | `PartitionPolicy::Consistency` activation or turn rejected because `live_voters * 2 <= configured_voters` |
| `LeaseExpired` | Host node failed to renew its majority-quorum lease within `lease_ttl` under `PartitionPolicy::Consistency`, or lost the majority and has not renewed the lease since regaining it |
| `ReentrantStateConflict { start_rev, current_rev }` | A reentrant turn mutated state while an outer BEAM turn was suspended and the outer turn returned a stale derived state without reloading `state/0` |
| `NewerSchema { stored, code }` | Stored snapshot or journal schema `stored` exceeds the running binary's `code` schema (during a rolling downgrade or partial deploy) |
| `MissingUpcast { from_schema, target_schema }` | `upcast` did not handle step `from_schema -> from_schema + 1` while migrating toward `target_schema` |
| `MissingJournalUpcast { from_schema, target_schema }` | `upcast_entry` did not handle step `from_schema -> from_schema + 1` while migrating trailing journal records |
| `MissingMergeHandler` | `PartitionPolicy::Availability` was registered without providing `MERGE` (`merge/3`) |
| `CorruptSnapshot(String)` | Malformed ETF bytes, `CRC32C` mismatch, or invalid fast-lane snapshot bounds |
| `ActivationQueueFull` | Too many grains of the type, or on the node, were waking at once, or the grain already held `max_queued_requests` requests, also while it moves between nodes; retry after a short delay. An Erlang or Elixir caller sees `{error, activation_queue_full}` |
| `GrainNotFound` | Grain type is unregistered or target resident exited before accepting the envelope |
| `ReminderNotFound(ReminderId)` | Requested `ReminderId` does not exist |
| `HandoffFailed(String)` | The VM's process limit left no PID for a starting grain (`process limit reached`), a type registered again while one of its grains started, unsupported sync grain handoff, `migrate_to` on a minority-branch activation, cluster transport error during `migrate_to`, a BEAM grain activation or `merge/3` that failed for a reason with no variant of its own (the message includes the reason), or a BEAM grain process that exited, for example killed by another process, while running the call (the call is not retried; calls it had not started get `GrainNotFound`, and sending one again activates the grain anew), or a `GrainSpec` grain whose process was killed while running the call (`the grain's process exited`; calls it had not started run on its next activation) |
| `NestedInEffect` | `persist`, `schedule_reminder`, or `cancel_reminder` was called inside an effect of a `DurabilityMode::Journal` grain; call it from the handler instead. An Erlang or Elixir grain sees `{error, nested_in_effect}` |
| `CallTimedOut` | A call's own timeout passed before its reply arrived, or a call that moved to another node with its grain got no reply within 30 seconds; an Erlang or Elixir caller sees `{error, timeout}` |
| `InvalidKey(String)` | `GRAIN_TYPE` exceeds the 255-character atom limit, a registration named a grain type already registered as another kind (synchronous Rust, async Rust, or Erlang/Elixir), or `GrainId::decode_grain_id` rejected malformed key bytes |
| `ReconcileRefused(ReconcileRefusal)` | A reconciliation ran inside a turn of the same grain (`OwnTurn`), or `reconcile_sync_branches` ran on a host with cluster routing where the main copy is not running (`MainCopyNotLocal`) |
| `StoreMismatch { grain_type, node }` | Cluster node `node` hosts the durable grain type `grain_type` with a different store than this node, so activating one of its grains here could read state older than that node wrote; register the type with one store shared by every node that hosts it |
| `ReplayDiverged { turn_seq }` | Recovery replayed journal turn `turn_seq` of an Erlang or Elixir grain, and the callback asked for different effects than the turn recorded, or a recorded result could not be read back, so activation fails instead of running unrecorded effects |
