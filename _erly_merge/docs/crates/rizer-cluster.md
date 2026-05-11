# rizer-cluster

Status: ready (v0.1)
Release: v0.1
Layer: 6 (see xtask layer map)
Dependencies: `rizer-symbols`, `rizer-etf`, `rizer-rpc`,
`rizer-erldist`; `rizer-app-runtime`, `rizer-process-info`,
`rizer-system-info` for verbs that delegate their wire shape to a
sibling sans-io codec crate (per ADR 0017).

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

Reference: `lib/kernel/src/erlang.erl` (process_info, system_info,
statistics, memory), `lib/kernel/src/application.erl`
(which_applications), `lib/stdlib/src/ets.erl` (all, info), and
`lib/kernel/src/supervisor.erl` (which_children, count_children).
The OTP Erlang sources are the canonical reference for every key
list and reply shape this crate normalises into typed values.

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

`SupervisionTree` is a recursive type:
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

Tree walks issue one `which_children/1` call per supervisor
node (a sequence of RPC round trips, not one batch -- the
adapter polls each in turn). The recursive walk lives in the
`Session` ergonomics layer; the bare submodule API is one
RPC at a time.

### `ets` submodule

```text
pub fn all(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<EtsTableId>>), ClusterError>;

pub fn info(rpc: &mut Rpc, table: EtsTableRef, keys: EtsInfoKeys) -> Result<(PendingId, DistMessage, ReplyParser<EtsInfo>), ClusterError>;

pub fn first_keys(rpc: &mut Rpc, table: EtsTableRef, max: usize) -> Result<(PendingId, DistMessage, ReplyParser<Vec<Term>>), ClusterError>;
```

`EtsTableId` is `Reference(Reference) | Name(Atom)` (the two
shapes `ets:all/0` returns).

`EtsTableRef` accepts the same shapes (the `info`/`first` calls
use either an atom name or the reference table id).

`EtsInfoKeys` covers the v0.1-supported subset: `name`, `type`,
`size`, `memory`, `owner`, `protection`, `keypos`,
`heir`, `read_concurrency`, `write_concurrency`, `compressed`.

`first_keys` emits a `cluster_first_keys` MFA call to a small
helper module the consumer must arrange to be present on the
remote node. **This call is deferred** (see Open question 1):
v0.1 ships only `all` and `info`; key-iteration lands when the
helper-module deployment story is settled. Callers who need
keys today use `rizer-rpc` directly with `ets:first/1` /
`ets:next/2`.

The roadmap's "dump structure (not contents necessarily)" is
honoured at v0.1 by exposing `info` only; row-level access
returns later if the explorer needs it.

### `system` submodule

```text
pub fn system_info(rpc: &mut Rpc, key: SystemInfoKey) -> Result<(PendingId, DistMessage, ReplyParser<SystemInfoValue>), ClusterError>;

pub fn memory(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<MemorySnapshot>), ClusterError>;

pub fn statistics(rpc: &mut Rpc, key: StatisticsKey) -> Result<(PendingId, DistMessage, ReplyParser<StatisticsValue>), ClusterError>;

pub fn schedulers_online(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<u32>), ClusterError>;

pub fn nodes(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<NodeName>>), ClusterError>;
```

