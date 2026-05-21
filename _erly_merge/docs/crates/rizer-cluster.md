# rizer-cluster

Status: anticipated (widened scope)
Release: v0.1
Layer: 6 (see xtask layer map)
Dependencies: `rizer-symbols`, `rizer-etf`, `rizer-rpc`,
`rizer-erldist`; `rizer-app-runtime`, `rizer-process-info`,
`rizer-system-info`, `rizer-net-kernel`, `rizer-global` for
verbs that delegate their wire shape to a sibling sans-io codec
crate (per ADR 0017).

## What this crate is

A read-only BEAM-cluster introspection toolkit. Builds typed
`rpc:call`/`rpc:cast` requests for the canonical OTP
introspection APIs (`erlang:process_info/2`, `application:
which_applications/0`, `ets:all/0` + `ets:info/2`, `erlang:
statistics/1`, `erlang:memory/0`, ...) and decodes the replies
into typed values rooted in `rizer-symbols`. Sans-io: every
operation is a `(DistMessage, ReplyParser)` pair; the consumer
threads them through whichever `rizer-erldist` adapter they
prefer. No transport, no runtime, no state beyond what each
`rpc:call` carries.

This is the *toolkit* layer the validation app
(`rizer-explorer`, phase 5) sits on top of. Per the
phase-5 prose in `docs/design/02-roadmap.md`: "If
`rizer-cluster` is awkward to use here, fix `rizer-cluster`,
not the explorer." The explorer is the forcing function for
ergonomics; this scope doc declares the v0.1 surface that the
explorer's first cuts will exercise.

Reference: `erts/preloaded/src/erlang.erl` (process_info,
system_info, statistics, memory), `lib/kernel/src/application.erl`
(which_applications), `lib/stdlib/src/ets.erl` (all, info), and
`lib/stdlib/src/supervisor.erl` (which_children, count_children).
The OTP Erlang sources are the canonical reference for every key
list and reply shape this crate normalises into typed values.

## Currently implemented / Pending implementation

The crate has prior implementation work covering the
previously-narrower scope; the foundation-buildout amendment
widened the declared domain by routing several submodules
through new sans-io codec sibling crates (per ADR 0017) and
adding the `Session` ergonomics layer plus the
`rizer-net-kernel` / `rizer-global` integration.

**Currently implemented (extant scope):**

- `process`, `app`, `ets`, `system` submodules built directly
  against the legacy `rpc` path (encoded inline against `rex`).
- Per-verb `(DistMessage, ReplyParser)` triple shape.
- Typed `ProcessInfo`, `ApplicationInfo`, `EtsTableInfo`,
  `SystemInfo` reply values rooted in `rizer-symbols`.
- Differential oracle for the in-scope verbs against a real
  OTP node.

**Pending implementation (widened scope):**

- Oracle refresh covering the codec-delegated verbs
  (`net_kernel_state`, `peer_node_name`, `net_ticktime`,
  `globally_registered_names`, `whereis_globally`,
  `ets_first_keys`): differential test records against the
  real OTP node. The `#[ignore]`-gated realotp tests form
  the live-differential surface; oracle-file generation is
  deferred (ADR 0015 trigger: meaningful usage in
  `rizer-explorer`).
- `ets` delegation to a future `rizer-ets` sans-io codec
  sibling (Open Question 8): the existing `ets::all` and
  `ets::info` verbs are inline; migration waits for the
  sibling crate to exist.

## Scope

A single crate with four submodules (`process`, `app`, `ets`,
`system`) plus a small `Session` ergonomics layer. Trace
streaming (`erlang:trace/3` event subscription) lives in
`rizer-trace-live` (phase 9.5), not here -- the asynchronous
multi-event tracer-pid shape does not fit the
`(DistMessage, ReplyParser)` triple this crate is built around.
See Out of scope.

### Crate-wide shape

Every submodule entry point follows the same pattern:

```text
pub fn <verb>(
    rpc: &mut Rpc,
    args: <Args>,
) -> Result<(PendingId, DistMessage, ReplyParser), ClusterError>;
```

The consumer:
1. Calls the cluster-side verb to get the triple.
2. Sends the `DistMessage` over their connection.
3. Polls until `Rpc::poll(pending_id)` is `Ready(reply)`.
4. Hands the `reply` to the `ReplyParser` to get the typed
   result.

The triple-return shape keeps every operation sans-io and
adapter-agnostic. A consumer using `rizer-erldist-blocking`
wires it into a 5-line helper; an async consumer wires it into
their event loop the same way. The `Session` ergonomics layer
(below) collapses the four steps into one method for the
synchronous case.

### `process` submodule

```text
pub fn list(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<Pid>>), ClusterError>;

pub fn info(
    rpc: &mut Rpc,
    pid: Pid,
    keys: ProcessInfoKeys,
) -> Result<(PendingId, DistMessage, ReplyParser<ProcessInfo>), ClusterError>;

pub fn registered(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<RegisteredEntry>>), ClusterError>;

pub fn whereis(rpc: &mut Rpc, name: Atom) -> Result<(PendingId, DistMessage, ReplyParser<Option<Pid>>), ClusterError>;

pub fn is_alive(rpc: &mut Rpc, pid: Pid) -> Result<(PendingId, DistMessage, ReplyParser<bool>), ClusterError>;
```

