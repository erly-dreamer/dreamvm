# Scope-doc-vs-code coherence sweep -- axis-1, batch 11, 2026-06

Twelve-crate slice (specs + ASTs + analysis tier + miscellaneous).

## Methodology

Same as batches 1-10: read the scope doc end-to-end noting Status,
public surface block, error table, behavioural guarantees, and deferred
entries with their triggers. Run `grep -rn 'pub fn|pub struct|pub enum|
pub trait|pub type|pub const|pub use'` over the crate's `src/` directory
and compare against the scope doc's declared surface. Spot-checked
method signatures in source where the scope doc listed specific function
shapes.

## Substitutions from brief assignment

Several assigned crates do not exist in the workspace; others were
already audited:

- `erly-spec-stdlib` -- no such crate; `erly-types-stdlib` was
  audited in batch 6. Substitute: **`erly-config`** (unaudited,
  closely fits the "specs" tier).
- `erly-ir` -- no such crate exists. Substitute: **`erly-core-erlang`**
  (the nearest IR-tier crate; unaudited).
- `erly-gleam-source` -- no such crate exists. Substitute:
  **`erly-gleam-cache`** (the only Gleam-tier crate in the workspace;
  unaudited).
- `erly-erl-source` -- no such crate; `erly-source` is the correct
  name. Audited as **`erly-source`**.
- `erly-fixtures` -- no such crate exists. Substitute:
  **`erly-release`** (unaudited; fits "miscellaneous" tier).
- `erly-tree` -- no such crate exists. Substitute: **`erly-behaviours`**
  (unaudited; analysis tier).
- `erly-cluster-strategy` -- audited in batch 9. Substitute:
  **`erly-childspec`** (unaudited; analysis tier).
- `erly-app-control-blocking` / `erly-app-control-tokio` -- no such
  crates exist yet; the single `erly-app-control` scope doc covers both
  (Status: anticipated; no `src/` directory). Per periodic-audit axis 10,
  anticipated + no src = correctly anticipated, not a flip candidate.
  Audited as **`erly-app-control`** (scope-doc review only; no code
  comparison possible). Twelfth slot filled by **`erly-boot-script`**
  (unaudited; format tier).

## Twelve crates audited

1. erly-relup
2. erly-appup
3. erly-elixir-quoted
4. erly-gleam-cache
5. erly-source
6. erly-core-erlang
7. erly-release
8. erly-behaviours
9. erly-childspec
10. erly-boot-script
11. erly-app-control (scope-doc only; Status: anticipated)
12. erly-config

## Findings

### erly-relup

No drifts found. `from_term`, `from_source_bytes`, `print_relup`,
`print_low_level_instruction`, `Relup`, `VersionedScript`, `Version`,
`LowLevelInstruction` (14 variants), all per-variant struct types, the
`RelupError` enum (9 variants), `ToplevelDetail`, `VersionSide`,
`PrintError`, and all `erly-appup` re-exports match the scope doc's
Scope section and error table exactly. Status `ready` is appropriate.

### erly-appup

No drifts found. `from_term`, `from_source_bytes`, `print_appup`,
`print_instruction`, `Appup`, `VersionedInstructions`, `VersionMatch`,
`Version`, `VersionRegex`, `Instruction` (21 variants), all per-variant
structs and enums (`UpdateInstruction`, `LoadModuleInstruction`,
`AddModuleInstruction`, `DeleteModuleInstruction`,
`AddApplicationInstruction`, `ApplicationStartType`, `ModType`,
`SuspendTimeout`, `Change`, `PurgeKind`, `CodeChangeMode`,
`LoadLowInstruction`, `RemoveLowInstruction`, `SuspendTarget`,
`SyncNodesSource`), `AppupError` (8 variants), `ToplevelDetail`,
`VersionSide` -- all match the scope doc surface exactly. Status `ready`
is appropriate.

### erly-elixir-quoted

No drifts found. `extract`, `probe`, `ElixirSource`, `ModuleDef`,
`ModuleName`, `FunctionDef`, `FunctionKind`, `Visibility`, `UseCall`,
`ImportCall`, `AliasCall`, `RequireCall`, `TopLevelForm` all match the
scope doc's Scope section. `ByteRange` is correctly noted as
`erly_source::ByteRange`. No error type (total functions, per scope
doc). Status `ready` is appropriate.

### erly-gleam-cache

**Finding 1: `SCHEMA_FLOOR` exported but not in scope doc surface block**

