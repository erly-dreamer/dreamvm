# Scope-doc-vs-code coherence sweep -- axis-1, batch 13, 2026-06

Thirteen-crate slice: remaining adapter crates, substrate and
conformance infrastructure, project-layout crates, BIF codec crates
not yet audited.

## Methodology

Same as batches 1-12: read the scope doc end-to-end noting Status,
public surface block, error table, behavioural guarantees, and
deferred entries with their triggers. Run
`grep -rn 'pub fn|pub struct|pub enum|pub trait|pub type|pub
const|pub use'` over the crate's `src/` directory and compare
against the scope doc's declared surface. Spot-checked method
signatures in source where the scope doc listed specific function
shapes.

## Pre-empt checks

**A) `rpc_timeout` / `set_rpc_timeout` doc gap.**

Of the thirteen crates:

- `erly-cover-tokio`: scope doc documents `rpc_timeout` and
  `set_rpc_timeout` in its surface block; code matches.
- `erly-pg-blocking`: scope doc documents `rpc_timeout` and
  `set_rpc_timeout`; code matches.
- `erly-port-info-blocking`: scope doc documents `rpc_timeout`
  and `set_rpc_timeout`; code matches.
- Remaining ten crates have no RPC timeout surface (codec, host,
  or non-RPC crates). No gap.

**B) `Status: anticipated` + non-stub `src/`.**

No flip candidates. All thirteen crates have a `ready` (or
`ready (v0.1)`) Status with a real `src/` tree.

## Thirteen crates audited

1. erly-cover-tokio
2. erly-global-host-tokio
3. erly-msacc
4. erly-node-substrate
5. erly-node-substrate-conformance
6. erly-pg-blocking
7. erly-port-info
8. erly-port-info-blocking
9. erly-process-info
10. erly-project
11. erly-project-lock
12. erly-project-probe
13. erly-system-info

## Findings

### erly-cover-tokio

**Finding 1: `with_adapter` constructor is public but not in the
surface block**

- Scope doc (Scope section, public surface): the surface block
  declares only the `connect` constructor under
  `impl CoverTokioClient<erly_erldist_tokio::DistConnection>`.
  No `with_adapter` is listed.
- Code (`crates/erly-cover-tokio/src/client.rs` line 114):
  `pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo)
  -> Self` is exported. The sibling `erly-cover-blocking` likewise
  exposes `with_adapter` as a first-class entry point for TLS dist
  and tests per ADR 0024; the tokio crate follows the same pattern
  but the scope doc was not updated.
- Severity: **drift** -- consumers reading the scope doc to
  discover the TLS / test-adapter entry point will not find it.
- Resolution: add `with_adapter` to the surface block under
  `impl<A: AsyncAdapter + Send + 'static> CoverTokioClient<A>`,
  noting the ADR 0024 first-class entry-point role. Mirror the
  blocking sibling's scope doc framing.

### erly-global-host-tokio

No drifts found. `GlobalHost::new`, `new_allowing_multi_name`,
`Default` (via `#[derive(Debug, Default)]` on the struct),
`register_name`, `unregister_name`, `whereis_name`, `send`,
`registered_names`, `registered_count`, and the
`GlobalHostError` type alias all match the scope doc's Surface
section exactly. Status `ready` is appropriate.

### erly-msacc

**Finding 1: `MsaccCounter::MicrosecondsWithCount` and
`MsaccCounter::PercentWithCount` are public but absent from
the Public API block**

- Scope doc (Scope section, Public API block): declares
  `MsaccCounter` with two variants:
  `Microseconds(u64)` and `Percent { thread: f64, system: f64 }`.
- Code (`crates/erly-msacc/src/types.rs` line 158):
  `MsaccCounter` has four variants; the two additional variants
  are `MicrosecondsWithCount { value: u64, count: u64 }` and
  `PercentWithCount { thread: f64, system: f64, count: u64 }`,
  produced when OTP is compiled with `ERTS_ENABLE_MSACC_STATE_COUNTERS`.
