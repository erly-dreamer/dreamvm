# rizer-callgraph

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `rizer-symbols`,
`rizer-core-erlang`, and `rizer-etf`)

## What this crate is

A static call-graph builder over Core Erlang modules. Input is
one or more `rizer_core_erlang::Module` values; output is a
queryable graph keyed on `rizer_symbols::FunctionRef`. Edges
distinguish three call kinds: **static remote** (`Cerl::Call`
with literal module+name atoms), **static local**
(`Cerl::Apply` of a `c_var` referencing a top-level or
letrec-bound function in the same module), and **dynamic**
(everything else -- computed targets, higher-order funs,
`apply/3` with non-literal MFAs).

This is the second crate of phase 10 (analysis tier) and the
first that materialises a navigable shape of an Erlang
program. Reachability, SCC decomposition, and reverse-call
analysis are immediate consumer concerns: dead-code finders,
HCR impact assessment ("which exports are reachable from
callers of this function?"), test-impact tools, and the
substrate any later dataflow / xref analysis builds on.

The forcing function is the toolbox-grade test: anyone writing
one of the above wants the graph as a typed value -- nodes
identified by `FunctionRef`, edges typed by call kind, dynamic
calls accounted for separately, deterministic iteration order
for tests and golden output. OTP's `xref` answers similar
questions but ships as a stateful gen_server tool with a
querying DSL; programmatic Rust consumers want a value, not a
tool.

References:
`~/github/erlang/otp/lib/compiler/src/cerl.erl` for the cerl
node shapes the graph is built over;
`~/github/erlang/otp/lib/tools/src/xref_compiler.erl` and
`xref_base.erl` for the canonical Erlang implementation of the
same idea.

The crate **inherits its differential oracle** from
`rizer-core-erlang` per ADR 0010: the input `Module` is already
oracle-validated against the OTP compiler's cerl output, and
the call-graph construction is a structural selection (walk
the typed tree, collect call sites) with no domain-specific
interpretation that introduces bias. v0.1 ships real-fixture
construction tests + round-trip property tests over the
inherited corpus rather than a callgraph-specific oracle.

## Scope

A single crate exposing a builder, two graph types, and a
small query surface.

### Public API

```text
/// Build a per-module call graph from a typed `Module`.
///
/// Total over the input shape; never returns `Err`. Encountering
/// unexpected tree shapes (e.g. a literal at the head of an
/// `Apply`) does not panic -- it is folded into the dynamic-call
/// counter for the enclosing function.
pub fn build(module: &rizer_core_erlang::Module) -> ModuleCallGraph;

/// Build a whole-program call graph from a set of modules.
///
/// Iteration order of the input determines no observable
/// behaviour beyond debug formatting; node ordering is by
/// `FunctionRef` (lexicographic on `(ModuleRef, Atom, arity)`).
pub fn build_program<I, M>(modules: I) -> ProgramCallGraph
where
    I: IntoIterator<Item = M>,
    M: std::borrow::Borrow<rizer_core_erlang::Module>;

/// Per-module fragment. Carries the module's defined functions
/// and the edges out of each.
pub struct ModuleCallGraph {
    /// The module this fragment describes (Erlang variant; cerl
    /// modules have a single atom name).
    pub module: ModuleRef,
    /// Functions defined in this module, in `defs` order. A
    /// function with no callees still appears as a key.
    pub defined: BTreeSet<FunctionRef>,
    /// Calls to functions in the same module. Resolved via the
    /// `c_var{FunctionName}` shape that `Cerl::Apply` uses for
    /// statically-known local references.
    pub local_calls: BTreeMap<FunctionRef, BTreeSet<FunctionRef>>,
    /// Static remote calls. Both module and function name were
    /// literal atoms in the originating `Cerl::Call`.
    pub remote_calls: BTreeMap<FunctionRef, BTreeSet<FunctionRef>>,
    /// Count of unresolved call sites per caller. Includes
    /// `Cerl::Apply` of a non-fname c_var (a fun value),
    /// `Cerl::Call` with a non-literal module or name, and
    /// `apply/2` / `apply/3` invocations against runtime
    /// arguments. Tracked separately rather than as edges to a
    /// synthetic "Unknown" node so consumers retain the
    /// "everything in the graph is statically resolved" invariant.
    pub dynamic_call_count: BTreeMap<FunctionRef, u32>,
}

/// Whole-program graph. Stitches module fragments into one
/// queryable structure; resolves remote calls into program-wide
/// edges where the target's module has a fragment in the program.
pub struct ProgramCallGraph {
    /// Per-module fragments, keyed by module name. Iteration is
    /// deterministic.
    pub modules: BTreeMap<ModuleRef, ModuleCallGraph>,
}

impl ModuleCallGraph {
    /// All callees (local + remote, no dynamic) of `caller`.
    /// Returns an empty iterator if `caller` is not in
    /// `defined`.
    pub fn direct_callees(&self, caller: &FunctionRef)
        -> impl Iterator<Item = &FunctionRef>;

    /// Number of unresolved call sites originating from `caller`.
    pub fn dynamic_count(&self, caller: &FunctionRef) -> u32;
}

impl ProgramCallGraph {
    /// All callees of `caller` (local + remote within the
    /// program). Calls to modules not in the program are
    /// reported via [`unresolved_remote_calls`] and do not
    /// surface here.
    pub fn direct_callees(&self, caller: &FunctionRef)
        -> impl Iterator<Item = &FunctionRef>;

    /// All known callers of `callee` across the program. Each
    /// call walks every edge in the program (O(E)); v0.1 does not
    /// cache. Promote to a lazy reverse index when a consumer's
    /// query workload makes the scan cost real.
    pub fn direct_callers(&self, callee: &FunctionRef)
        -> impl Iterator<Item = &FunctionRef>;

    /// Transitive callees: BFS over `direct_callees`. Each
    /// `FunctionRef` appears at most once. Returned eagerly as a
    /// `Vec` so consumers can iterate, sort, or post-filter
    /// without lifetime threading.
    pub fn reachable_from(&self, root: &FunctionRef) -> Vec<FunctionRef>;

    /// Transitive callers: reverse BFS over `direct_callers`.
    /// Each call traverses every edge in the program at every
    /// step; on a deep graph (V * E) compounds. v0.1 ships
    /// without an index; promote when a consumer earns it.
    pub fn reverse_reachable_from(&self, root: &FunctionRef)
        -> Vec<FunctionRef>;

    /// Strongly-connected components. Tarjan's algorithm; result
    /// is in reverse topological order (leaves first). Singleton
    /// SCCs are included (one per non-recursive function).
    pub fn sccs(&self) -> Vec<Vec<FunctionRef>>;

    /// Static-remote calls whose target module is not in this
    /// program graph. Useful for reachability completeness
    /// checks ("did the consumer pass us all the modules they
    /// care about?") and for tools that want to enumerate
    /// cross-application dependencies. Each entry is a (caller,
    /// target) pair; targets are reported in `defs`-order of
    /// their callers, deduplicated within a caller.
    pub fn unresolved_remote_calls(&self)
        -> impl Iterator<Item = (&FunctionRef, &FunctionRef)>;

    /// Every defined function across the program, in
    /// `(module, name, arity)` insertion order over the
    /// per-module `defs` lists. Used by the SCC pass to
    /// enumerate nodes, and available to consumers that need
    /// to fold over the full function set without re-walking
    /// per-module fragments.
    pub fn all_defined(&self) -> impl Iterator<Item = &FunctionRef> + '_;
}
```

### Call-classification rules (precise)

For each function body in `Module.defs`, walk the cerl tree.
Every `Cerl::Call` and `Cerl::Apply` node classifies as
exactly one of:

- **Static remote.** `Cerl::Call { module: Cerl::Literal(CLiteral { val: Term::Atom(m) }), name: Cerl::Literal(CLiteral { val: Term::Atom(n) }), args }` -- target is `FunctionRef::new(ModuleRef::Erlang(m), n, args.len() as u8)`.
- **Static local.** `Cerl::Apply { op: Cerl::Var(CVar { name: VarName::FunctionName(fname) }), args }` where `fname` matches a top-level def in this module *or* a letrec-bound function whose body itself binds within this module's def set. v0.1 resolves only the top-level case; letrec-bound local funs are treated as dynamic (engineering reason in *Deferred*).
- **Dynamic.** Anything else: computed module / name in `Call`, non-fname `op` in `Apply`, calls via fun values, calls to letrec-bound nested funs.

Arity is taken from the call site's `args.len()` (truncated to
`u8::MAX` for the `FunctionRef.arity` field; in practice
Erlang arities are 0..=255). A call site whose `args.len()`
exceeds 255 is treated as dynamic (the resulting `FunctionRef`
would not match anything reachable through Erlang sources).

