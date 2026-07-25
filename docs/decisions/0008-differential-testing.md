# 0008: Differential testing and committed oracles

Status: Accepted
Date: 2026-05-26

## Context

DREAM is BEAM-compatible by design. The compatibility contract
(per `docs/stewardship/beam-compatibility.md`) is non-negotiable:
`.beam` files DREAM loads produce behaviourally-equivalent results
to C BEAM on the same inputs.

Property tests are valuable but cannot detect implementation bias:
a test that checks "DREAM's interpreter handles `+ overflow` per
DREAM's model" passes against a broken model. The only way to
catch this gap is to compare against the canonical implementation
-- the C BEAM running under the pinned OTP.

Two approaches exist for differential testing against C BEAM:

**Live subprocess invocation per test run.** Each test that needs
BEAM behaviour spawns `erl -noshell` and reads the result. Simple
but slow, requires an OTP installation in every contributor
environment, and is not reproducible across OTP versions.

**Committed oracle files.** An oracle is generated once (or
deliberately regenerated) by an xtask subcommand that drives the
canonical implementation on a curated input set. The oracle is
committed to the repository as a versioned artifact. Tests load
the oracle and assert that DREAM matches it. Fast, deterministic,
fully reproducible, and -- critically -- makes behavioural drift
visible: a diff to an oracle file in a PR signals that something
changed between DREAM and C BEAM, or that the oracle was regenerated
against a different OTP version.

erly uses the committed-oracle approach (its ADR 0008). DREAM
inherits the same shape; the discipline is identical, the
implementation details are DREAM-specific.

## Decision

Per-crate oracle files are committed under
`crates/<name>/tests/fixtures/` (or `crates/<name>/tests/oracles/`).
Each oracle answers a curated set of behavioural questions:
boundary conditions, encoding edge cases, error shapes, and
reduction counts (where applicable).

Oracle generation uses a dedicated `cargo xtask gen-<crate>-oracle`
subcommand. The subcommand drives `erl -noshell` (or `iex`, `gleam
run`) against the pinned toolchain (per `mise.toml`), captures the
canonical results, and writes the oracle file. The xtask command
is the single authoritative way to refresh an oracle: hand-edits
to oracle files are not allowed.

The oracle file format is human-readable TOML. The file begins
with a comment block recording: the OTP / Elixir / Gleam version
queried, the date of generation, and the xtask command that
produced it.

Oracle inputs are curated, not arbitrary. Each entry exists
because it answers a specific behavioural question:

- For `dreamvm-bif-erlang`: per-BIF entries covering boundary
  values, error shapes, and the common cases.
- For `dreamvm-interp`: per-fixture entries covering the return
  value, the exception (if any), the stack trace shape, and the
  reduction count (the latter is a sensitivity check on fairness
  regressions).
- For `dreamvm-loader`: per-fixture entries comparing DREAM's
  in-memory module representation against `beam_disasm:file/1`
  output for the same `.beam` bytes.
- For `dreamvm-distribution` (v0.3+, shipped): captured EPMD / dist
  byte streams from a real OTP node handshake.

## What gets a differential oracle

Every crate whose behaviour must match C BEAM:

- **Required**: any crate whose output is observable from a
  `.beam` file or a distribution peer. BIFs, the interpreter,
  the loader, the distribution-tier crates.
- **Required**: any crate that encodes or decodes a BEAM-canonical
  format (the erly format crates DREAM consumes already carry
  oracles; DREAM-side wrappers do not need duplicates).
