# erly-cluster

Status: ready
Release: v0.1
Layer: 6 (see xtask layer map)
Dependencies: `erly-symbols`, `erly-etf`, `erly-rpc`,
`erly-erldist`; `erly-app-runtime`, `erly-process-info`,
`erly-system-info`, `erly-net-kernel`, `erly-global` for
verbs that delegate their wire shape to a sibling sans-io codec
crate (per ADR 0017).

## What this crate is

A BEAM-cluster introspection toolkit. Builds typed
`rpc:call`/`rpc:cast` requests for the canonical OTP
introspection APIs (`erlang:process_info/2`, `application:
which_applications/0`, `ets:all/0` + `ets:info/2`, `erlang:
statistics/1`, `erlang:memory/0`, ...) and decodes the replies
into typed values rooted in `erly-symbols`. Sans-io: every
operation is a `(DistMessage, ReplyParser)` pair; the caller
threads them through whichever `erly-erldist` adapter they
prefer. No transport, no runtime, no state beyond what each
`rpc:call` carries.

This is the *toolkit* layer for cluster introspection tools.
This scope doc declares the v0.1 surface that callers
exercise; ergonomics surface from real tool use.

Reference: `erts/preloaded/src/erlang.erl` (process_info,
system_info, statistics, memory), `lib/kernel/src/application.erl`
(which_applications), `lib/stdlib/src/ets.erl` (all, info), and
`lib/stdlib/src/supervisor.erl` (which_children, count_children).
The OTP Erlang sources are the canonical reference for every key
list and reply shape this crate normalises into typed values.

## Implementation status

The full v0.1 surface is implemented and `ready`. The
foundation-buildout amendment widened the declared domain by
routing several submodules through sans-io codec sibling crates
(per ADR 0017) and adding the `Session` ergonomics layer plus the
`erly-net-kernel` / `erly-global` integration.

**Implemented:**

- `process`, `app`, `ets`, `system` submodules with the per-verb
  `(DistMessage, ReplyParser)` triple shape.
- The full OTP-documented key sets for `process_info/2`,
  `system_info/1`, and `statistics/1` (the typed enums and
  parsers live in the `ready` codec crates `erly-process-info`
  and `erly-system-info`; cluster delegates). `EtsInfoKey` is
  complete for the `ets:info/1` proplist; the `ets:info/2`
  fixation verbs (`fixed`, `fixation`) cover the in-domain
  fixation keys.
- The five codec-delegated `Session` methods (`net_kernel_state`,
  `peer_node_name`, `net_ticktime`, `globally_registered_names`,
  `whereis_globally`) re-exporting `erly-net-kernel` /
  `erly-global` typed reply shapes, plus `ets_first_keys` via
  `erly_companion`.
- Typed reply values rooted in `erly-symbols`.
- Live differential coverage against a real OTP node:
  `tests/realotp.rs` self-skips when `epmd`/`erl` are absent and
  runs by default otherwise (every v0.1 verb, including the codec-
  delegated ones and the ETS fixation verbs against a real fixed
  table).
- Committed ADR-0008 differential oracle for the inline `ets`
  reply parsing: `tests/fixtures/cluster_ets_oracle.toml`
  (regenerate with `cargo xtask gen-cluster-ets-oracle`);
  oracle test at `tests/oracle_ets.rs` -- runs by default.
  12 scenarios cover all distinct decode branches in `parse_all`,
  `parse_info`, `parse_fixed`, and `parse_fixation`.

**Deferred (not blocking ready):**

- `ets` delegation to a future `erly-ets` sans-io codec sibling
  (Open Question 8): the `ets::all` / `ets::info` verbs are inline
  today; migration waits for the sibling crate to exist. The
  current inline shape is complete and correct; this is an
  internal-structure refactor, not a surface gap.

## Scope

A single crate with four submodules (`process`, `app`, `ets`,
`system`) plus a small `Session` ergonomics layer. Trace
streaming (`erlang:trace/3` event subscription) lives in
`erly-trace-blocking` (live-node), not here -- the asynchronous
multi-event tracer-pid shape does not fit the
`(DistMessage, ReplyParser)` triple this crate is built around.
See Out of scope.

### Crate-wide shape

The public API is five domain modules plus a root that carries the
crate-wide types. Re-exports follow that split rather than flattening
onto the root: a type that belongs to one domain is re-exported by that
domain's module and named `module::Type` by the signatures that return
it (`Result<system::SystemInfo, _>`, `Result<Vec<code::ModuleEntry>, _>`);
a type the root itself spells is re-exported at the root.

```rust
// Crate-wide -- root.
pub use erly_erldist::{Adapter, DistEvent, DistMessage, NodeDownReason};
pub use erly_etf::Term;
pub use erly_global::GlobalError;
pub use erly_net_kernel::{DistState, NetKernelError, NetTicktime,
                          NodenameOutcome};
pub use erly_rpc::{PendingId, Rpc, SpawnNotNegotiated, Status};
pub use erly_symbols::{Atom, NodeName, NodeNameError, Pid, Port, Ref};

// Domain-owned -- the module that deals in them.
// app::ApplicationEntry, code::{ModuleEntry, ModuleSource, ModuleStatus},
// process::{Item, ProcessInfo, ...}, system::{SystemInfo, MemorySnapshot, ...}
```

`net_kernel:nodename/0` has its own two-armed answer type, named
`NodenameOutcome` in the codec so it does not shadow the identity
`NodeName` -- the same distinction the `-blocking` and `-tokio`
siblings preserve.

Every submodule entry point follows the same pattern:

```text
pub fn <verb>(
    rpc: &mut Rpc,
    args: <Args>,
) -> Result<(PendingId, DistMessage, ReplyParser), ClusterError>;
```

