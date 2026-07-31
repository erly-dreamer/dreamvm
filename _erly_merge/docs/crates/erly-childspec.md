# erly-childspec

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `erly-symbols`,
`erly-core-erlang`, and `erly-etf`)

## What this crate is

A static extractor of supervisor child specs from Core Erlang modules.
Input is a `erly_core_erlang::Module`; output is a typed
`SupervisorChildSpecs` value carrying per-child `{id, start MFA,
restart, shutdown, type, modules}` as `Resolved<T>` fields.

This is an analysis-tier (layer 5) crate that walks the typed Core
Erlang tree and surfaces supervisor child registrations. `erly-app-resource`
exposes only the `mod_callback` attribute; the actual child specs require
`init/1`-return-shape analysis over Core Erlang. Named callers:
tooling that needs to know which modules are child-spec'd (dead-code
analysis, cross-module dependency analysis, HCR-safety tooling).

Both child-spec forms are supported: the map form
`#{id => ..., start => {M,F,Args}, ...}` and the legacy 6-tuple
`{Id, {M,F,Args}, Restart, Shutdown, Type, Modules}`. Map-form child
specs compile to `c_literal` nodes carrying `Term::Map`; tuple-form
specs compile to `c_literal` nodes carrying `Term::Tuple`. The extractor
reads these via let-binding resolution (the compiler wraps literal values
in `let` bindings) and projects typed fields.

The crate **inherits its differential oracle** from `erly-core-erlang`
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

### Re-exports

```text
pub use erly_core_erlang::Module;
pub use erly_etf::Term;
pub use erly_symbols::Atom;
```

`extract_child_specs` takes a Core Erlang `Module`, `ChildSpec::id` is a
`Term`, and `StartMfa`'s module / function are `Atom`s. Nameable from
this crate's root so a caller needs no direct dependency on the crates
that define them.

### Public API