`ProcessInfoKeys` is a typed set over the OTP-supported
process_info key atoms, with two named constructors:
`ProcessInfoKeys::default_set()` (the curated 23-key subset listed
below, also available as the `ProcessInfoKeys::DEFAULT` constant)
and `ProcessInfoKeys::all()` (every unit variant of `Item`; the
parameterized `DictionaryKey(Term)` is excluded). The default set:

- `current_function`, `current_location`, `current_stacktrace`
- `status`, `priority`, `trap_exit`
- `message_queue_len`, `messages` (sampled, capped)
- `dictionary` (process dict; capped)
- `links`, `monitored_by`, `monitors`
- `registered_name`, `group_leader`
- `total_heap_size`, `heap_size`, `stack_size`,
  `memory`, `garbage_collection`
- `reductions`, `last_calls` (when enabled)
- `trace`, `error_handler`

The full OTP-supported `Item` set (`erlang.erl:8348-8386`) is
larger than the curated default. `ProcessInfoKeys::all()` covers
every unit variant; consumers reach for it when they want a
firehose view, but the per-key shapes for several variants are
size-unsafe or require dedicated parsers. Items in the full set
but not the default:

- **Size-unsafe / sampling-sensitive**: `backtrace` (full call
  stack binary), `binary` (per-ref-binary table), `dictionary`
  with a `{dictionary, Key}` filter (full dict is in the default,
  but per-key filtering is parameterised), `garbage_collection_info`
  (GC stats dump), `priority_messages` (priority queue dump,
  added OTP 27+).
- **Useful but absent from default**: `async_dist`, `catchlevel`,
  `initial_call`, `label`, `min_heap_size`, `min_bin_vheap_size`,
  `message_queue_data`, `parent`, `sequential_trace_token`,
  `suspending`.

The curated 23-key default is what
`rizer-explorer`'s top-N process view exercises. A consumer
wanting `initial_call` or `parent` constructs its own
`ProcessInfoKeys` set rather than waiting for the default to
grow; the typed surface accepts every documented variant.

`ProcessInfo` is the typed record the parser produces. Every
field is `Option<T>` because `process_info/2` returns only the
keys it could resolve. Field types use `rizer-symbols`
(`Atom`, `Pid`, `Reference`) and bare integer/string types.

`ProcessInfoMfa` -- a typed `(module, function, arity, source_loc)`
helper used by `current_function`, `current_location`, and
`current_stacktrace` entries. Captures location info when
present.

The wire shape uses `process_info/2` (the keyed variant) rather
than `process_info/1` (the all-keys variant) because OTP's all-
keys output is unstable across releases. Naming the keys we
want makes the contract explicit.

### `app` submodule

```text
pub fn which_applications(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<ApplicationEntry>>), ClusterError>;

pub fn loaded_applications(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<ApplicationEntry>>), ClusterError>;

pub fn supervision_tree(rpc: &mut Rpc, root: SupervisorRef) -> Result<(PendingId, DistMessage, ReplyParser<SupervisionTree>), ClusterError>;

pub fn application_master(rpc: &mut Rpc, app: Atom) -> Result<(PendingId, DistMessage, ReplyParser<Option<Pid>>), ClusterError>;
```

`ApplicationEntry` is `pub use rizer_app_runtime::ApplicationEntry`
-- the sans-io codec crate owns the canonical type per
ADR 0017. The shape (`name: Atom, description: String, version:
String`) mirrors `application:which_applications/0`'s 3-tuple.
`which_applications` and `loaded_applications` delegate to
`rizer_app_runtime`'s public encoders + decoders so the two
crates cannot drift on wire shape; `supervision_tree` and
`application_master` stay local.

`SupervisorRef` is `Pid(Pid) | Name(Atom)` (the same shape OTP
accepts for `supervisor:which_children/1`).

`SupervisionTree` is a single-level shape (the type is shaped to
support recursion, but the v0.1 walk does not descend):
```text
struct SupervisionTree {
    pub supervisor: SupervisorRef,
    pub children: Vec<ChildSpec>,
}
struct ChildSpec {
    pub id: Term,            // child_id can be any term
    pub kind: ChildKind,     // Worker | Supervisor
    pub pid: Option<Pid>,    // None if not running
    pub modules: Vec<Atom>,
}
```

`Session::supervision_tree` issues one `which_children/1` call
against the requested supervisor and returns the immediate
children. Recursing into `ChildKind::Supervisor` children is a
deferred follow-on (Open question 3); today consumers that want
the full tree drive the recursion themselves on the typed
result. A batched single-round-trip walk via a
companion-side helper is the natural follow-on once the walk
surfaces as a bottleneck (see Open question 3); the
companion-deployment story matches `ets::first_keys` and
`rizer-anchor`'s already-paved path.

### `ets` submodule

```text
pub fn all(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<EtsTableId>>), ClusterError>;

pub fn info(rpc: &mut Rpc, table: EtsTableId, keys: EtsInfoKeys) -> Result<(PendingId, DistMessage, ReplyParser<EtsInfo>), ClusterError>;

pub fn first_keys(rpc: &mut Rpc, table: EtsTableId, max: usize) -> Result<(PendingId, DistMessage, ReplyParser<Vec<Term>>), ClusterError>;
```