The caller:
1. Calls the cluster-side verb to get the triple.
2. Sends the `DistMessage` over their connection.
3. Polls until `Rpc::poll(pending_id)` is `Ready(reply)`.
4. Hands the `reply` to the `ReplyParser` to get the typed
   result.

The triple-return shape keeps every operation sans-io and
adapter-agnostic. A caller using `erly-erldist-blocking`
wires it into a 5-line helper; an async caller wires it into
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
) -> Result<(PendingId, DistMessage, ReplyParser<Option<ProcessInfo>>), ClusterError>;

pub fn registered(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<RegisteredEntry>>), ClusterError>;

pub fn whereis(rpc: &mut Rpc, name: Atom) -> Result<(PendingId, DistMessage, ReplyParser<Option<WhereisTarget>>), ClusterError>;

pub fn is_alive(rpc: &mut Rpc, pid: Pid) -> Result<(PendingId, DistMessage, ReplyParser<bool>), ClusterError>;
```

`WhereisTarget` is `Pid(Pid) | Port(Port)` -- OTP's
`erlang:whereis/1` returns `pid() | port() | undefined`
(`erts/preloaded/src/erlang.erl` whereis/1 spec). A name
registered via `register/2` against a port (e.g. a `gen_tcp:listen`
socket registered for service discovery) resolves to a `port()`.
The narrow enum lives next to `whereis` rather than reusing
`erly-process-info::LinkTarget` (which spans a wider `Pid | Port |
Atom` domain for `process_info(_, links)`).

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
every unit variant; callers reach for it when they want a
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

The curated 23-key default covers a standard top-N process view.
A caller wanting `initial_call` or `parent` constructs its own
`ProcessInfoKeys` set rather than waiting for the default to
grow; the typed surface accepts every documented variant.

`info` returns `None` when OTP replies `undefined` because the
process exited, otherwise `Some(ProcessInfo)`. Every field in
`ProcessInfo` is `Option<T>` because `process_info/2` returns
only the keys it could resolve. Field types use `erly-symbols`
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

pub fn count_children(rpc: &mut Rpc, root: SupervisorRef) -> Result<(PendingId, DistMessage, ReplyParser<ChildCounts>), ClusterError>;

pub fn application_master_child(rpc: &mut Rpc, master: Pid) -> Result<(PendingId, DistMessage, ReplyParser<Option<Pid>>), ClusterError>;
```

`count_children` calls `supervisor:count_children/1` for the given
supervisor ref and returns a `ChildCounts` value with `specs`, `active`,
`supervisors`, and `workers` counters. Complements
`supervision_tree` (which returns child pids) with the four-counter
summary that OTP's `supervisor:count_children/1` provides.

`application_master_child` calls `application_master:get_child/1` for
an application master pid and returns the root supervisor pid, or `None`
when the master returns `error` (application not yet started or not
running). Pairs with `application_master` (which gives you the master
pid for an application name) to traverse from application name all the
way down to the root supervisor.

`ApplicationEntry` is `pub use erly_app_runtime::ApplicationEntry`
-- the sans-io codec crate owns the canonical type per
ADR 0017. The shape (`name: Atom, description: String, version:
String`) mirrors `application:which_applications/0`'s 3-tuple.
`which_applications` and `loaded_applications` delegate to
`erly_app_runtime`'s public encoders + decoders so the two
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
    pub id: Term,             // child_id can be any term
    pub kind: ChildKind,      // Worker | Supervisor
    pub pid: Option<Pid>,     // None if not running
    pub modules: ChildModules, // Static([module()]) | Dynamic
}

enum ChildModules {
    Static(Vec<Atom>), // explicit module list
    Dynamic,           // `dynamic` sentinel (e.g. simple_one_for_one)
}
```

**Shape note**: `app::ChildSpec` and `app::ChildCounts` are local to this
crate and intentionally differ in shape from `erly-supervisor::ChildSpec`
and `erly-supervisor::ChildCounts`. The cluster shapes mirror OTP's
`which_children/1` and `count_children/1` reply tuples (introspection
output); `erly-supervisor::ChildSpec` is a spec-builder for starting
children (input). The field sets do not overlap: the cluster shape has
no `restart_type`, `shutdown`, or `significant` fields; the supervisor
builder shape has no `pid` or `kind` fields. The duplication is
by-design, not an oversight.

`Session::supervision_tree` issues one `which_children/1` call
against the requested supervisor and returns the immediate
children. Recursing into `ChildKind::Supervisor` children is a
deferred follow-on (Open question 3); today callers that want
the full tree drive the recursion themselves on the typed
result. A batched single-round-trip walk via a
companion-side helper is the natural follow-on once the walk
surfaces as a bottleneck (see Open question 3); the
companion-deployment story matches `ets::first_keys` and
`erly-anchor`'s already-paved path.

### `ets` submodule

```text
pub fn all(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<EtsTableId>>), ClusterError>;

pub fn info(rpc: &mut Rpc, table: EtsTableId, keys: EtsInfoKeys) -> Result<(PendingId, DistMessage, ReplyParser<Option<EtsInfo>>), ClusterError>;

pub fn first_keys(rpc: &mut Rpc, table: EtsTableId, max: usize) -> Result<(PendingId, DistMessage, ReplyParser<Vec<Term>>), ClusterError>;

// ets:info/2 fixation keys (not part of the ets:info/1 proplist).
pub fn fixed(rpc: &mut Rpc, table: EtsTableId) -> Result<(PendingId, DistMessage, ReplyParser<Option<bool>>), ClusterError>;

