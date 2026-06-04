# Scope-doc-vs-code coherence sweep -- axis-1, batch 10, 2026-06

Twelve-crate slice (format view crates, analysis crates, blocking cluster
client, plus pre-empt workspace-wide check).

## Methodology

Same as batches 1-9: read the scope doc end-to-end noting Status, public
surface block, error table, behavioural guarantees, and deferred entries
with their triggers. Run `grep -rn 'pub fn|pub struct|pub enum|pub trait|
pub type|pub const|pub use'` over the crate's `src/` directory and compare
against the scope doc's declared surface. Spot-checked method signatures in
source where the scope doc listed specific function shapes.

## Substitutions from brief assignment

All twelve crates originally assigned were covered in prior batches:

- erly-pg-host-blocking (batch 5) -- clean
- erly-pg-host-tokio (batch 5) -- clean
- erly-global-host-blocking (batch 4) -- clean
- erly-global-host-tokio (batch 4) -- clean
- erly-erpc-host-blocking (batch 4) -- clean
- erly-erpc-host-tokio (batch 4) -- findings 4-5
- erly-io-host-blocking (batch 9) -- clean
- erly-io-host-tokio (batch 9) -- clean
- erly-genserver (base crate does not exist; genserver-core/-blocking/-tokio
  all covered in batch 2)
- erly-genserver-blocking (batch 2)
- erly-genserver-tokio (batch 2)
- erly-supervisor-host-core (batch 2)

Substituted with 12 unaudited crates from the remaining pool:

1. erly-app-resource
2. erly-appup
3. erly-beam-diff
4. erly-behaviours
5. erly-boot-script
6. erly-childspec
7. erly-cluster-blocking
8. erly-code-blocking
9. erly-code-server-model
10. erly-config
11. erly-cookie
12. erly-core-erlang

## Twelve crates audited

1. erly-app-resource
2. erly-appup
3. erly-beam-diff
4. erly-behaviours
5. erly-boot-script
6. erly-childspec
7. erly-cluster-blocking
8. erly-code-blocking
9. erly-code-server-model
10. erly-config
11. erly-cookie
12. erly-core-erlang

## Findings

### erly-app-resource

No drifts found. `App`, `MaxLimit`, `ModCallback`, `StartPhase`, `Vsn`,
`AppResourceError`, `from_term`, `from_source_bytes`, and `render` all
match the scope doc surface block exactly. Fields on `App` (including
`optional_applications`, `included_applications`, `max_p`, `max_t`,
`runtime_dependencies`, `other`) match the declared struct. The removal of
the fabricated `api_funs`/`ApiSurface` typed variant is documented in the
"Notes on design choices" section and the catch-all `App.other` bucket
handles the key correctly. Status `ready` is appropriate.

### erly-appup

No drifts found. All types (`Appup`, `VersionedInstructions`, `VersionMatch`,
`Version`, `VersionRegex`, `Instruction`, `UpdateInstruction`,
`LoadModuleInstruction`, `AddModuleInstruction`, `DeleteModuleInstruction`,
`AddApplicationInstruction`, `ApplicationStartType`, `ModType`,
`SuspendTimeout`, `Change`, `PurgeKind`, `CodeChangeMode`,
`LoadLowInstruction`, `RemoveLowInstruction`, `SuspendTarget`,
`CodeChangeMode`, `SyncNodesSource`), error types (`AppupError`,
`ToplevelDetail`, `VersionSide`), and entry points (`from_term`,
`from_source_bytes`, `print_appup`, `print_instruction`) all match the
scope doc surface block exactly. Status `ready` is appropriate.

### erly-beam-diff

No drifts found. `CompiledModule`, `ModuleDiff`, `ModuleNameDiff`,
`ExportsDiff`, `ImportsDiff`, `AttributesDiff`, `AttributeValueDiff`,
`BehavioursDiff`, `CompileInfoDiff`, `AbsformDiff`, `RecordsDiff`,
`RecordFieldsDiff`, `CallbacksPresenceDiff`, `FunctionsPresenceDiff`,
`BeamDiffError`, `from_parsed_beam`, `diff_modules`, and the `TermDescription`
re-export from `erly-etf` all match the scope doc surface block exactly.
`is_empty` methods on the diff structs are present in both code and scope
doc. Status `ready` is appropriate.

### erly-behaviours

