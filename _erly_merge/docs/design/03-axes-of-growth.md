# 03: Axes of growth

The roadmap (`02-roadmap.md`) sequences the next few phases of
work. This doc describes the *axes* along which the ecosystem
grows over the long run, and how those axes interact. It is a
thinking framework, not a commitment to do anything in particular.

The point of having this doc: when someone (the maintainer, an
agent, a future contributor) proposes a new crate, the question
"does this earn its place?" decomposes into "which axis does it
expand?", "is the axis already at the depth this proposal
demands?", and "is there an application that needs this depth
right now?" Without the framework, every proposal is debated on
its own merits and we lose the macro picture.

## The eight axes

`erly` grows along eight roughly orthogonal axes. Depth on one
does not force depth on another, but the most interesting tools
live at the intersections.

### 1. Format coverage

Reading and writing the binary formats the BEAM ecosystem
defines.

- **Started:** ETF, BEAM IFF, BEAM chunks, Erlang abstract format,
  cookie file.
- **Long tail:** DETS, mnesia table dumps, disk_log, dbg / trace
  binary, crash dumps, fprof / cprof / eprof outputs, JIT code
  chunks (OTP 24+), HiPE native code (legacy), release tarballs,
  `.app` / `.app.src` / `.config` / `.relup` / `.appup`, TLS dist,
  HTTP dist, the ports protocol.
- **Ceiling:** bounded -- there are only so many formats OTP
  defines. The bound is large and the long tail matters because
  users will eventually hit every one of them.
- **Catalysing:** pairs naturally with axis 8 (time-shape). Once
  you can read a format, you can diff two artefacts in that
  format.

### 2. Identity and semantic depth

The ontology of "things in the BEAM mental model" beyond bare
identifiers.

- **Started:** atoms, module references.
- **Anticipated:** pids, refs, ports, node names. Then records,
  behaviours, supervision child specs, mnesia table specs, ETS
  table specs, gen_statem state names, gen_server callback
  signatures, supervisors-as-trees-of-specs,
  applications-as-graphs-of-supervisors.
- **Ceiling:** bounded -- the OTP ontology is finite, deep but
  enumerable. About as deep as Smalltalk's: lots of meta-objects.
- **Catalysing:** pairs with axis 4 (static analysis). Richer
  identity makes richer analyses possible.

### 3. Type-system depth

Type theories applied to BEAM code.