- Context: the scope doc does mention these variants in its Deferred
  section under "ERTS_MSACC_STATE_COUNTERS differential oracle" --
  it says "The parser handles both shapes (producing
  `MsaccCounter::MicrosecondsWithCount` and
  `MsaccCounter::PercentWithCount`), validated via constructed-input
  unit tests." So the deferred section is accurate and knows the
  variants are implemented; the Public API block was not updated to
  reflect the complete enum.
- Severity: **drift** -- the Public API block shows only two
  variants; a consumer reading it will not know about
  `MicrosecondsWithCount` / `PercentWithCount` and cannot exhaustively
  match on `MsaccCounter`. The code is correct and the deferred
  section is accurate; only the Public API block is stale.
- Resolution: update the `MsaccCounter` enum block in the Public
  API section to include all four variants. The deferred-section
  note about differential oracle coverage remains unchanged.

### erly-node-substrate

**Finding 1: `try_decode_system_message`, `classify_system_message`,
and `SystemMessageEnvelope` are public but not in the In Scope
surface block**

- Scope doc (Scope section, In scope list): enumerates the type
  and value types lifted to this crate: `SendTarget`, `LinkTarget`,
  `GenCallEnvelope`, `GenCallTag`, `SpawnOptions`, `SubstrateEvent`,
  `SystemMessage`, `SpawnMfa`, `SpawnOpts`, `SpawnRequest`,
  `SpawnResponse`. The design-notes section references `SystemMessage`
  and the revision log mentions that `SystemMessage` was "lifted here
  from `erly-node-blocking`." Neither `SystemMessageEnvelope` nor
  the two helper functions appear anywhere in the In Scope section.
- Code (`crates/erly-node-substrate/src/system.rs`):
  `pub struct SystemMessageEnvelope { ... }`,
  `pub fn try_decode_system_message(message: &Term)
  -> Option<SystemMessageEnvelope>`, and
  `pub fn classify_system_message(request: Term) -> SystemMessage`
  are all exported from `lib.rs` (line 43:
  `SystemMessage, SystemMessageEnvelope, classify_system_message,
  try_decode_system_message`). Both functions are used in
  `erly-node-blocking` and `erly-node-tokio` to classify inbound
  messages.
- Severity: **drift** -- three public items exported at the crate
  root are absent from the scope doc's surface enumeration.
  `SystemMessageEnvelope` is particularly notable because it is the
  return-type carrier of `try_decode_system_message`; callers cannot
  use the function without knowing the struct.
- Resolution: add `SystemMessageEnvelope`, `try_decode_system_message`,
  and `classify_system_message` to the In Scope list under the
  "Owned value types" bullet or as a standalone "Sys-message helpers"
  entry. Brief rationale: both functions are the implementation of
  the `SubstrateEvent::SysCall` decoding path; they live here because
  `erly-node-blocking` and `erly-node-tokio` share them without
  coupling to each other.

**Finding 2: `monitor_target_to_term` is public but absent from the
In Scope surface block**

- Scope doc: no mention of `monitor_target_to_term` in any section.
- Code (`crates/erly-node-substrate/src/value_types.rs` line 129):
  `pub fn monitor_target_to_term(target: &MonitorTarget,
  node: &NodeName) -> Term` is exported from `lib.rs` (line 43
  `value_types` re-export group). It is used in `erly-node-blocking`
  (three call sites in `node.rs`) to encode a `MonitorTarget` for
  the dist wire format.
- Severity: **drift** -- a public free function at the crate root
  with no scope-doc entry.
- Resolution: add `monitor_target_to_term` to the In Scope surface
  description. It belongs alongside the other value-type helpers
  in the "Owned value types" section; note it is a wire-encoding
  helper for the `MonitorTarget` type that `NodeSubstrate` carries.

### erly-node-substrate-conformance

**Finding 1: `DownTarget` is exported but absent from the DoD
surface list**

- Scope doc (Definition of done bullet, line 234-236): lists the
  public surface as "`Observed`, `ConformanceSubject`,
  `StubSubstrate`, `StubError`, `StubOpLog`, `StubSubstrateOp`,
  and `EchoHost` are the public surface, re-exported from the
  crate root."
- Code (`crates/erly-node-substrate-conformance/src/lib.rs` line 32):
  `pub use observe::{DownTarget, Observed};` -- `DownTarget` is also
  exported. It is the enum carried by `Observed::Down { target:
  DownTarget }` to distinguish what was monitored (a `Pid` vs a
  `Name`) in the scenario observation vocabulary.
