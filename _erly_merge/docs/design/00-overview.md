# 00: Overview

## Vision

A composable toolbox of Rust crates for working with the BEAM
and BEAM-based languages. Each crate is small, focused, and
ready to be reached for in production-like scenarios within its
declared scope.

Composability matters more than feature breadth. Identity types
flow without conversion noise. Foundations do not impose a
runtime, framework, or pattern on their consumers. The
disciplines (`docs/stewardship/README.md`, the ADRs) are the
glue that keeps the ecosystem coherent as it grows.

## Why a separate ecosystem from `diarizer`

`diarizer` (`~/projects/diarizer`) is a static analyzer for the
BEAM languages. It is salsa-end-to-end, sync, single-application.
The disciplines that earned diarizer its quality (layered
architecture, ADRs, real fixtures, scope honesty) transfer
directly. The architectural choices (salsa coupling, async ban,
single canonical IR) do not.

`rizer` builds out a parallel ecosystem with foundation crates
that don't presume:

- which incremental engine the application uses (salsa is opt-in
  via adapter crates, ADR 0003).
- which runtime the application uses (protocols are sans-io,
  ADR 0002).
- which IR the application uses (multiple representations are
  supported when consumers need them).

Code may be borrowed from diarizer as a starting point. The two
repos are not coupled; they are free to evolve independently and
will diverge.

## Tiers

The tier numbering is conventional. New tiers may be added; the
core idea is that lower tiers do not depend on higher ones, and
each tier is built on a settled-enough version of the tiers
below it.

### Tier 0: identity and conventions

- `rizer-symbols`: atoms, module references, terms-as-identity.
- The conventions in `docs/`.

### Tier 1: formats

- `rizer-etf`: Erlang external term format (encode + decode).
- `rizer-beam-format`: IFF + chunks (`Dbgi`, `AtU8`, `ExpT`,
  `ImpT`, `Attr`, `CInf`, `Line`, `LitT`, `LocT`, `Type`,
  `Spec`, `Docs`).
- `rizer-source`: tree-sitter + rowan trees per language.

### Tier 2: project introspection and salsa adapters

- `rizer-project`: Mix / rebar3 / Gleam project layout.
- `rizer-beam-format-salsa`: salsa input + tracked parser.
- `rizer-source-salsa`: salsa input + tracked parser.

### Tier 3: protocol

- `rizer-epmd`: port mapper client.
- `rizer-erldist`: sans-io distribution state machine.
- `rizer-rpc`: typed `rpc:call` shape over `rizer-erldist`.

### Tier 4: code model

- `rizer-core-erlang`: Core Erlang AST + parser.

### Tier 5: types and analysis

- `rizer-types`: set-theoretic lattice (only when a second
  consumer beyond diarizer exists; until then the lattice
  lives in diarizer).
- `rizer-callgraph`, `rizer-typesig`, `rizer-dataflow`, ... as
  application demand pulls them in.

### Tier 6: applications

- `rizer-hcr-safety`: hot code reload compatibility checking.
- `rizer-observer`: cluster introspection and monitoring.
- Other applications as they emerge.

## Order of work

1. **Foundations first.** `rizer-symbols`, `rizer-etf`,
   `rizer-beam-format` are the load-bearing zero of the stack.
   Nothing ships above these without them being solid.
2. **Cluster path.** `rizer-epmd`, `rizer-erldist`, `rizer-rpc`
   unblock observability and HCR work.
3. **Application demand pulls the rest.** We do not
   speculatively build analysis crates without an application
   that needs them. `rizer-types` stays in diarizer until a
   second consumer materialises.

## Out of scope

The canonical non-goals list lives in
`../stewardship/README.md`.

The summary of "we will decline this": backwards compatibility
before 1.0; crates.io publication before a real second
consumer; universal coverage of OTP; async runtime in foundation
or protocol crates; DoS-proofness; consuming Dialyzer PLTs;
shelling out to Erlang for analysis (project-layout introspection
is a separate axis).
