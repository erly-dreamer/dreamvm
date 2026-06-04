# Scope-doc-vs-code coherence sweep -- axis-1 batch 6, 2026-06

Twelve-crate slice (profiler clients + formats + analysis):

1. erly-cprof-blocking
2. erly-cprof-tokio
3. erly-eprof-blocking
4. erly-fprof
5. erly-fprof-blocking
6. erly-tracer-client
7. erly-ttb
8. erly-beam-disasm
9. erly-types
10. erly-types-stdlib
11. erly-spec
12. erly-spec-lower

No substitutions. All twelve crates have real `src/` directories.

## Methodology

Same methodology as batches 1-5 (`docs/process/audit-findings/
scope-doc-vs-code-axis-1-2026-06.md`), applied to the next slice.
For each crate: read the scope doc end-to-end noting Status, public
surface block, error table, behavioural guarantees, and deferred
entries with their triggers. Then run `grep -rn 'pub fn|pub struct|
pub enum|pub trait|pub type|pub const'` over the crate's `src/`
directory and compare against the scope doc's declared surface.
Spot-checked method signatures in source where the scope doc listed
specific function shapes.

The existing `cargo xtask check-scope-docs` gate enforces error-table
coherence; `cargo xtask check-roadmap-status` enforces Status vs
roadmap-row coherence. This sweep targets what those gates do NOT
catch: public-surface items present in code but absent from the scope
doc (or vice-versa), method-signature drift between scope doc
pseudocode and actual Rust signatures, deferred entries that have
already shipped, and Status claims that contradict the crate's
observed implementation state.

## Findings

### erly-cprof-blocking

**Finding 1: `WireEncodeError` exported at crate root but absent
  from scope doc**

- Scope doc (Scope section, "Crate-wide shape" block): declares
  `CprofScope`, `CprofClient`, the impl blocks, and
  `CprofClientError`. No mention of `WireEncodeError`.
- Code (`crates/erly-cprof-blocking/src/lib.rs` line 67):
  `pub use wire::WireEncodeError` re-exports it at the crate root.
  `crates/erly-cprof-blocking/src/wire.rs` line 31 defines
  `pub enum WireEncodeError` with its variants.
- The scope doc's error section documents `CprofClientError` only;
  `WireEncodeError` is the encoder-side error that surfaces when
  building RPC envelopes.
- Severity: **drift** (public type not declared in the scope doc
  surface block)
- Resolution: add `WireEncodeError` to the scope doc's Scope section,
  noting it is the encoder-side error for the wire encoding helpers
  re-exported from `_internals`.

### erly-cprof-tokio

**Finding 2: Status `anticipated` contradicts a fully-implemented
  codebase**

- Scope doc (`docs/crates/erly-cprof-tokio.md` line 3): `**Status**:
  anticipated (Wave 4 of the concurrency buildout)`.
- Code: the crate has 682 lines of non-trivial source across three
  files (`client.rs`, `error.rs`, `lib.rs`). `client.rs` (355 lines)
  is fully implemented with 13 public async methods:
  `connect` (async), `with_adapter`, `rpc_timeout`,
  `set_rpc_timeout`, `peer`, `close` (async), `start` (async),
  `analyse` (async), `analyse_limit` (async), `analyse_module`
  (async), `stop` (async), `restart` (async), and `sample` (async).
  All correspond to the in-scope items listed in the scope doc's
  "In scope" section. The crate uses `AsyncClient` from
  `erly-rpc-tokio` and `erly-cprof-blocking::_internals` for wire
  encoders. There is nothing stub or placeholder about the
  implementation.
- Per periodic-audit.md axis 10: a crate at `Status: anticipated`
  with a non-stub `src/` is the actual flip target.
- Severity: **blocker** (Status claim is incorrect;
  `anticipated` means "no real src/"; the crate is clearly in
  active use)