- Severity: **drift** -- `DownTarget` is part of the `Observed`
  vocabulary (consumers matching on `Observed::Down` need
  `DownTarget` to pattern-match on the target), but the scope doc's
  DoD surface list omits it.
- Resolution: add `DownTarget` to the DoD bullet's surface list:
  "`Observed`, `DownTarget`, `ConformanceSubject`, ..."

### erly-pg-blocking

**Finding 1: `with_adapter`, `close`, and `peer` are public methods
but absent from the scope doc's surface description**

- Scope doc (Scope section): the "What this crate adds on top of
  the codec" bullet list names only `PgClient`, `connect`,
  `rpc_timeout`/`set_rpc_timeout`, the three blocking methods, and
  `PgClientError`. Neither `with_adapter`, `close`, nor `peer` are
  mentioned anywhere in the scope doc.
- Code (`crates/erly-pg-blocking/src/client.rs`):
  `pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo)
  -> Self` (line 54), `pub fn close(self)` (line 79), and
  `pub fn peer(&self) -> &PeerInfo` (line 73) are all public.
  These three methods are on the canonical phase-9.5 blocking-client
  surface: `with_adapter` is the TLS / test-adapter entry point per
  ADR 0024, `peer` surfaces the remote identity, and `close` is the
  explicit cleanup path.
- Severity: **drift** -- three public methods visible at the crate
  level are undocumented. The `with_adapter` absence in particular
  is an ADR 0024 conformance gap: the ADR mandates `with_adapter`
  as a first-class entry point for non-default transports.
- Resolution: add `with_adapter`, `peer`, and `close` to the Scope
  section's "What this crate adds" list. The `with_adapter` entry
  should note its ADR 0024 role (TLS dist, tests, non-default
  transports). The method shape mirrors `erly-pg-tokio` and
  `erly-process-info-blocking` which already document these.

### erly-port-info

No drifts found. `encode_ports_call`, `encode_port_info_call_all`,
`encode_port_info_call_item`, `parse_ports_reply`,
`parse_port_info_reply`, `parse_port_info_item_reply`, `Item`
(14 variants), `PortInfo` (8 fields), `PortInfoItem` (14 variants),
`Locking` (3 variants: `None`, `PortLevel`, `DriverLevel`),
`RpcEnvelope`, `PortInfoError` (6 variants), and the
`TermDescription` re-export all match the scope doc's Scope section
exactly. Status `ready` is appropriate.

### erly-port-info-blocking

No drifts found. `PortInfoClient`, `connect`, `with_adapter`,
`rpc_timeout`, `set_rpc_timeout`, `ports`, `info`, `info_item`,
`peer`, `close`, and `PortInfoClientError` (with `BadRpc` lifted,
`Codec(_)` wrapping the rest, `PortDead`, `Connect`, `Adapter`,
`RpcTimeout`, `NodeDown`, `ZeroCreation`) all match the scope
doc's Scope section exactly. Status `ready` is appropriate.

### erly-process-info

**Finding 1: `ProcessStatus`, `ProcessPriority`, `MessageQueueData`,
and `StackFrameArity` are exported but absent from the scope doc's
type inventory**

- Scope doc (What this crate is section, lines 27-30): names the
  typed reply shapes as "`ProcessInfo`, `Mfa`, `MfaLocation`,
  `StackFrame`, `LinkTarget`, `MonitorTarget`, `MonitorBy`,
  `MaxHeapSize`, `BinaryRef`, `LastCall`, `LastCalls`, `Suspending`,
  `DictionaryEntry`, `GarbageCollection`." This list omits four
  exported types.
- Code (`crates/erly-process-info/src/lib.rs` line 39-43):
  `pub use types::{..., MessageQueueData, ..., ProcessPriority,
  ProcessStatus, StackFrameArity, ...}` -- all four are exported.
  - `ProcessStatus` -- the 5-variant decoded status from the
    `status` process_info item (values: `exiting`, `garbage_collecting`,
    `waiting`, `running`, `runnable`).
  - `ProcessPriority` -- the 4-variant decoded priority
    (`low`, `normal`, `high`, `max`).
  - `MessageQueueData` -- the 3-variant decoded `message_queue_data`
    setting (`off_heap`, `on_heap`, `mixed`).
  - `StackFrameArity` -- the 2-variant discriminant
    (`Arity(u8)` vs `Args(Vec<Term>)`) carried by `StackFrame`.
