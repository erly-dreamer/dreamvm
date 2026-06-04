# Scope-doc-vs-code coherence sweep -- axis-1, batch 12, 2026-06

Twelve-crate slice (cluster/pool tier, doc scanners, Elixir
analysis tier, file I/O family, global-blocking, io-lib).

## Methodology

Same as batches 1-11: read the scope doc end-to-end noting
Status, public surface block, error table, behavioural
guarantees, and deferred entries with their triggers. Run
`grep -rn 'pub fn|pub struct|pub enum|pub trait|pub type|pub
const|pub use'` over the crate's `src/` directory and compare
against the scope doc's declared surface. Spot-checked method
signatures in source where the scope doc listed specific function
shapes.

## Pre-empt checks

**A) `rpc_timeout` / `set_rpc_timeout` doc gap.**

Of the twelve crates:

- `erly-eprof-tokio`: scope doc documents `rpc_timeout` and
  `set_rpc_timeout` in its surface block; code matches.
- `erly-file-blocking`: scope doc documents `rpc_timeout` and
  `set_rpc_timeout`; code matches.
- `erly-global-blocking`: scope doc documents `rpc_timeout` and
  `set_rpc_timeout`; code matches.
- `erly-cluster-tokio`: uses `set_timeout` (not `set_rpc_timeout`);
  the surface block pseudo-code in the scope doc matches that
  naming. No gap; the `_rpc_` prefix was not adopted for the
  timeout mutator in this crate (the blocking sibling uses the same
  naming). Documented separately under findings as a scope-doc
  completeness gap.

No rpc_timeout doc gap for these crates.

**B) `Status: anticipated` + non-stub `src/`.**

No flip candidates. All twelve crates either have a non-anticipated
Status with a real `src/` tree, or (for `erly-file-host`) are a
family-index doc with no `src/` directory and no `Status:` line
(by design: family index docs are not crates).

## Twelve crates audited

1. erly-cluster-tokio
2. erly-dist-pool-types
3. erly-edoc
4. erly-elixir-dbgi
5. erly-elixir-spec
6. erly-eprof-tokio
7. erly-exdoc
8. erly-file
9. erly-file-blocking
10. erly-file-host
11. erly-global-blocking
12. erly-io-lib

## Findings

### erly-cluster-tokio

