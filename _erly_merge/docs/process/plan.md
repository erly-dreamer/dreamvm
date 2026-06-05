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

**No active *Now* item.** Pull the next item into *Now* from
`backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **Periodic-audit continuation.** Axis-1 batches 1-9 closed
  (scope-doc-vs-code coherence); axis-2 batches 1-5 closed
  (by-design coverage); axis-3 batches 1-12 closed (149/149;
  saturation); axis-4 batches 1-11 closed (149/149; saturation).
  See `periodic-audit.md` for axis/batch status. Fix waves track
  each audit one-for-one (drift / cosmetic items resolved before
  next batch). Axes 5-10 (identity duplication, ADR-0010
  misapplication, citations, backlog grooming, open-Q mechanism
  drift, anticipated-methodology) covered opportunistically as
  drift surfaces; not on a per-batch cadence.
- **`OtpClusterFixture` v2 enhancements (deferred).** v1 supports
  uniform N-node clusters (2..=5). Deferred until a consumer
  surfaces concrete need: `OtpClusterSpec::from_specs(Vec<OtpNodeSpec>)`
  for per-node specs, and lifting the size cap above 5.
- **Small followups (XS each, opportunistic):**
  - **`erly-supervisor` `significant` map key**: ChildSpec builder
    currently omits the OTP-24+ `significant => boolean()` flag;
    deferred with the `auto_shutdown` supervisor-flags pairing
    note. Earns its place if a consumer needs the matched pair.

Three `MockAdapter` modes remain design-blocked per
`by-design.md`: mode 5 (`with_lifecycle_script`, needs a
`MockDistConnection` at the blocking tier), mode 7
(`with_handshake_cert`, TLS-tier verifier mock, not Adapter-tier),
and mode 8 (`with_panicking_handler`, needs a Node-tier
wrapper).

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Doc-tree review + cleanup session (2026-06).** Drove the
forward-looking-not-dumping-ground bar across the full
`docs/` tree.

- *Phase A -- graveyard purge.* 47 self-labeled-graveyard
  docs removed: 43 post-saturation audit-findings reports,
  `docs/companion/erly_companion.md` (superseded), three
  process/design snapshots (wishlist-session-bootstrap,
  concurrency-buildout-plan, otp-fixture-start-cluster).
  11 dangling cross-refs redirected.
- *Phase B -- scope-doc sweep.* 10 haiku agents read all 150
  `docs/crates/*.md` end-to-end. 5 concrete drift bugs fixed
  + 2 retrospective-prose blocks tightened.
- *Phase C -- top-level + design + stewardship + upstream +
  ADR sweep.* 6 haiku agents covered by-design.md, design/,
  process+stewardship, upstream-*+indexes, all 36 ADRs, and
  the CLAUDE.md/AGENTS.md inline catalog. Result: clean
  overall, modulo workspace `-live` drift.
- *Phase D -- post-haiku cleanup.* Workspace-wide `-live`
  -> `-blocking` rename drift sweep (21 stale instances
  across 6 docs). ADR amendments threaded (0024<->0025
  amendment markers, 0029/0032 broken `sweep/...` refs
  removed, 0029 rename tense fixed). ADR 0021 file renamed
  `0021-rizer-dialect-crate.md` -> `0021-erly-dialect-crate.md`
  to match the README link target. CLAUDE.md/AGENTS.md ADR
  0036 description corrected from "extends ADR 0016" to
  "amends ADR 0008 (parallel to ADR 0010 and 0016)".

Backlog absorbed the session's findings. loop.md Q2 now
mandates a write-time ADR-cite-check at scope-doc creation.
Remaining flagged items are stylistic-only and ride the
standing periodic-audit cadence.

Prior wave detail lives in git log; older "Last completed"
entries removed under the same forward-looking-not-dumping-
ground bar this session enforced workspace-wide.

## Recent discoveries

(empty -- discoveries get distilled and routed to backlog /
scope docs / stewardship at each loop step; a non-empty section
after a commit means the loop was not followed)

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

- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears. Workspace-level, not per-crate -- belongs
  here, not in a scope doc.
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named. Genuinely-undecided shape (which formats in one crate vs split
  per source); not yet routable to a scope doc because no scope doc exists.

Routed out this session (decided-where-they-belong, not undecided):
`LowLevelInstruction` consolidation lives in `erly-relup.md` (the "eventual
1.0 sweep" note); post-handshake `DistBlockingError` variant consolidation is
`erly-erldist-blocking.md` Open Q5; the dist-pool fan-out benchmark workload
is `erly-dist-pool-blocking.md` Open Q5; erldist oracle residual variance is
`erly-erldist.md` Open Q8 (already there; plan pointer dropped).