- Severity: **drift** -- four public types are undocumented. While
  the `Item` enum names `Status`, `Priority`, `MessageQueueData`,
  `CurrentStacktrace`, and `Backtrace` as items, the corresponding
  value types for the first three are not listed in the surface.
  `StackFrameArity` is the discriminant needed to match on
  `StackFrame::arity`, so a consumer cannot exhaustively match
  without knowing it.
- Resolution: add `ProcessStatus`, `ProcessPriority`,
  `MessageQueueData`, and `StackFrameArity` to the "typed reply
  shapes" list in the What this crate is section, and add them
  to the Scope section's crate-wide shape documentation alongside
  `StackFrame` (which already names `StackFrameArity` in the
  prose description but not in the type inventory).

### erly-project

No drifts found. `detect`, `detect_mix`, `detect_rebar3`,
`detect_gleam`, `Project` (7 public fields), `BuildTool`
(3 variants), `App`, `Dep`, `SourceRoot`, `BeamDir`,
`GleamArtefactDir`, and `ProjectError` (4 variants) all match
the scope doc's Scope section exactly. Status `ready` is
appropriate.

Observation (Open Question 4): the scope doc's own Open Questions
section flags that `Project.deps` is always empty at v0.1 and
asks whether to implement parsing or remove the field. This
self-documented open item is not a scope-doc-vs-code drift (the
scope doc accurately describes the behaviour); it is a forward
action item already captured in the doc.

### erly-project-lock

No drifts found. `parse_rebar_lock`, `parse_mix_lock`, `Lockfile`
(2 fields), `LockedPackage` (5 fields), `PackageSource` (`Hex`,
`Git`, `Unrecognised`), `LockfileError` (5 variants), and
`TermDescription` (re-exported from `erly-etf`) all match the
scope doc's Scope section exactly. The `TermDescription`
re-export from `error.rs` (not `lib.rs` directly) is consistent
with the scope doc's description. Status `ready` is appropriate.

### erly-project-probe

**Finding 1: `strip_ansi` and `decode_latin1_escapes` are public
functions absent from the scope doc's Input shape / surface
description**

- Scope doc (Scope section, Input shape): lists the subprocess
  wrappers (`mix_deps_tree`, `rebar3_tree`, `gleam_deps_tree`,
  `gleam_deps_list`, `probe_deps`) and the pure parsers
  (`parse_mix_deps_tree`, `parse_rebar3_tree`,
  `parse_gleam_deps_tree`, `parse_gleam_deps_list`). No mention
  of `strip_ansi` or `decode_latin1_escapes`.
- Code:
  - `crates/erly-project-probe/src/rebar3.rs` line 388:
    `pub fn strip_ansi(s: &str) -> String` -- strips ANSI escape
    codes from rebar3 output before grammar matching.
  - `crates/erly-project-probe/src/latin1_escape.rs` line 16:
    `pub fn decode_latin1_escapes(input: &str) -> String` --
    decodes `\x{NNNN}` Latin-1 sequences.
  Both are re-exported from `lib.rs` (lines 67-69 / lib.rs
  doesn't explicitly re-export them, but both modules are `pub mod`
  in `lib.rs` so the `pub fn`s are reachable as
  `erly_project_probe::rebar3::strip_ansi` and
  `erly_project_probe::latin1_escape::decode_latin1_escapes`).