`EtsTableId` is `Reference(Reference) | Name(Atom)` (the two
shapes `ets:all/0` returns; the same shapes accepted by
`info`/`first` calls).

`EtsInfoKeys` covers the v0.1-supported subset: `name`, `type`,
`size`, `memory`, `owner`, `protection`, `keypos`,
`heir`, `read_concurrency`, `write_concurrency`, `compressed`.

OTP's full `ets:info/2` key set (`ets.erl:676-679`) also includes
`binary`, `decentralized_counters`, `fixed`, `id`, `named_table`,
`node`, `safe_fixed`, `safe_fixed_monotonic_time`, and `stats`.
Deferred for v0.1 with the following reasoning:

- `binary` returns the per-ref-binary table on the *owner*
  process, not the table itself; useful for binary-leak hunts
  but size-unsafe (deferred as a consumer-driven extension).
- `decentralized_counters` (added OTP 23+) is a boolean useful
  when diagnosing scalability-counter overhead; mechanical to
  add when a consumer asks.
- `fixed`, `safe_fixed`, `safe_fixed_monotonic_time` describe
  in-traversal fixation state -- typically transient and only
  meaningful while a consumer holds a fold open. Out-of-domain
  for the read-only single-snapshot surface.
- `id`, `named_table`, `node` are static identity bits already
  implicit in `EtsTableId`. Adding them is duplication unless a
  consumer specifically asks.
- `stats` returns a tuple of internal performance counters
  whose shape changes across OTP versions. Deferred until the
  shape stabilises or a consumer wants the volatility.

`first_keys` calls `rizer_companion:ets_first_keys(Table, Max)`
on the peer (the same operator-deployed `rizer_companion` library
`rizer-anchor` calls into; see that crate's scope doc for the
deployment story). Reply shape is `{ok, [Key]} | {error, Reason}`. The
call requires `rizer_companion` on the peer's code path; absence
surfaces as `ClusterError::CompanionRequired` (returned at the
build step when an upfront `code:which/1` probe is used) or as
a `BadReply` carrying the OTP `undef` error term when the call
is issued blind. Operator deployment of `rizer_companion`
mirrors the `rizer-anchor` story exactly.

Callers who only want chatty key-by-key iteration without the
companion library can still drop down to `rizer-rpc` and pair
`ets:first/1` with `ets:next/2`. The crate's `first_keys`
verb is the bounded "give me up to `max` keys in one round
trip" shape; row-level value access remains deferred (see
Out of scope).

### `system` submodule

```text
pub fn system_info(rpc: &mut Rpc, key: SystemInfoKey) -> Result<(PendingId, DistMessage, ReplyParser<SystemInfoValue>), ClusterError>;

pub fn memory(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<MemorySnapshot>), ClusterError>;

pub fn statistics(rpc: &mut Rpc, key: StatisticsKey) -> Result<(PendingId, DistMessage, ReplyParser<StatisticsValue>), ClusterError>;

pub fn schedulers_online(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<u32>), ClusterError>;

pub fn nodes(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<NodeName>>), ClusterError>;

pub fn node(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Atom>), ClusterError>;
```

`node` wraps `erlang:node/0`. Zero side effects on the peer; returns the
peer's own node name atom. This is the sans-io codec counterpart to
`Session::probe` (below). It follows the same codec-function shape as the
rest of the `system` submodule.

`SystemInfoKey` is a typed enum of the v0.1-supported
`erlang:system_info/1` keys: `system_version`, `otp_release`,
`process_count`, `process_limit`, `port_count`, `port_limit`,
`schedulers`, `schedulers_online`, `logical_processors`,
`atom_count`, `atom_limit`.

OTP's `system_info/1` surface (`erlang.erl:10409-10506`) is much
larger. The v0.1 11-key set is the curated "uniformly-sized,
predictably-shaped, no allocator dump" subset. Items that *could*
be added but are not, by category:

- **Scheduler / dirty-scheduler axes**: `dirty_cpu_schedulers`,
  `dirty_cpu_schedulers_online`, `dirty_io_schedulers`,
  `logical_processors_available`, `logical_processors_online`,
  `multi_scheduling`. Adding these is mechanical; deferred as a
  consumer-driven extension when explorer surfaces the need.
- **Identity / build axes**: `creation`, `nif_version`,
  `driver_version`, `system_architecture`, `wordsize`,
  `emu_flavor`, `emu_type`, `start_time`, `end_time`. Useful for
  cluster-version diagnostics; deferred for the same reason.
- **Size-unsafe / allocator-dump shapes**: `allocated_areas`,
  `allocator`, `{allocator, _}`, `alloc_util_allocators`,
  `{allocator_sizes, _}`, `procs`, `info`, `loaded`, `dist`,
  `dist_ctrl`, `check_io`, `cpu_topology`, `scheduler_bindings`,
  `os_monotonic_time_source`, `os_system_time_source`. These
  return either large binaries, deeply-nested allocator state, or
  per-process / per-port dumps; an explicit deferral applies (a
  consumer wanting these reaches for `rizer-rpc` directly until
  a typed parser is earned).
- **Hardware-query / mutating**: `update_cpu_info` (mutates
  internal state). Out-of-domain for a read-only crate.
