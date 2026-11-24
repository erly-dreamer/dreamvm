# `erly-types`

**Layer:** 2 (BDD set-theoretic gradual type lattice)

## Purpose and ownership

`erly-types` implements a hash-consed Binary Decision Diagram (BDD) algebra for set-theoretic BEAM types (`any`, `none`, unions, intersections, negations, bounded integer ranges, tuples, maps, lists, bitstrings, functions, pids, ports, refs, user types, and nominal opaques) plus optional `-spec` / `@spec` lowering (`spec-lower`).

## Boundaries

- **In scope:** Subtyping, inhabitedness, canonicalization, widening, function application, and lowering syntax-level specs into `TypeCtx`.
- **Out of scope:** Pre-generated OTP stdlib signature tables (`erly-types-stdlib`) and Cranelift SSA specialization (`dreamvm-core-jit`).

## Testing

Boolean-algebraic lattice property tests (`proptest`), opaque nominality tests, and spec-lowering differential suites.
