# rizer-system-info

Status: ready (pre-ADR-0017 shape; sans-io / -live split anticipated)
Release: v0.1
Layer: 5 (current shape, depends on `rizer-symbols`, `rizer-etf`,
`rizer-rpc`, `rizer-erldist`, `rizer-erldist-blocking`).
Post-ADR-0017 split: sans-io codec stays at this crate name and
moves to layer 4 (drops `rizer-erldist-blocking`); a new
`rizer-system-info-live` sibling at layer 5 carries the
`SystemInfoLive` client.
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
`Item::EmbeddedThirdParty` (OTP 28+) and any newer keys raise
`badarg` on older peers and surface as `UnexpectedReply`)

## What this crate is

A typed live wrapper over the four VM-wide introspection BIFs and
their adjacent helpers:

- `erlang:system_info/1` -- VM-wide configuration and counter readout
- `erlang:system_flag/2` -- mutate select VM-wide flags, returning
  the previous value
- `erlang:statistics/1` -- VM-wide counter family
- `erlang:memory/0,1` -- typed memory snapshot
- `erlang:nodes/0,1` -- connected / known node enumeration

A tool builder calls `SystemInfoLive::system_info(key)` /
`statistics(key)` / `memory()` / `nodes()` and gets back typed
values -- without hand-assembling RPC envelopes or per-key term
decoding.

The component pieces already exist:

- `rizer-rpc` builds `rpc:call` envelopes targeting `erlang` BIFs.
- `rizer-erldist-blocking` carries those envelopes over the dist
  channel.

What this crate adds is the glue: closed enums for the well-known
key sets, per-key return-shape decoders, a typed `SystemFlag`
mutation interface, and a connection type that owns the dist
control plane across many sequential queries.

This is the second runtime-only-query phase-9.5 crate (after
`rizer-process-info`); it follows that crate's template almost
unchanged: the `Adapter` trait, `connect` / `peer` / `close`
lifecycle, and the same error-variant taxonomy. (The current
shape exposes encoders via a `_internals` module; the post-ADR-
0017 split will promote them to ordinary public API in a
sans-io sibling.)

References:

- `~/github/erlang/otp/erts/preloaded/src/erlang.erl`:
  - `system_info/1` spec lines 10409-10510
  - `system_flag/2` spec lines 9912-9975
  - `statistics/1` spec lines 9372-9432
  - `memory/0` lines 13018-13035, `memory/1` lines 13062-13099
  - `nodes/0,1,2` lines 11530-11639
- `rizer-cluster::system` (`crates/rizer-cluster/src/system.rs`)
  is prior art: 11 of these keys already typed in a sans-io shape
  for the cluster-toolkit consumer profile. Shapes and per-key
  parsers are borrowed wholesale; consolidation with cluster's
  `system` module is tracked in *Open questions* below.

Tool builders reach for this crate when they need:

- A live observability dashboard that polls `schedulers_online`,
  `memory()`, and `statistics(run_queue)` on an interval.
- A pre-flight check that queries `otp_release` cheaply on
  connect to gate per-item peer-OTP guards in
  `rizer-process-info` and the rest of phase-9.5.
- A cluster explorer that wants the typed VM-wide surface
  alongside the per-process surface from `rizer-process-info`.
- A workload that wants to enable `scheduler_wall_time` /
  `microstate_accounting` for a measurement window and disable
  it afterwards.

## Scope

A single connection type with the BIF wrappers, key enums, typed
result shapes, and a typed error.

### Crate-wide shape

