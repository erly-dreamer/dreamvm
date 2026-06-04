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

- **erly-cluster-tokio readiness walk + Status flip to ready
  (v0.1).** The gate now catches the crate as anticipated-with-
  shipped-src; Status flipped to `in-progress` as a safe
  minimum unblock. Full ADR-0005 DoD walk + Performance-budget
  authorship + flip-to-ready remains. Mirrors the recent
  node-tokio readiness path.
- **erly-cover-tokio buildout** (the last Wave-4 remaining
  crate after erly-eprof-tokio shipped). Native-path async
  session can ship now; form-patch + `ClusterCoverSession`
  wait on `erly-anchor-tokio` and async `erly-cluster-fanout`.
- **Axis-1 sweep continuation (~38 crates remain unaudited).**
  Eleven batches of 12 done; ~38 still unaudited.
- **Batch 10 + 11 follow-on drifts (~15 entries).** Batch 10
  found 7 drifts (boot-script Mfa-vs-ApplyMfa, cluster-blocking
  "26 methods" count, code-server-model gaps, config TrailingTerm).
  Batch 11 found 2 blockers (boot-script + release type drift)
  plus 5 drifts and 1 cosmetic.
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

**Audit batches 10+11 + batch-8+9 drifts + eprof-tokio + gate-
parser fix wave (2026-06).** Four parallel chunks plus an
inline gate fix (11 commits).

- **Axis-1 audit batches 10 + 11 (2 commits).** Batch 10
  covered host families round 2 + adapters (7 findings, 0
  blockers, 4 drifts; standout: erly-cluster-tokio anticipated-
  but-shipped slipped past the gate due to a parser gap).
  Batch 11 covered specs/ASTs/analysis tier (8 findings, 2
  blockers in erly-boot-script + erly-release type-shape
  drifts, 5 drifts, 1 cosmetic).
- **Batch-8+9 drift fixes (7 commits, 7 crates).** All 15
  drifts closed: erly-cluster-mutate SupervisorRef +
  RestartChildOk + ExitOpts/SuspendOpts/ReplyParser surface,
  net-kernel-blocking "three methods" count + test-strategy
  description, persistent-term-tokio ADR 0036 -> 0016 fix,
  crashdump heap-resolver/AtomHints/PortFlag/StackFrame/
  DirtySchedulerType surface, file-host-core fs_ops claim
  correction (no impl needed; the `_all` distinction is
  reply-encoding only), cluster-strategy CombinedStrategy
  formal block, dialect re-exports.
- **`erly-eprof-tokio` shipped at `ready (v0.1)` (1 commit,
  ~2300 insertions).** Async tokio eprof client mirroring the
  blocking sibling's 9 verbs. Borrow-checker hazard from prior
  attempt resolved by avoiding tokio::sync::Mutex entirely;
  `bootstrap_gleader_on_rpc` consumes both `&mut A` + `&mut Rpc`
  on the connect-function's stack before `AsyncClient::spawn`
  takes ownership. 48 tests (20 unit, 28 reply-unwrapping
  integration). Wave-4 remaining list now has just
  erly-cover-tokio + erly-statistics-tokio left.
- **xtask `check-anticipated-stub` parser fix (1 commit).**
  Parser handled `Status:` and `**Status:**` but missed
  `**Status**:` (colon outside bold markers). The batch-10
  audit's pre-empt-B walk surfaced erly-cluster-tokio as
  anticipated-with-shipped-src while the gate passed -- the
  parser-format gap. Added third form to the parser; flipped
  erly-cluster-tokio Status to `in-progress` (safe minimum
  unblock; full DoD walk queued).

**Prior chunks (detail in git log):**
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

Routed from the audit-fix + cluster-mutate v1 + node-tokio-ready
wave (2026-06):

- **Periodic-audit axis-1 yield + workspace size.** Nine batches
  now: 14 + 15 + 13 + 5 + 8 + 10 + 4 + 8 + 10 = 87 actionable
  findings across ~108 audited crates. ~62 scope docs remain
  unaudited. Yield is steady at ~10/batch; blockers consistently
  ~1-3 per batch (most being anticipated-stub instances, now
  systematically catchable).

- **`Status: anticipated` with shipped src/ is now systematically
  caught.** Shipped `cargo xtask check-anticipated-stub` (Wave
  6+7+8+9 wave) walks every scope doc, parses Status, and FAILs
  on any anticipated claim whose src/ is non-stub. Survey at
  `docs/process/audit-findings/anticipated-stub-survey-2026-06.md`
  enumerates 6 currently-flagged crates: erly-app-runtime-tokio,
  erly-cprof-tokio, erly-fprof-tokio, erly-net-kernel-tokio,
  erly-node-substrate, erly-system-info-tokio. Closed already:
  erly-node-tokio, erly-trace-tokio. Gate is wired into
  preflight-matrix only until the 6 known instances are flipped.

- **Routine audit findings now have a consistent shape.** Across
  9 batches: anticipated-stub blockers (caught by gate), missing
  surface-block entries (mechanical), prose-vs-code claims that
  drift after fixes (e.g., batch-9's erly-cluster-mutate
  RestartChildResult naming). The mechanical drifts dominate;
  blockers are nearly always anticipated-stubs. Worth folding
  the surface-block check into another xtask gate eventually
  (declared `pub fn` surface compared against `grep` of
  `crates/<name>/src/`).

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