```text
/// Extract supervisor child specs from a Core Erlang module.
///
/// Returns `Some(SupervisorChildSpecs)` when the module contains an
/// `init/1` whose return value matches the supervisor shape
/// `{ok, {SupFlags, ChildList}}`. Returns `None` when there is no
/// `init/1` or when its return is not the supervisor shape (e.g. a
/// `gen_server` returning `{ok, State}` or a literal `{ok, {A, B}}` where
/// the second element of the inner 2-tuple is not a list -- the shape
/// disambiguates supervisor from other behaviours; see **Classification
/// rules** for the list-shape requirement).
///
/// When `init/1` branches (a `case`/`if`), specs are unioned across
/// all branches that match the supervisor shape; branches that do not
/// match (including compiler-generated failure clauses) are skipped.
/// `completeness` is `Partial` when any branch could not be fully
/// resolved.
pub fn extract_child_specs(module: &erly_core_erlang::Module)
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
    pub significant: Resolved<bool>,    // OTP `significant` flag (auto_shutdown)
}

pub enum Resolved<T> { Known(T), Unknown }

pub struct StartMfa {
    pub module: Atom,
    pub function: Atom,
    pub arity: usize,
}

/// OTP restart type for a child spec's `restart` field.
pub enum RestartType { Permanent, Transient, Temporary }

/// OTP shutdown strategy for a child spec's `shutdown` field.
/// `Timeout(ms)` carries the millisecond timeout; `BrutalKill` and
/// `Infinity` correspond to the OTP atom values.
pub enum Shutdown { BrutalKill, Timeout(u64), Infinity }

/// OTP child process type for a child spec's `type` field.
pub enum ChildType { Worker, Supervisor }

/// OTP callback-module list for a child spec's `modules` field.
/// `List(atoms)` is the explicit module list; `Dynamic` is the OTP
/// `dynamic` atom (used when the callback module is unknown until
/// runtime, e.g. for `gen_event` handlers).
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
| `significant` | `false` (also `false` for the tuple form, which has no slot for the flag and is converted to a map by `supervisor.erl::check_childspec/2`) |

The shutdown default for a supervisor child (`infinity`) is applied when
the `type` key resolves to `Resolved::Known(ChildType::Supervisor)`.
When `type` is absent or `Unknown`, the worker default (5000) is used for
the shutdown fallback.

### Classification rules

- **Supervisor-shape check.** A branch is accepted as a supervisor return
  when its body resolves to `{ok, {SupFlags, ChildList}}` where the
  inner tuple may be a `Cerl::Tuple` node or a `c_literal` carrying the
  folded `Term::Tuple`. The `ChildList` position must be list-shaped: a
  `c_literal` carrying `Term::Nil` or `Term::List`, or a `Cerl::Cons` spine. A statically
  non-list second element (`Term::Tuple`, `Term::Atom`, `Term::Integer`,
  etc. in a `c_literal`; or a `Cerl::Tuple` / `Cerl::Map` at the cerl
  level) is rejected: the branch is NOT counted as a supervisor, and the
  module returns `None` when no other branch matches. This prevents
  gen_server `{ok, {A, B}}` literal states from being mis-identified as
  supervisors. Ambiguous second elements (a variable or call whose runtime
  type cannot be statically determined) are treated conservatively as
  potential supervisors: `found_sup_shape = true`, completeness `Partial`.
- **Map-form.** A `Term::Map` in the `c_literal` value. Only atom-keyed
  pairs are observed: non-atom keys are silently ignored, and the
  corresponding field receives the OTP default for that key (matching
  OTP `supervisor:check_childspec/2`, which composes the input map onto
  the default child spec via `maps:merge(?default_child_spec, ChildSpec)`
  -- non-atom keys ride along but do not override a default). For the
  required `id` and `start` keys (which have no OTP default), an absent
  key produces `Unknown`. Missing optional keys take OTP defaults.
  A `Cerl::Map` node (partially-literal map) is also handled: literal
  values yield `Known`, non-literal values yield `Unknown` (not the OTP
  default), reflecting that the pair was present but unresolvable. Keys
  in a `Cerl::Map` are accepted only when they are a literal atom; pairs
  with non-literal-atom keys are silently ignored (same default-fallback
  behaviour as the fully-literal map path).
- **Legacy 6-tuple.** A `Term::Tuple` of length 6 in the `c_literal`
  value. Fields are positional: `{Id, {M,F,Args}, Restart, Shutdown,
  Type, Modules}`. All six elements are present by definition. A
  `Cerl::Tuple` of length 6 (partially-literal) is also handled: each
  literal element yields `Known`, non-literal yields `Unknown`.
- **Non-literal child list.** A variable binding whose RHS is a call or
  an unresolved variable (e.g. `ChildSpecs = build_specs()`) produces
  `Completeness::Partial("non-literal child list (helper call or
  variable)")`. The branch still contributes `found_sup_shape = true` so
  the module is identified as a supervisor.
- **Mixed-literal Cons-spine child list.** When the OTP compiler cannot
  fold the child list to a single `c_literal` (because at least one
  element is non-literal), it emits a `Cerl::Cons` spine. The extractor
  walks the spine: each head that is a literal map, literal 6-tuple,
  `Cerl::Map`, or `Cerl::Tuple(6)` is extracted as a `ChildSpec`; a
  non-extractable head (variable, call, other) marks
  `Completeness::Partial` and is skipped, but sibling elements continue
  to be processed. A 3-child list with 2 literal + 1 dynamic yields
  2 `ChildSpec` entries + `Partial`.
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
Both single-variable `let` bindings (the common form inside `init/1`)
and multi-variable lets (`let <A, B> = <e1, e2> in ...`, where the
compiler emits the arg as a `c_values` node) are tracked: each
`var[i]` is bound to the matching `element[i]` for the body's scope
and restored on exit. The multi-var arm is guarded on an exact arity
match between the var list and the `c_values` element count and
requires every var to be a `c_var`; a mismatched or non-`c_values`
arg installs no bindings, leaving the vars unresolved (the bound
expression becomes `Unknown` when matched as a child list) rather
than fabricating a binding for a shape the walker does not understand.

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
  is extracted. `SupFlags` carry `strategy`, `intensity`, `period`, and
  `auto_shutdown`: supervisor-level restart config, a separate analysis
  concern from child-spec extraction. The two share an `init/1` return
  shape but answer different questions (restart topology vs. which
  children are wired up); this crate's domain is the child list.
- **`simple_one_for_one` max-children validation.** OTP's
  `simple_one_for_one` strategy requires exactly one template child spec.
  Enforcing that invariant is a semantic check on the supervisor restart
  strategy, not a structural property the extractor reads. Validation of
  supervisor invariants is a different concern from structural child-spec
  extraction.
