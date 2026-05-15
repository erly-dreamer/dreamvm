# rizer-erl-rewrite

Status: anticipated
Release: v0.1
Layer: 3 (see xtask layer map; depends on `rizer-symbols`, `rizer-etf`,
`rizer-erl-ast`)

## What this crate is

The Erlang abstract-format AST rewriter framework. It takes a
`rizer_erl_ast::Module` value and produces a new `Module` shaped by
a sequence of passes -- desugarings, renumberings, instrumentations,
and the inverse-uninstrumentation of each. Reference precedents in
OTP source: `lib/compiler/src/erl_expand_records.erl` for the
boolean-op desugar pattern and `lib/tools/src/cover.erl` for the
counter-bump instrumentation shape.

This crate is the AST-transformation leg of the toolbox. It sits
downstream of `rizer-erl-ast` (which produces the typed `Module`
from a `Dbgi` `abstract_code` term) and upstream of consumers that
either re-emit modified source for re-compilation or feed the
rewritten `Module` back through OTP's `compile:forms/2`. The
canonical use case is branch-coverage instrumentation on BEAM via
the form-patch path: when JIT-level coverage is not enough, the
caller desugars `andalso` / `orelse` into `case`, renumbers nodes
with synthetic per-branch line IDs, and instruments each branch
arm with a counter-bump call. Other consumers reach for the same
passes for selective tracing / profiling, mutation testing (small
faults injected as AST edits), and Elixir line-coverage
normalisation (Elixir's compiler emits forms that confuse OTP's
native cover; pre-processing through this crate normalises them).
Per ADR 0001 the crate sits at layer 3 alongside other AST
consumers; per ADR 0009 same-layer DAGs are allowed; per ADR 0002
it is sans-io. Passes are pure functions over `Module` values --
no mutation of the input, no I/O.

## Scope

A `Pass` trait, four concrete passes, a `run_passes` runner, a
`BranchMap` side-output for the renumber pass, and a typed
`RewriteError` enum. Surface shaped to mirror the OTP compile-pass
idiom so each pass is a self-contained `Module -> Module`
transformation.

### Entry points

- `pub fn run_passes(module: Module, passes: &[&dyn Pass]) ->
  Result<Module, RewriteError>` -- runs the passes in sequence,
  threading the `Module` through. The runner is the canonical
  composition primitive; passes do not see each other and do not
  share state.
- `pub trait Pass { fn name(&self) -> &'static str; fn run(&self,
  module: Module) -> Result<Module, RewriteError>; }` -- the
  consumer-extensible pass surface. A consumer implementing a
  custom pass (e.g., a mutation-testing fault injector) writes
  one of these without forking the crate.

### `DesugarBooleanOps` pass

Rewrites `A andalso B` and `A orelse B` to `case` expressions
following the pattern in `lib/compiler/src/erl_expand_records.erl`:

```text
A andalso B  =>  case A of
                     true  -> B;
                     false -> false;
                     X     -> erlang:error({badarg, X})
                 end

A orelse B   =>  case A of
                     true  -> true;
                     false -> B;
                     X     -> erlang:error({badarg, X})
                 end
```

The third clause is load-bearing: Erlang's `andalso` / `orelse`
demand boolean operands and raise `{badarg, X}` on anything else.
A two-clause rewrite (`true`/`false` only) would change the
program's behaviour on non-boolean inputs from a runtime error
into "evaluate the left, return the right if truthy" -- a
semantic regression. The third clause preserves the contract.

```text
pub struct DesugarBooleanOps {
    pub error_on_non_boolean: bool,    // default true
}

impl Pass for DesugarBooleanOps { ... }
```

Setting `error_on_non_boolean = false` produces the two-clause
rewrite. It is a deliberate footgun for consumers that have
already proven (via type analysis) the operands are boolean and
want to elide the third arm; the default matches OTP semantics.

The pass walks every `Expr` position. Annotations on the
generated `case` and clauses inherit from the original `andalso`
/ `orelse` annotation; the synthesised `Var` (`X` above) gets a
fresh name to avoid shadowing. Nested `andalso` / `orelse` are
handled by recursing into the rewritten operands.

### `RenumberForBranches` pass

Assigns synthetic line numbers to AST nodes so each branch arm
has a stable, unique identifier downstream consumers (coverage,
tracing) can key on. Original line numbers are preserved on
non-mutated nodes; synthetic nodes get fresh line IDs in a
configurable range.