Status `in-progress` (Wave 4; DoD pending). The scope doc is
explicitly provisional ("DoD + Performance-budget authorship
pending before ready"), so some incompleteness is expected. The
findings below are for completeness tracking.

**Finding 1: surface block lists only core verbs; several shipped
methods are absent**

The scope doc's In Scope list covers the named verb set
(`process_list`, `process_info`, `registered`, `whereis`,
`is_alive`, `which_applications`, `loaded_applications`,
`supervision_tree`, `application_master`, `ets_all`, `ets_info`,
`ets_fixed`, `ets_fixation`, `system_info_one`, `memory`,
`statistics`, `schedulers_online`, `nodes`, `net_kernel_state`,
`peer_node_name`, `net_ticktime`, `globally_registered_names`,
`whereis_globally`).

The code (`crates/erly-cluster-tokio/src/client.rs`) additionally
exports:

- `application_master_child` (present in blocking sibling but not
  listed in the tokio scope doc's In Scope block)
- `count_children`
- `code_all_loaded`
- `code_module_status_all`
- `nodes_filtered`
- `system_flag`

These mirror the blocking sibling's full surface; the tokio scope
doc's surface list was not updated when those methods were added.

- Severity: **drift** (scope doc understates the shipped surface)
- Resolution: add the six methods to the In Scope list when the DoD
  is authored for ready; confirm the scope block mirrors the blocking
  sibling's surface exactly.

**Finding 2: `DEFAULT_TIMEOUT` and `set_timeout` not in scope doc
surface block**

The code exports `pub const DEFAULT_TIMEOUT: Duration` and
`pub fn set_timeout(&mut self, timeout: Duration)`. The scope doc's
In Scope block does not mention either.

- Severity: **drift**
- Resolution: add `DEFAULT_TIMEOUT` and `set_timeout` to the surface
  block during DoD authorship. Note that the naming differs from the
  `-rpc_timeout` / `set_rpc_timeout` convention used by other tokio
  clients (e.g. `erly-eprof-tokio`); the inconsistency should be
  resolved in the DoD pass.

### erly-dist-pool-types

**Finding 1: `FanOutResult<R>` vs `FanOutResult<R, E>` -- wrong
type-parameter count in scope doc**

- Scope doc (Scope section, public surface block): declares
  `pub struct FanOutResult<R> { /* ... */ }` (one type parameter).
- Code (`crates/erly-dist-pool-types/src/types.rs` line 415):
  `pub struct FanOutResult<R, E>` with three fields: `successes:
  Vec<(NodeName, R)>`, `failures: Vec<(NodeName, E)>`, and
  `skipped: Vec<(NodeName, SkipReason)>`.
- Severity: **blocker** -- the scope doc's surface declaration is
  wrong; consumers reading it to understand the API will mis-type
  their code. `E` is the user-closure error type; `FanOutError` is
  a separate pool-level error for `failures` where the pool itself
  (not the closure) could not deliver (Timeout, PeerGone,
  AdapterError, ClosureError).
- Resolution: update the surface block to `pub struct FanOutResult<R,
  E>` with the three field declarations.

**Finding 2: `ConnectError(pub String)` -- scope doc declares a
newtype struct but code is an enum**

- Scope doc (Scope section, public surface block): declares
  `pub struct ConnectError(pub String);` (tuple newtype).
- Code (`crates/erly-dist-pool-types/src/error.rs` line 16):
  `pub enum ConnectError { Underlying(String) }` (single-variant
  enum with a named variant `Underlying`).
- Severity: **drift** -- the shape is close enough that a consumer
  can construct and match on either, but the scope doc gives the
  wrong declaration. `ConnectError::Underlying(s)` is the correct
  pattern, not `ConnectError(s)`.
- Resolution: update the surface block to reflect the actual enum
  shape.

**Finding 3: `PoolConfig` field naming -- scope doc has `poll_slice`
and `connect_timeout`, code has `tick_interval` and no
`connect_timeout`**

- Scope doc (Scope section, public surface block): lists
  `pub poll_slice: Duration` and `pub connect_timeout:
  Option<Duration>` as `PoolConfig` fields.
- Code (`crates/erly-dist-pool-types/src/types.rs` line 63): the
  struct has `pub tick_interval: Duration` (not `poll_slice`) and
  does NOT have a `connect_timeout` field.
- Severity: **blocker** -- `poll_slice` does not exist; a consumer
  following the scope doc will fail to compile. `connect_timeout`
  is claimed but absent.
- Resolution: update the scope doc's `PoolConfig` block to use
  `tick_interval` and remove `connect_timeout`. If `connect_timeout`
  is planned as a must-build addition, classify it as deferred with
  an engineering reason rather than listing it in the current surface
  block.

### erly-edoc

**Finding 1: `probe()` per ADR 0018 absent from scope doc and code**

- Scope doc: does not mention a `probe(source: &str) -> bool`
  entry point.
- Code (`crates/erly-edoc/src/`): no `probe` function exported.
- Context: the sibling `erly-exdoc` (also a source-text scanner,
  same layer) explicitly documents and implements `probe(source:
  &str) -> bool` per ADR 0018, returning `true` when the source
  contains at least one recognised `@doc | @moduledoc | @typedoc |
  @spec` attribute call. ADR 0018 standardises `probe()` for
  "file-reading crates so format detection is cheap and
  unambiguous." `erly-edoc` takes `&str` input (the same as
  `erly-exdoc`) and the format-detection use case is identical:
  "does this source contain EDoc tags?"
- Severity: **drift** -- the sibling established the `probe`
  convention for this exact scanner tier; `erly-edoc` is missing
  it from both doc and code. Whether `probe` is in-domain here is
  a judgment call (the scope doc currently lists Status `ready`
  without it), but `erly-exdoc`'s explicit `probe` implementation
  makes this an asymmetry worth flagging.
- Resolution: add `probe(source: &str) -> bool` to the scope doc's
  Scope section (returning `true` when `extract_docs(source)`
  would produce a non-empty `sections` vec), add to the DoD
  checklist, and implement. Alternatively, document the asymmetry
  explicitly if there is an intentional reason `erly-edoc` skips
  the `probe` convention.

### erly-elixir-dbgi

No drifts found. `parse_module`, `probe`, `ElixirDbgi` (all 17
fields), `DeprecatedEntry`, `AfterVerifyEntry`, `FunArity`,
`Definition`, `DefinitionKind`, `Clause`, `Attribute`, `StructDef`,
`StructField`, `Spec`, `TypeDef`, `TypeVisibility`, `Callback`, and
`DbgiError` (three variants) all match the scope doc's provisional
surface block exactly. Note: the scope doc carries the "(sketch --
detailed during pickup)" qualifier, but the actual code landed with
the documented shape. Status `ready` is appropriate.