```text
pub struct SystemInfoLive<A: Adapter = DistConnection> { /* private */ }

impl SystemInfoLive<DistConnection> {
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, SystemInfoLiveError>;
}

impl<A: Adapter> SystemInfoLive<A> {
    // ----- system_info -----
    pub fn system_info(
        &mut self,
        key: SystemInfoKey,
    ) -> Result<SystemInfoValue, SystemInfoLiveError>;

    /// Loops `system_info` once per key on the remote, assembles
    /// a `SystemInfo` from the results. N round trips -- the BIF
    /// is single-key-per-call.
    pub fn system_info_many(
        &mut self,
        keys: &[SystemInfoKey],
    ) -> Result<SystemInfo, SystemInfoLiveError>;

    // ----- statistics -----
    pub fn statistics(
        &mut self,
        key: StatisticsKey,
    ) -> Result<StatisticsValue, SystemInfoLiveError>;

    // ----- memory -----
    pub fn memory(
        &mut self,
    ) -> Result<MemorySnapshot, SystemInfoLiveError>;

    /// Single-type variant: `erlang:memory(Type)`.
    pub fn memory_one(
        &mut self,
        ty: MemoryType,
    ) -> Result<u64, SystemInfoLiveError>;

    // ----- nodes -----
    pub fn nodes(
        &mut self,
    ) -> Result<Vec<NodeName>, SystemInfoLiveError>;

    pub fn nodes_filtered(
        &mut self,
        filter: NodeFilter,
    ) -> Result<Vec<NodeName>, SystemInfoLiveError>;

    pub fn nodes_with_info(
        &mut self,
        filter: NodeFilter,
        opts: NodesInfoOptions,
    ) -> Result<Vec<NodeInfo>, SystemInfoLiveError>;

    // ----- system_flag (mutating) -----
    /// Set a VM-wide flag and return its previous value.
    /// Only the typed `SystemFlag` variants are exposed.
    pub fn system_flag(
        &mut self,
        flag: SystemFlag,
    ) -> Result<SystemFlagPrevious, SystemInfoLiveError>;

    // ----- convenience -----
    /// Equivalent to `system_info(SystemInfoKey::SchedulersOnline)`
    /// with the integer cast to u32.
    pub fn schedulers_online(
        &mut self,
    ) -> Result<u32, SystemInfoLiveError>;

    pub fn peer(&self) -> &PeerInfo;
    pub fn close(self);
}
```

### SystemInfoKey enum

The closed set of well-known typed keys, drawn from the spec at
`erts/preloaded/src/erlang.erl::system_info/1` (lines 10409-10510).
Each variant documents its return shape.

```text
pub enum SystemInfoKey {
    // Identity / version
    SystemVersion,         // string()
    OtpRelease,            // string()
    Version,               // string() (ERTS version)
    SystemArchitecture,    // string()
    Machine,               // string()
    DriverVersion,         // string()
    NifVersion,            // string()
    EmuFlavor,             // emu | jit
    EmuType,               // opt | debug | gcov | valgrind | gprof | lcnt | frmptr
    BuildType,             // same set as EmuType

    // Counts / limits
    ProcessCount,          // pos_integer()
    ProcessLimit,          // pos_integer()
    PortCount,             // non_neg_integer()
    PortLimit,             // pos_integer()
    AtomCount,             // pos_integer()
    AtomLimit,             // pos_integer()
    EtsCount,              // pos_integer()
    EtsLimit,              // pos_integer()

    // Schedulers
    Schedulers,            // pos_integer()
    SchedulersOnline,      // pos_integer()
    LogicalProcessors,     // unknown | pos_integer()
    LogicalProcessorsOnline,
    LogicalProcessorsAvailable,
    DirtyCpuSchedulers,    // non_neg_integer()
    DirtyCpuSchedulersOnline,
    DirtyIoSchedulers,
    SmpSupport,            // bool

    // GC defaults / limits (single-value form)
    Wordsize,              // 4 | 8
    HeapSizes,             // [non_neg_integer()]
    Creation,              // integer()

    // Time / lifecycle
    StartTime,             // integer()
    EndTime,               // non_neg_integer()
    TimeCorrection,        // bool
    TimeOffset,            // preliminary | final | volatile
    TimeWarpMode,          // no_time_warp | single_time_warp | multi_time_warp

    // Distribution
    AsyncDist,             // bool (OTP 25.3+)
    KernelPoll,            // bool
    DebugCompiled,         // bool
    ThreadPoolSize,        // non_neg_integer()
}
```