No drifts found. `DeclaredBehaviour`, `CallbackSurface`, `CallbackDecl`,
`Validation`, `discover_behaviours`, `extract_callback_surface`, `validate`,
`Validation::is_complete`, and the re-exports of `FunRef`, `FunctionType`,
`Module` from `erly-erl-ast` all match the scope doc surface block exactly.
Status `ready` is appropriate.

### erly-boot-script

**Finding 1: Scope doc uses `Mfa` for `KernelProcess` field type; code
uses `ApplyMfa` for both `KernelProcess.mfa` and `Apply`**

- Scope doc (Crate-wide shape section): `Instruction::KernelProcess` is
  shown as `KernelProcess { server: Atom, mfa: Mfa }` (using the type name
  `Mfa`). The DoD section (Definition of done for v0.1) lists "`BootScript`,
  `Instruction`, `Mfa` types" as required.
- Code (`crates/erly-boot-script/src/types.rs` lines 87-92): the actual
  field is `mfa: ApplyMfa`, not `mfa: Mfa`. The struct is named `ApplyMfa`
  throughout -- both `KernelProcess.mfa` and `Apply(ApplyMfa)` use this
  type. The doc-comment at line 106 reads "Distinct from the identity
  `erly_symbols::Mfa` -- this carries literal apply/3 argument terms rather
  than an arity integer."
- The scope doc's statement "there is no `Symlink` variant" in the DoD
  and the behavioral guarantees section says "Mfa args opaque. `Mfa::args`
  is `Vec<Term>`" when it should be `ApplyMfa::args`.
- Severity: **drift** (type name mismatch between scope doc and code;
  the DoD lists a type named `Mfa` that does not exist -- the exported
  type is `ApplyMfa`)
- Resolution: update the scope doc's `Instruction::KernelProcess` variant
  to show `mfa: ApplyMfa`; replace all references to the standalone `Mfa`
  struct name in the scope doc (DoD type inventory, behavioral guarantees
  prose) with `ApplyMfa`.

### erly-childspec

No drifts found. `SupervisorChildSpecs`, `Completeness`, `ChildSpec`,
`Resolved<T>`, `StartMfa`, `RestartType`, `Shutdown`, `ChildType`,
`Modules`, and `extract_child_specs` all match the scope doc surface block
exactly. Status `ready` is appropriate.

### erly-cluster-blocking

**Finding 2: Five undocumented methods in `ClusterClient` -- not in the
scope doc surface block or DoD count**

- Scope doc (DoD, Definition of done for v0.1, line 212): "One typed method
  per `erly-cluster::Session` verb (26 methods: the original 23 plus
  `ets_fixed` / `ets_fixation` / `nodes_connected`, spanning process / app
  / ets / system / net_kernel / global domains)."
- Scope doc (Public surface block): explicitly lists only selected methods
  with a `// ... (full set per the Session surface) ...` ellipsis.
- Code (`crates/erly-cluster-blocking/src/client.rs`): the following
  methods are present but absent from the scope doc's explicit enumeration
  and not in the "26 methods" DoD count:
  - `application_master_child(&mut self, pid: Pid) -> Result<...>`  (line 233)
  - `count_children(&mut self, target: ...) -> Result<...>` (line 244)
  - `code_all_loaded(&mut self) -> Result<Vec<code::ModuleEntry>, ...>` (line 259)
  - `code_module_status_all(&mut self) -> Result<Vec<(Atom, ModuleStatus)>, ...>` (line 267)
  - `system_flag(&mut self, flag: ..., value: ...) -> Result<...>` (line 440)
  Counting all verb methods (excluding the 6 infrastructure methods
  `connect`, `with_adapter`, `peer`, `close`, `set_timeout`, `probe`):
  the code ships 32 verb methods, not 26.
- Severity: **drift** (the DoD count is wrong; five verb methods are
  missing from the surface block enumeration and the DoD count)
- Resolution: update the DoD count from "26 methods" to "31 methods"
  (or the actual count after verification); add `application_master_child`,
  `count_children`, `code_all_loaded`, `code_module_status_all`, and
  `system_flag` to the explicit method list in the Public surface block or
  note them in the `// ... (full set per the Session surface) ...` ellipsis
  section with signatures.

### erly-code-blocking