```text
pub struct RenumberForBranches {
    pub strategy: RenumberStrategy,
}

pub enum RenumberStrategy {
    /// `synthetic = original * multiplier + N`, where N is the
    /// per-line increment for synthetic nodes attached to that
    /// source line. Default `multiplier = 1000` keeps the
    /// original line readable in the high digits.
    SubLine { multiplier: u32 },
    /// Allocate from a fresh monotonic counter starting at
    /// `start_at`. Used when original line context is not
    /// needed downstream.
    Fresh { start_at: u32 },
}

impl Pass for RenumberForBranches { ... }
```

Output is the rewritten `Module` plus a `BranchMap` describing
the synthetic-to-source mapping. The `BranchMap` is returned via
a separate accessor on the pass (see below) because attaching it
to the `Module` would widen `rizer-erl-ast`'s shape; consumers
that want the map call `RenumberForBranches::run_and_map(module)`
instead of the trait method.

```text
pub struct BranchMap {
    pub entries: Vec<BranchEntry>,
}

pub struct BranchEntry {
    pub synthetic_line: u32,
    pub original_line: u32,
    pub label: BranchLabel,
    pub function: FunctionRef,
}

pub enum BranchLabel {
    /// `case`/`if`/function-clause N of M
    Clause { index: u32, total: u32 },
    /// `A andalso B` true arm (B path).
    AndalsoTrue,
    /// `A andalso B` false arm (short-circuit).
    AndalsoFalse,
    /// `A orelse B` true arm (short-circuit).
    OrelseTrue,
    /// `A orelse B` false arm (B path).
    OrelseFalse,
    /// `;`-separated guard sequence arm.
    GuardArm { index: u32 },
}

pub struct FunctionRef {
    pub module: Atom,
    pub function: Atom,
    pub arity: u32,
}
```

The `Andalso*` / `Orelse*` labels remain useful when consumers
run the desugar pass *after* renumber, or when the renumber pass
is used standalone (e.g., to identify boolean-op short-circuits
without expanding them). The typical pipeline runs desugar first
so the renumber pass sees `case` clauses; in that pipeline the
boolean-op labels are not produced and `Clause` carries the load.

### `Instrument` pass

Inserts counter-bump calls at chosen sites in the AST.

```text
pub struct Instrument {
    pub bump_call: BumpCall,
    pub sites: Vec<InstrumentSite>,
}

pub struct BumpCall {
    pub module: Atom,                  // e.g. atom("cover")
    pub function: Atom,                // e.g. atom("bump")
    pub args_template: BumpArgsTemplate,
}

pub enum BumpArgsTemplate {
    /// `[Module, Function, Arity, Clause, Line]` per cover.erl.
    CoverStyle,
    /// Caller-supplied arg-list builder.
    Custom(Arc<dyn Fn(&InstrumentContext) -> Vec<Expr>
        + Send + Sync>),
}

pub struct InstrumentContext {
    pub module: Atom,
    pub function: Atom,
    pub arity: u32,
    pub clause_index: u32,
    pub line: u32,
}

pub enum InstrumentSite {
    /// Instrument every function clause body (start of clause).
    EveryClauseBody,
    /// Instrument every branch arm (`case` / `if` clause).
    EveryBranch,
    /// Instrument only the listed functions.
    Functions { refs: Vec<FunctionRef> },
    /// Instrument specific clauses by `(function, clause-index)`.
    SpecificClauses { entries: Vec<(FunctionRef, u32)> },
}

impl Pass for Instrument { ... }
```

The pass inserts a `Call` expression at the start of each
selected site's body, returning the original body's value
unchanged. The bump call's return value is discarded -- the
counter write is the side effect; the surrounding expression's
result is the original body's last expression. The shape mirrors
`lib/tools/src/cover.erl`'s `merge_clauses` / `insert_clauses`
family.

`Arc<dyn Fn>` (not `Box<dyn Fn>`) carries the custom args builder
so the `Instrument` struct stays `Send + Sync + Clone`. Closure
state is the caller's; the crate makes no assumptions about it
beyond `Send + Sync`.

Guard positions are skipped at v0.1 -- BIFs allowed in guards are
restricted to a small set (`erl_internal:guard_bif/2` and the
type-test guards) and an arbitrary `M:F` call would be illegal
there. Per-guard instrumentation is an open question (see below).

### `Uninstrument` pass

