# erly-system-info

Status: ready (post-ADR-0017 split; sans-io codec)
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
newer `SystemInfoKey` variants raise `badarg` on older peers and
surface as `UnexpectedReply`)

## What this crate is

The sans-io codec for the VM-wide introspection BIFs:

- `erlang:system_info/1` -- closed `SystemInfoKey` enum
  covering the OTP 28 key set.
- `erlang:system_flag/2` -- mutating flag-set with typed
  `SystemFlag` request and `SystemFlagPrevious` response.
- `erlang:statistics/1` -- closed `StatisticsKey` enum;
  per-key value typing.
- `erlang:memory/0,1` -- snapshot or single-category byte
  count.
- `erlang:nodes/0,1,2` -- visible nodes; filter + per-node
  info options.

This crate owns the wire encoders, reply decoders, the typed
key enums, the typed reply shapes (`SystemInfo`,
`SystemInfoValue`, `StatisticsValue`, `MemorySnapshot`,
`NodeInfo`, `NodeTypeInfo`, `SchedulerWallTime`, `EmuFlavor`,
`BuildKind`, `TimeOffset`, `TimeWarpMode`, etc.), and the
codec error type `SystemInfoError`. Pure functions; no I/O.

Two consumer profiles compose against this surface:

- **Blocking**: `erly-system-info-blocking::SystemInfoClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders,
  drives the RPC round trip, and feeds the reply through
  these decoders.
- **Sans-io**: `erly-cluster::system` will (in chunk 3 of
  cluster consolidation) call these encoders + a
  `ReplyParser` wrapped around these decoders.

ADR 0017 split this crate from a previously-conflated shape
(codec + live client in one layer-5 crate).

References:

- `~/github/erlang/otp/erts/preloaded/src/erlang.erl`:
  - `system_info/1` spec lines 10409-10510
  - `system_flag/2` spec lines 9912-9975
  - `statistics/1` spec lines 9372-9432
  - `memory/0,1` spec lines 13018-13099
  - `nodes/0,1,2` spec lines 11530-11639

## Scope

### Crate-wide shape

```text
// Encoders.
pub fn encode_system_info_call(key: SystemInfoKey) -> RpcEnvelope;
pub fn encode_statistics_call(key: StatisticsKey) -> RpcEnvelope;
pub fn encode_memory_call() -> RpcEnvelope;
pub fn encode_memory_one_call(ty: MemoryType) -> RpcEnvelope;
pub fn encode_nodes_call() -> RpcEnvelope;
pub fn encode_nodes_filtered_call(filter: &NodeFilter) -> Result<RpcEnvelope, SystemInfoError>;
pub fn encode_nodes_with_info_call(filter: &NodeFilter, opts: &NodesInfoOptions) -> Result<RpcEnvelope, SystemInfoError>;
pub fn encode_system_flag_call(flag: &SystemFlag) -> Result<RpcEnvelope, SystemInfoError>;

// Decoders.
pub fn parse_system_info_reply(
    term: Term, key: SystemInfoKey, call: &'static str,
) -> Result<SystemInfoValue, SystemInfoError>;

pub fn parse_statistics_reply(
    term: Term, key: StatisticsKey, call: &'static str,
) -> Result<StatisticsValue, SystemInfoError>;

