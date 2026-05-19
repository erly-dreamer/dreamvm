# 0014: Serde adoption policy

Status: Accepted
Date: 2026-05-10

## Context

`rizer-crashdump-inspector` (a tool in the rizer-tools project)
is the first non-test consumer of the rizer toolbox to want
`serde::Serialize` / `serde::Deserialize` on rizer's public types.
Its needs:

- JSON output of a `CrashDump` (engine -> CLI / TUI)
- An owned form of the borrowed `CrashDump<'a>` so the engine
  outlives the mmap that backed the parse

Two non-obvious questions follow:

1. **Where does the derive live?** Three shapes are plausible.
   - **Optional `serde` feature on each crate.** Each crate that
     wants serde declares `[features] serde = ["dep:serde"]` and
     applies `#[cfg_attr(feature = "serde", derive(...))]` to its
     public types. Off by default.
   - **Adapter crate per origin crate** (e.g.
     `rizer-symbols-serde`). The same shape ADR 0003 takes for
     salsa: keep the foundation crate dep-light; bolt on the
     opinionated layer in a sibling crate.
   - **Workspace-wide `rizer-serde` adapter.** One crate
     re-exports newtype wrappers around foundation types, all
     deriving serde.
2. **What about types with construction invariants?** Identity
   types in `rizer-symbols` validate at construction:
   `NodeName::from_str` enforces `name@host`; `Atom::from_str`
   enforces non-empty. Direct `derive(Deserialize)` skips those
   invariants -- you can deserialize a `NodeName` from a string
   that has no `@` and end up with a value the constructor would
   have rejected.

These are workspace-shape questions, not single-crate questions.
Answering them once protects the toolbox from drift.

## Decision

**Optional `serde` feature on each crate that needs it.** The
feature is named `serde`, off by default, and adds an optional
`serde` dep + `#[cfg_attr(feature = "serde", derive(...))]` on
public types. No `*-serde` adapter crates.

**Construction invariants are preserved on deserialize.** Types
that validate at construction must use `#[serde(try_from = "...")]`
(or equivalent) so the validating constructor runs during
deserialization. Direct `#[derive(Deserialize)]` is acceptable
only when the only invariant is the type's structural shape
(e.g. a struct of `u32` fields where any combination is valid).
Each crate's scope doc names the validating-constructor mapping
where it applies.

**Adapter crates remain reserved for opinionated runtime
behaviour** -- ADR 0003's salsa pattern, where a separate
library is in play and the adapter crate carries the dep so
the foundation crate stays dep-light. Serde's derive does not
warrant an adapter crate: the dep is a feature flag, not a
runtime opinion, and forcing every consumer through an adapter
re-export multiplies module paths without buying isolation.

The selection rule for direct-derive vs `try_from`:

- Direct-derive: type's structural shape is its only invariant.
  Examples: `MfaArgs`, `MemoryInfo`, `EtsKind`,
  `MapData::Flat { keys, values }`.
- `try_from`: type carries a validation step at construction.
  Examples: `NodeName` (`name@host`), `Atom` (non-empty),
  `Pid::new` (any `creation` per ADR 0012), `Port::new`,
  `Reference::new`.

The selection rule for which crates carry a `serde` feature:

- Foundation and format crates that publish typed projections
  consumers want to round-trip: yes, when a real consumer
  surfaces the need.
- Protocol crates: yes when the protocol wire form has a useful
  diagnostic / persisted-trace projection consumers want
  (`rizer-trace-events`'s shape).
- Application crates: their call.

Adoption order: as `serde`-wanting consumers surface, each crate
adds its feature. No retroactive sweep. The first crates carrying
the feature under this ADR are `rizer-symbols` and
`rizer-crashdump`, driven by `rizer-crashdump-inspector`'s JSON
output and owned-conversion needs.

## Consequences

**Gains.** Consumers serializing a `CrashDump` to JSON do not have
to reimplement a parallel owned-and-serializable shape (which
`rizer-crashdump-inspector`'s `convert.rs` previously was). The
feature is opt-in, so consumers that do not want the dep do not
pay for it. Validation invariants on identity types survive a
deserialize round-trip, eliminating a class of "the type guarantees
this but the deserialized value violates it" bugs.

**Costs.** Each public type in a `serde`-feature crate carries a
`#[cfg_attr(feature = "serde", derive(...))]` line, which is
reader-cost. Types with `try_from` derive carry a
`#[cfg_attr(feature = "serde", serde(try_from = "..."))]` line
and a parallel "shadow" type (`Pid` and `PidRepr`, where `PidRepr`
is the four-field struct that `Pid` `TryFrom`s). The shadow type
is genuine duplication with a real reason: the parsed shape
expresses what is on the wire / in the file; the validating type
expresses what is constructible.

**Forecloses.** A future consumer that wants Serialize/Deserialize
in a foundation crate without paying the optional-feature cost
will need to argue against this ADR. The ADR is the precedent
that says no: features are how rizer keeps foundation crates
dep-light by default. Adapter crates remain available for
runtime-opinionated layers (salsa, async runtimes) and not for
serializer choices.

A future consumer wanting a different serializer (`bincode`,
`postcard`, `rkyv`) re-asks the same shape question this ADR
answered: optional feature, off by default, validating
constructors honoured. The pattern is reusable.

## Notes

The borrowed `CrashDump<'a>` shape stays as it is. A consumer
wanting an owned form holds the parsed bytes alive (the mmap
pattern `rizer-crashdump-inspector` uses) or runs
`#[derive(Serialize, Deserialize)]` on a separate owned shape
of its own. The format crate is not the right place to define
that owned shape; it varies per consumer (which fields they
care about, whether they want flat or nested JSON, whether they
elide or include the section index).