Removes counter-bump calls inserted by `Instrument`. Identification
is structural: the pass walks the AST and removes any `Call`
expression whose callee is the remote `M:F` matching the configured
atoms.

```text
pub struct Uninstrument {
    pub bump_call_module: Atom,
    pub bump_call_function: Atom,
}

impl Pass for Uninstrument { ... }
```

The pass is reversible against `Instrument` for any module that
contained no calls to the configured `M:F` before instrumentation.
If the original source called the configured `M:F` legitimately,
those calls are removed too -- consumers that care choose a
bump-call name unlikely to collide. The shape is intentional: the
pass has no state, no annotation, no marker; the discriminator is
the callee atoms.

### `RewriteError`

```text
pub enum RewriteError {
    /// The AST violated an invariant the pass assumed (e.g.,
    /// `RenumberForBranches` saw a malformed clause shape).
    /// Fatal; reaching here means an earlier pass produced a
    /// malformed `Module`.
    InvariantViolation { pass: &'static str, reason: String },
    /// The pass encountered a construct it does not support at
    /// v0.1 (e.g., a comprehension qualifier kind the renumber
    /// pass has not yet been taught).
    UnsupportedConstruct {
        pass: &'static str,
        anno: Anno,
        kind: &'static str,
    },
    /// The pass could not pick a target site unambiguously
    /// (e.g., `SpecificClauses` referenced a clause index that
    /// is out of range for the named function).
    AmbiguousSite {
        pass: &'static str,
        anno: Anno,
        reason: String,
    },
}
```

No `panic!` on user input; no `unwrap` outside tests. The pass
trait's `Result` shape lets a downstream pass surface "we cannot
proceed because the prior pass's output is malformed" without
collapsing to an opaque error.

## Out of scope

### Out of domain

Permanent, principled scope cuts. These define what kind of crate
this is; a future release of this crate does not pick them up.

- **Source-level parsing.** Input is a `rizer_erl_ast::Module`,
  not source text. `rizer-erl-ast` is the parse-side crate;
  `rizer-source` (phase 8) is the source-text-side crate.
- **Pretty-printing / re-emitting source.** `rizer-erl-ast` owns
  the structural pretty-printer; consumers call
  `rizer_erl_ast::print_module` on this crate's output.
- **Compiling to `.beam`.** Operators / consumers feed our
  output through OTP's `compile:forms/2`; this crate does not
  shell out, does not invoke a compiler, does not produce
  bytecode.
- **Running the instrumented code.** Live execution (loading
  the recompiled module into a node, collecting counters,
  reporting) is a different layer. `rizer-cover-live` and
  similar live crates own that surface; this crate produces the
  rewritten AST and stops.
- **Coverage data collection or analysis.** A future
  `rizer-cover` crate owns the collection / aggregation
  surface; this crate emits the AST shape that lets `rizer-cover`
  do its job. Layer separation is deliberate.
- **Macro expansion / preprocessor-aware passes.** `?MODULE`,
  `?FUNCTION_NAME`, `-include`, `-define`, `-ifdef`. All resolved
  by OTP's `epp` upstream of Dbgi; the AST we see is
  post-preprocessor by construction. Pre-preprocessor passes
  live in source-tree territory.
- **DoS hardening.** Per stewardship trust model, the input AST
  comes from the user's own toolchain via `rizer-erl-ast`. We
  bound recursion at pass time to prevent stack overflow on
  pathological input; we do not harden against attacker-tuned
  ASTs.
- **Salsa, async, logging.** Sans-io per ADRs 0002 / 0003. A
  `rizer-erl-rewrite-salsa` adapter crate has clear shape and
  purpose; it ships when its scope doc is nailed down, not on
  consumer demand. This crate stays sans-io and
  `Send + Sync + 'static`.

### Deferred (with engineering reason)

In-domain functionality a reasonable tool builder would expect,
deferred for a concrete engineering reason.

- **Type-aware transformations.** Refining `-spec`s after
  desugar, narrowing return types after dead-arm elimination,
  threading spec information through `Instrument` to type the
  bump-call args. Engineering reason: requires `rizer-spec`
  integration (phase 6) which is not yet in the workspace.
  Lands when `rizer-spec` is available and a consumer surfaces
  the need.