The "interesting but heavy" keys (`allocator`, `cpu_topology`,
`dist_ctrl`, `procs`, `loaded`, `info`, `dist`, `garbage_collection`
defaults, `embedded_3pps`, etc.) are **deferred** with engineering
reasons (see *Out of scope - Deferred*).

### SystemInfoValue enum

```text
pub enum SystemInfoValue {
    String(String),
    Integer(i64),
    UnsignedInteger(u64),
    Boolean(bool),
    EmuFlavor(EmuFlavor),
    BuildKind(BuildKind),         // shared by emu_type / build_type
    LogicalProcessors(Option<u32>), // None = `unknown`
    TimeOffset(TimeOffset),
    TimeWarpMode(TimeWarpMode),
    HeapSizes(Vec<u64>),
}

pub enum EmuFlavor { Emu, Jit }
pub enum BuildKind { Opt, Debug, Gcov, Valgrind, Gprof, Lcnt, Frmptr }
pub enum TimeOffset { Preliminary, Final, Volatile }
pub enum TimeWarpMode { NoTimeWarp, SingleTimeWarp, MultiTimeWarp }
```

### SystemInfo struct

`Option<TypedShape>` for every typed key. `None` = key was not
queried.

```text
pub struct SystemInfo {
    pub system_version: Option<String>,
    pub otp_release: Option<String>,
    pub version: Option<String>,
    pub system_architecture: Option<String>,
    pub machine: Option<String>,
    pub driver_version: Option<String>,
    pub nif_version: Option<String>,
    pub emu_flavor: Option<EmuFlavor>,
    pub emu_type: Option<BuildKind>,
    pub build_type: Option<BuildKind>,

    pub process_count: Option<u64>,
    pub process_limit: Option<u64>,
    pub port_count: Option<u64>,
    pub port_limit: Option<u64>,
    pub atom_count: Option<u64>,
    pub atom_limit: Option<u64>,
    pub ets_count: Option<u64>,
    pub ets_limit: Option<u64>,

    pub schedulers: Option<u64>,
    pub schedulers_online: Option<u64>,
    pub logical_processors: Option<Option<u32>>,
    pub logical_processors_online: Option<Option<u32>>,
    pub logical_processors_available: Option<Option<u32>>,
    pub dirty_cpu_schedulers: Option<u64>,
    pub dirty_cpu_schedulers_online: Option<u64>,
    pub dirty_io_schedulers: Option<u64>,
    pub smp_support: Option<bool>,

    pub wordsize: Option<u64>,
    pub heap_sizes: Option<Vec<u64>>,
    pub creation: Option<i64>,

    pub start_time: Option<i64>,
    pub end_time: Option<u64>,
    pub time_correction: Option<bool>,
    pub time_offset: Option<TimeOffset>,
    pub time_warp_mode: Option<TimeWarpMode>,

    pub async_dist: Option<bool>,
    pub kernel_poll: Option<bool>,
    pub debug_compiled: Option<bool>,
    pub thread_pool_size: Option<u64>,
}
```

`logical_processors*` use `Option<Option<u32>>` to distinguish
"not queried" (`None`) from "queried and got `unknown`"
(`Some(None)`) -- the BIF returns the literal atom `unknown` on
platforms where the count is unavailable.

### StatisticsKey / StatisticsValue

Closed enum of typed keys from `erlang.erl::statistics/1`
(lines 9372-9432).

