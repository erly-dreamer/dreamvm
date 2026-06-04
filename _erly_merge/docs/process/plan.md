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

- **Axis-2 follow-on drifts (12 entries).** by-design.md
  outside-repo-path discipline violations (2 `~/audits/...`
  citations); 7 stale-anticipated / forward-looking framing
  for shipped work (erly-node-tokio choice, cover-blocking +
  cluster-mutate, pg-host, bootstrap.md "Current state"); 2
  ADR-range drifts (CLAUDE.md "0001-0027", bootstrap.md
  "0001-0021" -- both miss recent ADRs); 1 stale API
  reference (CLAUDE.md cites ADR 0023 `SpawnHandler` removed
  by ADR 0035); 1 cosmetic.
- **Axis-3 batch 2 follow-on drifts (4 entries).** Scope-doc
  prose drift, not test gaps: erldist-tls-blocking
  `#[ignore]` claim vs actual self-skip + missing test file
  references; otp-harness "no tests/" claim vs 5 actual
  integration tests; erldist cite for non-existent
  `erldist_unit.rs`; rpc-tokio bullet claiming an OtpFixture
  integration that doesn't exist.
- **Continue periodic-audit waves.** Axis 3 batch 3 (next 12
  crates), axis 4 batch 2 (next format/protocol slice), and
  the existing remaining test/oracle gaps from batch 1.
- **`erly-anchor-tokio` buildout (deferred-with-trigger).**
  Needed before cover-tokio's form-patch + ClusterCoverSession
  deferrals can close.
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

**Axis-3 batch 2 + axis-2 batch 1 + axis-4 batch 1 + eprof
golden tests wave (2026-06).** Four parallel chunks landed
(4 commits) -- three audit batches opening axis 2, 3, 4 plus
one concrete code change.

- **Axis-3 (test-discipline) batch 2 (1 commit).** 12-crate
  slice (erldist + rpc + harness + supervisor + genserver +
  cluster-fanout + dist-pool + tls-tokio + anchor + sans-io
  cores). 4 findings (2 drift, 2 cosmetic, 0 blockers).
  Cross-cutting pattern: scope-doc text drifting from
  implementation rather than test-coverage gaps; `#[ignore]`
  absent across all 12 crates; self-skip discipline uniform.
- **Axis-2 (cross-crate prose / by-design drift) batch 1
  (1 commit).** First-ever axis-2 sweep. by-design.md +
  CLAUDE.md + bootstrap.md + 6 stewardship docs. 12 findings:
  7 stale-anticipated / forward-looking framing on shipped
  work; 2 ADR-range drifts (CLAUDE.md "0001-0027",
  bootstrap.md "0001-0021"); 1 outside-repo-path discipline
  violation (`~/audits/...` cited in by-design.md); 1 stale
  ADR 0023 / SpawnHandler reference; 1 cosmetic.
- **Axis-4 (oracle-discipline) batch 1 (1 commit).**
  First-ever axis-4 sweep across 12 format/protocol crates
  (etf, beam-format, crashdump, disk-log, dets, erldist,
  epmd, erl-ast, erl-term, ets-snapshot, cover, trace-
  events). 0 blockers. All 12 have committed oracle TOML +
  xtask generator + oracle test files + scope-doc ADR 0008
  citations. Six documented coverage gaps; all properly
  deferred with engineering reasons + named triggers.
- **erly-eprof-blocking golden wire-encoding tests (1
  commit).** Closed the axis-3 batch-1 finding. Added 3
  tests covering `encode_erlang_processes_call` and
  `encode_start_profiling_pids_call` (the AllProcesses
  step-1 and step-2 RPCs). Wire encoding tests: 20 -> 23.
  Scope doc DoD updated to accurately describe twelve
  envelope encoders (was claiming ten). erly-eprof-tokio
  re-uses blocking's encoders via `_internals` so no mirror
  needed.

**Prior chunks (detail in git log):**
2026-06 batch-13+14 drifts + with_adapter sweep + harness-TLS
fixes + axis-3 batch 1;
2026-06 axis-1 closure + batch-12 drift fixes + TLS-inbound
differential wave;
2026-06 audit batches 10+11 + batch-8+9 drift fixes +
eprof-tokio + gate-parser fix wave;
2026-06 anticipated-stub readiness flips + gate-to-preflight
wave (6 Wave-4 tokio crates flipped to ready / node-substrate
flipped with trait-crate DoD shape / check-anticipated-stub
wired into default preflight);
2026-06 audit batches 8+9 + batch-6+7 drift fixes + anticipated-
stub xtask gate landing;
2026-06 audit batches 6+7 + batch-4+5 drift fixes + node-tokio
outbound wire-send wave;
2026-06 audit batches 4+5 + batch-3 drift fixes + workspace-wide
rpc_timeout sweep + DistConnection select(2) refactor;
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

Routed from the axis-1-closure wave (2026-06):

- **Axis-1 is closed.** Fourteen batches covered all 149 scope
  docs. Total finding count ~110 across all batches (estimated;
  the per-batch numbers were noisy because of overlap on
  batches 13+14). Highest-yield patterns -- now systematically
  guardable -- were anticipated-stub (caught by the gate)
  and ADR-0024 `with_adapter` undocumented (workspace pattern
  worth a sweep). Three real engineering bugs surfaced as
  side-effects: erly-cluster-tokio missing re-exports
  (WhereisTarget, NodeName), erly-app-runtime-blocking
  `rpc_timeout` accessors not public, erly-edoc `probe()`
  missing.

- **The next audit axes** (per `docs/process/periodic-audit.md`):
  axis-2 (cross-crate prose / by-design / readme drift), axis-3
  (test discipline -- realotp self-skip vs `#[ignore]` vs
  fabricated-stub returns), axis-4 (oracle discipline -- which
  format/protocol crates lack ADR-0008 differentials). These
  could be the next periodic-audit waves; they're orthogonal
  to axis 1.

- **`with_adapter` workspace sweep candidate.** ADR 0024
  established `with_adapter` as the canonical multi-family
  adapter-sharing entry point on phase-9.5 `-live` (now
  `-blocking`) wrappers. Many scope docs don't document it.
  A scripted scope-doc patch like the rpc_timeout sweep would
  close most instances. Trigger: pull when the recurring
  drift becomes irritating.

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