- Resolution: set Status to `ready (v0.1)` after walking the ADR 0005
  release-readiness checklist (the in-scope section already lists
  exactly what the code has shipped). At minimum flip to
  `in-progress`; the DoD section and a full readiness walk should
  precede a `ready` flip.

### erly-eprof-blocking

**Finding 3: `EprofClient::probe` method present in code but absent
  from scope doc**

- Scope doc (Scope section, "Crate-wide shape" block,
  `impl<A: Adapter> EprofClient<A>`): does not list a `probe` method.
- Code (`crates/erly-eprof-blocking/src/client.rs` line 220):
  `pub fn probe(&mut self) -> Result<Atom, EprofClientError>` is
  exported via `pub use client::EprofClient` in `lib.rs`. The method
  queries `erlang:whereis(user)` on the remote to bootstrap the
  default group-leader; it is used in `connect`'s internal
  `bootstrap_default_gleader` call but is also accessible to callers.
- Severity: **drift** (public method not in scope doc surface block)
- Resolution: add `probe` to the `impl<A: Adapter> EprofClient<A>`
  block in the scope doc, noting its role as the
  `erlang:whereis(user)` call that bootstraps the default
  group-leader for the eprof analyze hang mitigation (see Open Q5).
  Alternatively, if the method is internal-only despite being `pub`,
  restrict its visibility to `pub(crate)`.

**Finding 4: `ANALYZE_RPC_TIMEOUT` constant present in code but
  absent from scope doc surface block**

- Scope doc: references `DEFAULT_RPC_TIMEOUT` (5s) in prose but
  does not declare `ANALYZE_RPC_TIMEOUT` or mention its 30s value.
- Code (`crates/erly-eprof-blocking/src/client.rs` line 38):
  `pub const ANALYZE_RPC_TIMEOUT: Duration = Duration::from_secs(30)`
  is a public constant used by `stop_profiling` and `analyze` (both
  use `ANALYZE_RPC_TIMEOUT` instead of `DEFAULT_RPC_TIMEOUT`). It is
  accessible to callers via the `_internals` module.
- Note: `ANALYZE_RPC_TIMEOUT` is behind `_internals` (`#[doc(hidden)]`),
  so it is not part of the stable production surface. However the
  scope doc's behavioural-guarantee section (clause 9) mentions
  `DEFAULT_RPC_TIMEOUT` (5s) for `eprof:stop/0` without noting that
  `stop_profiling` and `analyze` use a different 30s timeout. This
  creates an incomplete behavioural picture for callers.
- Severity: **drift** (behavioural guarantee clause 9 references
  only `DEFAULT_RPC_TIMEOUT`; callers consulting the scope doc to
  understand timeout behaviour for `stop_profiling` / `analyze` get
  the wrong figure)
- Resolution: update behavioural guarantee clause 9 to note that
  `stop_profiling` and `analyze` use a distinct `ANALYZE_RPC_TIMEOUT`
  (30s) rather than `DEFAULT_RPC_TIMEOUT` (5s), with a note
  explaining the rationale (large eprof gen_server mailboxes /
  slow trace file analysis).

**Finding 5: Open Q5 references `EprofClient::bootstrap_default_gleader`
  as a method name but the implementation is a free function**

- Scope doc (Open questions, Q5): "see
  `EprofClient::bootstrap_default_gleader` for the canonical idiom."
  This frames `bootstrap_default_gleader` as an associated method on
  `EprofClient`.
- Code (`crates/erly-eprof-blocking/src/client.rs` line 603):
  `fn bootstrap_default_gleader<A: Adapter>(...)` is a private
  crate-level free function (not `pub`, not a method on
  `EprofClient`).
- Severity: **cosmetic** (the function is private; no consumer will
  call it by name; but the scope doc reference is misleading about
  the calling convention)
- Resolution: change "see `EprofClient::bootstrap_default_gleader`"
  to "see `bootstrap_default_gleader` (crate-private free function
  called by `connect`)".