`Cerl::Primop` is never an edge: primops are compiler-internal
(`raise`, `match_fail`, `bs_init_writable`, etc.) and have no
Erlang-source-level identity to track. Counted separately is
not earned at v0.1; surfacing them would mean another field
without a consumer.

## Out of scope

### Out of domain

- **Diagnostic emission.** Callgraph is a data-builder; it
  produces a typed value, not findings. Consumers that want
  diagnostics (dead-code analyzers, HCR impact tools,
  documentation completeness checkers) build them on top of
  the graph using `rizer-diagnostics` directly. This is the
  same posture as `rizer-beam-diff` and `rizer-spec-diff`:
  structural diff in, typed value out, opinions later.
- **Source spans on edges.** `rizer-core-erlang::Anno`
  optionally carries line numbers; the call graph drops them.
  Consumers needing per-call-site location reach back to the
  `Module` directly. Tracking spans on edges would multiply
  edge cardinality (one entry per call site) and bloat the
  graph for the common consumer who wants the static-edge
  set, not the call-site enumeration.
- **Dataflow.** Argument-flow tracking, escape analysis, fun
  closure tracking -- none. The graph is "who calls whom,"
  not "what flows where." Dataflow lives in a future
  `rizer-dataflow` crate.
- **Type lattice integration.** `rizer-types` is anticipated
  to use callgraph as a substrate; its set-theoretic lattice
  is not the callgraph's concern.
