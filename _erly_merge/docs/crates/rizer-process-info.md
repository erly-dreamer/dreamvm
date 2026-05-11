# rizer-process-info

Status: ready (pre-ADR-0017 shape; sans-io / -live split anticipated)
Release: v0.1
Layer: 5 (current shape, depends on `rizer-symbols`, `rizer-etf`,
`rizer-rpc`, `rizer-erldist`, `rizer-erldist-blocking`).
Post-ADR-0017 split: sans-io codec stays at this crate name and
moves to layer 4 (drops `rizer-erldist-blocking`); a new
`rizer-process-info-live` sibling at layer 5 carries the
`ProcessInfoLive` client.
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md`
default; items `parent` (OTP 25+), `async_dist` (OTP 25.3+),
`label` (OTP 27.2+), and `priority_messages` (OTP 28+) raise
`badarg` on older peers and surface as `UnexpectedReply`)

## What this crate is

A typed live wrapper over `erlang:process_info/1,2` and
`erlang:processes/0`. A tool builder calls
`ProcessInfoLive::info(&pid)` and gets back a typed
[`ProcessInfo`] with optional fields per requested item, or
`Ok(None)` when the process is dead -- without hand-assembling
RPC envelopes or per-key term decoding.

The component pieces already exist in the toolbox:

- `rizer-rpc` builds `rpc:call` envelopes targeting
  `erlang:process_info/2` and `erlang:processes/0`.
- `rizer-erldist-blocking` carries those envelopes over
  distribution.

What this crate adds is the glue: the typed [`Item`] enum that
maps onto every entry of OTP's `pi_args[]` table
(`erts/emulator/beam/erl_bif_info.c:813-855`), the per-item
return-shape decoder, the `[]`-vs-`undefined` quirk for
`registered_name` (documented at
`erl_bif_info.c:1605-1620`), and a connection type that owns
the dist control plane across many sequential queries.

This is a runtime-only query crate -- no on-disk format, no
static parser counterpart. It is the second runtime-only
phase-9.5 crate (after the trigger-and-collect adapters
`rizer-trace-live`, `rizer-instrument-live`, `rizer-msacc-live`)
and follows the instrument-live template almost unchanged: the
`Adapter` trait, `connect()` / `peer()` / `close()` lifecycle,
and the same error-variant taxonomy. (The current shape exposes
encoders via a `_internals` module; the post-ADR-0017 split will
promote them to ordinary public API in a sans-io sibling.)

References:

- `~/github/erlang/otp/erts/emulator/beam/erl_bif_info.c`:
  - `pi_args[]` (lines 813-855): the full 41-entry item table
    including the `{dictionary, Key}` tuple-form.
  - `pi_1_keys[]` (lines 1007-1025): the 17-item default set
    `process_info/1` returns.
  - `process_info_aux` (lines ~1605-1620): the
    `registered_name` quirk verbatim from the OTP source.
- `~/github/erlang/otp/erts/preloaded/src/erlang.erl`:
  `process_info/1,2` and `processes/0` specs.
- `rizer-cluster::process` (`crates/rizer-cluster/src/process.rs`)
  is prior art: 23 of the 41 items already typed and
  parsed for the cluster-toolkit consumer profile. The shapes
  and per-item parsers are borrowed wholesale; consolidation
  with cluster's process module is tracked in *Open
  questions* below.

Tool builders reach for this crate when they need:

- A live observability dashboard that snapshots every
  process's `message_queue_len` / `memory` / `reductions` on
  an interval to flag runaway mailboxes or memory regressions.
- A diagnostic harness that captures `current_stacktrace` /
  `messages` / `dictionary` for a specific PID under
  investigation.
- A building block under the cluster explorer or a similar
  multi-purpose tool that walks every process by pid and
  pulls a focused subset of items.
- A health probe that polls `is_process_alive` plus `status`
  on a watchdog set of supervisor pids.

## Scope

A single connection type with the BIF wrappers, an Item enum,
typed result shapes, and a typed error.

### Crate-wide shape

```text
pub struct ProcessInfoLive<A: Adapter = DistConnection> { /* private */ }

