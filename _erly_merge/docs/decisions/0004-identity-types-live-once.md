# 0004: Identity types live in one foundation crate

Status: Accepted (amended by ADR 0011 for consolidation sweeps)
Date: 2026-05-07

## Context

A toolbox-of-crates ecosystem succeeds or fails on whether types
flow between crates without conversion noise. The most-shared
types are identity types: atoms, module references, term
identifiers, file ids.

If `erly-etf::Atom`, `erly-beam-format::Atom`, and
`erly-erldist::Atom` are three different types, every consumer
that combines crates writes glue. The toolbox feel collapses into
a glue-code feel.

The sister project `diarizer` arrived at `CoreSymbol` and per-language
atom types after some accretion. Identity types accreted in three
places before being unified. We have the benefit of hindsight.

## Decision

A single crate, initially named `erly-symbols`, owns identity
types used across multiple crates:

- `Atom`: a hash-consed Erlang atom (latin1 / utf8). The single
  representation used by `erly-etf`, `erly-beam-format`, and
  the protocol crates.
- `ModuleRef`: a cross-language module reference. Carries enough
  to distinguish Erlang `foo`, Elixir `Elixir.Foo`, and Gleam
  `foo/bar`.
- `Pid`, `Ref`, `Port`: distribution-protocol identities.
- Other identities as the need arises across more than one crate.

Rules:

- A crate that wants to define a "kind of atom" or "kind of
  module reference" updates `erly-symbols`, it does not fork.
- `erly-symbols` is at layer 1 and depends only on `std`. It
  has no salsa, no tokio, no thiserror dependency it doesn't
  need.
- Identity types are designed to be cheap to hash and clone:
  they may intern internally, but that is an implementation
  detail.
- `erly-symbols` types are `Send + Sync + 'static`. They do
  not carry any lifetime that ties them to a database or a
  parse session.

## Consequences

- Crates compose cleanly: a `Term` from `erly-etf` carrying an
  `Atom` slots directly into a `MessageBody` in `erly-erldist`.
- One crate becomes a coordination point. Changes to identity
  types ripple to every consumer; this is correct, but it
  means changes need care.
- A foundation crate with a small, stable surface that everyone
  depends on. This is fine and intentional; it is the cost of
  composability.
- We don't get to "this crate's atom carries provenance, this
  one doesn't" trivially. If provenance varies, it lives in a
  side-table on the crate that needs it, keyed on the shared
  identity.
