# 0028: Term-build residual -- pooling allocator now, bump-build arena deferred

Status: Accepted. Increment 1 (jemalloc default flip) LANDED at the v0.7 cut
(2026-07-11); option B (bump-build arena) remains measurement-gated / deferred.
Date: 2026-07-11

Relates to: ADR 0009 (feature-gated unsafe perf), ADR 0013 (narrow `Term`),
ADR 0021 (necessary-FFI unsafe), ADR 0023 (v0.7 perf goal). Design:
`docs/design/term-build-arena.md`. Evidence:
`docs/perf/runs/term-arena-probes-2026-07-11.md`.

## Context

DREAM allocates one `Rc<Boxed>` heap box per boxed term node (tuple, map, binary,
float, bignum, ...) via `tagged.rs::boxed_alloc`. Four independent profiles
(jiffy decode, gen_server `$gen_call`, msgcopy, crypto AEAD out-copy) converge on
this per-node alloc as the largest structural term-surface residual after the cons
slab pool + copying collector + immediate-atoms flip banked the cons axis. OTP has
no such per-node malloc: it bump-allocates boxed objects as flat word arrays on
the process heap (`HAlloc` / `erts_produce_heap`).

Task #59 asked whether DREAM should build a term-build ARENA to close this: either
(A) recycle the `Rc<Boxed>` allocations (a slab/pool), or (B) hold boxed payloads
as arena-resident word arrays the copying collector traces + relocates (OTP's
model, a Term-representation flag-day).

## Decision

**Adopt option A -- the pooling allocator -- as the boxed-build residual's answer,
and DEFER option B (the bump-build arena) to a measurement-gated NORTHSTAR
Term-rep program.** Grounds, measured (probe doc):

1. The isolated boxed-build cost is 3.11x an OTP-style bump floor today. A pooling
   allocator (already wired, `alloc-jemalloc` / `alloc-mimalloc`, tasks #27/#42)
   captures ~86% of that -- verified on the real jiffy encode+decode row at
   **-17% instructions, zero code change**. The bump arena's marginal over the
   best pooling allocator is ~14% of the removable cost, which is low single
   digits on real rows.
2. Option B is a Term-rep flag-day: it re-represents `Boxed`'s flat variants as
   word arrays on a variable-size bump heap the collector must trace + relocate,
   under `unsafe-arena` with a Miri/ASan matrix, in a Term-rep exclusion window
   (ADR 0013 / narrow-term playbook serialization). The immediate-atoms flip -- a
   SMALLER term-rep change -- landed net-mixed (~1% rows). A larger flip for a
   ~14% structure marginal is poor ROI absent a trigger.
3. Option B's genuine edge over option A is RSS, not speed: bump + bulk-discard is
   leaner than per-thread allocator arenas (the +5-12% RSS that blocked the #42
   default flip). That -- and allocator-independence -- is why option B is fully
   designed and kept ready, not killed.

Concretely:

- **Increment 1 (LANDED, v0.7 cut 2026-07-11):** `alloc-jemalloc` is now a
  default feature of `dreamvm-cli` (the RSS-conservative pick), validated behind
  the full acceptance battery on a clean box + the ADR 0021 necessary-FFI
  adjudication (the #42/#73 decision; battery in
  `docs/perf/runs/jemalloc-decision-2026-07-11.md`). It banks the term-churn rows
  (jiffy -22%, etf -9%, timer -8% ins) at flat RSS; `alloc-mimalloc` stays the
  opt-in for compile-heavy workflows. The INDEPENDENT point wins #58b
  (adopt-not-copy `Term::binary`) and #66 (socket single-build) ride their own
  tracks -- they are not arena increments and land v0.8-parallel / v0.9.
- **Option B (deferred):** designed in `docs/design/term-build-arena.md`
  (ownership model, hybrid GC integration, arc-A rules, failure safety, the
  B0->B3 increments, gates). Built ONLY when a trigger fires.

## Triggers to revisit option B

1. The pooling allocator ships AND a re-profile shows the residual `Rc`-structure
   layer still clears the ADR-0009 >=20% bar on a real row (the probe predicts it
   will not).
2. The pooling allocator is permanently declined on RSS grounds -- option B then
   becomes the only RSS-conservative path to the boxed-build win.
3. A boxed-build-BOUND workload appears whose build fraction makes the ~14%
   structure marginal a >=20% row win (none on the v0.7 horizon).

## Consequences

- **Easier:** the boxed-build residual gets a large (~17% jiffy), safe, zero-risk
  win now via a dependency swap -- no term-model surgery on the v0.7 clock. The
  hand-rolled slab pool (msgcopy S4b) is closed: strictly dominated (same win as
  the allocator, more risk).
- **Harder / deferred:** the last ~14% of the boxed-build cost stays until a
  trigger justifies the flag-day. The design is banked so the trigger, if it
  fires, does not re-derive it.
- **Gates carried:** the allocator default flip needs ADR 0021 (necessary-FFI --
  a pooling allocator is the canonical necessary native dep) + the full acceptance
  battery (behaviour-affecting default change; ADR 0009's acceptance discipline,
  not its >=20% unsafe criterion, which does not apply to a safe dep swap). Option
  B, if triggered, needs its own acceptance under ADR 0009's `unsafe-arena` gate +
  a Term-rep exclusion window.
- **Open for the steward:** confirm the deferral (design doc section 7), and the
  RSS-vs-risk weighting that decides whether a long-running-node RSS constraint
  ever makes option B preferable to shipping a pooling allocator.
