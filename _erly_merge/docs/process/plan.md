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

**No active *Now* item.** The session shipped the tokio
sibling-tier readiness fleet pass, `erly-cover` parser scope
flip, 2026-06 sweep-tail XS scope-doc fixes, the weak-deferral
tool-builder-test sweep (14 sites), and 4 of 8
`MockAdapter` pending-implementation modes
(`with_exit`, `with_inbound_call`, `with_fanout`,
`with_slow_drain`). Pull the next item into *Now* from
`backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **`erly-otp-harness` pending-implementation backlog --
  remaining items.** Four `MockAdapter` modes left
  (5: `with_lifecycle_script`, 6: multi-peer factory /
  `MultiMockAdapter`, 7: `with_handshake_cert`, 8:
  `with_panicking_handler`); each has a specific design
  complication called out in the backlog entry. Plus four
  `OtpFixture` extensions (`with_companion_library`,
  `with_tls`, `start_cluster`, `with_coverage_support`) --
  each is bigger than the mock-mode adders (real OTP-node
  config / BEAMASM probe / multi-node coordination). Detail
  in `backlog.md` Cross-cutting work.
- **Weak-deferral sweep follow-on -- "in-domain" code chunks.**
  The 2026-06 weak-deferral sweep reclassified several entries
  as in-domain-deferred-with-engineering-reason but did NOT do
  the code work. Specific named follow-ons: `erly-sys`
  `DateTime` decoder; `erly-sys-blocking` `get_status_many`
  dispatcher; `erly-system-info-blocking` streaming
  `nodes_with_info`; `erly-supervisor` typed `ChildSpec` builder;
  `erly-tracer-client` connect/read timeouts;
  `erly-ttb` pid-info enrichment;
  `erly-instrument-blocking` streaming snapshots;
  `erly-trace-blocking` match-spec helpers. Each is XS-S code
  work bounded by its scope-doc Trigger line.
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

**`erly-otp-harness` MockAdapter pending-implementation pilot
(2026-06).** Four of the eight pending `MockAdapter` modes shipped
in serial sonnet subagent commits on the same worktree, each
following the partial-strikethrough scope-doc convention
established by the `compile_and_load` precedent:

- **`with_exit(from, to, reason)`** -- one-shot `DistMessage::Exit`
  emission for `trap_exit` consumer-test scenarios. 3-arg
  signature (not the doc's 2-arg `peer_pid, reason`) chosen for
  OTP-wire fidelity and consumer control over the `to` slot.
- **`with_fanout(pairs)`** -- one-shot all-at-once
  `DistMessage::Send` fan-out to N distinct local pids for
  mailbox-routing consumer tests.
- **`with_slow_drain(per_send_polls)`** -- counter semantics:
  each `send` adds N to `pending_polls`; each `poll` decrements;
  no events emitted. Lets `send_blocking` drain-loop latency
  tests run without wall-clock.
- **`with_inbound_call(target, payload)`** -- emits a
  `DistMessage::RegSend` carrying the OTP `$gen_call` envelope
  `{$gen_call, {From, Tag}, Payload}` per `gen.erl:252-262`;
  returns the fabricated `From` pid + `Tag` (OTP 24+ alias-path
  `Reference`) so the test can assert against the consumer's
  `Node::reply_gen_call` reply captured in `sent`.

Pilot lessons (recorded in the plan for the remaining modes):
the mock test suite runs only under `cargo test -p erly-otp-harness
--features mock` (the plain command runs zero tests); every new
`Mode` variant requires a `send` arm (exhaustive match); the
partial-strikethrough scope-doc markup distinguishes shipped from
pending without losing the shipped-shape's prose. Mode 5
(`with_lifecycle_script`) was deliberately skipped: `DistConnectionEvent`
lives at `erly-erldist-blocking`'s tier, not the sans-io `Adapter`
tier the mock implements -- it needs a `MockDistConnection` or a
broader adapter abstraction, surfaced in the backlog.

**Prior chunk -- weak-deferral tool-builder-test sweep (2026-06).**
14 scope-doc *Deferred* entries triaged across four parallel
subagent batches plus a fresh-eyes-review-fix commit. Each entry
resolved to one of: (a) in-domain deferred-with-engineering-reason
and concrete trigger naming the follow-on code work, or (b)
out-of-domain with principled reason citing OTP source.

Sites resolved per family:

- **`erly-sys` / `erly-sys-blocking` / `erly-system-info-blocking`** --
  `pdict` / `debug` / `misc` typed sub-shapes reclassified out-of-
  domain (no OTP-stable schema; `dbg_opt()` is `-opaque` per
  `sys.erl:178`; `misc` is callback-defined). `DateTime`,
  `get_status_many`, streaming `nodes_with_info` kept in-domain
  with concrete engineering work + Triggers.

- **`erly-supervisor` / `erly-supervisor-blocking`** -- typed
  ChildSpec builder kept in-domain (map-form-vs-dual-form scope
  decision named as concrete blocker, `check_childspec/2` at
  `supervisor.erl:2136-2154` cited). `which_children` streaming
  moved out-of-domain (OTP single-reply RPC; no wire-level
  streaming exists).

- **`erly-trace-blocking` / `erly-instrument-blocking`** --
  match-spec helpers parked under the
  `scope-and-completeness.md` "Where 'no consumer yet' *is* a
  valid wait" carve-out (`PatternAction::Raw` is the complete
  escape valve; helpers are speculative ergonomics).
  Streaming snapshots kept in-domain with time-skew correctness
  framing.

- **`erly-etf` / `erly-tracer-client` / `erly-ttb`** -- structural-
  atom substitution moved out-of-domain (substitution belongs in
  a higher tier where caller knows the type expectation).
  Connect/read timeouts and pid-info enrichment kept in-domain
  with concrete engineering work + Triggers.

- **`erly-node-blocking` Open Q11 / `erly-rpc` oracle**
  reply-match -- spawn_request responder reframed with named
  synthesised-pid lifecycle refactor + recogniser-table design
  pass as the blocker; oracle reply-match coverage reframed
  with unidirectional probe harness as the blocker requiring
  reverse-direction session plumbing.

Fresh-eyes review caught one wrong OTP-source line citation
(`supervisor.erl 1023-1047` vs actual `2136-2154`); fixed in a
follow-up commit.

**Prior chunk -- tokio sibling-tier readiness fleet pass
(2026-06).** 8 capability-tokio sibling crates flipped to
`Status: ready (v0.1)` across three rounds (`code-tokio`,
`instrument-tokio`, `msacc-tokio`, `persistent-term-tokio`,
`process-info-tokio` in round 1; `global-tokio`, `pg-tokio`,
`supervisor-tokio` in round 2; `cover` split-status in round 3
with BIF-codec relocation deferred); XS sweep-tail batch
(`fprof`, `spec`, `erpc-host-blocking`, `trace-events`,
`eprof-blocking` doc fixes). Detail in git log.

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
