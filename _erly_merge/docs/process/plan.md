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

**No active *Now* item.** The recent session shipped the tokio
sibling-tier readiness fleet pass (8 capability-tokio sibling
crates flipped from `anticipated (Wave 4)` to `ready (v0.1)`,
matching the host-tier pass shape), the `erly-cover` parser
scope flipped to `ready (v0.1)` with the BIF-codec relocation
deferred with a concrete engineering reason, and the 2026-06
sweep-tail XS scope-doc fixes. Pull the next item into *Now*
from `backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **Weak-deferral tool-builder-test sweep.** Pre-1.0 discipline pass
  across ~12 *Deferred* entries whose reasoning ("no consumer yet",
  "earns its place when") violates `scope-and-completeness.md`. Per
  site: run the tool-builder test, then promote / reclassify /
  document the engineering blocker. Some sites resolve to doc-only
  edits (`erly-sys` typed sub-shapes); others (`erly-tracer-client`
  connect/read timeouts, `erly-ttb` pid-info enrichment) likely
  resolve to "in-domain, ship pre-1.0," meaning real code work.
  Detail in `backlog.md` Cross-cutting work.
- **`erly-otp-harness` pending-implementation backlog.** Five
  MockAdapter modes + four OtpFixture extensions + MultiMockAdapter,
  each blocking specific consumer-tier tests. Detail in `backlog.md`
  Cross-cutting work.
- **Wave 2 in-progress DoD walks** (`erly-erldist-tokio`,
  `erly-erldist-tls-tokio`, `erly-rpc-tokio`). The three Wave-2
  crates are at `Status: in progress`; each carries a substantial
  scope doc, but the ADR-0005 DoD walk and Status flip are still
  pending. Bigger walks than the Wave-4 capability-tokio-sibling
  flips that closed this session; wire-protocol crates whose DoD
  walks may surface real scope-doc-vs-code drift findings (like the
  audit-followup wave) requiring code fixes, not just doc edits.
  Detail in `backlog.md` Cross-cutting work.
- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  (ADR 0030; trigger: before promoting the blocking pool to `Status:
  ready`). The big-engineering remaining item, gated.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Tokio sibling-tier readiness fleet pass (2026-06).** Nine
scope-doc readiness commits across three rounds plus an XS
sweep-tail batch, all merged to main:

- **Round 1 (capability-tokio short-doc fill-ins).** Five tokio
  sibling crates flipped from `anticipated (Wave 4)` to
  `Status: ready (v0.1)`: `erly-code-tokio`,
  `erly-instrument-tokio`, `erly-msacc-tokio`,
  `erly-persistent-term-tokio`, `erly-process-info-tokio`. Each
  scope doc rewritten from a 22-61-line stub to full
  ADR-0005 template conformance, mirroring its `-blocking` sibling
  with tokio-specific deltas (async signatures, runtime stance,
  `NodeDown`/`DriverGone` async-only variants, ADR-0016 oracle
  carve-out posture). Five sonnet subagents dispatched in
  parallel; PM-applied review fixes consolidated header format
  to `Status: ready` + `Release: v0.1` on separate lines and
  replaced one "no consumer yet" deferral framing.

- **Round 2 (capability-tokio mid-doc readiness flips).** Three
  more tokio sibling crates: `erly-global-tokio`, `erly-pg-tokio`,
  `erly-supervisor-tokio`. Same pattern; review fixes filled in
  prose for five supervisor-tokio error variants the code block
  listed but didn't annotate, and aligned all three crates'
  realotp deferral framing to the canonical ADR-0016 carve-out
  reasoning.

- **Round 3 (cover split-status).** `erly-cover` restructured
  from `anticipated (widened scope)` to `Status: ready` (v0.1).
  The `.coverdata` parser was already complete with a differential
  oracle against `cover:import/1`; the BIF-codec widening (encoders
  / parsers / typed reply shapes for `code:set_coverage_mode/1` /
  `code:get_coverage/2` / `code:reset_coverage/1` /
  `code:coverage_support/0`) moved into a Deferred entry naming
  the concrete engineering blocker: the helpers ship in
  `erly-cover-blocking::native` and relocating them to the
  sans-io tier requires moving sources, updating imports, and
  authoring a sibling BIF differential oracle. Trigger: ahead of
  `erly-cover-tokio`, which cannot depend on `erly-cover-blocking`
  per layer rule.

- **XS sweep-tail batch.** Five doc-only fixes from the 2026-06
  sweep: `erly-fprof` Aggregation-oracle Deferred entry removed
  (oracle shipped); `erly-spec` Nominal-types mislabel deleted;
  `erly-erpc-host-blocking` deferral framing consolidated;
  `erly-trace-events` DoD gained streaming-resync-iterator
  test bullet; `erly-eprof-blocking` Open Q5 rewritten as
  RESOLVED with mechanism corrected (group-leader inheritance,
  not -noshell) and `Rpc::set_default_gleader` mitigation cited.

Not flipped (correctly): `erly-app-control` stays `anticipated`
(0 `src/`, DREAM as named future consumer); `erly-fprof` was
already at `Status: ready`; the three Wave-2 in-progress crates
(`erly-erldist-tokio`, `erly-erldist-tls-tokio`,
`erly-rpc-tokio`) are bigger walks queued behind the
weak-deferral sweep.

**Prior chunk -- audit-followup wave #2 -- `erly-rpc`
Cancelled-tombstone leak removal + ADR 0004 pub-type-alias
amendment + downstream doc scrub.** Detail in git log.

**Prior chunk -- audit-followup wave #1 (2026-06-03).**
SendNetTickFailed typed-source widening (~30 sites, 14 crates,
dropped Copy); erpc-host-tokio bounded reply channel;
supervisor-host Temporary branch deletion; DynamicNameAssigner
consolidation; Status::Pending sweep (all CORRECT + incidental
drive_install_pending leak fixed); two-pass scope-doc-vs-code
coherence sweep (9 drifts fixed). Detail in git log.

**Prior chunk -- external-auditor round (2026-05-29 ..
2026-06-03) closed.** All 34 findings files triaged across ~26
fix commits; OTP-fidelity ordering (genserver StopWithReply
ordering), coerce-on-malformed sweep (fprof / io-lib / erl-term
/ disk-log / code-host-core), resilience.md typed-source
widenings (fprof-blocking / anchor / erpc-host / dist-pool-blocking
/ trace-blocking), real protocol bugs (net_kernel:get_state /
erldist-tls-tokio acceptor wiring / dist-pool-tokio attempt
counter), in-domain feature gaps (erl-ast wildcard / NativeRecord,
supervisor-host retain-spec + ignore, msacc tuple counters), pre-1.0
dead-code (erly-spec never, crashdump CP arm). ~25 decline stanzas
appended to false-positives.md. Detail in git log; this audit-
followup wave addressed every concrete follow-up the round's
discoveries surfaced.

## Recent discoveries

Routed from the audit-round close (still relevant):

- **Audit-snapshot drift is real.** ~30% of the round's findings were
  ALREADY-DONE / STALE against late-May refactors. Future external rounds
  benefit from a clear cutoff SHA or a pre-round "rebase your reading"
  pass; otherwise PM spends triage cycles on shapes that no longer exist.
  Surfaced for future audit briefing.

- **Cross-cutting scope-doc-vs-code drift.** Eight crates had scope docs
  asserting shapes the code no longer matches (`erly-eprof-blocking`'s
  Pids variant + behaviour guarantee + error shape;
  `erly-erldist-tls-tokio`'s dropped TlsHandshake variant; mnesia's
  dcd_log header + temp-file extensions; supervisor-host scope/code
  divergence; etc). Per `feedback_periodic_cross_cutting_audits`, sweep
  siblings when a pattern surfaces. Worth a one-axis ADR 0005 release-
  readiness coherence pass via the periodic audit.

- **badrpc-gate ordering check + Result-match wrappers.** Cleanup-on-
  transport-failure patterns (start RPC -> on Err best-effort stop ->
  on Ok keep going) wrap the RPC in a `match Result<Term, _>` whose
  first branch is the transport-outcome match, not the term-shape
  match. xtask `check-badrpc-discipline`'s ordering subcheck doesn't
  follow same-file helpers and flags this as a violation; the project
  convention is the `// erly-no-badrpc-check:` annotation with a
  Result-vs-Term reason. `erly-cprof-blocking::client::sample` carries
  the precedent. Future cleanup-wrapping patterns will hit the same
  shape -- worth a by-design.md entry if the pattern recurs.

(Prior discoveries pre-audit: routed to scope docs / by-design /
git log.)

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