- **Started:** `erly-types` (set-theoretic BDD lattice, ADR 0027).
- **Anticipated:** set-theoretic types (port-when-forced),
  gradual types, Hindley-Milner subset for Gleam. Beyond that,
  plausibly: refinement types, effect types ("does this
  function I/O? send messages? mutate ETS?"), session types for
  protocol verification, mailbox types, capability types, cost
  types tracking Erlang's reduction-based preemption budget.
- **Ceiling:** essentially unbounded -- types is an open research
  frontier and we do not get to pretend otherwise.
- **Discipline:** apply the tool-builder test; a notional
  consumer profile is sufficient. A named external consumer is
  not required -- waiting for one means the pieces are absent
  when tool builders look for them, so they write their own.
  The complexity bar is real (each type system extension can be
  a research project); scope each crate narrowly and sequence
  dependencies carefully.
- **Catalysing:** pairs with axis 4 (static analysis) and with
  HCR safety analysis applications.

### 4. Static analysis breadth

The variety of analyses performed on lifted IR.

- **Started:** `erly-spec`, `erly-spec-lower`, `erly-types`,
  `erly-types-stdlib`, `erly-beam-diff` (all Status: ready).
  Callgraph / typesig / dataflow remain deferred until a
  concrete analyser consumer wires onto the substrate.
- **Anticipated:** callgraph, typesig, dataflow as core. Beyond
  that: liveness, reaching definitions, escape analysis, effect
  analysis, mutation analysis, concurrency / race detection,
  mailbox analysis, termination, information flow / taint, cost
  analysis, complexity bounds, dead code, cohesion metrics,
  anti-pattern detection, behavioural-conformance checking.
- **Ceiling:** unbounded. Each analysis is a thing someone could
  write a thesis on.
- **Discipline:** like axis 3, apply the tool-builder test.
  A notional consumer profile (linter builder, dead-code finder,
  migration tool author) is the bar, not a named external
  consumer. Scope narrowly; the analysis axes are where scope
  creep is most tempting and most expensive.
- **Substrate observation (Wave 5):** the `erly-cover-blocking`
  form-patch buildout incidentally laid most of the plumbing a
  mutation-testing crate (`erly-mutate`, notional) would need:
  `erly-erl-rewrite`'s `Instrument` pass + the `Custom` bump
  template, `erly_erl_ast::print_module`'s round-trip-faithful
  source emission, and the companion's peer-side compile-and-load
  (`cover_instrument`). Mutation testing is "apply a small AST
  mutation -> recompile + reload -> observe whether the test suite
  still passes" -- the same rewrite-print-load loop, with a
  mutation operator in place of a counter bump and a test-runner
  in place of a counter survey. The cost dropped sharply; what is
  still missing is the mutation-operator set and the test-runner
  integration (itself out of scope for `erly-cover-blocking`). Recorded as an
  axis observation, NOT a roadmap promotion -- there is no consumer
  yet, and "the substrate is cheap now" is not the tool-builder
  test. Promote if a consumer profile (a mutation-testing tool
  builder) surfaces.

### 5. Cluster operations

What you can do *with* a running BEAM cluster from outside it.

- **Started:** `erly-cluster`, `erly-cluster-blocking`,
  `erly-cluster-tokio`, `erly-cluster-fanout`,
  `erly-cluster-mutate`, `erly-cluster-strategy`
  (all Status: ready).
- **Anticipated:** beyond shipped introspection: code
  distribution (push code to nodes), cluster formation,
  topology management, process migration, leader election,
  CRDT primitives, lock services, distributed pub/sub, split-
  brain detection, transaction coordination.
- **Ceiling:** large, but we deliberately stop short. "Read
  deeply, write narrowly" is the stewardship line. We will not
  become `partisan` / `khepri` / `riak_core` -- that is a
  different project with different constraints.
- **Catalysing:** pairs with axis 8 when comparing live cluster
  state to a candidate deployment.

### 6. Forensics and post-mortem

Analysing artefacts produced by a BEAM that has died, paused, or
been profiled.

- **Started:** `erly-crashdump`, `erly-dets`, `erly-disk-log`,
  `erly-fprof`, `erly-eprof`, `erly-cprof`, `erly-msacc`,
  `erly-ttb`, and their `-blocking` / `-tokio` siblings
  (all Status: ready).
- **Anticipated:** beyond shipped formats: heap dumps,
  system_monitor events, IO traces, dist traffic captures,
  log file formats.
- **Ceiling:** bounded -- finite list of OTP-produced artefacts.
  Each has its own quirks and version drift, but the list itself
  does not grow except at the rate OTP adds new tools.
- **Self-contained:** does not catalyse other axes much; mostly
  consumed by application-tier tools that present forensic
  data to users.

### 7. Source-level tooling

Working with Erlang / Elixir / Gleam source text rather than
compiled artefacts.

- **Started:** `erly-source`, `erly-edoc`, `erly-exdoc`,
  `erly-elixir-quoted`, `erly-elixir-dbgi`, `erly-elixir-spec`,
  `erly-behaviours`, `erly-project`, `erly-project-lock`,
  `erly-project-probe`, `erly-erl-ast`, `erly-erl-rewrite`,
  `erly-core-erlang`, `erly-gleam-cache` (all Status: ready).
- **Anticipated:** tree-sitter wrappers, rowan trees per language,
  pretty-printers, formatters compatible with existing tools
  (erlfmt, mix format, gleam format), refactoring primitives
  (rename, extract, inline), code-action generation, quick-fix
  engines, suggestion engines, doc-comment parsers (EDoc, ExDoc,
  Gleam doc), literate-code extraction.
- **Ceiling:** bounded by what existing tools already do well. We
  do not compete with `erlfmt`; we provide primitives for tools
  that need source manipulation as a building block.
- **Discipline:** before adding to this axis, check whether the
  existing tool ecosystem already covers it well. Reach down here
  only when a tool builder needs primitives we cannot get from
  elsewhere.

### 8. Time-shape and history

Comparing artefacts across two points in time, or across many.

- **Started:** none.
- **Anticipated:** binary-level module diff (HCR safety primitive),
  signature-level diff, full module-history walking across git
  revisions, API surface evolution tracking, spec drift over OTP
  versions, dependency-stability checking.
- **Ceiling:** unbounded but cheap -- this axis emerges naturally
  once axes 1 and 2 are solid; each new "thing we can read" gives
  us a "thing we can diff" almost for free.
- **Catalysing:** consumes axis 1 directly. HCR safety, library-
  stability auditing, and migration tooling all pull on this.

## Topology: how the axes interact

Three asymmetries shape what the eventual ecosystem looks like.

### Foundation axes asymptote; application axes do not

Axes 1, 2, and 6 are bounded. Format coverage stops growing once
we cover the formats. Identity types stabilise. Forensic artefact
formats stabilise. *Foundation work asymptotes.* New foundation
crates per year decrease over time; we run out of foundation.

Meanwhile, application crates can multiply forever -- every new
tool idea is a new app crate, and tool ideas do not run out.

The ecosystem's growth pattern shifts from foundation-heavy to
application-heavy as time goes on. The steward's job changes
accordingly: early, we invest in disciplined foundation work;
later, we invest in keeping foundations stable while applications
multiply on top.

### Cross-axis composition is where the toolbox claim lives

A tool that does static analysis on a BEAM is fine. A tool that
does static analysis (axis 4), fetches the running cluster's
state (axis 5), and uses both to verify a deployment (axis 8) is
*only possible* because the foundation lets the three signals
compose. Hot code reload safety analysis is the canonical example:
it pulls on axes 1, 2, 3, 4, 5, and 8 simultaneously.

The toolbox feel is real precisely when our APIs make this
composition trivial -- when `erly-cluster` and `erly-beam-format`
use the same `Atom`, the same `ModuleRef`, the same diagnostic
shape, with no glue code at the boundaries. ADR 0004 (identity
types in one place) is the load-bearing decision that protects this.

Lose composition and we are a collection of crates, not a
toolbox.

### Some axes catalyse each other; others are self-contained

- Axis 1 (formats) -> axis 8 (time-shape): once you can read a
  thing, you can diff two of them.
- Axis 2 (identity) -> axis 4 (static analysis): richer identity
  unlocks richer analyses.
- Axis 3 (types) -> applications (HCR safety, refactoring,
  migration): better types unlock better tools.
- Axis 5 (cluster operations) is mostly self-contained.
- Axis 6 (forensics) is mostly self-contained.
- Axis 7 (source tooling) is mostly self-contained, since the
  source ecosystem is largely served by existing tools.

Depth on the catalysing axes pays compound interest; depth on
the self-contained axes pays linear interest. Worth weighing
when prioritising.

## Load-bearing infrastructure across axes

Some investments do not belong to any one axis but underpin
all of them. They are persistent commitments, not one-time
projects.

- **Identity types** (`erly-symbols`). The single substrate
  every other crate references. ADR 0004 codifies it.
- **Real-fixture corpus.** Compiled BEAM bytes across OTP
  versions, captured ETF blobs, captured distribution
  sessions, captured trace events. Lives next to the
  fixture-generation tooling (`erly-fixtures`-style).
- **Differential test harness.** A test-only mechanism for
  spinning up a real OTP subprocess, used to validate format
  and protocol crates. Lands alongside the first crate that
  needs differential testing.
- **Diagnostic data model.** A shape every analysis-shaped
  output can produce; consumed by application-tier renderers.
  Anticipated, lands when an analyser needs it.
- **Disciplines: layered architecture, ADRs, scope docs, real
  fixtures, differential tests, sans-io foundations.** Codified
  in stewardship and the existing ADRs. Not crates; equally
  load-bearing.

When in doubt between funding the next shiny application crate
and funding cross-axis infrastructure, fund the infrastructure.
The toolbox claim cashes in on it every time.

## Steward observations

Three things the framework keeps surfacing:

**Resist axis-bloat without an application.** Every axis tempts
speculative expansion. The discipline is the same one we
already have: no crate without a consumer. The steward's job is
to actually use the rule when temptation hits, which is harder
than writing it down. The catalysing-vs-self-contained
distinction helps: a self-contained axis with no consumer is
essentially never worth speculative work, while a catalysing
axis with no consumer might still pay back via what it unlocks
on adjacent axes.

**Watch for emergent capabilities.** Sans-io foundations plus
WASM-compatible deps means we accidentally enable browser-side
BEAM inspection. Differential testing against OTP means we
accidentally produce a BEAM-correctness oracle. These are the
gifts of disciplined design, and the steward should *notice*
them and either lean into them or document them as intentional
in `by-design.md`.

**The ecosystem's eventual shape is an invariant, not a
feature list.** Small composable crates, identity-once, sans-io
at the bottom, application demand pulling specific axes deeper.
If we hold the invariant, the catalogue can grow large in any
direction without losing coherence. If we lose the invariant,
no amount of catalogue growth makes us a toolbox.

**Phase 2 confirmed two predictions and resisted one
expansion.** (1) The axis 1 -> axis 8 catalysing prediction
("once you can read a thing, you can diff two of them") is now
on track: phase 2 closed with the read side of BEAM, ETF,
absform, and cookies; phase 6's diff primitives (`erly-beam-diff`
and others) inherit those readers nearly free. (2) Identity-types-live-once (ADR 0004) cashed in
repeatedly: `erly-etf::Term` carries
`erly_symbols::Atom`/`Pid`/`Port`/`Ref` directly,
`erly-beam-format` reuses the same `Atom` for its atom table,
`erly-cookie::Cookie` newtype wraps an `Atom`, and
`erly-erl-ast` consumes ETF terms carrying those same atoms.
Zero conversion glue across the phase. (3) Axis-3/4 expansion
into `erly-erl-ast`'s scope was successfully resisted: the
scope doc out-of-scopes type inference and subtyping with
explicit pointers to phases 6 and 10. The brake worked.

## Runtime axis

A new crate at I/O-adapter tier or above belongs to either
the blocking or tokio runtime. Sans-io tiers are runtime-
neutral. When proposing a new capability or host:

- Codec / state machine: sans-io. No suffix.
- Client crate: ships as `-blocking` AND `-tokio` siblings
  per ADR 0029.
- Pool / node / host: ships in both runtime variants per
  ADR 0028 + ADR 0031.

Single-runtime proposals (e.g. "build only `erly-X-tokio`,
skip the `-blocking` sibling") are weighed against the
consumer-profile asymmetry: short-lived tools and CLIs need
blocking; high-perf services and observers need tokio. Pre-
emptive single-runtime choices are usually wrong; ship both
or defer the second runtime with an explicit deferral
rationale.

## When to revisit this doc

- When a proposed crate does not fit any of the eight axes.
  Either the axis list is incomplete (update this doc) or the
  proposal is not a fit.
- When the framework starts misleading rather than clarifying
  decisions. A framework is a tool; if it stops earning its
  place, retire it.
- When an axis we thought was bounded turns out not to be (or
  vice versa). The bounded / unbounded labels are working
  hypotheses.
