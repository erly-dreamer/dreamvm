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

**No active *Now* item.** The recent session shipped the invariants-
bypass audit (closing the class the prior chunk's
`unregister_client_pid` find anticipated) plus the
double-subscribe OTP-fidelity tightening. Pull the next item into
*Now* from `backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **Tokio sibling-tier readiness fleet pass.** Analogous to the
  host-tier pass that closed last wave. The 2026-06 scope-doc sweep
  surfaced ~12 tokio sibling crates whose `Status: anticipated`
  framing is stale against substantial shipped `src/`. Same shape as
  the host-tier pass: per-crate ADR-0005 walk (DoD, scope-doc
  accuracy, oracle posture, Performance budget), coherent `Status`
  flip; NOT a bulk edit. Detail in `backlog.md` Cross-cutting work.
- **Weak-deferral tool-builder-test sweep.** Pre-1.0 discipline pass
  across ~12 *Deferred* entries whose reasoning ("no consumer yet",
  "earns its place when") violates `scope-and-completeness.md`. Per
  site: run the tool-builder test, then promote / reclassify /
  document the engineering blocker. Detail in `backlog.md`
  Cross-cutting work.
- **`erly-otp-harness` pending-implementation backlog.** Five
  MockAdapter modes + four OtpFixture extensions + MultiMockAdapter,
  each blocking specific consumer-tier tests. Detail in `backlog.md`
  Cross-cutting work.
- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  (ADR 0030; trigger: before promoting the blocking pool to `Status:
  ready`). The big-engineering remaining item, gated.
- **Small per-crate scope-doc fixes** (sweep tail): `erly-fprof`
  oracle-flip Deferred->DoD, `erly-spec` Nominal-types mislabeling,
  `erly-erpc-host-blocking` deferral-framing consolidation,
  `erly-trace-events` streaming-iterator tests in DoD,
  `erly-eprof-blocking` upstream-footguns entry. Each XS, batch
  together. Detail in `backlog.md` Per-crate deferrals.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Audit-followup wave #2 -- `erly-rpc` Cancelled-tombstone leak
removal + ADR 0004 pub-type-alias amendment + downstream doc
scrub.** Three commits on `audit-followup-2`:

- **`erly-rpc::PendingEntry::Cancelled` variant removed.** Every
  `cancel()` previously left a tombstone in `self.pending`
  (~40 bytes per cancelled call) with no reaper but
  `on_disconnect`; a long-running consumer with frequent
  timeouts grew memory unboundedly. The defensive `None` arms
  in the resolver functions (`resolve_if_not_cancelled`,
  `handle_monitor_exit`, etc.) had always been safe -- the
  tombstone was belt-and-suspenders, not load-bearing.
  `cancel()` now cleans the alias / spawn index entries and
  removes the pending entry; late replies short-circuit via
  index-miss. Two new regression tests assert
  `_test_pending_count() == 0` after N cancels. ~170 lines
  in `state.rs`, +132 −68 in `rpc_unit.rs`.

- **ADR 0004 amended** to spell out that the identity-type
  discipline extends to `pub type` aliases for shared closure
  types (the `DynamicNameAssigner` consolidation worked
  example).

- **Four downstream doc-string scrubs** caught by fresh-eyes
  review on the rpc refactor: `erly-anchor::AnchorError::Timeout`
  / `drive_pending` / a test doc, plus a `erly-rpc-blocking`
  test comment that attributed `Status::Unknown` from a
  second cancel to "hitting the tombstone arm" (correct
  observable result, wrong causal explanation post-refactor).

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
