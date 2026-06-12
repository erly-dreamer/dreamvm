# dreamvm-types

Status: ready
Milestone: v0.4 (B1)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

A flat, `Copy` `Type` lattice bridging `dreamvm-term`'s runtime `Repr`
variants to the static type information consumed by `dreamvm-jit-cranelift`
(v0.4 C1).

The crate exports `pub enum Type` -- a flat, `Copy + Eq + Hash` enum covering
every BEAM term shape the JIT needs to distinguish -- and four lattice
operations:

- `classify(term)` -- maps a runtime `Term` to its most precise `Type`.
- `meet(a, b)` -- type intersection (narrows to the more specific).
- `join(a, b)` -- type union (widens to the smallest covering type).
- `satisfies(term, ty)` -- membership test: does `term` inhabit `ty`?

`Type` is designed for JIT guard tables: flat descriptors storable directly
without an arena. This is the key difference from erly-types' BDD-based
arena lattice, which is right for set-theoretic type inference but not for
per-call JIT specialisation guards.

The crate does NOT depend on erly-types at runtime and does NOT provide a
guard-entry table. Guard wiring (MFA pattern -> expected type signature) is
handled inline by `dreamvm-jit-cranelift` via its deopt mechanism.

## Scope (v0.4 deliverable)

Per plan.md B1: standalone `Type` lattice for JIT type guards.
Consumed by `dreamvm-jit-cranelift` (C1).

### v0.4 deliverable

- `pub enum Type` covering all `Repr` variants the Tier 1 JIT needs to
  distinguish, plus `Any` (top) and `None` (bottom).
- `classify` -- total mapping from `Term` to the most precise `Type`.
- `meet` and `join` -- lattice intersection and union.
- `satisfies` -- membership predicate for JIT guard evaluation.
- Unit tests covering all lattice operations and `classify` arms,
  plus an invariant test asserting `satisfies(t, classify(t))` for every
  `Repr` arm.

### Deferred from v0.4 scope

- **Tier 2 type specialisation.** Type-guarded specialised code paths
  (polymorphic inline caches, guard-tree generation) are v0.6-CONTINGENT
  (perf bar). **Go/no-go DECIDED: DEFER, substrate-first (ADR 0017).**
  With the bar MEASURED (4/5 workloads FAIL; root cause = the 56-byte
  boxed `Term`, ADR 0013) and C BEAM's own JIT (BeamAsm) shown to buy
  only ~2x -- far short of DREAM's 17x-1500x gap -- this consumer is
  pursued only *after* the substrate wins (narrow-`Term`, multi-scheduler,
  dispatch-loop) land and the bar is RE-MEASURED, and only if a workload
  still misses 1.5x with a dispatch-attributable residual. Full reasoning
  + trigger + Tier 2 definition in ADR 0017
  (`docs/decisions/0017-jit-tier2-scope.md`); summary in
  `docs/crates/dreamvm-jit-cranelift.md` *JIT Tier 2 trigger -- DECIDED*.

## Out of scope

### Out of domain

- JIT code generation. That lives in `dreamvm-jit-cranelift`.
- Term representation changes. `Repr` variants live in `dreamvm-term`.
- Guard-entry table (MFA pattern -> type signature mapping). The JIT
  handles guards inline via its deopt mechanism; no separate table is
  needed or built here.

### Deferred (with engineering reason)

- **Atom-generation field in specific-atom guards.** `Type::Atom { specific:
  Some(idx) }` stores only the raw atom-table index, not the generation
  counter. That is sufficient today because `satisfies` already rejects
  untabled atoms (generation == `UNTABLED_GEN`) and live atom-slot recycling
  is not yet wired (it exists only as a `free_for_test` hook, not in the live
  GC path). Once atom-slot recycling moves from that test hook into the live
  GC path, a specific-atom guard keyed on index alone will be unable to
  distinguish "the original atom at slot N" from "a different atom that later
  reused slot N." At that point `Type::Atom` must be widened to carry the
  generation. Trigger: when atom-slot recycling enters the live GC path.

## Test strategy

- Unit tests for each `classify` arm (`Repr::Int`, `Float`, `Atom`,
  `Ref`, `Fun`, `Port`, `Resource`, `Pid`, `Tuple`, `Map`, `HamtMap`,
  `Nil`, `Cons`, `Binary`, `BigInt`, `NonValue`, `MatchContext`).
- Invariant test: for one representative constructed term per `classify`
  arm, `satisfies(&term, &classify(&term))` holds. This documents the
  classify/satisfies contract and catches divergence between the two
  functions.
- Unit tests for `meet`, `join`, and `satisfies` covering the lattice
  laws (identity, absorption, range overlap, constraint conflict,
  any/none sentinel behaviour, and the untabled-atom slot-0 guard).
- No differential oracle needed: type classification is DREAM-internal
  (not BEAM-observable behaviour per ADR 0008).

## Runtime stance

Pure data adapter; no I/O, no async. Per ADR 0002.

## Dependencies

- `dreamvm-term` (path dep). `Repr`, `Term`.
- `num-bigint` (workspace dep, dev-dependency only, for bignum test fixtures).

## Definition of done (v0.4 B1)

- `Type` enum + lattice operations implemented. DONE.
- `classify`, `meet`, `join`, `satisfies` unit-tested (all `Repr` arms
  covered, classify/satisfies invariant test present). DONE.
- Scope doc at `Status: ready`. DONE.
- `cargo fmt --check`, `cargo clippy -p dreamvm-types`, `check-layers`,
  `cargo test -p dreamvm-types` all green. DONE.

## Resolved questions

- **erly-types consumption shape (resolved at B1).** erly-types exposes
  a BDD-based arena lattice (`TypeCtx` + `Type` as a `u32` arena index).
  That shape is right for set-theoretic type inference but not for a JIT
  guard table, which needs flat `Copy` descriptors storable without an
  arena. B1 defines `Type` from scratch against `dreamvm-term::Repr`.
  The `Type` enum is `Copy + Eq + Hash` and does not depend on erly-types
  at compile time. The erly-types lattice is referenced conceptually
  (integer range bounds, the any/none top/bottom discipline) but not as
  a runtime dependency.