- **Erlang-source / Elixir / Gleam call resolution.** Input
  is Core Erlang. Source-level callgraphs would require
  separate per-language analyzers; out of domain for this
  crate.
- **Salsa, async, logging.** ADR 0002 / 0003.

### Must build before ready

- **Literal `apply/3` / `apply/2` recognition.** When
  `erlang:apply/3` or `erlang:apply/2` is called with literal
  atom arguments and a literal argument list, the call is
  structurally static and the underlying target is recoverable.
  v0.1 surfaces these as `Cerl::Call(erlang, apply, ...)` and
  counts them as edges to `erlang:apply/3` rather than
  recovering the target MFA. This is in-domain for any
  callgraph consumer (dead-code detection, HCR impact, language
  servers all care about these edges); the most OTP-faithful
  shape is to recognise the literal-arg form and emit the real
  target edge. The work is self-contained: literal-arg matching
  in the `Cerl::Call` arm of the tree walk, then emit a
  `CallEdge::Static` to the recovered `FunctionRef`. Lands
  before the crate ships ready.
- **Letrec-bound local-fun resolution.** Core Erlang's
  `Cerl::Letrec` binds local functions inside an expression;
  calls to those are `Cerl::Apply` of a `c_var` whose name is
  a `FunctionName` scoped to the letrec. v0.1 treats them as
  dynamic. The most OTP-faithful shape is: letrec-bound funs
  appear as module-private nodes (not exported, not in the
  top-level `defs` set), edges into them are static, and the
  walker maintains a name-to-binding stack while descending
  letrec bodies. The design question ("module-private nodes or
  anonymous edges?") has an obvious OTP-canonical answer --
  these are named funs with a lexical scope, so module-private
  nodes is correct. The work is a lexical-scope walker added to
  the tree-walk pass. Lands before the crate ships ready.
- **Cross-language remote-call edge labelling.** A Core Erlang
  `Cerl::Call` to `'Elixir.Foo':bar` is structurally
  distinguishable: OTP convention is that Elixir module atoms
  start with `Elixir.`. v0.1 builds `ModuleRef::Erlang` for
  every static target, losing the language-level distinction.
  The most OTP-faithful shape is to call
  `rizer_symbols::ModuleRef::from_atom` on the target module
  atom (which already encodes the Erlang/Elixir/Gleam
  distinction) and emit the resolved `ModuleRef` on the edge.
  The work is a one-line change in the static-remote arm of
  the tree walk. Lands before the crate ships ready.

### Deferred (with engineering reason)
- **Cached reverse-edge index.** `direct_callers` and
  `reverse_reachable_from` scan every edge per query; on a deep
  graph the latter is O(V * E). The natural fix is a lazy
  `BTreeMap<FunctionRef, BTreeSet<FunctionRef>>` reverse index
  built on first reverse-query and cached behind `OnceCell`.
  v0.1 ships without it. *Engineering reason:* a 250-module
  program graph is small enough that O(E) per call is sub-ms
  on a modern host; promoting requires a consumer whose query
  pattern surfaces the bottleneck. Trivial to add when one
  does.
- **Petgraph adapter.** Some consumers (graph visualisers,
  topological sort users) prefer `petgraph::Graph`. v0.1
  ships hand-rolled BTreeMap edges and exposes them publicly
  so a petgraph projection is one for-loop. *Engineering
  reason:* an adapter crate (`rizer-callgraph-petgraph`) is
  the right shape but lands when a consumer earns it.
- **Salsa-tracked builder.** Per-module incremental
  invalidation is the obvious incremental-analysis story;
  `rizer-callgraph-salsa` is the planned adapter per ADR
  0003. *Engineering reason:* the salsa adapter pattern
  earns its place when an incremental analysis consumer
  surfaces; v0.1 is one-shot.
- **Whole-program incremental.** Building a `ProgramCallGraph`
  reuses each `ModuleCallGraph`; rebuilding when one module
  changes copies all the others. The natural fix is salsa
  (above). *Engineering reason:* without an incremental
  consumer the workaround is "rebuild everything," which is
  fine for one-shot CLI runs.
- **Benchmarks.** Construction is structural-walk; a
  Criterion bench against a 100-module synthetic project
  earns a place when measurement gaps surface, but the
  workload is bounded by `rizer-core-erlang`'s decode cost
  which dominates. *Engineering reason:* the dominant cost
  is upstream; benching the cheap layer alone would not
  inform decisions.

## Definition of done for v0.1

- `build`, `build_program`, `ModuleCallGraph`, `ProgramCallGraph`
  implemented as documented.
- Query methods (`direct_callees`, `direct_callers`,
  `reachable_from`, `reverse_reachable_from`, `sccs`,
  `unresolved_remote_calls`, `dynamic_count`) implemented.
- Tarjan SCC algorithm implemented; tested against a
  hand-crafted multi-cycle graph and against a known-cycle
  fixture (mutual recursion in committed input).
- Real-fixture coverage **inherited** from the existing
  `crates/xtask/oracles/core-erlang/outputs/` ETF corpus
  (`arith`, `funs`, `case_expr`, `try_catch`, `binary`,
  `map`, `receive_block`, `records`). The callgraph tests
  load each, build the graph, and assert per-fixture
  expected edges (e.g. `arith:add/2 -> erlang:+/2`,
  `funs:apply_twice/2` records two dynamic-call sites). No
  new oracle inputs are added; per ADR 0010 the upstream
  oracle covers correctness of the typed `Module` values.
- Hand-constructed `Module` unit tests cover the call-graph
  shapes the existing real fixtures do not exercise:
  - **mutual-recursion**: two functions calling each other
    (constructed `Cerl::Apply` cycle); exercises SCC
    detection.
  - **linear chain**: three functions `a/0 -> b/0 -> c/0`;
    exercises transitive reachability.
  - **multi-module program**: two synthetic modules
    (`mod_a:foo/0 -> mod_b:bar/0 -> mod_a:baz/0`);
    exercises `ProgramCallGraph` stitching and
    cross-module reachability.
  - **dynamic-classification cases**: each of the four
    "dynamic" sub-shapes (non-fname `Apply` op, non-literal
    module in `Call`, non-literal name in `Call`, arity-256
    truncation) tested in isolation.
  Constructing `Module` values directly avoids round-tripping
  through OTP for cases the existing oracle corpus does not
  natively contain; correctness of the upstream `Module` shape
  is the rizer-core-erlang oracle's job, not this crate's.
- Round-trip property test: building a graph and walking every
  caller's direct callees yields the same edge set as the
  flat `local_calls` / `remote_calls` BTreeMap iteration.
- Property test: `reachable_from` is a superset of
  `direct_callees`; `reverse_reachable_from` is a superset of
  `direct_callers`.
- Property test: every function in `Module.defs` appears in
  `defined`.
- "Never panics on any byte sequence" is inherited from
  `rizer-core-erlang`'s decode contract; this crate's input is
  already typed.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green
  (`cargo build --workspace`,
  `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --check --all`,
  `cargo xtask check-layers`).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are typed `rizer_core_erlang::Module` values produced
by upstream parsing (real OTP compiler output, decoded via
`rizer-core-erlang::from_term`). v0.1 trusts the input to be
well-formed; pathological cerl trees (e.g. cycles in
`CLetrec.defs`) cannot arise from `from_term` because the cerl
shape is a tree, not a graph.

Two recursive paths exist; their depths are bounded differently:

- The cerl-tree walker in `build.rs` recurses over expression
  depth. Bounded by `rizer-core-erlang`'s nesting cap on
  `from_term`, inherited from `rizer-etf`'s `MAX_TERM_DEPTH`.
- The Tarjan SCC algorithm in `scc.rs` recurses over graph
  call-chain depth -- a different axis. Bounded only by the
  total function count in the program. For any realistic
  program (the documented workload of 200-250 modules) the
  default Rust stack handles it. Pathological inputs with
  O(100k) functions in a single chain are out of scope; if a
  consumer surfaces a graph that overflows the stack, an
  iterative Tarjan rewrite is the fix.

No runtime stack-overflow guard is added at this layer.

## Performance budget

- Workload: a typical project graph (200 user modules + 50
  OTP modules from observed deps) -- a few thousand edges
  total. Construction is one tree walk per module function
  body; Tarjan's algorithm is O(V + E).
- Budget: linear in the total cerl-tree size of all input
  modules. Cold; bounded by `rizer-core-erlang`'s decode cost
  on the way in. "Don't be embarrassing" target: a 250-module
  program graph builds + computes SCCs in well under one
  second on a modern host.
- Benchmarks: deferred -- the dominant cost is upstream
  decode. *Engineering reason:* benching the cheap layer
  in isolation would not inform decisions; if a consumer
  surfaces a graph workload that bottlenecks here, the
  Criterion bench earns its place.

## Test strategy

- **Unit tests.** Per-classification: a hand-built `Module`
  with one `Cerl::Call` (literal module/name), one
  `Cerl::Apply` (top-level local), one `Cerl::Apply` (non-fname
  op), one `Cerl::Call` (non-literal module). Asserts each
  classifies correctly.
- **Real fixtures.** Eight committed source files (see
  Definition of done) compiled to ETF fixtures via the
  existing `gen-core-erlang-oracle` xtask. Tests load each
  fixture, build the call graph, and assert the expected
  edge set.
- **No new oracle file.** Per ADR 0010, this crate inherits
  the rizer-core-erlang oracle: the typed `Module` it
  consumes is already validated against OTP's cerl output.
  Construction is structural selection over a validated
  input; no callgraph-specific differential is needed.
- **Property tests.** Three properties per the DoD:
  callee/caller/defined coverage as listed above. Run with
  proptest, generators producing small synthetic
  `ModuleCallGraph` values directly (not generating cerl
  trees).
- **SCC unit tests.** Hand-crafted graphs (linear chain,
  single cycle, two disjoint cycles, nested cycles, cycle
  feeding into a chain) with expected SCC outputs pinned in
  goldens.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure walker. No salsa
(ADR 0003). Std-only plus `rizer-symbols`,
`rizer-core-erlang`, and `rizer-etf` (for `Term::Atom` matching
on `CLiteral.val`). `#![forbid(unsafe_code)]`. No panics on
typed input; the walker is total.

## Open questions

1. **Letrec-scope handling.** v0.1 treats letrec-bound local
   funs as dynamic. The natural shape (a third call kind:
   `letrec_calls: BTreeMap<FunctionRef, BTreeSet<LetrecFnId>>`)
   needs a consumer to validate. The forcing function is
   probably `rizer-types` or a dataflow analyzer, neither of
   which exists yet.
2. **Behaviour-callback edges.** A `gen_server`'s
   `handle_call/3` is reachable from `gen_server:call/3` via
   the OTP runtime, not via static call. v0.1 does not
   materialise this -- the static graph reflects the source.
   Consumers needing the runtime-dispatched edge build it on
   top using `rizer-app-resource` (behaviour declarations) and
   the OTP behaviour spec.
3. **`unresolved_remote_calls` shape.** Currently per-call-site
   (caller -> target pairs, dedup-within-caller). An alternative
   is per-target (target -> set of callers). v0.1 picked the
   per-call-site shape because it matches the consumer query
   shape ("which of *my* calls go nowhere"); revisit if the
   per-target shape becomes the more common need.
4. **Diagnostic surface promotion.** If a consumer surfaces
   "calls to module X were unresolved" as a diagnostic shape
   the analyzer should emit, the surface earns its place
   under namespace `"callgraph"`. v0.1 ships the data only.

## Notes on design choices

Three load-bearing decisions:

- **Three call kinds, not one.** Local / remote / dynamic
  are different in meaning to the consumer: local is
  intra-module reachability; remote crosses module
  boundaries (and may be unresolved if the target module is
  not in the program); dynamic is "we cannot tell." Folding
  them into a single edge set forces every consumer to
  re-derive the discrimination at query time.
- **Static-only edges, dynamic-as-counter.** A synthetic
  "Unknown" node would be reachable from any function that
  ever calls `apply/2` -- and "reachable from main" includes
  it -- which makes reachability queries useless for dead
  code analysis. The counter shape preserves "everything in
  the graph is statically resolved" as a load-bearing
  invariant. Consumers can always synthesise per-policy
  Unknown reachability on top.
- **Inherits the oracle (ADR 0010).** Callgraph reads
  rizer-core-erlang's typed values. The construction is a
  walk; correctness is dominated by upstream decode
  fidelity. A separate callgraph-vs-xref differential would
  be informative but xref's output is not a graph -- it is
  a query DSL; structurally different shape, not a clean
  diff target. v0.1 ships without; a future
  callgraph-vs-xref oracle is a deferred follow-on if a
  consumer asks for it.
