# Conditional runtime extensions

The [runtime delivery plan](runtime-architecture-ceiling-removal.md) and
[performance plan](otp-performance-gap-closure.md) own active shipping work.
Per [ADR 0051](../decisions/0051-production-before-reversible-policy.md),
reversible layout, nursery, placement, mailbox-indexing, and packaging policies
stay out of the production runtime until an attributed workload cost or
concrete consumer selects one.

## Remaining term-family representation work

Any future layout refinement on scalars, maps, binaries, closures, or match
contexts must preserve canonical `erly-symbols` identities (`ADR 0004`),
`#![forbid(unsafe_code)]`, exact BEAM equality/ordering/hashing, ETF wire
fidelity, and forced-GC relocation, deleting any superseded representation at
the cutover boundary.

## Public AOT and boot work

Boot keeps the measured archive default until a complete startup or target
consumer justifies activating pre-validated or ahead-of-time code artifacts
under the [boot design](../design/boot-startup.md) and
[AOT contract](../design/native/aot-compilation.md).

## Entry and completion criteria

Name the consumer, attributed cost, smallest candidate, semantic and resource
controls, and stop condition before opening a reversible policy tournament.
Keep a faster candidate (or an equally fast, simpler one), delete losing
variants cleanly, and update public documentation whenever user-visible
contracts change.