- Severity: **drift** -- two normalisation helpers are public
  via public module paths but undocumented. The scope doc's
  Notes section describes the Latin-1 normalisation strategy
  ("rebar3 `\x{NNNN}` escape sequences decoded to UTF-8
  codepoints before grammar matching") but does not surface the
  functions as a documented utility surface.
- Resolution: either declare these as part of the public surface
  (consumers that want to pre-normalise rebar3 output before
  feeding it to `parse_rebar3_tree` would use them), or make them
  `pub(crate)` if the intent is that only the subprocess wrapper
  normalises. The current exposure is consistent with callers
  who feed captured tool output through the pure parsers
  (ADR 0016 test pattern) needing to normalise before parsing.
  Recommend making them explicitly public with scope doc entries
  noting the use case.

### erly-system-info

**Finding 1: `MicrostateAccountingAction`, `MultiSchedulingBlockState`,
`MultiSchedulingState`, `DynamicTrace`, `MultiSchedulingStatus`,
and `SystemLogger` are exported but absent from the scope doc's
type inventory**

- Scope doc (Scope section): the typed keys + values block mentions
  `SystemFlag` and names its sub-types as
  "`MicrostateAccounting`, `MultiScheduling`, ..." (these are
  `SystemFlag` variants). The types produced by decoding
  `SystemFlag` responses (`SystemFlagPrevious`, which carries
  `MicrostateAccountingAction`, `MultiSchedulingBlockState`,
  `MultiSchedulingState`) are not enumerated. Similarly, the
  `SystemInfoValue` union description says "typed union per key:
  `String`, `UnsignedInteger`, `Integer`, `Boolean`, `EmuFlavor`,
  `BuildKind`, `LogicalProcessors`, `TimeOffset`, `TimeWarpMode`,
  `HeapSizes`, `OpaqueTerm`" but does not name `DynamicTrace`,
  `MultiSchedulingStatus`, or `SystemLogger` -- which are also
  variants or helper types exported from the crate.
- Code:
  - `crates/erly-system-info/src/lib.rs` line 36-40 (keys):
    exports `MicrostateAccountingAction`, `MultiSchedulingBlockState`,
    `MultiSchedulingState` alongside the named key enums.
  - `lib.rs` line 41-44 (types): exports `DynamicTrace`,
    `MultiSchedulingStatus`, `SystemLogger` alongside the listed
    types.
  - These are used as variant payloads in `SystemInfoValue`
    (`DynamicTrace(DynamicTrace)`, `MultiScheduling(MultiSchedulingStatus)`,
    `SystemLogger(SystemLogger)`) and in `SystemFlagPrevious`
    (the `MicrostateAccounting` and `MultiScheduling` arms carry
    the corresponding action/state/block types).
- Severity: **drift** -- six public types are undocumented. All
  six are needed by consumers pattern-matching on `SystemInfoValue`
  or `SystemFlagPrevious` variants; a consumer cannot write
  exhaustive match arms without knowing these types.
- Resolution: add `DynamicTrace`, `MultiSchedulingStatus`, and
  `SystemLogger` to the `SystemInfoValue` documentation block.
  Add `MicrostateAccountingAction`, `MultiSchedulingBlockState`,
  and `MultiSchedulingState` to the `SystemFlag` /
  `SystemFlagPrevious` section. Note each type's role as a
  variant payload in the respective union.

## Summary

| Crate | Finding count | Severity |
|---|---|---|
| erly-cover-tokio | 1 | drift |
| erly-global-host-tokio | 0 | clean |
| erly-msacc | 1 | drift |
| erly-node-substrate | 2 | drift |
| erly-node-substrate-conformance | 1 | drift |
| erly-pg-blocking | 1 | drift |
| erly-port-info | 0 | clean |
| erly-port-info-blocking | 0 | clean |
| erly-process-info | 1 | drift |
| erly-project | 0 | clean (self-documented open item noted) |
| erly-project-lock | 0 | clean |
| erly-project-probe | 1 | drift |
| erly-system-info | 1 | drift |

Total findings: 9 (0 blockers, 9 drifts). Standout: `erly-system-info`
has the widest undocumented surface -- six public types needed for
exhaustive matching on `SystemInfoValue` and `SystemFlagPrevious`
variants are absent from the scope doc. `erly-node-substrate` has
two drifts: three public functions/types (`try_decode_system_message`,
`classify_system_message`, `SystemMessageEnvelope`) plus one helper
function (`monitor_target_to_term`) consumed cross-crate but undeclared
in the scope doc's In Scope section. `erly-msacc` has an interesting
case where the Deferred section accurately describes the additional
`MsaccCounter` variants but the Public API block was not updated to
match.