- Scope doc (Scope section): the Input shape block documents only
  `probe(bytes: &[u8]) -> bool` and `parse(bytes: &[u8]) ->
  Result<ModuleInterface, GleamCacheError>`. The Schema version handling
  section describes the version-floor concept but names no exported
  constant.
- Code (`crates/erly-gleam-cache/src/lib.rs` line 73):
  `pub use parse::{SCHEMA_FLOOR, parse};` exports a public constant.
  `SCHEMA_FLOOR: Version = Version { major: 1, minor: 15, patch: 0 }`
  is defined in `parse.rs` with documentation: the vendored Gleam
  schema floor version; consumers and the `UnsupportedVersion` error
  variant reference it.
- Severity: **drift** (a public const that consumers may inspect to
  determine compatibility; absent from the scope doc's surface block
  entirely)
- Resolution: add `pub const SCHEMA_FLOOR: Version` to the Input shape
  section with a one-line note that it carries the vendored schema floor
  version (matching the pinned Gleam release in `mise.toml`) and is used
  in `UnsupportedVersion { crate_schema: SCHEMA_FLOOR, ... }` error
  construction.

### erly-source

**Finding 2: `NodeOrToken` re-export not in scope doc surface block**

- Scope doc (Output shape section): documents `pub use rowan::{Direction,
  GreenNode, WalkEvent}` as the set of rowan re-exports.
- Code (`crates/erly-source/src/lib.rs` line 33): `pub use rowan::{Direction,
  GreenNode, NodeOrToken, WalkEvent};` -- re-exports `NodeOrToken` in
  addition to the three documented.
- Severity: **cosmetic** (`NodeOrToken` is additive; consumers of the
  rowan CST use it for pattern-matching on tree walk results; it is
  not a new concept but its presence at the crate surface is undocumented)
- Resolution: add `NodeOrToken` to the re-exports list in the Output
  shape section.

### erly-core-erlang

No drifts found. `from_term`, `render`, `Module`, `FunctionName`, all
25 cerl types (`CAlias` ... `CVar`), `Cerl` (25 variants), `VarName`,
`Anno`, `CoreErlangError` (4 variants) -- all match the scope doc's
Scope section and error table exactly. Status `ready` is appropriate.

### erly-release

**Finding 3: `SourceParse { detail: String }` in scope doc vs
`SourceParse { source: erly_erl_term::ParseError }` in code**

- Scope doc (ReleaseError error table, line 237):
  `SourceParse { detail: String }` (a flat string payload).
- Code (`crates/erly-release/src/error.rs` line 176):
  `SourceParse { source: erly_erl_term::ParseError }` -- the typed
  structured error, preserving source position (`line`, `col`) and
  failure kind without string-parsing.
- The Notes section also contradicts the code: "Flat-string
  `SourceParse { detail }` over structured
  `SourceParse(erly_erl_term::ParseError)`" -- the design-choice note
  was written when the error was flat; the code was later widened to
  carry the typed error. Both the error table and the Notes section
  are stale.
- Severity: **blocker** (wrong field name and type; a consumer
  generating code from the scope doc would produce non-compilable code
  trying to construct `ReleaseError::SourceParse { detail: "..." }`)
