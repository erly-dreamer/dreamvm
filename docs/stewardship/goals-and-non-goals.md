# Goals and non-goals

Testable shipping criteria DREAM optimizes for, and the explicit
non-objectives it declines work against.

## Goals

- **BEAM-compatible execution.** A `.beam` file compiled by the
  canonical toolchain produces behaviourally-equivalent results on
  DREAM and C BEAM, modulo additive extensions.
- **Per-milestone completeness.** Each milestone is complete and
  fit for purpose within its declared scope before the next
  starts. v0.1 = factorial end-to-end; v0.5 = Phoenix LiveView
  clustered (see `docs/design/02-roadmap.md`).
- **Sub-millisecond startup.** v0.1 target: `dreamvm-cli run
  factorial.beam fact 20` completes in <50ms cold, <5ms warm.
  Distinguishes DREAM from the C BEAM operationally.
- **Honest performance.** Per-crate performance budget, declared
  in the scope doc with workload + bound + benchmark
  methodology. "Don't be embarrassing" acceptable on cold paths
  when named. See `performance-bar.md`.
- **Layered architecture.** Crates depend strictly upward in layer
  number (or same-layer DAGs); enforced by `cargo xtask
  check-layers`. See ADR 0001.
- **Identity types defined once.** Atoms, pids, refs, ports, node
  names are canonical in `erly-symbols`. See ADR 0004.
- **Differential testing.** Every crate whose behaviour must match
  C BEAM carries a differential oracle. See ADR 0008.
- **Ecosystem citizenship.** OTP source is the authority for
  semantic questions; DREAM-flavoured variants of canonical
  formats are out of scope. Bug reports flow upstream when DREAM
  surfaces ambiguities. See `ecosystem-citizenship.md`.
- **Real-fixture discipline.** Tests of bytecode execution use
  real `.beam` files generated against the pinned OTP. See
  `test-discipline.md`.
- **Pre-1.0 design freedom.** No backcompat shims, no
  `#[non_exhaustive]` ceremony, no deprecated APIs. Dead variants
  get deleted. A single 1.0 sweep hardens the surface before
  the 1.0 commitment lands (ADR 0007).

## Non-goals (declined, not deprioritized)

These are explicit cuts. Work toward them gets closed with a
pointer to this list.

- **C BEAM source compatibility.** DREAM does not port C BEAM. It
  re-implements BEAM semantics in Rust on a different substrate.
  C BEAM internals (HiPE, JIT layout, scheduler internals) are
  not the reference.
- **Wire-protocol incompatibilities.** DREAM speaks the Erlang
  distribution protocol exactly as OTP defines it. Custom
  DREAM-only dist extensions are not happening pre-1.0.
- **Mock-friendly APIs.** DREAM is tested against real `.beam`
  bytes. APIs designed for ease of mocking the VM are out of
  scope; the discipline is real fixtures from the canonical
  toolchain.
- **DoS-proofness against adversarial bytecode pre-v0.5.** v0.1-
  v0.4 target the single-tenant deployment shape where the user
  controls their own bytecode. Multi-tenant hardening lands
  v0.5+ per `~/projects/dreamvm-docs/multi-tenant-security/`.
- **JIT before v0.4.** v0.1-v0.3 ship an interpreter only;
  Cranelift JIT lands v0.4 per `~/projects/dreamvm-docs/jit-
  cranelift/`. Interpreter performance bounded by "don't be
  embarrassing"; JIT brings the competitive numbers.
- **Backcompat before 1.0.** ADR 0007. Rename, restructure, and
  delete freely pre-1.0; a single 1.0 sweep handles the
  commitment.
- **API stability hardening pre-1.0.** Single 1.0 sweep. No
  `#[non_exhaustive]`, no deprecation cycles, no compatibility
  shims pre-1.0.
- **Reimplementing every BEAM NIF.** Curated reimplementation is
  the strategy per `~/projects/dreamvm-docs/c-nif-compat/`. A
  small set of high-value NIFs (crypto, asn1, jiffy, json,
  cowboy-clock, ssl) gets a Rust rewrite; the long tail does
  not ship by v0.5.
- **Universal OTP API coverage.** BIF coverage tracks what the
  Phoenix readiness survey actually needs through v0.5; the
  long tail of erlang: / lists: / maps: BIFs that no
  realistic application uses transitively is deferred-with-
  trigger per `~/projects/dreamvm-docs/phoenix-readiness-
  survey/`.
- **Shelling out to Erlang at runtime.** A DREAM process running
  `erl -noshell` to "borrow" a BIF is anti-pattern; if a BIF is
  needed, it is reimplemented in DREAM.
- **Adversarial bytecode hardening pre-v0.5.** See multi-tenant-
  security roadmap.
- **Coverage targets as a metric.** Coverage is measured but not
  a goal in itself. The goal is differential-test correctness
  against C BEAM.
- **Refactoring without a forcing function.** A refactor needs a
  bug, a missing feature, or a clarity problem driving it.
  Aesthetic-only refactors are deferred-with-trigger.
- **Speculative pre-authoring of extension points.** Per the
  feedback in `~/projects/dreamvm-docs/CLAUDE.md`. Extension
  points land when the consumer that drives the shape is
  shipping, not before.
