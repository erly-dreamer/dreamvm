# erly-system-info

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
newer `SystemInfoKey` variants raise `badarg` on older peers,
which `rpc:call/4` wraps in a `{badrpc, Reason}` envelope; the
decoder extracts that reason into `BadRpc`)

## What this crate is

The sans-io codec for the VM-wide introspection BIFs:

- `erlang:system_info/1` -- closed `SystemInfoKey` enum
  covering the pinned OTP 29.0.5 key set.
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
codec error type `SystemInfoError`. All BIF codecs, CPU range
parsers, and topology validators are sans-io pure functions;
the optional host-probe helpers (`detect_cpu_topology`,
`detect_from_sysfs_root`, `detected_cpu_topology`) read Linux
sysfs synchronously via `std::fs`.

Two caller profiles compose against this surface:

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
- `~/github/erlang/otp/erts/emulator/beam/erl_bif_info.c`:
  - `ets_realloc_moves`, `ets_always_compress`, `snifs`, and
    `sequential_tracer` dispatch lines 2886-2904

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

// Multi-call helper for live callers.
pub fn apply_system_info_value(
    info: &mut SystemInfo, key: &SystemInfoKey, val: SystemInfoValue,
);

// CPU topology model, grammar validator (`cput_e2i` / `cput_i2e`), sysfs
// helpers, and scheduler-binding strategy order (`erl_cpu_topology.c`).
pub fn validate_cpu_topology_term(term: &Term)
    -> Result<Option<CpuTopology>, InvalidCpuTopology>;
pub fn validate_internal_cpu_topology_term(term: &Term)
    -> Result<Option<CpuTopology>, InvalidCpuTopology>;
