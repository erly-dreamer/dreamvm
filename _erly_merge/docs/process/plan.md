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

- **Axis-1 sweep continuation (~86 crates remain unaudited).**
  Batch 7's count revealed the workspace is bigger than the
  earlier estimate; seven batches done, but the audit is well
  under half complete. Continue dispatching batches.
- **Batch 6 + 7 follow-on drifts (14 entries total, 2 blockers).**
  Blockers: `erly-cprof-tokio` Status `anticipated` vs full
  implementation (analogous to the recent trace-tokio / node-
  tokio walks); `erly-app-runtime-tokio` Status `anticipated`
  but Wave-4 lists it Landed (needs realotp test + ready flip).
  Plus four MORE `anticipated`-with-shipped-src/ candidates
  surfaced by batch 7: `erly-fprof-tokio`, `erly-net-kernel-
  tokio`, `erly-system-info-tokio`, plus `erly-cprof-tokio`
  already listed.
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

**Audit batches 6+7 + batch-4+5 drift fixes + node-tokio
outbound wire-send wave (2026-06).** Four parallel chunks landed
(11 commits).

- **Axis-1 audit batches 6 + 7 (2 commits).** Batch 6 covered
  profiler clients + formats + analysis (10 findings: 1
  blocker, 8 drifts, 1 cosmetic). Batch 7 covered mnesia/dets/
  disk-log family + app-runtime triplet + erl-ast/rewrite/term
  (4 findings: 1 blocker, 3 drifts). Both blockers were
  `Status: anticipated` with shipped src/ (erly-cprof-tokio
  and erly-app-runtime-tokio). Batch 7 also flagged four MORE
  `anticipated`-with-shipped-src/ candidates for the next
  batches' radar. Batch 7's count revealed the workspace is
  bigger than expected; ~86 scope docs remain unaudited.
- **Batch-4+5 drift fixes (5 commits, 7 crates touched).**
  Both batch-4+5 blockers closed: `erly-code-host-tokio`
  asymmetry section corrected (no asymmetry; symmetry via
  `From<MailboxEvent>`); `erly-cluster-fanout::fan_out`
  signature aligned with shipped code (timeout arg, correct
  closure bound). Plus 7 drifts: anchor undeclared exports,
  epmd negotiate module surface, code-host-core handle_event
  signature, with_adapter in sys/global-blocking. Two batch-5
  findings deferred with engineering reason (erly-erpc-host-
  tokio already-resolved + erly-dist-pool-tokio Status flip
  needs full DoD walk).
- **erly-node-tokio outbound link/monitor wire-send (3
  commits).** Four deferred entries closed in the scope doc:
  outbound Link/UnlinkId wire-send, outbound MonitorP/
  DemonitorP wire-send, nodedown link EXIT (noconnection),
  local-name monitor DOWN on local exit (turned out to be
  already wired but stale-doc claimed deferred). `NodeCore`
  mirrors `erly-node-blocking`'s pattern for each path. Six
  new integration tests in mode_bc.rs (12 -> 18). Two existing
  unit tests adjusted to drain the new outbound Link before
  asserting on the exit-signal variant they were watching.

**Prior chunks (detail in git log):**
2026-06 audit batches 4+5 + batch-3 drift fixes + workspace-
wide rpc_timeout sweep + DistConnection select(2) refactor;
2026-06 audit-fix + cluster-mutate v1 + node-tokio ready wave
(erly-cluster-mutate v0.1 with six submodules / batch-2 audit
fixes / axis-1 batch 3 sweep / erly-node-tokio DoD + ready
flip);
2026-06 pool-rebuild + audit + types-soundness wave (erly-dist-
pool-blocking ADR 0030 Phase 2 thread-per-peer rebuild and
consumer migration / 24-crate axis-1 audit batches 1+2 / six
audit-blocker scope-doc fixes / erly-types ImproperListAtom
newtype encapsulation / erly-cluster-mutate design resolution /
Node::reply_gen_call integration test); 2026-06 Consumer-
migration + start_cluster v1 + Link-noproc
wave (start_cluster v1 / cover + tls realotp migrations / inbound
Link-to-dead-pid noproc fix on both nodes); OtpFixture extensions
wave (`with_companion_library` / `with_tls` / `with_coverage_support`
shipped, `start_cluster` design landed); Wave A+B+C+D 2026-06
(harness pilot follow-ups, weak-deferral code follow-on across
6 crates, MockAdapter mode 6 / mode 7 deferral, Wave-2 tokio
DoD walks for erldist-tokio / erldist-tls-tokio / rpc-tokio);
tokio sibling-tier readiness fleet (8 capability-tokio
flips); audit-followup waves #1 + #2 (typed-source widening,
Cancelled-tombstone leak removal, ADR 0004 amendment);
external-auditor round 2026-05-29..2026-06-03 (34 findings
across ~26 fix commits).

## Recent discoveries

Routed from the audit-fix + cluster-mutate v1 + node-tokio-ready
wave (2026-06):

- **Phase-9.5 client `rpc_timeout` / `set_rpc_timeout` doc gap is
  workspace-wide.** Batch 3 audit surfaced this pattern across 3
  crates in the slice; likely affects every phase-9.5 `-blocking`
  / `-tokio` client crate. The accessors exist on the underlying
  `Rpc` wrapper that every client embeds. A single cross-crate
  sweep is cheaper than per-crate fixes -- candidate for a
  scripted scope-doc patch (or for the next batch's brief to
  pre-empt as a workspace pattern, not a per-crate drift).

- **Periodic-audit axis-1 yield + workspace size.** Seven batches
  now: 14 + 15 + 13 + 5 + 8 + 10 + 4 = 69 actionable findings
  across 84 audited crates. Batch 7 revealed the workspace is
  bigger than expected -- ~86 scope docs remain unaudited.
  Estimate is now 7+ more batches to close axis 1 entirely, not
  2-3. Blocker count stabilising at ~1 per batch -- the
  egregious-drift backlog is drained; remaining batches surface
  mostly cosmetics + minor drifts.

- **`Status: anticipated` with shipped src/ is the dominant
  blocker pattern.** Seven batches flagged it in: erly-node-tokio
  (closed), erly-trace-tokio (closed), erly-cprof-tokio + erly-
  app-runtime-tokio (queued), plus four more flagged by batch 7
  for next-pass radar: erly-fprof-tokio, erly-net-kernel-tokio,
  erly-system-info-tokio, erly-cprof-tokio. Each requires an
  ADR-0005 DoD walk + Status flip. `check-roadmap-status` flags
  Status-vs-roadmap-row divergence but not anticipated-with-non-
  stub-src; this pattern is now the highest-value xtask-gate
  candidate. The CI-gate enhancement is in backlog.md but earns
  the queue jump if the pattern keeps recurring.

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