`SystemInfoKey` is a typed enum of the v0.1-supported
`erlang:system_info/1` keys: `system_version`, `otp_release`,
`process_count`, `process_limit`, `port_count`, `port_limit`,
`schedulers`, `schedulers_online`, `logical_processors`,
`atom_count`, `atom_limit`.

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
}
```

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

### `ClusterError` / `SessionError`

```text
pub enum ClusterError {
    InvalidArgument { reason: &'static str },
    Encode { source: rizer_rpc::RpcEncodeError },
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
  HCR-safety territory and waits for that phase. (`first_keys`
  in the `ets` submodule is the boundary case; deferred -- see
  Out of scope / Deferred.)
- **Bytecode-level introspection.** `code:get_object_code/1`
  and `beam_lib`-equivalent on the remote node is a separate
  concern that uses `rizer-beam-format` + a different RPC
  shape; not this crate.
- **Mutation operations.** `erlang:exit/2`, `erlang:suspend_
  process/1`, `code:purge/1`, `application:stop/1`. v0.1 is
  read-only by design. A `rizer-cluster-mutate` sibling crate
  is a focused crate with clear shape; it ships when its scope
  doc is nailed down, not on consumer demand.
- **Distributed Erlang-cluster operations** that need pre-set
  up infrastructure: `global` registry queries,
  `pg`/`pg2` group membership, `mnesia` table introspection.
  Each is a separate-crate sized concern (`rizer-cluster-
  global`, `rizer-cluster-mnesia`, ...) with its own scope
  doc.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002;
  consumers pick their adapter. `rizer-cluster-salsa` (an
  incremental-cache layer over cluster queries) is a focused
  adapter-style crate that ships when its scope doc is nailed
  down. This crate stays sans-io and `Send + Sync + 'static`.
- **DoS hardening.** Per stewardship trust model, we trust the
  authenticated peer at the dist layer. Reply-size bounds
  inherit from `rizer-erldist`'s caps.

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
- **`ets::first_keys` and key iteration.** Tool-builder test:
  an explorer that wants ETS key dumps would expect this.
  Engineering reason: the simplest implementation requires a
  helper module to be present on the remote node (the
  `ets:first/1` + `ets:next/2` pair issued one-by-one is too
  chatty to be useful for non-trivial tables). Helper-module
  deployment is an explicit no-go for v0.1 (read-only). Lands
  when the helper-module-deployment story is settled (likely
  alongside HCR-safety primitives).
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

## Definition of done for v0.1

- The `process`, `app`, `ets`, `system` submodules implemented
  per the surface above. No `unsafe`, no `panic!` on user
  input, no `unwrap` outside tests.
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
  `rizer-erldist-blocking::tests::realotp` pattern.
- Unit tests with constructed reply terms covering: every
  parser's happy path; every `ReplyParseError` variant; every
  `ClusterError` variant.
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
- **Session-layer tests.** `tests/session.rs` (with
  `rizer-erldist-blocking` as a dev-dep) exercises the
  `Session` wrapper against the realotp scaffolding. Verifies
  the (build, send, poll, parse) flow collapses correctly.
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
`rizer-etf`, `rizer-rpc`, and `rizer-erldist` (for the
`Adapter` trait and the `DistMessage` / `DistEvent` types).
The canonical `impl Adapter for DistConnection` lives in
`rizer-erldist-blocking`; consumers wanting that wiring add
the crate as their own dep. Cluster itself stays
runtime-agnostic at the trait level.

## Open questions

1. **`first_keys` helper module.** Deferred. See Out of scope.
   Trigger: HCR-safety helper-module-deployment story.
2. **Trace event streaming.** Deferred. See Out of scope.
   Trigger: `rizer-explorer` surfaces the need.
3. **`Session::supervision_tree` walk strategy.** v0.1 walks
   the tree depth-first issuing one
   `supervisor:which_children/1` per node. A cluster with
   thousands of supervisors is slow under that pattern. A
   batched variant (single RPC running the full walk via a
   helper module) lands with the same trigger as Open Q1.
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
- `process` -- `lib/kernel/src/erlang.erl::process_info/2` (the
  per-key shapes are documented inline in that module's
  `-type` declarations).
- `app` -- `lib/kernel/src/application.erl::which_applications/0`,
  `lib/stdlib/src/supervisor.erl::which_children/1` and
  `count_children/1`.
- `ets` -- `lib/stdlib/src/ets.erl::all/0`, `info/1`, `info/2`.
- `system` -- `lib/kernel/src/erlang.erl::system_info/1`,
  `memory/0`, `statistics/1`, `nodes/0`.

Typed reply shapes (`ProcessInfo`, `ApplicationEntry`,
`SupervisionTree`, `EtsInfo`, `SystemInfo`, `MemorySnapshot`,
`StatisticsValue`) and the `ClusterError` / `SessionError`
enums are this crate's choices; the wire-format claims
(reply-tuple shapes, key atoms, value types) come from the
OTP sources verbatim.
