# rizer-erl-rewrite

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `rizer-symbols`, `rizer-etf`,
`rizer-erl-ast`)

## What this crate is

The Erlang abstract-format AST rewriter framework. It takes a
`rizer_erl_ast::Module` value and produces a new `Module` shaped by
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
downstream of `rizer-erl-ast` (which produces the typed `Module`
from a `Dbgi` `abstract_code` term) and upstream of consumers that
either re-emit modified source for re-compilation or feed the
rewritten `Module` back through OTP's `compile:forms/2`. The
canonical use case is branch-coverage instrumentation on BEAM via
the form-patch path: when JIT-level coverage is not enough, the
caller desugars `andalso` / `orelse` into `case` and instruments
each branch arm with a counter-bump call. Other consumers reach for the same
passes for selective tracing / profiling, mutation testing (small
faults injected as AST edits), and Elixir line-coverage
normalisation (Elixir's compiler emits forms that confuse OTP's
native cover; pre-processing through this crate normalises them).
Per ADR 0001 the crate sits at layer 3 alongside other AST
consumers; per ADR 0009 same-layer DAGs are allowed; per ADR 0002
it is sans-io. Passes are pure functions over `Module` values --
no mutation of the input, no I/O.

## Scope

A `Pass` trait, three concrete passes, a `run_passes` runner, the
shared branch vocabulary (`BranchKind`, `BranchLabel`), and a typed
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

### Branch vocabulary (`BranchKind`, `BranchLabel`)

The shared types coverage / tracing consumers key on. They live
in `branch.rs` and are re-exported at the crate root; `BranchLabel`
is consumed by `rizer-cover-live`.