pub fn fixation(rpc: &mut Rpc, table: EtsTableId) -> Result<(PendingId, DistMessage, ReplyParser<Option<EtsFixation>>), ClusterError>;
```

`EtsTableId` is `Reference(Reference) | Name(Atom)` (the two
shapes `ets:all/0` returns; the same shapes accepted by
`info`/`first` calls).

`EtsInfoKeys` covers the v0.1-supported subset: `name`, `type`,
`size`, `memory`, `owner`, `protection`, `keypos`,
`heir`, `read_concurrency`, `write_concurrency`, `compressed`.

`EtsInfoKey::ALL` is the complete `ets:info/1` proplist
(verified against `ets.erl:577-594`): `name`, `type`, `size`,
`memory`, `owner`, `protection`, `keypos`, `heir`,
`read_concurrency`, `write_concurrency`, `compressed`, `id`,
`named_table`, `node`, `decentralized_counters`. The `info` verb
calls `ets:info/1` once and filters client-side, so the enum
mirrors exactly what that one round trip returns.

`info` returns `Option<EtsInfo>` because OTP's bare `undefined` reply means
the table does not exist. `None` represents that table-level absence;
`Some(EtsInfo)` represents a table that existed when OTP answered. The
individual fields inside `EtsInfo` remain optional because callers select a
key subset and some keys may be absent for a particular table shape. These
two levels are intentionally distinct.

`ets:info/2` accepts five further keys that `ets:info/1` does
*not* return; these are covered (or classified out) separately,
since they need the keyed two-arg call:

- `fixed` and `safe_fixed_monotonic_time` -- **implemented** as
  the `fixed` and `fixation` verbs (and `Session::ets_fixed` /
  `Session::ets_fixation`). Fixation state is an in-domain
  forensic axis: OTP's own docs flag tables "fixed for too long"
  as a memory-growth symptom. See the *fixation* note below.
- `safe_fixed` -- **out of domain.** Same shape as
  `safe_fixed_monotonic_time` but with an `erlang:timestamp/0`
  fixation time that OTP documents as *not* time-warp-safe
  (`ets.erl:628-634`: "safe code must use
  `safe_fixed_monotonic_time` instead"). Modelling the variant
  OTP tells callers not to use would propagate the footgun.
- `binary` -- **deferred (engineering reason).** OTP documents
  the value as `{BinaryId, BinarySize, BinaryRefcCount}` tuples
  but explicitly reserves the right to change or remove it
  without notice (`ets.erl:608-613`); a typed parser would
  encode an unstable shape. Surface it when OTP stabilises it.
- `stats` -- **out of domain.** OTP: "internal statistics ...
  used by OTP test suites. Not for production use"
  (`ets.erl:654-657`). Modelling a non-production internal
  shape contradicts the production-grade bar.

`first_keys` calls `erly_companion:ets_first_keys(Table, Max)`
on the peer (the same operator-deployed `erly_companion` library
`erly-anchor` calls into; see that crate's scope doc for the
deployment story). Reply shape is `{ok, [Key]} | {error, Reason}`. The
call requires `erly_companion` on the peer's code path; absence
surfaces as `ClusterError::CompanionRequired` (returned at the
build step when an upfront `code:which/1` probe is used) or as
a `BadReply` carrying the OTP `undef` error term when the call
is issued blind. Operator deployment of `erly_companion`
mirrors the `erly-anchor` story exactly.

Callers who only want chatty key-by-key iteration without the
companion library can still drop down to `erly-rpc` and pair
`ets:first/1` with `ets:next/2`. The crate's `first_keys`
verb is the bounded "give me up to `max` keys in one round
trip" shape; row-level value access remains deferred (see
Out of scope).

`fixed` and `fixation` query the keyed `ets:info/2` (one round
trip each) because the fixation keys are absent from the
`ets:info/1` proplist. Both return `Option`: `None` maps OTP's
`undefined` (the table does not exist), distinguishing a missing
table from an unfixed one. `fixed` returns `Some(bool)` -- whether
the table is fixed by any process, including the temporary
fixations `select`/`match` traversals take. `fixation` returns the
richer `EtsFixation`: `NotFixed`, or `Fixed { since_monotonic_time,
holders }` where `since_monotonic_time` is the
`erlang:monotonic_time/0` value at fixation (native units, may be
negative) and `holders` is one `(Pid, refcount)` per fixing
process. The shape is differentially validated against a real
fixed table in `tests/realotp.rs`.

### `system` submodule

```text
pub fn system_info(rpc: &mut Rpc, key: SystemInfoKey) -> Result<(PendingId, DistMessage, ReplyParser<SystemInfoValue>), ClusterError>;

pub fn memory(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<MemorySnapshot>), ClusterError>;

pub fn statistics(rpc: &mut Rpc, key: StatisticsKey) -> Result<(PendingId, DistMessage, ReplyParser<StatisticsValue>), ClusterError>;

pub fn describe_system_info_value(value: &SystemInfoValue) -> TermDescription;

pub fn describe_statistics_value(value: &StatisticsValue) -> TermDescription;

pub fn system_flag(rpc: &mut Rpc, flag: SystemFlag) -> Result<(PendingId, DistMessage, ReplyParser<SystemFlagPrevious>), ClusterError>;

pub fn nodes_filtered(rpc: &mut Rpc, filter: NodeFilter) -> Result<(PendingId, DistMessage, ReplyParser<Vec<NodeName>>), ClusterError>;

pub fn schedulers_online(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<u32>), ClusterError>;

pub fn nodes(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<NodeName>>), ClusterError>;

pub fn nodes_connected(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<NodeName>>), ClusterError>;