- **Variable renaming / scope-aware transforms.** Alpha-renaming
  to avoid shadowing, hoisting case scrutinees into let-bindings,
  any pass that needs a symbol table. Engineering reason: the
  scope-tracking infrastructure (binder analysis, free-variable
  computation) is not yet present in `rizer-erl-ast`. The
  `DesugarBooleanOps` synthesised `X` is fresh by construction
  (a counter local to the pass invocation), which is sufficient
  for the v0.1 surface; broader scope-aware passes wait for the
  infrastructure to land.
- **Multi-module passes.** Cross-module transformations
  (renaming a callsite when its callee is renamed, threading
  type info across modules). Engineering reason: requires a
  cross-module index and a different `Pass` shape (`Module ->
  Module` becomes `&[Module] -> Result<Vec<Module>, _>`). The
  per-module shape is the right v0.1 default; the multi-module
  surface lands when a consumer surfaces the need.
- **Explicit "synthetic Anno" flag.** A `generated: bool` on
  every annotation (separate from the existing
  `Anno::generated` for compiler-generated forms) so consumers
  walking the rewritten AST can distinguish original from
  synthetic nodes without consulting the `BranchMap`.
  Engineering reason: would widen `rizer_erl_ast::Anno` for one
  consumer's benefit; the synthetic line-number signal (when
  using `SubLine` strategy) plus the `BranchMap` carry the
  distinction adequately today. Lands when a consumer needs to
  walk-and-distinguish without the `BranchMap` available.
- **Fluent builder API for `Instrument`.** A
  `Instrument::builder().every_clause().at_lines(...).build()`
  shape. Engineering reason: the explicit-struct API works
  today; a builder earns its place when a consumer uses the
  crate enough to surface ergonomic friction. Costume risk
  otherwise.

## Definition of done for v0.1

- `Pass` trait, `run_passes` runner, and the four concrete passes
  (`DesugarBooleanOps`, `RenumberForBranches`, `Instrument`,
  `Uninstrument`) implemented per the surface above. No `panic!`
  on user input; no `unwrap` outside tests.
- `BranchMap` produced by `RenumberForBranches::run_and_map` and
  exposed for downstream consumption. Every `BranchLabel` variant
  exercised by at least one unit test.
- `RewriteError` variants each exercised by at least one
  parse-failure unit test (hand-constructed bad-shape AST in,
  expected error variant out).
- Real-OTP differential test at
  `crates/rizer-erl-rewrite/tests/realfixture.rs`: 3-5
  representative Erlang modules covering boolean ops, nested
  `case` / `if`, multi-clause functions with guards, and a
  comprehension shape. For each module: run desugar, run
  renumber, run instrument with a no-op bump call
  (`erlang:'+'(0, 0)` or equivalent so the call exists but has
  no observable effect beyond return-value-discard), compile
  original and rewritten via OTP through
  `rizer-otp-harness::OtpFixture`, execute both with the same
  inputs, assert observed return values match. Confirms
  semantic preservation against real OTP.
- Fixture-based parse-success tests at
  `crates/rizer-erl-rewrite/tests/fixtures/`: committed sample
  modules exercising each construct (case, if, andalso, orelse,
  guards, list comprehensions). The fixtures are
  Dbgi-extracted from BEAMs compiled on the pinned toolchain
  (`mise.toml`), not hand-written ETF.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `rizer-symbols`, `rizer-etf`, `rizer-erl-ast`).
  All five gates green: `cargo build --workspace`, `cargo clippy
  --workspace --all-targets -- -D warnings`, `cargo test
  --workspace`, `cargo fmt --check --all`, `cargo xtask
  check-layers`.
- Public API has no `unsafe`, no panics on user input, and no
  `unwrap` in non-test code.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  Per-crate at-a-glance row in `02-roadmap.md` updated.

## Performance budget

- Workload: per-module rewrite over the same module-size range
  `rizer-erl-ast` covers (tens of forms for a small utility, a
  few thousand forms for a heavy stdlib module). A pass walks
  the `Module` once and allocates fresh compound shapes for the
  parts it rewrites; non-rewritten subtrees pass through.
- Budget (workload-described, not yet measured):
  - `DesugarBooleanOps` on a small module: O(microseconds).
    Walk + allocate per-`andalso` / `orelse` site.
  - `RenumberForBranches` on a small module: O(microseconds).
    Walk + per-synthetic-node allocation of the `BranchEntry`.
  - `Instrument` on a small module: O(microseconds). Walk +
    per-site `Call` allocation.
  - `Uninstrument` on a small module: O(microseconds). Walk +
    structural-match per `Call`.
  - Large stdlib-shaped module (~2000 forms): milliseconds
    per pass, linear in form count.
  - Allocation: bounded by rewrite count. Pass-through nodes
    move; rewritten nodes allocate fresh `Vec`s for compound
    shapes.