- **Settings introspection** (constant or rarely-changing):
  `time_correction`, `time_offset`, `time_warp_mode`,
  `kernel_poll`, `port_parallelism`, `dist_buf_busy_limit`,
  `outstanding_system_requests_limit`. Useful as a single
  one-shot at session start; deferred until a consumer surfaces
  the need.

**Design note**: `system_info` takes a single key per call. Batching
would require passing an external fun reference across the wire
(`Term::Export`), which was not verified to be correctly wired for all
OTP versions. The `Session::system_info` method issues N sequential
round trips and assembles `SystemInfo`. This is the simpler, correct
choice for v0.1; fun-passing batching can be revisited if the N-call
latency becomes a problem in practice.

`MemorySnapshot` mirrors `erlang:memory/0`'s keylist:
`total`, `processes`, `processes_used`, `system`, `atom`,
`atom_used`, `binary`, `code`, `ets`, all in bytes.

`StatisticsKey` enumerates the safe subset:
`run_queue`, `runtime`, `wall_clock`, `reductions`,
`scheduler_wall_time`, `garbage_collection`, `io`. Each
returns a typed `StatisticsValue` shaped per the OTP source
(some are 2-tuples, some are lists of per-scheduler values).

The full OTP statistics key set (`erlang.erl:9372-9430`) also
includes `active_tasks`, `active_tasks_all`, `context_switches`,
`exact_reductions`, `microstate_accounting`, `run_queue_lengths`,
`run_queue_lengths_all`, `scheduler_wall_time_all`,
`total_active_tasks`, `total_active_tasks_all`,
`total_run_queue_lengths`, `total_run_queue_lengths_all`.
Deferred for v0.1:

- `microstate_accounting` returns a list of per-thread maps with
  internal-state-name keys whose set is documented but unstable
  across OTP versions; the typed shape lives next to
  `rizer-msacc-live` (phase 9.5), not here.
- `active_tasks*`, `run_queue_lengths*`, `total_*` are per-
  scheduler arrays that overlap with `run_queue` for the common
  "is this node overloaded" question; adding them is mechanical
  once a consumer wants the per-scheduler breakdown.
- `context_switches`, `exact_reductions` are extra-resolution
  axes on existing keys; deferred until a profiling-grade
  consumer surfaces.

### `Session` ergonomics layer

```text
pub struct Session<'a, A> {
    rpc: &'a mut Rpc,
    adapter: &'a mut A,
}

// Adapter trait is re-exported from rizer-erldist (sans-io tier);
// see that crate's docs for the trait surface and the
// DistEvent::Closed-emission contract every adapter must honour.
pub use rizer_erldist::Adapter;

impl<'a, A: Adapter> Session<'a, A> {
    pub fn new(rpc: &'a mut Rpc, adapter: &'a mut A) -> Self;

    pub fn process_list(&mut self, timeout: Duration) -> Result<Vec<Pid>, SessionError<A::Error>>;
    pub fn process_info(&mut self, pid: Pid, keys: ProcessInfoKeys, timeout: Duration) -> Result<ProcessInfo, SessionError<A::Error>>;
    // ... one method per submodule entry point ...

    // Zero-side-effect readiness probe.
    pub fn probe(&mut self, timeout: Duration) -> Result<Atom, SessionError<A::Error>>;

    // net_kernel / global delegation (sans-io codec siblings;
    // ADR 0017). Each method builds the RPC via the sibling's
    // `encode_*_call` and parses the reply via its `parse_*_reply`.
    pub fn net_kernel_state(&mut self, timeout: Duration) -> Result<rizer_net_kernel::DistState, SessionError<A::Error>>;
    pub fn peer_node_name(&mut self, timeout: Duration) -> Result<Atom, SessionError<A::Error>>;
    pub fn net_ticktime(&mut self, timeout: Duration) -> Result<rizer_net_kernel::NetTicktime, SessionError<A::Error>>;
    pub fn globally_registered_names(&mut self, timeout: Duration) -> Result<Vec<Term>, SessionError<A::Error>>;
    pub fn whereis_globally(&mut self, name: Term, timeout: Duration) -> Result<Option<Pid>, SessionError<A::Error>>;
}
```

`Session::probe` calls `erlang:node/0` and returns the peer's own node
name atom. It is zero-side-effect on the peer and matches the convention
adopted across the `-live` family (`TraceLive::probe`,
`EprofLive::probe`, `FprofLive::probe`).

The probe absorbs the fresh-connection `NodeDown` race: under workspace-
parallel test load, BEAM's `net_kernel` accepts the handshake a beat
before the dist control plane is fully stable, so the first RPC on a
brand-new connection can see `Status::Unknown` (surfaced as
`SessionError::NodeDown`). Wrapping the probe in
`rizer_otp_harness::try_with_retry` with a `NodeDown`-tolerant
classifier provides a deterministic readiness sentinel before any real
work begins. This is the pattern used by
`tests/realotp.rs::warmed_dist_session`.

The `Adapter` trait lives in `rizer-erldist` (sans-io tier) and
is re-exported here. The canonical
`impl Adapter for rizer_erldist_blocking::DistConnection` lives
in `rizer-erldist-blocking` next to the type it impls;
consumers wanting the blocking shape add that crate as their
own dep. Cluster stays runtime-agnostic at the trait level
without pulling in `rizer-erldist-blocking`'s I/O machinery.