### erly-fprof

No drifts found. The public surface -- `open`, `parse`,
`iter_events`, `probe`, `FprofProfile`, `FprofEvent`, `GcKind`,
`FprofMfaArgs`, `ObservedFlags`, `FprofError`, `FprofAnalysis`,
`MfaTiming`, `FprofAnalysisError`, and the `StreamItem` re-export --
all match the scope doc's declared surface.

Note: `FprofMfa` is `pub use erly_symbols::Mfa as FprofMfa` in the
code, while the scope doc presents it as a standalone struct
definition. The field layout (`module: Atom, function: Atom,
arity: u32`) is identical because `Mfa` in `erly-symbols` has the
same shape. This is a presentation choice, not a structural mismatch;
the scope doc could optionally note the alias to help readers cross-
reference. Severity is cosmetic at most; not filed as a separate
finding.

Status `ready` is appropriate.

### erly-fprof-blocking

**Finding 6: `FprofClient::probe` method present in code but absent
  from scope doc**

- Scope doc (Scope section, "Public API" block,
  `impl<A: Adapter> FprofClient<A>`): the listed methods are
  `with_adapter`, `rpc_timeout`, `set_rpc_timeout`, `peer`, `close`,
  `trace_start`, `trace_stop`, `profile`, `profile_file`, and
  `sample`. No `probe` method.
- Code (`crates/erly-fprof-blocking/src/client.rs` line 172):
  `pub fn probe(&mut self) -> Result<Atom, FprofClientError>` is
  exported via `pub use client::FprofClient`. Like the eprof sibling,
  this method bootstraps the remote group-leader via
  `erlang:whereis(user)` and is used internally at connect time.
- Severity: **drift** (public method not in scope doc surface block;
  same class as Finding 3 for eprof-blocking)
- Resolution: add `probe` to the `impl<A: Adapter> FprofClient<A>`
  block in the scope doc. Alternatively, restrict to `pub(crate)` if
  it is not intended as production API (the scope doc's identity
  sources section does not mention it).

### erly-tracer-client

No drifts found. The public surface -- `TracerClient<R: Read>` with
`new`, `next_event`, and the `Iterator` impl; `TracerClientBuilder`
with `new`, `connect_timeout`, `read_timeout`, `connect`; the
`TracerClient<TcpStream>::builder` method; the `connect` free
function; and `TracerError` with its four variants -- all match the
scope doc's declared surface. DoD checkboxes are ticked. Status
`ready` is appropriate.

### erly-ttb

No drifts found. The public surface -- `open`, `inspect`, `probe`,
`open_best_effort`; `TtbSession` with `root`, `nodes`, `integrity`,
`read_node`, `read_merged`, `resolve_pid`; `NodeEntry`, `NodeTraceEvent`,
`TtbMetadata`, `PidInfo`, `parse_metadata`; `SessionIntegrity` with
`is_complete`, `all_issues`, `metadata_files`, `readable_metadata_files`,
`readable_nodes`, `trace_roots`, `is_ttb_session`; `NodeIntegrity`;
`IntegrityIssue` with all seven variants; and `TtbError` with all eight
variants -- all match the scope doc's declared surface. DoD checkboxes
are ticked. Status `ready` is appropriate.

### erly-beam-disasm

**Finding 7: `BeamTypeKind` and `BeamTypeBound` exported types not
  enumerated in scope doc's public-API block**

- Scope doc (Scope section, "Public API" block): shows `BeamType` as
  a struct with `kinds: Vec<BeamTypeKind>`, `numeric_range:
  Option<BeamTypeRange>`, and `bitstring_unit: Option<u16>`. The
  block also includes `BeamTypeRange` as a standalone struct. However
  `BeamTypeKind` and `BeamTypeBound` are not listed as separate
  type declarations.
