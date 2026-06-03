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

- **`erly-dist-pool-blocking` thread-per-peer re-architecture**
  (ADR 0030; trigger: before promoting the blocking pool to `Status:
  ready`). Now the highest-priority remaining queue item, but a real
  re-architecture and not a casual pickup.
- **Small follow-ups group** (xtask block-comment edge case is the
  only remaining open item -- it has no instances in the tree and is
  parked-with-trigger; the `erly-io-lib` consolidation sweep and the
  realotp false-pass sweep both closed this session, see
  `backlog.md` for the closure rationale).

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

Routed from audit-followup waves:

- **"Defensive tombstone" patterns often aren't load-bearing.**
  `erly-rpc`'s `Cancelled` tombstone was kept "to prevent late
  replies from resurrecting cancelled entries," but every
  resolver function ALREADY had a defensive `None` arm that
  safely dropped late replies without resurrection -- the
  tombstone was belt-and-suspenders, accumulating ~40 bytes per
  cancelled call indefinitely. Pattern to watch elsewhere:
  defensive "stays around to catch X" state that adds memory
  cost AND duplicates a safety arm that already covers the
  case. The leak class isn't catastrophic but compounds over
  long-running consumers.

- **Documented design intent can hide a broken implementation.**
  The `NodeDownReason` doc said "typed cause rides on the next
  poll Err" -- accurate-looking, plausible, and false. The
  first `signal_closed_or_err` call returned `Ok(events)` and
  dropped the typed source. Wave #1's fix surfaces the typed
  cause at event-emission time, eliminating the "call again"
  dance. Lesson: when a doc promises a typed source via a
  "follow-up call" pattern, verify the follow-up actually
  happens; consider whether the doc documents the desired
  design or the actual implementation.

- **Scope-doc-table updates aren't reflexive for audit fixes.**
  ~40% of the wave #1 scope-doc-vs-code drift sweep was from
  the very audit fixes that landed the round before: agents
  widening variants ship the code change but don't sync the
  scope-doc enum block. `check-scope-docs` xtask catches error-
  table drift but not other-enum drift. Audit-fix briefs should
  include "if you widen a variant, update the scope-doc enum
  block"; worth either teaching the gate or making the brief
  rule explicit.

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