```text
pub enum StatisticsKey {
    ContextSwitches,            // {non_neg_integer(), 0}
    ExactReductions,            // {non_neg_integer(), non_neg_integer()}
    GarbageCollection,          // {non_neg_integer(), non_neg_integer(), 0}
    Io,                         // {{input, non_neg_integer()}, {output, non_neg_integer()}}
    Reductions,                 // {non_neg_integer(), non_neg_integer()}
    RunQueue,                   // non_neg_integer()
    RunQueueLengths,            // [non_neg_integer()]
    RunQueueLengthsAll,         // [non_neg_integer()]
    TotalActiveTasks,           // non_neg_integer()
    TotalActiveTasksAll,        // non_neg_integer()
    TotalRunQueueLengths,       // non_neg_integer()
    TotalRunQueueLengthsAll,    // non_neg_integer()
    Runtime,                    // {non_neg_integer(), non_neg_integer()}
    SchedulerWallTime,          // [{pos_int(), non_neg, non_neg}] | undefined
    SchedulerWallTimeAll,       // same
    WallClock,                  // {non_neg_integer(), non_neg_integer()}
    ActiveTasks,                // [non_neg_integer()]
    ActiveTasksAll,             // [non_neg_integer()]
}

pub enum StatisticsValue {
    Integer(u64),
    Pair(u64, u64),
    GarbageCollection { number_gcs: u64, words_reclaimed: u64 },
    Io { input: u64, output: u64 },
    IntegerList(Vec<u64>),
    SchedulerWallTime(Option<Vec<SchedulerWallTime>>),  // None = atom `undefined`
}

pub struct SchedulerWallTime {
    pub scheduler_id: u64,
    pub active_time: u64,
    pub total_time: u64,
}
```

`microstate_accounting` is **out of scope** for this crate -- it
is owned by `rizer-msacc-live`, which has the windowed
trigger-and-collect lifecycle that BIF needs. Querying
`statistics(microstate_accounting)` directly is not the recommended
shape; this crate omits it deliberately.

### MemoryType / MemorySnapshot

```text
pub enum MemoryType {
    Total, Processes, ProcessesUsed, System,
    Atom, AtomUsed, Binary, Code, Ets,
}

pub struct MemorySnapshot {
    pub total: Option<u64>,
    pub processes: Option<u64>,
    pub processes_used: Option<u64>,
    pub system: Option<u64>,
    pub atom: Option<u64>,
    pub atom_used: Option<u64>,
    pub binary: Option<u64>,
    pub code: Option<u64>,
    pub ets: Option<u64>,
}
```

`memory()` populates every field from the BIF reply. `memory_one`
returns a single `u64` for one type. The `maximum` type is
**out of scope** -- it requires an instrumented build of ERTS
that production OTP does not ship.

### NodeFilter / NodeInfo

```text
pub enum NodeFilter {
    Visible,
    Hidden,
    Connected,   // visible | hidden
    This,
    Known,
    Multi(Vec<NodeFilter>),  // disjunction of filters per nodes/2
}

pub struct NodesInfoOptions {
    pub connection_id: bool,
    pub node_type: bool,
}

pub enum NodeTypeInfo { Visible, Hidden, This, Known }

pub struct NodeInfo {
    pub name: NodeName,
    pub connection_id: Option<Option<i64>>,  // Some(None) = literal `undefined`
    pub node_type: Option<NodeTypeInfo>,
}
```

### SystemFlag / SystemFlagPrevious

The typed mutating surface. Closed at v0.1; only the flags that
are practically interesting to a tool builder are exposed.

```text
pub enum SystemFlag {
    BacktraceDepth(u32),
    FullsweepAfter(u32),
    SchedulerWallTime(bool),
    MicrostateAccounting(MicrostateAccountingAction),
    SchedulersOnline(u32),
    DirtyCpuSchedulersOnline(u32),
    MultiScheduling(MultiSchedulingBlockState),
    OutstandingSystemRequestsLimit(u32),
}

pub enum MicrostateAccountingAction { TrueAction, FalseAction, Reset }

pub enum MultiSchedulingBlockState {
    Block, Unblock, BlockNormal, UnblockNormal,
}

pub enum SystemFlagPrevious {
    UnsignedInteger(u32),
    Boolean(bool),
    MultiSchedulingState(MultiSchedulingState),
}

pub enum MultiSchedulingState { Blocked, Disabled, Enabled }
```

Other flags (`cpu_topology`, `erts_alloc`, `time_offset`,
`scheduler_bind_type`, `system_logger`, `trace_control_word`,
`min_heap_size`, `min_bin_vheap_size`, `max_heap_size`,
`internal_cpu_topology`, `sequential_tracer`, `reset_seq_trace`,
the undocumented ones) are **deferred** -- each has special-case
shape requirements; v0.1 covers the ergonomic subset.