pub fn node(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Atom>), ClusterError>;
```

`system_flag` wraps `erlang:system_flag/2`. Delegates to `erly-system-info`
for both encoding and decoding. Returns the previous value of the flag
wrapped in `SystemFlagPrevious`. Out-of-range values surface as
`ClusterError::SystemFlagValueOverflow`.

`nodes_filtered` wraps `erlang:nodes(Filter)`. `NodeFilter` is
`erly_system_info::NodeFilter` (re-exported from `erly-system-info` per
ADR 0017), covering the four OTP filter atoms: `connected` (all connected
nodes, including hidden), `visible` (published nodes only), `hidden`
(hidden nodes only), `this` (the local node itself). Malformed nested
`Multi` values surface as `ClusterError::NestedNodeFilter`. Returns a
`Vec<NodeName>`.

`nodes_connected` is a convenience wrapper around `nodes_filtered` with
`NodeFilter::Connected` pre-applied. Preferred over `nodes/0` for
partition diagnostics and topology surveys because hidden initiator-side
peers are invisible to `erlang:nodes/0`.

`node` wraps `erlang:node/0`. Zero side effects on the peer; returns the
peer's own node name atom. This is the sans-io codec counterpart to
`Session::probe` (below). It follows the same codec-function shape as the
rest of the `system` submodule.

`SystemInfoKey` is `erly_system_info::SystemInfoKey` (ADR 0017
codec sibling, `ready`). It covers the **complete** set of OTP's
plain-atom `erlang:system_info/1` keys (verified against
`erlang.erl` ~10409-10506): the scheduler / dirty-scheduler axes,
the identity / build axes (`system_architecture`, `wordsize`,
`creation`, `nif_version`, ...), the size-unsafe / allocator-dump
shapes (`allocated_areas`, `allocator`, `procs`, `cpu_topology`,
...), `update_cpu_info`, and the settings-introspection keys.
The four *parameterised* forms (`{allocator, Alloc}`,
`{allocator_sizes, Alloc}`, `{cpu_topology, _}`, `{wordsize, _}`)
are the only `system_info` keys not modelled; that is a
`erly-system-info` scope decision documented in that crate, not a
`erly-cluster` gap. `erly-cluster` exposes the full enum
unchanged via `Session::system_info` / `system_info_one`.

**Design note**: `system_info` takes a single key per call. Batching
would require passing an external fun reference across the wire
(`Term::Export`), which was not verified to be correctly wired for all
OTP versions. The `Session::system_info` method issues N sequential
round trips and assembles `SystemInfo`. Its `timeout` is a per-key
round-trip budget, not a total aggregate deadline; a slow peer can take
up to `keys.len() * timeout` before the wrapper returns. A key the peer
rejects with a `badarg` exception (`{badrpc, badarg}`,
`{badrpc, {'EXIT', badarg}}` or `{badrpc, {'EXIT', {badarg, _}}}`)
leaves the corresponding `SystemInfo` field absent (`None`) and does
not abort the slice: a count the node did not give is absence, not a
zero. Every other error (`Timeout`, `NodeDown`, `BadReply`, or any
other `badrpc` reason) returns `Err` immediately without querying the
remaining keys. This is the simpler, correct choice for v0.1;
fun-passing batching can be revisited if the N-call latency becomes a
problem in practice.

`MemorySnapshot` mirrors `erlang:memory/0`'s keylist:
`total`, `processes`, `processes_used`, `system`, `atom`,
`atom_used`, `binary`, `code`, `ets`, all in bytes.

`StatisticsKey` is `erly_system_info::StatisticsKey` (ADR 0017
codec sibling, `ready`) and covers the **complete** OTP
`erlang:statistics/1` key set (verified against
`erlang.erl` ~9372-9430): `run_queue`, `runtime`, `wall_clock`,
`reductions`, `scheduler_wall_time(_all)`, `garbage_collection`,
`io`, `active_tasks(_all)`, `run_queue_lengths(_all)`,
`total_active_tasks(_all)`, `total_run_queue_lengths(_all)`,
`context_switches`, `exact_reductions`, and
`microstate_accounting`. Each returns a typed `StatisticsValue`
shaped per the OTP source (some are 2-tuples, some are lists of
per-scheduler values). `erly-cluster` exposes the full enum
unchanged via `Session::statistics`.

`describe_system_info_value` and `describe_statistics_value`
recover the original ETF shape represented by an already-decoded
value. Higher-level aggregations use them when they accept only a
specific value variant but still need an accurate
`ReplyParseError::UnexpectedShape` diagnostic.

### `code` submodule

```text
pub fn all_loaded(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<ModuleEntry>>), ClusterError>;

pub fn module_status_all(rpc: &mut Rpc) -> Result<(PendingId, DistMessage, ReplyParser<Vec<(Atom, ModuleStatus)>>), ClusterError>;

pub fn which(rpc: &mut Rpc, module: Atom) -> Result<(PendingId, DistMessage, ReplyParser<Option<ModuleSource>>), ClusterError>;

pub use erly_code::ModuleEntry;
pub use erly_code::ModuleSource;
pub use erly_code::ModuleStatus;
```

Read-only code-server introspection queries. Delegates to `erly-code` for
envelope encoding and reply decoding per ADR 0017 (same delegation pattern
as `cluster::system` to `erly-system-info` and `cluster::app` to
`erly-app-runtime`).

`all_loaded` wraps `code:all_loaded/0`: returns a `Vec<ModuleEntry>` where
each entry carries the module atom and its `ModuleSource` (`Preloaded` for
preloaded modules, or `Path(String)` for file-system modules).

`module_status_all` wraps `code:module_status/0`: returns
`Vec<(Atom, ModuleStatus)>` where `ModuleStatus` is one of `Loaded`
(object code matches what is on disk), `Modified` (disk has a newer
version), or `Removed` (the module's beam file no longer exists).

`which` wraps `code:which/1`: returns `Some(ModuleSource)` when the module
is on the peer's code path (an absolute file path, `Preloaded`, or
`CoverCompiled`), or `None` when the code server replies `non_existing`.
Per-module source-path lookup complements `all_loaded` and
`module_status_all` for the cluster-survey use case. The same `code:which/1`
wire shape backs the internal companion-presence probe used by
`Session::ets_first_keys`; `which` exposes it as a first-class per-module
verb delegating to `erly-code`'s `encode_which_call` / `parse_which_reply`.

`ModuleEntry`, `ModuleSource`, and `ModuleStatus` are re-exported from
`erly-code` so callers of `erly-cluster` do not need to add `erly-code`
as a direct dependency for the common introspection case.

**Rationale for inline placement.** Three thin wrappers that delegate their
wire shape to `erly-code` do not justify a separate `erly-cluster-code`
sibling crate. Cluster-survey use cases (finding which modules are loaded,
checking for modified or removed modules relative to disk) want these
alongside the process- and system-level introspection verbs, not in a
separate crate. The no-shapeless-new-crates non-goal applies: splitting
these helpers into their own crate produces a crate with no articulable
differentiation from the existing module that delegates them.

### `Session` ergonomics layer

```text
pub struct Session<'a, A> {
    rpc: &'a mut Rpc,
    adapter: &'a mut A,
}

