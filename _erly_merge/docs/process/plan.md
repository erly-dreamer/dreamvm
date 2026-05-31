# erly plan

The rolling plan: *Now* plus the immediately-next item, and the
forward-looking framing around them. Past items are pruned; the doc is
forward-looking and stays small because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives in
each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
This doc carries neither; it names the current work-unit and points at the
others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem (groomed
by the periodic audit), not a reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the phase. Once a chunk reaches
  DoD, its narrative moves to *Last completed*.
- *Last completed* is **capped at one item** and overwritten
  on each chunk completion -- not appended to. The git log is
  the canonical history; this section is just the most-recent
  hand-off for an agent picking up cold.
- A "chunk" is the DoD-reaching unit, not the commit -- a
  buildout that ships across buildout + review-fix +
  status-flip commits is one chunk; replace *Last completed*
  when the chunk lands, not after each commit within it.
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in
  full; per-crate as a one-line survey pointer whose detail lives in
  the crate's scope doc). It does NOT accumulate here. *Open
  questions* below is for genuinely-undecided items only -- decided
  -not-done is backlog.

**Status-accuracy + readiness fleet pass -- wave 2** (top-of-`backlog.md`).
The first wave -- `erly-file-host-{core,blocking,tokio}`,
`erly-pg-host-{core,blocking,tokio}`,
`erly-supervisor-host-{core,blocking,tokio}`,
`erly-global-host-{core,blocking,tokio}` -- shipped `ready (v0.1)` together.
The remaining host-tier `ready candidate` siblings -- `erly-code-host-*` and
`erly-genserver-core` / `erly-genserver-tokio` (where blocking already shipped
`ready`) -- ride the next walk through ADR-0005's release-readiness
checklist, coherent across the fleet. The `erly-io-host-*` trio shipped
`anticipated` and needs its first walkthrough before joining; that is wave 3
of the pass.

## Up next

Items behind *Now*, all in `backlog.md`:

- **Status-accuracy + readiness fleet pass -- wave 2** (next): the
  remaining `ready candidate` host-tier crates (`erly-code-host-{core,blocking,tokio}`,
  `erly-genserver-core`, `erly-genserver-tokio`) walk ADR-0005's
  release-readiness checklist and flip to `ready (v0.1)` coherently. Wave 1
  closed (`file-host`, `pg-host`, `supervisor-host`, `global-host` trios all
  shipped `ready (v0.1)`).
- **Wave 3 of the pass** (after wave 2): `erly-io-host-{core,blocking,tokio}`
  (currently `anticipated`; needs its first walkthrough, then flip).

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Status-accuracy + readiness fleet pass -- wave 1: four host families flip
to `ready (v0.1)` together.** `erly-file-host-{core,blocking,tokio}`,
`erly-pg-host-{core,blocking,tokio}`,
`erly-supervisor-host-{core,blocking,tokio}`, and
`erly-global-host-{core,blocking,tokio}` shipped the coherent `ready` flip
through one ADR-0005 release-readiness walk each.

Per-crate, all twelve scope docs now carry the ADR-0005 template header
block (`Status: ready` / `Release: v0.1` / `Layer: 8`) in place of the
ad-hoc bold-Status lines; `## Out of scope` split into `### Out of domain`
and `### Deferred (with engineering reason)` subsections; explicit
`## Definition of done`, `## Performance budget`, `## Runtime stance`, and
`## Open questions` sections added (bridge crates inherit from `-core` with
one-line forward references). `erly-file-host-core` was stale at
`anticipated` despite the bridges sitting at `ready candidate`; flipped
directly to `ready`.