### erly-elixir-spec

No drifts found. `parse(&ElixirDbgi) -> Result<SpecDb,
ElixirSpecError>`, `ElixirSpecError` (two variants: `ParseFailed`,
`UnexpectedShape`), and the `pub use erly_etf::TermDescription`
re-export all match the scope doc's Scope section exactly. Status
`ready` is appropriate.

### erly-eprof-tokio

**Finding 1: `ANALYZE_RPC_TIMEOUT` not in surface block**

- Scope doc (Scope section, crate-wide shape block): describes
  `rpc_timeout` and `set_rpc_timeout` plus the note "stop_profiling
  and analyze always use `ANALYZE_RPC_TIMEOUT` (30s) regardless."
  The constant is referenced by name but not listed as a `pub const`
  in the surface block.
- Code (`crates/erly-eprof-tokio/src/client.rs` line 30):
  `pub const ANALYZE_RPC_TIMEOUT: Duration = Duration::from_secs(30)`.
  Not re-exported from `lib.rs` (accessible as
  `erly_eprof_tokio::client::ANALYZE_RPC_TIMEOUT` but not at the
  crate root).
- Severity: **drift** -- consumers reading the scope doc cannot
  determine whether `ANALYZE_RPC_TIMEOUT` is a public API constant
  or an internal detail.
- Resolution: either re-export `ANALYZE_RPC_TIMEOUT` from `lib.rs`
  and add it to the surface block, or mark it `pub(crate)` (since no
  consumer currently uses it directly) and remove the misleading
  `pub const` visibility. The scope doc's description already conveys
  the semantics; the constant itself needs consistent visibility.

**Finding 2: `bootstrap_gleader_on_rpc` is public but not in surface
block**

- Scope doc: references `bootstrap_gleader_on_rpc` in the design
  notes section but does not list it as a public surface item.
- Code (`crates/erly-eprof-tokio/src/client.rs` line 558):
  `pub async fn bootstrap_gleader_on_rpc<A: AsyncAdapter>(...)` is
  exported (not re-exported from `lib.rs`, but `pub` in a `pub mod`
  means it is reachable).
- Severity: **drift** -- the function is `pub` without being in the
  documented surface. If it is only for internal use, it should be
  `pub(crate)`. If it is intended as a utility for consumers wiring
  a custom group-leader bootstrap, the scope doc should call it out.
- Resolution: make it `pub(crate)` if it is an implementation detail
  (most likely given the "bootstraps before spawn" framing), or
  add it to the surface block with a note that it is intended for
  custom gleader wiring scenarios.

### erly-exdoc

No drifts found. `extract_docs`, `probe`, `DocAttributes`,
`DocAttribute`, `AttributeName` (four variants), `AttributeBody`
(three variants: `String`, `Hidden`, `Other`), and
`ByteRange` (re-exported from `erly_source`) all match the scope
doc's Scope section exactly. Status `ready` is appropriate.

### erly-file

No drifts found. `encode_read_file_call`, `encode_list_dir_call`,
`encode_read_file_call`, `encode_read_file_info_call`,
`encode_read_file_info_with_opts_call`, `parse_read_file_reply`,
`parse_list_dir_reply`, `parse_read_file_info_reply`, `FileInfo`,
`FileType`, `Access`, `FileTime`, `FileTimeFormat`, `PosixError`,
`FileError`, and `TermDescription` all match the scope doc's Scope
section exactly. Status `ready` is appropriate.

### erly-file-blocking

**Finding 1: `DEFAULT_MAX_BYTES` is `pub const` in `client.rs`
but not re-exported from `lib.rs`**