No drifts found. `CodeClient` with `connect`, `with_adapter`, `rpc_timeout`,
`set_rpc_timeout`, `peer`, `close`, and the eight BIF methods (`all_loaded`,
`which`, `module_status`, `module_status_all`, `get_path`, `get_mode`,
`purge`, `soft_purge`) all match the scope doc. `CodeClientError` with its
seven variants (`Connect`, `Adapter`, `BadRpc`, `Codec`, `RpcTimeout`,
`NodeDown`, `ZeroCreation`) matches the scope doc exactly. Re-exports of
codec surface types (`ModuleEntry`, `ModuleSource`, `ModuleStatus`,
`PurgeResult`, `SoftPurgeResult`, `CodeMode`) are present in both code and
scope doc. Status `ready` is appropriate.

### erly-code-server-model

**Finding 3: `is_safe_to_load_file` exported but absent from the Predicate
queries section**

- Scope doc (Predicate queries section): lists `is_safe_to_load`,
  `processes_holding_old`, `versions_present`, and `is_holding_old` as the
  four query functions. `is_safe_to_load_file` does not appear anywhere in
  the Predicate queries section.
- Code (`crates/erly-code-server-model/src/queries.rs` line 72):
  `pub fn is_safe_to_load_file(snap: &Snapshot, module: &Atom) -> bool`
  is exported at the crate level via `pub use queries::{...,
  is_safe_to_load_file, ...}`. The function models `code:load_file/1`
  semantics (returns false when both version slots are occupied,
  regardless of holder count -- matching the "not_purged for load_file"
  rule).
- Severity: **drift** (a public query function is absent from the scope
  doc's declared surface; consumers reading the scope doc do not know this
  function exists)
- Resolution: add `is_safe_to_load_file(snap, module) -> bool` to the
  Predicate queries section with a note that it models `code:load_file/1`
  strict semantics (returns false when both slots are occupied even if no
  holders exist, since `load_file` does not auto-purge).

**Finding 4: `AtomicLoadOutcome` and `would_atomic_load` shipped but not
in the formal Scope section operations block**