`Session::<verb>` collapses the (build, send, poll, parse)
dance into one call. This is what tools that don't need to
multiplex non-RPC work over the same connection use.

### net_kernel / global delegation

Five `Session` methods cover the distribution-layer and
global-registry queries by delegating their wire shape to
`rizer-net-kernel` and `rizer-global` (both sans-io codec
crates at layer 4, per ADR 0017). Cluster owns the typed
session-level entry point; the codec siblings own the
RPC envelope encoding and reply parsing. No new I/O surface
is added at this tier.

References:

- `~/github/erlang/otp/lib/kernel/src/net_kernel.erl`:
  - `nodename/0` declaration line 282; handler lines 1242-1243.
  - `get_state/0` spec lines 324-327; function lines 328-339;
    `since => OTP 25.0` annotation line 323.
  - `get_net_ticktime/0` spec lines 462-464; function lines
    465-466; `ticktime_res/1` helper lines 680-682.
- `~/github/erlang/otp/lib/kernel/src/global.erl`:
  - `whereis_name/1` spec lines 380-383.
  - `registered_names/0` spec lines 530-535.

The method bodies are thin: build the envelope via the codec
sibling, hand the `DistMessage` to the adapter, poll the
`Rpc`, then parse the reply via the codec sibling. Cluster's
`SessionError` wraps the codec's typed parse error in the
existing `BadReply` arm so the surface stays uniform with the
rest of the session methods. No type-shape duplication; the
canonical `DistState`, `NetTicktime`, and the
`registered_names` / `whereis_name` reply types live in the
codec crates.

