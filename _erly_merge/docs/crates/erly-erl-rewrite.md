# erly-erl-rewrite

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-symbols` and
`erly-erl-ast`; `erly-etf` reaches transitively through
`erly-erl-ast` -- this crate has no direct `erly_etf` usage)

## What this crate is

The Erlang abstract-format AST rewriter framework. It takes a
`erly_erl_ast::Module` value and produces a new `Module` shaped by
a sequence of passes -- desugarings, renumberings, instrumentations,
and the inverse-uninstrumentation of each. Reference precedents in
OTP source: `lib/compiler/src/sys_coverage.erl::bool_switch/5` for
the boolean-op desugar pattern at the abstract-form level
(`lib/compiler/src/v3_core.erl::make_bool_switch/5` is the same shape
applied during core lowering -- always on, regardless of cover) and
`lib/compiler/src/sys_coverage.erl` (modern) plus
`lib/tools/src/cover.erl::patch_code1/2` for the instrumentation
shape. `lib/stdlib/src/erl_expand_records.erl` is *not* the
boolean-op precedent (it keeps `andalso` / `orelse` as `op` nodes);
that was a misattribution in earlier drafts of this doc.

This crate is the AST-transformation leg of the toolbox. It sits
downstream of `erly-erl-ast` (which produces the typed `Module`
from a `Dbgi` `abstract_code` term) and upstream of callers that
either re-emit modified source for re-compilation or feed the
rewritten `Module` back through OTP's `compile:forms/2`. The
canonical use case is branch-coverage instrumentation on BEAM via
the form-patch path: when JIT-level coverage is not enough, the
caller desugars `andalso` / `orelse` into `case` and instruments
each branch arm with a counter-bump call. Other callers reach for the same
passes for selective tracing / profiling, mutation testing (small
faults injected as AST edits), and Elixir line-coverage
normalisation (Elixir's compiler emits forms that confuse OTP's
native cover; pre-processing through this crate normalises them).
Per ADR 0001 the crate sits at layer 3 alongside other AST
callers; per ADR 0009 same-layer DAGs are allowed; per ADR 0002
it is sans-io. Passes are pure functions over `Module` values --
no mutation of the input, no I/O.

## Scope

A `Pass` trait, six concrete passes (`DesugarBooleanOps`,
`Instrument`, `Uninstrument`, `RenameModule`, `RenameFunction`,
`ConstantFold`), a `run_passes` runner, the shared branch vocabulary
(`BranchKind`, `BranchLabel`), and a typed `RewriteError` enum.
Surface shaped to mirror the OTP compile-pass idiom so each pass is a
self-contained `Module -> Module` transformation. `DesugarBooleanOps`,
`Instrument`, and `Uninstrument` are the v0.1 passes; `RenameModule`,
`RenameFunction`, and `ConstantFold` were added after v0.1 to close
the correspondingly-named Known-gap entries once their (non-stale)
blockers were re-triaged away.

### Entry points

- `pub fn run_passes(module: Module, passes: &[&dyn Pass]) ->
  Result<Module, RewriteError>` -- runs the passes in sequence,
  threading the `Module` through. The runner is the canonical
  composition primitive; passes do not see each other and do not
  share state.
- `pub trait Pass { fn name(&self) -> &'static str; fn run(&self,
  module: Module) -> Result<Module, RewriteError>; }` -- the
  caller-extensible pass surface. A caller implementing a
  custom pass (e.g., a mutation-testing fault injector) writes
  one of these without forking the crate.

### Re-exports

The crate re-exports the foreign types its own surface hands back, so a
consumer driving a pass needs no direct dependency on `erly-erl-ast` or
`erly-symbols` just to spell them:

```text
pub use erly_erl_ast::{Anno, Expr, FunRef, Module};
pub use erly_symbols::{Atom, FunctionRef};
```

`Module` is what `run_passes` and `Pass::run` thread through, `Expr` is
`BumpArgsTemplate::Custom`'s payload, `FunRef` is `RenameFunction`'s
`from` / `to`, and `Anno` / `FunctionRef` / `Atom` appear on
`RewriteError` variants and the `Instrument` configuration. Canonical
definitions stay in the defining crates.

### `DesugarBooleanOps` pass

Rewrites `A andalso B` and `A orelse B` to `case` expressions
following the pattern in `lib/compiler/src/sys_coverage.erl::bool_switch/5`
(the cover-specific pre-lowering rewrite that operates on abstract
forms; `v3_core.erl::make_bool_switch/5` is the same three-clause
shape applied during core lowering):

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

The third clause is essential: Erlang's `andalso` / `orelse`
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
rewrite. It is a deliberate footgun for callers that have
already proven (via type analysis) the operands are boolean and
want to elide the third arm; the default matches OTP semantics.

The pass walks every `Expr` position. Annotations on the
generated `case` inherit from the original `andalso` / `orelse`
annotation; the third clause (the `{badarg, X}` arm) carries
`generated=true` on its annotation, matching OTP's
`erl_anno:set_generated(true, Anno)` on the synthetic
catch-all clause in `sys_coverage.erl:207`. The synthesised `Var`
(`X` above) gets a fresh name via a collision-avoidance scheme
over the input module's variable set, mirroring OTP's
`aux_var(AllVars, N)` (it iterates `Cov1`, `Cov2`, ... and skips
any name already bound in the surrounding scope). OTP's
`sys_coverage.erl` uses lowercase `'cov1'` (an atom produced by
`list_to_atom`) in its own context; the crate synthesises an
Erlang *variable*, which by Erlang grammar must start with an
uppercase letter, hence `Cov<n>`. A monotonic
counter alone is not sufficient: a module that already uses `X1`
through `Xk` would shadow on naive numbering. Nested `andalso` /
`orelse` are handled by recursing into the rewritten operands.

The pass skips `andalso` / `orelse` inside guards and inside
list / bitstring / map comprehension qualifiers that are guard
tests (per `erl_lint:is_guard_test/1`). OTP's `sys_coverage:expand/3`
applies the same skip with the rationale that desugaring guard
boolean-ops into body `case` expressions would turn a guard-style
silent failure into a raised exception, changing observable
behaviour. See `sys_coverage.erl:122-187`.

The module-wide collision set stores `Atom` values rather than copied
variable-name strings. Since `Atom` is `Arc<str>`-backed, repeated variable
occurrences contribute only cheap clones and do not allocate per occurrence
during the pre-scan.

### Branch vocabulary (`BranchKind`, `BranchLabel`)

The shared types coverage / tracing callers key on. They live
in `branch.rs` and are re-exported at the crate root; `BranchLabel`
is consumed by `erly-cover-blocking`.

```text
pub enum BranchKind {
    Function,   // a function form's clause selection (function-clause head)
    Case,
    If,
    Receive,    // the message-matching arms, not the `after` body
    Try,        // the `of` / `catch` arms
    Fun,        // anonymous `fun`
    NamedFun,
    Maybe,      // the `else` clauses of a `maybe ... else ... end` expression
}