impl ProcessInfoLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for queries.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, ProcessInfoLiveError>;
}

impl<A: Adapter> ProcessInfoLive<A> {
    /// Query `erlang:process_info(Pid)` -- the default 17-item set.
    /// Returns `Ok(None)` if the process is dead (BIF returns the
    /// atom `undefined`).
    pub fn info(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<ProcessInfo>, ProcessInfoLiveError>;

    /// Query `erlang:process_info(Pid, [Item, ...])` for a specific
    /// subset of items. Order in `items` is preserved on the wire;
    /// the reply is decoded into the corresponding `ProcessInfo`
    /// fields. Returns `Ok(None)` if the process is dead.
    pub fn info_items(
        &mut self,
        pid: &Pid,
        items: &[Item],
    ) -> Result<Option<ProcessInfo>, ProcessInfoLiveError>;

    /// Enumerate live processes via `erlang:processes()`. Returns
    /// the full pid list verbatim from the remote BIF; pairs
    /// naturally with [`info`] for "info on every process" workloads.
    pub fn list_processes(&mut self) -> Result<Vec<Pid>, ProcessInfoLiveError>;

    /// Peer info / negotiated dist flags, mirrored from the
    /// underlying `DistConnection` for diagnostic output.
    pub fn peer(&self) -> &PeerInfo;

    /// Explicit close. Equivalent to letting `ProcessInfoLive`
    /// drop; surfaced for symmetry with `rizer-erldist-blocking`.
    pub fn close(self);
}
```

### Item enum

The full 41-entry set from `pi_args[]`, in declaration order.
Each variant carries a doc-comment naming its return shape and
peer-OTP availability.

```text
pub enum Item {
    RegisteredName,        // atom() | [] (single-call quirk)
    CurrentFunction,       // {M, F, A} | undefined
    InitialCall,           // {M, F, A}
    Status,                // exiting | garbage_collecting | waiting
                           //   | running | runnable | suspended
    Messages,              // [Term]               -- expensive
    MessageQueueLen,       // non_neg_integer()
    Links,                 // [Pid | Port]
    Monitors,              // [{process | port, Pid | {Name, Node}}]
    MonitoredBy,           // [Pid | Port | NifResource]
    Dictionary,            // [{Term, Term}]       -- expensive
    DictionaryKey(Term),   // {dictionary, Key} tuple form
    TrapExit,              // bool
    ErrorHandler,          // atom() (module name)
    HeapSize,              // non_neg_integer() (words)
    StackSize,             // non_neg_integer() (words)
    Memory,                // non_neg_integer() (bytes)
    GarbageCollection,     // [{atom(), Term}]
    GroupLeader,           // Pid
    Reductions,            // non_neg_integer()
    Priority,              // low | normal | high | max
    Trace,                 // integer (bitmask; internal)
    Binary,                // [{Id, Size, RefCount}] -- expensive
    SequentialTraceToken,  // [] | token term
    Catchlevel,            // non_neg_integer() (internal)
    Backtrace,             // binary()             -- expensive
    LastCalls,             // false | [{M, F, A}]
    TotalHeapSize,         // non_neg_integer() (words)
    Suspending,            // [{Pid, ActiveCount, OutstandingCount}]
    MinHeapSize,           // non_neg_integer() (words)
    MinBinVheapSize,       // non_neg_integer() (words)
    MaxHeapSize,           // map of {size, kill, error_logger,
                           //   include_shared_binaries}
    CurrentLocation,       // {M, F, A, [{file, F}, {line, L}]}
    CurrentStacktrace,     // [{M, F, A, Loc}]
    MessageQueueData,      // off_heap | on_heap
    GarbageCollectionInfo, // proplist (raw Term in v0.1)
    MagicRef,              // [magic-ref binary terms]
    FullsweepAfter,        // non_neg_integer()
    Parent,                // Pid | undefined         (OTP 25+)
    AsyncDist,             // bool                    (OTP 25.3+)
    Label,                 // Term | undefined        (OTP 27.2+)
    PriorityMessages,      // bool                    (OTP 28+)
}
```

### ProcessInfo struct

A struct of `Option<TypedShape>` fields. A field is `Some` iff
the corresponding [`Item`] was queried (via `info` or
`info_items`) and the BIF returned a value for it.

```text
pub struct ProcessInfo {
    pub registered_name: Option<Atom>,           // None when unregistered
    pub current_function: Option<Mfa>,           // -- None when remote returns `undefined`
    pub initial_call: Option<Mfa>,
    pub status: Option<ProcessStatus>,
    pub messages: Option<Vec<Term>>,
    pub message_queue_len: Option<u64>,
    pub links: Option<Vec<LinkTarget>>,
    pub monitors: Option<Vec<MonitorTarget>>,
    pub monitored_by: Option<Vec<MonitorBy>>,
    pub dictionary: Option<Vec<(Term, Term)>>,
    pub dictionary_keys: Vec<DictionaryEntry>,   // {dictionary, K} queries (multi)
    pub trap_exit: Option<bool>,
    pub error_handler: Option<Atom>,
    pub heap_size: Option<u64>,
    pub stack_size: Option<u64>,
    pub memory: Option<u64>,
    pub garbage_collection: Option<GarbageCollection>,
    pub group_leader: Option<Pid>,
    pub reductions: Option<u64>,
    pub priority: Option<ProcessPriority>,
    pub trace: Option<u64>,
    pub binary: Option<Vec<BinaryRef>>,
    pub sequential_trace_token: Option<Term>,
    pub catchlevel: Option<u32>,
    pub backtrace: Option<Vec<u8>>,
    pub last_calls: Option<LastCalls>,
    pub total_heap_size: Option<u64>,
    pub suspending: Option<Vec<Suspending>>,
    pub min_heap_size: Option<u64>,
    pub min_bin_vheap_size: Option<u64>,
    pub max_heap_size: Option<MaxHeapSize>,
    pub current_location: Option<MfaLocation>,
    pub current_stacktrace: Option<Vec<StackFrame>>,
    pub message_queue_data: Option<MessageQueueData>,
    pub garbage_collection_info: Option<Term>,   // deferred: typed proplist
    pub magic_ref: Option<Vec<Term>>,
    pub fullsweep_after: Option<u32>,
    pub parent: Option<Option<Pid>>,             // Some(None) means BIF returned `undefined`
    pub async_dist: Option<bool>,
    pub label: Option<Option<Term>>,             // Some(None) means BIF returned `undefined`
    pub priority_messages: Option<bool>,
}

pub enum ProcessStatus { Exiting, GarbageCollecting, Waiting,
    Running, Runnable, Suspended }

pub enum ProcessPriority { Low, Normal, High, Max }

pub enum MessageQueueData { OffHeap, OnHeap }

pub struct Mfa { pub module: Atom, pub function: Atom, pub arity: u8 }

pub struct MfaLocation { pub mfa: Mfa, pub file: Option<String>,
    pub line: Option<u64> }

// Distinct from MfaLocation: stack-trace frames carry arity OR a
// captured arglist per `erlang.erl::stack_item/0` (lines 8440-8445).
pub enum StackFrameArity { Arity(u8), Args(Vec<Term>) }
pub struct StackFrame { pub module: Atom, pub function: Atom,
    pub arity: StackFrameArity, pub file: Option<String>,
    pub line: Option<u64> }

pub enum LinkTarget { Pid(Pid), Port(Port) }

// Per `erlang.erl:8420-8422`, the inner union is shared across both
// `process` and `port` tags: `pid() | port() | {RegName, Node}`.
pub enum MonitorTarget {
    Process(Pid),
    ProcessName { name: Atom, node: Atom },
    Port(Port),
    PortName { name: Atom, node: Atom },
}

pub enum MonitorBy { Pid(Pid), Port(Port), Other(Term) }

pub struct GarbageCollection { /* known proplist keys typed,
    unknown keys preserved as Vec<(Atom, Term)> */ }

pub struct MaxHeapSize {
    pub size: u64,
    pub kill: bool,
    pub error_logger: bool,
    pub include_shared_binaries: bool,
}

pub struct BinaryRef { pub id: u64, pub size: u64, pub ref_count: u64 }

pub enum LastCalls { Disabled, Enabled(Vec<Mfa>) }

pub struct Suspending { pub pid: Pid, pub active: u64, pub outstanding: u64 }

pub struct DictionaryEntry { pub key: Term, pub value: Term }
```

### Error type

```text
pub enum ProcessInfoLiveError {
    /// Connect / dist-handshake failure during `connect`.
    Connect(DistBlockingError),
    /// Mid-call control-plane error from the underlying adapter.
    Adapter(Box<dyn StdError + Send + Sync>),
    /// RPC reply was an unexpected shape (e.g. `{badrpc, {EXIT, _}}`
    /// from a `badarg` for an unknown item, or a malformed proplist).
    UnexpectedReply { call: &'static str, term: Box<Term> },
    /// Per-item decoder rejected the value -- the proplist arrived
    /// but a specific item's value did not match its declared shape
    /// (e.g. `status` was an atom outside the documented six).
    DecodeItem {
        call: &'static str,
        item: Item,
        got: TermDescription,
    },
    /// Local `Rpc` state machine refused the encoding (only fires
    /// for `creation == 0`, which the wire layer never produces).
    RpcEncode(RpcEncodeError),
    /// Round-trip exceeded the per-call timeout.
    RpcTimeout { call: &'static str },
    /// Dist channel closed before the reply arrived.
    NodeDown { call: &'static str },
}
```

### Behavioural guarantees

1. **Stateless on the remote.** Neither BIF mutates remote
   state. There is no cleanup RPC; dropping `ProcessInfoLive`
   only closes the dist socket.
2. **Reentrant in sequence.** Multiple sequential `info()` /
   `info_items()` / `list_processes()` calls on the same
   `ProcessInfoLive` are supported. There is no
   one-call-per-instance compile-time constraint.
3. **`undefined` (dead process) -> `Ok(None)`.** When the BIF
   returns the atom `undefined` (the entire reply, not a
   per-item value), the wrapper returns `Ok(None)`. Consumers
   distinguish dead from "alive but no data for this item"
   without inspecting raw terms.
4. **Per-item `undefined` -> field stays `None`.** When the
   list reply contains an `undefined` element in place of a
   `{Item, Value}` tuple (the BIF surfaces this for some items
   when the value is unknown -- e.g. `current_function` of a
   process that has not yet entered any function), the
   corresponding `ProcessInfo` field stays `None`.
5. **`registered_name` quirk preserved.** Single-item
   `info_items(pid, &[Item::RegisteredName])` -> the BIF
   returns the bare atom or `[]` (no envelope -- documented
   at `erl_bif_info.c:1605-1620`); the wrapper handles both
   shapes and surfaces `registered_name = Some(atom)` or
   `None` as appropriate. List queries see the
   `{registered_name, []}` form and decode it equivalently.
6. **Items not on the peer are `UnexpectedReply`.** Querying
   `Item::Label` against an OTP 26 peer raises `badarg` on
   the remote, surfacing as `{badrpc, {EXIT, _}}` -> typed as
   `UnexpectedReply`. v0.1 does not pre-gate by peer-OTP
   version. (See *Open questions* for the trigger to
   add per-item peer-OTP guards.)
7. **Decode errors do not invalidate the connection.** A
   `DecodeItem` error -- proplist arrived but a value did not
   match its declared shape -- ends the call but leaves
   `ProcessInfoLive` usable. The next call starts cleanly.
   Errors at the dist layer (`Adapter`, `Connect`,
   `NodeDown`) *do* invalidate the connection.
8. **No silent option fix-up.** Items are forwarded verbatim
   (atom or `{dictionary, Key}` tuple). The BIF's own guards
   are the source of truth for what is a valid item.

## Out of scope

### Out of domain

- **Multi-pid batched queries on the wire.** The BIF takes
  one Pid per call; bulk querying is "N sequential calls" by
  the underlying API. A consumer that wants
  list-of-pids-to-list-of-infos composes
  `list_processes()` with a loop over `info()`. v0.1 does
  not synthesize a bulk shape because there is no underlying
  bulk BIF; doing so would hide the per-call cost.
- **Streaming partial results.** `process_info/2` returns a
  monolithic proplist; OTP exposes no streamed shape.
  Synthesising one would mean per-item RPCs, which is
  strictly slower. Consumer-side: if reply size pressures
  memory for one process, partition by `items`.
- **Aggregation / classification across processes.** "Top
  N by reductions" / "processes with mailbox > 1000" /
  "supervision tree walk" are tool-builder code on top of
  this crate, not crate features. `rizer-supervisor` is the
  planned phase-9.5 sibling for the supervision-tree shape.
- **Filtering on the remote.** `processes/0` returns every
  pid; OTP exposes no built-in filter. Consumers filter
  client-side after `info_items` per-pid lookups.
- **`erlang:registered/0`, `erlang:whereis/1`,
  `erlang:is_process_alive/1`.** These are name-table /
  liveness queries, naturally adjacent. The roadmap places
  them in `rizer-cluster` (today) and a future
  `rizer-global` / cluster-name-services crate. v0.1 of
  this crate stays focused on `process_info` + the
  `processes/0` it pairs with.
- **Salsa, async.** ADR 0002 / 0003. Layer 5 (I/O-allowed,
  sync). An async wrapper lands as a sibling adapter when a
  consumer demands.
- **Logging.** Foundation rule: return data, don't log.
  Diagnostic info is in `ProcessInfoLiveError`.

### Deferred (with engineering reason)

- **Typed `garbage_collection_info` proplist.** The BIF
  returns a many-keyed proplist whose surface drifts across
  OTP versions (heap/old-heap/bin-vheap/mbuf-size/... per
  OTP 26-28). v0.1 surfaces it as raw `Term`. *Engineering
  reason:* a faithful typed shape needs differential
  fixtures across the supported peer-OTP range to lock the
  key set; the deferred multi-OTP-fixture xtask
  infrastructure (`docs/stewardship/multi-otp-fixtures.md`)
  is the natural prerequisite. Lands when the multi-OTP
  fixture work materialises here.
- **Typed `messages` / `dictionary` per-element decoding
  helpers.** Each value is an arbitrary user-domain term;
  there is nothing to type. v0.1 surfaces them as
  `Vec<Term>` / `Vec<(Term, Term)>`. *Engineering reason:*
  consumer-domain decoders are out of scope for the BIF
  wrapper.
- **`magic_ref` typed binary surface.** Magic-ref binaries
  are an internal NIF reference shape; the BIF returns a
  list of opaque binaries. v0.1 surfaces them as
  `Vec<Term>`. *Engineering reason:* no public consumer
  surface treats them as anything other than opaque.
- **`rizer-process-info-async`.** Async sibling adapter.
  ADR 0002 deferral; lands when an async consumer demands.
- **Criterion benchmarks.** Per ADR 0015. The hot path is
  ETF decode of the proplist; per-item decoding is shallow.
  *Trigger:* a consumer with a high-frequency snapshot
  workload (per-process per-second polling on a 100k+
  process node) that pressures wrapper overhead.
- **Per-call read-timeout knob.** v0.1 uses a fixed
  `DEFAULT_RPC_TIMEOUT` (5 seconds) matching
  instrument-live. *Engineering reason:* same tuning case
  applies; lands when a consumer surfaces a workload that
  needs to deviate.
- **Per-item peer-OTP gating.** v0.1 forwards every item to
  the BIF and lets the BIF surface `badarg` for items the
  peer does not support. A pre-gate that rejects
  `Item::Label` on `peer.otp_release < 27` would save one
  round trip per call. *Engineering reason:* peer
  identification at the dist layer surfaces a flag set, not
  a precise OTP release; reliable gating wants `system_info`
  to be wired up first (a sibling crate). Lands when
  `rizer-system-info` ships and a consumer wants the
  pre-flight check.

## Definition of done for v0.1

- `ProcessInfoLive::connect`, `info`, `info_items`,
  `list_processes`, `peer`, `close` implemented as
  documented.
- `Adapter` trait abstracting the dist control plane (mirrors
  `rizer-instrument-live::Adapter`); `DistConnection` impl
  ships; test-only mock recorded in `tests/`.
- `Item`, `ProcessInfo`, all helper sum / struct types, and
  `ProcessInfoLiveError` defined per the shapes above. All
  41 items wired through encoder + decoder; the deferred
  items (`garbage_collection_info`, `magic_ref`) decode to
  `Term`.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map` with
  explicit edges to `rizer-rpc` (4),
  `rizer-erldist-blocking` (5, same-layer per ADR 0009),
  `rizer-erldist` (4), `rizer-symbols` (1), `rizer-etf` (2).
- Unit tests:
  - Item -> atom / `{dictionary, K}` tuple encoding for every
    variant.
  - Encoder tests: default-keys (`info`) -> `Term::Nil` /
    omitted second arg; explicit-keys (`info_items`) ->
    proper list of atoms / dictionary tuples.
  - Per-item decoder tests for each of the 41 items: happy
    path + at least one malformed input -> `DecodeItem`.
  - Reply unwrapping: `undefined` -> `Ok(None)`, list ->
    decoded `ProcessInfo`, anything else -> `UnexpectedReply`.
  - `registered_name` quirk: list-form `{registered_name, []}` ->
    `None`, list-form `{registered_name, atom}` -> `Some(atom)`.
    The wrapper always sends list-form on the wire (even
    single-element queries), so the bare-atom / bare-`[]`
    single-call return shapes from `erl_bif_info.c:1605-1620`
    are unreachable through the public API. The internal
    decoder still tolerates both for completeness.
  - Per-error-variant unit tests (`UnexpectedReply`,
    `DecodeItem`, `RpcEncode`, `RpcTimeout`, `NodeDown`,
    `Adapter`).
  - Mock-adapter test: a sequence of `list_processes` ->
    `info` -> `info_items` against a recorded mock confirms
    RPC envelopes are sent in order.
- Integration test against the mise-pinned OTP 28 toolchain:
  spawn an Erlang escript that boots a small named node,
  connect, call `list_processes()` -> assert non-empty list
  containing at least the expected init / kernel-sup / etc.
  pids, call `info(some_known_pid)` -> assert `status`,
  `priority`, `current_function` populated, call
  `info_items(some_known_pid, &[Item::Label])` -> on OTP 28
  the call succeeds (label is supported); call
  `info(dead_pid)` -> `Ok(None)`.
- No separate oracle file. Per ADR 0016 (adapter-crate
  oracle carve-out), the wire-format oracle is owned by
  `rizer-etf`. This crate's added value is per-item
  decoding (covered by unit tests with golden ETF inputs)
  and lifecycle wrapping (covered by the integration test).
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated from
  `candidate` to `v0.1 ready`.

## Trust model

The remote node is a BEAM the user has chosen to connect to,
authenticated via cookie at the dist layer. Same-access
caveat applies. Both `process_info` and `processes` are
read-only; no remote state is mutated. RPC replies are
typed-error-mapped (no panics on malformed remote
responses).

## Performance budget

- Workload: a snapshot of one or several specific PIDs every
  N seconds (typical: focused-process inspection); or
  walking every PID once per minute for a low-frequency
  observability sweep. Per-call cost is dominated by:
  1. The BIF on the remote (per-item gather; expensive
     items like `messages` / `dictionary` walk the mailbox
     / process dict).
  2. ETF decode of the reply, owned by `rizer-etf`.
  3. Per-item decoding in this crate.
- Budget: per-call wrapper overhead under 200 microseconds
  at typical reply sizes (default 17-item set, no
  expensive items). The dominant cost is the ETF decode.
  Snapshot interval is workload-driven, not crate-driven.
- Memory: O(reply size). The decoder allocates the full
  `ProcessInfo` value plus any owned `Vec<Term>` for
  `messages` / `dictionary`. v0.1 does not stream.
- "Don't be embarrassing": `list_processes` followed by
  `info_items(pid, &[Item::MessageQueueLen, Item::Memory])`
  for every pid on a 10k-process node delivers without the
  wrapper becoming the bottleneck (the dominant cost is
  N round trips on the dist channel).
- Benchmarks: deferred per ADR 0015. Trigger: a consumer
  with a sustained-snapshot workload that pressures wrapper
  overhead.

## Test strategy

- **Unit tests** for item encoding (golden ETF construction
  per item), per-item decoding (happy + malformed), reply
  unwrapping, the `registered_name` quirk in both single
  and list forms, and per-error-variant coverage.
- **Mock-adapter test** confirms call sequencing and
  per-call independence.
- **Real-fixture integration test** against the mise-pinned
  OTP 28: connect, exercise `list_processes`, `info`, and
  `info_items` with a representative item subset. Per
  ADR 0016, no separate oracle file; the format-decoder
  bias risk is owned by `rizer-etf`.
- **No fuzz target.** Wire-format fuzzing is owned by
  `rizer-etf`; per-item decoders are mechanical extracts
  from typed sub-shapes.
- **No proptest at v0.1.** Item combinatorics are small
  enough to enumerate; per-byte property tests live in the
  upstream parsers.

## Runtime stance

I/O-allowed (Layer 5): owns a `DistConnection` (blocking
I/O). Std-only plus `rizer-symbols`, `rizer-etf`,
`rizer-rpc`, `rizer-erldist`, `rizer-erldist-blocking`, and
`thiserror`. No tokio, no async-std, no salsa, no logging.
`Send` (the underlying adapters are `Send`); not `Sync`
(one consumer per connection, by design).

## Open questions

1. **Consolidation with `rizer-cluster::process`.** The
   cluster crate's `process.rs` typed 23 of the 41 items in
   a sans-io shape (returns
   `(PendingId, DistMessage, ReplyParser<T>)` triples for
   composition with cluster's other introspection verbs).
   This crate ships a focused, I/O-driving wrapper covering
   all 41 items. The naming asymmetry alone signals where
   the consolidation goes: this crate's `MonitorTarget`,
   `Mfa` + `MfaLocation` (split for the
   integer-arity-vs-located-frame distinction surfaced by
   the chunk-boundary review), `LinkTarget`, and typed
   `GarbageCollection` / `MaxHeapSize` are sharper than
   cluster's `MonitorInfo` / `ProcessInfoMfa` / raw-Term
   garbage_collection. Cluster's `process.rs` also covers
   `registered/0`, `whereis/1`, and `is_process_alive/1`,
   which the scope decision here intentionally declined --
   their natural home is `rizer-global` / cluster-name-
   services per the roadmap.

   **Status (2026-05-10).** The infrastructure trigger
   (a second runtime-only-query crate -- `rizer-system-info`
   -- shipping with the same Adapter pattern) fired, but
   investigation showed the work is bigger than the prior
   "focused refactor" framing implied. The shape divergence
   is not just naming: cluster has different abstractions
   (`ProcessInfoMfa` conflates what we split into `Mfa` +
   `MfaLocation`; cluster's `MonitorInfo` has a different
   inner union than `MonitorTarget`), and the API contracts
   differ at the layer boundary (sans-io triples vs
   I/O-driving connection). `rizer-explorer` (Layer 9)
   pulls cluster's types directly, so moving cluster
   forces explorer follow-up.

   **Revised trigger to act.** Wait for `rizer-app-runtime`
   to ship (the next phase-9.5 runtime-only-query crate),
   at which point we will have three duplicated pairs
   (cluster::process / -process-info; cluster::system /
   -system-info; cluster::app / -app-runtime). Consolidate
   all three in one focused refactor that makes a single
   canonical-shape decision (probably: live-wrapper crates
   own the canonical types; cluster delegates and adapts
   its sans-io return shapes via thin wrappers). One
   refactor with one decision lands cleaner than three
   incremental moves with re-decisions in flight. Layer
   rule already permits the move (cluster is layer 6,
   this crate is layer 5).
2. **Per-item peer-OTP guards.** See *Deferred* section.
   Worth the extra round-trip-free check? Lands when
   `rizer-system-info` exists -- which is the next
   phase-9.5 pick per `docs/process/plan.md` *Now*, so
   this question becomes implementable rather than blocked
   on the sibling crate's existence.
3. **`processes/0` filter / paginated variants.** A
   100k-process node returns a 100k-element list, often
   only to be discarded after one client-side filter pass.
   `erlang:processes/0` exposes no filter; a future
   `processes_iter` BIF (none in OTP 28) would close the
   gap. v0.1 returns the verbatim list. Revisit if BEAM
   adds a streaming variant or if a consumer surfaces a
   workload pressured by full-list materialisation.

## Notes on design choices

- **Connection-owning, not borrowing.** Same reasoning as
  the prior phase-9.5 crates (`rizer-trace-live`,
  `rizer-instrument-live`, `rizer-msacc-live`). v0.1 keeps
  the connection-owning shape for symmetry; a
  shared-connection abstraction earns its place when a
  consumer surfaces multi-wrapper composition.
- **`Item` enum is closed at v0.1.** Forty-one variants;
  growing the enum as new OTP minor releases ship items is
  acceptable churn. An open enum
  (`Item::Standard(StandardItem) | Item::Other(Atom)`)
  would let consumers query items the wrapper does not
  yet know about, but the return-shape decoder still has
  to be closed (we do not know how to type unknown items'
  values). Keeping the enum closed forces a deliberate
  scope-doc edit when a new item lands. The
  `DictionaryKey(Term)` variant is the one parameterized
  case (the `{dictionary, Key}` tuple-form takes a
  user-supplied key term).
- **`ProcessInfo` is struct-of-Options, not map.** A struct
  surface is more ergonomic for the typical
  "give me known fields" query; a `BTreeMap<Item, ItemValue>`
  would force pattern-matching on every access. The
  `dictionary_keys: Vec<DictionaryEntry>` field handles
  the only multi-value case (multiple `{dictionary, K}`
  queries in one `info_items` call).
- **`Some(None)` on a few fields.** `current_function`,
  `parent`, and `label` can return `undefined` from the
  BIF for live processes. `Some(None)` distinguishes "the
  BIF returned `undefined` for this item" from "this item
  was not requested" (`None`). The other items either
  always return a value (heap_size etc.) or have an empty
  variant in their typed shape (`registered_name = None`
  for unregistered).
- **Dictionary-key tuple form is its own Item variant.**
  `Item::DictionaryKey(Term)` carries the user-supplied
  key. Decoding lands in a separate `dictionary_keys`
  Vec on `ProcessInfo` because callers may request many
  `{dictionary, K1}`, `{dictionary, K2}` items in one
  call -- a single `Option<Term>` field would not capture
  more than one.
- **No `info_default_items` constant for `pi_1_keys[]`.**
  `info(pid)` already maps to `process_info(Pid)` (no item
  list) on the wire, returning the BIF's own default 17
  items -- there is no need to mirror the constant
  client-side. The wrapper does not need to know which 17
  items the BIF picks; it decodes whatever proplist comes
  back.
- **`processes/0` ships in this crate.** It is the natural
  pairing with `process_info`: every observability tool
  that wants per-process data starts with "list pids."
  Splitting it into a separate crate would push consumers
  to depend on two crates for the obvious workflow.
  `rizer-system-info` (the planned sibling) covers VM-wide
  state (`erlang:system_info/1`, `system_flag/2`),
  which is conceptually distinct.
- **Layer 5 vs layer 6.** Same reasoning as
  `rizer-instrument-live`: this crate owns a
  `DistConnection` directly and is adapter-flavoured.
  Layer 6 (`rizer-cluster`) is the analysis-and-toolkit
  tier that *consumes* adapters.
