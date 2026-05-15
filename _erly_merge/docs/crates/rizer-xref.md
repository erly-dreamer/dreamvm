# rizer-xref

Status: ready (v0.1, modules-mode)
Release: v0.1
Layer: 5 (depends on `rizer-beam-format` at layer 2,
`rizer-symbols` at layer 1; sibling of `rizer-callgraph` at
layer 5)

## What this crate is

A static cross-reference analyser for BEAM modules. Given a
slice of parsed BEAM files plus an optional library-module
collection, `rizer-xref` reports:

- **Undefined functions**: imports that resolve to no known
  module-and-function in the analysed set or library.
- **Unused exports**: functions a module exports but that are
  never imported from any other analysed module.
- **Module call graph**: directed edges between modules
  derived from import tables.
- **Deprecated functions called**: imports whose target is
  marked deprecated via the `-deprecated(...)` attribute.

OTP ships `xref` for the same job, but the OTP module is
designed for use from inside a running BEAM node (via
`xref_server`) and is awkward to drive from a tool. A typical
external tool builder needs to decide on the analysed module
set, gather BEAM bytes, and get back typed results without
booting an emulator. `rizer-xref` is that surface in Rust.

This crate is a **modules-mode** analyser per OTP's xref
taxonomy: it operates on the import / export tables (`ImpT`
/ `ExpT` chunks) plus the `-deprecated` attribute (`Attr`).
It does NOT walk the abstract code (`Dbgi` chunk); call-site
analysis at the function level (caller / callee edges,
locals-not-used) requires AST walking and is deferred to
v0.2 -- that crate likely sits at the same layer with a
distinct dependency on `rizer-erl-ast`.

The functions-mode analysis we leave for v0.2 is what OTP
calls `xref:m/1`'s "DebugInfoResult" path. v0.1 covers the
"NoDebugInfoResult" path: `[{deprecated, [xmfa()]},
{undefined, [xmfa()]}]` plus the modules-mode `module_call`
/ `module_use` / `exports_not_used` queries.

References:

- `~/github/erlang/otp/lib/tools/src/xref.erl`
  (`m/1` lines 703-750, modules-mode result lines 2128-2140).
- `~/github/erlang/otp/lib/tools/src/xref_base.erl`
  (`abst/3` modules-mode lines 834-862, query strings lines
  394-453, deprecation parsing lines 916-966).
- `~/github/erlang/otp/lib/tools/src/xref_utils.erl`
  (`is_builtin/3` line 355, `predefined_functions/0`
  line 334).
- `~/github/erlang/otp/lib/stdlib/src/beam_lib.erl`
  (chunk-name -> chunk-ID mapping lines 1156-1168).

## Scope

A single crate exposing a typed `XrefReport`, an entry point
that accepts a slice of beam-format modules, and a typed
`XrefError`.

### Input shape

```text
/// Run xref analysis over `modules` (the analysed set).
///
/// `library_exports` lists exports of modules that are
/// reachable but not analysed (e.g. OTP stdlib). They are
/// treated as "defined" but never as targets of unused-export
/// or undefined-function reports.
///
/// BIFs (functions implemented natively in `erts`, e.g.
/// `erlang:atom_to_list/1`) are never reported as undefined,
/// per OTP xref's behaviour.
pub fn analyze<'a>(
    modules: &'a [&'a ParsedBeam<'a>],
    library_exports: &'a [LibraryModule],
) -> Result<XrefReport, XrefError>;

/// One non-analysed module known to the analysis only by its
/// export set. Used for OTP stdlib, deps not in the analysed
/// set, or any other "we know it exists, here are its
/// exports" entry.
pub struct LibraryModule {
    pub name: Atom,
    pub exports: Vec<FunctionId>,
}
```

### Output shape

```text
/// Function identity at the granularity xref operates on.
/// Mirrors OTP's `xmfa()` shape; `arity` is `i32` so the
/// `-1` sentinel for "variable arity" is representable.
#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct FunctionId {
    pub module: Atom,
    pub function: Atom,
    pub arity: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XrefReport {
    /// Functions imported by analysed modules that resolve
    /// to no analysed module and no library module. The set
    /// excludes BIFs.
    pub undefined_functions: Vec<FunctionId>,

    /// Exports declared by analysed modules but imported by
    /// no other analysed module. (A "leaf" export.) Library
    /// modules are not consulted -- they are not callers we
    /// can see.
    pub unused_exports: Vec<FunctionId>,

    /// Imports whose target was marked deprecated via the
    /// `-deprecated(...)` attribute on the defining module.
    pub deprecated_functions: Vec<FunctionId>,

    /// Directed module-to-module edges derived from import
    /// tables. `from` is the analysed module; `to` is any
    /// module (analysed or library) that `from` calls.
    pub module_call_graph: Vec<ModuleEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModuleEdge {
    pub from: Atom,
    pub to: Atom,
}
```

