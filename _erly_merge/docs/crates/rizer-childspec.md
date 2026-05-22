# rizer-childspec

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `rizer-symbols`,
`rizer-core-erlang`, and `rizer-etf`)

## What this crate is

A static extractor of supervisor child specs from Core Erlang modules.
Input is a `rizer_core_erlang::Module`; output is a typed
`SupervisorChildSpecs` value carrying per-child `{id, start MFA,
restart, shutdown, type, modules}` as `Resolved<T>` fields.

This is the structural sibling of `rizer-callgraph`: both are
analysis-tier (layer 5) crates that walk the typed Core Erlang tree and
surface a specific structural pattern. Where callgraph finds call sites,
this crate finds supervisor child registrations.

The forcing function is concrete: `rizer-hcr-safety`'s "is this module
named in a child spec?" finding has no home, because child specs live in
`supervisor:init/1` source, not `.app` files. `rizer-app-resource`
exposes only the `mod_callback` attribute; the actual child specs require
`init/1`-return-shape analysis over Core Erlang. Named consumers:
HCR-safety (child-spec-module findings), dead-code analysis (a
child-spec'd module is reachable), and cross-module dependency analysis.

Both child-spec forms are supported: the map form
`#{id => ..., start => {M,F,Args}, ...}` and the legacy 6-tuple
`{Id, {M,F,Args}, Restart, Shutdown, Type, Modules}`. Map-form child
specs compile to `c_literal` nodes carrying `Term::Map`; tuple-form
specs compile to `c_literal` nodes carrying `Term::Tuple`. The extractor
reads these via let-binding resolution (the compiler wraps literal values
in `let` bindings) and projects typed fields.

The crate **inherits its differential oracle** from `rizer-core-erlang`
per ADR 0010: the input `Module` is already oracle-validated against the
OTP compiler's cerl output, and child-spec extraction is structural
selection over `c_literal` values in the validated tree -- no
domain-specific interpretation introduces bias. No childspec-specific
differential oracle is introduced.

References:
`~/github/erlang/otp/lib/stdlib/src/supervisor.erl` for the child-spec
contract and field semantics;
`~/github/erlang/otp/lib/compiler/src/cerl.erl` for the cerl node shapes
the extractor is built over.

## Scope

A single crate exposing a pure extractor function and typed output values.

### Public API

```text
/// Extract supervisor child specs from a Core Erlang module.
///
/// Returns `Some(SupervisorChildSpecs)` when the module contains an
/// `init/1` whose return value matches the supervisor shape
/// `{ok, {SupFlags, ChildList}}`. Returns `None` when there is no
/// `init/1` or when its return is not the supervisor shape (e.g. a
/// `gen_server` returning `{ok, State}` -- the shape disambiguates
/// supervisor from other behaviours).
///
/// When `init/1` branches (a `case`/`if`), specs are unioned across
/// all branches that match the supervisor shape; branches that do not
/// match (including compiler-generated failure clauses) are skipped.
/// `completeness` is `Partial` when any branch could not be fully
/// resolved.
pub fn extract_child_specs(module: &rizer_core_erlang::Module)
    -> Option<SupervisorChildSpecs>;

pub struct SupervisorChildSpecs {
    /// Per-child specs, in source order across all matching branches.
    pub children: Vec<ChildSpec>,
    /// Whether all return branches were fully resolved.
    pub completeness: Completeness,
}

pub enum Completeness {
    Complete,
    Partial(&'static str),  // reason: non-literal child list, helper-built spec, ...
}

pub struct ChildSpec {
    pub id: Resolved<Term>,             // child id; any Erlang term
    pub start: Resolved<StartMfa>,
    pub restart: Resolved<RestartType>,
    pub shutdown: Resolved<Shutdown>,
    pub child_type: Resolved<ChildType>,
    pub modules: Resolved<Modules>,
}

pub enum Resolved<T> { Known(T), Unknown }

pub struct StartMfa {
    pub module: Atom,
    pub function: Atom,
    pub arity: usize,
}

pub enum RestartType { Permanent, Transient, Temporary }
pub enum Shutdown { BrutalKill, Timeout(u64), Infinity }
pub enum ChildType { Worker, Supervisor }
pub enum Modules { List(Vec<Atom>), Dynamic }
```

### Map-form OTP defaults

When a map-form child spec omits optional keys, the extractor applies OTP
defaults and returns `Known(default)` rather than `Unknown`. The defaults
match `supervisor.erl`'s documented contract:

| Key | Default |
| --- | ------- |
| `restart` | `permanent` |
| `shutdown` | `5000` (workers), `infinity` (supervisors) |
| `type` | `worker` |
| `modules` | `[start_module]` when start MFA is known, else `Unknown` |

The shutdown default for a supervisor child (`infinity`) is applied when
the `type` key resolves to `Resolved::Known(ChildType::Supervisor)`.
When `type` is absent or `Unknown`, the worker default (5000) is used for
the shutdown fallback.

### Classification rules

- **Map-form.** A `Term::Map` in the `c_literal` value. Keys are
  atom-keyed pairs; non-atom keys produce `Unknown` for the corresponding
  field (not a fabricated value). Missing optional keys take OTP defaults.
  The required `id` and `start` fields produce `Unknown` when absent.
- **Legacy 6-tuple.** A `Term::Tuple` of length 6 in the `c_literal`
  value. Fields are positional: `{Id, {M,F,Args}, Restart, Shutdown,
  Type, Modules}`. All six elements are present by definition.
- **Non-literal child list.** A variable binding whose RHS is a call or
  an unresolved variable (e.g. `ChildSpecs = build_specs()`) produces
  `Completeness::Partial("non-literal child list (helper call or
  variable)")`. The branch still contributes `found_sup_shape = true` so
  the module is identified as a supervisor.
- **Unrecognised child spec shape.** A `c_literal` that is neither a
  6-tuple nor a map produces `Partial("unrecognised child spec shape")`.

### Let-binding resolution

The Erlang compiler wraps literal values in `c_let` bindings:

```text
let <ChildSpecs> = [#{...}]
in  {ok, {SupFlags, ChildSpecs}}
```

The extractor threads a `HashMap<var_name, &Cerl>` environment through
`c_let` nodes and resolves `c_var` references before pattern matching.
Only single-variable `let` bindings are tracked (the common form inside
`init/1`); multi-variable lets are not typical in this context and their
vars are left unresolved (the bound expression becomes `Unknown` when
matched as a child list).

## Out of scope

### Out of domain

- **Runtime-computed child specs.** Child specs built dynamically at
  runtime (e.g. from process-dictionary, ETS, or network calls) are not
  extractable by static analysis. This is not a limitation of the crate;
  it is a fundamental property of static analysis.
- **Helper-function-built specs.** When the child list or a child spec
  is built by a helper function call (`build_specs()`, etc.), the result
  is `Unknown` / `Partial`. Static interprocedural analysis is out of
  domain for this crate; the callgraph points to where to look.
- **Supervisor flags extraction.** The `{SupFlags, ChildList}` tuple's
  first element is not parsed -- only the second element (the child list)
  is extracted. Supervisor strategy/intensity/period live in `SupFlags`
  and are a separate analysis concern. A future `rizer-supflags` crate
  could cover this; the `extract_child_specs` API shape supports it by
  returning `SupervisorChildSpecs` which can be extended with a
  `SupFlags` field when warranted.
- **Source spans.** `rizer-core-erlang::Anno` optionally carries line
  numbers; the extractor drops them. Consumers needing per-spec location
  reach back to the `Module` directly.
- **Diagnostic emission.** This crate produces typed values, not
  findings. Consumers build diagnostics on top using `rizer-diagnostics`.
- **Salsa, async, logging.** ADR 0002 / 0003.

### Deferred (with engineering reason)

- **Live supervisor cross-check.** `supervisor:which_children/1` returns
  the live child list for a running supervisor; comparing it against the
  statically-extracted specs would expose runtime-added children. This
  requires `rizer-supervisor-live` and a cluster connection -- both are
  layer-4/5+ dependencies that would violate the layer rule if taken here.
  The natural shape is a separate consumer that combines
  `rizer-childspec` output with `rizer-supervisor-live` output.
  *Engineering reason:* the harness dep would pull a live-client stack
  into a sans-io analysis crate.
- **Benchmarks.** Extraction is structural selection over a typed tree;
  the dominant cost is `rizer-core-erlang`'s decode, not the extractor
  walk. *Engineering reason:* no consumer has surfaced a performance
  concern at this layer; deferred per ADR 0015 pattern.
- **`simple_one_for_one` max-children detection.** OTP's
  `simple_one_for_one` requires exactly one template child spec; the
  extractor does not enforce this because it is a semantic invariant, not
  a structural one. A future validator crate could check it.
- **Multi-variable let-binding tracking.** `c_let` nodes with multiple
  vars (e.g. `let <A, B> = ... in ...`) are common in binary-match
  patterns but not in typical supervisor `init/1` returns. Multi-var lets
  are not tracked; the bound vars are left unresolved.
  *Engineering reason:* has not appeared in any real supervisor fixture;
  add when a real case surfaces.

## Definition of done for v0.1

- `extract_child_specs` implemented and total (never panics on any typed
  `Module` input).
- Map-form and legacy 6-tuple child spec parsing implemented with OTP
  defaults for map-form optional keys.
- Let-binding resolution for single-var `c_let` wrappers implemented.
- `case` branch iteration with compiler-generated failure-clause skipping
  implemented.
- `Completeness::Partial` produced when any branch yields a non-literal
  child list.
- Real-fixture tests for four supervisor fixture modules:
  `sup_map_form`, `sup_tuple_form`, `sup_simple_one_for_one`,
  `sup_partial`. Fixtures are committed to the core-erlang oracle inputs
  and compiled by `cargo xtask gen-core-erlang-oracle`.
- Non-supervisor modules (arith, funs, map, records) return `None`.
- `SupervisorChildSpecs`, `ChildSpec`, `Resolved<T>`, `Completeness`,
  `StartMfa`, `RestartType`, `Shutdown`, `ChildType`, `Modules` all
  implement `Debug`, `Clone`, `PartialEq`, `Eq`.
- `Completeness` implements `Default` (defaults to `Complete`).
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the per-crate
  at-a-glance row in `docs/design/02-roadmap.md` updated.

## Trust model

Inputs are typed `rizer_core_erlang::Module` values produced by upstream
parsing (real OTP compiler output, decoded via `rizer_core_erlang::from_term`).
The extractor trusts the input to be well-formed. Unexpected cerl shapes
produce `Unknown` or `Partial` rather than panics -- the extractor is
total over the typed tree.

## Performance budget

- Workload: a single supervisor module; `init/1` is typically shallow
  (1-3 levels of `let` wrapping, one `case` with 2-10 clauses). The
  extractor does not walk the full module tree -- it targets only `init/1`.
- Budget: O(depth of `init/1` body + total child-spec count). In
  practice sub-microsecond per module.
- Benchmarks: deferred -- the dominant cost is `rizer-core-erlang`
  decode upstream. *Engineering reason:* no consumer has surfaced a
  performance concern at this layer.

## Test strategy

- **Real fixtures (ADR 0010 inheritance).** Four supervisor `.erl` source
  files are committed to `crates/xtask/oracles/core-erlang/inputs/` and
  compiled by the existing `cargo xtask gen-core-erlang-oracle` command.
  Tests in `tests/realfixture.rs` load the ETF outputs, decode them via
  `rizer_core_erlang::from_term`, and assert per-fixture extraction
  results. Expected values are hand-verified against the `.erl` source.
- **No new oracle.** Per ADR 0010, this crate inherits the
  rizer-core-erlang oracle: the typed `Module` it consumes is already
  validated against OTP's cerl output. Extraction is structural selection
  over a validated input; no childspec-specific differential is needed.
- **Non-supervisor gate.** Four existing non-supervisor fixtures (arith,
  funs, map, records) assert `None` return.
- **OTP-defaults coverage.** Separate assertions confirm that omitted
  map-form fields produce the correct OTP defaults (permanent restart,
  5000ms shutdown for workers, worker type).

## Runtime stance

Sans-io per ADR 0002. Pure data + pure walker. No salsa (ADR 0003).
Std-only plus `rizer-symbols`, `rizer-core-erlang`, and `rizer-etf`.
`#![forbid(unsafe_code)]`. No panics on typed input; the extractor is
total.

## Open questions

1. **Supervisor flags extraction.** `SupFlags` carry `strategy`,
   `intensity`, and `period` which are relevant to HCR-safety and
   cross-module analysis. The current API shape returns only child specs;
   extending `SupervisorChildSpecs` with a `sup_flags: Resolved<SupFlags>`
   field is straightforward and earns its place when a consumer needs it.
2. **Live supervisor cross-check.** Comparing static child specs against
   `supervisor:which_children/1` output would surface runtime-added
   children. The natural home is a consumer that combines
   `rizer-childspec` with `rizer-supervisor-live`. Not in scope here
   (would require a live-client dep at a sans-io layer).
3. **Multi-variable let tracking.** The extractor handles single-var
   `c_let` nodes (the common form in supervisor `init/1`). Multi-var lets
   are left unresolved. If a real supervisor pattern surfaces this, the
   fix is an `env` extension loop over the var list paired with
   destructuring the arg shape.
