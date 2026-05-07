# 0003: Salsa is opt-in

Status: Accepted
Date: 2026-05-07

## Context

The sister project `diarizer` is built on Salsa end-to-end:
foundational types are interned in Salsa, foundational traits
extend `salsa::Database`, parse functions are `#[salsa::tracked]`.
This is correct for diarizer, which is a salsa-incremental
analyzer.

It is not correct for `rizer`. Many anticipated consumers of
foundation crates have nothing to do with incremental analysis:

- A one-off CLI that reads a `.beam` and dumps its chunks does
  not want salsa's compile-time machinery.
- A cluster-introspection tool that connects to a node, fetches
  state, and exits has no use for memoization.
- A REPL or scripting layer that wants to poke at terms gains
  nothing from a tracked-fn pipeline.

If foundations require salsa, every consumer pays the cost.

## Decision

Foundation crates expose plain types and plain functions. They
have no `salsa` dependency. Concretely:

- `rizer-etf::Term` is a plain enum. There is no
  `#[salsa::interned]` `Term` in this crate.
- `rizer-beam-format::ParsedBeam` is a plain struct. Parsing is
  a plain function `parse(bytes: &[u8]) -> Result<...>`.
- `rizer-symbols` defines plain identity types (`Atom`,
  `ModuleRef`).

Salsa wiring lives in adapter crates with the suffix `-salsa`:

- `rizer-beam-format-salsa` defines a Salsa input keyed on a path
  and a tracked `parse_beam` query that wraps the plain parser.
- `rizer-source-salsa` does the same for the source crate.
- Other foundation crates get their own `*-salsa` adapter as
  consumers demand it, not speculatively.

The salsa version is pinned at the workspace level when the first
adapter lands. We use the modern (0.26+) attribute API, not the
legacy `#[salsa::query_group]` pattern.

## Consequences

- Foundation crates compile faster, with smaller dependency
  closures, and are usable from any context.
- Consumers who do want salsa get it via a thin adapter; they do
  not pay for the abstraction twice.
- Two crates per foundation that wants Salsa integration is more
  surface area than one. The split is justified by the consumer
  diversity; speculative `*-salsa` crates without a real consumer
  are deferred.
- Identity types in foundation crates must be cheap to hash and
  clone (since downstream salsa interns will key on them). They
  cannot themselves carry a `'db` lifetime.
