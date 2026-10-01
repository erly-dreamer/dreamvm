# dreamvm-types

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-types` provides passive, compact type descriptors and pure lattice
computation. It exposes two operations:

- `meet(a, b)` intersects two descriptors; and
- `join(a, b)` returns the smallest descriptor in this lattice that contains
  both inputs.

The representation is intentionally small. `Type` is `Copy + Eq + Hash`, so a
descriptor can be stored directly without an arena or lifetime. This differs
from `erly-types`, whose arena-backed set-theoretic representation is designed
for richer static type analysis. DREAM does not duplicate canonical term
identity here and does not inspect runtime values. No production runtime or JIT
consumer currently uses these descriptors. Future execution guard integration
belongs to the generated execution continuation, outside the current cut.

## Lattice

`Type::Any` is the top element and `Type::None` is the empty type. The concrete
descriptors are:

- bounded `i64` integers and a separate bignum category;
- atoms, optionally pinned to a process-wide immediate-atom registry index;
- tuples and functions, optionally pinned to an arity;
- float, list, map, binary, pid, reference, port, and resource categories.

The descriptors contain no runtime owners. Atom indices are passive numeric
constraints, not a second atom registry. Canonical identity and runtime
representation remain with `erly-symbols` and `dreamvm-term`. The lattice has no
native-record, bitstring, or interpreter-sentinel classifier.

## Precision and fallback

This is a deliberately flat lattice, not an arbitrary union-type language.
Joining incompatible concrete categories widens to `Any`; intersecting them
returns `None`. Integer intervals retain their lower and upper bounds. Atom,
tuple-arity, and function-arity constraints retain a specific value only when
the operands agree.

Execution engines own admission, guard placement, deoptimization, and generated
code. This crate does not contain an MFA-to-signature table and does not decide
when a specialized path is worthwhile.

## Boundaries

- Runtime term representation and canonical identities live in
  `dreamvm-term` and `erly-symbols`.
- Static set-theoretic inference belongs in `erly-types`.
- Guard generation, profiling, and deoptimization live in
  `dreamvm-jit-cranelift`.
- This crate is pure data and computation: no I/O, async runtime, scheduler, or
  VM-owned mutable state.

The crate has no production or development dependencies.

## Verification

Unit tests preserve the pure intersection and union laws, including overlapping
and disjoint integer ranges, tuple-arity constraints, incompatible categories,
and the `Any` and `None` identities. No OTP differential is needed because these
passive computations do not inspect or execute BEAM values.