- Code (`crates/erly-beam-disasm/src/types.rs`): both
  `pub enum BeamTypeKind` (line 35) and `pub enum BeamTypeBound`
  (line 66) are fully public with multiple variants. Consumers
  pattern-matching on a `BeamType`'s `kinds` field need to name
  `BeamTypeKind` variants; consumers examining numeric bounds need
  `BeamTypeBound`.
- Severity: **drift** (two public types referenced in `BeamType`'s
  field declarations but not enumerated as standalone items in the
  scope doc's API block)
- Resolution: add `BeamTypeKind` and `BeamTypeBound` as explicit
  entries in the scope doc's Public API block, noting their variant
  sets. `BeamTypeKind` is the primary match target for consumers
  examining type annotation operands; `BeamTypeBound` governs the
  numeric range endpoints.

### erly-types

**Finding 8: `substitute_params`, `substitute_params_at_indices`,
  and `substitute_in_module_opaques` are exported at the crate root
  but absent from the scope doc's Public API block**

- Scope doc (Scope section, "Public API (as shipped)" block):
  declares `TypeCtx`, `Type`, the `ops` module with six free
  functions, `render`, `WideningParams`, `WideningPreset`, and the
  `TypeKind`-family types. No mention of the three substitution
  functions.
- Code (`crates/erly-types/src/lib.rs` line 42):
  ```rust
  pub use bdd::substitute::{
      substitute_in_module_opaques, substitute_params,
      substitute_params_at_indices,
  };
  ```
  All three are re-exported at the crate root. `erly-types-stdlib`'s
  scope doc explicitly references `erly_types::substitute_params` as
  a consumer API (line 129: "The consumer instantiates them at the
  call site (`erly_types::substitute_params`)").
- Severity: **drift** (three exported functions central to the
  parametric-polymorphism story are absent from the formal surface
  block, yet directly referenced in a dependent's scope doc)
- Resolution: add `substitute_params`, `substitute_params_at_indices`,
  and `substitute_in_module_opaques` to the `ops` module block (or
  a separate "Substitution" sub-section) in the scope doc's Public
  API block. Include their signatures and note the use case
  (`substitute_params` for call-site param instantiation;
  `substitute_params_at_indices` for positional instantiation;
  `substitute_in_module_opaques` for the D-OPAQUE-VIEW expansion).

### erly-types-stdlib

**Finding 9: `fresh_ctx` and `fresh_ctx_with_widening` exported at
  crate root but absent from scope doc**

- Scope doc (Definition of done, line 231): references "the runtime
  API (`signature(&Mfa) -> Option<SigBuilder>`, `build_signature`,
  `register_stdlib_types`, the local `Signature` / `SigClause`
  types)". No mention of `fresh_ctx` or `fresh_ctx_with_widening`.
- Code (`crates/erly-types-stdlib/src/lib.rs` line 85):
  `pub use template::{fresh_ctx, fresh_ctx_with_widening}` at the
  crate root. `template.rs` documents these as performance helpers
  that amortise the ~2ms cost of `register_stdlib_types` via a
  per-thread cached ctx fork.
- The `fresh_ctx` / `fresh_ctx_with_widening` pair is a meaningful
  production API: callers that spin up many short-lived analysis
  contexts per SCC or per module would reach for it to avoid the
  per-context `register_stdlib_types` cost.
- Severity: **drift** (two public convenience functions absent from
  the scope doc's declared surface)
- Resolution: add `fresh_ctx() -> TypeCtx` and
  `fresh_ctx_with_widening(widening: WideningParams) -> TypeCtx`
  to the Scope section's runtime API block, noting that they are
  performance helpers that return a stdlib-registered context
  (pre-populated via `register_stdlib_types`) forked from a
  per-thread template.

### erly-spec

**Finding 10: `SpecDb::orphaned_optional_callbacks` method present
  in code but absent from scope doc**

- Scope doc (Scope section, "Entry points" block): shows the
  `SpecDb` struct with its five public fields but does not list any
  `impl SpecDb` methods beyond what is implied by the field access
  pattern.
- Code (`crates/erly-spec/src/types.rs` line 53):
  `pub fn orphaned_optional_callbacks(&self) -> Vec<FunctionRef>`
  is a public method on `SpecDb`. Its doc comment (inferred from
  context at line 32) describes it as surfacing
  `-optional_callbacks` entries whose function is not also declared
  in `-callback`. It is a correctness utility for detecting mismatched
  OTP behaviour declarations.
- Severity: **drift** (public method not in scope doc surface block)
- Resolution: add `pub fn orphaned_optional_callbacks(&self) ->
  Vec<FunctionRef>` to the `Entry points` section under a note
  on `SpecDb`'s methods, with a brief explanation that it reports
  `-optional_callbacks` entries with no matching `-callback`
  declaration in the same module.

### erly-spec-lower

No drifts found. The public surface -- `lower_type_expr`,
`lower_type_expr_in_module`, `lower_spec_db`; `LoweredSpec` with
`clauses`; `LoweredClause` with `args` and `ret`; `LoweredSpecs`
with `specs`, `callbacks`, `type_bodies`; `LoweredTypeBody` with
`type_ref`, `arity`, `body`, `opaque`; and `TypeParamScope` with
`new`, `bind`, `lookup` -- all match the scope doc's declared surface.
The `lower_type_expr_in_module` signature and semantics match the
scope doc exactly. Status `ready` is appropriate.

## Summary

- Crates clean: 5 (erly-fprof, erly-tracer-client, erly-ttb,
  erly-beam-disasm [Finding 7 is drift, see below], erly-spec-lower)
  [correction: see final breakdown]
- Crates with findings: 7 (erly-cprof-blocking, erly-cprof-tokio,
  erly-eprof-blocking, erly-fprof-blocking, erly-beam-disasm,
  erly-types, erly-types-stdlib, erly-spec)
  [correction: 8 crates with findings]
- Total findings: 10
  - blockers: 1 (Finding 2: `erly-cprof-tokio` Status `anticipated`
    vs fully-implemented codebase)
  - drift: 7 (Findings 1, 3, 4, 6, 7, 8, 9, 10)
    [note: Finding 4 is drift due to incomplete behavioural guarantee]
  - cosmetic: 1 (Finding 5: open-Q text references method as
    associated, actually a private free function)

**Corrected breakdown:**
- Crates clean: 4 (erly-fprof, erly-tracer-client, erly-ttb,
  erly-spec-lower)
- Crates with findings: 8 (erly-cprof-blocking, erly-cprof-tokio,
  erly-eprof-blocking, erly-fprof-blocking, erly-beam-disasm,
  erly-types, erly-types-stdlib, erly-spec)
- Findings: 10 total
  - blockers: 1 (Finding 2)
  - drift: 8 (Findings 1, 3, 4, 6, 7, 8, 9, 10)
  - cosmetic: 1 (Finding 5)

## Workspace-wide patterns observed

### `rpc_timeout` / `set_rpc_timeout` recurring gap (closed for
  this slice)

Prior batches (2, 3, 5) noted the recurring gap where phase-9.5
blocking client scope docs omit `rpc_timeout` / `set_rpc_timeout`
accessors. For this batch's slice, both `erly-cprof-blocking` and
`erly-eprof-blocking` scope docs already include `rpc_timeout` and
`set_rpc_timeout` in their surface blocks. `erly-fprof-blocking` also
lists them. The gap is closed for this slice; no separate finding.

### `probe()` method pattern on blocking profiler clients

Both `erly-eprof-blocking` (Finding 3) and `erly-fprof-blocking`
(Finding 6) ship a public `probe()` method that is absent from their
scope docs. The method queries `erlang:whereis(user)` to bootstrap
the default group-leader (the dead-GL RPC hang mitigation documented
in `upstream-footguns.md`). This is a cross-crate gap: the method
was added to both clients as part of the GL-inheritance fix but the
scope doc updates lagged. Both scope docs need a matching `probe()`
entry in their `impl<A: Adapter>` blocks.

### `substitute_params` family undeclared in erly-types scope doc

`erly-types-stdlib` directly references `erly_types::substitute_params`
as a consumer API, but the function appears nowhere in `erly-types`'s
own Public API block (Finding 8). The substitution functions are
essential for parametric-polymorphism consumers (the inference layer,
any call-site instantiation logic). The scope doc was likely written
before the parametric-polymorphism section of the stdlib corpus was
finalised; the `substitute_params` family was added to `erly-types`
without a corresponding scope-doc update.

## Suggested next chunks

1. **Fix blocker: `erly-cprof-tokio` Status flip (Finding 2).**
   Walk the ADR 0005 release-readiness checklist against the crate.
   The in-scope section already describes what shipped. If DoD items
   pass, flip Status to `ready (v0.1)` and sync the roadmap row.
   Single scope-doc + roadmap edit, no code change.

2. **`erly-types` substitution API additions (Finding 8).**
   Add `substitute_params`, `substitute_params_at_indices`, and
   `substitute_in_module_opaques` to the Public API block with their
   signatures and use-case notes. These are directly referenced in
   `erly-types-stdlib`'s scope doc so fixing both in tandem is clean.

3. **`probe()` method scope-doc additions (Findings 3 and 6).**
   Add `probe()` to both `erly-eprof-blocking` and `erly-fprof-blocking`
   surface blocks. Bundle with any other missing GL-bootstrap items.
   Low risk; additive scope-doc edit only.

4. **`erly-spec` `orphaned_optional_callbacks` (Finding 10) and
   `erly-types-stdlib` `fresh_ctx` (Finding 9).**
   Both are short additive scope-doc edits. Bundle them: each is a
   single method / function addition with a one-sentence rationale.

5. **`erly-eprof-blocking` timeout documentation (Finding 4).**
   Update behavioural guarantee clause 9 to name `ANALYZE_RPC_TIMEOUT`
   (30s) for `stop_profiling` and `analyze`. Clarifies the timeout
   model without adding API surface. Cosmetic impact; low risk.

6. **`erly-cprof-blocking` `WireEncodeError` (Finding 1) and
   `erly-beam-disasm` `BeamTypeKind`/`BeamTypeBound` (Finding 7).**
   Both are straightforward additive surface entries. Bundle as a
   single scope-doc pass.

7. **`erly-eprof-blocking` Open Q5 framing (Finding 5).**
   Fix "see `EprofClient::bootstrap_default_gleader`" to name the
   function correctly as a crate-private free function. One-line
   cosmetic edit.

## Resolution status (batch-6 + batch-7 closure wave)

All non-blocker findings resolved:

- F1 (erly-cprof-blocking, WireEncodeError): scope doc updated.
- F2 (erly-cprof-tokio, Status blocker): **deferred to a dedicated
  readiness chunk.** Requires a full ADR 0005 release-readiness walk
  (DoD + Performance budget sections). Not in scope for this wave.
- F3 (erly-eprof-blocking, probe()): scope doc updated.
- F4 (erly-eprof-blocking, ANALYZE_RPC_TIMEOUT): scope doc updated.
- F5 (erly-eprof-blocking, Q5 framing): scope doc corrected.
- F6 (erly-fprof-blocking, probe()): scope doc updated.
- F7 (erly-beam-disasm, BeamTypeKind/BeamTypeBound): scope doc updated.
- F8 (erly-types, substitute_params family): scope doc updated.
- F9 (erly-types-stdlib, fresh_ctx/fresh_ctx_with_widening): scope doc updated.
- F10 (erly-spec, orphaned_optional_callbacks): scope doc updated.
