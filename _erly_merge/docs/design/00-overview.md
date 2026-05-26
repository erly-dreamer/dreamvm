# 00: Overview

## Identity

`rizer` is the **production-grade Rust toolbox for BEAM tool
builders.** Primary audience: people writing static analysers,
deployment systems, observability agents, language servers,
forensic tools, custom RPC clients. Secondary audiences
(operators, language implementers, embedders) are served via
the tools the primary audience builds.

The full identity statement, the audience definition, and the
"see elsewhere for" pointers live in `../stewardship/README.md`.

## Vision

A composable toolbox of Rust crates for working with the BEAM
and BEAM-based languages. Each crate is small, focused, and
ready to be reached for in production-like scenarios within its
declared scope.

Composability matters more than feature breadth. Identity types
flow without conversion noise. Foundations do not impose a
runtime, framework, or pattern on their consumers. The
disciplines (`../stewardship/README.md`, the ADRs) are the
glue that keeps the ecosystem coherent as it grows. The thinking
framework for what to invest in lives in `03-axes-of-growth.md`.

## Why a separate ecosystem from `diarizer`

`diarizer` (`~/projects/diarizer`) is a static analyzer for the
BEAM languages. It is salsa-end-to-end, sync, single-application.
The disciplines that earned diarizer its quality (layered
architecture, ADRs, real fixtures, scope honesty) transfer
directly. The architectural choices (salsa coupling, sans-io-at-all-tiers
discipline, single canonical IR) do not.

`rizer` builds out a parallel ecosystem with foundation crates
that don't presume:

- which incremental engine the application uses (salsa is opt-in
  via adapter crates, ADR 0003).
- which runtime the application uses (protocols and codecs are
  sans-io per ADR 0002 / 0028; tokio is first-class at the
  adapter, pool, client, and node tiers).
- which IR the application uses (multiple representations are
  supported when consumers need them).

Code may be borrowed from diarizer as a starting point. The two
repos are not coupled; they are free to evolve independently and
will diverge.

## Future direction: `erly-` / `rizer-` split

The foundation crates currently ship under the `rizer-` prefix,
but their audience spans two roles:

- **Generic BEAM building blocks.** Usable by anyone building a
  Rust-side OTP-connected system: distributed caches,
  orchestration controllers, observability daemons, Rust-side
  OTP-equivalent applications. The dist protocol stack, RPC
  primitives, node participation, connection pool, discovery,
  anchor lifecycle primitive, cluster introspection toolkit,
  fan-out -- all domain-agnostic.
- **rizer / analysis-specific.** Static analysers, coverage
  live-control, language-server backends, deployment systems,
  forensic tools. These compose the generic building blocks with
  analysis-specific machinery.

The eventual direction is to split these into two crate
families: generic building blocks become `erly-` prefixed
crates; rizer / analysis-specific machinery stays `rizer-`. The
exact split (which crates go which way) and the work to rename
and restructure are out of scope for the current foundation
buildout. The decision is named here because it influences
design choices today.

**When in doubt, lean generic.** A design that could go either
generic-building-block-shaped or analysis-specific-shaped should
prefer the generic shape. The future split is cheaper if the
generic-side crates already have a shape that doesn't depend on
analysis use cases. Recent foundation-buildout work
(`rizer-anchor`, `rizer-dist-pool-blocking`, `rizer-cluster-strategy`,
`rizer-erldist*`, `rizer-rpc`, `rizer-node-blocking`,
`rizer-cluster-fanout`, and others) was scoped this way -- these
crates are positioned to become `erly-*` when the time comes,
without rework.

Forward-looking framing, not a commitment to timing. Pre-1.0,
renames are cheap; the rename will happen when a clear forcing
function appears -- a real external consumer of the generic
side, or a clear demarcation validated through the analysis
side.

## Tiers

The tier numbering is conventional. New tiers may be added; the
core idea is that lower tiers do not depend on higher ones, and
each tier is built on a settled-enough version of the tiers
below it.

The roadmap (`02-roadmap.md`) is the authoritative inventory and
sequencing. The tier sketch below is for orientation.

