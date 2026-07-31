# erly-process-info

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md`
default; items `parent` (OTP 25+), `async_dist` (OTP 25.3+),
`DictionaryKey` (OTP 26.2+), `label` (OTP 27.2+), and
`priority_messages` (OTP 28+) raise `badarg` on older peers
and surface as `BadRpc { call, reason }` via the codec's
owned reason extraction)

## What this crate is

The sans-io codec for `erlang:process_info/1,2`,
`erlang:processes/0`, and the `save_calls` form of
`erlang:process_flag/3`:

- `erlang:process_info(Pid)` -- the BIF-default proplist for a
  pid (17 items chosen by OTP, not by the caller).
- `erlang:process_info(Pid, [Item])` -- explicit-key form
  covering all 41 entries in OTP's `pi_args[]` table, including
  the parameterized `{dictionary, Key}` per-key form.
- `erlang:processes/0` -- the list of all live pids.
- `erlang:process_flag(Pid, save_calls, N)` -- the one mutation
  in the `process_flag` family with a sensible remote form: it
  targets an explicit `Pid` and returns the flag's previous
  value. `process_flag/2` (no `Pid` argument; always targets the
  *calling* process) is out of domain -- see below.

This crate owns the wire encoders, the reply decoders, the
closed `Item` enum (41 variants mirroring `pi_args[]`), the
typed reply shapes (`ProcessInfo`, `Mfa`, `MfaLocation`,
`StackFrame`, `StackFrameArity`, `LinkTarget`, `MonitorTarget`,
`MonitorBy`, `MaxHeapSize`, `BinaryRef`, `LastCall`, `LastCalls`,
`Suspending`, `DictionaryEntry`, `GarbageCollection`,
`ProcessStatus`, `ProcessPriority`, `MessageQueueData`), and the
codec error type `ProcessInfoError`. Pure functions over
`erly_etf::Term`; no I/O, no connection management.

Two caller profiles compose against this surface:

- **Blocking**: `erly-process-info-blocking::ProcessInfoClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders,
  drives the RPC round trip, and feeds the reply through these
  decoders. Tool builders that want a synchronous client use
  that crate.
- **Sans-io**: `erly-cluster::process` will (in chunk 2 of
  cluster consolidation) call these encoders + a
  `ReplyParser` wrapped around these decoders to build its
  sans-io triple shape.

ADR 0017 split this crate from a previously-conflated shape
(codec + live client in one layer-5 crate) so the sans-io
property of callers like `erly-cluster` is preserved by
construction at the dep-graph level.

References:

- `~/github/erlang/otp/erts/emulator/beam/erl_bif_info.c`:
  - `pi_args[]` (lines 813-855): the 41-entry item table
    including the `{dictionary, Key}` tuple-form.
  - `pi_1_keys[]` (lines 1007-1025): the 17-item default set
    used by `process_info/1`.
- `~/github/erlang/otp/erts/preloaded/src/erlang.erl`:
  - `process_info/2` spec lines 8398-8445
  - `stack_item/0` type lines 8440-8445
  - `process_flag/3` spec lines 5517-5521; "Failure: `badarg` if
    `Pid` is not a local process" at line 5514
  - `process_flag/2` (no `Pid` parameter; always targets `self()`)
    at line 8013
- `~/github/erlang/otp/erts/preloaded/src/erts_internal.erl`:
  - `processes_iterator/0` (the BIF impl path for
    `erlang:processes/0`).
- `~/github/erlang/otp/lib/kernel/src/rpc.erl`:
  - `handle_call({call, ...})` lines 172-196: each `rpc:call/4`
    invocation runs on a freshly `spawn_monitor`-ed one-shot
    process (line 193), not the long-lived `rex` server itself.
    This is the concrete mechanism behind the `process_flag/2`
    out-of-domain call below.

## Scope

### Crate-wide shape

```text
// Encoders.
pub fn encode_process_info_call(pid: Pid) -> RpcEnvelope;
pub fn encode_process_info_items_call(pid: Pid, items: &[Item]) -> RpcEnvelope;
pub fn encode_processes_call() -> RpcEnvelope;
pub fn encode_process_flag_save_calls_call(pid: Pid, n: u16) -> RpcEnvelope;

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,
    pub label: &'static str,
}

// Query-form discriminator (which OTP arity produced the reply).
pub enum QueryForm {
    Default,  // erlang:process_info/1
    ItemList, // erlang:process_info/2 (list form)
}

// Decoders.
pub fn parse_process_info_reply(
    term: Term, call: &'static str, form: QueryForm, requested: &[Item],
) -> Result<Option<ProcessInfo>, ProcessInfoError>;

pub fn parse_processes_reply(
    term: Term, call: &'static str,
) -> Result<Vec<Pid>, ProcessInfoError>;

pub fn parse_process_flag_save_calls_reply(
    term: Term, call: &'static str,
) -> Result<u16, ProcessInfoError>;
```