```text
pub enum BranchKind {
    Function,   // a function form's clause selection (function-clause head)
    Case,
    If,
    Receive,    // the message-matching arms, not the `after` body
    Try,        // the `of` / `catch` arms
    Fun,        // anonymous `fun`
    NamedFun,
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
the consumer use cases that drive them, rather than shipping as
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

One subtlety from OTP's implementation that consumers should
be aware of: when multiple expressions sit on the same source
line, naive per-line bumping can double-count.
`sys_coverage.erl`'s `fix_last_expr` / `fix_expr` family
rewrites the last expression of a case / try / receive clause
to bump the *outer* line *after* the inner expression evaluates,
so the line attribution is correct. `EveryLine` addresses the
double-count problem via per-body-sequence deduplication: each
body sequence maintains its own seen-line set and emits at most
one bump per source line per sequence.  Consumers needing the
exact OTP `fix_last_expr` post-clause-last-expression attribution
should drive `EveryLine` from their own analysis; `EveryLine`'s
dedup-per-sequence rule is the right primitive for most line-
coverage use cases and is what `rizer-cover-live`'s form-patch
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
those calls are removed too -- consumers choose a bump-call name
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
refuses with `RewriteError::BumpCallCollision { function: rizer_
symbols::FunctionRef, anno: Anno }` rather than synthesising a
placeholder. The consumer's resolution is to pick a different
bump `M:F` and retry.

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
        function: rizer_symbols::FunctionRef,
        anno: Anno,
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
- **Receive-expression rewriting (timed receive transforms).**
  Rewriting `receive ... after T -> B end` into alternative
  shapes (`receive` with a different timeout, polling loops,
  selective-receive optimisation hints). Out of domain because
  receive semantics interact with the scheduler, the process
  message queue, and selective-receive optimisation in subtle
  ways that abstract-form rewriting cannot honestly preserve.
  Consumers wanting receive-shape transformations belong in a
  domain-specific crate that understands the runtime semantics.
- **Function inlining.** Inlining a function's body at every
  callsite within a module. Out of domain because inlining is
  a substantial analysis (binder freshness, variable capture,
  guard-safety preservation, recursion detection) that
  duplicates work already done by OTP's `sys_core_inline`
  pass at the core-Erlang level. A future `rizer-core` crate
  operating on core Erlang would be the right home; an
  abstract-form inliner is the wrong layer.
- **Macro expansion / preprocessor-aware passes.** `?MODULE`,
  `?FUNCTION_NAME`, `-include`, `-define`, `-ifdef`. Already
  listed above; restated here because "rewrite macro use to
  literal value" surfaces periodically as a feature request.
  Dbgi gives post-preprocessor abstract forms; there is no
  macro information to preserve or transform. The crate that
  works on macros is in source-tree territory.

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
  any pass that needs a general symbol table. Engineering reason:
  the scope-tracking infrastructure (binder analysis,
  free-variable computation across all binding forms) is not yet
  present in `rizer-erl-ast`. The `DesugarBooleanOps` synthesised
  `X` is made fresh by a targeted free-variable scan of the input
  module (matching OTP's `sys_coverage.erl::aux_var/2` which
  iterates `covN` and skips any name in the surrounding scope's
  variable set), which is sufficient for the v0.1 surface;
  broader scope-aware passes wait for general-purpose
  infrastructure to land in `rizer-erl-ast`.
- **Multi-module passes.** Cross-module transformations
  (renaming a callsite when its callee is renamed, threading
  type info across modules). Engineering reason: requires a
  cross-module index and a different `Pass` shape (`Module ->
  Module` becomes `&[Module] -> Result<Vec<Module>, _>`). The
  per-module shape is the right v0.1 default; the multi-module
  surface lands when a consumer surfaces the need.
- **Explicit "synthetic Anno" flag.** A rizer-specific marker on
  every annotation (separate from the existing `Anno::generated`
  for compiler-generated forms) so consumers walking the rewritten
  AST can distinguish original nodes from nodes this crate inserted.
  Engineering reason: would widen `rizer_erl_ast::Anno` for one
  consumer's benefit; the `InstrumentContext` handed to a `Custom`
  closure already carries the site identity at emission time, so a
  consumer that needs the distinction captures it there rather than
  re-deriving it from a later AST walk. Lands when a consumer needs
  to walk-and-distinguish after the fact.
- **Fluent builder API for `Instrument`.** A
  `Instrument::builder().every_clause().at_lines(...).build()`
  shape. Engineering reason: the explicit-struct API works
  today; a builder earns its place when a consumer uses the
  crate enough to surface ergonomic friction. Costume risk
  otherwise.
- **List / bitstring / map comprehension desugar.**
  Rewriting `[X || X <- L, P(X)]` into explicit recursion or
  `lists:filter(P, L)` so coverage / instrumentation passes
  can hook the per-element step. OTP's `v3_core.erl::lc_tq/5`
  is the precedent (translates comprehensions into core
  Erlang lambdas). Engineering reason: the surface needs
  enough thought (multiple generator kinds, zip generators,
  bitstring / map / list variants, `into` clauses) that
  shipping a half-baked version is worse than waiting.
  Triggers when a consumer instrumenting comprehension bodies
  surfaces a concrete shape it needs.
- **`ConstantFold` pass.** Dead-arm elimination after desugar
  (`true andalso B` collapses to `B`). Engineering reason:
  blurs the desugar / fold pass boundary if done in
  `DesugarBooleanOps`; lands as a separate pass when a
  consumer surfaces the need. See open question 6.
- **Per-line bump deduplication pass.** Cover-compatible
  per-line attribution semantics (the
  `sys_coverage.erl::fix_last_expr` behaviour). Engineering
  reason: structural-site instrumentation is the right v0.1
  primitive; line attribution is downstream-consumer concern.
  See open question 7.
- **`RenameModule` pass.** Rewriting a module's `-module(_)`
  attribute and updating any same-module callsites (`?MODULE`
  is already preprocessor-expanded by the time we see the
  abstract form, so the only same-module references are
  `Mod:f(...)` callsites that name the original module
  literally). Useful for sandboxed-execution shapes (load a
  renamed copy of a module alongside the original) and
  selective hot-reload safety scenarios. Engineering reason:
  the surface needs to decide whether to rewrite literal
  `{module, OldName}` tuples buried in code (likely no -- a
  consumer hand-crafting such tuples is using the literal
  intentionally) and the scope-tracking infrastructure needed
  to find every literal-atom callsite is the same gap that
  blocks scope-aware transforms above. Lands when the
  scope-tracking infrastructure does.
- **`RenameFunction` pass.** Rewriting a function's name and
  arity, updating intra-module callsites. Useful for
  wrapping (rename `f` to `f__inner`, define new `f` that
  delegates with logging). Engineering reason: same as
  `RenameModule` -- needs scope-aware callsite identification.
  Lands with the scope-tracking infrastructure.
- **Spec-aware transformations.** Rewriting `-spec` attributes
  alongside function-body changes (narrowing return types
  after dead-arm elimination, threading spec information
  through `Instrument` to type the bump-call args). Already
  listed under type-aware transformations; restated because
  spec rewriting is the most-likely first consumer pattern.
  Engineering reason: requires `rizer-spec` integration
  (phase 6); lands when `rizer-spec` is in the workspace.

## Definition of done for v0.1

- `Pass` trait, `run_passes` runner, and the three concrete passes
  (`DesugarBooleanOps`, `Instrument`, `Uninstrument`) implemented
  per the surface above. No `panic!` on user input; no `unwrap`
  outside tests.
- Shared branch vocabulary (`BranchKind`, `BranchLabel`) exposed
  for downstream consumption (`rizer-cover-live` re-exports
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
  `crates/rizer-erl-rewrite/tests/realfixture.rs`: 3-5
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
  `rizer-erl-ast` covers (tens of forms for a small utility, a
  few thousand forms for a heavy stdlib module). A pass walks
  the `Module` once and allocates fresh compound shapes for the
  parts it rewrites; non-rewritten subtrees pass through.
- Budget (workload-described, not yet measured):
  - `DesugarBooleanOps` on a small module: O(microseconds).
    Walk + allocate per-`andalso` / `orelse` site.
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
  `EveryBranch` instruments branch arms nested in containers and
  inside another branch's arm body (the Move-A nested-branch fix),
  asserted via exact site counts; `Instrument` + `Uninstrument`
  round-trip to the original `Module` (when the original contained
  no calls to the configured bump-call `M:F`). The generators
  produce small well-formed `Module` values via `rizer-erl-ast`'s
  public constructors.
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
   OTP's `sys_coverage.erl` skips guards on the same grounds
   (`expand({clause,...})` line 122; `expand_qualifiers`
   lines 167-187 for comprehension guard tests). Per-guard
   branch coverage would need either a guard-safe counter
   mechanism (process-dictionary write via an allowed BIF, ETS
   write through an allowed BIF wrapper) or a rewrite that
   hoists the guard expression into a `case` so the bump call
   lands in expression position. Engineering reason for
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
4. **Per-node "synthetic" flag distinct from `Anno::generated`.**
   `rizer_erl_ast::Anno` already carries `generated: bool`
   (matching `erl_anno:generated/1`), and `DesugarBooleanOps`
   sets it on the third (badarg) clause to mirror OTP's
   `erl_anno:set_generated(true, Anno)` on `sys_coverage.erl:207`.
   What is *not* covered today: a separate marker for "this
   node was inserted by `Instrument`, as opposed to
   compiler-generated from source." Engineering reason: the OTP
   `generated` flag already conflates "source" vs "synthetic"
   cleanly for the desugar case; a richer tri-state (source /
   compiler-generated / rizer-synthetic) would widen the shared
   `rizer_erl_ast::Anno` for one consumer's benefit when the
   `InstrumentContext` at emission time already carries the site
   identity. Triggers when a consumer needs to walk-and-distinguish
   rizer-synthetic from compiler-generated after the fact and that
   distinction is load-bearing for their analysis.
5. **Performance benchmark suite.** The performance-budget
   bullets are workload-described, not measured. Engineering
   reason: the Criterion benches are not yet authored; the
   perf-budget number would be guessed without a real consumer
   workload. Lands alongside a representative-fixture
   commitment when a consumer surfaces a workload the budget
   needs to be defended against. Deferred-with-trigger per
   ADR 0015.
6. **`ConstantFold` pass.** When `DesugarBooleanOps` sees
   `true andalso B` or `false orelse B`, the desugar emits the
   full three-arm `case` even though the result is statically
   `B` (or `false` / `true`). Engineering reason:
   constant-folding is a separate concern from desugaring, and
   folding inside a desugar pass would blur the pass boundary.
   Lands as a separate `ConstantFold` pass when a consumer
   surfaces the need; ordering would be "desugar then fold" so
   the fold pass sees uniform `case` shape. OTP's
   `sys_core_fold` is the precedent (operates on core Erlang,
   not abstract forms -- a `ConstantFold` pass here would be
   the abstract-form analogue of the same dead-arm elimination).
7. **Comprehension qualifier descent for `EveryLine`.** The
   `EveryLine` site descends into nested body-bearing constructs
   inside top-level expressions but does not walk into
   comprehension qualifier sub-expressions (e.g. a `case`
   inside a list-comprehension filter). Engineering reason:
   qualifiers carry expressions, not body sequences; instrumenting
   a filter guard risks breaking the guard predicate contract, and
   the practical payoff is low because comprehension qualifiers
   are rarely multi-statement. Triggers if a consumer surfaces a
   case where a filter qualifier contains a body-bearing construct
   they need to instrument and the current recursion depth is
   provably wrong for their use case.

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
  (`Pass::Desugar(_)`, `Pass::Instrument(_)`, ...) would let the
  compiler check exhaustiveness when matching, but it forbids
  consumer-defined passes. The point of the framework is that
  a mutation-testing consumer or a profiling consumer can drop
  in its own pass without forking the crate; the trait is the
  consumer-extensibility seam.
- **Branch identity carried on `InstrumentContext`, not a
  separate map.** The `EveryBranch` site hands a `Custom` closure
  the full branch identity (`branch_kind`, `arm_total`,
  `branch_node_line`, per-arm `clause_index` / `line` / `generated`,
  and the global `index`) at the moment each counter site is
  emitted. A consumer building a cover-style "this counter index
  maps to this source branch" table captures it there, in emission
  order, without a separate AST walk or a side-output map. This
  replaces the retired `RenumberForBranches` / `BranchMap`
  pathway, which assigned synthetic per-branch line IDs and a
  side map -- it had no live consumer (`rizer-cover-live` never
  ran it) and synthetic-line renumbering had no OTP precedent
  (`sys_coverage` attaches `{executable_line, Anno, Index}`
  markers rather than renumbering forms).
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
confuse OTP's native cover) is a known consumer shape but not a
v0.1 forcing function -- the desugar / instrument primitives are
sufficient building blocks for that workaround when a consumer
earns it.