- **Optional**: crates whose behaviour is DREAM-specific (the
  atom table's GC, the interpreter's scheduler decisions, the
  IR's internal shape). These crates use property tests and
  constructed inputs; an oracle would be against DREAM's own
  model, which is circular.

## When the oracle is wrong

When the differential oracle goes red on a test that previously
passed:

1. Read the diff. Is the divergence on DREAM's side or the
   oracle's?
2. **If the oracle changed** (e.g., the user regenerated against a
   bumped OTP), the diff is audited as a real OTP-behaviour change.
   The reviewer asks: did OTP intentionally change this? Is the
   change documented? Does DREAM need to follow? Acceptance lands
   as an explicit commit ("update dreamvm-bif-erlang oracle for OTP
   28.5 abs/1 boundary-case fix").
3. **If DREAM's output changed**, that is a DREAM bug. Fix the
   bug. Do not regenerate the oracle to match.

Regenerating an oracle to make a failing test pass is the explicit
anti-pattern. The oracle exists to catch silent drift; circumventing
it defeats its purpose.

## Consequences

- Every BIF, every bytecode instruction, every BEAM-observable
  shape has a committed proof of behavioural equivalence.
- Bumping the pinned OTP version means regenerating every oracle
  and reviewing every diff. This is expensive; it is the right
  expensive.
- New BIFs ship with their oracle inputs. The xtask gen command
  is part of the BIF's PR, not a follow-up.
- The oracle infrastructure (`dreamvm-test-harness`,
  `dreamvm-test-fixtures`) is load-bearing v0.1 work. It is **not**
  a "build it later" concern; the v0.1 interpreter ships against
  oracles, not against vibes.

## What this does not say

- Property tests are still useful, just not sufficient. They
  catch invariants that span large input spaces; oracles pin
  specific known truths. Both, not either.
- Constructed-input tests are fine for DREAM-internal invariants
  (term comparison, atom interning idempotence). The oracle
  discipline applies to BEAM-observable behaviour.
- A failed oracle is not necessarily a DREAM bug. OTP regressions
  do happen; the audit step distinguishes "OTP regressed" from
  "DREAM regressed."

## Amendments

**Generator must regenerate; a narrow `curated` carve-out is the only
exception (added 2026-06-11).**

The Decision says "the xtask command is the single authoritative way to
refresh an oracle: hand-edits to oracle files are not allowed." A
two-round audit found three Required-tier generators in violation:
`gen-bif-oracle`, `gen-interp-oracle`, and `gen-exception-oracle` were
*probe-only* -- they drove `erl` over a representative subset, confirmed
those entries, and instructed the maintainer to hand-curate the rest.
That defeats the discipline for the un-probed entries (a human can
mistranscribe OTP's output and the oracle still passes), and the
committed files still named the probe command as their provenance.

This amendment settles the discipline:

1. **Full regeneration is the rule.** For every Required-tier oracle,
   `gen-<crate>-oracle` drives the pinned OTP over the *entire committed
   input set* and writes the resulting outputs. The generator -- not a
   human -- authors every reproducible entry. A reproducible entry is
   one whose canonical output is a deterministic function of a curated
   input the generator can feed to OTP (the common case: a BIF call, an
   interpreted fixture's return / exception / reduction count, an
   exception-class taxonomy lookup).

2. **The `curated` carve-out is the ONLY hand-authored shape, and it is
   narrow.** Some oracle entries genuinely cannot be mechanically
   regenerated: a value that is non-deterministic (a distribution
   handshake nonce, a fresh ref/pid serial), time-dependent, or that
   would require standing up a live multi-node / stateful setup the
   generator cannot reproduce in a `-noshell` probe. Such an entry is
   tagged `curated = true` with a `curated_reason = "..."` naming why it
   is not reproducible. These are the only entries a human may author,
   and the reason must be a real non-reproducibility, not "the generator
   does not cover it yet."

3. **The generator fails on drift of any non-`curated` entry.** Running
   `gen-<crate>-oracle` in its verify mode (the read-only mode
   `gen-all-oracles` uses) must error if regenerating any non-`curated`
   entry from OTP produces a value different from the committed one --
   exactly the "catch silent drift" property the original Decision
   demands. `curated` entries are exempt from the regenerate-and-compare
   check (there is nothing to regenerate) but are still asserted against
   DREAM by the crate's oracle test.

This does **not** weaken the no-hand-edit rule; it formalizes the single
principled exception and removes the ambiguity that let "hand-curate the
rest" masquerade as compliance. Making the three named generators full
regenerators (with `curated` tags on the genuinely-non-reproducible
minority) is a tracked test-infra chunk
(`docs/process/backlog.md`, "Audit round 2"). The same carve-out retro-
actively sanctions the existing curated entries in the `dreamvm-jiffy`
and `dreamvm-distribution` oracles (community-NIF semantics and
handshake nonces respectively), which must carry the `curated` tag +
reason once their generators adopt this shape.

**Transitive discharge satisfies the Required tier for a
re-implementation (added 2026-07-25).**

A crate can be Required-tier -- its output observable from a `.beam`
file -- and still have no oracle of its own, because it is a second
implementation of a surface another crate already oracles against C
BEAM. `dreamvm-jit-cranelift` is the case in hand: it re-implements
what `dreamvm-interp` executes, and it is checked by an
interpreter-versus-JIT equivalence suite rather than a JIT-specific
captured oracle.

That discharge is valid, under two conditions:

1. The crate it composes with carries a Required-tier oracle against
   C BEAM covering the same behaviour.
2. The equivalence suite proves the crate under test *actually ran*.
   Equivalence is vacuous if the candidate silently fell back to the
   already-oracled implementation, so every equivalence case asserts
   the intended path was entered -- for the JIT, that the candidate
   compiled and activated natively.

Where both hold, do not add a second captured oracle: it re-proves the
composed crate's oracle at real maintenance cost and gives two files
that must be regenerated in lockstep. The scope doc of a crate
discharging transitively says so, and names the oracle it leans on.

This does not widen the Optional tier. A crate whose behaviour is
BEAM-observable and is *not* a re-implementation of an oracled surface
still owes its own oracle.
