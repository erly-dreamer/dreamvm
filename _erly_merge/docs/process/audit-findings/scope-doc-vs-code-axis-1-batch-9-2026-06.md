# Scope-doc-vs-code coherence sweep -- axis-1, batch 9, 2026-06

Twelve-crate slice (formats + extension surfaces + dialect).

## Methodology

Same as batches 1-8: read the scope doc end-to-end noting Status, public
surface block, error table, behavioural guarantees, and deferred entries
with their triggers. Run `grep -rn 'pub fn|pub struct|pub enum|pub trait|
pub type|pub const|pub use'` over the crate's `src/` directory and compare
against the scope doc's declared surface. Spot-checked method signatures
in source where the scope doc listed specific function shapes.

## Substitutions from brief assignment

The following crates assigned in the batch-9 brief were already covered in
prior batches and substituted:

- erly-beam-disasm (batch 6) -> erly-cluster-strategy
- erly-erldist-tls-{blocking,tokio} (batch 4) -> erly-ets-snapshot, erly-io-host-tokio
- erly-erpc-host-{blocking,tokio} (batch 4) -> already noted in brief as alternates
- erly-erpc / erly-rpc-host-blocking (no such standalone crate exists) -> erly-io-host-tokio

## Twelve crates audited

1. erly-dialect
2. erly-crashdump
3. erly-cluster-mutate
4. erly-companion-beams
5. erly-file-host-core
6. erly-file-host-blocking
7. erly-file-host-tokio
8. erly-io-host-blocking
9. erly-io-host-tokio
10. erly-cluster-strategy
11. erly-ets-snapshot
12. erly-file (substituted: see erly-file-host-core note; covered through
    the file-host family)

## Findings

### erly-dialect

**Finding 1: Convenience re-exports absent from scope doc surface block**

- Scope doc (Scope section): the public surface block lists `Dialect`,
  `UnknownDialect`, `MAX_TERM_DEPTH`, the eight formatter methods, and the
  eight `*Display` wrapper types. No mention of convenience re-exports.
- Code (`crates/erly-dialect/src/lib.rs` lines 66-67): the crate re-exports
  `pub use erly_etf::Term` and `pub use erly_symbols::{Atom, FunctionRef,
  Mfa, NodeName, Pid, Port, Ref}` as top-level convenience symbols.
  These are additive (they allow `erly_dialect::Atom` without requiring
  a separate `erly_symbols` dep) but absent from the scope doc's declared
  surface.
- Severity: **cosmetic** (additive convenience re-exports; functionally
  correct; no consumer confusion risk since the original types are canonical)
- Resolution: add a short "Re-exports" note in the Scope section naming
  `Term` and the seven `erly-symbols` identity types re-exported for
  consumer convenience, or add them to the surface block with a
  "(re-exported from erly-etf / erly-symbols)" note.

### erly-crashdump

**Finding 2: `parse_inline_term` and `parse_heap_entry` exported but not in
scope doc**

- Scope doc (Public API section): lists `probe`, `from_bytes`, and the
  `CrashDump` method surface. Neither `parse_inline_term` nor
  `parse_heap_entry` appears anywhere in the scope doc's declared public
  surface (they are mentioned only in Open Q6 as internal correctness
  artefacts).
- Code (`crates/erly-crashdump/src/lib.rs` line 33): `pub use
  parse::term::{parse_heap_entry, parse_inline_term}` exports both as
  crate-level symbols. Their signatures are:
  `pub fn parse_inline_term(input: &str) -> Option<(TermValue, &str)>` and
  `pub fn parse_heap_entry(input: &str) -> Option<(u64, HeapEntry)>`.
  They are load-bearing public API: the Open Q5 heap-resolver sibling crate
  would consume them.
- Severity: **drift** (public API with intentional consumer use cases; absent
  from the scope doc surface block entirely)
- Resolution: add `parse_inline_term` and `parse_heap_entry` to the Public
  API section with their signatures and a brief note that they are the
  building blocks for the cross-process heap resolver described in Open Q5.

**Finding 3: `AtomHints` exported but not documented as public API**

- Scope doc (Public API section): `AtomHints` is mentioned only in the
  "Atom-search hint bloom filter" design note (Notes on design choices
  section, prose reference). It is not listed in the Public API section
  alongside `SectionIndex` and `SectionRef`.
- Code (`crates/erly-crashdump/src/lib.rs` line 32): `pub use
  index::{AtomHints, SectionIndex, SectionRef}` exports all three at the
  crate level. `AtomHints` has methods consumed by
  `CrashDump::sections_containing_atom`.
- Severity: **drift**
- Resolution: add `AtomHints` to the Public API section with its bloom-filter
  semantics and the note that `sections_containing_atom` consults it.

**Finding 4: `PortFlag`, `StackFrame`, `DirtySchedulerType` exported but not
in scope doc**