pub enum BranchLabel {
    /// `case`/`if`/`receive`/`try`/`fun`/function arm: clause N of M.
    Clause { index: u32, total: u32 },
}
```

The expression `BranchKind` variants enumerate exactly the `Expr`
node kinds the `EveryBranch` instrumentation walk treats as branch
sites; `Function` is the form-level companion for function-clause
heads. v0.1 only emits `BranchLabel::Clause`. The canonical
pipeline runs `DesugarBooleanOps` first, so `andalso`/`orelse` arms
reach the instrument pass as `case` clauses; per-guard-arm tracking
and raw boolean-op short-circuit labels earn their place alongside
the caller use cases that drive them, rather than shipping as
unexercised scaffolding.

### `Instrument` pass

Inserts counter-bump calls at chosen sites in the AST.

```text
pub struct Instrument {
    pub bump_call: BumpCall,
    pub sites: Vec<InstrumentSite>,
}

pub struct BumpCall {
    pub module: Atom,                  // e.g. atom("counters") for the modern cover shape
    pub function: Atom,                // e.g. atom("add") for the modern cover shape
    pub args_template: BumpArgsTemplate,
}

pub enum BumpArgsTemplate {
    /// Modern OTP cover shape: `counters:add(Cref, Index, 1)`
    /// where `Cref` is supplied by the caller (a literal or
    /// a `persistent_term:get/1` callsite) and `Index` is a
    /// per-site counter index. Mirrors
    /// `cover.erl::patch_code1/2`'s `local_only` /
    /// `distributed` branches in modern OTP. The historical
    /// `cover:bump(Module, Function, Arity, Clause, Line)`
    /// call shape that older drafts of this doc cited is gone
    /// from modern OTP: cover now emits `{executable_line,
    /// Anno, Index}` markers in the abstract code and
    /// post-processes them into `counters:add` calls. A
    /// rewriter producing the older five-arg call shape is
    /// inserting a callee that does not exist in modern OTP.
    CounterAdd,
    /// Caller-supplied arg-list builder. Use this when the
    /// counter mechanism is anything other than `counters` --
    /// `ets:update_counter`, `erlang:put`, a custom
    /// `application_controller`-style report sink, etc.
    Custom(Arc<dyn Fn(&InstrumentContext) -> Vec<Expr>
        + Send + Sync>),
}

pub struct InstrumentContext {
    pub module: Atom,
    pub function: Atom,
    pub arity: u32,
    pub clause_index: u32,        // arm index within its branch node
    pub line: u32,                // the arm clause's source line
    pub index: u32,               // global zero-based per-site index (emission order)
    pub arm_total: u32,           // clause count of the branch node (0 for a line site)
    pub branch_node_line: u32,    // the branch NODE's line (e.g. the `case` keyword)
    pub branch_kind: Option<BranchKind>, // None for an EveryLine line site
    pub generated: bool,          // the arm clause's Anno `generated` flag
}