// Adapter trait is re-exported from erly-erldist (sans-io tier);
// see that crate's docs for the trait surface and the
// DistEvent::Closed-emission contract every adapter must honour.
pub use erly_erldist::Adapter;

impl<'a, A: Adapter> Session<'a, A> {
    pub fn new(rpc: &'a mut Rpc, adapter: &'a mut A) -> Self;

    pub fn process_list(&mut self, timeout: Duration) -> Result<Vec<Pid>, SessionError<A::Error>>;
    /// Returns `None` when OTP reports `undefined` for an exited process.
    pub fn process_info(
        &mut self,
        pid: Pid,
        keys: process::ProcessInfoKeys,
        timeout: Duration,
    ) -> Result<Option<process::ProcessInfo>, SessionError<A::Error>>;
    // ... one method per submodule entry point ...

    // Zero-side-effect readiness probe.
    pub fn probe(&mut self, timeout: Duration) -> Result<Atom, SessionError<A::Error>>;

    // net_kernel / global delegation (sans-io codec siblings;
    // ADR 0017). Each method builds the RPC via the sibling's
    // `encode_*_call` and parses the reply via its `parse_*_reply`.
    // app submodule delegation
    pub fn supervision_tree(&mut self, root: app::SupervisorRef, timeout: Duration) -> Result<app::SupervisionTree, SessionError<A::Error>>;
    pub fn count_children(&mut self, root: app::SupervisorRef, timeout: Duration) -> Result<app::ChildCounts, SessionError<A::Error>>;
    pub fn application_master(&mut self, app_name: Atom, timeout: Duration) -> Result<Option<Pid>, SessionError<A::Error>>;
    pub fn application_master_child(&mut self, master: Pid, timeout: Duration) -> Result<Option<Pid>, SessionError<A::Error>>;

    // system submodule delegation
    pub fn system_flag(&mut self, flag: system::SystemFlag, timeout: Duration) -> Result<system::SystemFlagPrevious, SessionError<A::Error>>;
    pub fn nodes_filtered(&mut self, filter: system::NodeFilter, timeout: Duration) -> Result<Vec<NodeName>, SessionError<A::Error>>;
    pub fn nodes_connected(&mut self, timeout: Duration) -> Result<Vec<NodeName>, SessionError<A::Error>>;

    // ets companion verbs
    pub fn ets_first_keys(&mut self, table: ets::EtsTableId, max: usize, timeout: Duration) -> Result<Vec<Term>, SessionError<A::Error>>;

    // net_kernel / global delegation (sans-io codec siblings; ADR 0017)
    pub fn net_kernel_state(&mut self, timeout: Duration) -> Result<erly_net_kernel::DistState, SessionError<A::Error>>;
    pub fn peer_node_name(&mut self, timeout: Duration) -> Result<erly_net_kernel::NodenameOutcome, SessionError<A::Error>>;
    pub fn net_ticktime(&mut self, timeout: Duration) -> Result<erly_net_kernel::NetTicktime, SessionError<A::Error>>;
    pub fn globally_registered_names(&mut self, timeout: Duration) -> Result<Vec<Term>, SessionError<A::Error>>;
    pub fn whereis_globally(&mut self, name: Term, timeout: Duration) -> Result<Option<Pid>, SessionError<A::Error>>;

