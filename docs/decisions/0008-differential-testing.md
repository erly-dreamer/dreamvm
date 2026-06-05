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
