# dreamvm-types

Status: in progress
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
  (polymorphic inline caches, guard-tree generation) defer to v0.5+
  per the Tier 2 timing decision at C1.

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

## Dependencies (planned for B1)

- `dreamvm-term` (workspace dep). `Repr`, `Term`.

## Definition of done (v0.4 B1)

- `TypeTag` enum + guard-entry table implemented.
- Adapter from `Repr` to `TypeTag` unit-tested.
- Scope doc at `Status: ready`.
- All five preflight gates green.

## Open questions

- **erly-types consumption shape.** Does an erly crate expose type
  descriptors in the right shape, or does B1 define `TypeTag`
  from scratch against `dreamvm-term::Repr`? Resolve at B1 start by
  reading `~/projects/erly/crates/` for any type-descriptor crate.