The session methods stay single-peer because that is what
`Session` already wraps. Multi-node fan-out of these same
queries (e.g. "give me every node's `net_kernel:get_state/0`
view in parallel") lives in `rizer-cluster-fanout`; see that
crate's scope doc.

### `ClusterError` / `SessionError`

```text
pub enum ClusterError {
    InvalidArgument { reason: &'static str },
    Encode(rizer_rpc::SpawnNotNegotiated),
    /// `rizer_companion` (or a future companion module) is not
    /// on the peer's code path. `module` carries the absent
    /// module atom (currently always `rizer_companion`).
    /// Returned by companion-backed verbs when an upfront
    /// `code:which/1` probe finds the module missing.
    CompanionRequired { module: rizer_symbols::Atom },
}

pub enum SessionError<E> {
    Cluster(ClusterError),
    Adapter(E),
    Timeout,
    BadReply { reason: ReplyParseError },
    BadRpc(Term), // OTP's {badrpc, _} payload
    NodeDown,     // Rpc returned Status::Unknown after a disconnect
}

pub enum ReplyParseError {
    UnexpectedShape { context: &'static str, got: TermDescription },
    BadAtomConstruction { source: rizer_symbols::AtomError },
    EncodingMismatch { context: &'static str },
    /// The `net_kernel` codec rejected the reply (typed inner
    /// preserved; source chain intact for downcast).
    NetKernel(rizer_net_kernel::NetKernelError),
    /// The `global` codec rejected the reply (typed inner
    /// preserved; source chain intact for downcast).
    Global(rizer_global::GlobalError),
    /// A companion or BIF reply carrying a documented `{error, Reason}`
    /// payload. The Reason is described (not embedded) to keep the error
    /// small. Distinct from UnexpectedShape: the reply was well-formed;
    /// the remote end said it failed.
    RemoteError { context: &'static str, reason: TermDescription },
}
```

`ReplyParseError::TermDescription` is a small printable
summary (mirrors `rizer-erl-ast`'s `TermDescription`) so error
messages do not embed entire decoded terms.

## Out of scope

### Out of domain

- **Anything requiring code load on the remote node.** The
  roadmap is explicit: cluster work is read-only at this
  stage. Loading helper modules to enable richer queries is
  HCR-safety territory and waits for that phase. The one
  exception is `rizer_companion`, an operator-deployed
  library this crate (and `rizer-anchor`) calls into via
  RPC for the few verbs that cannot be expressed against
  stock OTP BIFs (`ets::first_keys`). The companion is
  pre-installed by the operator on peer nodes; this crate
  does not load it.
- **Bytecode-level introspection.** `code:get_object_code/1`
  and `beam_lib`-equivalent on the remote node is a separate
  concern that uses `rizer-beam-format` + a different RPC
  shape; not this crate. `code:all_loaded/0` and
  `code:which/1` (read-only module-table queries) are
  trivially addable but cleanly belong with the bytecode-
  introspection crate (a sibling `rizer-cluster-code` that
  ships when its scope doc is nailed down), not as a
  fragment in this one.
- **Mutation operations.** `erlang:exit/2`,
  `erlang:suspend_process/1`, `code:purge/1`,
  `application:stop/1`, `process_flag/2`, `register/2`. v0.1
  is read-only by design; mutation primitives are deferred to
  a focused sibling crate `rizer-cluster-mutate`. This is a
  v0.1 scope-cut for separation-of-concerns: tools that want
  a read-only introspection toolkit shouldn't have mutation
  primitives in the same surface as a side-channel of trust.
  A long-running Rust-side service that needs to mutate
  cluster state (e.g., a deployment controller, a partition-
  aware cache eviction service) reaches for
  `rizer-cluster-mutate` when it lands -- promoted from "if
  surfaced" to "next-wave foundation buildout" given the
  broader audience.
- **Distributed Erlang-cluster operations** beyond what the
  codec siblings already cover. `global` registry queries
  and `net_kernel` state are now in scope via the
  `rizer-global` and `rizer-net-kernel` codec sibling
  delegation (see *net_kernel / global delegation* above);
  `pg`/`pg2` group membership and `mnesia` table introspection
  remain separate-crate concerns (`rizer-cluster-pg`,
  `rizer-cluster-mnesia`, ...) with their own scope docs. The
  framing: each is a substantive query surface with its own
  type-rooted reply shapes (group lists, table replication
  state, transaction logs) that exceeds the "one verb, one
  parser" weight `rizer-cluster` keeps per submodule. The
  sibling-crate split lets each evolve on its own oracle and
  fixture cadence; cluster stays focused.
- **Multi-node fan-out and pool management.** Driving the
  same cluster verb across N peers in parallel with per-target
  failure isolation lives in `rizer-cluster-fanout` (the
  dedicated multi-adapter composition crate). Peer-connection
  pooling and reconnect lifecycle live in `rizer-dist-pool`.
  This crate stays single-adapter and single-peer; see the
  scope docs for the composition shape.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002;
  consumers pick their adapter. `rizer-cluster-salsa` (an
  incremental-cache layer over cluster queries) is a focused
  adapter-style crate that ships when its scope doc is nailed
  down. This crate stays sans-io and `Send + Sync + 'static`.
- **DoS hardening.** Per stewardship trust model, we trust the
  authenticated peer at the dist layer. Reply-size bounds
  inherit from `rizer-erldist`'s caps.
- **`dets` table introspection on a remote node.** The local
  on-disk file shape is owned by the separate `rizer-dets`
  crate; remote-node `dets:info/1` queries are mechanically
  similar to the `ets::info` path but with their own
  (non-overlapping) typed shapes. A `cluster::dets` submodule
  is a focused future addition once a `rizer-dets`-codec-pair
  exists to delegate to per ADR 0017; today's `rizer-dets`
  scope is file-format only, not RPC.

### Must build before ready

- **Extended `ProcessInfoKeys` / `SystemInfoKey` /
  `EtsInfoKey` / `StatisticsKey` variants.** The four typed
  enums cover a curated subset of the full OTP-supported key
  axes. The full surfaces (every key OTP documents for
  `process_info/2`, `system_info/1`, `ets:info/2`, and
  `statistics/1`) are in-domain: a tool builder reaching for
  any of these four enums expects the full key set, not a
  subset chosen for a particular internal consumer. The work
  to expand them is mechanical -- each variant is one
  OTP-source-cited atom, one typed reply shape, and one
  parser match arm -- but there are many of them and the
  aggregate is a substantial body of type-design work plus
  reply-parser coverage per variant. Lands before the crate
  ships ready; the per-submodule notes above enumerate the
  outstanding variants.

### Deferred (with engineering reason)

- **Trace event streaming.** Lives in `rizer-trace-live`
  (phase 9.5), not here. Tool-builder test: an observability
  tool that wants `dbg`-style trace data over the cluster
  needs `erlang:trace/3` + a tracer-pid receiver. Engineering
  reason: the trace surface is asynchronous and multi-event
  (not a request/reply pair), so it cannot reuse the
  `(DistMessage, ReplyParser)` triple shape. The
  `rizer-trace-live` scope doc owns the design (recipe
  builder, ip-port tracer, lifecycle).
- **Per-process `messages` decode.** Tool-builder test: an
  inspector that wants to see the actual mailbox contents.
  Engineering reason: the mailbox can be unboundedly large and
  contain arbitrary terms; capping requires an explicit
  protocol for "give me the first N" that OTP does not provide
  natively. v0.1 surfaces `messages` as a raw `Vec<Term>`
  whose length the caller bounds via the `process_info` key
  filter (which is what OTP's `process_info(_, [{messages,
  count}])` gives). The typed-shape work for richer queries
  lands later.
- **Async-adapter bridge (`rizer-cluster-tokio` / similar).**
  The `Adapter` trait makes async adapters straightforward;
  v0.1 ships against `rizer-erldist-blocking`'s
  `DistConnection` impl (the canonical impl lives in that
  crate, next to the type). Async lands when its adapter does
  (per `rizer-erldist-tokio`'s pace).
- **Companion-side batched `supervision_tree`.** A single
  `rizer_companion:supervision_tree(Root)` RPC running the
  recursive walk peer-side would collapse N round trips into
  one. Engineering reason for deferral: the companion-side
  helper is small (mirrors `ets_first_keys`'s pattern), but
  the reply shape needs design work to encode the recursive
  tree without re-inventing `SupervisionTree` -- either a
  flat list of `(supervisor_ref, parent_ref, child_spec)`
  rows with a client-side reassembly pass, or a wire-side
  nested shape that mirrors the typed struct. The current
  per-supervisor recursive walk is correct and serviceable;
  the batched variant earns its place when explorer surfaces
  a "thousands of supervisors" workload.

## Definition of done for v0.1

- The `process`, `app`, `ets`, `system` submodules implemented
  per the surface above, including `ets::first_keys` against
  the `rizer_companion` library. The five `Session` methods
  that delegate to `rizer-net-kernel` and `rizer-global` are
  implemented and re-export the codec siblings' typed reply
  shapes verbatim. No `unsafe`, no `panic!` on user input,
  no `unwrap` outside tests.
- `Session` ergonomics layer re-exports the `Adapter` trait
  from `rizer-erldist`; the canonical
  `impl Adapter for rizer_erldist_blocking::DistConnection`
  lives in that crate.
- Reply parsers are total over the v0.1 OTP surface (every
  documented reply shape decodes; unexpected shapes return
  `BadReply` with a precise `context`).
- Real-OTP integration test at
  `crates/rizer-cluster/tests/realotp.rs`: `#[ignore]`-gated
  per the adapter-cadence convention. Spins up `epmd` + an
  OTP node, performs every v0.1 verb against it, asserts
  structural shape. Mirrors the
  `rizer-erldist-blocking::tests::realotp` pattern. The
  `OtpFixture` for the `ets::first_keys` and (when present)
  companion-gated verb tests installs `rizer_companion` on
  the peer's code path; the
  `Session::net_kernel_state` / `peer_node_name` /
  `net_ticktime` / `globally_registered_names` /
  `whereis_globally` methods are exercised against the live
  node and asserted on structural shape.
