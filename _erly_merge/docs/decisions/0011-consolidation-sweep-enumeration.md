# 0011: Consolidation sweeps enumerate all crates with local copies

Status: Accepted (amends ADR 0004)
Date: 2026-05-09

## Context

ADR 0004 establishes that identity types and their associated
predicates / helpers live once in `rizer-symbols`. The rule is
clean for greenfield work: a new crate that wants a "kind of
atom" updates `rizer-symbols` rather than forking.

The case ADR 0004 does not speak to is the *migration* path:
when a duplicated helper has accumulated across N crates and
the workspace decides to consolidate it into the canonical home,
how do we ensure all N copies are caught?

Two recent failures expose the gap:

1. The phase-6 cumulative review caught a `ModuleDiff` name
   collision between `rizer-beam-diff` and `rizer-spec-diff`.
   The collision was visible to a fresh reader; the per-crate
   reviewers did not see it because each was scoped to a single
   crate.

2. The atom-quoting consolidation (commit `43d653c`) pulled
   `is_bare_atom_name`, `is_reserved_word`, and `push_atom_name`
   into `rizer-symbols`. The pre-consolidation grep enumerated
   four crates with local copies (`rizer-erl-ast`, `rizer-spec`,
   `rizer-appup`, `rizer-erl-term`). The cumulative review caught
   that `rizer-relup` was a fifth -- carrying the same drift
   bugs the consolidation was designed to fix (missing `xor` in
   the reserved-keyword list; missing the low-control-char
   escape arm). The four-crate scope was an enumeration miss,
   not a design miss.

In both cases the surrounding tooling (clippy, fmt, layer
checks, tests) did not surface the problem because the
duplicates compiled cleanly and the test suites did not
exercise the edge cases the duplicates had drifted on.

The pattern is: a consolidation sweep that misses one crate
leaves the duplicate-with-drift in place, and the sweep's stated
benefit (single canonical home, no drift) is silently
unrealised for the missed crate.

## Decision

When a consolidation sweep lands -- a commit that extracts
duplicated logic into a single canonical home per ADR 0004 --
the commit explicitly enumerates **all** crates in the
workspace with local copies of the duplicated logic, not just
the crates the sweep happens to be touching for other reasons.

Concretely, the discipline:

- Before drafting the consolidation, run a workspace-wide
  search for the helper by *every* known shape: function name,
  variant names, reserved-word lists, escape-loop bodies. The
  search scope is `crates/*/src/`, not a hand-picked subset.
- The commit message lists every crate touched by the sweep
  and -- briefly -- each crate's pre-consolidation drift state
  (e.g. "rizer-relup was missing `xor` from its reserved
  list"). This makes the audit trail visible at PR time and
  forces the author to actually open each file.
- If a search turns up a crate with a local copy that the
  sweep would not naturally touch (because the sweep's
  primary purpose was somewhere else), the sweep includes
  that crate anyway. Partial sweeps are not allowed; either
  every crate goes, or the sweep waits.
- A cumulative cross-chunk review on top of the per-chunk
  review is the second line of defence. It reads the commit
  with fresh eyes and is more likely to notice an enumerated
  set that doesn't match the workspace's actual state. The
  pattern is established (phase-6 cross-trio review caught
  the `ModuleDiff` collision; phase-6.5 cumulative review
  caught the `rizer-relup` miss).

The discipline applies equally to:

- Identity-type extractions (the original ADR 0004 case).
- Identity-related predicate or printer extractions
  (atom-quoting, the case that earned this ADR).
- Same-layer-DAG service-consumption extractions (when a
  service-providing crate gets pulled out from under several
  consumers).
- Future extraction patterns we have not yet named.

## Consequences

- Authors of consolidation work pay an upfront enumeration
  cost: a workspace-wide grep per helper variant. This cost
  is small relative to the cost of leaving a missed crate
  with stale drift in place.
- The cumulative-review pattern earns its place not just for
  catching cross-chunk seams (the phase-6 motivation) but
  also for catching enumeration misses on consolidations.
  Both phase-6 and phase-6.5 cumulative reviews caught real
  bugs; the pattern is now load-bearing.
- The "partial sweeps are not allowed" rule may slow a
  consolidation when the author lacks the bandwidth to update
  every consumer at once. The escape hatch is to defer the
  sweep until that bandwidth exists, not to ship a partial
  one. This is a deliberate trade: a one-week delay is
  cheaper than a six-month-undetected drift in one crate.
- ADR 0004 stays "Accepted" -- its core rule (identity types
  live once) is unchanged. ADR 0004 will gain a header note
  pointing here.
- This ADR generalises beyond ADR 0004's specific scope
  (identity types) to all consolidation work. If a consolidation
  is appropriate for a non-identity helper -- a pretty-printer
  format, a shared enum -- the same enumeration discipline
  applies.

## What this does not say

This ADR does not require that all duplicated logic be
consolidated. The decision *whether* to consolidate is a
separate judgement (3-similar-things-may-not-yet-need-an-
abstraction, etc.). This ADR governs *how* consolidation is
done once the decision is made.

It does not require an automated tool to detect duplication.
The current tooling (workspace-wide grep, manual review) is
sufficient when paired with the cumulative-review discipline.
A future automated duplication detector (e.g. a clippy
extension or a custom xtask check) would be welcome but is
not required by this ADR.

It does not retroactively require auditing past consolidations.
Both surfaced cases (`ModuleDiff` rename, `rizer-relup`
atom-quoting) have been resolved. Future consolidations follow
this rule going forward.

## Amendment: applies to all duplicated cross-crate types, not just atom-quoting helpers

The phase-7.5 cumulative review surfaced `MonitorTarget` defined
byte-for-byte identically in `rizer-erldist::message` and
`rizer-crashdump::types`. The consolidation-sweep enumeration
discipline in this ADR initially described the pattern in terms
of atom-quoting helpers (the concrete case that earned it).

The enumeration discipline applies equally to **identity types**
and any other duplicated cross-crate type, not just predicate or
printer helpers. The `MonitorTarget` incident is the case study:
a workspace-wide grep before consolidation is the correct first
step; the commit message enumerates every crate touched and their
pre-consolidation state; partial sweeps (e.g. consolidating only
the erldist copy and leaving crashdump's copy in place) are not
allowed.

`rizer-cluster`'s `MonitorInfo` was also reviewed during the
sweep. Its `Name { name, node }` extension is a legitimate
divergence from the base shape: the live-introspection case
resolves the registered name to a specific node, which is not
a field that the wire-protocol or crash-dump cases can populate.
Reviewing extended shapes during a sweep and explicitly accepting
or rejecting the divergence is part of the enumeration discipline.

The pre-consolidation state for the phase-7.5 sweep:
- `rizer-erldist::message::MonitorTarget` -- `{ Pid(Pid), Name(Atom) }`,
  derived `Debug + Clone + PartialEq` only (missing `Eq + Hash + Ord`).
- `rizer-crashdump::types::MonitorTarget` -- identical shape,
  derived `Debug + Clone + PartialEq + Eq` (missing `Hash + Ord`).
- `rizer-cluster::process::MonitorInfo` -- extended shape
  `{ Pid(Pid), Name { name: Atom, node: Atom } }`, legitimate
  divergence, left untouched.
Both copies consolidated into `rizer-symbols::MonitorTarget`
(derives `Debug + Clone + PartialEq + Eq + Hash + PartialOrd + Ord`)
and re-exported from each crate's public surface.
