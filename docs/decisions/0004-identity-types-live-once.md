# 0004: Identity types live once

Status: Accepted
Date: 2026-05-26

## Context

Atoms, pids, refs, ports, and node names are the BEAM ecosystem's
identity primitives. They need a single canonical representation
across every crate that touches them; parallel representations
mean conversion noise, "two of these atoms compare not equal
because they came from different crates" bugs, and pretend-
abstractions that look like layered code but secretly couple at
runtime through `From<X> for Y` impls.

erly resolves this with `erly-symbols`: every identity type
(`AtomId`, `Pid`, `Ref`, `Port`, `NodeName`, `Mfa`) lives in that
crate and is consumed by every other erly crate as-is.

DREAM has a slightly different shape: in-VM term representation
needs a packed layout (a 24-bit atom index + 16-bit generation in
the atom case, per `~/projects/dreamvm-docs/atom-table/`). The
packed layout is DREAM-specific; the identity is canonical in
erly.

## Decision

Identity types are canonical in `erly-symbols`. DREAM **wraps**
them in `dreamvm-term` for in-VM packing but **does not fork** them:

- `dreamvm_term::AtomIndex` wraps `erly_symbols::AtomId`. The
  wrapper carries the in-VM packed shape (24-bit index + 16-bit
  generation); the wrapped value is the canonical identity.
- `dreamvm_term::Pid` wraps `erly_symbols::Pid` similarly.
- `dreamvm_term::Ref`, `dreamvm_term::Port`, `dreamvm_term::NodeName`
  follow the same shape.

The wrapper types implement `From<erly_symbols::X>` and `Into<...>`
for the lossless directions. A `dreamvm_term::AtomIndex` is always
convertible to `erly_symbols::AtomId`; the reverse direction may
require an atom-table lookup (because the in-VM index is assigned
at intern time, not derivable from the canonical AtomId alone).

Identity comparisons are delegated to the canonical type. Two
`dreamvm_term::AtomIndex` values are equal if their wrapped
`erly_symbols::AtomId` values are equal. The in-VM packing is for
storage / dispatch efficiency; it is not the identity.

Forking is rejected. A new identity type (a DREAM-specific
"compact atom," a "scheduler-local pid") is **not** the right move
when the underlying identity needs to be observable from outside
DREAM (in dist messages, in stack traces, in observability output).
If DREAM needs a new identity primitive, it goes upstream to
`erly-symbols` first.

## Consequences

- Conversion between erly crates and DREAM crates is zero-cost on
  the lossless direction; the wrapper is `#[repr(transparent)]`
  where the layouts match.
- Identity types are defined in one place; the dist protocol
  encoder, the loader, the interpreter, and the BIF surface all
  see the same `erly_symbols::AtomId` underneath.
- A DREAM-specific representation question (the packing layout)
  lives in DREAM's crate, not in erly's. erly remains a toolbox
  shape; DREAM remains a runtime shape.
- Adding a new identity type to erly is a coordinated change: the
  erly PR lands first, then DREAM consumes it. The path-dep
  workspace makes this cheap.

## What this does not say

- DREAM does not commit to using the canonical identity as the
  in-VM representation. The wrapper exists precisely so DREAM can
  pack the value densely for hot-path dispatch. Identity is
  observable; representation is not.
- erly is not the home for DREAM-specific subsystems. The
  `dreamvm-atom-table` (in-VM atom GC, table sharding, generation-
  counter ABA detection) lives in DREAM; the `AtomId` identity it
  partitions lives in erly.
- This ADR does not preclude type-state extensions on the wrapper
  (a phantom-typed `AtomIndex<Tenant>` for the v0.5+ multi-tenant
  partitioning). Extensions on the wrapper that do not break the
  canonical identity contract are welcome.