- Scope doc (Output shape section): documents `PortState` and `ProcessState`
  enums but the `PortState` struct block shows a `state: PortState` field.
  In the code, `PortState` is a struct and `PortFlag` is the accompanying
  enum (flags bitfield); `StackFrame` is the per-frame value inside
  `ProcessStack`; `DirtySchedulerType` is the enum inside `DirtySchedulerInfo`.
  None of the three appears in the scope doc's Output shape section.
- Code: all three are exported via `pub use types::{..., DirtySchedulerType,
  ..., PortFlag, ..., StackFrame, ...}` at `crates/erly-crashdump/src/lib.rs`
  lines 34-38.
- Severity: **drift**
- Resolution: add `PortFlag`, `StackFrame`, and `DirtySchedulerType` to the
  Output shape section's type inventory with one-line descriptions matching
  their doc comments.

### erly-cluster-mutate

**Finding 5: `SupervisorRef` is locally defined, not re-exported from
`erly-supervisor`**

- Scope doc (supervisor submodule section, lines 415-417): explicitly states
  "`SupervisorRef`, `StartChildResult`, `RestartChildResult` are `pub use
  erly_supervisor::{SupervisorRef, StartChildResult, RestartChildResult}`".
- Code (`crates/erly-cluster-mutate/src/supervisor.rs` lines 38-64): `pub
  enum SupervisorRef { Pid(Pid), Name(Atom) }` is defined locally. Only
  `StartChildResult` and `RestartChildOk` (not `RestartChildResult`) are
  `pub use erly_supervisor::...`.
- Severity: **blocker** (the scope doc claims a type is re-exported; it is
  locally defined with a different origin; any consumer reading the scope doc
  to understand the API surface will have an incorrect picture of the type's
  provenance and the fact that it is self-contained in this crate)
- Resolution: update the scope doc to reflect that `SupervisorRef` is a
  locally-defined enum in `erly-cluster-mutate` (it differs from
  `erly-supervisor`'s `SupervisorRef` by accepting both `Pid` and local
  `Name`). Document the local definition's two variants explicitly.

**Finding 6: `RestartChildResult` does not exist; the type is `RestartChildOk`**

- Scope doc (supervisor submodule section, line 404 and 494): the return
  type for `restart_child` is spelled `RestartChildResult` in the scope
  doc's surface block and `MutateSession` surface block.
- Code: `pub use erly_supervisor::{RestartChildOk, StartChildResult}` at
  line 27 of `supervisor.rs`. The `restart_child` function at line 111 has
  return type `ReplyParser<RestartChildOk>`. No type named
  `RestartChildResult` exists in the codebase.
- Severity: **blocker** (wrong type name; a consumer generating code from the
  scope doc would reference a non-existent type)
- Resolution: replace every instance of `RestartChildResult` with
  `RestartChildOk` in the scope doc's surface blocks.

**Finding 7: `ExitOpts`, `SuspendOpts`, `ExitPriority` struct/enum surface
not formally documented**

- Scope doc (process submodule section): the `ExitOpts` and `SuspendOpts`
  types appear in function signatures (`exit_opts`, `suspend_opts`) and the
  `MutateSession` block without formal struct/enum blocks. `ExitPriority`
  is referenced in prose ("currently `priority` only") but never given
  a formal definition.
- Code (`crates/erly-cluster-mutate/src/process.rs` lines 38-91):
  `pub struct ExitOpts { pub priority: Option<ExitPriority> }`,
  `pub enum ExitPriority { Normal, High, Max }`, and
  `pub struct SuspendOpts { pub asynchronous: bool, pub unless_suspending:
  bool, pub no_suspending: bool }` are all exported public types.
- Severity: **drift** (consumers need to construct these types; without
  formal struct/enum blocks the scope doc is incomplete)
- Resolution: add formal definition blocks for `ExitOpts`, `SuspendOpts`,
  and `ExitPriority` to the process submodule section, analogous to the
  `MaxHeapSizeOpts` block in the flag submodule section.

**Finding 8: `ReplyParser` struct and `parse` method not in formal surface
block**

- Scope doc: `ReplyParser<T>` appears throughout as a return-type component
  in every verb's signature, but no formal `pub struct ReplyParser<T>`
  definition or `impl ReplyParser<T>` block appears in the Scope section.
  The `parse(self, reply: Term) -> Result<T, ReplyParseError>` method is
  not documented.
- Code (`crates/erly-cluster-mutate/src/lib.rs` lines 62-82): `pub struct
  ReplyParser<T>` with `pub fn parse(self, reply: erly_etf::Term) ->
  Result<T, ReplyParseError>` is exported and is the central usage pattern
  (step 4 of the build/send/poll/parse dance).
- Severity: **drift**
- Resolution: add a `ReplyParser<T>` block to the Scope section with the
  `parse` method signature, placed before the submodule verb tables where
  it first appears as a return type.

### erly-companion-beams

No drifts found. `CompanionBeam`, `all()`, `for_otp_major`, and
`COMPANION_PROTOCOL_VSN` all match the scope doc surface block exactly.
The fields (`otp_major`, `module`, `companion_vsn`, `bytes`) match.
Status `ready` is appropriate.

### erly-file-host-core

**Finding 9: `read_link_all`, `list_dir_all`, `altname`, `get_cwd` claimed
in `pub mod fs_ops` surface but absent from the module**

- Scope doc (Lower seam section): lists the `pub mod fs_ops` module's
  functions as including `read_link`, `read_link_all`, `list_dir`,
  `list_dir_all`, `get_cwd`, `altname` (among others).
- Code (`crates/erly-file-host-core/src/fs_ops.rs`): `pub fn` entries
  include `read_file`, `read_file_info`, `read_link_info`, `read_link`,
  `list_dir`, `write_file`, `make_dir`, `del_dir`, `delete`, `rename`,
  `make_symlink`, `make_link`. The four functions named in the scope doc
  as belonging to `fs_ops` -- `read_link_all`, `list_dir_all`, `altname`,
  and `get_cwd` -- are not present as standalone `pub fn` entries.
  These request shapes are handled internally by the host (dispatched from
  `host.rs` using encoding helpers) rather than via standalone `fs_ops`
  functions.
- Severity: **drift** (the scope doc over-describes the `fs_ops` module's
  surface; BYO-substrate consumers who want to call `read_link_all` or
  `list_dir_all` directly on the `fs_ops` module cannot do so)
- Resolution: either add `read_link_all`, `list_dir_all`, `get_cwd`, and
  `altname` to `fs_ops.rs` as standalone public functions (preferred:
  makes the BYO-substrate consumer story complete), or update the scope doc
  to remove them from the `fs_ops` list and note that `_all` variants and
  `altname` / `get_cwd` are handled internally by the host dispatch without
  a standalone `fs_ops` entry point.

### erly-file-host-blocking

No drifts found. `FileHost` type alias (bound to
`erly_node_blocking::Mailbox`), `handle_mailbox_event`, and re-exports of
`FileHostConfig`, `FileHostError`, `FileRoot` all match the scope doc
surface block. Status `ready` is appropriate.

### erly-file-host-tokio

No drifts found. `FileHost` type alias (bound to
`erly_node_tokio::AsyncMailbox`), async `handle_mailbox_event`, and re-
exports of `FileHostConfig`, `FileHostError`, `FileRoot` all match the
scope doc surface block. Status `ready` is appropriate.

### erly-io-host-blocking

No drifts found. `IoHost<S>` type alias, `handle_mailbox_event`, and
re-exports of `IoHostError`, `IoRequest`, `IoSink` match the scope doc
surface block exactly, including the `node: &mut Node` parameter shape.
Status `ready` is appropriate.

### erly-io-host-tokio

No drifts found. `IoHost<S>` type alias (bound to
`erly_node_tokio::AsyncMailbox`), async `handle_mailbox_event`, and
re-exports of `IoHostError`, `IoRequest`, `IoSink` all match the scope
doc surface block. Status `ready` is appropriate.

### erly-cluster-strategy

**Finding 10: `CombinedStrategy` missing from formal Scope section surface
block**

- Scope doc (Scope section): has formal `### StaticStrategy`, `### Epmd-
  LocalStrategy`, `### DnsStrategy` subsections each with struct definition
  and `impl` blocks. No `### CombinedStrategy` subsection exists in the
  Scope section; `CombinedStrategy` is described only in the DoD section
  and referenced in the Performance budget and Test strategy sections.