pub fn parse_cpu_list(s: &str) -> Vec<u32>;
pub fn detect_from_sysfs_root(system_dir: &Path) -> Option<CpuTopology>;
pub fn detect_cpu_topology() -> Option<CpuTopology>;
pub fn detected_cpu_topology() -> Option<&'static CpuTopology>;
pub fn scheduler_bind_type_index(name: &str) -> Option<u8>;
```

### Typed keys + values

- `SystemInfoKey` -- closed variants covering the pinned OTP's
  `system_info(Key)` surface. Includes integer counts,
  strings, atom enumerations, `logical_processors`'
  `integer | unknown` shape, and the tuple-form parameterized
  keys: `WordsizeInternal`, `WordsizeExternal`,
  `AllocatorInfo(Atom)`, `AllocatorSizes(Atom)`, and
  `CpuTopologyVariant(CpuTopologyVariant)`. Atom-only keys
  encode as bare atoms; parameterized keys encode as
  `{KeyAtom, ArgAtom}` 2-tuples per OTP dispatch at
  `erl_bif_info.c:2508-2545`.
  `CompatRel` exposes the positive compatibility-release integer
  returned by `system_info(compat_rel)`.
  `OsType`, `OsVersion`, `Endian`, and `BreakIgnored` expose the
  standard ERTS host-classification, numeric version, native byte
  order, and break-handling queries.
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
  - `MaxHeapSize` -- the bare integer and map input forms
    accepted by `system_flag(max_heap_size, Value)`.
  - `MaxHeapSizeOptions` -- the map input. `size` is required;
    optional `kill`, `error_logger`, and
    `include_shared_binaries` fields preserve the current
    setting when omitted.
  - `MaxHeapSizeSettings` -- the normalized map OTP returns as
    the previous `max_heap_size` value.
  - `SystemFlagPrevious::UnsignedInteger(u64)` -- previous
    non-negative integer flag value, matching OTP's
    `non_neg_integer()` / `pos_integer()` return specs.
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
  - `SystemFlagPrevious::TimeOffset(TimeOffset)` -- the
    `preliminary | final | volatile` state returned when
    `SystemFlag::TimeOffsetFinalize` finalizes the time offset.
- `SystemInfoValue` -- typed union per key: `String`,
  `UnsignedInteger`, `Integer`, `Boolean`, `EmuFlavor`,
  `BuildKind`, `OsType`, `OsVersion`, `Endianness`,
  `LogicalProcessors`, `TimeOffset`,
  `TimeWarpMode`, `HeapSizes`, `OpaqueTerm` (for keys whose
  reply shape is complex and deferred to caller-side
  decoding), plus the following variant payload types:
  - `Snif` -- one `{Module, Function, Arity}` entry from
    `system_info(snifs)`.
  - `SequentialTracer` -- `Disabled`, `Pid(Pid)`, or `Port(Port)`
    from `{sequential_tracer, Tracer}`.
  - `DynamicTrace` -- payload of `SystemInfoValue::DynamicTrace`;
    decoded from `system_info(dynamic_trace)`. Variants:
    `None`, `Dtrace`, `Systemtap`.
  - `MultiSchedulingStatus` -- payload of
    `SystemInfoValue::MultiScheduling`; decoded from
    `system_info(multi_scheduling)`. Variants: `Enabled`,
    `Blocked`, `BlockedNormal`, `Disabled`.
  - `BuildKind` -- `opt`, `debug`, `gcov`, `valgrind`,
    `asan`, `gprof`, `lcnt`, or `frmptr`. The `asan` arm
    follows the OTP C runtime; OTP 29.0.5's Erlang type spec
    omits the atom even though an AddressSanitizer build emits it.
  - `OsType` -- the `{OsFamily, OsName}` result from
    `system_info(os_type)`. `OsFamily` is `Unix` or `Win32`;
    the platform-specific name remains an `Atom`.
  - `OsVersion` -- the numeric major, minor, and release tuple
    returned by `system_info(os_version)`.
  - `Endianness` -- `Big` or `Little`, decoded from
    `system_info(endian)`.
  - `SystemLogger` -- payload of `SystemInfoValue::SystemLogger`;
    decoded from `system_info(system_logger)`. Variants:
    `Logger`, `Undefined`, `Pid(Pid)`.
- `StatisticsValue` -- typed union per statistics key.
- `MemorySnapshot` -- 9 typed `Option<u64>` fields for the
  full `memory()` proplist.
- `CpuTopology`, `CpuCoord`, `CpuTermShape`, `SysfsCpuEntry`,
  `InvalidCpuTopology`, `SchedulerBindType`, and `SCHEDULER_BIND_TYPES`
  -- pure model of OTP 29's CPU topology hierarchy (`cput_e2i`,
  `cput_i2e`, `verify_topology`, `internal_cpu_topology`), Linux sysfs
  CPU-list and topology parsing, and `scheduler_bind_type` indices.
- `SystemInfo` -- assembled struct keyed by `SystemInfoKey`
  for multi-call accumulation (`apply_system_info_value`
  applies one decoded value to one field), including typed ETS
  settings, compatibility release, OS details, native byte order,
  break handling, SNIF entries, and the sequential tracer.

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

`BadRpc` moves the peer's reason term into the error verbatim, preserving
its nested storage.

`UnexpectedReply` retains the malformed owned reply term verbatim.

The blocking wrapping (`erly-system-info-blocking::SystemInfoClientError`)
re-surfaces these five variants and adds the five blocking-only variants
(`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`). The former
`RpcEncode` variant is gone: `Rpc::new` is infallible
(`LocalCaller::creation` is `NonZeroU32`; ADR 0012).

`TermDescription` (the `got` field of `DecodeKey`) is re-exported from
`erly-etf` via `pub use erly_etf::TermDescription;` in `error.rs`, so
callers pattern-matching `DecodeKey` can name the type without a
direct `erly-etf` dependency.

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

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Atom`, `NodeName`, `Pid`, `Port` (from `erly-symbols`) -- the identity
  types this crate's public signatures take and return.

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

- **Typed reply decoder for `AllocatorInfo`, `AllocatorSizes`,
  and `CpuTopologyVariant`.** The keys are in-scope and
  encode correctly; the reply term is passed through as
  `OpaqueTerm`. *Engineering reason:* the allocator sub-shape
  (`{Alloc, Version, Features, Settings}` for
  `{allocator, Alloc}` and a blocks proplist for
  `{allocator_sizes, Alloc}`) and the nested topology record
  shape (`{cpu_topology, Variant}`) are rich structures with
  version-dependent nesting. OpaqueTerm preserves the raw term;
  the codec does not lose information.
- **`memory(Type)` typed enum coverage for newer OTP
  releases.** *Engineering reason:* `MemoryType` enumerates
  the OTP-28 categories; newer atoms surface as `DecodeKey`
  rather than panicking. Coverage tracks OTP version bumps:
  the next oracle regeneration cycle adds new atoms.