All result vectors are sorted (FunctionId by
`(module, function, arity)`, ModuleEdge by `(from, to)`) and
duplicate-free, mirroring OTP xref's "sorted, duplicate-free
list" guarantee.

### Error type

```text
#[derive(Debug)]
pub enum XrefError {
    /// A required chunk (ExpT or ImpT) was missing from a
    /// supplied beam-format module.
    MissingChunk { module: Atom, chunk: ChunkId },

    /// An analysed module declared the same function twice in
    /// its export table. xref tolerates this in OTP because
    /// `beam_lib` deduplicates; we surface it as a typed
    /// error so consumers can decide whether to abort or
    /// dedupe.
    DuplicateExport {
        module: Atom,
        function: Atom,
        arity: i32,
    },

    /// `-deprecated(...)` attribute body did not match a
    /// recognised shape.
    BadDeprecatedAttribute { module: Atom, detail: String },
}
```

## Out of scope

### Out of domain

- **Functions-mode analysis at v0.1.** AST-driven analyses
  (undefined_function_calls, locals_not_used, exports_not_used
  with intra-module call info, fun-tracking, apply-resolution)
  belong in a follow-on iteration once we wire up
  `rizer-erl-ast` walking. v0.1 is modules-mode only. Listed
  here as out-of-domain for v0.1 specifically; the v0.2
  scope earns its own crate-doc Status revision.
- **Code path discovery.** OTP xref's `m/1` automatically
  uses `code:get_path/0` for library modules. We expose
  `library_exports` explicitly so the consumer drives
  discovery (typically via `rizer-project` for the project
  shape and `rizer-beam-format` for export reads).
- **Server / persistent state.** `xref_server` is a long-
  running process that re-uses an analysed set across
  queries. We are a one-shot analyser. Consumers that want
  caching wrap us in their own state.
- **Reporting / pretty printing.** The crate emits typed
  values; renderers live in consumer tools.
- **Cover / interpreted module classification.** OTP xref
  reports `{cover_compiled, M}` and `{interpreted, M}`
  errors; those are runtime states our static analyser
  cannot observe and which are not part of the v0.1
  surface. If a future consumer needs to distinguish, the
  classification belongs at a higher layer.

### Deferred (with engineering reason)

- **Per-deprecation-tier reporting.** OTP distinguishes
  `next_version`, `next_major_release`, `eventually`, and
  forever-deprecated via flag indices DF_1..DF_3 ⊆ DF.
  v0.1 lumps them all into `deprecated_functions`. The
  per-tier classification is mechanical to add but earns
  its place when a consumer's release-readiness gate
  surfaces the need. Engineering reason: the consumer
  shape (release blocker vs warning vs lint) is not yet
  surfaced and informs the type design.
- **`erlang:apply/2,3` static call resolution.** When the
  three args are literal (`apply(lists, member, [_, _])`),
  OTP's xref resolves the call. v0.1 does not do this
  because we operate on ImpT chunks, not the AST -- the
  literal-vs-variable distinction is only visible in the
  AST. v0.2 with AST walking is where literal-apply
  resolution lands. v0.1 imports never include synthesised
  apply targets; if `apply` itself is imported, that
  shows up as a normal undefined / library reference.
- **`builtins` toggle.** OTP xref's `{builtins, bool}`
  option toggles whether BIF calls are tracked. Our v0.1
  always excludes BIFs from `undefined_functions` (the
  toolbuilder-useful default). Adding a toggle is small
  but earns its place when a consumer needs the BIF
  catalogue, at which point we expose it.
- **Differential oracle covering all `xref:analyze/2`
  analyses.** v0.1 oracle covers the modules-mode subset
  we ship; a follow-on oracle that drives every `xref:`
  analysis lands when v0.2 ships and the surface area
  expands to match.

## Definition of done for v0.1

- `FunctionId`, `XrefReport`, `ModuleEdge`, `LibraryModule`,
  `XrefError` types.
- `analyze` entry point.
- BIF detection: at minimum the static set of BIFs from
  `erlang:is_builtin/3` (we either capture this from a
  generated table at compile time or build it from a
  hand-curated list in `bif.rs` -- decide at impl time;
  the curated list mirrors what OTP exposes so it is not
  fragile to drift, and the oracle catches drift if it
  occurs).
- ExpT / ImpT / Attr chunk reads via `rizer-beam-format`.
  No direct beam_lib re-implementation.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- Real-fixture corpus: a small multi-module BEAM
  collection committed under
  `crates/rizer-xref/tests/fixtures/`. Modules include:
  - `xref_demo_main.beam` -- top-level module, calls into
    several siblings, has at least one undefined call (typo
    or wrong arity) and at least one unused export.
  - `xref_demo_util.beam` -- utility module called from
    main; some exports unused.
  - `xref_demo_dep.beam` -- module called via `M:F` literal.
  - Optional library-only set: `xref_lib_kernel_subset.toml`
    listing a handful of `kernel:Module:Function/Arity`
    exports so the analysis classifies them correctly.