pub enum InstrumentSite {
    /// Instrument every function clause body (start of clause).
    EveryClauseBody,
    /// Instrument every branch arm of every branch node
    /// (`case` / `if` / `receive` / `try` of+catch / `fun` /
    /// named-`fun`) found anywhere in a function-clause body --
    /// including branches nested in containers (tuples, `Match`
    /// RHS, `receive after` bodies, `maybe`) and inside another
    /// branch's arm body. EveryBranch instruments arms, not the
    /// function-clause head; the `Custom` ctx carries `branch_kind`,
    /// `arm_total`, `branch_node_line`, and `generated` for branch
    /// reverse-mapping. The walk rides the canonical exhaustive
    /// `walk_expr_bottom_up`, so adding a branch-bearing `Expr`
    /// variant is a compile error until the walk classifies it.
    EveryBranch,
    /// Statement-level line coverage: insert a bump before each expression
    /// whose source line is new within its immediately enclosing body
    /// sequence (deduped per line per body sequence).
    ///
    /// Covered body sequences: function clause bodies; `case` / `if` /
    /// `receive` / `try` (of / catch / after) clause bodies; `begin...end`
    /// block bodies; `maybe...end` bodies and `else` clause bodies;
    /// `receive after` timeout bodies; `fun` and named-fun clause bodies.
    ///
    /// Each body sequence maintains an independent seen-line set so line
    /// dedup is local to each sequence and does not bleed across nested
    /// constructs.
    ///
    /// `ctx.line` in the `Custom` closure is the source line of the bump
    /// being emitted; `ctx.index` is the global per-site counter
    /// (monotonically increasing across the whole module in emission order).
    EveryLine,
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
`lib/compiler/src/sys_coverage.erl`'s `munge_body` /
`munge_clauses` family (which emits `{executable_line, Anno, Index}`
markers; `cover.erl::patch_code1/2` then post-processes those
markers into `counters:add` calls). This crate emits the final
`counters:add`-shaped `Call` directly rather than a two-step
marker-then-patch dance: we have no need to defer counter-mechanism
choice to a separate pass, and direct emission keeps the
`Module -> Module` pass shape clean.

One subtlety from OTP's implementation that callers should
be aware of: when multiple expressions sit on the same source
line, naive per-line bumping can double-count.
`sys_coverage.erl`'s `fix_last_expr` / `fix_expr` family
rewrites the last expression of a case / try / receive clause
to bump the *outer* line *after* the inner expression evaluates,
so the line attribution is correct. `EveryLine` addresses the
double-count problem via per-body-sequence deduplication: each
body sequence maintains its own seen-line set and emits at most
one bump per source line per sequence.  Callers needing the
exact OTP `fix_last_expr` post-clause-last-expression attribution
should drive `EveryLine` from their own analysis; `EveryLine`'s
dedup-per-sequence rule is the right primitive for most line-
coverage use cases and is what `erly-cover-blocking`'s form-patch
path uses.  The structural-site modes (`EveryClauseBody`,
`EveryBranch`, `Functions`, `SpecificClauses`) are unaffected.

`Arc<dyn Fn>` (not `Box<dyn Fn>`) carries the custom args builder
so the `Instrument` struct stays `Send + Sync + Clone`. Closure
state is the caller's; the crate makes no assumptions about it
beyond `Send + Sync`.

Guard positions are skipped at v0.1 -- BIFs allowed in guards are
restricted to a small set (`erl_internal:guard_bif/2` and the
type-test guards) and an arbitrary `M:F` call would be illegal
there. OTP's `sys_coverage.erl` skips guards on the same grounds
(see `expand({clause,...})` at line 122 -- "We must not expand
andalso/orelse in guards"). Per-guard instrumentation is an open
question (see below).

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
those calls are removed too -- callers choose a bump-call name
unlikely to collide. The shape is intentional: the pass has no
state, no annotation, no marker; the discriminator is the callee
atoms.

Collision handling: if every expression in some clause body is a
call to the configured bump `M:F` (the user's source genuinely
calls the same `M:F` we are stripping), removing them all would
leave an empty body that Erlang rejects as a syntax error -- AND
would silently hand back a `Module` whose semantics diverge from
the original (the user wrote `Mod:fun(), Mod:fun()` expecting two
calls; an `ok`-atom placeholder is not equivalent). The pass
refuses with `RewriteError::BumpCallCollision { function: erly_
symbols::FunctionRef, anno: Anno }` rather than synthesising a
placeholder. The caller's resolution is to pick a different
bump `M:F` and retry.

### `RenameModule` pass

Rewrites a module's `-module(_)` attribute from `from` to `to` and
updates every same-module reference that names `from` in a *module
position*: qualified self-calls (`from:f(...)`), qualified fun
references (`fun from:f/A`), and a self-qualified `-spec from:f/A`.

```text
pub struct RenameModule {
    pub from: Atom,
    pub to: Atom,
}

impl Pass for RenameModule { ... }
```

Only module *positions* are rewritten. A literal atom equal to `from`
in a data position (`X = from`, `apply(from, f, [])`, a hand-crafted
`{module, from}` tuple) is left untouched: at the abstract-form level
there is no honest way to distinguish "the atom that happens to equal
the module name" from "a deliberate reference to the module", so
rewriting data-position atoms would fabricate intent. This is the
scope-doc resolution "do not rewrite literal `{module, OldName}`
tuples" made concrete. `?MODULE` is already preprocessor-expanded to
the literal module atom by the time we see the abstract form, so the
literal `from:...` positions are the only same-module references.
Single-module by the `Pass` contract: callsites in *other* modules
that name `from` are the caller's responsibility (a separate
invocation per module). No `erly-spec` dependency and no binder /
scope analysis is required -- module names are not lexically-scoped
variables, so the "variable renaming / scope-aware transforms" gap
does not gate this pass (the earlier doc claim that it did was the
triage error corrected here). A no-op when `from == to`.

### `RenameFunction` pass

Renames a locally-defined function `from.name/from.arity` to
`to`/`from.arity`, preserving arity and updating every intra-module
reference: the definition form, the `-export` entry, a local `-spec`
(and a self-qualified remote spec), unqualified local calls
(`from.name(...)`), self-qualified calls (`ThisModule:from.name(...)`),
and fun references (`fun from.name/A`, `fun ThisModule:from.name/A`).

```text
pub struct RenameFunction {
    pub from: erly_erl_ast::FunRef,   // name + arity
    pub to: Atom,                     // new name, arity preserved
}

impl Pass for RenameFunction { ... }
```

Arity is preserved: changing arity is a *signature* change (it would
require rewriting every callsite's argument list, not a mechanical
substitution) and is out of scope. Hygiene:

- **Target must be locally defined.** The pass first confirms the
  module defines a `Form::Function` matching `from`; without one it is
  a no-op and rewrites nothing. An unqualified call `from.name(...)`
  whose target is not a local function resolves to an auto-imported
  BIF or an `-import`ed function; gating on a visible local definition
  guarantees the unqualified calls it renames are the local function
  (a local definition shadows the auto-imported BIF and cannot coexist
  with an `-import` of the same name/arity).
- **No capture (local).** If the module already defines `to`/`from.arity`,
  the rename would produce two definitions of the same function; the pass
  refuses with `RewriteError::RenameConflict` rather than merging them.
- **No capture (non-local).** If `to`/`from.arity` is *not* locally
  defined but resolves to a non-local binding the module actually calls
  unqualified -- an auto-imported `erlang` BIF, or a function brought in
  by `-import(M, [to/from.arity])` -- then introducing a local
  `to`/`from.arity` via the rename would silently redirect those call
  sites (e.g. `length(L)`) from the BIF / import to the renamed local
  function. The pass refuses with `RewriteError::RenameConflict`. The
  auto-import set is transcribed from OTP's `erl_internal:bif/2`
  (`lib/stdlib/src/erl_internal.erl`), the same predicate the compiler
  consults; it is exact as of the pinned OTP.
- **Unqualified calls are unambiguously function calls.** `f(...)`
  with an atom callee is always a function-name call; a variable in
  call position is `F(...)` (an `Expr::Var` callee), never touched --
  so there is no variable-capture hazard, and (as with `RenameModule`)
  no binder / scope analysis is required.

### `ConstantFold` pass

Conservative dead-arm elimination: a `case` whose subject is a literal
and whose clause selection is *statically decidable* is folded to the
body of the clause that matches. The abstract-form analogue of OTP's
`sys_core_fold` clause-selection-on-known-values fold (which operates
on core Erlang). The motivating input is the output of
`DesugarBooleanOps`: `true andalso B` desugars to `case true of true
-> B; false -> false; Cov -> erlang:error({badarg, Cov}) end`, whose
literal subject `true` lets `ConstantFold` collapse it to `B`.

```text
pub struct ConstantFold;

impl Pass for ConstantFold { ... }
```

The fold fires only when the subject is a decidable literal (atom,
integer, character, or `[]`) and:

- the subject literal is side-effect-free, so discarding its
  evaluation preserves semantics;
- a clause is considered only when it has no guard (so "this clause
  matches" is decidable from the pattern alone);
- a pattern is decidable only when it is the wildcard `_` (matches,
  binds nothing) or a decidable literal, compared by Erlang `=:=`
  semantics (`=:=` => definite match; differing under `=:=` => definite
  non-match, skipped, mirroring Erlang first-match selection). `=:=` is
  *not* Rust variant identity: a character literal is an integer
  (`$a =:= 97` is true), so a `Char` and an `Integer` of equal code
  point match; floats are deliberately not classified as decidable
  literals, so the exact `1 =:= 1.0` (false) boundary never arises;
- the first *definite match* wins; any earlier undecidable clause (a
  guard, a binding variable pattern, a compound pattern, a
  non-decidable literal) makes the pass give up on that `case` and
  leave it untouched, so no observable match is reordered.

Binding-variable patterns (`case v of X -> use(X) end`) are treated as
undecidable and never folded (folding would require substituting the
bound variable throughout the arm -- a scope-aware transform this pass
deliberately does not attempt); the wildcard `_` binds nothing and is
foldable. A folded single-expression clause body becomes that
expression; a multi-expression body is wrapped in a `begin ... end`
block so "evaluate in sequence, result is last" survives as one
expression. Arithmetic folding (`1 + 2 => 3`), `if`-clause folding,
and any fold that could change which exception is raised are out of
scope for this conservative pass -- notably to avoid i64-vs-bignum
overflow divergence and division-by-zero exception changes. Runs
bottom-up so an inner fold that exposes a newly-literal subject in an
enclosing `case` is picked up in the same pass.

### `RewriteError`

```text
pub enum RewriteError {
    /// The AST violated an invariant the pass assumed (e.g., a
    /// function arity exceeding the OTP 255 bound). Fatal;
    /// reaching here means an earlier pass produced a malformed
    /// `Module`.
    InvariantViolation { pass: &'static str, reason: String },
    /// The pass encountered a construct it does not support at
    /// v0.1.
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
    /// `Uninstrument` would have produced a clause body of length 0
    /// because every expression in the body was a call to the
    /// configured bump `M:F`. The user's source genuinely calls
    /// the same `M:F` we are stripping; the pass refuses rather
    /// than silently producing a divergent placeholder.
    BumpCallCollision {
        function: erly_symbols::FunctionRef,
        anno: Anno,
    },
    /// A rename pass (`RenameModule` / `RenameFunction`) could not
    /// proceed because the requested new name already names an
    /// existing entity in the module, so applying the rename would
    /// create a duplicate definition (a name capture). The pass
    /// refuses rather than silently merging or shadowing the two.
    RenameConflict {
        pass: &'static str,
        reason: String,
    },
}
```

No `panic!` on user input. `.expect("static atom")` at internal
synthesis sites is infallible by construction (compile-time-known
ASCII identifiers under the OTP 255-char cap); it is not
reachable from user-supplied data. The pass trait's `Result`
shape lets a downstream pass surface "we cannot proceed because
the prior pass's output is malformed" without collapsing to an
opaque error.

## Out of scope

### Out of domain

Permanent, principled scope cuts. These define what kind of crate
this is; a future release of this crate does not pick them up.

- **Source-level parsing.** Input is a `erly_erl_ast::Module`,
  not source text. `erly-erl-ast` is the parse-side crate;
  `erly-source` (phase 8) is the source-text-side crate.
- **Pretty-printing / re-emitting source.** `erly-erl-ast` owns
  the structural pretty-printer; callers call
  `erly_erl_ast::print_module` on this crate's output.
- **Compiling to `.beam`.** Operators / callers feed our
  output through OTP's `compile:forms/2`; this crate does not
  shell out, does not invoke a compiler, does not produce
  bytecode.
- **Running the instrumented code.** Live execution (loading
  the recompiled module into a node, collecting counters,
  reporting) is a different layer. `erly-cover-blocking` and
  similar live crates own that surface; this crate produces the
  rewritten AST and stops.
- **Coverage data collection or analysis.** A future
  `erly-cover` crate owns the collection / aggregation
  surface; this crate emits the AST shape that lets `erly-cover`
  do its job. Layer separation is deliberate.
- **Macro expansion / preprocessor-aware passes.** `?MODULE`,
  `?FUNCTION_NAME`, `-include`, `-define`, `-ifdef`. All resolved
  by OTP's `epp` upstream of Dbgi; the AST we see is
  post-preprocessor by construction. "Rewrite macro use to
  literal value" surfaces periodically as a feature request;
  Dbgi gives post-preprocessor abstract forms, so there is no
  macro information to preserve or transform. The crate that
  works on macros is in source-tree territory.
- **DoS hardening.** Per stewardship trust model, the input AST
  comes from the user's own toolchain via `erly-erl-ast`. We
  bound recursion at pass time to prevent stack overflow on
  pathological input; we do not harden against attacker-tuned
  ASTs.
- **Salsa, async, logging.** Sans-io per ADRs 0002 / 0003. A
  `erly-erl-rewrite-salsa` adapter crate has clear shape and
  purpose; it is a separate crate that needs its own scope doc
  before it ships, not a surface this crate grows. This crate
  stays sans-io and `Send + Sync + 'static`.
- **Receive-expression rewriting (timed receive transforms).**
  Rewriting `receive ... after T -> B end` into alternative
  shapes (`receive` with a different timeout, polling loops,
  selective-receive optimisation hints). Out of domain because
  receive semantics interact with the scheduler, the process
  message queue, and selective-receive optimisation in subtle
  ways that abstract-form rewriting cannot honestly preserve.
  Callers wanting receive-shape transformations belong in a
  domain-specific crate that understands the runtime semantics.
- **Function inlining.** Inlining a function's body at every
  callsite within a module. Out of domain because inlining is
  a substantial analysis (binder freshness, variable capture,
  guard-safety preservation, recursion detection) that
  duplicates work already done by OTP's `sys_core_inline`
  pass at the core-Erlang level. A future `erly-core` crate
  operating on core Erlang would be the right home; an
  abstract-form inliner is the wrong layer.
- **Multi-module passes.** Cross-module transformations
  (renaming a callsite when its callee is renamed, threading
  type info across modules). Out of domain because the `Pass`
  trait shape (`Module -> Result<Module, RewriteError>`)
  defines this as a single-module framework; a multi-module
  rewriter is a different shape (`&[Module] -> Result<Vec<Module>,
  _>`) and a different kind of crate. Callers needing cross-module
  coherence compose multiple single-module passes with their own
  index.

### Known gaps (in-domain, not yet implemented)

In-domain functionality a reasonable tool builder would expect,
where the current surface ships without it; each is a candidate for
a follow-up release. The v0.1 passes (`DesugarBooleanOps`,
`Instrument`, `Uninstrument`) cover the OTP `sys_coverage.erl`
precedent that motivated the crate; a later increment added
`RenameModule`, `RenameFunction`, and `ConstantFold` (see Scope),
closing the three same-named gaps that had been mis-deferred behind
stale or aesthetic reasons. The gaps below are the remaining
rewriter surface a general-purpose AST-rewrite framework would also
expose; each carries its corrected (non-stale) deferral reason.

- **Type-aware / spec-aware transformations.** Refining `-spec`s
  after desugar, narrowing return types after dead-arm
  elimination, threading spec information through `Instrument`
  to type the bump-call args. `erly-spec` shipped (Status: ready,
  v0.1), so the original deferral reason ("requires `erly-spec`
  which is not yet in the workspace") is stale -- the *dependency*
  is unblocked. What remains blocked is not engineering but shape:
  there is no single well-defined transform here, only an
  open-ended family of them, and no caller has surfaced *which*
  spec-aware rewrite it needs or what its output should be.
  "Refine the spec after desugar" and "narrow the return type after
  a dead-arm fold" are different transforms with different
  contracts; picking one without a caller risks shipping
  unexercised scaffolding (the speculative-ergonomics failure mode
  the toolbox philosophy rejects). Corrected status: dependency-
  unblocked, deferred pending a caller that defines a concrete
  spec-aware transform. The integration mechanics (add the
  `erly-spec` dep edge, thread `SpecDb` through the pass context)
  are cheap once that transform exists.
- **Variable renaming / scope-aware transforms.** Alpha-renaming
  to avoid shadowing, hoisting case scrutinees into let-bindings,
  any pass that needs a general symbol table. The
  `DesugarBooleanOps` synthesised `X` is made fresh by a targeted
  free-variable scan of the input module (matching OTP's
  `sys_coverage.erl::aux_var/2` which iterates `covN` and skips
  any name in the surrounding scope's variable set); that scan is
  sufficient for the desugar pass but does not generalise into a
  full binder / free-variable analysis. General-purpose
  scope-tracking infrastructure has no committed home crate
  (`erly-erl-ast`'s scope doc does not claim it; no roadmap phase
  names it); the gap is real engineering work (binder analysis,
  free-variable computation across all binding forms) with no
  blocker besides the work itself. `erly-spec` is irrelevant to
  this gap and never gated it. Note: the now-shipped `RenameModule`
  and `RenameFunction` passes were *not* blocked by this gap -- the
  earlier doc claim that they shared "the same scope-tracking gap"
  was a triage error. Module and function names are not
  lexically-scoped variables; renaming them is a targeted
  module/function-position rewrite that needs no binder analysis
  (see their Scope entries). This entry is strictly about renaming
  *variables*, which does need the binder analysis.
- **List / bitstring / map comprehension desugar.**
  Rewriting `[X || X <- L, P(X)]` into explicit recursion or
  `lists:filter(P, L)` so coverage / instrumentation passes
  can hook the per-element step. OTP's `v3_core.erl::lc_tq/5`
  (list), `bc_tq/4` (bitstring), and the `mc`/`izip` clauses are
  the precedent -- but they translate comprehensions into *core
  Erlang* recursive helper lambdas during core lowering, not into
  abstract forms. The original deferral reason ("the surface needs
  enough thought") is dependency-unblocked, but an abstract-form
  desugaring that must preserve semantics across every generator
  kind (list, bitstring, map, zip) and their strict variants is
  subtle enough that property tests against our own model cannot
  catch an implementation bias -- it needs a differential oracle
  against real OTP to be trustworthy (compile original and
  desugared, execute, assert equal outputs). Per the no-oracle
  discipline for this work, corrected status: deferred until it can
  ship oracle-backed. The multi-generator implementation surface is
  the work; the oracle is the trust gate.

### Speculative ergonomics (wait for a caller)

Sugar layered on an already-complete functional surface. The
functional surface (the three passes, the `Pass` trait, the
branch vocabulary) is complete; these wait for a caller to
justify their shape rather than shipping as unexercised
scaffolding.

- **Explicit "synthetic Anno" flag.** A erly-specific marker on
  every annotation (separate from the existing `Anno::generated`
  for compiler-generated forms) so callers walking the rewritten
  AST can distinguish original nodes from nodes this crate inserted.
  The `InstrumentContext` handed to a `Custom` closure already
  carries the site identity at emission time, so a caller that
  needs the distinction captures it there rather than re-deriving
  it from a later AST walk. Widening the shared
  `erly_erl_ast::Anno` for this single benefit is costume until a
  caller shows that post-hoc walk-and-distinguish is
  load-bearing for their analysis.
- **Fluent builder API for `Instrument`.** A
  `Instrument::builder().every_clause().at_lines(...).build()`
  shape. The explicit-struct API is honest about every knob;
  a builder is sugar over it. Costume risk until a caller
  surfaces ergonomic friction from composing multiple sites.

### Deferred (with engineering reason)

In-domain functionality a reasonable tool builder would expect,
deferred for a concrete engineering reason.

- **Guard-position instrumentation.** v0.1 skips guards because
  an arbitrary `M:F` call is illegal there (only the BIF set
  `erl_internal:guard_bif/2` plus type tests are allowed).
  OTP's `sys_coverage.erl` skips guards on the same grounds
  (`expand({clause,...})` line 122; `expand_qualifiers`
  lines 167-187 for comprehension guard tests). Per-guard
  branch coverage needs either a guard-safe counter mechanism
  (process-dictionary write via an allowed BIF, ETS write
  through an allowed BIF wrapper) or a rewrite that hoists
  the guard expression into a `case` so the bump call lands
  in expression position. Engineering reason: the design space
  interacts with the runtime counter mechanism the caller
  chooses (`counters` module, ETS, process dictionary); picking
  a shape without that input risks shipping a guard-instrument
  variant that does not compose with the caller's existing
  counter infrastructure. Blocked on a caller surfacing per-guard
  tracking with a specific counter mechanism, because the
  counter choice changes the rewrite shape.
- **Per-line bump attribution matching OTP
  `fix_last_expr`.** The `EveryLine` site deduplicates per
  body sequence, which is the right primitive for most
  line-coverage callers. OTP's `sys_coverage.erl::fix_last_expr`
  applies a different attribution: the last expression of a
  case / try / receive clause bumps the *outer* line *after*
  the inner expression evaluates. Engineering reason: the two
  attributions produce different counter-to-line maps, and
  which is correct depends on the caller's coverage model
  (`erly-cover-blocking`'s form-patch path uses `EveryLine`
  dedup; a caller expecting byte-for-byte OTP-cover
  compatibility needs the `fix_last_expr` shape). The
  structural-site modes (`EveryClauseBody`, `EveryBranch`,
  `Functions`, `SpecificClauses`) are unaffected. Blocked on
  a caller that needs OTP-cover-attribution parity and can
  anchor the exact mapping.
- **Criterion benchmark suite.** The performance-budget
  bullets are workload-described, not measured. Engineering
  reason: the Criterion benches are not yet authored; the
  perf-budget number would be guessed without a real caller
  workload to assert against. Deferred-with-trigger per ADR
  0015; the trigger is a representative caller workload the
  budget needs to defend.

## Definition of done for v0.1

- `Pass` trait, `run_passes` runner, and the three concrete passes
  (`DesugarBooleanOps`, `Instrument`, `Uninstrument`) implemented
  per the surface above. No `panic!` on user input; no `unwrap`
  outside tests.
- Shared branch vocabulary (`BranchKind`, `BranchLabel`) exposed
  for downstream consumption (`erly-cover-blocking` re-exports
  `BranchLabel`). `BranchLabel::Clause` is the only v0.1 variant.
- `EveryBranch` instruments every branch arm of every branch node
  (`case` / `if` / `receive` / `try` / `fun` / named-`fun`) found
  anywhere in a function-clause body, including branches nested in
  containers and inside another branch's arm body. Exercised by
  property tests asserting exact site counts for the nested shapes
  the old hand-rolled walk missed.
- `RewriteError` variants each exercised by at least one
  parse-failure unit test (hand-constructed bad-shape AST in,
  expected error variant out).
- Real-OTP differential test at
  `crates/erly-erl-rewrite/tests/realfixture.rs`: 3-5
  representative Erlang modules covering boolean ops, nested
  `case` / `if`, multi-clause functions with guards, and a
  comprehension shape. For each module: run desugar, run
  instrument with a no-op bump call (`erlang:'+'(0, 0)` or
  equivalent so the call exists but has no observable effect
  beyond return-value-discard), compile original and rewritten
  via OTP, execute both with the same inputs, assert observed
  return values match. Both `EveryClauseBody` and `EveryBranch`
  site modes are covered so the larger instrumented output the
  branch walk emits is differentially verified. Confirms
  semantic preservation against real OTP. The compile-execute
  step uses an xtask-side oracle probe driving `compile:forms/2`
  (precedent: `crates/xtask/src/oracle/erl_ast.rs` which already
  drives `compile:file/2` for the AST oracle). `OtpFixture` is
  used for the live node when the differential test needs to
  load and call the rewritten module; the fixture's `eval` knob
  feeds the compile-and-load step. `OtpFixture` does not own a
  first-class "compile this Erlang source" surface today, and
  this crate does not need it to grow one -- the oracle probe
  shape is the right cut.
- Fixture-based parse-success tests at
  `crates/erly-erl-rewrite/tests/fixtures/`: committed sample
  modules exercising each construct (case, if, andalso, orelse,
  guards, list comprehensions, nested case). The fixtures are
  Dbgi-extracted from BEAMs compiled on the pinned toolchain
  (`mise.toml`), not hand-written ETF. Includes `nested.erl`:
  a module with multiple levels of nested `case` expressions
  and a `fun` arm body, exercising the EveryBranch nested-
  branch path introduced in the Move-A fix.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-etf`, `erly-erl-ast`).
  All five gates green: `cargo build --workspace`, `cargo clippy
  --workspace --all-targets -- -D warnings`, `cargo test
  --workspace`, `cargo fmt --check --all`, `cargo xtask
  check-layers`.
- Public API has no `unsafe` and no panics on user input.
  `.expect("static atom")` appears at internal synthesis sites
  where a compile-time-known string literal (e.g. `"true"`,
  `"false"`, `"erlang"`) is parsed into an `Atom`; these calls
  are infallible by construction (every ASCII identifier well
  under 255 chars is a valid atom) and are not reachable from
  user-supplied input. No `unwrap` outside tests on user-supplied
  data.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  Per-crate at-a-glance row in `02-roadmap.md` updated.

## Performance budget

- Workload: per-module rewrite over the same module-size range
  `erly-erl-ast` covers (tens of forms for a small utility, a
  few thousand forms for a heavy stdlib module). A pass walks
  the `Module` once and allocates fresh compound shapes for the
  parts it rewrites; non-rewritten subtrees pass through.
- Budget (workload-described, not yet measured):
  - `DesugarBooleanOps` on a small module: O(microseconds).
    Walk + allocate per-`andalso` / `orelse` site.
  - `Instrument` on a small module: O(microseconds). Walk +
    per-site `Call` allocation.
  - `Uninstrument` on a small module: O(microseconds). Walk +
    structural-match per `Call`; each body filters bump calls and
    transforms surviving expressions into one output allocation.
  - `RenameFunction` checks non-local target capture during its
    rewrite traversal, so the capture-sensitive path rebuilds
    expression bodies once.
  - `RenameModule` combines form-level and expression-level rewrites
    in one module-form collection.
  - `ConstantFold` moves the selected clause body into its replacement
    expression; it does not clone the retained AST subtree.
  - Large stdlib-shaped module (~2000 forms): milliseconds
    per pass, linear in form count.
  - Allocation: bounded by rewrite count. Pass-through nodes
    move; rewritten nodes allocate fresh `Vec`s for compound
    shapes. Cloned annotations share immutable file-path and
    source-text storage through `Anno`'s `Arc<str>` fields. Fixed
    atoms in the `CounterAdd` template are cached once and cloned
    into each generated call.
- Benchmarks: deferred-with-trigger per ADR 0015. The bullet
  shapes above describe what the budget *will* assert against
  once `crates/erly-erl-rewrite/benches/rewrite.rs` lands. The
  trigger is the first caller surfacing a workload that the
  budget needs to be defended against.

## Test strategy

- **Unit tests.** Per pass, hand-construct input `Module`
  values, run the pass, assert the structural shape of the
  output. Per-`RewriteError` variant: hand-construct an input
  the pass cannot handle, assert the specific error variant.
- **Property tests.** `tests/property.rs`. Per-pass invariants:
  `DesugarBooleanOps` is idempotent (a second invocation
  rewrites nothing because no `andalso` / `orelse` remains);
  `EveryBranch` instruments branch arms nested in containers and
  inside another branch's arm body (the Move-A nested-branch fix),
  asserted via exact site counts; `Instrument` + `Uninstrument`
  round-trip to the original `Module` (when the original contained
  no calls to the configured bump-call `M:F`). The generators
  produce small well-formed `Module` values via `erly-erl-ast`'s
  public constructors. `tests/property_rename_fold.rs` adds the
  rename / fold invariants: `RenameModule` and `RenameFunction`
  each round-trip (rename `a->b` then `b->a` is identity) and
  rewrite every reference site while leaving data-position atoms and
  different-arity calls untouched; `RenameFunction` errors with
  `RenameConflict` on a local target-name capture, on a rename to a
  called auto-imported BIF (`length/1`), and on a rename to a called
  `-import`ed function, while permitting a rename to a BIF-shaped name
  the module never calls; it is a no-op on an undefined target;
  `ConstantFold` is idempotent, folds a literal-subject `case` to the
  matching arm, matches a `Char` subject against an equal-valued
  `Integer` pattern (and vice versa, `$a =:= 97`) while keeping a
  `Float` pattern distinct from an `Integer` subject (`1 =:= 1.0` is
  false), leaves non-literal subjects and binding-variable clauses
  untouched, and composed after `DesugarBooleanOps` collapses
  `true andalso X` to `X`.
- **Real-OTP differential tests.** Self-skip by default via
  `escript_available()` guard (runs automatically when the OTP
  toolchain is present; skips cleanly when absent -- no
  `#[ignore]`). For each of the 3-5 representative modules in
  the v0.1 DoD: compile original, compile rewritten (after each
  pass and after the full pipeline), execute via `OtpFixture`,
  assert observed outputs match. The bump call in `Instrument`
  is configured to a no-op (`erlang:'+'(0, 0)`) so the
  equivalence check is meaningful -- a real bump call would
  have observable side effects.
- **Fixture-based tests.** Committed sample Erlang modules under
  `tests/fixtures/` (`bool_ops.erl`, `case_if.erl`,
  `guards.erl`, `comprehensions.erl`, `nested.erl`) each
  compiled on the pinned toolchain, Dbgi extracted, the
  resulting `Module` fed through each pass and the structural
  output asserted against a hand-written expected shape.
  `nested.erl` -- a module with multiple levels of nested
  `case` expressions and a `fun` arm body -- exercises the
  EveryBranch nested-branch path introduced in the Move-A fix.

## Trust model

Pure transformations on a user-supplied AST. No I/O. Malformed
AST input (an `Expr` shape the pass does not recognise, a
`SpecificClauses` reference to a non-existent function) surfaces
as a typed `RewriteError`, not a panic. The trust boundary is
the same as `erly-erl-ast`: the AST is assumed to have been
parsed from the user's own toolchain via the format-crate
pipeline (`erly-beam-format::DebugInfo` -> `erly-erl-ast::
parse_forms`); attacker-tuned ASTs are not in the threat model.

## Runtime stance

Sans-io. Pure data + transformations. `Send + Sync + 'static`
`Pass` implementations and `Module` outputs. Std-only at the
public surface plus `erly-symbols`, `erly-etf`, and
`erly-erl-ast`. No async, no salsa, no logging. The
`BumpArgsTemplate::Custom` closure is `Arc<dyn Fn(...) + Send +
Sync>` so the `Instrument` struct stays `Send + Sync + Clone`;
callers that need exotic closure state pay the `Arc` cost
once at construction.

## Open questions

The guard-instrumentation and benchmark deferrals above (under
*Deferred*) are the live design questions. Each carries its
engineering reason inline. Items resolved after v0.1 shipped are
recorded in Definition of done rather than removed silently.

## Notes on design choices

Three design decisions, surfaced briefly because the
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
  (`Pass::Desugar(_)`, `Pass::Instrument(_)`, ...) would let the
  compiler check exhaustiveness when matching, but it forbids
  caller-defined passes. The point of the framework is that
  a mutation-testing caller or a profiling caller can drop
  in its own pass without forking the crate; the trait is the
  caller-extensibility seam.
- **Branch identity carried on `InstrumentContext`, not a
  separate map.** The `EveryBranch` site hands a `Custom` closure
  the full branch identity (`branch_kind`, `arm_total`,
  `branch_node_line`, per-arm `clause_index` / `line` / `generated`,
  and the global `index`) at the moment each counter site is
  emitted. A caller building a cover-style "this counter index
  maps to this source branch" table captures it there, in emission
  order, without a separate AST walk or a side-output map. This
  replaces the retired `RenumberForBranches` / `BranchMap`
  pathway, which assigned synthetic per-branch line IDs and a
  side map -- it had no live caller (`erly-cover-blocking` never
  ran it) and synthetic-line renumbering had no OTP precedent
  (`sys_coverage` attaches `{executable_line, Anno, Index}`
  markers rather than renumbering forms).
- **`DesugarBooleanOps` defaults to OTP semantics.** The
  three-clause rewrite (with the `erlang:error({badarg, X})`
  arm) is the default. A caller that wants the two-clause
  rewrite must opt in via `error_on_non_boolean = false` and
  accept that the rewritten module diverges from Erlang
  semantics on non-boolean inputs. Defaulting to "preserve
  semantics" is the safer baseline.

## Notes on shape

The public API is designed against OTP's compile-pass and
cover-instrumentation idioms as references:
`lib/compiler/src/sys_coverage.erl::bool_switch/5` for the
boolean-op desugar pattern (specifically the three-clause `case`
rewrite that preserves `badarg` semantics, with the third clause
flagged `generated=true` via `erl_anno:set_generated/2`) and the
modern OTP cover pipeline -- `sys_coverage.erl::munge_body` /
`munge_clauses` for the per-clause-body insertion site and
`cover.erl::patch_code1/2` for the `counters:add(Counter, Index, 1)`
final call shape (as the `CounterAdd` template). The typed `Pass`
trait, the branch vocabulary (`BranchKind` / `BranchLabel`),
`BumpArgsTemplate`, and `RewriteError` enums are this crate's
choices. The Elixir line-coverage workaround (preprocessing
through this crate to normalise `:elixir_erl`-emitted forms that
confuse OTP's native cover) is a known caller shape but not a
v0.1 forcing function -- the desugar / instrument primitives are
sufficient building blocks for that workaround; a caller driving
it adds the glue.
