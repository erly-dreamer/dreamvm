# DREAM plan

The rolling-resolution plan. Forward-looking. Detail decreases with
distance from *Now*.

See `loop.md` for how to update this file. Per ADR 0005, per-crate
detail lives in `docs/crates/<name>.md`; this doc names work units
and points at the canonical detail rather than duplicating it.

## Update protocol

- *Now* holds the in-progress chunk plus its DoD. One chunk at a
  time per loop.md's single-stream rule.
- *Last completed* is capped at one item and overwritten on each
  chunk completion. Git log is the canonical history.
- A chunk is the DoD-reaching unit (the cohesive buildout commit
  per loop.md), not the commit count.
- *Recent discoveries* gets distilled and emptied at each loop
  step.
- *Eventually* points at the roadmap; do not duplicate the
  roadmap here.

## Now

**v0.1 shipped (tag `v0.1.0`); awaiting v0.2 plan creation.**

The v0.1 milestone is complete:

- All 11 v0.1 crates at `Status: ready` per ADR 0005.
- `dreamvm-cli run factorial.beam factorial:fact/1 20` prints
  `2432902008176640000` end-to-end via the release binary.
- Differential oracle coverage shipped for `dreamvm-bif-erlang`
  (34 entries) and `dreamvm-interp` (10 entries) against OTP 28.3.
- GitHub Actions CI workflow at `.github/workflows/ci.yml`.
- Tag `v0.1.0` placed on the final commit.

See `CHANGELOG.md` for the full v0.1.0 entry.

The next session that picks this up to drive v0.2 should follow
**`~/projects/dreamvm-docs/bootstrap-next-release-plan.md`** —
that's the meta-process for creating the v0.2 plan and executing
it. Step 0 prereq checks, Step 1 build-the-plan, Step 2 execute,
end-of-milestone reflection.

When the v0.2 chunks land in this file, they replace the *Now*,
*Up next*, *Soon*, *Eventually* sections below.

## Last completed

**C5: tag v0.1.0** (2026-05-26). Bumped workspace version from
`0.0.0` to `0.1.0`; added `CHANGELOG.md`; finalized `README.md`;
tagged. End-to-end verification via the actual binary confirmed.

## Up next

(empty — v0.2 chunks land here when the v0.2 plan is created per
the bootstrap doc)

## Soon

(empty)

## Eventually

See `docs/design/02-roadmap.md` for the v0.2-v0.5 milestone arc.
v0.2 introduces the process model, mailboxes, generational GC, and
the `#[bif]` proc-macro. v0.3 begins distribution + OTP behaviours.
v0.4 lands the Cranelift JIT. v0.5 ships the Phoenix LiveView
clustered acceptance test.

## Recent discoveries

(empty)

## Open questions

- **erly-concurrency Wave 2 landing date.** DREAM v0.3 cannot
  start until `erly-erldist-tokio`, `erly-rpc-tokio`,
  `erly-epmd-tokio` ship at erly. v0.2 is insulated; confirm
  timing before v0.3 work begins. Per the bootstrap doc's
  "Working on erly directly" section, if those waves haven't
  landed when v0.3 starts, the agent picks up the erly side
  themselves.

## Substrate observations from v0.1 (input for v0.2 planning)

These are notes for the v0.2 plan-creation step. Each is also
captured as a memory entry under
`~/.claude/projects/-home-devuser-projects-dreamvm/memory/`.

- **Interpreter substrate reshape (v0.2 A-chunk candidate).** v0.1's
  `dreamvm-interp::Process` is single-pool with flat `x_regs`
  fields. v0.2 introduces `SchedulingPolicy` generic, `ProcessImpl<P>`
  shape, and type-erased `ProcessHandle` in `dreamvm`. v0.1 scope
  docs already document this as forward-compat; v0.2 unwinds the
  simplification. Structural change, not feature-bearing — should be
  among the first chunks.
- **xtask layout refactor (v0.2 late C-chunk candidate).** `xtask/
  src/main.rs` is ~750 lines with 5 subcommands at end of v0.1.
  v0.2's added oracle generators push toward unwieldy. Split into
  per-oracle modules under `crates/xtask/src/oracle/` per erly's
  pattern.
- **Test-harness term-notation parser extension (v0.2 A-chunk
  candidate).** `dreamvm-test-harness`'s `OracleEntry` parser
  supports integer literals only at v0.1. v0.2's BIF tests need
  atoms, lists, tuples in oracle entries. Cheap to extend.
- **Criterion benchmark harness (v0.2 C-chunk candidate).** v0.1
  performance budgets are all "projection, not measurement." v0.2
  introduces scheduling decisions where perf matters more. Land a
  criterion harness as a one-time infrastructure C-chunk; sets
  baselines for v0.3+.
