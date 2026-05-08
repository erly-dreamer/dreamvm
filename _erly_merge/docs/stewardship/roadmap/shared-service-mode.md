# Shared-service / CI-sandbox mode

A direction, not a scheduled item. If rizer-based tools are
ever embedded in a shared service or a CI sandbox that consumes
BEAMs from less-trusted sources, the trust model changes and a
class of work currently out of scope becomes relevant.

## Use case

Imagine a hosted service that accepts BEAM uploads from
multiple tenants and runs analysis or introspection across them.
Or a CI runner that runs rizer-based tooling against arbitrary
BEAMs flagged by a fuzzer. Or a sandbox that consumes BEAMs
flowing through an artifact pipeline.

In all three shapes, the BEAM bytes are no longer "the user's
own toolchain output." They might be:

- Adversarially constructed to exhaust resources or trigger
  decoder bugs.
- From an unexpected toolchain version that produces shapes the
  current decoder rejects.
- Mixed with other tenants' BEAMs in shared memory.

The current trust model (`../trust-model.md`) is misaligned with
this shape. We do not act on it today; we capture what would
shift if we did.

## What would change

- **Tighter caps.** Term arity, literal sizes, bigint limbs,
  binary sizes, atom-table sizes. Today's caps fail clean on
  corrupt input; the shared-service version would tune them
  against an attacker constructing inputs.
- **Message size limits.** Protocol crates today accept frames
  of any size up to the protocol's stated max. A shared service
  would tighten this against a peer attempting to exhaust
  buffers.
- **Resource bounds per analysis.** Per-tenant CPU and memory
  budgets, with structured failure when exceeded.
- **Capability-style file access.** Restrictions on which files
  the analysis can read, beyond what the OS gives.
- **Sandbox-friendly defaults.** Decoders that today log to
  stderr in adapters would route through observability hooks
  the sandbox controls.

## Observations

(Empty; populated as relevant items surface.)

## What this is not

This is not a planned feature. It is the shape of a future
direction, captured so that when the trust model changes we
have the design questions ready and so that today's
"declined as out of scope" decisions can be revisited
deliberately rather than improvised in a hurry.