- Scope doc (Scope section): mentions `DEFAULT_MAX_BYTES`
  parenthetically inside the `read_file` description: "applies the
  16 MiB default cap (`DEFAULT_MAX_BYTES`)." Does not list it as a
  standalone public constant.
- Code (`crates/erly-file-blocking/src/client.rs` line 24):
  `pub const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024`. Not
  re-exported from `lib.rs`.
- Severity: **drift** -- the constant is accessible as
  `erly_file_blocking::client::DEFAULT_MAX_BYTES` but not at the
  crate root. Consumers wanting to reference it must name the
  internal module. If it is a consumer-facing constant (a consumer
  wanting to pass the default cap explicitly to `read_file_with_max`
  needs it), it should be re-exported and listed in the surface
  block.
- Resolution: re-export `DEFAULT_MAX_BYTES` from `lib.rs` and add it
  to the scope doc's surface list, or make it `pub(crate)` if
  consumers have no use for referencing it directly (they would pass
  an explicit value to `read_file_with_max` instead).

### erly-file-host

Family-index doc. No `src/` directory, no `Status:` field, no
code to compare. The three sub-crates (`erly-file-host-core`,
`erly-file-host-blocking`, `erly-file-host-tokio`) each have their
own scope docs and were audited in batch 5. No findings.

### erly-global-blocking

No drifts found. `GlobalClient`, `connect`, `with_adapter`,
`rpc_timeout`, `set_rpc_timeout`, `peer`, `close`,
`registered_names`, `whereis_name`, and `GlobalClientError` (seven
variants: `Connect`, `Adapter`, `RpcTimeout`, `NodeDown`,
`ZeroCreation`, `BadRpc`, `UnexpectedReply`) all match the scope
doc's Scope section. `From<GlobalError>` is implemented as stated.

Observation (not a scope-doc drift): the scope doc does not mention
a `probe()` method and the code does not have one. This is
internally consistent. However, `erly-cluster-blocking` and
`erly-eprof-tokio` (among others) include a `probe()` method as a
zero-side-effect liveness check, and `docs/stewardship/
test-discipline.md` (lines 394-396) states "New `-live` crates
should expose a no-op probe method so realotp tests have a clean
sentinel candidate." The scope doc for `erly-global.md` (the
codec) similarly does not mention probe. This appears to be a
consistent omission across the global family (both doc and code),
not a scope-doc drift -- but it is a gap relative to the
capability-family convention. Flagged as an observation for the
cross-crate convention sweep rather than a per-crate drift.

### erly-io-lib

No drifts found. `format`, `write`, `write_limited`, and
`IoLibError` (six variants: `UnterminatedControl`,
`UnknownControl`, `NotEnoughArguments`, `TooManyArguments`,
`WrongArgumentType`, `BadModifierArgument`, `BadPrecision`) all
match the scope doc's Scope section. The scope doc does not
enumerate `IoLibError` variants explicitly (describes them
categorically), and the code's six variants fall within the
described categories. Status `ready` is appropriate.

## Summary

| Crate | Finding count | Severity |
|---|---|---|
| erly-cluster-tokio | 2 | drift (in-progress; DoD pending) |
| erly-dist-pool-types | 3 | 2 blockers + 1 drift |
| erly-edoc | 1 | drift |
| erly-elixir-dbgi | 0 | clean |
| erly-elixir-spec | 0 | clean |
| erly-eprof-tokio | 2 | drift |
| erly-exdoc | 0 | clean |
| erly-file | 0 | clean |
| erly-file-blocking | 1 | drift |
| erly-file-host | 0 | family index, no code |
| erly-global-blocking | 0 | clean (observation noted) |
| erly-io-lib | 0 | clean |

Total findings: 9 (2 blockers, 7 drifts). Standout: `erly-dist-pool-types`
has three code-vs-doc mismatches -- `FanOutResult<R>` vs
`FanOutResult<R, E>`, `ConnectError` struct vs enum, and `poll_slice`
/ `connect_timeout` vs `tick_interval` / absent -- two of which are
blockers (callers following the doc cannot compile). The crate is
Status `ready`; these need fixing before consumers depend on the
scope doc's declared surface.