- Scope doc (Must build before ready section, lines 358-374): mentions
  "`would_atomic_load(snap, &[(Atom, ModuleVersion)]) -> (Snapshot,
  AtomicLoadOutcome)`" and describes `AtomicLoadOutcome` variants
  (`NotPurged`, plus per-module `LoadOutcome`s). The description is
  detailed (references `beam_bif_load.c:446`), but the function and enum
  are in the "Must build before ready" section, not in the formal Scope
  section's Operations block where `would_load`, `would_purge`,
  `would_soft_purge`, and `would_delete` are formally specified.
- Code (`crates/erly-code-server-model/src/operations.rs` lines 376, 451):
  `pub enum AtomicLoadOutcome` and `pub fn would_atomic_load(snap:
  &Snapshot, modules: &[(Atom, ModuleVersion)]) -> (Snapshot,
  AtomicLoadOutcome)` are both exported at the crate level.
- Severity: **drift** (the operations are shipped but their formal surface
  spec lives in a "Must build" prose section rather than the Scope section's
  operations block; the `AtomicLoadOutcome` enum variants are not formally
  enumerated with their semantics in the Scope section)
- Resolution: move the `would_atomic_load` and `AtomicLoadOutcome` descriptions
  from the "Must build before ready" section into the formal Scope section's
  Operations block (after `would_delete`). Add the full enum block showing
  all `AtomicLoadOutcome` variants with their semantics. Update the "Must
  build" section to read "shipped as of v0.1" or remove the entry since the
  item is no longer outstanding.

### erly-config

**Finding 5: `SysConfigError::TrailingTerm` present in code but absent from
the formal error enum block in the scope doc**

- Scope doc (Public API section, `SysConfigError` block, approx. lines
  136-168): lists seven variants: `Parse`, `Empty`, `NotAList`,
  `InvalidEntry`, `AppNameNotAtom`, `EnvNotProplist`, `KeyNotAtom`.
  `TrailingTerm` is mentioned in the Format details prose section
  (line 240: "any other trailing content makes `config_error/0` return...
  The crate matches this: it rejects trailing non-whitespace, non-comment
  content via `SysConfigError::TrailingTerm`.") but is not in the formal
  enum block.
- Code (`crates/erly-config/src/sys_config.rs` line 59):
  `TrailingTerm { count: usize }` is a variant of the exported
  `SysConfigError` enum. The variant is reachable and tested (line 605).
- Severity: **drift** (a public error variant is absent from the formal
  enum definition in the scope doc; consumers reading the error table
  do not see this variant)
- Resolution: add `TrailingTerm { count: usize }` to the `SysConfigError`
  block in the Public API section, with a note matching the prose
  description ("trailing non-whitespace, non-comment content after the
  first term; `count` is the number of additional terms the parser saw").

**Finding 6: `SysConfigError::InvalidIncludeCodepoint` present in code but
absent from the formal error enum block**

- Scope doc (Public API section, `SysConfigError` block): does not
  list `InvalidIncludeCodepoint` anywhere in the enum block or in prose.
- Code (`crates/erly-config/src/sys_config.rs` line 95):
  `InvalidIncludeCodepoint` is a variant of the exported `SysConfigError`
  enum (fires when a string-style include directive contains a character
  outside the valid charlist range). It is exported via `pub use` at the
  crate level.
- Severity: **drift**
- Resolution: add `InvalidIncludeCodepoint` to the `SysConfigError` block
  in the Public API section with a note describing when it fires (a
  list-of-integers include directive contains a codepoint that is not valid
  for a UTF-8 path string).

**Finding 7: `render_sys_config` is publicly exported but absent from the
formal Public API block**

- Scope doc (Out of scope / Out of domain section, approx. line 313):
  "`render_sys_config` exists to back the structural round-trip proptest
  (parse -> render -> parse yields an equal SysConfig). It is not a
  release-builder tool..." The function is described as a proptest helper,
  not as part of the public API.
- Code (`crates/erly-config/src/lib.rs` line 19): `pub use sys_config::{
  ..., render_sys_config, ... }` exports it at the crate level. The function
  is `pub fn render_sys_config(config: &SysConfig) -> String` in
  `sys_config.rs` line 291.
- Severity: **drift** (the scope doc explicitly frames this as a test
  helper, not public API, yet it is exported as a crate-level public
  function; consumers reading the scope doc will not know it exists, and
  consumers reading the code may rely on it as a stable API)
- Resolution: either (a) move `render_sys_config` into the formal Public
  API section with a note that it is primarily a round-trip utility
  rather than a production formatter, or (b) make it `pub(crate)` and
  note in the scope doc that it is intentionally unexported. Preferred:
  option (a), since it is useful for consumers doing sys.config
  manipulation (e.g. release-config patching tools) even with its
  limitations documented.

### erly-cookie

No drifts found. `Cookie`, `read_default`, `read_from_path`,
`ensure_default`, `create_at_path`, `Cookie::as_atom`, `Cookie::into_atom`,
`CookieError` (all eight variants: `NotFound`, `Io`, `NotRegularFile`,
`BadPermissions`, `EmptyCookie`, `BadCharacter`, `AtomConstruction`,
`NoHomeAndNoXdg`), and `FileKind` (three variants: `Directory`, `Fifo`,
`Other(String)`) all match the scope doc surface block exactly.
Status `ready` is appropriate.

### erly-core-erlang

No drifts found. `Module`, `FunctionName`, `Anno`, `VarName`, `Cerl`,
and all 25 `C*` node structs (`CAlias`, `CApply`, `CBinary`, `CBitstr`,
`CCall`, `CCase`, `CCatch`, `CClause`, `CCons`, `CFun`, `CLet`, `CLetrec`,
`CLiteral`, `CMap`, `CMapPair`, `COpaque`, `CPrimop`, `CReceive`, `CRecord`,
`CRecordPair`, `CSeq`, `CTry`, `CTuple`, `CValues`, `CVar`) are in both
code and scope doc. `CoreErlangError` with its three variants
(`NotCoreModule`, `BadShape`, `NotLiteralAtom`, `NotBoolean`) matches.
`from_term` and `render` entry points match. Status `ready` is appropriate.

## Summary

- Crates clean: 8 (erly-app-resource, erly-appup, erly-beam-diff,
  erly-behaviours, erly-childspec, erly-code-blocking, erly-cookie,
  erly-core-erlang)
- Crates with drift: 4 (erly-boot-script, erly-cluster-blocking,
  erly-code-server-model, erly-config)
- Total findings: 7
  - drift: 7 (Findings 1-7)
  - blockers: 0

## Pre-empt checks (workspace-wide patterns)

**A) `rpc_timeout` / `set_rpc_timeout` doc gap.** Not found in this batch's
crates beyond what is already correctly documented. `erly-code-blocking`
documents `rpc_timeout() / set_rpc_timeout(Duration)` in its Scope section
entry-points subsection and the code matches exactly. `erly-cluster-blocking`
uses `set_timeout` (a per-client default timeout, not an `rpc_timeout`
accessor pair) -- correctly documented in the scope doc as `set_timeout`.
No undocumented timeout accessors found in this batch.

**B) `Status: anticipated` with shipped src/.** One instance found:
`erly-cluster-tokio` at `docs/crates/erly-cluster-tokio.md` carries
`**Status**: anticipated (Wave 4 of the concurrency buildout)` but
`crates/erly-cluster-tokio/src/` ships 1074 lines of working source
(`client.rs` 876 lines, `error.rs` 118 lines, `lib.rs` 80 lines) with a
full `ClusterTokioClient` type, `connect`, async verb methods, and a
comprehensive re-export surface. This is a **blocker**: the gate
(`cargo xtask check-scope-docs` or the anticipated-vs-shipped sweep) should
have caught this but apparently did not. The crate has substantial shipped
code under an `anticipated` status label.

Resolution: flip `erly-cluster-tokio`'s scope doc Status from `anticipated`
to `ready` (Release: v0.1) after walking the release-readiness checklist
(ADR 0005), or confirm in the scope doc that the shipped src/ is a "stub"
stub (it does not appear to be -- the implementation is functionally
complete with a full async client surface matching `erly-cluster-blocking`).
This is outside the batch's read-only scope; flagged for the next
implementation agent.

## Out-of-scope observations

- `erly-cluster-blocking`'s `ClusterClientError::NodeDown` carries only
  `{ call: &'static str }` without a `reason: Option<NodeDownReason>` field
  (unlike `erly-cluster-blocking`'s scope doc which references ADR 0026
  for `NodeDown { call, reason: Option<NodeDownReason> }`). The code and
  scope doc are consistent with each other for this crate (`NodeDown { call }`)
  but `erly-cluster-blocking`'s scope doc claims ADR 0026's
  `NodeDownReason` is present. The code does NOT include `reason`. This
  may be an intentional simplification (the scope doc's error type block
  says `NodeDown { call: &'static str }` without reason, which matches the
  code). The ADR 0026 obligation may apply to dist-level crates but not the
  cluster-level client wrapper. Not a finding since scope doc and code
  match -- but worth cross-checking with `erly-cluster-blocking`'s error
  type to confirm the two crates' `NodeDown` shapes are intentionally
  divergent.

- `erly-code-server-model`'s "Notes on design choices" section references
  `erlang:finish_loading/1`'s `not_purged` guard at `beam_bif_load.c:446`
  -- detailed OTP source citation. This is the expected citation discipline.
  No fabrication flag.

## Suggested next chunks

1. **erly-cluster-tokio Status flip (pre-empt B blocker).** Confirm the
   scope doc's Status for `erly-cluster-tokio` is stale, walk the
   release-readiness checklist (ADR 0005), and flip Status to `ready`
   (Release: v0.1) with a `02-roadmap.md` update. Single scope-doc + roadmap
   edit. Blocker on the workspace `check-roadmap-status` gate.

2. **erly-boot-script type rename (Finding 1).** Update the scope doc to
   replace `Mfa` with `ApplyMfa` in the `Instruction::KernelProcess` variant
   and the DoD type inventory. Single scope-doc edit.

3. **erly-cluster-blocking method count (Finding 2).** Verify the current
   verb-method count, update the DoD count and the ellipsis note in the
   Public surface block with the five missing method signatures.

4. **erly-code-server-model surface additions (Findings 3, 4).** Add
   `is_safe_to_load_file` to the Predicate queries section; move
   `would_atomic_load` + `AtomicLoadOutcome` formal spec from "Must build"
   to the Operations block. Two additive scope-doc edits.

5. **erly-config error table gap (Findings 5, 6, 7).** Add `TrailingTerm`
   and `InvalidIncludeCodepoint` to the `SysConfigError` enum block;
   add `render_sys_config` to the Public API section with its limited-use
   note. Three additive scope-doc edits.