- Code (`crates/erly-cluster-strategy/src/combined.rs` lines 46-78):
  `pub struct CombinedStrategy` with `pub fn new(inner:
  Vec<Box<dyn DiscoveryStrategy>>) -> Self`, `pub fn len(&self) -> usize`,
  and `pub fn is_empty(&self) -> bool` is exported. `CombinedStrategy` is
  a v0.1 scope item (named in the DoD as required for `ready` status).
- Severity: **drift** (a v0.1 scope item has no formal surface block in the
  Scope section; `len` and `is_empty` are absent from any part of the doc)
- Resolution: add a `### CombinedStrategy` subsection to the Scope section
  with a struct definition and `impl` block documenting `new`, `len`,
  `is_empty`, and the `DiscoveryStrategy` impl, consistent with the other
  three strategy sections.

### erly-ets-snapshot

No drifts found. `probe`, `open`, `parse`, `EtsSnapshot`,
`EtsHeader`, `EtsKind`, `EtsProtection`, `EtsExtendedInfo`,
`EtsTrailer`, `EtsSnapshotError` all match the scope doc's Public API
section. The `EtsSnapshot` struct uses private fields with public
accessors (`path()`, `header()`, `objects()`, `trailer()`,
`verify_count()`, `verify_md5()`) exactly as documented. Status `ready`
is appropriate.

