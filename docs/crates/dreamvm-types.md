# dreamvm-types

Status: ready
Milestone: v0.4 (B1)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Bridges `dreamvm-term`'s runtime `Repr` variants to the static type
information consumed by `dreamvm-jit-cranelift` (v0.4 C1). Provides
the type-tag enumeration and the guard-entry table that lets the JIT
emit specialised code paths for known-typed values without runtime
dispatch overhead.

The erly-types adapter maps erly's canonical type descriptors to the
JIT's expected operand types, keeping the identity-once discipline
(ADR 0004): DREAM wraps erly's types rather than redefining them.

## Scope (v0.4 deliverable)

Per plan.md B1: erly-types adapter for JIT type-guarded entries.
Consumed by `dreamvm-jit-cranelift` (C1).

### v0.4 deliverable

- `TypeTag` enum covering the `Repr` variants the Tier 1 JIT
  needs to distinguish at code-generation time.
- Guard-entry table mapping MFA patterns to expected type signatures.
- Adapter from `dreamvm-term::Repr` to `TypeTag` (runtime side).
- Adapter from erly type descriptors to `TypeTag` (source side).
- Unit tests exercising each mapping rule.

### Deferred from v0.4 scope

- **Tier 2 type specialisation.** Type-guarded specialised code paths
  (polymorphic inline caches, guard-tree generation) are v0.6-CONTINGENT
  (perf bar) per the Tier 2 timing decision at C1.

## Out of scope

### Out of domain

- JIT code generation. That lives in `dreamvm-jit-cranelift`.
- Term representation changes. `Repr` variants live in `dreamvm-term`.

## Test strategy

- Unit tests for each `Repr -> TypeTag` mapping rule.
- Property test: round-trip `TypeTag -> Repr -> TypeTag` is identity.
- No differential oracle needed: type classification is DREAM-internal
  (not BEAM-observable behaviour per ADR 0008).

## Runtime stance

Pure data adapter; no I/O, no async. Per ADR 0002.

## Dependencies

- `dreamvm-term` (path dep). `Repr`, `Term`.
- `num-bigint` (workspace dep, dev-dependency only, for bignum test fixtures).

## Definition of done (v0.4 B1)

- `Type` enum + lattice operations implemented. DONE.
- `classify`, `meet`, `join`, `satisfies` unit-tested (31 tests + 4 doctests). DONE.
- Scope doc at `Status: ready`. DONE.
- `cargo fmt --check`, `cargo clippy -p dreamvm-types`, `check-layers`,
  `cargo test -p dreamvm-types` all green. DONE.
- Full-workspace clippy: blocked by pre-existing errors in
  `dreamvm-bif-inet` (untracked in-progress work from another chunk;
  not caused by B1 changes).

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