### Tier 1: identity foundation

- `rizer-symbols`: atoms, module refs, pids / refs / ports,
  node names.

### Tier 2: format readers

- `rizer-etf`: external term format (encode + decode).
- `rizer-beam-format`: IFF + chunks (`Dbgi`, `AtU8`, `ExpT`,
  `ImpT`, `Attr`, `CInf`, `Line`, `LitT`, `LocT`, `Type`,
  `Spec`, `Docs`).
- `rizer-erl-ast`: Erlang abstract format AST + parser.
- `rizer-cookie`: `~/.erlang.cookie` reader.
- `rizer-source` (anticipated): tree-sitter + rowan per language.
- `rizer-gleam-cache` (anticipated): Gleam build cache reader.

### Tier 3: project / build-tool, EPMD, smaller readers

- `rizer-project` (anticipated): Mix / rebar3 / Gleam discovery.
- `rizer-app-resource` (anticipated): `.app` / `.app.src`.
- `rizer-epmd`: port mapper client.
- `rizer-spec`: spec / type / callback parser.
- `rizer-beam-diff`: binary-level module diff.
- `rizer-appup`, `rizer-relup`, `rizer-release`.
- `rizer-crashdump`, `rizer-trace-events` (anticipated).

### Tier 4: protocol core, code model, signature diff

- `rizer-erldist`: distribution protocol (sans-io).
- `rizer-rpc`: typed RPC.
- `rizer-epmd-blocking`: sync adapter for EPMD.
- `rizer-spec-diff`: signature-level diff.
- `rizer-core-erlang` (anticipated): Core Erlang AST + lifter.

### Tier 5: protocol adapter, HCR primitives

- `rizer-erldist-blocking`: sync adapter for distribution.
- `rizer-code-server-model`: code server load/purge model.

### Tier 6+: cluster toolkit, HCR analyzer, applications

- `rizer-cluster`: process / app / ETS / system / trace introspection.
- `rizer-hcr-safety`: hot code reload compatibility analyzer.
- `rizer-explorer`: cluster CLI (validation app).
- `rizer-rollout` (anticipated): safe staged deployment.

### Salsa adapters

Adapter crates with a `-salsa` suffix land per ADR 0003 when a
real consumer needs them. Tokio adapter crates (`-tokio` suffix)
are now first-class per ADR 0028 and are on the roadmap from
Wave 2 onward. See `06-concurrency-direction.md`.

## Order of work

The phased plan with per-crate scope sketches lives in
`02-roadmap.md`. Summary:

1. **Foundations first.** `rizer-symbols`, then the format trio
   (`rizer-etf`, `rizer-beam-format`, `rizer-erl-ast`) plus
   `rizer-cookie`. Nothing above ships without these solid.
2. **Wire protocol next.** `rizer-epmd`, `rizer-erldist`,
   `rizer-rpc` (sans-io) plus a blocking adapter pair.
3. **Validate with a real app.** `rizer-cluster` toolkit and
   `rizer-explorer` CLI prove the foundation under non-trivial
   use before we layer more on top.
4. **HCR safety.** Primitives (`rizer-spec`, `rizer-beam-diff`,
   `rizer-spec-diff`, `rizer-appup`, `rizer-relup`,
   `rizer-release`) then the analyzer (`rizer-hcr-safety`).
5. **Source / static analysis.** Land only when an analyzer
   consumer demands them. `rizer-types` stays in diarizer until
   a second consumer materialises.
6. **Rollout.** `rizer-rollout` is the user-facing safe-deploy
   orchestrator, far enough out that we revisit its design when
   phases 5-7 land.

## Out of scope

The canonical non-goals list lives in
`../stewardship/README.md`.

The summary of "we will decline this": backwards compatibility
before 1.0; crates.io publication before a real second
consumer; universal coverage of OTP; async runtime in foundation,
protocol, or codec crates (tokio is welcome at the adapter /
pool / client / node tiers per ADR 0028); DoS-proofness;
consuming Dialyzer PLTs;
shelling out to Erlang for analysis (project-layout introspection
is a separate axis).
