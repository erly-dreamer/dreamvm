# erly-process-info

Status: ready (post-ADR-0017 split; sans-io codec)
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`,
`erly-erldist`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md`
default; items `parent` (OTP 25+), `async_dist` (OTP 25.3+),
`DictionaryKey` (OTP 26.2+), `label` (OTP 27.2+), and
`priority_messages` (OTP 28+) raise `badarg` on older peers
and surface as `UnexpectedReply`)

## What this crate is

The sans-io codec for `erlang:process_info/1,2` and
`erlang:processes/0`:

- `erlang:process_info(Pid)` -- the BIF-default proplist for a
  pid (17 items chosen by OTP, not by the caller).
- `erlang:process_info(Pid, [Item])` -- explicit-key form
  covering all 41 entries in OTP's `pi_args[]` table, including
  the parameterized `{dictionary, Key}` per-key form.
- `erlang:processes/0` -- the list of all live pids.

This crate owns the wire encoders, the reply decoders, the
closed `Item` enum (41 variants mirroring `pi_args[]`), the
typed reply shapes (`ProcessInfo`, `Mfa`, `MfaLocation`,
`StackFrame`, `StackFrameArity`, `LinkTarget`, `MonitorTarget`,
`MonitorBy`, `MaxHeapSize`, `BinaryRef`, `LastCall`, `LastCalls`,
`Suspending`, `DictionaryEntry`, `GarbageCollection`,
`ProcessStatus`, `ProcessPriority`, `MessageQueueData`), and the
codec error type `ProcessInfoError`. Pure functions over
`erly_etf::Term`; no I/O, no connection management.

Two consumer profiles compose against this surface:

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
property of consumers like `erly-cluster` is preserved by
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
- `~/github/erlang/otp/erts/preloaded/src/erts_internal.erl`:
  - `processes_iterator/0` (the BIF impl path for
    `erlang:processes/0`).

## Scope

### Crate-wide shape

```text
// Encoders.
pub fn encode_process_info_call(pid: &Pid) -> RpcEnvelope;
pub fn encode_process_info_items_call(pid: &Pid, items: &[Item]) -> RpcEnvelope;
pub fn encode_processes_call() -> RpcEnvelope;

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,
    pub label: &'static str,
}

// Decoders.
pub fn parse_process_info_reply(
    term: Term, call: &'static str, requested: &[Item],
) -> Result<Option<ProcessInfo>, ProcessInfoError>;

pub fn parse_processes_reply(
    term: Term, call: &'static str,
) -> Result<Vec<Pid>, ProcessInfoError>;
```

The `requested` slice on `parse_process_info_reply` lets the
decoder distinguish "item was queried but the BIF returned
`undefined`" from "item was not queried" -- per behavioural
guarantee 4 below. An empty slice means "decode whatever items
the proplist carries" (the BIF-default form).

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

`ProcessInfo` is a 41-field struct, every field
`Option<T>`. `Some(v)` when the corresponding `Item` was
queried (or appeared in the BIF-default reply) and the BIF
returned `v`; `None` when the item was not queried OR when the
BIF returned a bare `undefined` for it. Exceptions: `parent`
and `label` use `Option<Option<T>>` because the BIF wraps their
`undefined` return inside the normal `{key, undefined}` tuple
shape.

Sub-shapes: `Mfa { module, function, arity }`; `MfaLocation`
adds optional `file` + `line`; `StackFrame` distinguishes
integer arity from captured args via `StackFrameArity::Arity(u8)
| Args(Vec<Term>)` per `stack_item/0`; `LinkTarget` is
`Pid(Pid) | Port(Port)`; `MonitorTarget` covers
`Process(Pid)`, `ProcessName { name, node }`, `Port(Port)`,
`PortName { name, node }`; `MonitorBy` covers `Pid`, `Port`,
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

