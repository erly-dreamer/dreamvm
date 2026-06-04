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

- **Axis-1 sweep continuation (~26 crates remain unaudited).**
  Twelve batches of 12 done; ~26 still unaudited.
- **Batch 12 follow-on drifts (2 blockers + 7 drifts).** Two
  blockers in `erly-dist-pool-types`: `FanOutResult<R>` scope-
  doc signature missing the `E` parameter; `PoolConfig` doc
  declares `poll_slice` + `connect_timeout` but code has
  `tick_interval` with no `connect_timeout`. Plus `ConnectError`
  scope doc says newtype struct but code is single-variant
  enum. Other drifts: erly-edoc missing `probe()` per ADR 0018;
  erly-eprof-tokio constants undocumented; erly-file-blocking
  `DEFAULT_MAX_BYTES` not re-exported at crate root; erly-
  cluster-tokio surface block undercounts 6 methods (now
  resolved by the readiness walk).
- **`erly-anchor-tokio` buildout (deferred-with-trigger).**
  Blocking sibling exists; needed before erly-cover-tokio's
  form-patch and ClusterCoverSession deferrals can close.
  Trigger: an async-consumer needs anchor functionality.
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

**Cluster-tokio readiness + cover-tokio buildout + audit batch
12 + batch-10+11 drift fixes wave (2026-06).** Four parallel
chunks landed (14 commits).

- **erly-cluster-tokio flipped to `ready (v0.1)` (2 commits).**
  Scope doc was a stub: no Public surface block, no DoD, no
  Out-of-scope section, minimal perf budget. Full doc
  authored mirroring the blocking sibling. Two missing
  re-exports surfaced and fixed: `WhereisTarget` (return type
  of `whereis()`) and `erly_net_kernel::NodeName` (return type
  of `peer_node_name()`). 28 tests pass; 29 verb methods across
  7 domains documented.
- **erly-cover-tokio shipped at `ready (v0.1)` (4 commits).**
  Wave-4 capstone -- async sibling of erly-cover-blocking's
  native path. No borrow-checker hazard (AsyncClient owns the
  adapter via a driver task + mpsc channels; no
  tokio::sync::Mutex needed). 36 tests (13 unit + 23 reply-
  unwrapping). Form-patch + ClusterCoverSession deferred-with-
  trigger pending erly-anchor-tokio. Wave 4 now has just
  `erly-statistics-tokio` remaining.
- **Axis-1 audit batch 12 (1 commit).** 12-crate slice
  covering cluster-tokio + dist-pool-types + edoc/exdoc + file
  family + global-blocking + io-lib. 9 findings (2 blockers in
  erly-dist-pool-types scope-doc signatures vs shipped code, 7
  drifts).
- **Batch-10+11 drift fixes (7 commits, 7 crates).** All 15
  findings closed: boot-script Mfa->ApplyMfa rename, release
  SourceParse typed-source, cluster-blocking 32-methods
  count, code-server-model would_atomic_load promotion,
  config TrailingTerm/InvalidIncludeCodepoint surface,
  gleam-cache SCHEMA_FLOOR, source NodeOrToken re-export.

**Prior chunks (detail in git log):**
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
