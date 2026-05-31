# 0008: Differential testing and committed oracles

Status: Accepted (amended by ADR 0010 for view crates;
amended by ADR 0016 for adapter crates;
amended by ADR 0036 for host crates)
Date: 2026-05-07

## Context

Stewardship commits to differential tests against OTP for formats
and protocols. Property tests are valuable but cannot detect
implementation bias: a test that checks "our impl rejects what our
model says is too long" can pass while our model is wrong. The only
way to catch that gap is to compare against the canonical
implementation -- OTP.

Two approaches exist for running differential tests:

**Live subprocess invocation per test run.** Each test that needs
Erlang behaviour spawns `erl -noshell` and reads the result. This
is simple to write but has real costs: test runs become slow, they
require an OTP installation in every contributor environment, and
they are not reproducible (a future OTP release that changes
behaviour silently breaks tests without anyone noticing what
changed).

**Committed oracle files.** The oracle is generated once (or
deliberately regenerated) by an xtask subcommand that interrogates
the canonical implementation on a curated input set. The oracle is
committed to the repository as a versioned artefact. Tests load
the oracle and assert that our impl matches it. This approach is
fast, deterministic, fully reproducible, and -- critically -- makes
behavioural drift visible: a diff to an oracle file in a PR signals
that something changed between our impl and OTP, or that the oracle
was regenerated against a different OTP version. Either case
deserves deliberate review.

Pinning OTP via `mise.toml` is necessary but not sufficient.
Pinning records which OTP version we intend to test against; the
oracle records what that OTP version actually does. The oracle is
the proof; the mise pin is the declaration. Both are needed.

The design goal is "reviewable behavioural diff in git." When OTP
changes atom semantics, the oracle diff lands as a commit; the
change is audited, understood, and deliberately accepted rather
than silently discovered later.

## Decision

Per-crate oracle files are committed under
`crates/<name>/tests/fixtures/`. Each oracle answers a curated set
of behavioural questions: boundary conditions, encoding edge cases,
and error shapes that our impl must reproduce correctly.

Oracle generation uses a dedicated `cargo xtask gen-<crate>-oracle`
subcommand. The subcommand drives the canonical implementation
(`erl`, `elixirc`, `gleam`, etc.) on the curated input set,
captures the results, and writes the oracle file. The xtask command
is the single authoritative way to refresh an oracle: hand-edits to
oracle files are not allowed. This ensures every oracle entry has a
known provenance and is reproducible.

The oracle file format is human-readable TOML. The file begins with
a comment block recording: the OTP/tool version queried, the date of
generation, and the xtask command that produced it. This provenance
block is not optional; it is the audit trail that lets a reviewer
understand why a diff is happening.

Oracle inputs are curated, not arbitrary. Each entry exists because
it answers a specific behavioural question: a boundary value, a
known-tricky encoding, or an error the docs do not clearly specify.
The oracle is not a substitute for property tests; the two are
complementary. Property tests check invariants over large input
spaces. Oracle tests pin specific known truths.

Tests load the oracle file and assert our impl against each entry:
- For `ok` entries: our constructor succeeds and the resulting
  value matches the oracle's output.
- For `error` entries: our constructor returns the corresponding
  error variant. If our impl accepts where Erlang rejects, the test
  fails with a clear message naming the divergence.

The structural assertion in `<crate>_oracle.rs` must inspect every
field that appears in the scope doc's wire-shape block, not just
the ones convenient to extract. Clean decode is necessary but
not sufficient: the oracle bytes can be correct while the assertion
silently ignores the field that diverges. See
`docs/stewardship/test-discipline.md` "rhetorical shortcuts that
look reasonable and are not" for the erly-rpc erpc-options
precedent.

Oracles are regenerated deliberately, not automatically. The
trigger to regenerate is: a change to OTP's behaviour for the inputs
we cover, a new curated input added to answer a new question, or an
OTP version bump in `mise.toml`. Regeneration goes through a PR with
the oracle diff visible for review. The CI gate runs against the
committed oracle; it does not regenerate in CI.

Cross-crate generalisation: `erly-etf` will commit a
term-roundtrip oracle, `erly-erldist` a protocol-handshake oracle.
The xtask pattern and the oracle TOML schema are the template;
each crate adapts the schema to its domain.

## Consequences

- Oracle diffs in PRs are a forcing function. Reviewers see exactly
  which behaviours changed and can approve or question them. Drift
  that would have been invisible becomes reviewable.
- Tests are fast and deterministic. No OTP subprocess per test run.
  The oracle is loaded from disk; a single parse happens at test
  start.
- Contributor environments without OTP installed can run all tests
  against the committed oracle. OTP is only needed to regenerate the
  oracle, which is an intentional, documented step.
- The "no hand-edits" rule protects oracle integrity. If a test
  failure reveals a divergence, the options are: fix our impl to
  match Erlang, or (if Erlang's behaviour is wrong or the test
  coverage is stale) regenerate the oracle with a documented
  rationale. Editing the oracle to make a test pass without
  regenerating via xtask is a prohibited shortcut.
- Adding a new curated input requires a regeneration cycle:
  add the input to the xtask, run `cargo xtask gen-<crate>-oracle`,
  commit both changes. This keeps the oracle and the test driver in
  sync.
- New crates do not ship without an oracle if they touch a format
  or protocol. The common pitfalls section in `AGENTS.md` names
  this explicitly.

## What this does not say

Live differential testing -- running arbitrary or fuzz-generated
inputs through `erl` in a long-running property loop -- remains
an option for ad-hoc correctness explorations and is appropriate in
CI workflows that have OTP available and time to burn. This ADR does
not ban that style; it says the day-to-day discipline (the thing
that runs in every `cargo test`) is oracle-based, not live.

Gleam module-name encoding is currently anchored by the realfixture
test against a committed Gleam BEAM (`cross_lang_calls_gleam.beam`)
rather than a dedicated `gen-gleam-module-oracle` subcommand. The
encoding rule (nested module path parts joined by `@`) is mechanically
simple and fully documented in the gleam-lang reference; an oracle
would be belt-and-suspenders for a documented deterministic encoding.
If a future divergence is suspected, regenerating the realfixture or
adding a `gen-gleam-module-oracle` subcommand following the existing
probe+inputs+oracle pattern is the path.

## Inputs-file comment hygiene

Comments in `oracles/<crate>/inputs.toml` must match the entries
that actually exist. If a comment describes a curated case
("Note: -0.0 and 1.0e-300 exercise specific float paths"), commit
the corresponding `[[input]]` block. A stale claim about coverage
in the inputs file is misleading at PR review time, and the
review-catch latency is high because the claim isn't checked by
any test. The xtask command is the single authoritative source
for what gets emitted; the inputs file is its single
authoritative source for what gets fed in -- both must reflect
reality.