- **`statistics(scheduler_wall_time_all)` typed shape.** v0.1
  ships the proplist verbatim in `StatisticsValue`.
  *Engineering reason:* the raw list preserves all information;
  typed per-scheduler decoding is a convenience layer on top.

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
- Differential oracle (ADR 0008 + ADR 0017): committed under
  `crates/erly-system-info/tests/fixtures/system_info_oracle.toml`
  (regenerate with `cargo xtask gen-system-info-oracle`).
  Covers all distinct decoder branches: String, UnsignedInteger,
  Integer, Boolean, EmuFlavor, BuildKind, LogicalProcessors,
  TimeOffset, TimeWarpMode, HeapSizes, OpaqueTerm, MultiScheduling,
  DynamicTrace, Snifs, SequentialTracer (system_info/1); Integer,
  Pair, GarbageCollection,
  Io, IntegerList (statistics/1); MemorySnapshot (memory/0);
  single u64 (memory/1); and list shape (nodes/0).
- All five workspace gates green.

## Trust model

Format-crate tier. The decoders trust their input is the
bytes of a real OTP reply.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds.
- **Budget.** "Don't be embarrassing." Decoders construct owned key context
  only for errors. List decoders allocate only their typed result and do not
  clone key context per element. Memory snapshots match borrowed atom names
  without allocating strings. Batch accumulation borrows each key instead of
  cloning it again after reply decoding.
- **Benchmarks.** Deferred-with-trigger per ADR 0015.

## Test strategy

- **`tests/encoding.rs`**: verify each encoder's
  wire shape.
- **`tests/decoding.rs`**: construct reply `Term`
  values directly and call `parse_*_reply` functions; assert
  typed results and per-error-variant shape. Sans-io; no
  `Adapter`, no `SystemInfoClient`.
- **`tests/oracle.rs`** (ADR 0008 differential oracle).
  Loads `tests/fixtures/system_info_oracle.toml`, covering all
  distinct decoder branches; regenerate with
  `cargo xtask gen-system-info-oracle`.
- **`tests/proptest_round_trip.rs`**: generative
  structural assertions over the encoder input space. Covers
  `encode_system_info_call` (10 atom-key variants),
  `encode_statistics_call` (9 StatisticsKey variants),
  `encode_memory_one_call` (9 MemoryType variants),
  `encode_nodes_filtered_call` (5 leaf NodeFilter variants),
  `encode_nodes_with_info_call` (filter x options
  combinations), and `encode_system_flag_call`
  BacktraceDepth/FullsweepAfter (full u32 range, exercising
  both Integer and BigInt encoding paths).
- **`src/error.rs` inline tests**: per-`SystemInfoError`
  variant `Display` and `From` coverage.
- **Lifecycle / reply-unwrapping invariants** live in
  `erly-system-info-blocking::tests`.
- **Real-OTP integration** lives in the blocking crate.
  It queries both ETS settings, the SNIF list, and the sequential
  tracer through `system_info_many`. A disposable node also
  round-trips the minimum heap sizes, normalized maximum heap
  options, trace control word, and time-offset finalization,
  restoring every reversible flag before shutdown.
  The `-blocking` crate inherits oracle discipline from this
  crate per ADR 0016 (adapter-crate carve-out).

## Runtime stance

`Send + Sync` (pure functions); `!Send` constraints belong to
the live client. Sans-io per ADR 0002.

## Open questions

1. **Streaming `nodes_with_info`.** A cluster-of-thousands
   workload may want incremental enumeration. *Engineering
   reason:* the current shape returns a `Vec`; incremental
   enumeration would need a fundamentally different transport
   shape (streamed RPC rather than single round trip).
2. **Per-scheduler `scheduler_wall_time` typed shape.** See
   *Deferred*.

## Notes on design choices

- **`SystemInfoValue` union over per-key typed structs.** A
  union type lets the decoder return a single shape that
  the caller matches on; per-key typed structs would force
  N return types or an enum of N variants, same shape with
  more friction.
- **`memory()` snapshot vs `memory(Type)` single-value.**
  Both are useful and have different costs (snapshot does
  one round trip and decodes a 9-field proplist;
  single-value does one round trip and decodes a u64). Keep
  both.
- **`apply_system_info_value` exposed as `pub`.** Live
  callers use it for the multi-call `system_info_many`
  shape. Codec callers that prefer one-shot decoding into
  a struct can also use it. The function is pure.