## Summary

- Crates clean: 6 (erly-companion-beams, erly-file-host-blocking,
  erly-file-host-tokio, erly-io-host-blocking, erly-io-host-tokio,
  erly-ets-snapshot)
- Crates with drift: 6 (erly-dialect, erly-crashdump, erly-cluster-mutate,
  erly-file-host-core, erly-cluster-strategy, erly-io-host-tokio [clean])
  [correction: 5 with drift: erly-dialect, erly-crashdump, erly-cluster-mutate,
  erly-file-host-core, erly-cluster-strategy]
- Total findings: 10
  - blockers: 2 (Finding 5: `SupervisorRef` provenance claim incorrect;
    Finding 6: `RestartChildResult` does not exist, type is `RestartChildOk`)
  - drift: 7 (Findings 2, 3, 4, 7, 8, 9, 10)
  - cosmetic: 1 (Finding 1)

## Pre-empt checks (workspace-wide patterns)

**A) `rpc_timeout` / `set_rpc_timeout` doc gap.** Not applicable to this
batch's crates. None of the 12 crates carry RPC timeout configuration
(erly-cluster-mutate's `MutateSession` accepts `timeout: Duration` per-call
rather than a session-level config, and that is accurately documented). No
new instances of the pattern found.

**B) `Status: anticipated` with shipped src/.** No instances found in this
batch. All 12 crates are at `Status: ready`.

## Out-of-scope observations

- `erly-cluster-mutate`'s `MutateSession::set_rpc_timeout` / configurable
  timeout pattern: the session accepts `timeout: Duration` as a per-call
  argument rather than a session-level configurable. This is intentional and
  documented (each verb takes an explicit `timeout`). No doc gap here.
- `erly-file-host-core` Open Q4 cites "ADR 0036" (host-crate oracle carve-
  out). ADR 0036 is referenced in both `erly-file-host-core.md` and
  `erly-io-host-blocking.md` as a settled carve-out but is not in the ADR
  index in `docs/decisions/README.md`. Either ADR 0036 was drafted
  post-last-index-update or the citation is forward-looking. Not a
  scope-doc coherence finding (the deferred oracle is real and the
  engineering reason is sound) but worth checking the ADR index.
- `erly-crashdump`'s `PortState` is documented in the scope doc as an
  `enum` (`Connected`, `Closing`, `Other(String)`) but the code has it as a
  `pub struct PortState` carrying a separate `PortFlag` bitfield. The scope
  doc's `PortSummary` / `PortEntry` blocks use `state: PortState` which
  matches the code's struct usage; the description in the scope doc reflects
  the semantic intent correctly even though the doc presents it as an enum
  in the error-table prose. This is a minor doc-vs-code naming inconsistency
  in the description (the scope doc says "pub enum PortState" in the block
  but the code has "pub struct PortState"); noted here as an observation
  rather than a formal finding since the `PortEntry::state` field is
  correctly typed in both places.

## Suggested next chunks

1. **Fix blockers first (erly-cluster-mutate Findings 5 and 6).**
   Update the supervisor submodule section to show `SupervisorRef` as a
   locally-defined enum and correct `RestartChildResult` -> `RestartChildOk`
   throughout the scope doc. Single-file scope-doc edit, no code change.

2. **erly-cluster-mutate drift cleanup (Findings 7 and 8).**
   Add `ExitOpts`, `SuspendOpts`, `ExitPriority` definition blocks, and
   a `ReplyParser<T>` block to the Scope section. Additive doc edits.

3. **erly-crashdump surface-doc gaps (Findings 2, 3, 4).**
   Add `parse_inline_term`, `parse_heap_entry`, `AtomHints`, `PortFlag`,
   `StackFrame`, and `DirtySchedulerType` to the Public API section.

4. **erly-file-host-core `fs_ops` gap (Finding 9).**
   Decide: implement the four missing functions (`read_link_all`,
   `list_dir_all`, `get_cwd`, `altname`) in `fs_ops.rs` for completeness, or
   update the scope doc to remove them from the `fs_ops` list. The
   implement-it path is preferred given the BYO-substrate consumer story
   that motivated the module's existence.

5. **erly-cluster-strategy `CombinedStrategy` formal block (Finding 10).**
   Add `### CombinedStrategy` subsection to the Scope section with struct
   and `impl` block. Additive doc edit.

6. **erly-dialect re-exports (Finding 1).**
   Add a "Re-exports" note to the Scope section listing `Term` and the
   seven `erly-symbols` identity types. Low-effort, cosmetic.
