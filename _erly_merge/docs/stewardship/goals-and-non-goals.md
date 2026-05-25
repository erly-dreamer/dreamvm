# Goals and non-goals

The objectives the project optimizes for, and the explicit
non-objectives it declines work against. The lists are
deliberately short; they earn their place by being the recurring
decision criteria, not by enumerating every aspiration.

## Goals

Testable shipping criteria. Findings that improve any of these
are real work.

- **Composable toolbox feel.** Small crates, clean boundaries.
  Identity types defined once and reused. Foundations do not
  force a framework, runtime, or pattern on consumers. A user
  picking up two rizer crates does not pay conversion cost
  between them. Each crate is purpose-driven and stays
  focused: the `-sync` and `-salsa` adapter crates exist as
  separate crates rather than features on their bases
  precisely so each stays focused on one responsibility.
- **Toolbox-grade completeness per declared scope.** Each crate
  covers what a reasonable third-party tool builder or service
  developer in that crate's domain would expect, not just what
  the next rizer crate on the roadmap needs from it. The
  discriminator and
  test live in `scope-and-completeness.md`. This is the load-
  bearing goal that distinguishes rizer from "scaffolding for
  our own roadmap."
- **Production-safety per declared scope.** A user can hook a
  crate up to a real workload with reasonable confidence. No
  obvious footguns; no surprising missing functionality within
  the crate's domain; no panics on user input; no `unwrap` in
  non-test code at the public surface.
- **Performant per declared budget.** Each crate declares the
  workload that matters and benchmarks against it. Cold-path
  crates can declare "don't be embarrassing" as their budget;
  hot-path crates measure. See `performance-bar.md`.
- **Correct per declared scope.** Round-trip property tests
  for any encode/decode. Differential tests against OTP for
  formats and protocols (ADR 0008). Real fixtures, not
  synthetic. See `test-discipline.md`.
- **Sans-io foundations at the codec and protocol tier.** Protocol
  logic as state machines. I/O adapter, pool, client, node, and
  host crates are the runtime layer (blocking and tokio, both
  first-class per ADR 0028). ADR 0002 (narrowed by ADR 0028).
- **Identity types defined once.** `rizer-symbols` is the
  single home for atoms, module refs, and term identities.
  ADR 0004.
- **Layered architecture, enforced.** `cargo xtask check-layers`
  rejects upward deps; same-layer DAGs are allowed. ADR 0001 +
  ADR 0009.
- **Ecosystem citizenship.** File OTP issues upstream when
  differential testing surfaces them. Cite OTP source as
  authority. Stay compatible with what tools expect. See
  `ecosystem-citizenship.md`.

## Non-goals

Explicit non-objectives. Findings or proposals that push the
project toward them get declined; they are not candidates that
lost a priority contest.

- **Backwards compatibility before 1.0.** Pre-1.0 we delete
  dead variants and rename freely. Each release notes
  breaking changes explicitly. Post-1.0 is the contract; ADR
  0007 specifies the trigger.
- **API stability hardening before 1.0.** `#[non_exhaustive]`,
  `#[must_use]`, sealed traits, and similar happen in a
  single planned sweep at the 1.0 cut, not piecemeal during
  normal development.
- **Crates.io publication before a real second consumer.** A
  crate gets `publish = true` when there is a concrete
  external consumer who is not us, not before. Pre-publication
  the workspace is the only consumer; that lets us rename
  freely.
- **Universal coverage of the OTP API surface.** Each crate
  declares its scope. Beyond that scope is out of domain.
  Within that scope, see `scope-and-completeness.md` for the
  bar.
- **Async runtime adoption in foundation, protocol, or capability
  codec crates.** Sans-io. The I/O adapter, pool, client, node,
  and host tiers are the runtime layer (tokio is first-class
  there per ADR 0028). ADR 0002 (narrowed by ADR 0028).
- **DoS-proofness or adversarial-input hardening.** The trust
  model in `trust-model.md` is the axis we care about. Caps
  that fail clean on corrupt input are in scope; caps tuned
  to defeat an attacker are not.
- **Coverage targets as a metric.** We test what matters; we
  do not chase a number. See `test-discipline.md`.
- **Refactoring without a forcing function.** Local cleanup
  in code we are actively touching is fine; otherwise we note
  and move on. Module size or directory shape alone is not a
  reason. See `simplicity.md`.
- **Crates without a clear shape or purpose.** A toolbox grows
  by adding focused crates, even when no external user is
  pushing for them yet -- if we waited for outside pressure,
  tool builders and service developers would just write their
  own one-off thing rather than wait. What we decline is a
  *shapeless* crate:
  one whose responsibility is unclear, one that overlaps
  meaningfully with an existing crate's domain, or one that
  cannot articulate the kind of consumer it serves and the
  surface it presents. The bar is "focused, purpose-driven,
  cleanly bounded against neighbours," not "has a named
  consumer waiting." See `scope-and-completeness.md` for the
  full framing.
- **Defending against speculative deployment shapes.** Multi-
  tenant analysis services, browser-grade isolation,
  CI-sandboxed adversarial BEAMs. Out of scope unless and
  until the shape is taken up. Roadmap items, not standalone
  work.
- **Shelling out to Erlang for analysis.** Build-tool shellouts
  for project layout introspection are a separate axis and may
  be accepted in a project-introspection crate. Analysis runs
  in-process in Rust.
- **Consuming Dialyzer PLTs as input.** We start fresh.
- **Matching Dialyzer behaviour byte-for-byte.** Inherited
  from diarizer's posture. Compatibility profiles may map
  diagnostics; the default is a different default.
