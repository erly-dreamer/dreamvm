# Posture

What DREAM is, who it is for, and the disciplines that hold it
together.

## What DREAM is

DREAM is a **Rust BEAM-compatible VM**. It loads `.beam` files
compiled by the canonical Erlang / Elixir / Gleam toolchains, speaks
Erlang distribution (EPMD + dist + RPC), and participates as a real
BEAM node in clusters. It is not a port of the C BEAM; it is a
ground-up Rust implementation built on top of erly's foundation
crates.

DREAM is BEAM-compatible by design: `.beam` files DREAM loads
produce behaviourally-equivalent results to C BEAM on the same
inputs. Extensions DREAM adds (typed mailboxes, native Rust
processes, pluggable scheduling policies, JIT) are *additive* --
pure-BEAM code observes BEAM semantics unchanged.

## Who DREAM is for

Three notional consumer profiles, each with a representative worked
example at `~/projects/dreamvm-docs/worked-examples/`:

1. **Multi-tenant serverless platforms.** Function-execution
   platforms running untrusted user code. Want sandbox primitives,
   per-tenant resource limits, observability, compliance. Headline
   profile post-v0.5.
2. **Rust-first low-latency services.** Trading engines, embedded
   systems, hardware adjacency. Want Rust as the primary language
   with BEAM semantics on top for supervision, hot reload, and
   distribution.
3. **Single-binary CLIs.** Elixir-flavoured utilities that want to
   ship without bundling the C BEAM. Want startup latency, static
   linking, cross-compilation.

The v0.5 acceptance test (Phoenix LiveView clustered with PubSub +
Presence, TLS, hot code reload) covers the OTP-application shape
that all three profiles depend on.

## Project stage

Pre-1.0. Design exploration complete (recorded in
`~/projects/dreamvm-docs/`); implementation now in progress. Right
design wins; no backcompat shims; dead variants get deleted; a
single 1.0 sweep eventually hardens the surface (ADR 0007).

The roadmap is milestone-shaped, not crate-shaped. v0.1 ships
factorial end-to-end; v0.2 adds spawn / scheduler / GC; v0.3 adds
OTP behaviours + distribution; v0.4 adds JIT + Rust processes; v0.5
ships the Phoenix LiveView acceptance test. Each milestone is
**complete and fit for purpose within its declared scope** before
the next one starts; partial milestones are not a thing DREAM does.

## Recurring disciplines

The disciplines below show up across every crate, every PR, every
review:

- **BEAM compatibility is non-negotiable.** Differential testing
  against the pinned OTP version (ADR 0008). Deviations are flagged
  loud, never silent. See `beam-compatibility.md`.
- **Layered architecture, enforced.** `cargo xtask check-layers`
  catches upward dependencies. Same-layer DAGs allowed; no upward
  edges. See ADR 0001.
- **Identity types live once.** Atoms, pids, refs, ports, node
  names are canonical in `erly-symbols`. DREAM wraps them in
  `dreamvm-term` for in-VM packing but does not fork them. See
  ADR 0004.
- **Per-crate scope doc.** Before a crate has dependents, it has a
  scope doc. See ADR 0005.
- **Real fixtures over mocks.** Bytecode execution tests use real
  `.beam` files compiled from `.erl` sources against the pinned
  OTP. Mocks that pass while reality is broken are an explicit
  anti-pattern. See `test-discipline.md`.
- **No fabrication.** When OTP behaviour informs a design decision,
  cite OTP source (`~/github/erlang/otp/`) or the published OTP
  docs. Inferring behaviour from memory or training data is a
  documented failure mode. See `ecosystem-citizenship.md`.
- **Cost annotation.** BIFs declare reduction cost. Long-running
  operations yield. The reduction system is the canonical fairness
  mechanism (Principle 9). See `performance-bar.md`.
- **Honest performance.** Performance claims come with workload +
  budget + measurement, not vibes. "Faster than BEAM" is not a
  promise we make casually. See `performance-bar.md`.

## What DREAM is not

- A port of C BEAM. The semantics match; the implementation
  doesn't.
- A toolbox of independent crates (that's erly). DREAM is a single
  coherent VM that happens to be implemented as a multi-crate
  workspace for layering and testability.
- A research project. The exploration phase is closed. The work
  now is implementation against a settled design.
- An ecosystem competitor. DREAM is BEAM-compatible by design;
  Erlang / Elixir / Gleam are first-class. If DREAM diverges from
  BEAM, that is a DREAM bug, not a BEAM bug.
- A multi-language VM. DREAM runs BEAM bytecode and (post-v0.4)
  native Rust processes that observe BEAM semantics. It is not a
  CLR-style polyglot runtime.