- Unit tests with constructed reply terms covering: every
  parser's happy path; every `ReplyParseError` variant; every
  `ClusterError` variant (including `CompanionRequired`). The
  net_kernel / global delegation methods are covered at the
  session level by mock-adapter tests that round-trip
  representative reply shapes through the codec siblings'
  parsers.
- Layer 6 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `rizer-symbols`, `rizer-etf`, `rizer-rpc`). All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Performance budget

- Workload: cold-to-warm. A `rizer-explorer`-style tool issues
  on the order of 10-100 introspection calls per session.
  `rizer-cluster` is not in any hot loop; the perf bar is
  "don't be embarrassing."
- Budget: per-call overhead dominated by the underlying RPC
  round trip (sub-millisecond on loopback, tens of
  milliseconds on a typical LAN). The crate's own work --
  Term construction for the call, Term destructuring for the
  reply -- is microseconds.
- Benchmarks: not earned. If a workload surfaces (e.g. a
  cluster-of-thousands explorer that pulls process lists at
  high rate), reconsider.

## Test strategy

- **Unit tests.** Per submodule, per verb: hand-construct the
  reply `Term` that OTP would emit, feed through the parser,
  assert the typed result. Per `ReplyParseError` variant:
  hand-construct a malformed reply, assert the specific
  error.
- **Real-OTP integration test (ADR 0016 adapter posture).**
  `tests/realotp.rs` -- `#[ignore]` by default. Walks every
  v0.1 verb against a real `erl` node; asserts the typed
  shape of each result. The integration test is the live
  differential surface; no oracle file at this layer (the
  wire-format truth lives in `rizer-rpc` / `rizer-erldist`).
- **Session-layer tests.** A dedicated session-layer test file
  (composed with `rizer-erldist-blocking` as a dev-dep) is in
  flight to exercise the `Session` wrapper against the realotp
  scaffolding -- verifying the (build, send, poll, parse) flow
  collapses correctly. Today the Session wrapper is exercised
  indirectly through `tests/realotp.rs` and the harness-driven
  unit coverage below.
- **Mock-adapter unit tests** (`tests/unit.rs ::
  drive_loop_routing`) cover the
  `Status::Unknown -> SessionError::NodeDown` path via
  `rizer_otp_harness::mock::MockAdapter::dropping_after_send`,
  the same harness mock the eight phase-9.5 live wrappers
  use.
- **No fuzz target.** The reply-shape surface is fully
  enumerated by OTP's documented per-key shapes; fuzzing
  would not surface new shapes. If a regression escapes the
  curated coverage, the fuzz target is added.

## Runtime stance

Sans-io per ADR 0002. Pure data + parsers. `Send + Sync +
'static`. Std-only at the public surface plus `rizer-symbols`,
`rizer-etf`, `rizer-rpc`, `rizer-erldist` (for the `Adapter`
trait and the `DistMessage` / `DistEvent` types), and the
sans-io codec siblings `rizer-app-runtime`, `rizer-process-
info`, `rizer-system-info`, `rizer-net-kernel`, and
`rizer-global`. The canonical `impl Adapter for
DistConnection` lives in `rizer-erldist-blocking`; consumers
wanting that wiring add the crate as their own dep. Cluster
itself stays runtime-agnostic at the trait level. Nothing in
the dependency closure transitively pulls
`rizer-erldist-blocking` in.

## Supported OTP versions

The supported range tracks the BEAM-side toolchain pinned in
`mise.toml`. Differential tests and oracle fixtures are
regenerated against that pin; that is the version the crate
asserts byte-equivalent behaviour against. Older OTP releases
in production use are usually compatible because the underlying
reply shapes (`process_info/2`, `application:which_applications/0`,
`ets:info/2`, `erlang:statistics/1`, `erlang:memory/0`,
`erlang:system_info/1`, `supervisor:which_children/1`) have
been stable for many releases, but the crate makes no claim
beyond the pinned reference.

One shape note worth surfacing explicitly: from OTP 28 onward
`process_info(_, garbage_collection)` value entries may contain
maps (e.g. `max_heap_size`) rather than plain integers. The
parser preserves these verbatim in the
`Vec<(Atom, Term)>` payload, so the shape is forwarded to the
caller as-is across the pinned OTP range; consumers that need
to introspect specific keys do so on the typed `Term`.

