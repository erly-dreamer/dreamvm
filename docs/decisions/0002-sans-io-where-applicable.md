# 0002: Sans-io where applicable

Status: Accepted
Date: 2026-05-26

## Context

DREAM consumes erly's sans-io protocol crates (`erly-erldist`,
`erly-epmd`, `erly-rpc`) and adds its own foundation-tier crates
(`dreamvm-term`, `dreamvm-loader`, `dreamvm-ir`). At v0.3+, DREAM
will ship distribution-tier crates that wrap erly's sans-io state
machines with DREAM-specific concerns (signal dispatch to processes,
link / monitor propagation across nodes).

The sans-io discipline (no tokio / async-std / socket dependencies
in foundation, protocol, and capability codec crates) keeps these
crates composable, testable, and runtime-agnostic. Per erly's ADR
0002, the discipline applies at the foundation, protocol, and
capability codec tiers.

DREAM's architecture echoes this. The foundation crates
(`dreamvm-term`, `dreamvm-loader`, `dreamvm-ir`) own pure data and
algorithms; the interpreter and scheduler are not async; the
distribution tier (v0.3+) consumes erly's sans-io state machines and
adapts them to DREAM's process model.

## Decision

The sans-io discipline applies to:

- **Foundation tier** (layers 4-5): `dreamvm-term`,
  `dreamvm-loader`, `dreamvm-atom-table`, `dreamvm-error`.
- **IR and bytecode tier** (layer 6): `dreamvm-ir`,
  `dreamvm-bif-erlang`.
- **Future protocol tier** (v0.3+): `dreamvm-distribution`,
  the per-protocol codec crates that wrap erly's sans-io state
  machines.

These crates may not depend on `tokio`, `async-std`, `smol`, `mio`,
`socket2`, or other runtime / async-IO crates. They expose data,
state machines, and synchronous algorithms.

The discipline does NOT apply to:

- **Runtime tier** (layer 7+): `dreamvm-interp`, `dreamvm`,
  `dreamvm-cli`. The interpreter is not async but the top-level
  library facade may eventually expose async surfaces for the
  embedded-deployment shape (v0.2+).
- **I/O adapter crates** (v0.3+): `dreamvm-node`, the
  distribution adapter crates that drive the sans-io codecs over
  real sockets.
- **Application crates** (`dreamvm-cli` and future deployment-
  shape crates).

At those tiers, runtime choice is first-class. The interpreter is
synchronous by design (its dispatch loop is a hot path); the top-
level library and CLI pick whatever runtime fits their shape.

## Consequences

- Foundation logic is testable deterministically. No "set up a
  tokio runtime" boilerplate in test code.
- The same foundation crates work for any runtime DREAM eventually
  ships against. Adapter crates pick the runtime.
- Initial implementation cost is somewhat higher than "just use
  tokio everywhere." Worth it for the composability.
- Documentation has to explain where the line is. ADR 0002 (this
  doc) is that explanation.

## What this does not say

- The CLI may use async wherever it makes sense. The discipline
  applies to the foundation, not to the top of the stack.
- Future v0.3+ protocol-codec crates that DREAM ships (the host
  side of distribution, for example) follow the sans-io
  discipline. The async adapters that drive them are separate
  crates.
- erly's tokio adoption at the I/O adapter, pool, client, and
  node tiers (per erly ADR 0028) is consumed by DREAM as-is
  starting v0.3. DREAM does not re-decide that scope.