    // code submodule delegation
    pub fn code_all_loaded(&mut self, timeout: Duration) -> Result<Vec<code::ModuleEntry>, SessionError<A::Error>>;
    pub fn code_module_status_all(&mut self, timeout: Duration) -> Result<Vec<(Atom, code::ModuleStatus)>, SessionError<A::Error>>;
    pub fn code_which(&mut self, module: Atom, timeout: Duration) -> Result<Option<code::ModuleSource>, SessionError<A::Error>>;
}
```

`Session::probe` calls `erlang:node/0` and returns the peer's own node
name atom. It is zero-side-effect on the peer and matches the convention
adopted across the `-blocking` family (`TraceClient::probe`,
`EprofClient::probe`, `FprofClient::probe`).

The probe absorbs the fresh-connection `NodeDown` race: under workspace-
parallel test load, BEAM's `net_kernel` accepts the handshake a beat
before the dist control plane is fully stable, so the first RPC on a
brand-new connection can see `Status::Unknown` (surfaced as
`SessionError::NodeDown`). Wrapping the probe in
`erly_otp_harness::try_with_retry` with a `NodeDown`-tolerant
classifier provides a deterministic readiness sentinel before any real
work begins. This is the pattern used by
`tests/realotp.rs::warmed_dist_session`.

The `Adapter` trait lives in `erly-erldist` (sans-io tier) and
is re-exported here. The canonical
`impl Adapter for erly_erldist_blocking::DistConnection` lives
in `erly-erldist-blocking` next to the type it impls;
callers wanting the blocking shape add that crate as their
own dep. Cluster stays runtime-agnostic at the trait level
without pulling in `erly-erldist-blocking`'s I/O machinery.

`Session::<verb>` collapses the (build, send, poll, parse)
dance into one call. This is what tools that don't need to
multiplex non-RPC work over the same connection use.

### net_kernel / global delegation

Five `Session` methods cover the distribution-layer and
global-registry queries by delegating their wire shape to
`erly-net-kernel` and `erly-global` (both sans-io codec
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
view in parallel") lives in `erly-cluster-fanout`; see that
crate's scope doc.

### `ClusterError` / `SessionError`

```text
pub enum ClusterError {
    InvalidArgument { reason: &'static str },
    // `SpawnNotNegotiated` is re-exported at the crate root so callers
    // matching this variant need not add `erly-rpc` as a direct dep.
    Encode(erly_rpc::SpawnNotNegotiated),
    /// `erly_companion` (or a future companion module) is not
    /// on the peer's code path. `module` carries the absent
    /// module atom (currently always `erly_companion`).
    /// Returned by companion-backed verbs when an upfront
    /// `code:which/1` probe finds the module missing.
    CompanionRequired { module: erly_symbols::Atom },
    /// `system_flag/2` value exceeds the OTP-supported range for
    /// the selected flag.
    SystemFlagValueOverflow { flag: &'static str, value: u32 },
    /// `NodeFilter::Multi` contained another `Multi`, which OTP's
    /// `nodes/1,2` argument shape does not accept.
    NestedNodeFilter,
}

pub enum SessionError<E> {
    Cluster(ClusterError),
    Adapter(E),
    Timeout,
    BadReply { reason: ReplyParseError },
    BadRpc(Term), // OTP's {badrpc, _} payload
    // ADR 0026: NodeDownReason payload added when Closed event is visible.
    NodeDown { reason: Option<NodeDownReason> }, // Status::Unknown after disconnect
}

pub enum ReplyParseError {
    /// A valid `{badrpc, Reason}` RPC failure envelope. The reason is
    /// summarized so parser errors remain small.
    BadRpc { context: &'static str, reason: TermDescription },
    UnexpectedShape { context: &'static str, got: TermDescription },
    MissingField { context: &'static str, field: &'static str },
    BadNodeName {
        context: &'static str,
        name: String,
        source: erly_symbols::NodeNameError,
    },
    /// The `net_kernel` codec rejected the reply (typed inner
    /// preserved; source chain intact for downcast).
    NetKernel(erly_net_kernel::NetKernelError),
    /// The `global` codec rejected the reply (typed inner
    /// preserved; source chain intact for downcast).
    Global(erly_global::GlobalError),
    /// A companion or BIF reply carrying a documented `{error, Reason}`
    /// payload. The Reason is described (not embedded) to keep the error
    /// small. Distinct from UnexpectedShape: the reply was well-formed;
    /// the remote end said it failed.
    RemoteError { context: &'static str, reason: TermDescription },
}
```

`ReplyParseError::TermDescription` is a small printable
summary following the shared erly diagnostic convention, with
cluster-local variants where this crate benefits from more
domain-specific detail. Error messages do not embed entire
decoded terms.

## Out of scope

### Out of domain

- **Anything requiring code load on the remote node.** Loading
  helper modules to enable richer queries is HCR-safety
  territory and belongs to the rollout / companion-deployment
  layer, not this crate. The one exception is `erly_companion`,
  an operator-deployed library this crate (and `erly-anchor`)
  calls into via RPC for the few verbs that cannot be expressed
  against stock OTP BIFs (`ets::first_keys`). The companion is
  pre-installed by the operator on peer nodes; this crate
  does not load it.
- **Bytecode-level introspection.** `code:get_object_code/1`
  and `beam_lib`-equivalent on the remote node is a separate
  concern that uses `erly-beam-format` + a different RPC
  shape; not this crate. The three thin wrappers that are in
  scope (`code:all_loaded/0`, `code:module_status/0`, and
  `code:which/1`) are documented in the `code` submodule section
  above.
- **Mutation operations.** `erlang:exit/2`,
  `erlang:suspend_process/1`, `code:purge/1`,
  `application:stop/1`, `process_flag/2`, `register/2` belong
  in the ready sibling `erly-cluster-mutate`, which owns the
  broader mutation surface (process control, code purge,
  application lifecycle, name registration, process flags).
  Separation-of-concerns: a tool reaching for an introspection
  toolkit should not carry mutation primitives on the same
  surface. The one mutation verb that stays here is
  `system_flag`, because it delegates to the `erly-system-info`
  codec sibling (same ADR-0017 delegation pattern as the rest
  of the `system` submodule); a tool already calling
  `system_info` against that codec expects the flag setter on
  the same surface. The `erly-cluster-mutate` scope doc
  classifies `system_flag` as out of its domain for the same
  reason (blast radius is node-wide, not process-level).
- **Distributed Erlang-cluster operations** beyond what the
  codec siblings already cover. `global` registry queries
  and `net_kernel` state are now in scope via the
  `erly-global` and `erly-net-kernel` codec sibling
  delegation (see *net_kernel / global delegation* above);
  `pg`/`pg2` group membership and `mnesia` table introspection
  remain separate-crate concerns (`erly-cluster-pg`,
  `erly-cluster-mnesia`, ...) with their own scope docs. The
  framing: each is a substantive query surface with its own
  type-rooted reply shapes (group lists, table replication
  state, transaction logs) that exceeds the "one verb, one
  parser" weight `erly-cluster` keeps per submodule. The
  sibling-crate split lets each evolve on its own oracle and
  fixture cadence; cluster stays focused.
- **Multi-node fan-out and pool management.** Driving the
  same cluster verb across N peers in parallel with per-target
  failure isolation lives in `erly-cluster-fanout` (the
  dedicated multi-adapter composition crate). Peer-connection
  pooling and reconnect lifecycle live in `erly-dist-pool-blocking`.
  This crate stays single-adapter and single-peer; see the
  scope docs for the composition shape.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002;
  callers pick their adapter. `erly-cluster-salsa` (an
  incremental-cache layer over cluster queries) is a focused
  adapter-style crate that ships when its scope doc is nailed
  down. This crate stays sans-io and `Send + Sync + 'static`.
- **DoS hardening.** Per stewardship trust model, we trust the
  authenticated peer at the dist layer. Reply-size bounds
  inherit from `erly-erldist`'s caps.
- **`ets:info(_, safe_fixed)` and `ets:info(_, stats)`.**
  `safe_fixed` is the wall-clock (`erlang:timestamp/0`) twin of
  the modelled `safe_fixed_monotonic_time`; OTP documents it as
  not time-warp-safe and tells callers to use the monotonic form
  instead (`ets.erl:628-634`), so modelling it would propagate a
  footgun. `stats` is OTP-internal ("used by OTP test suites. Not
  for production use", `ets.erl:654-657`); a typed surface for a
  non-production internal shape contradicts the production-grade
  bar. The in-domain fixation axis is covered by the `fixed` /
  `fixation` verbs.
- **`dets` table introspection on a remote node.** The local
  on-disk file shape is owned by the separate `erly-dets`
  crate; remote-node `dets:info/1` queries are mechanically
  similar to the `ets::info` path but with their own
  (non-overlapping) typed shapes. A `cluster::dets` submodule
  is a focused future addition once a `erly-dets`-codec-pair
  exists to delegate to per ADR 0017; today's `erly-dets`
  scope is file-format only, not RPC.

### Deferred (with engineering reason)

- **`ets:info(_, binary)`.** OTP documents the value as
  `{BinaryId, BinarySize, BinaryRefcCount}` tuples but explicitly
  reserves the right to change or remove the item without notice
  (`ets.erl:608-613`). A typed parser would encode an unstable
  shape; surface it when OTP stabilises the contract. (See the
  `ets` submodule note.)
- **Trace event streaming.** Lives in `erly-trace-blocking`
  (live-node), not here. Tool-builder test: an observability
  tool that wants `dbg`-style trace data over the cluster
  needs `erlang:trace/3` + a tracer-pid receiver. Engineering
  reason: the trace surface is asynchronous and multi-event
  (not a request/reply pair), so it cannot reuse the
  `(DistMessage, ReplyParser)` triple shape. The
  `erly-trace-blocking` scope doc owns the design (recipe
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
- **Companion-side batched `supervision_tree`.** A single
  `erly_companion:supervision_tree(Root)` RPC running the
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
  the `erly_companion` library. The five `Session` methods
  that delegate to `erly-net-kernel` and `erly-global` are
  implemented and re-export the codec siblings' typed reply
  shapes verbatim. No `unsafe`, no `panic!` on user input,
  no `unwrap` outside tests.
- `Session` ergonomics layer re-exports the `Adapter` trait
  from `erly-erldist`; the canonical
  `impl Adapter for erly_erldist_blocking::DistConnection`
  lives in that crate.
- Reply parsers are total over the v0.1 OTP surface (every
  documented reply shape decodes; unexpected shapes return
  `BadReply` with a precise `context`).
- Real-OTP integration test at
  `crates/erly-cluster/tests/realotp.rs`: self-skips via
  `OtpFixture::start` returning `None` when `epmd`/`erl` are
  absent, and runs by default otherwise (the project's self-skip
  discipline, not `#[ignore]`-gating). Spins up `epmd` + an
  OTP node, performs every v0.1 verb against it (including the
  ETS fixation verbs against a real fixed table), asserts
  structural shape. Mirrors the
  `erly-erldist-blocking::tests::realotp` pattern. The
  `OtpFixture` for the `ets::first_keys` and (when present)
  companion-gated verb tests installs `erly_companion` on
  the peer's code path; the
  `Session::net_kernel_state` / `peer_node_name` /
  `net_ticktime` / `globally_registered_names` /
  `whereis_globally` methods are exercised against the live
  node and asserted on structural shape.
- Committed ADR-0008 differential oracle for the `ets` inline
  parsers at `crates/erly-cluster/tests/fixtures/
  cluster_ets_oracle.toml` (regenerate with `cargo xtask
  gen-cluster-ets-oracle`). 12 scenarios cover all distinct
  decode branches: `EtsTableId` Reference/Name dispatch;
  `EtsType` set/bag/ordered_set; `EtsProtection`
  public/protected/private; missing-table `undefined`;
  `fixed` true/false/undefined; `EtsFixation`
  Fixed/NotFixed/undefined. Oracle test at
  `tests/oracle_ets.rs` -- runs by default.
- Unit tests with constructed reply terms covering: every
  parser's happy path; every `ReplyParseError` variant; every
  `ClusterError` variant (including `CompanionRequired`). The
  net_kernel / global delegation methods are covered at the
  session level by mock-adapter tests that round-trip
  representative reply shapes through the codec siblings'
  parsers.
- Layer 6 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-etf`, `erly-rpc`). All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Performance budget

- Workload: cold-to-warm. A cluster introspection tool issues
  on the order of 10-100 calls per session. `erly-cluster` is
  not in any hot loop; the perf bar is "don't be embarrassing."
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
- **Real-OTP integration test.**
  `tests/realotp.rs` -- self-skips when `epmd`/`erl` are absent,
  runs by default otherwise. Walks every v0.1 verb against a real
  `erl` node; asserts the typed shape of each result. The
  fixation verbs stand up a real `safe_fixtable`-held table via a
  boot `-eval` holder process (a single `rpc:call` cannot leave a
  table fixed -- the `rex` worker dies and releases it). The
  integration test is the live differential for the full crate
  surface. For the codec-sibling-delegated verbs, the sibling
  oracles cover the reply-shape truth; the `ets` inline parsing
  has its own committed oracle (see the next bullet).
- **Differential oracle for `ets` inline parsing.**
  `tests/oracle_ets.rs` (runs by default). Committed oracle at
  `tests/fixtures/cluster_ets_oracle.toml`; regenerate with
  `cargo xtask gen-cluster-ets-oracle`. Covers all distinct
  decode branches: `EtsTableId` Reference/Name; `EtsType`
  set/bag/ordered_set; `EtsProtection` public/protected/private;
  missing-table `undefined`; `fixed` true/false/undefined;
  `EtsFixation` Fixed/NotFixed/undefined. The codec-sibling-
  delegated verbs inherit oracle discipline from their
  respective sibling crates per ADR 0017.
- **Session-layer tests** (`tests/session.rs`). Exercises the
  `Session` wrapper against `MockAdapter` -- verifying the
  (build, send, poll, parse) flow collapses correctly. Coverage:
  smoke-path `process_list` happy reply (confirms one envelope
  sent and pids returned); `loaded_applications` happy path;
  one test per `SessionError` variant (Adapter, Timeout, BadRpc,
  BadReply, NodeDown, Cluster) pinning all six variants in one
  file.
- **Mock-adapter unit tests** (`tests/unit.rs ::
  drive_loop_routing`) cover the
  `Status::Unknown -> SessionError::NodeDown` path via
  `erly_otp_harness::mock::MockAdapter::dropping_after_send`,
  the same harness mock the eight live-node live wrappers
  use.
- **No fuzz target.** The reply-shape surface is fully
  enumerated by OTP's documented per-key shapes; fuzzing
  would not surface new shapes. If a regression escapes the
  curated coverage, the fuzz target is added.

## Runtime stance

Sans-io per ADR 0002. Pure data + parsers. `Send + Sync +
'static`. Std-only at the public surface plus `erly-symbols`,
`erly-etf`, `erly-rpc`, `erly-erldist` (for the `Adapter`
trait and the `DistMessage` / `DistEvent` types), and the
sans-io codec siblings `erly-app-runtime`, `erly-process-
info`, `erly-system-info`, `erly-net-kernel`, and
`erly-global`. The canonical `impl Adapter for
DistConnection` lives in `erly-erldist-blocking`; callers
wanting that wiring add the crate as their own dep. Cluster
itself stays runtime-agnostic at the trait level. Nothing in
the dependency closure transitively pulls
`erly-erldist-blocking` in.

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
caller as-is across the pinned OTP range; callers that need
to introspect specific keys do so on the typed `Term`.

## Open questions

1. ~~**`first_keys` helper module.**~~ *Resolved: now in
   scope via `erly_companion:ets_first_keys/2`. Same
   operator-deployment story as `erly-anchor`.*
2. **Trace event streaming.** Deferred. See Out of scope.
   Trigger: a caller surfaces the need.
3. **`Session::supervision_tree` walk strategy.** v0.1 walks
   the tree depth-first issuing one
   `supervisor:which_children/1` per node. A cluster with
   thousands of supervisors is slow under that pattern. A
   batched variant (single RPC running the full walk via a
   companion-side helper) is a candidate follow-on once the
   walk surfaces as a real bottleneck.
4. ~~**`Adapter` trait shape for async adapters.**~~ *Resolved:
   `erly-erldist-tokio` (Status: ready) introduced a separate
   `AsyncAdapter` trait via `trait_variant`, leaving the blocking
   `Adapter` (`&mut self`) shape unchanged. `erly-cluster-tokio`
   (Status: ready) drives the cluster codec over `AsyncAdapter`.
   The blocking `Adapter` did not need to grow.*
5. **Per-call timeout vs per-session timeout.**
   `Session::<verb>` takes `timeout: Duration` per call. A
   per-session default (with per-call override) is more
   ergonomic for long-running tools. Lands when a caller
   surfaces the need.
6. ~~**`TermDescription` list / map / binary lengths optional.**~~
   *Resolved: codec siblings now carry counts; mapping fns
   preserve them.*
7. ~~**Default-feature footprint of live-wrapper delegation.**~~
   *Resolved by ADR 0017 (live-node sans-io / -live split).*
   The three live-wrapper crates (`erly-app-runtime`,
   `erly-process-info`, `erly-system-info`) each split into a
   sans-io codec at layer 4 + a `-live` companion at layer 5.
   Cluster depends on the sans-io codecs directly; the
   `erly-erldist-blocking` transitive bloat dissolves by
   construction. Kept here for the audit trail.
8. **`cluster::ets` is the unconsolidated tail.** The other three
   cluster submodules (`app`, `process`, `system`) delegate to
   sans-io codec siblings per ADR 0017. `cluster::ets` still
   carries its own `EtsInfoKey` / `EtsTableId` / `EtsInfo` types
   and decoders because no `erly-ets` codec crate exists yet.
   **Trigger to act:** when `erly-ets` lands as a live-node pair
   (sans-io codec + `-live`), `cluster::ets` joins the same
   delegation pattern and consolidates the type duplication.
   Until then, the local types stand.
9. ~~**net_kernel / global session-level delegation.**~~
   *Resolved: `erly-net-kernel` and `erly-global` ship as
   ADR-0017 sans-io codec pairs; cluster's `Session` adds
   `net_kernel_state` / `peer_node_name` / `net_ticktime` /
   `globally_registered_names` / `whereis_globally` that
   delegate the wire shape to those codecs.*

## Notes on design choices

Three load-bearing decisions:

- **Triple-return `(PendingId, DistMessage, ReplyParser)`,
  not a `Future`-shaped or callback-shaped API.** The triple
  is the minimal sans-io shape; callers pick how to drive
  the round trip. The `Session` layer collapses it for the
  common synchronous case. A future-shaped API would force a
  runtime; a callback-shaped one would entangle ownership.
- **Per-key typing for `process_info` (and friends), not a
  generic `HashMap<Atom, Term>`.** The keys are a documented,
  bounded set; typing them lets callers `match` on the
  `ProcessInfo` struct without atom-equality dance. The cost
  is one struct definition per OTP key family; the benefit is
  every caller skipping that work.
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