### Error type

```text
pub enum SystemInfoLiveError {
    Connect(DistBlockingError),
    Adapter(Box<dyn StdError + Send + Sync>),
    UnexpectedReply { call: &'static str, term: Box<Term> },
    DecodeKey {
        call: &'static str,
        key: ErrorKey,
        got: TermDescription,
    },
    RpcEncode(RpcEncodeError),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str },
}

/// Identifies which key family produced a decode error. Cheap to
/// clone; carries the wire atom for `Custom` keys we may add later.
pub enum ErrorKey {
    SystemInfo(SystemInfoKey),
    Statistics(StatisticsKey),
    Memory(MemoryType),
    Nodes,
    SystemFlag(&'static str),  // flag wire name
}
```

Same taxonomy as `rizer-process-info`; differences are limited to
`DecodeKey` carrying a key-family discriminator (mirroring
process-info's `Item`).

### Behavioural guarantees

1. **Stateless reads, narrow writes.** Reads (`system_info`,
   `statistics`, `memory*`, `nodes*`) do not mutate remote state.
   `system_flag` is the only mutating call; it returns the
   previous value so the caller can save / restore.
2. **Reentrant in sequence.** Multiple sequential calls on one
   connection are supported. No one-call-per-instance constraint.
3. **`system_info_many` is N round trips.** The BIF takes one
   key per call; this wrapper loops on the local side rather
   than remote. Callers wanting batched fetches accept the cost.
4. **Single decode error does not invalidate the connection.**
   `DecodeKey` ends the call but leaves `SystemInfoLive` usable.
   Errors at the dist layer (`Adapter`, `Connect`, `NodeDown`)
   *do* invalidate the connection.
5. **Unknown peer atoms surface as `DecodeKey`.** If a newer OTP
   adds a value variant we do not know about (e.g. a new
   `time_warp_mode` atom), the per-key decoder produces
   `DecodeKey` with the unknown atom in `got`. The connection
   stays usable.
6. **`schedulers_online` is sugar.** It performs the same single
   `system_info(schedulers_online)` round trip and casts to u32.

## Out of scope

### Out of domain

- **Per-process queries.** Owned by `rizer-process-info`. The
  scope split is deliberate: per-process and per-VM are distinct
  consumer profiles.
- **Microstate accounting collection windows.** Owned by
  `rizer-msacc-live`. The microstate-accounting flag and its
  windowed lifecycle live there because that crate already
  carries the start/sample/stop sequencing.
- **Salsa, async.** ADRs 0002 / 0003. Layer 5 (I/O-allowed,
  sync). An async wrapper lands as a sibling adapter when a
  consumer demands.
- **Logging.** Foundation rule: return data, don't log.
  Diagnostic info is in `SystemInfoLiveError`.

### Deferred (with engineering reason)

- **`SystemInfoKey::Custom(Atom)` escape hatch.** Querying any
  raw atom and getting a raw `Term` back. Useful for the
  long-tail keys not in the closed enum (`allocator`,
  `cpu_topology`, `dist_ctrl`, `procs`, `info`, `dist`,
  `loaded`, `embedded_3pps`, etc.). *Engineering reason:* each
  of those keys has a non-trivial reply shape worth typing
  properly when a consumer surfaces. Adding a `Custom` variant
  later is non-breaking. The scope-doc design choice to start
  closed forces a deliberate edit when a new key earns inclusion.
- **`erlang:memory(maximum)`.** Requires an instrumented build
  of ERTS that production OTP does not ship. *Engineering
  reason:* no consumer profile uses instrumented builds; if
  one surfaces, the shape is the same `u64` and the
  `MemoryType::Maximum` variant adds non-breakingly.
- **`erlang:memory([Type1, Type2, ...])` list form.** Same
  N-trips-on-the-local-side shape as `system_info_many`; v0.1
  exposes only `memory()` (full snapshot) and `memory_one(Type)`.
  *Engineering reason:* list-form on the BIF side is one
  round trip but constructs an external fun reference for the
  list arg encoding -- adds complexity without typed-value
  payoff over local looping. Lands when a consumer profile
  shows the per-call cost of the loop is the bottleneck.
- **Typed `allocator_*` / `cpu_topology` shapes.** Each has a
  many-keyed proplist or nested-tuple shape that drifts across
  OTP versions. *Engineering reason:* requires the deferred
  multi-OTP-fixture xtask infrastructure
  (`docs/stewardship/multi-otp-fixtures.md`) for a faithful
  typed shape. Lands when a tool-builder surfaces the
  consumer profile.
- **`system_flag` long-tail flags.** `cpu_topology`, `erts_alloc`,
  `time_offset`, `scheduler_bind_type`, `system_logger`,
  `trace_control_word`, `min_heap_size`, `min_bin_vheap_size`,
  `max_heap_size`, `internal_cpu_topology`, `sequential_tracer`,
  `reset_seq_trace`. *Engineering reason:* each has a special
  argument shape; v0.1 covers the ergonomic subset
  (`backtrace_depth`, `fullsweep_after`, `scheduler_wall_time`,
  `microstate_accounting`, `schedulers_online`,
  `dirty_cpu_schedulers_online`, `multi_scheduling`,
  `outstanding_system_requests_limit`).
- **`rizer-system-info-async`.** Async sibling adapter. ADR
  0002 deferral; lands when an async consumer demands.
- **Criterion benchmarks.** Per ADR 0015. The hot path is ETF
  decode; per-key decoding is shallow. *Trigger:* a consumer
  with a high-frequency snapshot workload (sub-second polling
  on a busy node) that pressures wrapper overhead.
- **Per-call read-timeout knob.** v0.1 uses a fixed
  `DEFAULT_RPC_TIMEOUT` (5 seconds) matching the other
  phase-9.5 crates. *Engineering reason:* same tuning case;
  lands when a consumer surfaces a workload that needs to
  deviate.

## Definition of done for v0.1

- `SystemInfoLive::connect`, `system_info`, `system_info_many`,
  `statistics`, `memory`, `memory_one`, `nodes`,
  `nodes_filtered`, `nodes_with_info`, `system_flag`,
  `schedulers_online`, `peer`, `close` implemented as documented.
- `Adapter` trait abstracting the dist control plane (mirrors
  `rizer-process-info::Adapter`); `DistConnection` impl ships;
  test-only mock recorded in `tests/`.
- All key enums (`SystemInfoKey`, `StatisticsKey`, `MemoryType`,
  `NodeFilter`, `SystemFlag`), value enums (`SystemInfoValue`,
  `StatisticsValue`, `SystemFlagPrevious`), and result structs
  (`SystemInfo`, `MemorySnapshot`, `NodeInfo`,
  `SchedulerWallTime`) defined per the shapes above.
- `SystemInfoLiveError` with the variants above; per-error-variant
  unit tests as in `rizer-process-info`.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map` with
  same edges as `rizer-process-info`.
- Unit tests:
  - Key -> wire-atom encoding for every variant (system_info,
    statistics, memory, nodes filter, system_flag).
  - Encoder tests: each public method produces the expected
    `(module, function, args)` `RpcEnvelope`.
  - Per-key decoder tests for every typed key: happy path +
    one malformed input -> `DecodeKey`.
  - `system_info` value parsing per variant: string keys,
    integer keys, boolean keys, enum keys (emu_flavor,
    time_offset, time_warp_mode), `unknown` -> `Some(None)`
    for the logical-processor family.
  - `statistics` value parsing: integer, pair, gc-3-tuple,
    io-nested-tuple, integer-list, scheduler_wall_time
    list-or-undefined.
  - `memory()` proplist parsing: every well-known key, plus
    forward-compat behaviour for unknown keys (silently
    ignored).
  - `nodes_with_info` map decoding: connection_id present /
    absent, node_type per variant.
  - `system_flag` round-trip: encoder produces `{flag, value}`
    arg list, decoder maps reply to typed `SystemFlagPrevious`.
  - Reply unwrapping: every public method's reply variants
    surface correctly.
- Mock-adapter test: a sequence of
  `system_info -> statistics -> memory -> nodes -> system_flag`
  against a recorded mock confirms RPC envelopes are sent in
  order with the right module/function pair each time.
- Integration test against the mise-pinned OTP 28 toolchain:
  spawn an Erlang node, connect, call:
  - `system_info(OtpRelease)` -> assert string starts with `28`
  - `schedulers_online()` -> assert >= 1
  - `memory()` -> assert `total` is `Some` and non-zero
  - `nodes()` -> assert `Vec::is_empty()` (single-node fixture
    has no peers)
  - `nodes_filtered(This)` -> contains the fixture node
  - `system_flag(SchedulerWallTime(true))` -> assert
    `Boolean(false | true)` (previous state)
  - `statistics(RunQueue)` -> assert `Integer(_)` non-negative
- No separate oracle file. Per ADR 0016 (adapter-crate oracle
  carve-out), the wire-format oracle is owned by `rizer-etf`.
- All five gates green (build, test, clippy, fmt, check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated from
  `candidate` to `v0.1 ready`.

## Trust model

Same as `rizer-process-info`: the remote node is one the user
chose to connect to, authenticated via cookie at the dist layer.
Same-access caveat applies. `system_flag` mutates remote state;
the caller is expected to know which flags they are flipping
(the BIF itself enforces argument validity and surfaces
`badarg` as `UnexpectedReply` for misuse).

## Performance budget

- Workload: low-frequency polling of VM-wide counters (every
  N seconds, typical N=5..60). Per-call cost is dominated by
  the ETF decode of the reply (a few atoms / integers).
- Budget: per-call wrapper overhead under 100 microseconds at
  typical reply sizes. Snapshot interval is workload-driven,
  not crate-driven.
- Memory: O(reply size). No reply is more than a few KiB at
  the typed surfaces this crate exposes (`allocator` /
  `dist_ctrl` long-tail keys are deferred).
- "Don't be embarrassing": `memory()` + `statistics(run_queue)`
  + `system_info(schedulers_online)` once per second on a busy
  node delivers without the wrapper becoming the bottleneck.
- Benchmarks: deferred per ADR 0015.

## Test strategy

- **Unit tests** for key->atom encoding, per-key decoders
  (happy + malformed), reply unwrapping, and per-error-variant
  coverage.
- **Mock-adapter test** confirms call sequencing across
  multiple BIF families on one connection.
- **Real-fixture integration test** against the mise-pinned
  OTP 28: connect, exercise every public method with at least
  one representative argument. Per ADR 0016, no separate
  oracle file.
- **No fuzz target.** Wire-format fuzzing is owned by
  `rizer-etf`; per-key decoders are mechanical extracts from
  typed sub-shapes.
- **No proptest at v0.1.** Key sets are small enough to
  enumerate; per-byte property tests live in upstream parsers.

## Runtime stance

I/O-allowed (Layer 5): owns a `DistConnection` (blocking I/O).
Std-only plus `rizer-symbols`, `rizer-etf`, `rizer-rpc`,
`rizer-erldist`, `rizer-erldist-blocking`, and `thiserror`. No
tokio, no async-std, no salsa, no logging. `Send` (the
underlying adapters are `Send`); not `Sync` (one consumer per
connection).

## Open questions

1. **Consolidation with `rizer-cluster::system`.** The cluster
   crate's `system.rs` typed 11 of these keys in a sans-io
   shape (`(PendingId, DistMessage, ReplyParser<T>)` triples).
   This crate ships a focused, I/O-driving wrapper covering
   broader surface.

   **Status (2026-05-10).** Same situation as
   `rizer-process-info`'s open question 1: the
   infrastructure trigger fired, but the shape divergence
   (different SystemInfoKey variant set, different value
   enum shape) and the layer boundary (sans-io triples vs
   I/O-driving) make the work bigger than "focused
   refactor." `rizer-explorer` consumes cluster's types.

   **Revised trigger to act.** Defer until
   `rizer-app-runtime` ships, then consolidate all three
   duplicated pairs (`-process-info` /
   `cluster::process`, `-system-info` /
   `cluster::system`, `-app-runtime` / `cluster::app`)
   in one focused refactor. One canonical-shape decision
   for all three pairs is cleaner than three incremental
   moves. Layer rule permits the move now (cluster is
   layer 6, this crate is layer 5).
2. **`Custom(Atom)` escape hatch.** See *Deferred*. Worth
   surfacing for v0.2? Trigger: a tool builder surfaces a key
   that does not warrant inclusion in the typed enum yet
   benefits from query support.
3. **`scheduler_wall_time` reply-shape divergence.** The OTP spec at
   `erlang.erl:9952-9954` documents `system_flag(scheduler_wall_time,
   Boolean)` as returning a `boolean()` previous value. The realotp
   integration test surfaces a 2-tuple instead -- the BIF traps to
   `erts_internal:system_flag_scheduler_wall_time/1`
   (`bif.c:5164-5166`), which calls `kernel_refc:scheduler_wall_time/1`
   (a gen_server) whose reply shape carries more than the bare
   boolean. Same-shape divergence may apply to other trap-based
   flags. v0.1 documents the divergence and uses `BacktraceDepth`
   (a direct flag) in the realotp test. Trigger to act: a consumer
   surfaces a workload that needs the actual previous boolean for
   `scheduler_wall_time`. At that point we either decode the
   2-tuple form, file an OTP issue against the spec, or both.
4. **`system_info_many` ergonomics.** The N-round-trip cost is
   well documented but a consumer that loops over 30 keys
   accepts 30 round trips. A tighter shape would be a
   `system_info_remote_loop` that ships an Erlang fun, but
   per the cluster::system module doc this depends on
   `Term::Export` being wire-correct for external fun
   references -- a non-trivial dependency. Revisit if a
   consumer surfaces a hot-path snapshot workload.

## Notes on design choices

- **Connection-owning, not borrowing.** Same reasoning as the
  prior phase-9.5 crates. v0.1 keeps the connection-owning
  shape for symmetry; a shared-connection abstraction earns
  its place when a consumer surfaces multi-wrapper composition.
- **Closed key enums at v0.1.** Forty-plus combined variants
  across `SystemInfoKey` / `StatisticsKey` / `MemoryType`;
  growing them as new OTP minor releases ship items is
  acceptable churn. Closed means the typed-value decoder is
  also closed; the `Custom(Atom) -> Term` escape hatch is
  deferred deliberately so v0.1 ships with type guarantees.
- **`SystemInfoValue` / `StatisticsValue` are unions.** Each
  key returns one of a small set of shapes (string, integer,
  bool, enum). A typed-key-yields-typed-value pairing is the
  natural shape; consumers pattern-match on the value enum
  arm matching their key. For `system_info_many`, the
  per-key dispatch deposits values into the typed
  `SystemInfo` struct directly.
- **`SystemFlag` is closed at v0.1.** Long-tail flags are
  deferred (see *Out of scope*). The flag set covers the
  common observability use cases (enable
  `scheduler_wall_time` / `microstate_accounting` for a
  measurement window, tune `backtrace_depth` /
  `fullsweep_after`, change `schedulers_online` /
  `dirty_cpu_schedulers_online` for capacity tests, block
  scheduling for static-state inspection).
- **`schedulers_online` ships in this crate.** It is
  `system_info(schedulers_online)` with a u32 cast; no extra
  round trip vs the typed read. Splitting it out would
  duplicate the wire shape across two crates.
- **`statistics(microstate_accounting)` not exposed.** Owned
  by `rizer-msacc-live`. Tool builders that want microstate
  data reach for the windowed-sample API there; querying it
  raw via this crate would invite misuse (forgetting to
  enable the flag first, missing the window arithmetic).
- **`Layer 5` not `Layer 6`.** Same reasoning as
  `rizer-process-info`: this crate owns a `DistConnection`
  directly and is adapter-flavoured. Layer 6 (`rizer-cluster`)
  is the analysis-and-toolkit tier that *consumes* adapters.