- **Source spans.** `erly-core-erlang::Anno` optionally carries line
  numbers; the extractor drops them. Callers needing per-spec location
  reach back to the `Module` directly.
- **Diagnostic emission.** This crate produces typed values, not
  findings. Callers build diagnostics on top of the typed surface.
- **Salsa, async, logging.** ADR 0002 / 0003.

### Deferred (with engineering reason)

- **Blocking supervisor cross-check.** `supervisor:which_children/1` returns
  the live child list for a running supervisor; comparing it against the
  statically-extracted specs would expose runtime-added children. This
  requires `erly-supervisor-blocking` and a cluster connection -- both are
  layer-4/5+ dependencies that would violate the layer rule if taken here.
  The natural shape is a separate caller that combines
  `erly-childspec` output with `erly-supervisor-blocking` output.
  *Engineering reason:* the harness dep would pull a blocking-client stack
  into a sans-io analysis crate.

## Definition of done for v0.1

- `extract_child_specs` implemented and total (never panics on any typed
  `Module` input).
- Map-form and legacy 6-tuple child spec parsing implemented with OTP
  defaults for map-form optional keys.
- Let-binding resolution for single-var and multi-var `c_let` wrappers
  implemented (multi-var guarded on a `c_values` arity match).
- `case` branch iteration with compiler-generated failure-clause skipping
  implemented.
- `Completeness::Partial` produced when any branch yields a non-literal
  child list or any element in a Cons-spine list is non-extractable.
- Cons-spine child list walking: literal siblings extracted, dynamic
  elements mark Partial but do not suppress sibling extraction.
- Supervisor-shape check tightened: inner 2-tuple's second element must
  be list-shaped (literal Nil/List or Cons) or ambiguous (call/var);
  statically non-list literals (`c_literal` with non-list term, or cerl
  `Tuple`/`Map` node) reject the branch and prevent false supervisor IDs.
- Real-fixture tests covering both supervisor and non-supervisor
  modules in `crates/xtask/oracles/core-erlang/`. Supervisor fixtures
  exercise map-form, legacy 6-tuple, simple_one_for_one, partial
  branches, supervisor-typed children (for the `infinity` shutdown
  default), mixed-literal-dynamic Cons-spine lists, the `significant`
  flag, and seq-wrapped bodies. Non-supervisor fixtures (`apply_refs`,
  `arith`, `binary`, `case_expr`, `funs`, `map`, `receive_block`,
  `records`, `try_catch`) plus the `gen_server_tuple_state` shape-check
  fixture assert `None`. Fixtures are committed to the core-erlang oracle
  inputs and compiled by `cargo xtask gen-core-erlang-oracle`.
- `SupervisorChildSpecs`, `ChildSpec` (with the `significant` field),
  `Resolved<T>`, `Completeness`,
  `StartMfa`, `RestartType`, `Shutdown`, `ChildType`, `Modules` all
  implement `Debug`, `Clone`, `PartialEq`, `Eq`.
- `Completeness` implements `Default` (defaults to `Complete`).
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the per-crate
  at-a-glance row in `docs/design/02-roadmap.md` updated.

## Trust model

Inputs are typed `erly_core_erlang::Module` values produced by upstream
parsing (real OTP compiler output, decoded via `erly_core_erlang::from_term`).
The extractor trusts the input to be well-formed. Unexpected cerl shapes
produce `Unknown` or `Partial` rather than panics -- the extractor is
total over the typed tree.

## Performance budget

- Workload: a single supervisor module; `init/1` is typically shallow
  (1-3 levels of `let` wrapping, one `case` with 2-10 clauses). The
  extractor does not walk the full module tree -- it targets only `init/1`.
- Budget: O(depth of `init/1` body + total child-spec count). The
  let-binding environment is updated in place with push/restore
  semantics, so nested `let` chains do not clone the accumulated
  environment at each level. In practice sub-microsecond per module.
- Benchmarks: not earned (cold path). Extraction is one-shot per module
  and structural; the dominant cost is `erly-core-erlang` decode upstream,
  not the walker.

## Test strategy