- Benchmarks: deferred-with-trigger per ADR 0015. The bullet
  shapes above describe what the budget *will* assert against
  once `crates/rizer-erl-rewrite/benches/rewrite.rs` lands. The
  trigger is the first consumer surfacing a workload that the
  budget needs to be defended against.

## Test strategy

- **Unit tests.** Per pass, hand-construct input `Module`
  values, run the pass, assert the structural shape of the
  output. Per-`RewriteError` variant: hand-construct an input
  the pass cannot handle, assert the specific error variant.
- **Property tests.** `tests/property.rs`. Per-pass invariants:
  `DesugarBooleanOps` is idempotent (a second invocation
  rewrites nothing because no `andalso` / `orelse` remains);
  `RenumberForBranches` preserves the set of original line
  numbers in `BranchEntry::original_line`; `Instrument` +
  `Uninstrument` round-trip to the original `Module` (when the
  original contained no calls to the configured bump-call
  `M:F`). The proptest generators produce small well-formed
  `Module` values via `rizer-erl-ast`'s public constructors.
- **Real-OTP differential tests.** `#[ignore]` by default
  (require an OTP toolchain via `rizer-otp-harness`). For each
  of the 3-5 representative modules in the v0.1 DoD: compile
  original, compile rewritten (after each pass and after the
  full pipeline), execute via `OtpFixture`, assert observed
  outputs match. The bump call in `Instrument` is configured
  to a no-op (`erlang:'+'(0, 0)`) so the equivalence check is
  meaningful -- a real bump call would have observable side
  effects.
- **Fixture-based tests.** Committed sample Erlang modules under
  `tests/fixtures/` (`bool_ops.erl`, `case_if.erl`,
  `guards.erl`, `comprehensions.erl`) each compiled on the
  pinned toolchain, Dbgi extracted, the resulting `Module` fed
  through each pass and the structural output asserted against
  a hand-written expected shape.

## Trust model

Pure transformations on a user-supplied AST. No I/O. Malformed
AST input (an `Expr` shape the pass does not recognise, a
`SpecificClauses` reference to a non-existent function) surfaces
as a typed `RewriteError`, not a panic. The trust boundary is
the same as `rizer-erl-ast`: the AST is assumed to have been
parsed from the user's own toolchain via the format-crate
pipeline (`rizer-beam-format::DebugInfo` -> `rizer-erl-ast::
parse_forms`); attacker-tuned ASTs are not in the threat model.

## Runtime stance

Sans-io. Pure data + transformations. `Send + Sync + 'static`
`Pass` implementations and `Module` outputs. Std-only at the
public surface plus `rizer-symbols`, `rizer-etf`, and
`rizer-erl-ast`. No async, no salsa, no logging. The
`BumpArgsTemplate::Custom` closure is `Arc<dyn Fn(...) + Send +
Sync>` so the `Instrument` struct stays `Send + Sync + Clone`;
consumers that need exotic closure state pay the `Arc` cost
once at construction.

## Open questions

The entries below are deferred with concrete engineering reasons.
Items resolved after v0.1 shipped are recorded in Definition of
done rather than removed silently.

1. **Guard-position instrumentation.** v0.1 skips guards because
   an arbitrary `M:F` call is illegal there (only the BIF set
   `erl_internal:guard_bif/2` plus type tests are allowed).
   Per-guard branch coverage would need either a guard-safe
   counter mechanism (process-dictionary write via an allowed
   BIF, ETS write through an allowed BIF wrapper) or a rewrite
   that hoists the guard expression into a `case` so the bump
   call lands in expression position. Engineering reason for
   deferral: the design space interacts with the runtime
   counter mechanism the consumer chooses (`counters` module,
   ETS, process dictionary); designing without that input is
   premature. Triggers when a consumer requests per-guard
   tracking with a specific counter mechanism in mind.
2. **Fluent builder API for `Instrument`.** A
   `Instrument::builder()...build()` shape. Engineering reason:
   the explicit-struct API is honest about every knob;
   ergonomic friction has not yet been surfaced by a consumer.
   Triggers when one is.
