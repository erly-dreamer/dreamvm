# dreamvm-types

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-types` provides the compact type lattice used by DREAM's JIT guards.
It translates runtime `dreamvm_term::Term` values into flat, copyable
descriptors and exposes four operations:

- `classify(term)` returns the most precise descriptor this lattice can express;
- `satisfies(term, ty)` tests membership;
- `meet(a, b)` intersects two descriptors; and
- `join(a, b)` returns the smallest descriptor in this lattice that contains
  both inputs.

The representation is intentionally small. `Type` is `Copy + Eq + Hash`, so a
compiled guard can hold it directly without an arena or lifetime. This differs
from `erly-types`, whose arena-backed set-theoretic representation is designed
for richer static type analysis. DREAM does not duplicate canonical term
identity here; this crate classifies values owned by `dreamvm-term`.

## Lattice

`Type::Any` is the top element and `Type::None` is the empty type. The concrete
descriptors are:

- bounded `i64` integers and a separate bignum category;
- atoms, optionally pinned to a process-wide immediate-atom registry index;
- tuples and functions, optionally pinned to an arity;
- float, list, map, binary, pid, reference, port, and resource categories.

Nil and cons cells both classify as `List`. Flat and HAMT maps both classify as
`Map`. Byte-aligned binaries and sub-byte bitstrings share `Binary` because the
lattice has no separate bitstring category. `NON_VALUE` and match contexts are
interpreter sentinels rather than BEAM values and classify as `None`. Native
records currently classify as `Any`, preserving correctness without claiming a
shape the JIT cannot guard.

The process-wide atom registry is append-only and never recycles indices. Terms
constructed from a per-VM atom-table handle are canonicalized when they become
immediate atoms, so the same atom name receives the same guard index across VMs
in one host process. Canonical atom identity itself remains
`erly_symbols::Atom`, following ADR 0004.

## Precision and fallback

This is a deliberately flat lattice, not an arbitrary union-type language.
Joining incompatible concrete categories widens to `Any`; intersecting them
returns `None`. Integer intervals retain their lower and upper bounds. Atom,
tuple-arity, and function-arity constraints retain a specific value only when
the operands agree.

The JIT owns admission, guard placement, deoptimization, and generated code.
This crate does not contain an MFA-to-signature table and does not decide when a
specialized path is worthwhile.

## Boundaries

- Runtime term representation and canonical identities live in
  `dreamvm-term` and `erly-symbols`.
- Static set-theoretic inference belongs in `erly-types`.
- Guard generation, profiling, and deoptimization live in
  `dreamvm-jit-cranelift`.
- This crate is pure data and computation: no I/O, async runtime, scheduler, or
  VM-owned mutable state.

Its only production dependency is `dreamvm-term`. Numeric and symbol crates
used to construct test values are dev-dependencies.

## Verification

Unit tests exercise every descriptor and lattice law, including overlapping and
disjoint integer ranges, specific atom and arity constraints, and the `Any` and
`None` identities. A representative value for each runtime representation also
checks the central invariant:

```text
satisfies(term, classify(term))
```

Native records take the conservative path: their classification is `Any`, which
still satisfies the invariant. No OTP differential is needed
because this lattice is an internal optimization and does not change
BEAM-visible semantics.