## Open questions

1. ~~**`first_keys` helper module.**~~ *Resolved: now in
   scope via `rizer_companion:ets_first_keys/2`. Same
   operator-deployment story as `rizer-anchor`.*
2. **Trace event streaming.** Deferred. See Out of scope.
   Trigger: `rizer-explorer` surfaces the need.
3. **`Session::supervision_tree` walk strategy.** v0.1 walks
   the tree depth-first issuing one
   `supervisor:which_children/1` per node. A cluster with
   thousands of supervisors is slow under that pattern. A
   batched variant (single RPC running the full walk via a
   companion-side helper) is a candidate follow-on once the
   walk surfaces as a real bottleneck under
   `rizer-explorer` workloads.
4. **`Adapter` trait shape for async adapters.** The trait
   (now living in `rizer-erldist`) takes `&mut self`,
   mirroring the canonical
   `rizer-erldist-blocking::DistConnection` impl. An
   async-adapter-friendly variant might want
   `Pin<&mut Self>` or a different shape entirely. The trait
   may need to grow when the second adapter
   (`rizer-erldist-tokio`) lands; affects every crate that
   re-exports it (cluster, the 8 phase-9.5 live wrappers).
5. **Per-call timeout vs per-session timeout.**
   `Session::<verb>` takes `timeout: Duration` per call. A
   per-session default (with per-call override) is more
   ergonomic for long-running tools. Lands when the
   ergonomics surface tightens after `rizer-explorer` lands.
6. ~~**`TermDescription` list / map / binary lengths optional.**~~
   *Resolved: codec siblings now carry counts; mapping fns
   preserve them.*
7. ~~**Default-feature footprint of live-wrapper delegation.**~~
   *Resolved by ADR 0017 (phase-9.5 sans-io / -live split).*
   The three live-wrapper crates (`rizer-app-runtime`,
   `rizer-process-info`, `rizer-system-info`) each split into a
   sans-io codec at layer 4 + a `-live` companion at layer 5.
   Cluster depends on the sans-io codecs directly; the
   `rizer-erldist-blocking` transitive bloat dissolves by
   construction. Kept here for the audit trail.
8. **`cluster::ets` is the unconsolidated tail.** The other three
   cluster submodules (`app`, `process`, `system`) delegate to
   sans-io codec siblings per ADR 0017. `cluster::ets` still
   carries its own `EtsInfoKey` / `EtsTableId` / `EtsInfo` types
   and decoders because no `rizer-ets` codec crate exists yet.
   **Trigger to act:** when `rizer-ets` lands as a phase-9.5 pair
   (sans-io codec + `-live`), `cluster::ets` joins the same
   delegation pattern and consolidates the type duplication.
   Until then, the local types stand.
9. ~~**net_kernel / global session-level delegation.**~~
   *Resolved: `rizer-net-kernel` and `rizer-global` ship as
   ADR-0017 sans-io codec pairs; cluster's `Session` adds
   `net_kernel_state` / `peer_node_name` / `net_ticktime` /
   `globally_registered_names` / `whereis_globally` that
   delegate the wire shape to those codecs.*

## Notes on design choices

Three load-bearing decisions:

- **Triple-return `(PendingId, DistMessage, ReplyParser)`,
  not a `Future`-shaped or callback-shaped API.** The triple
  is the minimal sans-io shape; consumers pick how to drive
  the round trip. The `Session` layer collapses it for the
  common synchronous case. A future-shaped API would force a
  runtime; a callback-shaped one would entangle ownership.
- **Per-key typing for `process_info` (and friends), not a
  generic `HashMap<Atom, Term>`.** The keys are a documented,
  bounded set; typing them lets consumers `match` on the
  `ProcessInfo` struct without atom-equality dance. The cost
  is one struct definition per OTP key family; the benefit is
  every consumer skipping that work.
- **`Session` separate from the bare submodule API, not a
  monolith.** Tools that need to multiplex trace events with
  RPC calls cannot use `Session` (it owns the adapter); they
  use the bare submodule API and drive the round trip
  themselves. Tools that don't multiplex use `Session` for
  ergonomics. Both shapes are first-class.

## Notes on shape

The public API is designed against the OTP source for each
submodule:
- `process` -- `erts/preloaded/src/erlang.erl::process_info/2`
  (the per-key shapes are documented inline in that module's
  `-type` declarations).
- `app` -- `lib/kernel/src/application.erl::which_applications/0`,
  `lib/stdlib/src/supervisor.erl::which_children/1` and
  `count_children/1`.
- `ets` -- `lib/stdlib/src/ets.erl::all/0`, `info/1`, `info/2`.
- `system` -- `erts/preloaded/src/erlang.erl::system_info/1`,
  `memory/0`, `statistics/1`, `nodes/0`.

Typed reply shapes (`ProcessInfo`, `ApplicationEntry`,
`SupervisionTree`, `EtsInfo`, `SystemInfo`, `MemorySnapshot`,
`StatisticsValue`) and the `ClusterError` / `SessionError`
enums are this crate's choices; the wire-format claims
(reply-tuple shapes, key atoms, value types) come from the
OTP sources verbatim.
