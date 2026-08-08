# Maintainer plans

These plans turn the current project direction into bounded programs of work.
They name outcomes, ordering, dependencies, and completion gates without
duplicating the crate scopes, ADRs, compatibility ledgers, or measurement
records that remain authoritative for their individual contracts.

Plan checkboxes are durable package state: checked means the named slice has
landed on main, while unchecked means work remains. A pause marker leaves its
unchecked packages open without presenting them as scheduled, complete, or
permanently declined. Transient execution bookkeeping and commit identifiers
do not belong in these plans.

The current portfolio is:

- [Rust and BEAM process convergence](rust-beam-process-convergence.md):
  implement ordinary MFA and fun invocation as an execution-mode transition
  of the live native process, with one pid, mailbox, resident, lifecycle, and
  execution owner. Current helper-process behavior remains explicit until the
  activation gate passes.
- [Rustler compatibility](rustler-compatibility.md): preserve the certified
  high-level Rustler 0.37.4 surface and its explicit VM identity-provenance
  foundation up to DREAM's permanent semantic boundaries. It owns *sequencing*
  and gates; the per-surface support facts live in the ledger below.
- [Rustler shim ledger](rustler-shim-ledger.md): the authoritative per-surface
  record of what the compatibility shim supports, consulted by
  `dreamvm inspect rustler-compatibility` through the `LEDGER_AUTHORITY`
  constant in `crates/dreamvm-cli/src/rustler_compatibility.rs`.
- [NIF ergonomics and cost](nif-ergonomics-and-cost.md): keep the landed
  authoring and advisory-measurement surface coherent; further cost automation
  is paused at the empty-overlay boundary.
- [Boot performance](boot-performance.md): preserve the adopted measured Stored
  archive default and production image-detached path; dormant BootImage cleanup
  and the historical `<100 ms` idea remain paused.
- [Build-time AOT](aot.md): complete at the private product boundary, including
  module emission, generated executable integration, retained runtime binding,
  three-tier differential proof, quiet-host measurement, and matched AOT/JIT
  diagnostics.
- [OTP performance gap closure](otp-performance-gap-closure.md): run the
  counter-first, self-expanding program that attributes and reduces the current
  emergency and Red performance gaps without weakening OTP behavior.
- [Runtime architecture ceiling removal](runtime-architecture-ceiling-removal.md):
  prototype and select the term, heap, process, scheduler, and native execution
  contracts needed to remove structural ceilings while preserving process
  density and Rust interop.
- [OTP parity closure](otp-parity-closure.md): run the impact-ordered program
  that closes the remaining pinned-OTP parity gaps, ordered so that silent wrong
  behaviour precedes loudly-missing capability, and bounded away from the
  structural work above.
- [Conformance corpus and test architecture](conformance-corpus-and-test-architecture.md):
  adopt the upstream test corpora as a conformance oracle fetched by immutable
  commit, make engine identity explicit so no differential can compare DREAM
  against itself, and give each test tier one question and one budget.
- [Conformance corpus breadth](conformance-corpus-breadth.md): run every
  feasible upstream suite rather than a token subset, generate the per-language
  status and the user-facing support matrix from the baselines, and reach the
  ecosystem packages that decide whether real code has a good time on DREAM.

The process-convergence plan is the high-priority Rust interop consumer of the
runtime plan's term, resident, statepoint, and binding authorities. The AOT arc
is closed and stays private under its completed product decision. Further
NIF-cost automation remains paused. Performance gap closure remains the
measurement and acceptance engine. Runtime architecture ceiling removal owns
the structural prototype and migration program it exposed. Both may use AOT as
an inspection surface without reopening its product or startup boundary.

These plans are intentionally not release diaries. Completed implementation
belongs in crate scopes and public documentation, durable decisions in ADRs,
and experimental evidence in `docs/perf/`. Cross-cutting unfinished work that
is not part of one of these active or paused programs belongs in the
[backlog](../process/backlog.md).

Checkpoint/restore is a researched later-wave program, not an active fifth
plan. Its reopen conditions and experiment contract live in
[checkpoint and restore](../design/future/checkpoint-restore.md).

Other later-wave work remains routed to its existing authority:

- measured runtime evidence to the [performance status](../perf/status.md) and
  dated run records, with implementation ordered by the active performance
  plan;
- LiveView and compiler-observatory follow-ons to
  [Rust LiveView](../design/rust-liveview.md) and the
  [compiler observatory](../design/jit/compiler-observatory.md);
- virtual time, code overlays, invariant monitors, snapshot consumers, and the
  capability-gated test veneer to the
  [testing experience design](../design/testing/testing-experience.md);
- toolchain updates, assembly expansion, the child-command resolver, release
  acceptance, and runtime-boundary audits to the backlog and their linked
  scopes; and
- WASM, embedded, and unikernel exploration to the roadmap and backlog until a
  concrete deployment program opens.