3. **Multi-module passes.** Cross-module transformations
   (renaming a callsite when its callee is renamed, cross-module
   inlining for instrumentation). Engineering reason: requires a
   different `Pass` shape (`&[Module] -> Result<Vec<Module>,
   _>`) and a cross-module index. The per-module shape is the
   right v0.1 default. Triggers when a consumer surfaces the
   need.
4. **Explicit "synthetic Anno" flag.** A separate boolean (or
   richer enum) on `Anno` distinguishing original from
   synthetic nodes without consulting the `BranchMap`.
   Engineering reason: would widen `rizer_erl_ast::Anno` for one
   consumer's benefit; the synthetic-line-number signal plus
   the `BranchMap` carry the distinction adequately today.
   Triggers when a consumer needs to walk-and-distinguish
   without the `BranchMap`.
5. **Performance benchmark suite.** The performance-budget
   bullets are workload-described, not measured. Engineering
   reason: the Criterion benches are not yet authored; the
   perf-budget number would be guessed without a real consumer
   workload. Lands alongside a representative-fixture
   commitment when a consumer surfaces a workload the budget
   needs to be defended against. Deferred-with-trigger per
   ADR 0015.
6. **Constant-folding desugar simplifications.** When
   `DesugarBooleanOps` sees `true andalso B` or `false orelse
   B`, the desugar emits the full three-arm `case` even though
   the result is statically `B` (or `false` / `true`).
   Engineering reason: constant-folding is a separate concern
   from desugaring, and folding inside a desugar pass would
   blur the pass boundary. Lands as a separate `ConstantFold`
   pass when a consumer surfaces the need; ordering would be
   "desugar then fold" so the fold pass sees uniform `case`
   shape.

## Notes on design choices

Three load-bearing decisions, surfaced briefly because the
alternatives are tempting:

- **Pure functions, immutable input.** Classic compiler-pass
  shape: each pass takes `Module` by value and returns a new
  `Module`. Mutable in-place rewrite would save allocations
  but conflate "this pass produced new shape" with "this pass
  edited shared state in a way the next pass depends on";
  the cost of that conflation in a multi-pass pipeline is
  expensive bugs. Allocation cost is bounded by rewrite count;
  pass-through subtrees move.
- **`Pass` trait, not a sealed enum.** A sealed enum
  (`Pass::Desugar(_)`, `Pass::Renumber(_)`, ...) would let the
  compiler check exhaustiveness when matching, but it forbids
  consumer-defined passes. The point of the framework is that
  a mutation-testing consumer or a profiling consumer can drop
  in its own pass without forking the crate; the trait is the
  consumer-extensibility seam.
- **`BranchMap` as a separate output, not embedded in the
  `Module`.** Embedding the map in the `Module`'s `Anno`
  would widen `rizer-erl-ast` for one consumer's benefit; a
  separate value lets the renumber pass be opt-in
  (`run_and_map` instead of `run`) and lets downstream
  consumers compose the map with the eventual bytecode (e.g.,
  for cover-style "this counter index maps to this source
  location" reporting) without re-walking the AST.
- **`DesugarBooleanOps` defaults to OTP semantics.** The
  three-clause rewrite (with the `erlang:error({badarg, X})`
  arm) is the default. A consumer that wants the two-clause
  rewrite must opt in via `error_on_non_boolean = false` and
  accept that the rewritten module diverges from Erlang
  semantics on non-boolean inputs. Defaulting to "preserve
  semantics" is the safer baseline.

## Notes on shape

The public API is designed against OTP's compile-pass and
cover-instrumentation idioms as references:
`lib/compiler/src/erl_expand_records.erl` for the boolean-op
desugar pattern (specifically the three-clause `case` rewrite
that preserves `badarg` semantics) and `lib/tools/src/cover.erl`
for the counter-bump instrumentation shape
(`merge_clauses` / `insert_clauses` for the per-clause-body
insertion site, the `[Module, Function, Arity, Clause, Line]`
argument tuple as the `CoverStyle` template). The typed `Pass`
trait, `BranchMap`, `BumpArgsTemplate`, and `RewriteError`
enums are this crate's choices. The Elixir line-coverage
workaround (preprocessing through this crate to normalise
`:elixir_erl`-emitted forms that confuse OTP's native cover) is
a known consumer shape but not a v0.1 forcing function -- the
desugar / renumber / instrument primitives are sufficient
building blocks for that workaround when a consumer earns it.