- Differential oracle (ADR 0008): `xtask
  gen-xref-oracle` runs OTP `xref:m/1` and a few
  `xref:analyze/2` queries against the same fixtures and
  emits an oracle TOML. Tests load it and compare.
- Per-fixture parser test asserting the expected
  `XrefReport` shape.
- All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and
  `02-roadmap.md` row updated.

## Trust model

Inputs are ParsedBeam values from `rizer-beam-format`,
which already validates IFF framing and chunk decoding.
Trust at this layer is "valid input from the layer below";
malformed export / import tables surface as
`XrefError::MissingChunk` or specific decode errors at
the beam-format layer. Same-access caveat: user analysing
their own code base.

## Performance budget

- Workload: 100-1000 module corpora (typical Mix / rebar3
  application size). Per-module xref work is dominated by
  hashing the import set and looking up against the
  combined export set.
- Budget: under 100 milliseconds for a 500-module corpus.
  Dominated by `HashMap<FunctionId, _>` lookups; we use
  the symbols-interner-friendly `FxHashMap` if it lands
  in workspace deps, otherwise std `HashMap` is fine.
- Benchmarks: not earned at v0.1. Same posture as the
  view-crate cluster.

## Test strategy

- **Unit tests.** Per-helper happy-path tests
  (BIF detection, deprecation attribute parsing,
  per-module export merging).
- **Real fixtures.** Multi-module BEAM set committed
  under `tests/fixtures/`, generated by an Erlang escript
  at `xtask gen-xref-fixtures` time.
- **Differential oracle (ADR 0008).** OTP `xref:m/1` and
  `xref:analyze/2` runs are captured to
  `tests/fixtures/xref_oracle.toml`. Oracle entry per
  analysed-module set + analysis kind. Tests assert our
  output matches the oracle's serialised list.
- **No fuzz target.** Inputs are well-bounded by
  beam-format's own validation; fuzzing earns its place
  if a real-world BEAM trips the analyser.

## Runtime stance

Pure analysis (Layer 5): no I/O, no async, no logging, no
salsa. `Send + Sync + 'static` at the public surface; all
inputs are owned values or borrows that consumers manage.
Std-only plus `rizer-symbols`, `rizer-beam-format`, and
`thiserror`. No `unsafe`, no panics on user input.

## Open questions

1. **`xref:d/1` -- single-module deprecation report.**
   Distinct from `m/1`; OTP exposes both. v0.1 ships only
   the `m/1`-shaped union. If a consumer wants the
   per-module deprecation slice, we can add `analyze_one`
   without breaking the `analyze` shape.
2. **Library export shape.** v0.1 takes `Vec<LibraryModule>`
   directly. A future helper `library_from_otp_root(path)`
   that walks an OTP installation and emits the library
   set is a natural extension; engineering reason for
   defer is that consumers usually have a project shape
   from `rizer-project` and can drive the discovery
   themselves.
3. **Inter-call-graph (`EE`) edges.** OTP's xref tracks an
   inter-module-call-graph that is finer than the simple
   `module_call_graph` we ship; specifically, it records
   call sites with line info for richer queries. v0.1
   sticks with the simpler edges; v0.2 with AST walking
   is the natural place for richer edges.

## Notes on design choices

- **Modules mode at v0.1.** The functions-mode analyses
  give richer insight (caller-callee edges, locals-not-used)
  but cost an AST walker. We split: v0.1 modules-mode
  ships now and is useful immediately; v0.2 layers
  functions-mode on top with `rizer-erl-ast` as a new dep.
  This is the same split OTP itself does internally
  (`do_modules_analysis/1` vs `do_functions_analysis/1`).
- **`FunctionId.arity: i32`.** Mirrors OTP's `-1` sentinel
  for variable arity. Using `Option<u32>` would type-encode
  the same information more cleanly but at the cost of
  matching OTP's wire shape less directly. The `i32`
  choice prioritises one-to-one correspondence with the
  oracle for v0.1 review-friendliness; revisit if the
  consumer surface earns a cleaner Rust type.
- **Library modules as explicit input.** OTP xref auto-
  loads via the code path; we put control in the
  consumer's hands so the same crate works for any
  rooted-on-disk BEAM corpus, including ones with no live
  OTP node.
- **No call-site / line-info reporting at v0.1.** That
  belongs in functions-mode where the AST gives line
  numbers. Modules-mode has no source-location information
  (ImpT is just an MFA list).