// Re-exported from erly-etf (canonical type per CLAUDE.md pitfalls).
pub use erly_etf::TermDescription;
```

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

## Out of scope

### Out of domain

- **Blocking drive loop.** `ProcessInfoClient`, `connect`, `peer`,
  `close`, and the four blocking-only error variants live in
  `erly-process-info-blocking`. ADR 0017 split that surface out
  so the sans-io property is preserved by construction.
- **Process-flag mutation.** `process_flag/2,3` is a write to
  process state; this crate is read-only. Mutation belongs in
  a future `erly-process-control` sibling.
- **`erlang:get_process_info/1`** (an internal BIF preferred
  by ERTS for `Sys` internals). Public consumers use
  `process_info/2`.
- **`erlang:processes_iterator/0`.** Streaming variant; not
  needed at v0.1. A future `processes_stream` decoder lands
  alongside a streaming variant of the live wrapper when a
  consumer profile needs sharded enumeration.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation
  rule.

### Deferred (with engineering reason)

- **Differential oracle against OTP (ADR 0008 + ADR 0017).**
  ADR 0017 mandates that the sans-io codec crate owns the
  committed ADR-0008 differential oracle for its BIF family;
  ADR 0016 (adapter-crate carve-out) applies only to the
  `-blocking` sibling that threads already-decoded values
  through the dist stack, not to this codec crate that
  interprets OTP reply terms. The `erly-process-info`
  oracle would be generated by `cargo xtask
  gen-process-info-oracle` and committed under
  `crates/erly-process-info/tests/fixtures/
  process_info_oracle.toml`.
  *Engineering reason:* the oracle corpus spans 41 `Item`
  variants, 18+ typed reply sub-shapes
  (`Mfa`, `MfaLocation`, `StackFrame`, `LinkTarget`,
  `MonitorTarget`, `MonitorBy`, `LastCall`, `ProcessStatus`,
  `ProcessPriority`, `MessageQueueData`, `GarbageCollection`,
  and more), OTP-version-gated items (`label` OTP 27.2+,
  `priority_messages` OTP 28+), and the parameterized
  `DictionaryKey(Term)` variant whose fixture construction
  requires the mutating `erlang:put/2` BIF on the peer.
  A correct oracle probe needs to set up process state for
  each variant, call the BIF, capture the reply term, and
  emit a deterministic TOML reduction -- a dedicated xtask
  generator buildout. The current unit tests in
  `tests/decoding.rs` (hand-built Term values matching the
  spec) plus the real-OTP integration test in
  `erly-process-info-blocking::tests::realotp` cover the gap
  in the interim.
  *Trigger:* when a consumer surfaces a wire-shape divergence
  that the hand-built unit tests could not catch, or when the
  xtask oracle-generator framework is extended to cover this
  BIF family.
- **`erts_internal:request_system_task`-driven sample.**
  *Engineering reason:* not on the public `process_info`
  surface; reachable from internal-tooling integrations only.
  Earns its place when a tracing-style consumer surfaces.
- **Typed `garbage_collection_info`.** v0.1 carries the raw
  proplist `Term`. *Engineering reason:* the OTP shape is
  more volatile across versions than `garbage_collection`'s
  bounded sub-keys; typing it without a consumer profile that
  pins the exact fields it cares about would invite churn.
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
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`;
  same-layer DAG over `erly-rpc` / `erly-erldist` per
  ADR 0009.
- Differential oracle (ADR 0008 + ADR 0017): deferred with
  engineering reason; see the *Deferred* section. The
  blocking-side `realotp` integration test covers the gap
  in the interim; the `-blocking` crate inherits per
  ADR 0016.
- All five workspace gates green.

## Trust model

Format-crate tier. The decoders trust their input is the bytes
of a real OTP reply (delivered by an authenticated peer).
Malformed bytes surface as `ProcessInfoError::UnexpectedReply`
or `ProcessInfoError::DecodeItem`, not panics. No DoS
hardening.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds.
  Live consumers may issue thousands of `process_info` calls
  per session; per-call work scales with the requested item
  set.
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
- **Lifecycle / reply-unwrapping invariants** live in
  `erly-process-info-blocking::tests`.
- **Real-OTP integration** lives in the blocking crate.
  The `-blocking` crate inherits oracle discipline from this
  crate per ADR 0016 (adapter-crate carve-out).
- **Differential oracle (deferred).** See the *Deferred*
  section below.

## Runtime stance

`Send` (no interior mutability); `Sync` (pure functions).
`!Send + Sync` constraints belong to the live client. Sans-io
per ADR 0002 -- this crate is foundation-tier for the
process_info codec.

## Open questions

1. **Streaming `processes_iterator`.** See *Deferred*.
2. **Typed `garbage_collection_info`.** See *Deferred*.
3. **OTP-version-gated item error shape is a prediction.**
   Items `label` (OTP 27.2+) and `priority_messages` (OTP 28+)
   are absent on some supported peers (our floor is 26+);
   querying either against an older peer raises `badarg`
   server-side and the RPC wrapper returns `{badrpc, _}`,
   which we document as surfacing as `UnexpectedReply`.
   Nobody has run that scenario against a 26.x or 27.0/27.1
   peer; the actual wire shape is not pinned by a test. When
   multi-OTP fixture CI graduates (see
   `docs/stewardship/multi-otp-fixtures.md`), pin the actual
   shape per item. Same pattern as `erly-supervisor.md`'s
   `which_child/2` open question. (`parent` (OTP 25+) and
   `async_dist` (OTP 25.3+) are present on every supported
   peer, so no prediction concern there.)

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