- Resolution: update the `SourceParse` entry in the ReleaseError table
  to `SourceParse { source: erly_erl_term::ParseError }`. Update the
  Notes section's design-choice bullet to reflect the decision was
  reversed and `SourceParse` now carries the typed error (consistent
  with `RelSourceDecode`'s typed field).

**Finding 4: `decompress_if_gzip` exported but not in scope doc**

- Scope doc (Input shape section): lists `from_tarball_bytes`,
  `from_rel_term`, `from_rel_source_bytes` as the three entry points.
- Code (`crates/erly-release/src/lib.rs` line 72):
  `pub use walk::{decompress_if_gzip, from_tarball_bytes};` exports
  `decompress_if_gzip` as a public function alongside the primary entry
  point.
- Severity: **drift** (a public function not in the scope doc; tool
  builders who want to pre-decompress a tarball before feeding it
  elsewhere cannot discover this helper from the scope doc)
- Resolution: add `pub fn decompress_if_gzip(bytes: &[u8]) ->
  Result<Cow<[u8]>, ReleaseError>` (or the actual signature) to the
  Input shape section with a brief note explaining its use case
  (pre-decompress without parsing the tar archive).

**Finding 5: `ParsedBeam` and `BeamError` re-exports not in scope doc**

- Scope doc: does not mention that `erly_beam_format::ParsedBeam` and
  `erly_beam_format::BeamError` are re-exported.
- Code (`crates/erly-release/src/lib.rs` lines 109, 113): both are
  exported with doc comments explaining the consumer rationale (parse
  `beams.values()` slices without a separate `erly-beam-format` dep).
- Severity: **drift** (convenience re-exports with real consumer value;
  absent from the scope doc)
- Resolution: add a "Re-exports" note to the Scope section listing
  `erly_beam_format::ParsedBeam` and `erly_beam_format::BeamError` as
  consumer convenience re-exports (with a brief "to parse the BEAM
  bytes in `ApplicationDir::beams`" rationale).

### erly-behaviours

No drifts found. `discover_behaviours`, `extract_callback_surface`,
`validate`, `DeclaredBehaviour`, `CallbackSurface`, `CallbackDecl`,
`Validation`, `Validation::is_complete`, and `pub use erly_erl_ast::{FunRef,
FunctionType, Module}` all match the scope doc's surface exactly.
Status `ready` is appropriate.

### erly-childspec

No drifts found. `extract_child_specs`, `SupervisorChildSpecs`,
`ChildSpec`, `Completeness`, `Resolved<T>`, `StartMfa`, `RestartType`,
`Shutdown`, `ChildType`, `Modules` -- all match the scope doc's Public
API section exactly, including the `significant: Resolved<bool>` field
and the `Partial(&'static str)` variant on `Completeness`. Status
`ready` is appropriate.

### erly-boot-script

**Finding 6: `KernelProcess.mfa` field typed as `Mfa` in scope doc,
`ApplyMfa` in code**

- Scope doc (Scope section, `Instruction` enum block): `KernelProcess
  { server: Atom, mfa: Mfa }` -- implies the field uses
  `erly_symbols::Mfa` (the workspace identity type).
- Code (`crates/erly-boot-script/src/types.rs` line 89): `KernelProcess
  { server: Atom, mfa: ApplyMfa }` -- uses `ApplyMfa`, the local
  boot-script-specific type carrying `Vec<Term>` args rather than an
  integer arity. The doc comment on `ApplyMfa` explicitly states
  "Distinct from the identity `erly_symbols::Mfa` -- this carries
  literal apply/3 argument terms rather than an arity integer."
- Severity: **blocker** (wrong type name; a consumer reading the scope
  doc would assume the field carries the workspace `Mfa` identity type,
  with the arity-integer constraint that implies; the actual type is
  distinct and carries `Vec<Term>`)
- Resolution: update `KernelProcess { server: Atom, mfa: Mfa }` to
  `KernelProcess { server: Atom, mfa: ApplyMfa }` in the scope doc's
  `Instruction` enum block, and add a parenthetical noting the
  distinction from `erly_symbols::Mfa` (carries `Vec<Term>` args,
  not an arity integer).

### erly-app-control

No code-vs-scope drift possible: Status `anticipated`; no `src/`
directory exists. The scope doc describes the planned crate shape
correctly. Per periodic-audit axis 10, this is correctly anticipated
and must NOT be flipped. No findings.

### erly-config

**Finding 7: `render_sys_config` exported but not in Public API block**

- Scope doc (Public API section): lists `parse_sys_config`,
  `parse_vm_args`, and the associated types. `render_sys_config` is
  mentioned in the "Out of scope" section ("sys.config production-ready
  emitter. `render_sys_config` exists to back the structural round-trip
  proptest") and in the Test strategy section (property tests call it)
  but is not listed in the Public API block.
- Code (`crates/erly-config/src/lib.rs` line 22): `pub use sys_config::{
  ResolveError, SysConfig, SysConfigEntry, SysConfigError,
  parse_sys_config, render_sys_config };` -- exported at the crate
  surface.
- Severity: **drift** (a public function with a defined role; absent
  from the formal API surface block; consumers cannot discover it from
  the scope doc)
- Resolution: add `pub fn render_sys_config(config: &SysConfig) ->
  String` to the Public API section with a note that it is intended for
  testing/debugging and is not a production-grade formatter (whitespace
  and comments not preserved; no formatting options exposed).

**Finding 8: `SysConfigError::TrailingTerm` and
`SysConfigError::InvalidIncludeCodepoint` variants absent from scope doc
error table**

- Scope doc (Public API section, `SysConfigError` block): lists 6
  variants: `Parse`, `Empty`, `NotAList`, `InvalidEntry`,
  `AppNameNotAtom`, `EnvNotProplist`, `KeyNotAtom` (7, counting `Parse`).
- Code (`crates/erly-config/src/sys_config.rs`): additionally defines:
  - `TrailingTerm { count: usize }` -- "sys.config file must contain
    ONE list ended by `<dot>`; any trailing non-whitespace content is
    rejected"
  - `InvalidIncludeCodepoint { value: u32 }` -- "include-path string
    element was not a valid Unicode codepoint (UTF-16 surrogate in
    0xD800..=0xDFFF, or a value above 0x10FFFF)"
  Both are exported as part of the public error enum.
- Severity: **drift** (two reachable public error variants absent from
  the scope doc; consumers pattern-matching on `SysConfigError` would
  miss these arms)
- Resolution: add `TrailingTerm { count: usize }` and
  `InvalidIncludeCodepoint { value: u32 }` to the `SysConfigError`
  block in the scope doc, with brief descriptions matching their doc
  comments. Note that `TrailingTerm` closes the "config file must
  contain ONE list" contract documented in the Format details section
  (previously described in prose but not surfaced in the error table).

## Summary

- Crates clean: 5 (erly-relup, erly-appup, erly-elixir-quoted,
  erly-core-erlang, erly-behaviours)
- Crates with drift: 6 (erly-gleam-cache, erly-source, erly-release,
  erly-childspec [clean], erly-boot-script, erly-config)
  [correction: 5 with drift: erly-gleam-cache, erly-source,
  erly-release, erly-boot-script, erly-config]
- Crate correctly anticipated, no code: 1 (erly-app-control)
- Total findings: 8
  - blockers: 2 (Finding 3: `SourceParse` wrong field name+type in
    erly-release; Finding 6: `KernelProcess.mfa` wrong type in
    erly-boot-script)
  - drift: 5 (Findings 1, 2, 4, 5, 7, 8) [6 drift findings total:
    Findings 1, 2, 4, 5, 7, 8]
  - cosmetic: 1 (Finding 2: erly-source `NodeOrToken`)

## Pre-empt checks (workspace-wide patterns)

**A) `Status: anticipated` + non-stub `src/`.** Not triggered. All 12
crates are either `Status: ready` or correctly `Status: anticipated`
with no `src/` directory.

**B) Notes-section design-choice contradiction of error table.**
`erly-release` exhibited this: the Notes section described the "flat-
string `SourceParse { detail }`" design choice even after the code was
widened to carry the typed `ParseError`. This is a recurring pattern:
design-choice notes are written at implementation time and not updated
when the code is subsequently widened. Scope docs that carry a
"flat-string vs structured" rationale bullet should be checked when
the associated error variant is modified.

**C) Re-exported utility functions absent from scope doc.** Three
crates in this batch export additional public items not listed in their
scope doc surfaces: `decompress_if_gzip` and `ParsedBeam`/`BeamError`
in erly-release; `render_sys_config` in erly-config; `SCHEMA_FLOOR`
in erly-gleam-cache. The pattern is consistent: scope docs are written
before implementation and do not always follow up when additional public
helpers land. Scope-doc updates for helpers should be bundled with
the commits that introduce them.

## Suggested next chunks

1. **erly-boot-script blocker (Finding 6).**
   Fix `KernelProcess { server: Atom, mfa: Mfa }` -> `mfa: ApplyMfa`
   in the scope doc's `Instruction` enum block. Single-line doc edit.

2. **erly-release blocker (Finding 3).**
   Update `SourceParse { detail: String }` -> `SourceParse { source:
   erly_erl_term::ParseError }` in the error table and sync the Notes
   section. Single-file scope-doc edit.

3. **erly-release drift cleanup (Findings 4 and 5).**
   Add `decompress_if_gzip`, `ParsedBeam`, and `BeamError` to the
   Scope section. Additive doc edits.

4. **erly-config drift cleanup (Findings 7 and 8).**
   Add `render_sys_config` to the Public API block; add
   `TrailingTerm` and `InvalidIncludeCodepoint` to the
   `SysConfigError` block. Additive doc edits.

5. **erly-gleam-cache drift (Finding 1).**
   Add `pub const SCHEMA_FLOOR: Version` to the Input shape section.
   One-line addition.

6. **erly-source cosmetic (Finding 2).**
   Add `NodeOrToken` to the rowan re-exports list. One-word addition.