The `requested` slice on `parse_process_info_reply` lets the
decoder distinguish "item was queried but the BIF returned
`undefined`" from "item was not queried" -- per behavioural
guarantee 4 below. An empty slice means "decode whatever items
the proplist carries."

The `form` discriminator is load-bearing for the empty-list case.
A bare `[]` (`Term::Nil`) reply is ambiguous on the wire: the
default `/1` form is spec'd `[InfoTuple] | undefined`
(`erts/preloaded/src/erlang.erl:5573-5576`) and never returns `[]`
for a live process (it always carries `status`, `links`, and the
rest of the default items), so a top-level `[]` there is a typed
`UnexpectedReply`, not a fabricated all-`None` `ProcessInfo`. The
explicit `/2` list form is spec'd `InfoTupleList | [] | undefined`
(`erts/preloaded/src/erlang.erl:8684-8692`): an empty item list
(`process_info(Pid, [])`) legitimately returns `[]`, decoding to
`Ok(Some(default))`. `QueryForm::Default` selects the first
reading, `QueryForm::ItemList` the second; the reply term alone
cannot distinguish them, hence the explicit argument.

### `process_flag/3` reply shape

`erlang:process_flag(Pid, save_calls, N)` returns the flag's
previous value directly (a bare `non_neg_integer()`, always in
`0..=10000` for `save_calls` -- `erlang.erl::process_flag/3`
spec, lines 5517-5521); there is no proplist or wrapping tuple.
`N` and the decoded previous value are both typed `u16`: OTP's
documented valid range tops out at 10000 (prose at `erlang.erl`
line 8259, not the `-spec`'s unbounded `non_neg_integer()`), and
`u16` covers that range with margin.

**`Pid` must be local to the node executing the call.** OTP's
doc states "Failure: `badarg` if `Pid` is not a local process"
(`erlang.erl` line 5514); driven over `rpc:call/4` that means
`Pid` must live on the peer node -- the same shape as
`erly-pg`'s `ensure_local` requirement for `join`/`leave`. A
non-local pid surfaces as a `{badrpc, {'EXIT', {badarg, _}}}`
envelope, decoded as `ProcessInfoError::BadRpc`. Any reply that
is not a non-negative integer fitting `u16` surfaces as
`UnexpectedReply` -- there is no per-item shape to distinguish
(unlike `process_info`'s proplist), so `DecodeItem` does not
apply here; no new error variant was added for this one scalar
reply.

### Item enum (41 variants)

```text
pub enum Item {
    RegisteredName, CurrentFunction, InitialCall, Status, Messages,
    MessageQueueLen, Links, Monitors, MonitoredBy, Dictionary,
    TrapExit, ErrorHandler, HeapSize, StackSize, Memory,
    GarbageCollection, GroupLeader, Reductions, Priority, Trace,
    Binary, SequentialTraceToken, Catchlevel, Backtrace, LastCalls,
    TotalHeapSize, Suspending, MinHeapSize, MinBinVheapSize,
    MaxHeapSize, CurrentLocation, CurrentStacktrace,
    MessageQueueData, GarbageCollectionInfo, MagicRef, FullsweepAfter,
    Parent, AsyncDist, DictionaryKey(Term), Label, PriorityMessages,
}
```

Declaration order matches `pi_args[]` exactly. The single
parameterized variant (`DictionaryKey(Term)`) encodes as
`{dictionary, Key}` on the wire; the BIF returns the value for
that specific dictionary key, and multiple `DictionaryKey`
items in one call each deposit one `DictionaryEntry` into
`ProcessInfo::dictionary_keys`.

### Typed reply shapes

`ProcessInfo` is a 41-field struct. Most fields are `Option<T>`:
`Some(v)` when the corresponding `Item` was queried (or appeared
in the BIF-default reply) and the BIF returned `v`; `None` when
the item was not queried OR when the BIF returned a bare
`undefined` for it. Exceptions: `parent` and `label` use
`Option<Option<T>>` because the BIF wraps their `undefined`
return inside the normal `{key, undefined}` tuple shape.
`dictionary_keys` is a `Vec<DictionaryEntry>` because multiple
`DictionaryKey(Term)` items in one query each append one result.

Sub-shapes: `Mfa { module, function, arity }`; `MfaLocation`
adds optional `file` + `line`; `StackFrame` distinguishes
integer arity from captured args via `StackFrameArity::Arity(u8)
| Args(Vec<Term>)` per `stack_item/0`; `LinkTarget` is
`Pid(Pid) | Port(Port)`; `MonitorTarget` covers
`Process(Pid)`, `ProcessName { name, node }`, `Port(Port)`,
`PortName { name, node }`, and `TimeOffset(Atom)` (emitted by
`erlang:monitor(time_offset, clock_service)` per
`erl_bif_info.c:1830-1838`; the `erlang.erl:8420-8422` type
spec is incomplete relative to the implementation);
`MonitorBy` covers `Pid`, `Port`,
`Other(Term)` for NIF-resource monitors; `LastCalls` is
`Disabled | Enabled(Vec<LastCall>)` where `LastCall` is
`Mfa(Mfa) | Send | Receive | Timeout` -- OTP emits bare atoms
`send`, `receive`, `timeout` for built-in pseudo-operations
alongside `{M,F,A}` tuples (the `erlang.erl` type spec is
incomplete; see `erl_bif_info.c` lines 2216-2221);
`ProcessStatus` is a 6-variant enum (`exiting`,
`garbage_collecting`, `waiting`, `running`, `runnable`,
`suspended`) decoded from the `status` item; `ProcessPriority`
is a 4-variant enum (`low`, `normal`, `high`, `max`) decoded
from the `priority` item; `MessageQueueData` is a 2-variant
enum (`off_heap`, `on_heap`) decoded from the
`message_queue_data` item.
Full field-by-field documentation lives in the source
(`src/types.rs`).

### Error type

```text
pub enum ProcessInfoError {
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    DecodeItem {
        call: &'static str,
        item: Item,
        got: TermDescription,
    },
}

// Re-exported from erly-etf (canonical type per AGENTS.md pitfalls).
pub use erly_etf::TermDescription;
```

`BadRpc` moves the peer's reason term into the error verbatim, preserving
its nested storage.

The blocking wrapping (`erly-process-info-blocking::
ProcessInfoClientError`) re-surfaces these three variants and
adds four blocking-only variants (`Connect`, `Adapter`,
`RpcTimeout`, `NodeDown`); `From<ProcessInfoError>` lets blocking
methods `?`-propagate. The former `RpcEncode` variant is gone:
`Rpc::new` is infallible (ADR 0012; `LocalCaller::creation` is
`NonZeroU32`), so the encode path cannot fail.

### Behavioural guarantees

1. **Pure functions.** Encoders and decoders are pure; same
   input always produces same output.
2. **Top-level `undefined` is `Ok(None)`.** A process that has
   exited returns the literal atom `undefined` from
   `process_info/2`; the decoder translates to `Ok(None)`,
   not an error.
3. **Per-item `undefined`** (the BIF skipping an item) is also
   `None` in `ProcessInfo`, except for `parent` and `label`
   where the BIF wraps `undefined` inside `{key, undefined}`
   and we type the field as `Option<Option<T>>`.
4. **Requested vs not-requested distinction** is preserved by
   threading the requested `Item` slice through the decoder.
   When `requested` is empty the decoder accepts whatever
   items appear; otherwise items not in `requested` are
   diagnostic noise but not fatal.
5. **Unknown top-level keys are ignored, nested discriminants
   are not.** Unknown atom keys in the top-level proplist are
   ignored so a newer OTP peer can add process-info items
   without breaking older decoders. Unknown tags inside typed
   nested values, such as `monitors`, are `DecodeItem` errors
   because they select public enum variants and should make OTP
   drift visible.
6. **No fabrication of a live process from a bare `[]`.** A
   top-level `[]` (`Term::Nil`) reply is only a legitimate
   empty result for the explicit `/2` list form
   (`QueryForm::ItemList`); the default `/1` form
   (`QueryForm::Default`) never returns `[]` for a live process,
   so a bare `[]` there is a typed `UnexpectedReply` rather than
   an all-`None` `ProcessInfo`. The two forms are distinguished
   by the `QueryForm` argument, not inferred from the reply
   (which is identical in both cases).

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Atom`, `Pid`, `Port` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Out of domain

- **`process_flag/2`.** Reclassified from "Known gap" (see
  `docs/process/backlog.md`'s former "BIF codec mutation gap"
  entry) after auditing OTP: `process_flag/2`'s signature takes
  no `Pid` argument at all
  (`erts/preloaded/src/erlang.erl` line 8013,
  `process_flag(Flag, Value)`) -- it *always* mutates the
  *calling* process (`erlang:nif_error`'d at line 8345, backed
  by `BIF_P` in the emulator). Driven over `rpc:call/4`, the
  caller is not any long-lived process: `rpc.erl`'s `rex`
  gen_server spawns a **fresh, one-shot process** per call
  (`spawn_monitor(ExecCall)`, `rpc.erl` lines 172-196, spawn at
  line 193) that executes the call, replies, and exits. A remote
  `process_flag/2` call therefore sets a flag on a process that
  is torn down microseconds later -- the mutation is discarded
  before the caller can observe or rely on it. This is not "no
  caller yet"; it is a structural mismatch between the BIF's
  contract (mutate `self()`) and the RPC execution model (no
  caller-stable `self()` to mutate). Contrast with
  `process_flag/3` (shipped, below), whose signature takes an
  explicit `Pid` and is genuinely addressable over RPC.
- **Blocking drive loop.** `ProcessInfoClient`, `connect`, `peer`,
  `close`, and the four blocking-only error variants live in
  `erly-process-info-blocking`. ADR 0017 split that surface out
  so the sans-io property is preserved by construction.
- **`erlang:get_process_info/1`** (an internal BIF preferred
  by ERTS for `Sys` internals). Public callers use
  `process_info/2`.
- **`erlang:processes_iterator/0`.** Streaming variant; not
  on the public `process_info` surface. A streaming decoder
  would need a different I/O model than the BIF-call codec
  wraps.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation
  rule.

### Deferred (with engineering reason)

- **`erts_internal:request_system_task`-driven sample.**
  *Engineering reason:* not on the public `process_info`
  surface; reachable from internal-tooling integrations only.
- **Typed `garbage_collection_info`.** v0.1 carries the raw
  proplist `Term`. *Engineering reason:* the OTP shape is
  more volatile across versions than `garbage_collection`'s
  bounded sub-keys; a typed shape would need per-OTP-version
  maintenance.
- **Typed `magic_ref`.** v0.1 carries `Vec<Term>` (opaque
  NIF-resource binaries). *Engineering reason:* opaque to the
  Erlang side too; typing them requires per-NIF schemas.

## Definition of done for v0.1

- All 41 `Item` variants encode correctly per `pi_args[]`.
- Decoders cover both the BIF-default form and the
  explicit-`[Item]` form.
- `DictionaryKey(Term)` round-trips: encoder produces
  `{dictionary, Key}`; decoder deposits one
  `DictionaryEntry` per matching item.
- Per-error-variant unit tests for `ProcessInfoError`.
- Encoder unit tests pin the wire shape
  (`tests/encoding.rs`).
- `process_flag/3` (`save_calls`): encoder pins the
  `[Pid, save_calls, N]` wire shape; decoder covers the
  integer-reply happy path, the non-integer / negative /
  out-of-`u16`-range `UnexpectedReply` paths, and the
  non-local-pid `BadRpc` path.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`;
  same-layer DAG over `erly-rpc` / `erly-erldist` per
  ADR 0009.
- Differential oracle (ADR 0008 + ADR 0017): scenarios
  committed under `crates/erly-process-info/tests/fixtures/
  process_info_oracle.toml`, regenerated by
  `cargo xtask gen-process-info-oracle`. Covers
  `processes/0`, BIF-default all-items, single-item
  (integer, enum, bool, list, MFA), multi-item, registered
  name absent vs present, non-empty dictionary, dead-pid
  undefined path, `process_flag/3` on a peer-local pid
  (previous value 0), and `process_flag/3` on a non-local pid
  (`BadRpc`).
- All five workspace gates green.

## Trust model

Format-crate tier. The decoders trust their input is the bytes
of a real OTP reply (delivered by an authenticated peer).
Malformed bytes surface as `ProcessInfoError::UnexpectedReply`
or `ProcessInfoError::DecodeItem`, not panics. No DoS
hardening.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds.
  Live callers may issue thousands of `process_info` calls
  per session; per-call work scales with the requested item
  set. Owned mailbox messages, dictionary pairs, dictionary-key
  results, and raw term fields move from the reply into
  `ProcessInfo` without cloning their term trees, including opaque
  `monitored_by` entries. `Pid`, `Port`, and `Atom` identity fields
  retain one shared-backing clone because `Term`'s stack-safe `Drop`
  prevents moving variant fields in safe Rust. Request encoders take
  owned target pids so process sweeps do not clone caller-held
  identities. MFA and stack-location decoders borrow item context and
  clone it only when constructing a typed error. Bounded scalar integer
  decoders use the same lazy error-context path. `max_heap_size` map
  dispatch borrows key atom names and allocates no intermediate strings.
- **Budget.** "Don't be embarrassing." Per-item dispatch is a
  linear walk over the proplist.
- **Benchmarks.** Deferred-with-trigger per ADR 0015. Trigger:
  a cluster-of-thousands workload that bottlenecks on
  per-process decode.

## Test strategy

- **Encoder unit tests** (`tests/encoding.rs`): construct
  expected `RpcEnvelope`s for every `Item` variant including
  `DictionaryKey`; assert wire shape.
- **Decoder unit tests** (`tests/decoding.rs`): construct
  reply `Term` values directly and call `parse_*_reply`
  functions; assert typed results and per-error-variant shape.
  Sans-io; no `Adapter`, no `ProcessInfoClient`.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`,
  4 tests): generative structural assertions over the encoder
  input space. Covers `encode_process_info_call` (arbitrary
  Pid identity space -- id, serial, creation fields), and
  `encode_process_info_items_call` across three cases:
  non-empty unit-variant item lists (12 representative Item
  variants assert bare-atom wire form), DictionaryKey items
  (assert `{dictionary, Key}` tuple encoding for arbitrary
  leaf Terms), and empty item list (asserts Nil encoding).
- **Lifecycle / reply-unwrapping invariants** live in
  `erly-process-info-blocking::tests`.
- **Real-OTP integration** lives in the blocking crate.
  The `-blocking` crate inherits oracle discipline from this
  crate per ADR 0016 (adapter-crate carve-out).
- **Differential oracle** (`tests/oracle.rs`): scenarios
  in `tests/fixtures/process_info_oracle.toml` regenerated
  by `cargo xtask gen-process-info-oracle` (probe at
  `crates/xtask/oracles/process-info/probe.erl`). Scenarios
  cover `processes/0`, BIF-default all-items proplist,
  single-item (memory, message_queue_len, status, trap_exit,
  links, current_function), multi-item ([memory,
  message_queue_len] and [status, priority, trap_exit]),
  registered_name absent (returns `[]`) vs present, non-empty
  dictionary, dead-pid `undefined`, `process_flag/3` on a
  peer-local pid (previous value 0, the default), and
  `process_flag/3` on a pid local to the probe's own control
  node rather than the peer (`BadRpc`). See ADR 0008.

## Runtime stance

`Send` (no interior mutability); `Sync` (pure functions).
`!Send + Sync` constraints belong to the live client. Sans-io
per ADR 0002 -- this crate is foundation-tier for the
process_info codec.

## Open questions

1. **Streaming `processes_iterator`.** See *Deferred*.
2. **Typed `garbage_collection_info`.** See *Deferred*.
3. **OTP-version-gated item `BadRpc` payload is not pinned.**
   Items `label` (OTP 27.2+) and `priority_messages` (OTP 28+)
   are absent on some supported peers (our floor is 26+);
   querying either against an older peer raises `badarg`
   server-side and OTP's `rpc:call/4` wraps that into
   `{badrpc, {'EXIT', {badarg, _}}}`. The codec catches the
   envelope via `erly_rpc::take_badrpc_reason` in
   `crates/erly-process-info/src/decoding.rs` (called from
   the process-info, processes, and process-flag decoders) and
   surfaces it as `ProcessInfoError::BadRpc { call, reason }`.
   The reason-payload shape itself is not pinned by a test
   against a 26.x or 27.0/27.1 peer. When multi-OTP fixture
   CI graduates (see `docs/stewardship/multi-otp-fixtures.md`),
   pin the actual reason shape per item. Same pattern as
   `erly-supervisor.md`'s `which_child/2` open question.
   (`parent` (OTP 25+) and `async_dist` (OTP 25.3+) are present
   on every supported peer, so no prediction concern there.)

## Notes on design choices

- **Declaration order = `pi_args[]` order.** ADR 0011's
  consolidation-sweep discipline applies: variant order
  matches the OTP source verbatim so future-OTP-version
  diffs are visible at-a-glance.
- **`Option<Option<T>>` for `parent` and `label`.** The BIF
  wraps `undefined` inside `{key, undefined}` for these two
  specifically; flattening to `Option<T>` would lose the
  "queried but BIF said undefined" / "not queried" distinction.
- **`DictionaryKey(Term)` over a separate verb.** The wire
  form is just another `Item`; modelling it as a verb would
  duplicate the proplist machinery for one variant.
