# 0010: View-crate oracle inheritance

Status: Accepted (amends ADR 0008)
Date: 2026-05-09

## Context

ADR 0008 declared the differential-oracle discipline as the
canonical way format and protocol crates verify their behaviour
against OTP. Each format / protocol crate ships a committed
oracle file under `crates/<name>/tests/fixtures/`, regenerated
deliberately via `cargo xtask gen-<crate>-oracle`.

Phase 6 introduced six crates -- `rizer-spec`, `rizer-beam-diff`,
`rizer-spec-diff` (now in rizer-tools), `rizer-appup`, `rizer-relup`, `rizer-release`
-- that do not fit the format/protocol-crate pattern cleanly.
They are *view* crates: their inputs are already-decoded values
from upstream format crates (`Vec<Form>` from `rizer-erl-ast`,
`ParsedBeam` from `rizer-beam-format`, `&Term` from
`rizer-etf`), and their job is to walk those values and produce
typed projections (a `SpecDb`, a `ModuleDiff`, a `SpecDiff`, an
`Appup`, a `Relup`, a `Release`).

Five of the six shipped without a dedicated oracle, citing
"upstream coverage": the bias risk that ADR 0008 designed
against has already been pinned by `rizer-etf`'s,
`rizer-beam-format`'s, and `rizer-erl-ast`'s own oracles.
Property tests (round-trip, reflexivity, inversion) plus
real-fixture corpora cover the remaining surface that a
dedicated oracle would.

`rizer-spec` broke the pattern: it ships its own oracle. The
asymmetry was real but the criterion was unwritten -- only
plan.md's *Open questions* and the per-scope-doc reasoning
named it. With five exemplars now stable, the pattern earns a
written rule so future view-crate authors do not relitigate
the case from scratch.

This ADR is the rule.

## Decision

A view crate **inherits its oracle from upstream** when its
logic is **structural selection over already-decoded,
already-validated inputs**.

A view crate **owns its oracle** when it performs
**domain-specific interpretation** with the same bias risk as
a format decoder -- field extraction with defaults, arity
validation, multi-shape dispatch, or any logic where two
implementations could plausibly disagree.

Concretely, a view crate qualifies for inheritance when:

1. Its inputs come from a format / protocol crate that itself
   ships an ADR-0008 oracle (or from a successor view crate
   whose own discipline is recursively justified).
2. Its core logic is *walking* the input shape -- selecting
   fields, comparing values, building summary structures --
   not *interpreting* it.
3. The crate's correctness can be defended by:
   a. Round-trip property tests (parser inverse to a typed-to-
      Term builder, or diff-of-self idempotence) over a
      proptest-generated input space.
   b. A real-fixture corpus that exercises every documented
      surface variant.
   c. Per-error-variant unit tests asserting the specific
      diagnostic fires.

A view crate does **not** qualify for inheritance when:

1. It materialises defaults during parsing (the consumer always
   sees a fully-populated typed value, never a sentinel).
2. It validates arity or shape constraints that the upstream
   format does not enforce.
3. It dispatches across a documented sum of input shapes
   (e.g. seven variants of a single attribute form), where a
   bug could route the wrong shape to the wrong typed variant.

These signals together produce **bias risk equivalent to a
format decoder**, and the bias-risk argument that justifies
ADR 0008's discipline applies recursively.

### The phase-6 exemplars

For the audit trail and to anchor future view-crate authors:

| Crate              | Inherits or owns | Reason |
| ------------------ | ---------------- | ------ |
| `rizer-spec`       | Owns             | Materialises spec-form defaults; validates type-form arities; dispatches across `-spec` / `-type` / `-opaque` / `-nominal` / `-callback` / `-export_type` / `-optional_callbacks` form variants. |
| `rizer-beam-diff`  | Inherits         | Walks `ParsedBeam` (oracle-backed) and `Vec<Form>` (oracle-backed). Computes set differences and per-axis comparisons. No interpretation. |
| `rizer-spec-diff`  | Inherits         | Walks two `SpecDb` values from `rizer-spec`. Subtyping predicate is internal logic covered by property tests; no upstream-format-equivalent bias risk. (Crate moved to rizer-tools; row retained as audit trail.) |
| `rizer-appup`      | Inherits         | Walks `&Term` from `rizer-etf` (oracle-backed). The `from_term` probe escript runs `file:consult/1` -- a real external oracle for the term shape -- so the round-trip property + real-fixture corpus covers the same ground. The seven-arity `update` dispatch is bias-risk-adjacent but each arity has dedicated unit tests against constructed inputs. |
| `rizer-relup`      | Inherits         | Walks `&Term`. The strict-subset `LowLevelInstruction` enum reuses `rizer-appup`'s per-variant struct types; no new interpretation. Test pattern mirrors `rizer-appup`. |
| `rizer-release`    | Inherits         | Walks tarball bytes via `tar` + `flate2` (both pure-data crates with their own upstream coverage); the `.rel` term parsing reuses `rizer_etf::decode_term` (oracle-backed). Per-application BEAM bytes are surfaced as borrowed slices for downstream `rizer-beam-format` consumption -- no decode in this crate. |

The "owns" entry (`rizer-spec`) and the "inherits" entries are
not interchangeable: a future maintainer cannot simply remove
`rizer-spec`'s oracle on the grounds that "the others don't
have one." `rizer-spec`'s decode logic is bias-risk-bearing per
the criterion above; the oracle is load-bearing.

## Consequences

- View-crate scope docs no longer need to relitigate the
  oracle-or-not question from first principles. They cite this
  ADR and pick the matching column.
- The amendment narrows ADR 0008's "format / protocol crates
  ship oracles" to its intended scope: crates that decode wire
  bytes or interpret canonical formats. View crates that walk
  already-decoded values inherit per the criterion above.
- The "owns" criterion is conservative: it prefers an oracle
  when the crate's logic could plausibly disagree with a
  hypothetical second implementation. False positives (an
  inherits-eligible crate ships an oracle it didn't strictly
  need) are cheap. False negatives (an owns-eligible crate
  ships without one) are the failure mode this ADR is designed
  to prevent.
- The exemplar table is the audit trail for phase 6. Future
  view crates either match an existing pattern (inherits, like
  the four diff/walker crates) or earn a place in the "owns"
  column by naming the specific bias-risk-bearing logic.
- ADR 0008 stays "Accepted" -- its core discipline is
  unchanged. ADR 0008 will gain a header note pointing here.

## What this does not say

This ADR does not exempt view crates from real-fixture
corpora. Inheritance covers the *oracle* -- the canonical-
implementation cross-check -- not the test corpus itself. Every
view crate still ships a real-fixture corpus that exercises
its public surface; what changes is whether that corpus is
diff-checked against a committed oracle file or just structurally
asserted (counts, presence flags, round-trip equality).

It does not say that property tests are sufficient on their
own. The combination is load-bearing: round-trip properties
plus real-fixture corpora plus per-error-variant unit tests.
A view crate that ships only one of the three has a coverage
gap regardless of inheritance status.

It does not generalise to *protocol* view crates. Phase 6
produced format-side view crates only; a hypothetical view
over `rizer-erldist`'s message stream would re-evaluate against
this criterion (the bias risk of "did we route the right
message tag to the right typed variant?" is real, and the
answer is probably "owns" rather than "inherits"). The criterion
is the load-bearing guidance, not the phase-6 examples.