pub fn parse_memory_reply(term: Term, call: &'static str)
    -> Result<MemorySnapshot, SystemInfoError>;

pub fn parse_memory_one_reply(term: Term, ty: MemoryType, call: &'static str)
    -> Result<u64, SystemInfoError>;

pub fn parse_nodes_reply(term: Term, call: &'static str)
    -> Result<Vec<NodeName>, SystemInfoError>;

pub fn parse_nodes_with_info_reply(
    term: Term, filter: &NodeFilter, opts: &NodesInfoOptions, call: &'static str,
) -> Result<Vec<NodeInfo>, SystemInfoError>;

pub fn parse_system_flag_reply(
    term: Term, flag: &SystemFlag, call: &'static str,
) -> Result<SystemFlagPrevious, SystemInfoError>;

// Multi-call helper for live consumers.
pub fn apply_system_info_value(info: &mut SystemInfo, key: SystemInfoKey, val: SystemInfoValue);
```

### Typed keys + values

- `SystemInfoKey` -- closed variants covering OTP 28's
  `system_info(Key)` surface. Includes integer counts,
  strings, atom enumerations, `logical_processors`'
  `integer | unknown` shape, and the tuple-form parameterized
  keys: `WordsizeInternal`, `WordsizeExternal`,
  `AllocatorInfo(Atom)`, `AllocatorSizes(Atom)`, and
  `CpuTopologyVariant(CpuTopologyVariant)`. Atom-only keys
  encode as bare atoms; parameterized keys encode as
  `{KeyAtom, ArgAtom}` 2-tuples per OTP dispatch at
  `erl_bif_info.c:2508-2545`.
- `CpuTopologyVariant` -- helper enum (`Defined`, `Detected`,
  `Used`) for the `{cpu_topology, Variant}` key arg.
- `StatisticsKey` -- 19 variants covering the public surface
  of `statistics/1`.
- `MemoryType` -- 9 variants covering memory categories.
- `NodeFilter` / `NodesInfoOptions` -- closed types for the
  `nodes/1,2` arg shapes.
- `SystemFlag` -- mutating flags (`MicrostateAccounting`,
  `MultiScheduling`, ...) with their typed value shapes.
  Associated payload types carried by `SystemFlag` and
  `SystemFlagPrevious` variants:
  - `MicrostateAccountingAction` -- the `enable | disable |
    reset` action value sent to
    `system_flag(microstate_accounting, Action)`.
  - `MultiSchedulingBlockState` -- the `blocked | blocked_normal
    | unblocked` state carried by the `MultiScheduling` arm of
    `SystemFlagPrevious` when the current flag value is a block
    state.
  - `MultiSchedulingState` -- the `blocked | blocked_normal |
    enabled | disabled` state carried by the `MultiScheduling`
    arm when the current value is a scheduler-state.
- `SystemInfoValue` -- typed union per key: `String`,
  `UnsignedInteger`, `Integer`, `Boolean`, `EmuFlavor`,
  `BuildKind`, `LogicalProcessors`, `TimeOffset`,
  `TimeWarpMode`, `HeapSizes`, `OpaqueTerm` (for keys whose
  reply shape is complex and deferred to consumer-side
  decoding), plus the following variant payload types:
  - `DynamicTrace` -- payload of `SystemInfoValue::DynamicTrace`;
    decoded from `system_info(dynamic_trace)`. Variants:
    `None`, `Dtrace`, `Systemtap`.
  - `MultiSchedulingStatus` -- payload of
    `SystemInfoValue::MultiScheduling`; decoded from
    `system_info(multi_scheduling)`. Variants: `Enabled`,
    `Blocked`, `BlockedNormal`, `Disabled`.
  - `SystemLogger` -- payload of `SystemInfoValue::SystemLogger`;
    decoded from `system_info(system_logger)`. Variants:
    `Logger`, `Undefined`, `Pid(Pid)`.
- `StatisticsValue` -- typed union per statistics key.
- `MemorySnapshot` -- 9 typed `Option<u64>` fields for the
  full `memory()` proplist.
- `SystemInfo` -- assembled struct keyed by `SystemInfoKey`
  for multi-call accumulation (`apply_system_info_value`
  applies one decoded value to one field).

### Error type

```text
pub enum SystemInfoError {
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    DecodeKey {
        call: &'static str,
        key: ErrorKey,
        got: TermDescription,
    },
    FlagValueOverflow { flag: &'static str, value: u32 },
    NestedMultiFilter,
}

pub enum ErrorKey {
    SystemInfo(SystemInfoKey),
    Statistics(StatisticsKey),
    Memory(MemoryType),
    Nodes,
    SystemFlag(&'static str),
}
```

The blocking wrapping (`erly-system-info-blocking::SystemInfoClientError`)
re-surfaces these five variants and adds the five blocking-only variants
(`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`). The former
`RpcEncode` variant is gone: `Rpc::new` is infallible
(`LocalCaller::creation` is `NonZeroU32`; ADR 0012).

### Behavioural guarantees

1. **Pure functions.** Encoders + decoders are pure.
2. **Per-key decode shape is the OTP spec.** Each
   `SystemInfoKey` / `StatisticsKey` variant maps to a
   specific value-type variant per the OTP source.
3. **Unknown atom values in enumerations surface as
   `DecodeKey`**, not silent drops. E.g., `EmuFlavor::Jit`
   plus a future `wasm` atom would be a `DecodeKey` with the
   atom name in `got`.
4. **`memory()` accumulator is lossy on unknown keys.**
   Future OTP categories that this crate does not yet type
   are silently skipped. *Engineering reason:* `memory()`
   has historically grown new categories per OTP release;
   forcing typed coverage requires a release-on-bump
   discipline this crate is not yet earning.

## Out of scope

### Out of domain

- **Blocking drive loop.** `SystemInfoClient`, `connect`, `peer`,
  `close`, and the four blocking-only error variants live in
  `erly-system-info-blocking`.
- **Per-VM mutation beyond `system_flag/2`.**
  `garbage_collect/0,1,2`, `process_flag/3`, etc. are
  process-scoped and out of this crate's domain.
- **Trace / profiling control.** Lives in
  `erly-trace-blocking`, `erly-msacc-blocking`, etc.
- **Logging.** Foundation rule.

### Deferred (with engineering reason)

- **Differential oracle against OTP (ADR 0008 + ADR 0017).**
  ADR 0017 mandates that the sans-io codec crate owns the
  committed ADR-0008 differential oracle for its BIF family;
  ADR 0016 (adapter-crate carve-out) applies only to the
  `-blocking` sibling, not to this codec crate. ADR 0017
  explicitly lists `erly-system-info` as one of the three
  retroactive-split crates whose oracle file was expected to
  be retained during the split. The oracle would be generated
  by `cargo xtask gen-system-info-oracle` and committed under
  `crates/erly-system-info/tests/fixtures/
  system_info_oracle.toml`.
  *Engineering reason:* `system_info/1` alone covers 50+
  `SystemInfoKey` variants, each with an independently typed
  `SystemInfoValue` shape; the oracle corpus would need a
  probe entry per key to catch per-key decode divergence.
  `statistics/1` adds 19 `StatisticsKey` variants; `memory/0`
  adds a 9-field proplist; `nodes/0,1,2` adds per-node info
  and filter shapes; `system_flag/2` adds mutating-flag
  variants whose probe requires side-effecting calls on the
  OTP node. Several `system_info` keys have OTP-version-
  dependent value shapes (e.g. `scheduler_wall_time` gaining
  new fields, `system_version` changing format). A correct
  oracle probe for this crate is the largest oracle corpus in
  the BIF family and is a dedicated xtask generator buildout.
  The current hand-built unit tests in `tests/decoding.rs`
  plus the real-OTP integration test in
  `erly-system-info-blocking::tests::realotp` cover the gap
  in the interim.
  *Trigger:* when a consumer surfaces a wire-shape divergence
  that the hand-built unit tests could not catch, or when the
  xtask oracle-generator framework is extended to cover this
  BIF family.
- **Typed reply decoder for `AllocatorInfo`, `AllocatorSizes`,
  and `CpuTopologyVariant`.** The keys are in-scope and
  encode correctly; the reply term is passed through as
  `OpaqueTerm`. *Engineering reason:* the allocator sub-shape
  (`{Alloc, Version, Features, Settings}` for
  `{allocator, Alloc}` and a blocks proplist for
  `{allocator_sizes, Alloc}`) and the nested topology record
  shape (`{cpu_topology, Variant}`) are rich consumer-specific
  structures with no single canonical typing. Typed decoding
  earns its place when a consumer profile surfaces.
- **`memory(Type)` typed enum coverage for newer OTP
  releases.** *Engineering reason:* `MemoryType` enumerates
  the OTP-28 categories; newer atoms surface as `DecodeKey`
  rather than panicking. Earns its place at the next bump-OTP
  cycle.
- **`statistics(scheduler_wall_time_all)` typed shape.** v0.1
  ships the proplist verbatim in `StatisticsValue`.
  *Engineering reason:* consumer profile that needs typed
  per-scheduler breakdown has not surfaced.

## Definition of done for v0.1

- All `SystemInfoKey` variants encode + decode correctly.
- `system_flag/2` round-trip pins each `SystemFlag` value
  shape.
- `nodes_with_info` decoder covers each `NodesInfoOptions`
  permutation that the OTP source produces.
- Per-error-variant unit tests for `SystemInfoError`.
- Encoder unit tests cover every public method
  (`tests/encoding.rs`).
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- Differential oracle (ADR 0008 + ADR 0017): deferred with
  engineering reason; see the *Deferred* section. The
  blocking-side `realotp` integration test covers the gap
  in the interim; the `-blocking` crate inherits per
  ADR 0016.
- All five workspace gates green.

## Trust model

Format-crate tier. The decoders trust their input is the
bytes of a real OTP reply.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds.
- **Budget.** "Don't be embarrassing."
- **Benchmarks.** Deferred-with-trigger per ADR 0015.

## Test strategy

- **Encoder unit tests** (`tests/encoding.rs`): verify each
  encoder's wire shape.
- **Decoder unit tests** (`tests/decoding.rs`): construct
  reply `Term` values directly and call `parse_*_reply`
  functions; assert typed results and per-error-variant shape.
  Sans-io; no `Adapter`, no `SystemInfoClient`.
- **Lifecycle / reply-unwrapping invariants** live in
  `erly-system-info-blocking::tests`.
- **Real-OTP integration** lives in the blocking crate.
  The `-blocking` crate inherits oracle discipline from this
  crate per ADR 0016 (adapter-crate carve-out).
- **Differential oracle (deferred).** See the *Deferred*
  section below.

## Runtime stance

`Send + Sync` (pure functions); `!Send` constraints belong to
the live client. Sans-io per ADR 0002.

## Open questions

1. **Streaming `nodes_with_info`.** A cluster-of-thousands
   workload may want incremental enumeration. *Engineering
   reason:* no consumer profile yet; deferred.
2. **Per-scheduler `scheduler_wall_time` typed shape.** See
   *Deferred*.

## Notes on design choices

- **`SystemInfoValue` union over per-key typed structs.** A
  union type lets the decoder return a single shape that
  the caller matches on; per-key typed structs would force
  N return types or an enum of N variants -- same shape with
  more friction.
- **`memory()` snapshot vs `memory(Type)` single-value.**
  Both are useful and have different costs (snapshot does
  one round trip and decodes a 9-field proplist;
  single-value does one round trip and decodes a u64). Keep
  both.
- **`apply_system_info_value` exposed as `pub`.** Live
  consumers use it for the multi-call `system_info_many`
  shape. Codec consumers that prefer one-shot decoding into
  a struct can also use it. The function is pure.