The two deferred-with-trigger items the walk surfaced surfaced the need for
a principled host-crate carve-out from ADR 0008 (the four scope docs first
reached for "host-crate analogue of ADR 0016"; review found that
overreaches -- ADR 0016 is scoped to adapter crates with no behavioural
choice, and hosts have behavioural choice). The chunk closed with ADR 0036
(host-crate oracle carve-out: deferred-until-harness) as the parallel to
ADR 0010 (view crates) and ADR 0016 (adapter crates), naming the three
postures (deferred / owns / N/A) and the current host-fleet exemplars.
`erly-supervisor-host-core` reclassified its ADR-0008 differential oracle
from "must-build-before-ready" to "deferred-with-engineering-reason" under
ADR 0036; the cross-substrate state-machine tests, the
`is_clean_shutdown` truth table, and the bridge integration tests pin
behaviour in the interim. The supervisor's `substrate.exit` fire-and-forget
path (`pump_next` / `escalate_in_flight`) was documented as out-of-domain:
OTP's `exit/2` is fire-and-forget by contract, the shipped substrates are
infallible at that op, and foreign-substrate consumers (DREAM) own their
own recovery path. `erly-global-host-core` named its ADR-0008 oracle "N/A
at v0.1" explicitly -- HashMap-backed local registry has no wire format
to differential against; the cluster-wide synchronisation surface is
out-of-domain for this crate.

The roadmap at-a-glance table consolidated to one row per family
(`erly-{file,supervisor,pg,global}-host-{core,blocking,tokio}` | layer 8 |
status `ready (v0.1)`) replacing the earlier split blocking/tokio rows that
still showed `anticipated` after the NodeSubstrate retrofit landed.
A small pg-host probe doc-comment pointing at a stale test path was fixed
in passing.

Tests: `cargo test -p` across the twelve crates green (75/8/8 for
file-host {core,blocking,tokio}; 47/3/5 for pg-host; 11/50/16 for
supervisor-host; 4/22/17 for global-host). Preflight green.

## Recent discoveries

(empty -- prior discoveries routed to scope docs / by-design / git
log; see the *Update protocol* note above on the loop's expected
state for this section.)

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`erly` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

Genuinely-undecided items only. Decided-but-not-done work is in
`backlog.md`; per-crate questions live in each crate's scope-doc *Open
questions* section.

- **Sibling-repo references in committed docs/rustdoc (POLICY CALL).** ~10
  `crates/*/src` rustdoc comments and ~11 `docs/` files (ADRs 0010/0011,
  design 01/02, several scope docs, by-design, companion) name sibling-repo
  crates as "(in rizer-tools)" -- `rizer-spec-diff`, `rizer-cover-report`,
  `rizer-hcr-safety` -- against `feedback_no_outside_repo_paths`, in public
  rustdoc that ships. The clearest instance
  (`erly-code-server-model::ModuleVersion`) is already reworded as the
  template. The rest needs a maintainer policy decision on SCOPE before a
  sweep: src rustdoc + scope docs are clear candidates to scrub; ADRs are
  arguably historical record and the design/architecture docs may
  intentionally describe the erly<->rizer ecosystem split. Do not blind-sweep
  -- it would erase deliberate ecosystem context.
- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears.
- **Foundation-buildout open question.** `erly-dist-pool-blocking` parallel
  fan-out trigger (which workload makes the benchmark fair) is the only
  load-bearing one remaining. (`erly-node-blocking` Mode C concurrency is
  resolved per ADR 0023; `erly_companion` deployment is resolved via the
  bundled `.beam` matrix.)
- **`LowLevelInstruction` consolidation.** `erly-relup` defines a
  strict-subset enum; `erly-appup` defines a unified enum. Reconciliation
  earns its place when a downstream consumer confirms which representation
  consumers prefer.
- **Post-handshake `DistBlockingError` variant consolidation.** The
  `DistEvent::Closed` reason-payload half is done (ADR 0026). Collapsing the
  per-shape post-handshake variants (`PeerNotResponding`, `Read`, `Write`,
  `DecodeAfterHandshake`) was deliberately not done -- they carry typed
  sources and return outside the closure path. Revisit only if a consumer
  surfaces real friction from the variant count. (The blocking `-live` path
  still folds to a bare `NodeDown`; the async path threads the real
  `ClosedReason` -- revisit the blocking side if a consumer needs to branch on
  the reason inside a blocking `-live` call.)
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named.
- **erldist oracle residual variance in 4 scenarios.** A known deferred item;
  detail in `docs/crates/erly-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
