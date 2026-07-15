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
(`Atom`, `Pid`, `Ref`, `Port`, `NodeName`, `Mfa`) lives in that
crate and is consumed by every other erly crate as-is.

DREAM has a slightly different shape: immediate terms need compact
process-wide handles for canonical identities. The packed layout is
DREAM-specific; the identity remains canonical in erly.

## Decision

Identity types are canonical in `erly-symbols`. DREAM **wraps**
them in `dreamvm-term` for in-VM packing but **does not fork** them:

- `dreamvm_term::AtomIndex` wraps `erly_symbols::Atom`. The wrapper
  carries the process-wide registry index used by immediate atom terms;
  the wrapped value is the canonical identity. Per-VM atom tables enforce
  admission and limits without assigning a second index.
- `dreamvm_term::Pid` wraps `erly_symbols::Pid` similarly.
- `dreamvm_term::Ref`, `dreamvm_term::Port`, `dreamvm_term::NodeName`
  follow the same shape.

The wrapper types implement `From<erly_symbols::X>` and `Into<...>`
for the lossless directions. A `dreamvm_term::AtomIndex` is always
convertible to `erly_symbols::Atom`; creating the compact reverse
direction requires interning the canonical atom in the process registry.

Identity comparisons are delegated to the canonical type. Two
`dreamvm_term::AtomIndex` values are equal if their wrapped
`erly_symbols::Atom` values are equal. The in-VM packing is for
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
  see the same `erly_symbols::Atom` underneath.
- DREAM-specific representation (the packing layout and process
  registry) lives in `dreamvm-term`, not in erly. VM-local admission
  policy lives in `dreamvm-atom-table`.
- Adding a new identity type to erly is a coordinated change: the
  erly PR lands first, then DREAM consumes it. The path-dep
  workspace makes this cheap.

## What this does not say

- DREAM does not commit to using the canonical identity as the
  in-VM representation. The wrapper exists precisely so DREAM can
  pack the value densely for hot-path dispatch. Identity is
  observable; representation is not.
- erly is not the home for DREAM-specific subsystems. VM-local atom
  admission and limits live in `dreamvm-atom-table`; the `Atom`
  identity they admit lives in erly.
- This ADR does not preclude type-state extensions on the wrapper.
  Extensions on the wrapper that do not break the canonical identity
  contract are welcome.
