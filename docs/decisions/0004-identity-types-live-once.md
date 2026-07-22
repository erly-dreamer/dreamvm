# 0004: Identity types live once

Status: Accepted (representation details amended by ADR 0040)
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
them in `dreamvm-term` for in-VM packing but **does not fork** them. ADR 0040
refines the representation rule for pid, port, and reference provenance: their
private DREAM wrappers may distinguish Internal storage from a complete
External canonical value, but they must always project the same canonical
`erly-symbols` identity at a portable boundary.

The wrappers therefore have these responsibilities:

- `dreamvm_term::AtomIndex` wraps `erly_symbols::Atom`. The wrapper
  carries the process-wide registry index used by immediate atom terms;
  the wrapped value is the canonical identity. Per-VM atom tables enforce
  admission and limits without assigning a second index.
- `dreamvm_term::Pid`, `dreamvm_term::Ref`, and `dreamvm_term::Port` preserve
  DREAM's private Internal/External storage provenance and project
  `erly_symbols::Pid`, `Ref`, and `Port` as the canonical portable values.
- `dreamvm_term::NodeName` wraps the canonical erly node-name value without
  gaining identity provenance of its own.

The wrapper types provide explicit lossless canonical projection. A
`dreamvm_term::AtomIndex` is always convertible to `erly_symbols::Atom`;
creating the compact reverse direction requires interning the canonical atom
in the process registry. A context-free canonical pid, port, or reference
becomes External. Only an explicit VM-bound classifier may recognize an exact
current canonical value as Internal, as ADR 0040 specifies.

Identity comparisons have canonical-value semantics. Two
`dreamvm_term::AtomIndex` values are equal if their wrapped
`erly_symbols::Atom` values are equal. Internal and External pid, port, and
reference values compare as their resolved canonical identities; provenance is
never an additional equality, ordering, or hash field. The in-VM packing and
provenance are for storage and dispatch; neither is a second identity.

Forking is rejected. A new identity type (a DREAM-specific
"compact atom," a "scheduler-local pid") is **not** the right move
when the underlying identity needs to be observable from outside
DREAM (in dist messages, in stack traces, in observability output).
If DREAM needs a new identity primitive, it goes upstream to
`erly-symbols` first.

## Consequences

- Canonical projection is lossless. Wrappers may be `#[repr(transparent)]`
  where layouts match, but pid, port, and reference provenance may require a
  private non-transparent representation under ADR 0040.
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