- **Real fixtures (ADR 0010 inheritance).** Supervisor and non-supervisor
  `.erl` source files are committed to
  `crates/xtask/oracles/core-erlang/inputs/` and compiled by the existing
  `cargo xtask gen-core-erlang-oracle` command. Tests in
  `tests/realfixture.rs` load the ETF outputs, decode them via
  `erly_core_erlang::from_term`, and assert per-fixture extraction
  results. Expected values are hand-verified against the `.erl` source.
  Supervisor fixtures (each named `sup_*`) cover:
  - `sup_map_form`: map-form specs with all fields explicit.
  - `sup_tuple_form`: legacy 6-tuple specs with two children.
  - `sup_simple_one_for_one`: simple_one_for_one with `modules => dynamic`.
  - `sup_partial`: one literal branch + one helper-built branch (Partial).
  - `sup_supervisor_child`: child with `type => supervisor`, shutdown omitted
    (tests the `infinity` default); sibling child with type omitted (tests
    the `5000` default).
  - `sup_mixed_literal_dynamic`: 2 literal children + 1 dynamic (variable)
    element in a Cons-spine list; tests that literal siblings are extracted
    with Partial completeness.
  - `sup_significant`: three children covering `significant => true`,
    `significant => false`, and the OTP-default-`false` absent case.
  - `sup_seq_body`: supervisor `init/1` with a side-effect expression
    before the return; tests the `c_seq` recursion arm.
  - `gen_server_tuple_state`: gen_server returning `{ok, {state_a, 0}}`
    (literal 2-tuple state); asserts `None` (the inner-tuple list-shape
    check rejects the non-list second element).
  Non-supervisor fixtures (`apply_refs`, `arith`, `binary`, `case_expr`,
  `funs`, `map`, `receive_block`, `records`, `try_catch`) assert `None`.
- **Inline unit tests** (`src/extract.rs`): `Shutdown` type
  boundary conditions (small integer, positive integer, negative integer
  rejection, BigInt fitting u64, BigInt overflow rejection, negative BigInt
  rejection); env-resolving regression tests for partial map and tuple
  specs, let-binding restoration across sibling clauses, and nested
  shadowed-let restoration; multi-var `c_let` binding resolution (both
  bound vars load-bearing) and its arity-mismatch safe fallback; empty
  child-list and unrecognised
  child-spec-shape branches; and focused helper tests for match-fail
  detection, list-shape detection, term-list spine counting, and
  `modules` field extraction. These exercise OTP's `infinity` /
  `brutal_kill` / millisecond u64 range including BigInt boundary paths
  that the real-fixture corpus does not reach (OTP source files use named
  timeout constants, not boundary integers).
- **No new oracle.** Per ADR 0010, this crate inherits the
  erly-core-erlang oracle: the typed `Module` it consumes is already
  validated against OTP's cerl output. Extraction is structural selection
  over a validated input; no childspec-specific differential is needed.
- **Non-supervisor gate.** The general non-supervisor fixtures
  (`apply_refs`, `arith`, `binary`, `case_expr`, `funs`, `map`,
  `receive_block`, `records`, `try_catch`) plus `gen_server_tuple_state`
  assert `None` return.
- **OTP-defaults coverage.** Separate assertions confirm that omitted
  map-form fields produce the correct OTP defaults (permanent restart,
  5000ms shutdown for workers, infinity for supervisor-type children,
  worker type).

## Runtime stance

Sans-io per ADR 0002. Pure data + pure walker. No salsa (ADR 0003).
Std-only plus `erly-symbols`, `erly-core-erlang`, and `erly-etf`.
`#![forbid(unsafe_code)]`. No panics on typed input; the extractor is
total.

## Open questions

1. **Supervisor flags boundary.** `SupFlags` carry `strategy`,
   `intensity`, `period`, and `auto_shutdown`, relevant to HCR-safety
   and cross-module analysis. They share the `init/1` return shape with
   the child list but answer a different question (restart topology vs.
   which children are wired up). The current cut treats `SupFlags` as out
   of domain; revisiting the boundary is reasonable if the child-spec
   audience also wants the restart topology in the same typed value.
2. **Live supervisor cross-check.** Comparing static child specs against
   `supervisor:which_children/1` output would surface runtime-added
   children. The natural home is a caller that combines
   `erly-childspec` with `erly-supervisor-blocking`. Not in scope here
   (would require a blocking-client dep at a sans-io layer).
