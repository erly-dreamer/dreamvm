# Current work

DREAM v0.8 is focused on making Rust and BEAM code pleasant to use together.
The goal is a coherent public SDK, real examples, strong acceptance coverage,
and documentation written for developers rather than for the implementation
history.

## Now

- Normalize the public identity and error types. Values returned by one SDK
  operation should pass directly to the next without adapters or hidden crate
  imports.
- Continue auditing the Rust surface for missing sugar, needless complexity,
  leaky internals, and behavior that lacks an end-to-end test.
- Replace internal-facing Rust interop documentation with concise guides and
  examples that compile in CI.

The durable work queue is in [backlog.md](backlog.md). Known Rust interop gaps
are in [known-issues.md](../rust-interop/known-issues.md). The working restart
kit and omission list live in `~/dreamvm-v0.8-finish-line/`; they are working
notes, not project history or an authoritative specification.

## Baseline

v0.7 is shipped. The external `dreamvm-native` consumer fixture now enforces
the one-dependency SDK contract in `just gate`. Continue with `just gate` for
routine commits and `just preflight` for the full local CI sweep.
